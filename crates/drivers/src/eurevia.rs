//! Eurevia reGATE (rSmart) zone thermostats through the hub's local MQTT broker (port
//! 1883, topics under the prefix `local`).
//!
//! `<prefix>/hvac/devices/<id>` carries the retained state of every HVAC device as JSON.
//! A zone thermostat has `Th_ID`, `Mode` (0 off, 1 comfort, 2 eco, 3 reduced), `Tmp` (room
//! temperature), `Stp_Comf` (comfort set point) and `Demand` (the zone asks for heat or
//! cold). `<prefix>/hvac/devices/<id>/set` takes the changed fields, for example
//! `{"Stp_Comf": 21.0, "Mode": 1}`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::mqtt::{Broker, options};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use rumqttc::{AsyncClient, Event, Packet, QoS};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EureviaConfig {
    pub host: String,
    #[serde(default = "port1883")]
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "local")]
    pub prefix: String,
    /// HVAC device ID of the zone thermostat; the first thermostat when empty.
    #[serde(default)]
    pub zone: Option<String>,
}

fn port1883() -> u16 {
    1883
}
fn local() -> String {
    "local".into()
}

/// A live zone thermostat state (not the `Th_ID` placeholder).
pub fn is_thermostat(v: &Json) -> bool {
    let th = v
        .get("Th_ID")
        .map(|x| x.to_string().trim_matches('"').trim().to_owned())
        .unwrap_or_default();
    ["Mode", "Stp_Comf", "Tmp"].iter().all(|k| v.get(k).is_some()) && !th.is_empty() && th != "Th_ID"
}

/// The chosen zone: the configured device ID or the lowest thermostat ID.
pub fn pick<'a>(devices: &'a BTreeMap<String, Json>, want: &str) -> Option<(&'a String, &'a Json)> {
    if !want.is_empty() {
        return devices.get_key_value(want);
    }
    devices.iter().find(|(_, v)| is_thermostat(v))
}

fn num(v: &Json, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64()
        .or_else(|| x.as_bool().map(|b| f64::from(u8::from(b))))
        .or_else(|| x.as_str()?.trim().parse().ok())
}

type Devices = Arc<Mutex<BTreeMap<String, Json>>>;

pub struct Eurevia {
    cfg: EureviaConfig,
    client: Option<AsyncClient>,
    devices: Devices,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Eurevia {
    pub fn new(cfg: EureviaConfig) -> Self {
        Self {
            cfg,
            client: None,
            devices: Arc::default(),
            task: None,
        }
    }

    fn prefix(&self) -> String {
        match self.cfg.prefix.trim().trim_matches('/') {
            "" => "local".into(),
            p => p.to_owned(),
        }
    }

    fn start(&mut self) {
        if self.client.is_some() {
            return;
        }
        let b = Broker {
            host: self.cfg.host.trim().to_owned(),
            port: self.cfg.port,
            username: self.cfg.username.clone().filter(|u| !u.trim().is_empty()),
            password: self.cfg.password.clone().filter(|p| !p.is_empty()),
            client_id: format!("openhems-{}", rand::random::<u32>()),
            tls: false,
            insecure: false,
        };
        let (client, mut el) = AsyncClient::new(options(&b), 32);
        let devices = self.devices.clone();
        let base = format!("{}/hvac/devices/", self.prefix());
        let c = client.clone();
        self.task = Some(tokio::spawn(async move {
            loop {
                match el.poll().await {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        let _ = c.subscribe(format!("{base}+"), QoS::AtLeastOnce).await;
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        let Some(id) = p.topic.strip_prefix(&base) else {
                            continue;
                        };
                        if id.contains('/') {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_slice::<Json>(&p.payload) {
                            devices.lock().expect("lock").insert(id.to_owned(), v);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!("eurevia: {e}");
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                }
            }
        }));
        self.client = Some(client);
    }

    fn zone(&self) -> Option<(String, Json)> {
        let d = self.devices.lock().expect("lock");
        let want = self.cfg.zone.clone().unwrap_or_default();
        pick(&d, want.trim()).map(|(k, v)| (k.clone(), v.clone()))
    }
}

impl Drop for Eurevia {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

#[async_trait]
impl Driver for Eurevia {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Eurevia".into(),
            model: "reGATE zone".into(),
            serial: self.cfg.zone.clone(),
            firmware: None,
            assets: vec![AssetDescription {
                key: "zone".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.start();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.start();
        let Some((_, v)) = self.zone() else {
            return Ok(Vec::new());
        };
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(d) = num(&v, "Demand") {
            out.push(ChannelUpdate::new(
                "zone",
                Channel::Active,
                Value::Bool(d != 0.0),
                now,
            ));
        }
        if let Some(t) = num(&v, "Tmp") {
            out.push(ChannelUpdate::new(
                "zone",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Control::TemperatureSetpoint(TempRole::Room) = c else {
            return Err(Error::Unsupported(format!("{c}")));
        };
        let t = v
            .as_temperature()
            .map(|t| t.c())
            .or_else(|| v.as_f64())
            .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
        let (id, _) = self
            .zone()
            .ok_or_else(|| Error::Device("reGATE: zone not seen yet".into()))?;
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        let topic = format!("{}/hvac/devices/{id}/set", self.prefix());
        client
            .publish(
                topic,
                QoS::AtLeastOnce,
                false,
                json!({"Stp_Comf": t, "Mode": 1}).to_string(),
            )
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_thermostat() {
        let mut d = BTreeMap::new();
        d.insert("0".to_owned(), json!({"Mode": 0, "PAC": 0}));
        d.insert("10".to_owned(), json!({"Air_Temp": 21.5, "Mode": 2}));
        d.insert(
            "104".to_owned(),
            json!({"Mode": 1, "Stp_Comf": 20, "Tmp": 19.5, "Th_ID": "Th_ID"}),
        );
        d.insert(
            "101".to_owned(),
            json!({"Mode": 1, "Stp_Comf": 20, "Tmp": 21.0, "Th_ID": "0xcafe", "Demand": true}),
        );
        let (id, v) = pick(&d, "").unwrap();
        assert_eq!(id, "101");
        assert_eq!(num(v, "Demand"), Some(1.0));
        assert_eq!(pick(&d, "10").unwrap().0, "10");
    }
}
