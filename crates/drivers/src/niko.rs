//! Niko Home Control smart plugs through the hub's "hobby" API: MQTT over TLS on port
//! 8884, user `hobby`, a token from the Niko portal as password.
//!
//! Topics `hobby/control/devices/cmd` (requests), `.../rsp` (answers) and `.../evt`
//! (changes). `{"Method":"devices.list"}` lists the devices with their properties;
//! `devices.control` sets one (`Status` On/Off, `ReportInstantUsage` True so the plug
//! reports `ElectricalPower`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::mqtt::{Broker, options};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use rumqttc::{AsyncClient, Event, Packet, QoS};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const CMD: &str = "hobby/control/devices/cmd";
const RSP: &str = "hobby/control/devices/rsp";
const EVT: &str = "hobby/control/devices/evt";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NikoConfig {
    /// Address of the connected controller.
    pub host: String,
    /// Token for the hobby API from mynikohomecontrol.
    pub token: String,
    /// Uuid of the smart plug.
    pub device: String,
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct PlugState {
    pub on: Option<bool>,
    pub power_w: Option<f64>,
    pub seen: Option<jiff::Timestamp>,
}

/// Takes in the properties of `uuid` from a message.
pub fn absorb(state: &mut PlugState, uuid: &str, msg: &Json, now: jiff::Timestamp) {
    let devices = msg
        .get("Params")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| p.get("Devices").and_then(Json::as_array))
        .flatten();
    for d in devices {
        if d.get("Uuid").and_then(Json::as_str) != Some(uuid) {
            continue;
        }
        state.seen = Some(now);
        for p in d.get("Properties").and_then(Json::as_array).into_iter().flatten() {
            if let Some(s) = p.get("Status") {
                let s = s.as_str().map(str::to_owned).unwrap_or_else(|| s.to_string());
                state.on = Some(s.eq_ignore_ascii_case("on"));
            }
            if let Some(w) = p.get("ElectricalPower") {
                let w = w
                    .as_f64()
                    .or_else(|| w.as_str().and_then(|s| s.trim().parse().ok()));
                if let Some(w) = w.filter(|w| w.is_finite()) {
                    state.power_w = Some(w);
                }
            }
        }
    }
}

fn control(uuid: &str, key: &str, value: &str) -> String {
    json!({ "Method": "devices.control", "Params": [{ "Devices": [{ "Uuid": uuid, "Properties": [{ key: value }] }] }] })
        .to_string()
}

pub struct Niko {
    cfg: NikoConfig,
    client: Option<AsyncClient>,
    state: Arc<Mutex<PlugState>>,
    task: Option<tokio::task::JoinHandle<()>>,
    last_refresh: Option<jiff::Timestamp>,
}

impl Niko {
    pub fn new(cfg: NikoConfig) -> Self {
        Self {
            cfg,
            client: None,
            state: Arc::default(),
            task: None,
            last_refresh: None,
        }
    }

    fn start(&mut self) {
        if self.client.is_some() {
            return;
        }
        let b = Broker {
            host: self.cfg.host.clone(),
            port: 8884,
            username: Some("hobby".into()),
            password: Some(self.cfg.token.clone()),
            client_id: format!("openhems-{}", rand::random::<u32>()),
            tls: true,
            // The controller has a self-signed certificate.
            insecure: true,
        };
        let (client, mut el) = AsyncClient::new(options(&b), 32);
        let state = self.state.clone();
        let uuid = self.cfg.device.clone();
        let c = client.clone();
        self.task = Some(tokio::spawn(async move {
            loop {
                match el.poll().await {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        for t in [RSP, EVT] {
                            let _ = c.subscribe(t, QoS::AtLeastOnce).await;
                        }
                        let _ = c
                            .publish(CMD, QoS::AtLeastOnce, false, r#"{"Method":"devices.list"}"#)
                            .await;
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        if let Ok(v) = serde_json::from_slice::<Json>(&p.payload) {
                            absorb(
                                &mut state.lock().expect("lock"),
                                &uuid,
                                &v,
                                jiff::Timestamp::now(),
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!("niko: {e}");
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                }
            }
        }));
        self.client = Some(client);
    }

    async fn publish(&self, payload: String) -> Result<()> {
        let c = self
            .client
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        c.publish(CMD, QoS::AtLeastOnce, false, payload)
            .await
            .map_err(|e| Error::Connect(e.to_string()))
    }
}

impl Drop for Niko {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

#[async_trait]
impl Driver for Niko {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Niko".into(),
            model: "Home Control smart plug".into(),
            serial: Some(self.cfg.device.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "plug".into(),
                kind: AssetKind::Load,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::SwitchState),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.start();
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        self.start();
        // Power is reported while the plug is asked for it; ask again every 20 s.
        if self
            .last_refresh
            .is_none_or(|t| now.as_second() - t.as_second() >= 20)
        {
            self.publish(control(&self.cfg.device, "ReportInstantUsage", "True"))
                .await?;
            self.publish(r#"{"Method":"devices.list"}"#.into()).await?;
            self.last_refresh = Some(now);
        }
        let s = self.state.lock().expect("lock").clone();
        // Values older than a minute are stale.
        if s.seen.is_none_or(|t| now.as_second() - t.as_second() > 60) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if let Some(on) = s.on {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::SwitchState,
                Value::Bool(on),
                now,
            ));
        }
        if let Some(w) = s.power_w {
            out.push(ChannelUpdate::new(
                "plug",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control_: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control_ != Control::Switch {
            return Err(Error::Unsupported(format!("{control_}")));
        }
        let on = value.as_bool().unwrap_or(false);
        self.publish(control(&self.cfg.device, "Status", if on { "On" } else { "Off" }))
            .await?;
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
    fn reads_list_and_events() {
        let now: jiff::Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let mut s = PlugState::default();
        let list = json!({"Method":"devices.list","Params":[{"Devices":[
            {"Uuid":"a","Type":"smartplug","Properties":[{"Status":"On"},{"ElectricalPower":"1830.5"}]},
            {"Uuid":"b","Properties":[{"Status":"Off"}]}]}]});
        absorb(&mut s, "a", &list, now);
        assert_eq!((s.on, s.power_w), (Some(true), Some(1830.5)));
        absorb(
            &mut s,
            "a",
            &json!({"Method":"devices.status","Params":[{"Devices":[{"Uuid":"a","Properties":[{"Status":"Off"}]}]}]}),
            now,
        );
        assert_eq!(s.on, Some(false));
        assert!(control("a", "Status", "On").contains(r#""Status":"On""#));
    }
}
