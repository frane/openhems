//! Bosch and Buderus heating appliances behind a KM200-family or iCom gateway on the local
//! network, such as the Bosch Compress 6000 heat pump.
//!
//! `GET http://<gateway>/<path>` with the user agent `TeleHeater` answers base64 of an
//! AES-256-ECB ciphertext (zero padded) of JSON `{type, value, unitOfMeasure, ...}`. The key
//! is MD5(gateway password + magic) followed by MD5(magic + private password); the gateway
//! password is printed on the device (dashes left out), the private password is set in the
//! vendor app. A write POSTs the encrypted `{"value": ...}` to the same path.
//!
//! Points: `system/sensors/temperatures/outdoor_t1`, `heatSources/actualSupplyTemperature`,
//! `heatSources/returnTemperature`, `dhwCircuits/dhw1/actualTemp` (°C),
//! `dhwCircuits/dhw1/charge` (`start` / `stop`: one extra hot water charge).

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use async_trait::async_trait;
use base64::Engine;
use md5::{Digest, Md5};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, SgReady, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

const MAGIC: [u8; 32] = [
    0x86, 0x78, 0x45, 0xE9, 0x7C, 0x4E, 0x29, 0xDC, 0xE5, 0x22, 0xB9, 0xA7, 0xD3, 0xA3, 0xE0, 0x7B, 0x15,
    0x2B, 0xFF, 0xAD, 0xDD, 0xBE, 0xD7, 0xF5, 0xFF, 0xD8, 0x42, 0xE9, 0x89, 0x5A, 0xD1, 0xE4,
];

const POINTS: [(&str, TempRole); 4] = [
    ("system/sensors/temperatures/outdoor_t1", TempRole::Outdoor),
    ("heatSources/actualSupplyTemperature", TempRole::Flow),
    ("heatSources/returnTemperature", TempRole::Return),
    ("dhwCircuits/dhw1/actualTemp", TempRole::HotWater),
];
const CHARGE: &str = "dhwCircuits/dhw1/charge";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Km200Config {
    pub host: String,
    /// Gateway password from the sticker.
    pub gateway_password: String,
    /// Private password set in the vendor app.
    pub password: String,
}

pub struct Km200 {
    cfg: Km200Config,
    key: [u8; 32],
    charging: bool,
}

pub fn key(gateway_password: &str, private_password: &str) -> [u8; 32] {
    let gw: String = gateway_password
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .collect();
    let mut a = Md5::new();
    a.update(gw.as_bytes());
    a.update(MAGIC);
    let mut b = Md5::new();
    b.update(MAGIC);
    b.update(private_password.as_bytes());
    let mut k = [0u8; 32];
    k[..16].copy_from_slice(&a.finalize());
    k[16..].copy_from_slice(&b.finalize());
    k
}

pub fn encrypt(key: &[u8; 32], text: &str) -> String {
    let c = aes::Aes256::new(key.into());
    let mut d = text.as_bytes().to_vec();
    d.resize(d.len().div_ceil(16) * 16, 0);
    for b in d.chunks_mut(16) {
        c.encrypt_block(b.into());
    }
    base64::engine::general_purpose::STANDARD.encode(d)
}

pub fn decrypt(key: &[u8; 32], body: &str) -> Result<String> {
    let clean: String = body.split_whitespace().collect();
    let mut d = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .map_err(|_| Error::Config("KM200: answer is not encrypted as expected (passwords?)".into()))?;
    if d.is_empty() || d.len() % 16 != 0 {
        return Err(Error::Protocol("KM200: odd answer length".into()));
    }
    let c = aes::Aes256::new(key.into());
    for b in d.chunks_mut(16) {
        c.decrypt_block(b.into());
    }
    while d.last() == Some(&0) {
        d.pop();
    }
    let t = String::from_utf8(d).map_err(|_| Error::Config("KM200: wrong passwords".into()))?;
    if !t.trim_start().starts_with(['{', '[']) {
        return Err(Error::Config("KM200: wrong passwords".into()));
    }
    Ok(t)
}

impl Km200 {
    pub fn new(cfg: Km200Config) -> Self {
        let key = key(&cfg.gateway_password, &cfg.password);
        Self {
            cfg,
            key,
            charging: false,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.cfg.host.trim())
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<Option<Json>> {
        let r = cx
            .http
            .send(Request::get(self.url(path)).header("User-Agent", "TeleHeater"))
            .await?;
        if r.status == 404 || r.status == 403 {
            return Ok(None);
        }
        r.check()?;
        let t = decrypt(&self.key, &r.text())?;
        serde_json::from_str(&t)
            .map(Some)
            .map_err(|e| Error::Protocol(e.to_string()))
    }

    async fn set(&self, cx: &DriverCx, path: &str, value: &str) -> Result<()> {
        let mut r = Request::post(self.url(path))
            .header("User-Agent", "TeleHeater")
            .header("Content-Type", "application/json");
        r.body = Some(encrypt(&self.key, &serde_json::json!({ "value": value }).to_string()).into_bytes());
        cx.http.send(r).await?.check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Km200 {
    fn describe(&self) -> DeviceDescription {
        let mut caps: Vec<Capability> = POINTS
            .iter()
            .map(|(_, r)| Capability::Reads(Channel::Temperature(*r)))
            .collect();
        caps.push(Capability::Accepts(Control::SgReady));
        DeviceDescription {
            vendor: "Bosch / Buderus".into(),
            model: "Heating appliance (KM200 gateway)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.get(cx, "gateway/DateTime").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let mut out = Vec::new();
        for (path, role) in POINTS {
            if let Some(v) = self.get(cx, path).await?
                && let Some(t) = v.get("value").and_then(Json::as_f64)
            {
                out.push(ChannelUpdate::new(
                    "heat_pump",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    cx.now(),
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let Value::SgReady(s) = v else {
            return Err(Error::Unsupported(format!("{c} {v:?}")));
        };
        if c != Control::SgReady {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let start = matches!(s, SgReady::Recommended | SgReady::Forced);
        self.set(cx, CHARGE, if start { "start" } else { "stop" }).await?;
        self.charging = start;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.charging {
            self.set(cx, CHARGE, "stop").await?;
            self.charging = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let k = key("1234-5678-90ab-cdef", "secret");
        let e = encrypt(&k, r#"{"value":21.5}"#);
        assert_eq!(decrypt(&k, &e).unwrap(), r#"{"value":21.5}"#);
        assert!(decrypt(&key("x", "y"), &e).is_err());
    }
}
