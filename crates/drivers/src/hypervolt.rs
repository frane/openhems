//! Hypervolt chargers through the Hypervolt cloud. Sign-in with the app's e-mail and
//! password at Hypervolt's identity server (Keycloak, realm `retail-customers`) with the
//! OAuth client ID the household enters; `GET /users/me?includes=chargers` names the
//! charger. Live values and commands go over the WebSocket
//! `wss://api.hypervolt.co.uk/ws/charger/<id>/sync` (JSON-RPC: `login` with the token,
//! `sync.snapshot`, `sync.apply`). The charger pushes `get.session` (charging, ev_power in
//! W, true_milli_amps, voltage, watt_hours) and `get.pilot_status` (A no vehicle, B
//! connected, C charging); the session energy is not used. `sync.apply` with `release` stops or allows charging,
//! `max_current` (mA) sets the current.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HypervoltConfig {
    pub username: String,
    pub password: String,
    /// OAuth client ID at Hypervolt's identity server.
    pub client_id: String,
    /// The charger; the account's first when empty.
    #[serde(default)]
    pub charger_id: String,
}

const TOKEN: &str = "https://kc.prod.hypervolt.co.uk/realms/retail-customers/protocol/openid-connect/token";
const API: &str = "https://api.hypervolt.co.uk";

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct Hypervolt {
    cfg: HypervoltConfig,
    token: Option<(String, String, Instant, u64)>,
    ws: Option<Ws>,
    next_id: u64,
    /// Latest session values and pilot state.
    state: Map<String, Json>,
}

/// Merges a pushed message into the state.
pub fn merge(state: &mut Map<String, Json>, msg: &Json) {
    let method = msg.get("method").and_then(Json::as_str).unwrap_or("");
    let body = msg.get("params").or_else(|| msg.get("result"));
    let Some(body) = body else { return };
    if matches!(method, "get.session" | "get.pilot_status" | "") || method.starts_with("sync.") {
        let items: Vec<&Json> = match body {
            Json::Array(a) => a.iter().collect(),
            o => vec![o],
        };
        for it in items {
            if let Some(o) = it.as_object() {
                for (k, v) in o {
                    state.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

/// Channel updates from the state.
pub fn updates(s: &Map<String, Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let f = |k: &str| s.get(k).and_then(Json::as_f64);
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    let power = f("ev_power").or_else(|| Some(f("true_milli_amps")? / 1000.0 * f("voltage")?));
    if let Some(w) = power {
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(p) = s.get("pilot_status").and_then(Json::as_str) {
        push(Channel::VehicleConnected, Value::Bool(p == "B" || p == "C"));
    }
    if let Some(c) = s.get("charging").and_then(Json::as_bool) {
        push(Channel::Active, Value::Bool(c));
    }
    out
}

impl Hypervolt {
    pub fn new(cfg: HypervoltConfig) -> Self {
        Self {
            cfg,
            token: None,
            ws: None,
            next_id: 1,
            state: Map::new(),
        }
    }

    async fn token(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some((t, _, at, ttl)) = &self.token
            && at.elapsed() < Duration::from_secs(ttl.saturating_sub(60))
        {
            return Ok(t.clone());
        }
        let refresh = self.token.as_ref().map(|(_, r, _, _)| r.clone());
        let mut v: Option<Json> = None;
        if let Some(rt) = refresh {
            let r = cx
                .http
                .send(Request::post(TOKEN).form(&[
                    ("client_id", self.cfg.client_id.as_str()),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", rt.as_str()),
                ]))
                .await?;
            if r.status == 200 {
                v = r.json().ok();
            }
        }
        let v = match v {
            Some(v) => v,
            None => {
                let r = cx
                    .http
                    .send(Request::post(TOKEN).form(&[
                        ("client_id", self.cfg.client_id.as_str()),
                        ("grant_type", "password"),
                        ("scope", "openid profile email offline_access"),
                        ("username", self.cfg.username.as_str()),
                        ("password", self.cfg.password.as_str()),
                    ]))
                    .await?;
                if (400..500).contains(&r.status) {
                    return Err(Error::Device(
                        "Hypervolt: e-mail, password or client ID not accepted".into(),
                    ));
                }
                r.check()?;
                r.json()?
            }
        };
        let t = v["access_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no access token".into()))?
            .to_owned();
        let rt = v["refresh_token"].as_str().unwrap_or_default().to_owned();
        let ttl = v["expires_in"].as_u64().unwrap_or(300);
        self.token = Some((t.clone(), rt, Instant::now(), ttl));
        Ok(t)
    }

    async fn charger(&mut self, cx: &DriverCx, token: &str) -> Result<String> {
        if !self.cfg.charger_id.is_empty() {
            return Ok(self.cfg.charger_id.clone());
        }
        let r = cx
            .http
            .send(Request::get(format!("{API}/users/me?includes=chargers")).bearer(token))
            .await?;
        r.check()?;
        let v: Json = r.json()?;
        let id = v
            .pointer("/chargers/0/id")
            .map(|x| match x {
                Json::String(s) => s.clone(),
                o => o.to_string(),
            })
            .ok_or_else(|| Error::Protocol("no charger in the Hypervolt account".into()))?;
        self.cfg.charger_id = id.clone();
        Ok(id)
    }

    async fn send(&mut self, method: &str, params: Option<Json>) -> Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        let mut m = json!({"id": id.to_string(), "method": method});
        if let Some(p) = params {
            m["params"] = p;
        }
        let ws = self
            .ws
            .as_mut()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        if let Err(e) = ws.send(Message::text(m.to_string())).await {
            self.ws = None;
            return Err(Error::Connect(e.to_string()));
        }
        Ok(())
    }

    async fn open(&mut self, cx: &DriverCx) -> Result<()> {
        let token = self.token(cx).await?;
        let id = self.charger(cx, &token).await?;
        let mut req = format!("wss://api.hypervolt.co.uk/ws/charger/{id}/sync")
            .into_client_request()
            .map_err(|e| Error::Connect(e.to_string()))?;
        req.headers_mut()
            .insert("Origin", "https://hypervolt.co.uk".parse().expect("header"));
        let (ws, _) = tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        self.ws = Some(ws);
        self.send("login", Some(json!({"token": token, "version": 3})))
            .await?;
        self.send("sync.snapshot", None).await?;
        self.drain(Duration::from_secs(3)).await
    }

    /// Takes in what the charger has pushed, waiting up to `wait` for the first message.
    async fn drain(&mut self, wait: Duration) -> Result<()> {
        let mut wait = wait;
        loop {
            let Some(ws) = self.ws.as_mut() else { return Ok(()) };
            match tokio::time::timeout(wait, ws.next()).await {
                Err(_) => return Ok(()),
                Ok(None) | Ok(Some(Err(_))) => {
                    self.ws = None;
                    return Err(Error::Connect("Hypervolt connection closed".into()));
                }
                Ok(Some(Ok(Message::Text(t)))) => {
                    if let Ok(v) = serde_json::from_str::<Json>(&t) {
                        if v.pointer("/error/code").and_then(Json::as_u64) == Some(401) {
                            self.token = None;
                            self.ws = None;
                            return Err(Error::Device("Hypervolt refused the token".into()));
                        }
                        merge(&mut self.state, &v);
                    }
                }
                Ok(Some(Ok(_))) => {}
            }
            wait = Duration::from_millis(100);
        }
    }

    async fn apply_params(&mut self, cx: &DriverCx, p: Json) -> Result<()> {
        if self.ws.is_none() {
            self.open(cx).await?;
        }
        self.send("sync.apply", Some(p)).await?;
        self.drain(Duration::from_millis(500)).await
    }
}

#[async_trait]
impl Driver for Hypervolt {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Hypervolt".into(),
            model: "Charger (Hypervolt cloud)".into(),
            serial: (!self.cfg.charger_id.is_empty()).then(|| self.cfg.charger_id.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.open(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.ws.is_none() {
            self.open(cx).await?;
        } else {
            self.drain(Duration::from_millis(200)).await?;
        }
        if self
            .token
            .as_ref()
            .is_some_and(|(_, _, at, ttl)| at.elapsed() >= Duration::from_secs(ttl.saturating_sub(60)))
        {
            // Sign in again before the token runs out; the socket follows on the next poll.
            self.token(cx).await?;
        }
        Ok(updates(&self.state, cx.now()))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::Switch => {
                let on = value.as_bool().unwrap_or(false);
                self.apply_params(cx, json!({"release": !on})).await?;
            }
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    self.apply_params(cx, json!({"release": true})).await?;
                } else {
                    let ma = (a * 1000.0).round() as i64;
                    self.apply_params(cx, json!({"release": false, "max_current": ma}))
                        .await?;
                }
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.apply_params(cx, json!({"release": false, "max_current": 32000}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pushed_messages() {
        let mut s = Map::new();
        merge(
            &mut s,
            &json!({"jsonrpc":"2.0","id":"2","result":[{"lock_state":"unlocked"},{"max_current":32000}]}),
        );
        merge(
            &mut s,
            &json!({"method":"get.session","params":{"charging":true,"true_milli_amps":16000,"voltage":240,"watt_hours":1200}}),
        );
        merge(
            &mut s,
            &json!({"method":"get.pilot_status","params":{"pilot_status":"C"}}),
        );
        let u = updates(&s, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(3840.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::VehicleConnected && x.value == Value::Bool(true))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
    }
}
