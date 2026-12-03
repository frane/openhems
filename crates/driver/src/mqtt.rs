//! MQTT: a shared client and a generic driver driven by topic mappings.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_model::{ApplyOutcome, Capability, Channel, Control, Value};
use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use serde::{Deserialize, Serialize};

use crate::http_json::pointer_number;
use crate::profile::{ProfileAsset, channel_value};
use crate::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Broker {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "client_id")]
    pub client_id: String,
    /// MQTT over TLS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tls: bool,
    /// With TLS: accept the broker's certificate without checking it (devices with a
    /// self-signed certificate in the home network).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure: bool,
}

/// Certificate check that accepts any certificate (self-signed device brokers).
#[derive(Debug)]
struct AcceptAny;

impl rustls_mqtt::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls_mqtt::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_mqtt::pki_types::CertificateDer<'_>],
        _server_name: &rustls_mqtt::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls_mqtt::pki_types::UnixTime,
    ) -> std::result::Result<rustls_mqtt::client::danger::ServerCertVerified, rustls_mqtt::Error> {
        Ok(rustls_mqtt::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_mqtt::pki_types::CertificateDer<'_>,
        dss: &rustls_mqtt::DigitallySignedStruct,
    ) -> std::result::Result<rustls_mqtt::client::danger::HandshakeSignatureValid, rustls_mqtt::Error> {
        rustls_mqtt::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls_mqtt::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_mqtt::pki_types::CertificateDer<'_>,
        dss: &rustls_mqtt::DigitallySignedStruct,
    ) -> std::result::Result<rustls_mqtt::client::danger::HandshakeSignatureValid, rustls_mqtt::Error> {
        rustls_mqtt::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls_mqtt::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls_mqtt::SignatureScheme> {
        rustls_mqtt::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// MQTT options for a broker, TLS included.
pub fn options(b: &Broker) -> MqttOptions {
    let mut opts = MqttOptions::new(b.client_id.clone(), b.host.clone(), b.port);
    opts.set_keep_alive(core::time::Duration::from_secs(30));
    if let (Some(u), Some(p)) = (&b.username, &b.password) {
        opts.set_credentials(u, p);
    }
    if b.tls {
        if b.insecure {
            let cfg = rustls_mqtt::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(std::sync::Arc::new(AcceptAny))
                .with_no_client_auth();
            opts.set_transport(rumqttc::Transport::tls_with_config(
                rumqttc::TlsConfiguration::Rustls(std::sync::Arc::new(cfg)),
            ));
        } else {
            opts.set_transport(rumqttc::Transport::tls_with_default_config());
        }
    }
    opts
}

fn port() -> u16 {
    1883
}
fn client_id() -> String {
    "openhems".into()
}

type Payloads = BTreeMap<String, (Vec<u8>, Timestamp)>;

/// Latest payload per topic, filled by the event loop task.
#[derive(Clone, Default)]
pub struct Retained {
    inner: Arc<Mutex<Payloads>>,
}

impl Retained {
    pub fn put(&self, topic: &str, payload: &[u8], at: Timestamp) {
        self.inner
            .lock()
            .unwrap()
            .insert(topic.to_owned(), (payload.to_vec(), at));
    }

    pub fn get(&self, topic: &str) -> Option<(Vec<u8>, Timestamp)> {
        self.inner.lock().unwrap().get(topic).cloned()
    }
}

/// Connects, subscribes and keeps the event loop running in a task.
pub struct Connection {
    pub client: AsyncClient,
    pub retained: Retained,
    task: tokio::task::JoinHandle<()>,
}

/// Called with topic and payload of every message (streams whose messages each carry a
/// part of the state).
pub type OnMessage = std::sync::Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

impl Connection {
    pub fn start(b: &Broker, subscriptions: Vec<String>) -> Self {
        Self::start_with(b, subscriptions, None)
    }

    pub fn start_with(b: &Broker, subscriptions: Vec<String>, on_message: Option<OnMessage>) -> Self {
        let (client, eventloop) = AsyncClient::new(options(b), 64);
        let retained = Retained::default();
        let task = tokio::spawn(run(
            eventloop,
            client.clone(),
            subscriptions,
            retained.clone(),
            on_message,
        ));
        Self {
            client,
            retained,
            task,
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(
    mut el: EventLoop,
    client: AsyncClient,
    subs: Vec<String>,
    retained: Retained,
    on_message: Option<OnMessage>,
) {
    loop {
        match el.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                for s in &subs {
                    let _ = client.subscribe(s.clone(), QoS::AtMostOnce).await;
                }
            }
            Ok(Event::Incoming(Packet::Publish(p))) => {
                if let Some(f) = &on_message {
                    f(&p.topic, &p.payload);
                }
                retained.put(&p.topic, &p.payload, Timestamp::now());
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("mqtt: {e}");
                tokio::time::sleep(core::time::Duration::from_secs(5)).await;
            }
        }
    }
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopicRead {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub channel: Channel,
    pub topic: String,
    /// JSON pointer if the payload is JSON; plain numbers and ON/OFF otherwise.
    #[serde(default)]
    pub pointer: Option<String>,
    #[serde(default = "one")]
    pub scale: f64,
    /// Added after scaling.
    #[serde(default)]
    pub offset: f64,
    #[serde(default)]
    pub negate: bool,
    /// Text payloads that mean true; any other text means false.
    #[serde(default)]
    pub true_when_text: Vec<String>,
    /// Text payloads that mean false; any other text means true.
    #[serde(default)]
    pub false_when_text: Vec<String>,
    /// Add to the value of the read before it for the same asset and channel (power split
    /// over several topics).
    #[serde(default)]
    pub add: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopicControl {
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(flatten)]
    pub control: Control,
    pub topic: String,
    /// Payload template (see the HTTP driver); default `{value}`.
    #[serde(default = "value_t")]
    pub payload: String,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub retain: bool,
    #[serde(default)]
    pub release: Option<f64>,
    /// Payloads for enumerated values (SG Ready states, modes), keyed like the HTTP
    /// profiles' `values`; other values use `payload`.
    #[serde(default)]
    pub values: std::collections::BTreeMap<String, String>,
    /// Messages published before each value (devices that must first be switched to
    /// external control).
    #[serde(default)]
    pub before: Vec<Publish>,
    /// Messages published on release after the release value (back to the device's own
    /// mode).
    #[serde(default)]
    pub on_release: Vec<Publish>,
}

/// One MQTT message of a profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publish {
    pub topic: String,
    pub payload: String,
}

fn value_t() -> String {
    "{value}".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MqttProfile {
    pub id: String,
    pub vendor: String,
    pub model: String,
    /// Replaced in topics by the configured device topic prefix.
    #[serde(default)]
    pub prefix_placeholder: Option<String>,
    /// Further products this profile covers ("Brand Model").
    #[serde(default)]
    pub products: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub quirks: Vec<String>,
    /// A message the device needs regularly to stay under external control.
    #[serde(default)]
    pub heartbeat: Option<Heartbeat>,
    pub assets: Vec<ProfileAsset>,
    #[serde(default)]
    pub read: Vec<TopicRead>,
    #[serde(default)]
    pub control: Vec<TopicControl>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heartbeat {
    #[serde(with = "openhems_model::asset::humantime_secs")]
    pub every: core::time::Duration,
    pub topic: String,
    #[serde(default = "one_t")]
    pub payload: String,
}

fn one_t() -> String {
    "1".into()
}

pub fn parse_payload(p: &[u8], pointer: Option<&str>) -> Option<f64> {
    let s = core::str::from_utf8(p).ok()?.trim();
    if let Some(ptr) = pointer {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        return pointer_number(&v, ptr);
    }
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" => Some(1.0),
        "off" | "false" => Some(0.0),
        _ => s.parse().ok(),
    }
}

pub struct MqttDriver {
    pub profile: MqttProfile,
    conn: Option<Connection>,
    broker: Broker,
    prefix: String,
}

impl MqttDriver {
    pub fn new(profile: MqttProfile, broker: Broker, prefix: &str) -> Self {
        Self {
            profile,
            conn: None,
            broker,
            prefix: prefix.to_owned(),
        }
    }

    fn topic(&self, t: &str) -> String {
        match &self.profile.prefix_placeholder {
            Some(ph) => t.replace(ph.as_str(), &self.prefix),
            None => t.to_owned(),
        }
    }

    fn asset_of(&self, k: &Option<String>) -> String {
        k.clone().unwrap_or_else(|| self.profile.assets[0].key.clone())
    }
}

#[async_trait]
impl Driver for MqttDriver {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.profile.vendor.clone(),
            model: self.profile.model.clone(),
            serial: None,
            firmware: None,
            assets: self
                .profile
                .assets
                .iter()
                .map(|a| AssetDescription {
                    key: a.key.clone(),
                    kind: a.kind,
                    capabilities: self
                        .profile
                        .read
                        .iter()
                        .filter(|r| self.asset_of(&r.asset) == a.key)
                        .map(|r| Capability::Reads(r.channel))
                        .chain(
                            self.profile
                                .control
                                .iter()
                                .filter(|c| self.asset_of(&c.asset) == a.key)
                                .map(|c| Capability::Accepts(c.control)),
                        )
                        .collect(),
                })
                .collect(),
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let subs = self.profile.read.iter().map(|r| self.topic(&r.topic)).collect();
        self.conn = Some(Connection::start(&self.broker, subs));
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let conn = self
            .conn
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        let mut out = Vec::new();
        for r in &self.profile.read {
            let Some((p, at)) = conn.retained.get(&self.topic(&r.topic)) else {
                continue;
            };
            let text = core::str::from_utf8(&p).unwrap_or("").trim().trim_matches('"');
            let flag = if !r.true_when_text.is_empty() {
                Some(r.true_when_text.iter().any(|t| t.eq_ignore_ascii_case(text)))
            } else if !r.false_when_text.is_empty() {
                Some(!r.false_when_text.iter().any(|t| t.eq_ignore_ascii_case(text)))
            } else {
                None
            };
            let parsed = match flag {
                Some(b) => Some(f64::from(u8::from(b))),
                None => parse_payload(&p, r.pointer.as_deref()),
            };
            let Some(mut x) = parsed else {
                continue;
            };
            x = x * r.scale + r.offset;
            if r.negate {
                x = -x;
            }
            let asset = self.asset_of(&r.asset);
            if r.add
                && let Some(prev) = out
                    .iter_mut()
                    .rev()
                    .find(|u: &&mut ChannelUpdate| u.asset == asset && u.channel == r.channel)
                && let Some(p) = prev.value.as_f64()
            {
                prev.value = channel_value(r.channel, p + x, None);
                prev.at = prev.at.max(at);
                continue;
            }
            let mut u = ChannelUpdate::new(
                asset,
                r.channel,
                channel_value(r.channel, x, None),
                at.min(cx.now()),
            );
            u.at = at;
            out.push(u);
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let conn = self
            .conn
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        let def = self
            .profile
            .control
            .iter()
            .find(|c| c.control == control && self.asset_of(&c.asset) == asset)
            .ok_or_else(|| Error::Unsupported(format!("{asset}: {control}")))?;
        let key = match value {
            Value::Text(t) => Some(t.clone()),
            Value::Bool(b) => Some(b.to_string()),
            Value::SgReady(s) => Some(s.number().to_string()),
            Value::Number(n) if n.fract() == 0.0 => Some(format!("{}", *n as i64)),
            _ => None,
        };
        let payload = match key.and_then(|k| def.values.get(&k)) {
            Some(p) => p.clone(),
            None => {
                let x = match value {
                    Value::Soc(s) => Some(s.as_percent()),
                    v => v.as_f64(),
                }
                .ok_or_else(|| Error::Unsupported(format!("value {value}")))?;
                crate::http_json::fill(&def.payload, x / def.scale)
            }
        };
        for m in &def.before {
            conn.client
                .publish(
                    self.topic(&m.topic),
                    QoS::AtLeastOnce,
                    false,
                    m.payload.clone().into_bytes(),
                )
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
        }
        conn.client
            .publish(
                self.topic(&def.topic),
                QoS::AtLeastOnce,
                def.retain,
                payload.into_bytes(),
            )
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        // MQTT gives no synchronous read-back; the next poll shows the state.
        Ok(outcome(value, None, 0.0))
    }

    fn keepalive_interval(&self) -> Option<core::time::Duration> {
        self.profile.heartbeat.as_ref().map(|h| h.every)
    }

    async fn keepalive(&mut self, _cx: &DriverCx) -> Result<()> {
        let (Some(h), Some(conn)) = (&self.profile.heartbeat, self.conn.as_ref()) else {
            return Ok(());
        };
        conn.client
            .publish(
                self.topic(&h.topic),
                QoS::AtLeastOnce,
                false,
                h.payload.clone().into_bytes(),
            )
            .await
            .map_err(|e| Error::Connect(e.to_string()))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        let Some(conn) = self.conn.as_ref() else {
            return Ok(());
        };
        for def in &self.profile.control {
            if let Some(v) = def.release {
                let payload = crate::http_json::fill(&def.payload, v / def.scale);
                let _ = conn
                    .client
                    .publish(
                        self.topic(&def.topic),
                        QoS::AtLeastOnce,
                        def.retain,
                        payload.into_bytes(),
                    )
                    .await;
            }
            for m in &def.on_release {
                let _ = conn
                    .client
                    .publish(
                        self.topic(&m.topic),
                        QoS::AtLeastOnce,
                        false,
                        m.payload.clone().into_bytes(),
                    )
                    .await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads() {
        assert_eq!(parse_payload(b"ON", None), Some(1.0));
        assert_eq!(parse_payload(b" 12.5 ", None), Some(12.5));
        assert_eq!(
            parse_payload(br#"{"ENERGY":{"Power":230}}"#, Some("/ENERGY/Power")),
            Some(230.0)
        );
        let p: MqttProfile = toml::from_str(
            r#"
            id = "t"
            vendor = "x"
            model = "y"
            prefix_placeholder = "%prefix%"
            [[assets]]
            key = "plug"
            kind = "load"
            [[read]]
            channel = "power"
            topic = "tele/%prefix%/SENSOR"
            pointer = "/ENERGY/Power"
            [[control]]
            control = "switch"
            topic = "cmnd/%prefix%/POWER"
            payload = "{ONOFF}"
            "#,
        )
        .unwrap();
        let d = MqttDriver::new(
            p,
            Broker {
                host: "localhost".into(),
                port: 1883,
                username: None,
                password: None,
                client_id: "t".into(),
                tls: false,
                insecure: false,
            },
            "plug1",
        );
        assert_eq!(d.topic("cmnd/%prefix%/POWER"), "cmnd/plug1/POWER");
    }
}
