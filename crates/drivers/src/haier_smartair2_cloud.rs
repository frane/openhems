//! Haier air conditioners on the SmartAir2 app through the Haier cloud, for units whose
//! Wi-Fi module no longer speaks the plain local protocol.
//!
//! Sign-in: `POST https://uhome.haieriot.net:7263/uhome/acbiz/login` (port 443 when 7263
//! refuses) with the app's `appKey`, `appId`, `appVersion` and `clientId` headers answers
//! `accessToken`; `…/device/v25/get_userDevlist` lists `cityListResult[].
//! roomDeviceResultList[].deviceList[]` (`id`, `type.typeIdentifier`). The regional
//! gateway (`gw-gea-<region>.haieriot.net`) names the broker port on TLS port 56815 (an
//! 8-byte header with the JSON length at bytes 6..8, then JSON with `port`). The broker
//! speaks MQTT 3.1 over TLS; the user name is `01` and an 8-digit nonce, the password the
//! hex of AES-128-CBC (key MD5 of the nonce, zero IV) over the length-prefixed salt
//! `haier_sdk`. Topics: `Client/<installation>/Business/Up|Down` (`boundDevs`) and
//! `User/<token>/…`.
//!
//! Units with a type identifier of up to 32 characters exchange the binary frames of the
//! local protocol (`Ext/Req/<id>` with `{type: "epp", data: base64}`, answers on
//! `Ext/Push`). Longer identifiers mark the attribute protocol: `Push/Dev/Attr/<id>` carries
//! `attrs` (`onOffStatus`, `targetTemperature`, `indoorTemperature`, …), `Req/Attr/W/<id>`
//! writes one attribute and `Req/Op/<id>` with `grSetDAC` sets all 32 arguments at once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use md5::Digest;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::haier_smartair2::{block, decode, encode, frame};
use crate::mqtt31::{self, Client};

const LOGIN_HOST: &str = "uhome.haieriot.net";
const LOGIN_PORTS: [u16; 2] = [7263, 443];
const APP_KEY: &str = "c403cbfc780dd8a0ab68784bb6d3023b";
const APP_ID: &str = "MB-HKQHWBB-0001";
const APP_VERSION: &str = "3.2.1";
const REST_CLIENT_ID: &str = "4BC6E2ADBF06AD33FA18AC1190F3DED9";
const MASTER_GW_PORT: u16 = 56815;
/// The access token is short-lived; the session is renewed after this.
const SESSION_MAX: Duration = Duration::from_secs(30 * 60);

/// The 32 arguments of `grSetDAC`, in order.
pub const V3_ARGUMENTS: [&str; 32] = [
    "targetTemperature",
    "windDirectionVertical",
    "operationMode",
    "specialMode",
    "windSpeed",
    "energySavePeriod",
    "tempUnit",
    "pmvStatus",
    "intelligenceStatus",
    "halfDegreeSettingStatus",
    "screenDisplayStatus",
    "10degreeHeatingStatus",
    "echoStatus",
    "lockStatus",
    "silentSleepStatus",
    "muteStatus",
    "rapidMode",
    "electricHeatingStatus",
    "healthMode",
    "onOffStatus",
    "targetHumidity",
    "humanSensingStatus",
    "windDirectionHorizontal",
    "cloudFilterChangeFlag",
    "cleaningTimeStatus",
    "energySavingStatus",
    "lightStatus",
    "selfCleaningStatus",
    "ch2oCleaningStatus",
    "pm2p5CleaningStatus",
    "humidificationStatus",
    "freshAirStatus",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HaierSmartAir2CloudConfig {
    pub username: String,
    pub password: String,
    /// `eu`, `us` or `sg`.
    #[serde(default = "eu")]
    pub region: String,
    /// Device ID from the app; the first air conditioner of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
}

fn eu() -> String {
    "eu".into()
}

/// MQTT user name and password: `01` + nonce, hex(AES-128-CBC(MD5(nonce), salt)).
pub fn mqtt_auth(nonce: &str) -> (String, String) {
    let key: [u8; 16] = md5::Md5::digest(nonce.as_bytes()).into();
    let salt = b"haier_sdk";
    let mut pt = [0u8; 16];
    pt[..2].copy_from_slice(&(salt.len() as u16).to_be_bytes());
    pt[2..2 + salt.len()].copy_from_slice(salt);
    let ct = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &[0u8; 16].into())
        .encrypt_padded_vec_mut::<NoPadding>(&pt);
    let hex: String = ct.iter().map(|b| format!("{b:02x}")).collect();
    (format!("01{nonce}"), hex)
}

/// The `grSetDAC` arguments after `changes`; `None` when the unit has not reported all.
pub fn grsetdac_args(attrs: &HashMap<String, String>, changes: &[(&str, String)]) -> Option<Json> {
    let mut out = Vec::new();
    for k in V3_ARGUMENTS {
        let v = changes
            .iter()
            .find(|(c, _)| *c == k)
            .map(|(_, v)| v.clone())
            .or_else(|| attrs.get(k).cloned())
            .or_else(|| {
                matches!(k, "cloudFilterChangeFlag" | "cleaningTimeStatus").then(|| "false".to_owned())
            })?;
        let v = if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
            v.to_ascii_lowercase()
        } else {
            v
        };
        out.push(json!({ k: v }));
    }
    Some(Json::Array(out))
}

struct Session {
    client: Client,
    token: String,
    since: Instant,
}

pub struct HaierSmartAir2Cloud {
    cfg: HaierSmartAir2CloudConfig,
    state_file: PathBuf,
    session: Option<Session>,
    device: Option<(String, bool)>,
    frame_block: Option<Vec<u8>>,
    attrs: HashMap<String, String>,
    sn: u64,
}

impl HaierSmartAir2Cloud {
    pub fn new(cfg: HaierSmartAir2CloudConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg.username.chars().filter(char::is_ascii_alphanumeric).collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("haier-smartair2-{tag}.json")),
            cfg,
            session: None,
            device: None,
            frame_block: None,
            attrs: HashMap::new(),
            sn: 100,
        }
    }

    /// The installation's gateway client ID (32 hex digits), kept across restarts.
    fn installation(&self) -> String {
        if let Some(t) = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
            .and_then(|v| v.get("client_id")?.as_str().map(str::to_owned))
        {
            return t;
        }
        let id = format!("{:032x}", rand::random::<u128>());
        if let Some(d) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&self.state_file, json!({"client_id": id}).to_string());
        id
    }

    fn gateway(&self) -> String {
        let r = self.cfg.region.trim().to_ascii_lowercase();
        let r = match r.as_str() {
            "us" | "sg" => r,
            _ => "euro".into(),
        };
        format!("gw-gea-{r}.haieriot.net")
    }

    async fn rest(cx: &DriverCx, path: &str, body: &Json, token: Option<&str>) -> Result<Json> {
        let mut last = None;
        for port in LOGIN_PORTS {
            let mut req = Request::post(format!("https://{LOGIN_HOST}:{port}{path}"))
                .json(body)
                .header("appKey", APP_KEY)
                .header("appId", APP_ID)
                .header("appVersion", APP_VERSION)
                .header("clientId", REST_CLIENT_ID)
                .header("Accept", "application/json");
            if let Some(t) = token {
                req = req.header("accessToken", t);
            }
            match cx.http.send(req).await {
                Ok(r) => return Ok(r.json().unwrap_or(Json::Null)),
                Err(e) => last = Some(e),
            }
        }
        Err(last.map_or(Error::Timeout, |e| Error::Connect(e.to_string())))
    }

    async fn master_port(&self) -> Result<u16> {
        let gw = self.gateway();
        let j = json!({"protocolVers": "1.0.0", "clientId": self.installation(), "connType": "MqttUSdk",
            "svcVers": "0.0.0", "libVers": "0.0.0", "userAGpType": "UCP-MQTT-UACP", "userAGpVers": "1.2.0"})
        .to_string();
        let mut hdr = [0u8; 8];
        hdr[1] = 1;
        hdr[2..4].copy_from_slice(&1u16.to_be_bytes());
        hdr[6..8].copy_from_slice(&(j.len() as u16).to_be_bytes());
        let mut s = mqtt31::tls(&gw, MASTER_GW_PORT).await?;
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        s.write_all(&hdr).await.map_err(io)?;
        s.write_all(j.as_bytes()).await.map_err(io)?;
        let mut h = [0u8; 8];
        tokio::time::timeout(Duration::from_secs(8), s.read_exact(&mut h))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        let mut body = vec![0u8; usize::from(u16::from_be_bytes([h[6], h[7]]))];
        tokio::time::timeout(Duration::from_secs(8), s.read_exact(&mut body))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(io)?;
        let v: Json = serde_json::from_slice(&body).map_err(|e| Error::Protocol(e.to_string()))?;
        v.get("port")
            .and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok()))
            .and_then(|p| u16::try_from(p).ok())
            .ok_or_else(|| Error::Protocol("Haier gateway: no broker port".into()))
    }

    async fn open(&mut self, cx: &DriverCx) -> Result<()> {
        if let Some(s) = &self.session
            && s.since.elapsed() < SESSION_MAX
        {
            return Ok(());
        }
        if let Some(s) = self.session.take() {
            s.client.close().await;
        }
        let login = json!({"loginId": self.cfg.username.trim(), "password": self.cfg.password,
            "accType": 0, "loginType": 2, "sequenceId": "20260101000000000000"});
        let r = Self::rest(cx, "/uhome/acbiz/login", &login, None).await?;
        let token = r
            .get("accessToken")
            .and_then(Json::as_str)
            .filter(|t| r.get("retCode").and_then(Json::as_str) == Some("00000") && !t.is_empty())
            .ok_or_else(|| Error::Config("Haier refused the user name or password".into()))?
            .to_owned();
        if self.device.is_none() {
            let body = json!({"get_devlist_info": {"sctx": {"appId": APP_ID, "appVersion": APP_VERSION,
                "clientId": REST_CLIENT_ID}}});
            let d = Self::rest(cx, "/uhome/acbiz/device/v25/get_userDevlist", &body, Some(&token)).await?;
            let want = self.cfg.device_id.clone().unwrap_or_default();
            let found = d
                .get("cityListResult")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .flat_map(|c| {
                    c.get("roomDeviceResultList")
                        .and_then(Json::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .flat_map(|r| {
                    r.get("deviceList")
                        .and_then(Json::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .filter_map(|d| {
                    let id = d.get("id")?.as_str()?.to_ascii_uppercase();
                    let ty = d
                        .pointer("/type/typeIdentifier")
                        .and_then(Json::as_str)
                        .unwrap_or_default();
                    Some((id, ty.len() > 32))
                })
                .find(|(id, _)| want.trim().is_empty() || id.eq_ignore_ascii_case(want.trim()))
                .ok_or_else(|| Error::Config("no air conditioner in the Haier account".into()))?;
            self.device = Some(found);
        }
        let port = self.master_port().await?;
        let nonce: String = (0..8)
            .map(|_| char::from(b'0' + rand::random::<u8>() % 10))
            .collect();
        let (user, pass) = mqtt_auth(&nonce);
        let id = format!("OH{:016X}", rand::random::<u64>());
        let mut client = Client::connect(&self.gateway(), port, &id, &user, &pass).await?;
        let inst = self.installation();
        client
            .subscribe(&[
                &format!("Client/{inst}/Business/Down"),
                &format!("User/{token}/#"),
            ])
            .await?;
        self.sn += 1;
        let data =
            base64::engine::general_purpose::STANDARD.encode(json!({"sn": self.sn.to_string()}).to_string());
        client
            .publish(
                &format!("Client/{inst}/Business/Up"),
                json!({"type": "boundDevs", "data": data, "tokens": [token]})
                    .to_string()
                    .as_bytes(),
            )
            .await?;
        self.session = Some(Session {
            client,
            token,
            since: Instant::now(),
        });
        Ok(())
    }

    /// Reads messages for `within` or until `done` holds; returns the error number of a
    /// command answer with serial `sn`, if one came.
    async fn pump(
        &mut self,
        within: Duration,
        sn: Option<String>,
        done: impl Fn(&Self) -> bool,
    ) -> Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + within;
        let dev = self.device.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() || done(self) {
                return Ok(None);
            }
            let Some(s) = self.session.as_mut() else {
                return Err(Error::Connect("Haier: no session".into()));
            };
            let (t, flags, body) = match s.client.read(left).await {
                Ok(p) => p,
                Err(Error::Timeout) => return Ok(None),
                Err(e) => {
                    self.session = None;
                    return Err(e);
                }
            };
            if t != 3 {
                continue;
            }
            let Some((topic, payload)) = mqtt31::publish_parts(flags, &body) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Json>(&payload) else {
                continue;
            };
            let from = topic.rsplit('/').next().unwrap_or_default().to_ascii_uppercase();
            if (topic.contains("/Resp/Attr/W/") || topic.contains("/Resp/Op/"))
                && from == dev
                && sn.as_deref() == v.get("sn").and_then(Json::as_str)
            {
                return Ok(Some(
                    v.get("errNo")
                        .map(|e| e.to_string().trim_matches('"').to_owned())
                        .unwrap_or_default(),
                ));
            }
            if v.get("event").and_then(Json::as_str) == Some("invalidToken") {
                if let Some(s) = self.session.take() {
                    s.client.close().await;
                }
                return Err(Error::Connect("Haier: the session token expired".into()));
            }
            if from != dev {
                continue;
            }
            if v.get("type").and_then(Json::as_str) == Some("epp")
                && let Some(f) = v
                    .get("data")
                    .and_then(Json::as_str)
                    .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok())
                && f.len() >= 12
                && (f[9] == 0x02 || f[9] == 0x06)
                && let Some(b) = block(&f)
            {
                self.frame_block = Some(b.to_vec());
            }
            if topic.contains("/Push/Dev/Attr/") {
                for item in v.get("attrs").and_then(Json::as_array).into_iter().flatten() {
                    for (k, x) in item.as_object().into_iter().flatten() {
                        let s = match x {
                            Json::String(s) => s.clone(),
                            Json::Number(_) | Json::Bool(_) => x.to_string(),
                            _ => continue,
                        };
                        self.attrs.insert(k.clone(), s);
                    }
                }
            }
        }
    }

    async fn publish(&mut self, path: &str, payload: Json) -> Result<()> {
        let dev = self.device.as_ref().map(|d| d.0.clone()).unwrap_or_default();
        let s = self
            .session
            .as_mut()
            .ok_or_else(|| Error::Connect("Haier: no session".into()))?;
        let topic = format!("User/{}/{path}/{dev}", s.token);
        if let Err(e) = s.client.publish(&topic, payload.to_string().as_bytes()).await {
            self.session = None;
            return Err(e);
        }
        Ok(())
    }

    async fn send_frame(&mut self, f: &[u8]) -> Result<()> {
        self.sn += 1;
        let data = base64::engine::general_purpose::STANDARD.encode(f);
        self.publish(
            "Ext/Req",
            json!({"sn": self.sn.to_string(), "type": "epp", "data": data}),
        )
        .await
    }

    fn v3(&self) -> bool {
        self.device.as_ref().is_some_and(|d| d.1)
    }

    async fn refresh(&mut self, cx: &DriverCx) -> Result<()> {
        self.open(cx).await?;
        if self.v3() {
            self.pump(Duration::from_secs(3), None, |_| false).await?;
        } else {
            self.frame_block = None;
            self.send_frame(&frame(0x01, [0x4D, 0x01], &[])).await?;
            self.pump(Duration::from_secs(8), None, |s| s.frame_block.is_some())
                .await?;
        }
        if let Some(s) = self.session.as_mut() {
            let _ = s.client.ping().await;
        }
        Ok(())
    }

    /// Sends a V3 command and waits for its answer.
    async fn v3_command(&mut self, path: &str, mut payload: Json) -> Result<()> {
        self.sn += 1;
        let sn = self.sn.to_string();
        payload["sn"] = json!(sn);
        self.publish(path, payload).await?;
        match self.pump(Duration::from_secs(10), Some(sn), |_| false).await? {
            Some(e) if e == "0" => Ok(()),
            Some(e) => Err(Error::Protocol(format!("Haier refused the command (errNo {e})"))),
            None => Err(Error::Timeout),
        }
    }
}

#[async_trait]
impl Driver for HaierSmartAir2Cloud {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Haier".into(),
            model: "Air conditioner (SmartAir2 cloud)".into(),
            serial: self.device.as_ref().map(|d| d.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.open(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.refresh(cx).await?;
        let now = cx.now();
        let (on, room) = if self.v3() {
            let on = self
                .attrs
                .get("onOffStatus")
                .map(|v| v.eq_ignore_ascii_case("true") || v == "1");
            let room = self
                .attrs
                .get("indoorTemperature")
                .and_then(|t| t.parse::<f64>().ok());
            (on, room)
        } else {
            match self.frame_block.as_deref().and_then(|b| decode(false, b)) {
                Some((on, _, room)) => (Some(on), room),
                None => (None, None),
            }
        };
        let mut out = Vec::new();
        if let Some(on) = on {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(on),
                now,
            ));
        }
        if let Some(t) = room {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let setpoint = match c {
            Control::Switch => None,
            Control::TemperatureSetpoint(TempRole::Room) => Some(
                v.as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?
                    .round()
                    .clamp(16.0, 30.0),
            ),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.refresh(cx).await?;
        if self.v3() {
            match setpoint {
                None => {
                    let on = if v.as_bool().unwrap_or(false) {
                        "true"
                    } else {
                        "false"
                    };
                    self.v3_command("Req/Attr/W", json!({"attr": "onOffStatus", "value": on}))
                        .await?;
                }
                Some(t) => {
                    let args = grsetdac_args(&self.attrs, &[("targetTemperature", format!("{t:.0}"))])
                        .ok_or_else(|| {
                            Error::Protocol("Haier: the unit has not reported all its settings yet".into())
                        })?;
                    self.v3_command("Req/Op", json!({"op": "grSetDAC", "args": args}))
                        .await?;
                }
            }
        } else {
            let b = self
                .frame_block
                .clone()
                .ok_or_else(|| Error::Protocol("Haier: no status from the unit".into()))?;
            let f = match setpoint {
                None => encode(false, &b, Some(v.as_bool().unwrap_or(false)), None),
                Some(t) => encode(false, &b, None, Some(t)),
            };
            self.send_frame(&f).await?;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if let Some(s) = self.session.take() {
            s.client.close().await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_and_arguments() {
        let (u, p) = mqtt_auth("12345678");
        assert_eq!(u, "0112345678");
        assert_eq!(p.len(), 32);
        let mut attrs: HashMap<String, String> = V3_ARGUMENTS
            .iter()
            .map(|k| ((*k).to_owned(), "0".to_owned()))
            .collect();
        attrs.insert("onOffStatus".into(), "True".into());
        attrs.remove("cleaningTimeStatus");
        let a = grsetdac_args(&attrs, &[("targetTemperature", "24".into())]).unwrap();
        assert_eq!(a[0], json!({"targetTemperature": "24"}));
        assert_eq!(a[19], json!({"onOffStatus": "true"}));
        assert_eq!(a[24], json!({"cleaningTimeStatus": "false"}));
        attrs.remove("lockStatus");
        assert!(grsetdac_args(&attrs, &[]).is_none());
    }
}
