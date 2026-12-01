//! Zendure SolarFlow hubs and the Hyper 2000 through Zendure's developer MQTT broker.
//!
//! A POST of the account e-mail and the device serial number to the developer API
//! (`app.zendure.tech/eu/developer/api/apply` in Europe, `/v2/developer/api/apply`
//! elsewhere) returns the broker address and port, an app key (user name) and a secret
//! (password). The device publishes its state under `<appKey>/#` as JSON with `sn` and
//! changed fields only: `solarInputPower`, `packInputPower` (out of the battery),
//! `outputPackPower` (into the battery), `outputHomePower`, `electricLevel` (state of
//! charge, %).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::mqtt::{Broker, options};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use rumqttc::{AsyncClient, Event, Packet, QoS};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZendureConfig {
    /// E-mail of the Zendure app account.
    pub account: String,
    /// Serial number of the hub.
    pub serial: String,
    /// "EU" or "global".
    #[serde(default = "eu")]
    pub region: String,
}

fn eu() -> String {
    "EU".into()
}

pub struct Zendure {
    cfg: ZendureConfig,
    client: Option<AsyncClient>,
    data: Arc<Mutex<Map<String, Json>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// Merges one message into the state when it is about our device.
pub fn absorb(state: &mut Map<String, Json>, serial: &str, msg: &Json) {
    if msg.get("sn").and_then(Json::as_str) != Some(serial) {
        return;
    }
    // Messages carry the values either at the top or under `properties`.
    let src = msg
        .get("properties")
        .and_then(Json::as_object)
        .or_else(|| msg.as_object());
    for (k, v) in src.into_iter().flatten() {
        if v.is_number() {
            state.insert(k.clone(), v.clone());
        }
    }
}

pub fn updates(d: &Map<String, Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let f = |k: &str| d.get(k).and_then(Json::as_f64);
    let mut out = Vec::new();
    if let Some(w) = f("solarInputPower") {
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        ));
    }
    if f("packInputPower").is_some() || f("outputPackPower").is_some() {
        let w = f("outputPackPower").unwrap_or(0.0) - f("packInputPower").unwrap_or(0.0);
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Power,
            Value::Power(Power::watts(w)),
            now,
        ));
    }
    if let Some(s) = f("electricLevel") {
        out.push(ChannelUpdate::new(
            "battery",
            Channel::Soc,
            Value::Soc(Soc::percent(s)),
            now,
        ));
    }
    out
}

impl Zendure {
    pub fn new(cfg: ZendureConfig) -> Self {
        Self {
            cfg,
            client: None,
            data: Arc::default(),
            task: None,
        }
    }

    async fn start(&mut self, cx: &DriverCx) -> Result<()> {
        let url = if self.cfg.region.eq_ignore_ascii_case("eu") {
            "https://app.zendure.tech/eu/developer/api/apply"
        } else {
            "https://app.zendure.tech/v2/developer/api/apply"
        };
        let r = cx
            .http
            .send(Request::post(url).json(&json!({"snNumber": self.cfg.serial, "account": self.cfg.account})))
            .await?;
        r.check()?;
        let v: Json = r.json().map_err(Error::from)?;
        if v.get("success") != Some(&json!(true)) {
            return Err(Error::Config(format!(
                "Zendure: {}",
                v.get("msg").and_then(Json::as_str).unwrap_or("no access")
            )));
        }
        let d = v
            .get("data")
            .ok_or_else(|| Error::Protocol("Zendure: no broker".into()))?;
        let s = |k: &str| d.get(k).and_then(Json::as_str).unwrap_or_default().to_owned();
        let key = s("appKey");
        let b = Broker {
            host: s("mqttUrl"),
            port: d.get("port").and_then(Json::as_u64).unwrap_or(1883) as u16,
            username: Some(key.clone()),
            password: Some(s("secret")),
            client_id: format!("openhems-{}", rand::random::<u32>()),
            tls: false,
            insecure: false,
        };
        let (client, mut el) = AsyncClient::new(options(&b), 32);
        let data = self.data.clone();
        let serial = self.cfg.serial.clone();
        let c = client.clone();
        self.task = Some(tokio::spawn(async move {
            loop {
                match el.poll().await {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        let _ = c.subscribe(format!("{key}/#"), QoS::AtMostOnce).await;
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        if let Ok(v) = serde_json::from_slice::<Json>(&p.payload) {
                            tracing::trace!(topic = %p.topic, "zendure message");
                            absorb(&mut data.lock().expect("lock"), &serial, &v);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::debug!(error = %e, "zendure broker");
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                }
            }
        }));
        self.client = Some(client);
        Ok(())
    }
}

impl Drop for Zendure {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

#[async_trait]
impl Driver for Zendure {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Zendure".into(),
            model: "SolarFlow / Hyper".into(),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![Capability::Reads(Channel::Power)],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![Capability::Reads(Channel::Power), Capability::Reads(Channel::Soc)],
                },
            ],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        if self.client.is_none() {
            self.start(cx).await?;
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.client.is_none() {
            self.start(cx).await?;
        }
        Ok(updates(&self.data.lock().expect("lock"), cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        _value: &Value,
    ) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{control}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_partial_messages() {
        let mut s = Map::new();
        absorb(
            &mut s,
            "EE1LH",
            &json!({"sn": "EE1LH", "solarInputPower": 420, "electricLevel": 55}),
        );
        absorb(
            &mut s,
            "EE1LH",
            &json!({"sn": "EE1LH", "properties": {"packInputPower": 100, "outputPackPower": 0}}),
        );
        absorb(&mut s, "EE1LH", &json!({"sn": "OTHER", "solarInputPower": 1}));
        let u = updates(&s, "2026-12-01T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.asset == "pv" && x.value == Value::Power(Power::watts(-420.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.asset == "battery" && x.value == Value::Power(Power::watts(-100.0)))
        );
    }
}
