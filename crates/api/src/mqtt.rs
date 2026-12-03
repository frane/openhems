//! MQTT bridge: publishes every channel and the balance, announces them through Home
//! Assistant MQTT discovery, and accepts mode changes.

use std::collections::BTreeSet;
use std::sync::Arc;

use openhems_control::{ChargeMode, Mode};
use openhems_model::{AssetId, AssetKind, Channel};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::{Action, Live};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MqttConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "base")]
    pub topic: String,
    #[serde(default = "yes")]
    pub discovery: bool,
    #[serde(default = "ha")]
    pub discovery_prefix: String,
}

fn port() -> u16 {
    1883
}
fn base() -> String {
    "openhems".into()
}
fn yes() -> bool {
    true
}
fn ha() -> String {
    "homeassistant".into()
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Home Assistant metadata for a channel: (device_class, unit, state_class).
pub fn ha_meta(ch: Channel) -> (Option<&'static str>, Option<&'static str>, Option<&'static str>) {
    match ch {
        Channel::Power
        | Channel::PhasePower(_)
        | Channel::PowerLimit
        | Channel::MaxChargePower
        | Channel::MaxDischargePower => (Some("power"), Some("W"), Some("measurement")),
        Channel::EnergyIn | Channel::EnergyOut => (Some("energy"), Some("Wh"), Some("total_increasing")),
        Channel::StoredEnergy => (Some("energy_storage"), Some("Wh"), Some("measurement")),
        Channel::EnergyRequest => (Some("energy"), Some("Wh"), Some("measurement")),
        Channel::Departure => (Some("timestamp"), None, None),
        Channel::PhaseCurrent(_) | Channel::CurrentLimit => (Some("current"), Some("A"), Some("measurement")),
        Channel::PhaseVoltage(_) => (Some("voltage"), Some("V"), Some("measurement")),
        Channel::Soc => (Some("battery"), Some("%"), Some("measurement")),
        Channel::Temperature(_) => (Some("temperature"), Some("°C"), Some("measurement")),
        Channel::Frequency => (Some("frequency"), Some("Hz"), Some("measurement")),
        _ => (None, None, None),
    }
}

/// Value as published: SoC in percent, everything else in base units.
fn publish_value(ch: Channel, v: &openhems_model::Value) -> Option<String> {
    match v {
        openhems_model::Value::Soc(s) => Some(format!("{:.1}", s.as_percent())),
        openhems_model::Value::Text(t) => Some(t.clone()),
        openhems_model::Value::Bool(b) => Some(if *b { "ON" } else { "OFF" }.into()),
        openhems_model::Value::Number(x) if ch == Channel::Departure => {
            jiff::Timestamp::from_second(*x as i64)
                .ok()
                .map(|t| t.to_string())
        }
        _ => v.as_f64().map(|x| {
            if matches!(ch, Channel::EnergyIn | Channel::EnergyOut) {
                format!("{x:.0}")
            } else {
                format!("{x:.2}")
            }
        }),
    }
}

/// Runs the bridge until the live channel closes.
pub async fn run(
    cfg: MqttConfig,
    mut live: watch::Receiver<Arc<Live>>,
    actions: mpsc::Sender<(Action, Option<tokio::sync::oneshot::Sender<Result<(), String>>>)>,
) {
    let mut opts = MqttOptions::new("openhems-bridge", cfg.host.clone(), cfg.port);
    opts.set_keep_alive(std::time::Duration::from_secs(30));
    opts.set_last_will(rumqttc::LastWill::new(
        format!("{}/status", cfg.topic),
        "offline",
        QoS::AtLeastOnce,
        true,
    ));
    if let (Some(u), Some(p)) = (&cfg.username, &cfg.password) {
        opts.set_credentials(u, p);
    }
    let (client, mut el) = AsyncClient::new(opts, 256);
    let set_topic = format!("{}/+/mode/set", cfg.topic);
    let client2 = client.clone();
    let base = cfg.topic.clone();
    tokio::spawn(async move {
        loop {
            match el.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    let _ = client2.subscribe(set_topic.clone(), QoS::AtLeastOnce).await;
                    let _ = client2
                        .publish(format!("{base}/status"), QoS::AtLeastOnce, true, "online")
                        .await;
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    let parts: Vec<&str> = p.topic.split('/').collect();
                    if parts.len() == 4 && parts[2] == "mode" {
                        let asset = AssetId::new(parts[1]);
                        let payload = String::from_utf8_lossy(&p.payload).to_string();
                        let mode = match payload.as_str() {
                            "off" => Some(Mode::Charge(ChargeMode::Off)),
                            "now" => Some(Mode::Charge(ChargeMode::Now)),
                            "solar" => Some(Mode::Charge(ChargeMode::Solar)),
                            "min_solar" => Some(Mode::Charge(ChargeMode::MinSolar)),
                            "boost" => Some(Mode::Charge(ChargeMode::Boost)),
                            "plan" => Some(Mode::Charge(ChargeMode::Plan)),
                            _ => None,
                        };
                        if let Some(mode) = mode {
                            let _ = actions.send((Action::SetMode { asset, mode }, None)).await;
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!("mqtt bridge: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
    });

    let mut announced: BTreeSet<String> = BTreeSet::new();
    while live.changed().await.is_ok() {
        let l = live.borrow_and_update().clone();
        let device = serde_json::json!({ "identifiers": ["openhems"], "name": "openHEMS", "manufacturer": "openHEMS" });
        for (id, st) in &l.state.assets {
            for (ch, r) in &st.readings {
                let Some(v) = publish_value(*ch, &r.value) else {
                    continue;
                };
                let key = format!("{}_{}", slug(id.as_str()), slug(&ch.to_string()));
                let state_topic = format!("{}/{}/{}", cfg.topic, id, ch.to_string().replace(':', "/"));
                if cfg.discovery && announced.insert(key.clone()) {
                    let (dc, unit, sc) = ha_meta(*ch);
                    let comp = if matches!(r.value, openhems_model::Value::Bool(_)) {
                        "binary_sensor"
                    } else {
                        "sensor"
                    };
                    let name = l
                        .site
                        .as_ref()
                        .and_then(|s| s.asset(id))
                        .map_or(id.to_string(), |a| a.name.clone());
                    let mut c = serde_json::json!({
                        "name": format!("{name} {ch}"),
                        "unique_id": format!("openhems_{key}"),
                        "state_topic": state_topic,
                        "availability_topic": format!("{}/status", cfg.topic),
                        "device": device,
                    });
                    if let Some(dc) = dc {
                        c["device_class"] = dc.into();
                    }
                    if let Some(u) = unit {
                        c["unit_of_measurement"] = u.into();
                    }
                    if let Some(sc) = sc {
                        c["state_class"] = sc.into();
                    }
                    let t = format!("{}/{comp}/openhems_{key}/config", cfg.discovery_prefix);
                    let _ = client.publish(t, QoS::AtLeastOnce, true, c.to_string()).await;
                }
                let _ = client.try_publish(state_topic, QoS::AtMostOnce, false, v);
            }
        }
        // Charge mode selects for wallboxes.
        if let Some(site) = &l.site {
            for a in site.assets.iter().filter(|a| a.kind == AssetKind::Wallbox) {
                let key = format!("{}_mode", slug(a.id.as_str()));
                let state = format!("{}/{}/mode", cfg.topic, a.id);
                if cfg.discovery && announced.insert(key.clone()) {
                    let c = serde_json::json!({
                        "name": format!("{} charge mode", a.name),
                        "unique_id": format!("openhems_{key}"),
                        "state_topic": state,
                        "command_topic": format!("{state}/set"),
                        "options": ["off", "now", "solar", "min_solar", "boost", "plan"],
                        "device": device,
                    });
                    let _ = client
                        .publish(
                            format!("{}/select/openhems_{key}/config", cfg.discovery_prefix),
                            QoS::AtLeastOnce,
                            true,
                            c.to_string(),
                        )
                        .await;
                }
                let m = l.modes.charge(&a.id, jiff::Timestamp::now());
                let s = serde_json::to_value(m)
                    .ok()
                    .and_then(|v| v.get("mode").and_then(|m| m.as_str()).map(str::to_owned))
                    .unwrap_or_default();
                let _ = client.try_publish(state, QoS::AtMostOnce, true, s);
            }
        }
        for (name, w) in [
            ("grid_power", l.balance.grid.w()),
            ("pv_power", l.balance.pv.w()),
            ("battery_power", l.balance.battery.w()),
            ("consumption", l.balance.consumption.w()),
            ("surplus", l.balance.surplus.w()),
        ] {
            let t = format!("{}/balance/{name}", cfg.topic);
            if cfg.discovery && announced.insert(format!("balance_{name}")) {
                let c = serde_json::json!({
                    "name": format!("openHEMS {}", name.replace('_', " ")),
                    "unique_id": format!("openhems_balance_{name}"),
                    "state_topic": t, "device_class": "power", "unit_of_measurement": "W", "state_class": "measurement",
                    "availability_topic": format!("{}/status", cfg.topic),
                    "device": device,
                });
                let _ = client
                    .publish(
                        format!("{}/sensor/openhems_balance_{name}/config", cfg.discovery_prefix),
                        QoS::AtLeastOnce,
                        true,
                        c.to_string(),
                    )
                    .await;
            }
            let _ = client.try_publish(t, QoS::AtMostOnce, false, format!("{w:.0}"));
        }
        // At most one publish round per second.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata() {
        assert_eq!(ha_meta(Channel::EnergyIn).2, Some("total_increasing"));
        assert_eq!(slug("wb-1.Garage"), "wb_1_garage");
        assert_eq!(
            publish_value(
                Channel::Soc,
                &openhems_model::Value::Soc(openhems_units::Soc::percent(55.0))
            )
            .as_deref(),
            Some("55.0")
        );
    }
}
