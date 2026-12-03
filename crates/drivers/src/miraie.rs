//! Panasonic MirAIe air conditioners (India) through the MirAIe cloud.
//!
//! `POST https://auth.miraie.in/simplifi/v1/userManagement/login` with `{clientId,
//! email | mobile, password, scope: "an_<random>"}` answers `accessToken`. Requests to
//! `https://app.miraie.in/simplifi/v1` carry it as bearer: `GET homeManagement/homes`
//! (`spaces[].devices[]` with `deviceId`, `category` "AC"), `GET deviceManagement/devices/
//! <id>/mobile/status` (`acdc` on/off, `actmp` set point, `rmtmp` room temperature, as
//! text), `POST deviceManagement/control` with `{deviceId, control_params: {cnt: "an",
//! sid: "0", …}}`.
//!
//! With the unit's address set, status and commands go over the local network instead:
//! `deviceManagement/devices/deviceId/<id>` (or the home) names `udpControlKey` (AES-256)
//! and `udpControlIV`. Packets to UDP port 5001 (answers to port 5002) are TLV fields
//! (type, u16 length): 0 the device ID, 1 the request, 2 the answer, each AES-256-CBC over
//! zero-padded JSON (`{ki: 1, cnt: "an", sid: "1", …settings}`; the answer carries `ps`,
//! `actmp`, `rmtmp`).

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const LOGIN: &str = "https://auth.miraie.in/simplifi/v1/userManagement/login";
const API: &str = "https://app.miraie.in/simplifi/v1";
const CLIENT_ID: &str = "PBcMcfG19njNCL8AOgvRzIC8AjQa";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiraieConfig {
    /// E-mail address or mobile number.
    pub username: String,
    pub password: String,
    /// Device ID; the first air conditioner of the account when empty.
    #[serde(default)]
    pub device_id: Option<String>,
    /// Address of the unit for control over the local network; the cloud when empty.
    #[serde(default)]
    pub host: Option<String>,
}

/// Local key and IV of a unit.
#[derive(Clone)]
pub struct LocalKey {
    pub device_id: String,
    pub key: [u8; 32],
    pub iv: [u8; 16],
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn tlv(kind: u8, v: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend((v.len() as u16).to_be_bytes());
    out.extend_from_slice(v);
    out
}

/// A local request carrying `settings`.
pub fn local_request(k: &LocalKey, settings: &Json) -> Vec<u8> {
    use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
    let mut body = json!({"ki": 1, "cnt": "an", "sid": "1"});
    if let (Some(b), Some(s)) = (body.as_object_mut(), settings.as_object()) {
        for (key, v) in s {
            b.insert(key.clone(), v.clone());
        }
    }
    let mut raw = body.to_string().into_bytes();
    raw.resize(raw.len().div_ceil(16) * 16, 0);
    let ct = cbc::Encryptor::<aes::Aes256>::new(&k.key.into(), &k.iv.into())
        .encrypt_padded_vec_mut::<NoPadding>(&raw);
    let mut out = tlv(0, k.device_id.as_bytes());
    out.extend(tlv(1, &ct));
    out
}

/// The status in a local answer.
pub fn local_answer(k: &LocalKey, wire: &[u8]) -> Option<Json> {
    use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
    let (mut id, mut ct) = (None, None);
    let mut i = 0;
    while i + 3 <= wire.len() {
        let n = usize::from(u16::from_be_bytes([wire[i + 1], wire[i + 2]]));
        let v = wire.get(i + 3..i + 3 + n)?;
        match wire[i] {
            0 => id = Some(v),
            2 => ct = Some(v),
            _ => {}
        }
        i += 3 + n;
    }
    if id? != k.device_id.as_bytes() {
        return None;
    }
    let ct = ct.filter(|c| !c.is_empty() && c.len() % 16 == 0)?;
    let pt = cbc::Decryptor::<aes::Aes256>::new(&k.key.into(), &k.iv.into())
        .decrypt_padded_vec_mut::<NoPadding>(ct)
        .ok()?;
    let end = pt.iter().rposition(|b| *b != 0).map_or(0, |p| p + 1);
    let v: Json = serde_json::from_slice(&pt[..end]).ok()?;
    (v.get("ps").is_some() && v.get("actmp").is_some()).then_some(v)
}

/// Room temperature of `rmtmp`: plain values come in 0.5 °C steps; some firmware puts
/// other data in front and the whole degrees after the point ("128.25" is 25 °C).
pub fn room_temperature(v: &Json) -> Option<f64> {
    let x = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())?;
    let hundredths = (x * 100.0).round() as i64;
    let frac = hundredths.rem_euclid(100);
    let t = if frac == 0 || frac == 50 { x } else { frac as f64 };
    (t > 0.0 && t < 60.0).then_some(t)
}

fn num(v: &Json, k: &str) -> Option<f64> {
    let x = v.get(k)?;
    x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())
}

pub struct Miraie {
    cfg: MiraieConfig,
    token: String,
    device: Option<String>,
    home_keys: Option<(String, String)>,
    local: Option<LocalKey>,
}

impl Miraie {
    pub fn new(cfg: MiraieConfig) -> Self {
        Self {
            cfg,
            token: String::new(),
            device: None,
            home_keys: None,
            local: None,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<()> {
        let user = self.cfg.username.trim();
        let mut body = json!({"clientId": CLIENT_ID, "password": self.cfg.password,
            "scope": format!("an_{:032x}", rand::random::<u128>())});
        body[if user.contains('@') { "email" } else { "mobile" }] = json!(user);
        let r = cx.http.send(Request::post(LOGIN).json(&body)).await?;
        let v: Json = r.json().unwrap_or(Json::Null);
        self.token = v
            .get("accessToken")
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Config("MirAIe refused the sign-in".into()))?
            .to_owned();
        Ok(())
    }

    async fn call(&mut self, cx: &DriverCx, make: impl Fn() -> Request) -> Result<Json> {
        for attempt in 0..2 {
            if self.token.is_empty() || attempt == 1 {
                self.login(cx).await?;
            }
            let r = cx.http.send(make().bearer(&self.token)).await?;
            if r.status == 401 {
                continue;
            }
            r.check()?;
            return Ok(r.json().unwrap_or(Json::Null));
        }
        Err(Error::Config("MirAIe refused the session".into()))
    }

    async fn device(&mut self, cx: &DriverCx) -> Result<String> {
        if let Some(d) = &self.device {
            return Ok(d.clone());
        }
        let v = self
            .call(cx, || Request::get(format!("{API}/homeManagement/homes")))
            .await?;
        let want = self.cfg.device_id.clone().unwrap_or_default();
        let keys = |h: &Json| {
            Some((
                h.get("udpControlKey")?.as_str()?.to_owned(),
                h.get("udpControlIV")?.as_str()?.to_owned(),
            ))
        };
        let d = v
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|h| {
                let k = keys(h);
                h.get("spaces")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |s| (s, k.clone()))
            })
            .flat_map(|(s, k)| {
                s.get("devices")
                    .and_then(Json::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |d| (d, k.clone()))
            })
            .filter(|(d, _)| {
                d.get("category")
                    .and_then(Json::as_str)
                    .is_some_and(|c| c.eq_ignore_ascii_case("AC") || c.eq_ignore_ascii_case("ODMIRB-AC"))
            })
            .filter_map(|(d, k)| Some((d.get("deviceId").and_then(Json::as_str)?.to_owned(), k)))
            .find(|(d, _)| want.trim().is_empty() || d == want.trim())
            .ok_or_else(|| Error::Config("no air conditioner in the MirAIe account".into()))?;
        self.home_keys = d.1;
        self.device = Some(d.0.clone());
        Ok(d.0)
    }

    fn host(&self) -> Option<String> {
        self.cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_owned)
    }

    /// The unit's local key, fetched once from the cloud.
    async fn local_key(&mut self, cx: &DriverCx) -> Result<LocalKey> {
        if let Some(k) = &self.local {
            return Ok(k.clone());
        }
        let d = self.device(cx).await?;
        let id: String = url::form_urlencoded::byte_serialize(d.as_bytes()).collect();
        let v = self
            .call(cx, || {
                Request::get(format!("{API}/deviceManagement/devices/deviceId/{id}"))
            })
            .await?;
        let v = match v {
            Json::Array(a) => a
                .into_iter()
                .find(|x| x.get("deviceId").and_then(Json::as_str) == Some(d.as_str()))
                .unwrap_or(Json::Null),
            v => v,
        };
        let get = |k: &str| v.get(k).and_then(Json::as_str).map(str::to_owned);
        let (key, iv) = match (get("udpControlKey"), get("udpControlIV")) {
            (Some(k), Some(i)) => (k, i),
            _ => self
                .home_keys
                .clone()
                .ok_or_else(|| Error::Unsupported("this unit has no key for local control".into()))?,
        };
        let k = LocalKey {
            device_id: d,
            key: unhex::<32>(&key).ok_or_else(|| Error::Protocol("MirAIe: bad local key".into()))?,
            iv: unhex::<16>(&iv).ok_or_else(|| Error::Protocol("MirAIe: bad local IV".into()))?,
        };
        self.local = Some(k.clone());
        Ok(k)
    }

    /// One local exchange: sends `settings` (or a status request) and returns the status.
    async fn local(&mut self, cx: &DriverCx, settings: Json) -> Result<Json> {
        let host = self.host().ok_or_else(|| Error::Config("no address".into()))?;
        let k = self.local_key(cx).await?;
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let sock = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).map_err(io)?;
        sock.set_reuse_address(true).map_err(io)?;
        sock.set_broadcast(true).map_err(io)?;
        sock.set_nonblocking(true).map_err(io)?;
        sock.bind(&std::net::SocketAddr::from(([0, 0, 0, 0], 5002)).into())
            .map_err(io)?;
        let sock = tokio::net::UdpSocket::from_std(sock.into()).map_err(io)?;
        let peer = tokio::net::lookup_host((host.as_str(), 5001))
            .await
            .map_err(io)?
            .find(std::net::SocketAddr::is_ipv4)
            .ok_or_else(|| Error::Config(format!("cannot resolve {host}")))?;
        let req = local_request(&k, &settings);
        for _ in 0..3 {
            sock.send_to(&req, peer).await.map_err(io)?;
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut buf = vec![0u8; 65535];
            while let Ok(r) = tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
                let (n, from) = r.map_err(io)?;
                if from.ip() == peer.ip()
                    && let Some(v) = local_answer(&k, &buf[..n])
                {
                    return Ok(v);
                }
            }
        }
        Err(Error::Timeout)
    }
}

#[async_trait]
impl Driver for Miraie {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Panasonic".into(),
            model: "Air conditioner (MirAIe)".into(),
            serial: self.device.clone(),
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

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.device(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.host().is_some() {
            let v = self.local(cx, json!({})).await?;
            let now = cx.now();
            let mut out = Vec::new();
            if let Some(p) = v.get("ps").and_then(Json::as_str) {
                out.push(ChannelUpdate::new(
                    "aircon",
                    Channel::SwitchState,
                    Value::Bool(p == "on"),
                    now,
                ));
            }
            if let Some(t) = v.get("rmtmp").and_then(room_temperature) {
                out.push(ChannelUpdate::new(
                    "aircon",
                    Channel::Temperature(TempRole::Room),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
            return Ok(out);
        }
        let d = self.device(cx).await?;
        let id: String = url::form_urlencoded::byte_serialize(d.as_bytes()).collect();
        let v = self
            .call(cx, || {
                Request::get(format!("{API}/deviceManagement/devices/{id}/mobile/status"))
            })
            .await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = v.get("acdc").and_then(Json::as_str) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(p == "on"),
                now,
            ));
        }
        if let Some(t) = num(&v, "rmtmp") {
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
        let (k, val) = match c {
            Control::Switch => (
                "acdc",
                json!(if v.as_bool().unwrap_or(false) { "on" } else { "off" }),
            ),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                ("actmp", json!(format!("{:.1}", (t * 2.0).round() / 2.0)))
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        if self.host().is_some() {
            // Locally the power key is `ps`; the set point must lie within 16..30 °C.
            let (k, val) = match k {
                "acdc" => ("ps", val),
                _ => {
                    let t: f64 = val.as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                    ("actmp", json!(format!("{:.1}", t.clamp(16.0, 30.0))))
                }
            };
            let mut settings = json!({});
            settings[k] = val;
            self.local(cx, settings).await?;
            return Ok(ApplyOutcome::Applied { read_back: None });
        }
        let d = self.device(cx).await?;
        let mut params = json!({"cnt": "an", "sid": "0"});
        params[k] = val;
        let body = json!({"deviceId": d, "control_params": params});
        self.call(cx, || {
            Request::post(format!("{API}/deviceManagement/control")).json(&body)
        })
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
    fn local_frames() {
        let k = LocalKey {
            device_id: "dev1".into(),
            key: [7; 32],
            iv: [3; 16],
        };
        let req = local_request(&k, &json!({"ps": "on"}));
        assert_eq!(&req[..7], &[0, 0, 4, b'd', b'e', b'v', b'1']);
        assert_eq!(req[7], 1);
        // An answer is the request's ciphertext under type 2.
        let mut ans = req.clone();
        ans[7] = 2;
        let v = local_answer(&k, &ans);
        assert!(v.is_none(), "a request without actmp is no status");
        let full = local_request(&k, &json!({"ps": "on", "actmp": "24.0", "rmtmp": "128.25"}));
        let mut ans = full.clone();
        ans[7] = 2;
        let v = local_answer(&k, &ans).unwrap();
        assert_eq!(v["ps"], "on");
        assert_eq!(room_temperature(&v["rmtmp"]), Some(25.0));
        assert_eq!(room_temperature(&json!("24.5")), Some(24.5));
        assert_eq!(room_temperature(&json!("0.0")), None);
    }

    #[test]
    fn status_values() {
        let v = json!({"acdc": "on", "actmp": "24.0", "rmtmp": "27.5"});
        assert_eq!(num(&v, "rmtmp"), Some(27.5));
        assert_eq!(num(&v, "actmp"), Some(24.0));
    }
}
