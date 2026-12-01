//! AVM FRITZ!Box smart home (AHA HTTP interface): FRITZ!DECT plugs, FRITZ!Powerline and
//! the FRITZ!Smart Energy meter reader, read through the box.
//!
//! - Login with the PBKDF2 challenge (`login_sid.lua?version=2`, FRITZ!OS 7.24 and later).
//! - One `getdevicelistinfos` call per poll returns power (mW), energy (Wh), switch state
//!   and temperature (0.1 °C) of the device with the configured AIN.
//! - A session id expires after about 20 minutes without use; an invalid session answers
//!   403, after which OpenHEMS logs in again.

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Energy, Power, Temperature};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FritzConfig {
    /// Address of the FRITZ!Box, e.g. `fritz.box` or `192.168.178.1`.
    #[serde(default = "fritz_box")]
    pub host: String,
    #[serde(default)]
    pub username: Option<String>,
    pub password: String,
    /// Actor identification number from the device label (spaces are ignored).
    pub ain: String,
    /// `load` for plugs, `meter` or `grid` for the Smart Energy reader.
    #[serde(default = "load")]
    pub kind: AssetKind,
}

fn fritz_box() -> String {
    "fritz.box".into()
}
fn load() -> AssetKind {
    AssetKind::Load
}

pub struct Fritz {
    cfg: FritzConfig,
    base: String,
    ain: String,
    sid: Option<String>,
}

/// Values of one device in the device list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceState {
    pub present: bool,
    pub power_mw: Option<f64>,
    pub energy_wh: Option<f64>,
    pub switch_on: Option<bool>,
    pub temp_deci_c: Option<f64>,
}

impl Fritz {
    pub fn new(cfg: FritzConfig) -> Self {
        let base = if cfg.host.starts_with("http") {
            cfg.host.trim_end_matches('/').to_owned()
        } else {
            format!("http://{}", cfg.host)
        };
        let ain = cfg.ain.chars().filter(|c| !c.is_whitespace()).collect();
        Self {
            cfg,
            base,
            ain,
            sid: None,
        }
    }

    async fn login(&mut self, cx: &DriverCx) -> Result<String> {
        let r = cx
            .http
            .send(Request::get(format!("{}/login_sid.lua?version=2", self.base)))
            .await?;
        let body = r.text();
        let challenge = xml_text(&body, "Challenge").ok_or_else(|| Error::Protocol("no challenge".into()))?;
        let user = match &self.cfg.username {
            Some(u) => u.clone(),
            None => xml_text(&body, "User").unwrap_or_default(),
        };
        let response = pbkdf2_response(&challenge, &self.cfg.password).ok_or_else(|| {
            Error::Protocol("FRITZ!OS too old for PBKDF2 login (7.24 or later needed)".into())
        })?;
        let r = cx
            .http
            .send(Request::get(format!(
                "{}/login_sid.lua?version=2&username={}&response={}",
                self.base,
                urlencode(&user),
                response
            )))
            .await?;
        let sid = xml_text(&r.text(), "SID").unwrap_or_default();
        if sid.is_empty() || sid.chars().all(|c| c == '0') {
            return Err(Error::Device("FRITZ!Box rejected the login".into()));
        }
        self.sid = Some(sid.clone());
        Ok(sid)
    }

    async fn command(&mut self, cx: &DriverCx, cmd: &str, ain: bool) -> Result<String> {
        for attempt in 0..2 {
            let sid = match &self.sid {
                Some(s) => s.clone(),
                None => self.login(cx).await?,
            };
            let mut url = format!(
                "{}/webservices/homeautoswitch.lua?switchcmd={cmd}&sid={sid}",
                self.base
            );
            if ain {
                url.push_str(&format!("&ain={}", self.ain));
            }
            let r = cx.http.send(Request::get(url)).await?;
            if r.status == 403 && attempt == 0 {
                self.sid = None;
                continue;
            }
            if r.status >= 400 {
                return Err(Error::Protocol(format!("{cmd}: HTTP {}", r.status)));
            }
            return Ok(r.text());
        }
        Err(Error::Device("session refused".into()))
    }

    fn key(&self) -> &'static str {
        match self.cfg.kind {
            AssetKind::Grid => "grid",
            AssetKind::Meter => "meter",
            _ => "plug",
        }
    }
}

/// The text of the first `<tag>…</tag>` in a document.
fn xml_text(doc: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = doc.find(&open)? + open.len();
    let end = doc[start..].find(&format!("</{tag}>"))? + start;
    Some(doc[start..end].trim().to_owned())
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    // One block is enough for a 32-byte key.
    let mac = |data: &[&[u8]]| {
        let mut m = Hmac::<Sha256>::new_from_slice(password).expect("any key length");
        for d in data {
            m.update(d);
        }
        m.finalize().into_bytes()
    };
    let mut u = mac(&[salt, &1u32.to_be_bytes()]);
    let mut out: [u8; 32] = u.into();
    for _ in 1..iterations {
        u = mac(&[&u]);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Response to a `2$iter1$salt1$iter2$salt2` challenge.
pub fn pbkdf2_response(challenge: &str, password: &str) -> Option<String> {
    let p: Vec<&str> = challenge.split('$').collect();
    if p.len() != 5 || p[0] != "2" {
        return None;
    }
    let (i1, s1, i2, s2) = (p[1].parse().ok()?, unhex(p[2])?, p[3].parse().ok()?, unhex(p[4])?);
    let h1 = pbkdf2_sha256(password.as_bytes(), &s1, i1);
    let h2 = pbkdf2_sha256(&h1, &s2, i2);
    Some(format!("{}${}", p[4], hex(&h2)))
}

/// Finds the device with `ain` in a `getdevicelistinfos` answer.
pub fn device_state(doc: &str, ain: &str) -> Option<DeviceState> {
    let mut rest = doc;
    while let Some(i) = rest.find("<device ") {
        let block_start = &rest[i..];
        let end = block_start.find("</device>").map_or(block_start.len(), |e| e + 9);
        let block = &block_start[..end];
        rest = &block_start[end..];
        let head = &block[..block.find('>').unwrap_or(block.len())];
        let id = head
            .split("identifier=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or("")
            .replace(' ', "");
        if id != ain {
            continue;
        }
        let num = |section: &str, tag: &str| {
            xml_text(block, section)
                .and_then(|s| xml_text(&s, tag))
                .and_then(|v| v.parse::<f64>().ok())
        };
        return Some(DeviceState {
            present: xml_text(block, "present").as_deref() == Some("1"),
            power_mw: num("powermeter", "power"),
            energy_wh: num("powermeter", "energy"),
            switch_on: xml_text(block, "switch")
                .and_then(|s| xml_text(&s, "state"))
                .and_then(|v| match v.as_str() {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                }),
            temp_deci_c: num("temperature", "celsius"),
        });
    }
    None
}

#[async_trait]
impl Driver for Fritz {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
            Capability::Reads(Channel::Temperature(TempRole::Device)),
        ];
        if matches!(
            self.cfg.kind,
            AssetKind::Load | AssetKind::Appliance | AssetKind::HeatingRod
        ) {
            caps.push(Capability::Reads(Channel::SwitchState));
            caps.push(Capability::Accepts(Control::Switch));
        }
        DeviceDescription {
            vendor: "AVM".into(),
            model: "FRITZ! smart home".into(),
            serial: Some(self.ain.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: self.key().into(),
                kind: self.cfg.kind,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.login(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let doc = self.command(cx, "getdevicelistinfos", false).await?;
        let d = device_state(&doc, &self.ain)
            .ok_or_else(|| Error::Protocol(format!("no device with AIN {}", self.ain)))?;
        if !d.present {
            return Err(Error::Protocol(format!(
                "{} is not connected to the FRITZ!Box",
                self.ain
            )));
        }
        let now = cx.now();
        let key = self.key();
        let mut out = Vec::new();
        if let Some(p) = d.power_mw {
            out.push(ChannelUpdate::new(
                key,
                Channel::Power,
                Value::Power(Power::watts(p / 1000.0)),
                now,
            ));
        }
        if let Some(e) = d.energy_wh {
            out.push(ChannelUpdate::new(
                key,
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e)),
                now,
            ));
        }
        if let Some(s) = d.switch_on {
            out.push(ChannelUpdate::new(key, Channel::SwitchState, Value::Bool(s), now));
        }
        if let Some(t) = d.temp_deci_c {
            out.push(ChannelUpdate::new(
                key,
                Channel::Temperature(TempRole::Device),
                Value::Temperature(Temperature::celsius(t / 10.0)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control != Control::Switch {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let on = value
            .as_bool()
            .ok_or_else(|| Error::Unsupported(format!("{value} for switch")))?;
        let r = self
            .command(cx, if on { "setswitchon" } else { "setswitchoff" }, true)
            .await?;
        let rb = match r.trim() {
            "1" => Some(Value::Bool(true)),
            "0" => Some(Value::Bool(false)),
            _ => None,
        };
        Ok(openhems_driver::outcome(&Value::Bool(on), rb, 0.0))
    }

    /// The plug keeps its last state; nothing to hand back.
    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_matches_the_documented_example() {
        // Example from AVM's session id documentation.
        let r = pbkdf2_response("2$10000$5A1711$2000$5A1722", "1example!").unwrap();
        assert_eq!(
            r,
            "5A1722$1798a1672bca7c6463d6b245f82b53703b0f50813401b03e4045a5861e689adb"
        );
    }

    #[test]
    fn finds_the_device_by_ain() {
        let doc = r#"<devicelist version="1"><device identifier="08761 0000434" id="17" functionbitmask="35712" fwversion="04.16" manufacturer="AVM" productname="FRITZ!DECT 200"><present>1</present><name>Pool</name><switch><state>1</state><mode>manuell</mode><lock>0</lock><devicelock>0</devicelock></switch><powermeter><voltage>230051</voltage><power>12340</power><energy>707</energy></powermeter><temperature><celsius>285</celsius><offset>0</offset></temperature></device></devicelist>"#;
        let d = device_state(doc, "087610000434").unwrap();
        assert!(d.present);
        assert_eq!(d.power_mw, Some(12340.0));
        assert_eq!(d.energy_wh, Some(707.0));
        assert_eq!(d.switch_on, Some(true));
        assert_eq!(d.temp_deci_c, Some(285.0));
        assert!(device_state(doc, "000").is_none());
    }
}
