//! Mitsubishi Heavy Industries air conditioners with the WF-RAC Wi-Fi module (Smart M-Air
//! app), over the local network (port 51443, HTTP or HTTPS with a self-signed certificate).
//!
//! `POST /beaver/command/<command>` with `{apiVer: "1.0", command, deviceId, operatorId,
//! timestamp, contents}`: `getDeviceInfo` answers `airconId` and `macAddress`,
//! `getAirconStat` (`contents {airconId}`) answers `contents.airconStat`, a base64 frame.
//! Writes need the client registered: `updateAccountInfo` (`accountId` = operatorId,
//! `airconId`, `remote: 0`, `timezone`). Newer units take apiVer "2.0" with the unit's MAC
//! as operatorId and account for registration and `setAirconStat` (plus `opemode: 0`).
//! `setAirconStat` (`contents {airconId, airconStat}`) answers `result` (2: not
//! registered).
//!
//! Status frame: byte 18 × 4 + 21 starts 18 bytes of settings (byte 2: bits 0..1 operation,
//! 2..5 mode; 3: fan and vertical vane; 4: set point × 2; 9 bit 1: compressor running), then
//! 4-byte segments: `-128, 16, t` outdoor and `-128, 32, t` indoor temperature through the
//! unit's thermistor tables. A command repeats the state as a command block and a receive
//! block, each followed by a variable part and a CRC-16/CCITT (initial 0xFFFF, low byte
//! first).

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const PORT: u16 = 51443;
const SUFFIX: [u8; 5] = [1, 255, 255, 255, 255];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WfRacConfig {
    pub host: String,
}

const INDOOR: [f64; 256] = [
    -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0, -30.0,
    -30.0, -29.0, -28.0, -27.0, -26.0, -25.0, -24.0, -23.0, -22.5, -22.0, -21.0, -20.0, -19.5, -19.0, -18.0,
    -17.5, -17.0, -16.5, -16.0, -15.0, -14.5, -14.0, -13.5, -13.0, -12.5, -12.0, -11.5, -11.0, -10.5, -10.0,
    -9.5, -9.0, -8.6, -8.3, -8.0, -7.5, -7.0, -6.5, -6.0, -5.6, -5.3, -5.0, -4.5, -4.0, -3.6, -3.3, -3.0,
    -2.6, -2.3, -2.0, -1.6, -1.3, -1.0, -0.5, 0.0, 0.3, 0.6, 1.0, 1.3, 1.6, 2.0, 2.3, 2.6, 3.0, 3.2, 3.5,
    3.7, 4.0, 4.3, 4.6, 5.0, 5.3, 5.6, 6.0, 6.3, 6.6, 7.0, 7.2, 7.5, 7.7, 8.0, 8.3, 8.6, 9.0, 9.2, 9.5, 9.7,
    10.0, 10.3, 10.6, 11.0, 11.2, 11.5, 11.7, 12.0, 12.3, 12.6, 13.0, 13.2, 13.5, 13.7, 14.0, 14.2, 14.5,
    14.7, 15.0, 15.3, 15.6, 16.0, 16.2, 16.5, 16.7, 17.0, 17.2, 17.5, 17.7, 18.0, 18.2, 18.5, 18.7, 19.0,
    19.2, 19.5, 19.7, 20.0, 20.2, 20.5, 20.7, 21.0, 21.2, 21.5, 21.7, 22.0, 22.2, 22.5, 22.7, 23.0, 23.2,
    23.5, 23.7, 24.0, 24.2, 24.5, 24.7, 25.0, 25.2, 25.5, 25.7, 26.0, 26.2, 26.5, 26.7, 27.0, 27.2, 27.5,
    27.7, 28.0, 28.2, 28.5, 28.7, 29.0, 29.2, 29.5, 29.7, 30.0, 30.2, 30.5, 30.7, 31.0, 31.3, 31.6, 32.0,
    32.2, 32.5, 32.7, 33.0, 33.2, 33.5, 33.7, 34.0, 34.2, 34.5, 34.7, 35.0, 35.3, 35.6, 36.0, 36.2, 36.5,
    36.7, 37.0, 37.2, 37.5, 37.7, 38.0, 38.3, 38.6, 39.0, 39.2, 39.5, 39.7, 40.0, 40.3, 40.6, 41.0, 41.2,
    41.5, 41.7, 42.0, 42.3, 42.6, 43.0, 43.2, 43.5, 43.7, 44.0, 44.3, 44.6, 45.0, 45.3, 45.6, 46.0, 46.2,
    46.5, 46.7, 47.0, 47.3, 47.6, 48.0, 48.3, 48.6, 49.0, 49.3, 49.6, 50.0, 50.3, 50.6, 51.0, 51.3, 51.6,
    52.0,
];
const OUTDOOR: [f64; 256] = [
    -50.0, -50.0, -50.0, -50.0, -50.0, -48.9, -46.0, -44.0, -42.0, -41.0, -39.0, -38.0, -37.0, -36.0, -35.0,
    -34.0, -33.0, -32.0, -31.0, -30.0, -29.0, -28.5, -28.0, -27.0, -26.0, -25.5, -25.0, -24.0, -23.5, -23.0,
    -22.5, -22.0, -21.5, -21.0, -20.5, -20.0, -19.5, -19.0, -18.5, -18.0, -17.5, -17.0, -16.5, -16.0, -15.5,
    -15.0, -14.6, -14.3, -14.0, -13.5, -13.0, -12.6, -12.3, -12.0, -11.5, -11.0, -10.6, -10.3, -10.0, -9.6,
    -9.3, -9.0, -8.6, -8.3, -8.0, -7.6, -7.3, -7.0, -6.6, -6.3, -6.0, -5.6, -5.3, -5.0, -4.6, -4.3, -4.0,
    -3.7, -3.5, -3.2, -3.0, -2.6, -2.3, -2.0, -1.7, -1.5, -1.2, -1.0, -0.6, -0.3, 0.0, 0.2, 0.5, 0.7, 1.0,
    1.3, 1.6, 2.0, 2.2, 2.5, 2.7, 3.0, 3.2, 3.5, 3.7, 4.0, 4.2, 4.5, 4.7, 5.0, 5.2, 5.5, 5.7, 6.0, 6.2, 6.5,
    6.7, 7.0, 7.2, 7.5, 7.7, 8.0, 8.2, 8.5, 8.7, 9.0, 9.2, 9.5, 9.7, 10.0, 10.2, 10.5, 10.7, 11.0, 11.2,
    11.5, 11.7, 12.0, 12.2, 12.5, 12.7, 13.0, 13.2, 13.5, 13.7, 14.0, 14.2, 14.4, 14.6, 14.8, 15.0, 15.2,
    15.5, 15.7, 16.0, 16.2, 16.5, 16.7, 17.0, 17.2, 17.5, 17.7, 18.0, 18.2, 18.5, 18.7, 19.0, 19.2, 19.4,
    19.6, 19.8, 20.0, 20.2, 20.5, 20.7, 21.0, 21.2, 21.5, 21.7, 22.0, 22.2, 22.5, 22.7, 23.0, 23.2, 23.5,
    23.7, 24.0, 24.2, 24.5, 24.7, 25.0, 25.2, 25.5, 25.7, 26.0, 26.2, 26.5, 26.7, 27.0, 27.2, 27.5, 27.7,
    28.0, 28.2, 28.5, 28.7, 29.0, 29.2, 29.5, 29.7, 30.0, 30.2, 30.5, 30.7, 31.0, 31.3, 31.6, 32.0, 32.2,
    32.5, 32.7, 33.0, 33.2, 33.5, 33.7, 34.0, 34.3, 34.6, 35.0, 35.2, 35.5, 35.7, 36.0, 36.3, 36.6, 37.0,
    37.2, 37.5, 37.7, 38.0, 38.3, 38.6, 39.0, 39.3, 39.6, 40.0, 40.3, 40.6, 41.0, 41.3, 41.6, 42.0, 42.3,
    42.6, 43.0,
];

/// The settings the unit reports and a command repeats.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stat {
    pub operation: bool,
    pub mode: usize,
    pub air_flow: usize,
    pub wind_ud: usize,
    pub wind_lr: usize,
    pub preset: f64,
    pub entrust: bool,
    pub cool_hot_judge: bool,
    pub model_raw: u8,
    pub model: i32,
    pub vacant: bool,
    pub self_clean: bool,
    pub compressor: bool,
    pub indoor: Option<f64>,
    pub outdoor: Option<f64>,
}

fn find(x: i32, list: &[i32]) -> i32 {
    list.iter().position(|v| *v == x).map_or(-1, |p| p as i32)
}

/// Decodes the base64 `airconStat`.
pub fn decode(s: &str) -> Option<Stat> {
    let raw = base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()?;
    let v: Vec<i32> = raw.iter().map(|b| i32::from(*b as i8)).collect();
    let start = (*v.get(18)? * 4 + 21) as usize;
    let c = v.get(start..start + 18)?;
    let mut st = Stat {
        operation: (3 & c[2]) == 1,
        preset: f64::from(c[4]) / 2.0,
        mode: (find(60 & c[2], &[8, 16, 12, 4]) + 1) as usize,
        ..Stat::default()
    };
    // 5: a fan step the frame does not name; a command then cannot repeat it.
    st.air_flow = match find(15 & c[3], &[7, 0, 1, 2, 6]) {
        -1 => 5,
        a => a as usize,
    };
    st.wind_ud = if c[2] & 192 == 64 {
        0
    } else {
        (find(240 & c[3], &[0, 16, 32, 48]) + 1) as usize
    };
    st.wind_lr = if c[12] & 3 == 1 {
        0
    } else {
        (find(31 & c[11], &[0, 1, 2, 3, 4, 5, 6]) + 1) as usize
    };
    st.entrust = (12 & c[12]) == 4;
    st.cool_hot_judge = (c[8] & 8) <= 0;
    st.model_raw = (c[0] & 127) as u8;
    st.model = match st.model_raw {
        5 => 0,
        3 | 4 | 6 => 2,
        m => find(i32::from(m), &[0, 1, 2]),
    };
    st.vacant = (c[10] & 1) != 0;
    st.compressor = (c[9] & 2) != 0;
    if st.model == 1 || st.model == 2 {
        st.self_clean = (c[15] & 1) != 0;
    }
    let rest = v.get(start + 19..v.len().saturating_sub(2)).unwrap_or(&[]);
    let mut i = 0;
    while i + 3 < rest.len() {
        if rest[i] == -128 {
            let t = (rest[i + 2] & 0xFF) as usize;
            match rest[i + 1] {
                16 => st.outdoor = Some(OUTDOOR[t]),
                32 => st.indoor = Some(INDOOR[t]),
                _ => {}
            }
        }
        i += 4;
    }
    Some(st)
}

fn empty() -> Vec<u8> {
    let mut b = vec![0u8; 18];
    b[5] = 255;
    b
}

fn command_block(s: &Stat) -> Result<Vec<u8>> {
    let mut b = empty();
    b[2] |= if s.operation { 3 } else { 2 };
    b[2] |= [32, 40, 48, 44, 36].get(s.mode).copied().unwrap_or(0);
    b[3] |= *[15u8, 8, 9, 10, 14]
        .get(s.air_flow)
        .ok_or_else(|| Error::Device("WF-RAC: unknown fan step".into()))?;
    let (m2, m3) = [(192u8, 128u8), (128, 128), (128, 144), (128, 160), (128, 176)]
        .get(s.wind_ud)
        .copied()
        .unwrap_or((0, 0));
    b[2] |= m2;
    b[3] |= m3;
    let (m12, m11) = [
        (3u8, 16u8),
        (2, 16),
        (2, 17),
        (2, 18),
        (2, 19),
        (2, 20),
        (2, 21),
        (2, 22),
    ]
    .get(s.wind_lr)
    .copied()
    .unwrap_or((0, 0));
    b[12] |= m12;
    b[11] |= m11;
    b[4] |= ((s.preset / 0.5) as u8).wrapping_add(128);
    b[12] |= if s.entrust { 12 } else { 8 };
    if !s.cool_hot_judge {
        b[8] |= 8;
    }
    if s.model == 1 {
        b[10] |= u8::from(s.vacant);
    }
    if s.model == 1 || s.model == 2 {
        b[12] |= if s.self_clean { 144 } else { 128 };
    }
    Ok(b)
}

fn receive_block(s: &Stat) -> Result<Vec<u8>> {
    let mut b = empty();
    if s.operation {
        b[2] |= 1;
    }
    b[2] |= [0u8, 8, 16, 12, 4].get(s.mode).copied().unwrap_or(0);
    b[3] |= *[7u8, 0, 1, 2, 6]
        .get(s.air_flow)
        .ok_or_else(|| Error::Device("WF-RAC: unknown fan step".into()))?;
    match s.wind_ud {
        0 => b[2] |= 64,
        2..=4 => b[3] |= ((s.wind_ud - 1) * 16) as u8,
        _ => {}
    }
    match s.wind_lr {
        0 => b[12] |= 1,
        1..=7 => b[11] |= (s.wind_lr - 1) as u8,
        _ => {}
    }
    b[4] |= (s.preset / 0.5) as u8;
    if s.entrust {
        b[12] |= 4;
    }
    if !s.cool_hot_judge {
        b[8] |= 8;
    }
    b[0] |= s.model_raw & 127;
    if s.model == 1 {
        b[10] |= u8::from(s.vacant);
    }
    if s.model == 1 || s.model == 2 {
        b[12] |= if s.self_clean { 144 } else { 128 };
    }
    Ok(b)
}

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        for bit in 0..8 {
            let mut xor = (byte >> (7 - bit)) & 1 == 1;
            if (crc >> 15) & 1 == 1 {
                xor = !xor;
            }
            crc <<= 1;
            if xor {
                crc ^= 4129;
            }
        }
    }
    crc
}

fn with_crc(mut b: Vec<u8>) -> Vec<u8> {
    let c = crc16(&b);
    b.extend([(c & 255) as u8, (c >> 8) as u8]);
    b
}

/// The base64 command frame for a state.
pub fn encode(s: &Stat) -> Result<String> {
    let mut cmd = command_block(s)?;
    cmd.extend(SUFFIX);
    let mut rcv = receive_block(s)?;
    rcv.extend(SUFFIX);
    let mut all = with_crc(cmd);
    all.extend(with_crc(rcv));
    Ok(base64::engine::general_purpose::STANDARD.encode(all))
}

pub struct WfRac {
    cfg: WfRacConfig,
    http: Client,
    state_file: PathBuf,
    ids: Option<(String, String)>,
    aircon: Option<(String, String)>,
    scheme: &'static str,
    v2: bool,
    last: Option<Stat>,
}

impl WfRac {
    pub fn new(cfg: WfRacConfig, state_dir: Option<PathBuf>) -> Self {
        let tag: String = cfg
            .host
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        Self {
            state_file: state_dir
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!("wf-rac-{tag}.json")),
            cfg,
            http: Client::insecure_local(),
            ids: None,
            aircon: None,
            scheme: "http",
            v2: false,
            last: None,
        }
    }

    /// Operator and device IDs; kept so that the unit's account table is not filled.
    fn ids(&mut self) -> (String, String) {
        if let Some(i) = &self.ids {
            return i.clone();
        }
        let saved = std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
            .and_then(|v| {
                Some((
                    v.get("operator")?.as_str()?.to_owned(),
                    v.get("device")?.as_str()?.to_owned(),
                ))
            });
        let ids = saved.unwrap_or_else(|| {
            let h = format!("{:032x}", rand::random::<u128>());
            let ids = (
                format!(
                    "{}-{}-4{}-a{}-{}",
                    &h[..8],
                    &h[8..12],
                    &h[13..16],
                    &h[17..20],
                    &h[20..32]
                ),
                format!("{:016x}", rand::random::<u64>()),
            );
            if let Some(d) = self.state_file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if std::fs::write(
                &self.state_file,
                json!({"operator": ids.0, "device": ids.1}).to_string(),
            )
            .is_ok()
            {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&self.state_file, std::fs::Permissions::from_mode(0o600));
                }
            }
            ids
        });
        self.ids = Some(ids.clone());
        ids
    }

    async fn post(&mut self, command: &str, contents: Option<Json>, v2: bool) -> Result<Json> {
        let (operator, device) = self.ids();
        let mac = self.aircon.as_ref().map(|a| a.1.clone()).unwrap_or_default();
        let mut body = json!({
            "apiVer": if v2 { "2.0" } else { "1.0" },
            "command": command,
            "deviceId": device,
            "operatorId": if v2 { mac } else { operator },
            "timestamp": jiff::Timestamp::now().as_second(),
        });
        if v2 && command == "setAirconStat" {
            body["opemode"] = json!(0);
        }
        if let Some(c) = contents {
            body["contents"] = c;
        }
        let host = self.cfg.host.trim().to_owned();
        let mut last = Error::Connect("WF-RAC did not answer".into());
        let order: [&'static str; 2] = if self.scheme == "https" {
            ["https", "http"]
        } else {
            ["http", "https"]
        };
        for scheme in order {
            let req = Request::post(format!("{scheme}://{host}:{PORT}/beaver/command/{command}"))
                .json(&body)
                .timeout(Duration::from_secs(10));
            match self.http.send(req).await {
                Ok(r) if r.status < 400 => {
                    self.scheme = scheme;
                    return Ok(r.json()?);
                }
                Ok(r) => {
                    return Err(Error::Device(format!(
                        "WF-RAC answered {} to {command}",
                        r.status
                    )));
                }
                Err(e) => last = Error::Connect(e.to_string()),
            }
        }
        Err(last)
    }

    async fn aircon(&mut self) -> Result<(String, String)> {
        if let Some(a) = &self.aircon {
            return Ok(a.clone());
        }
        let v = self.post("getDeviceInfo", None, false).await?;
        let c = v.get("contents").cloned().unwrap_or(Json::Null);
        let id = c
            .get("airconId")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("WF-RAC: no airconId".into()))?
            .to_owned();
        let mac = c
            .get("macAddress")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        self.aircon = Some((id.clone(), mac.clone()));
        Ok((id, mac))
    }

    async fn status(&mut self) -> Result<Stat> {
        let (id, _) = self.aircon().await?;
        let v = self
            .post("getAirconStat", Some(json!({"airconId": id})), false)
            .await?;
        let s = v
            .pointer("/contents/airconStat")
            .and_then(Json::as_str)
            .and_then(decode)
            .ok_or_else(|| Error::Protocol("WF-RAC: unreadable status".into()))?;
        self.last = Some(s.clone());
        Ok(s)
    }

    async fn register(&mut self, v2: bool) -> Result<()> {
        let (id, mac) = self.aircon().await?;
        let (operator, _) = self.ids();
        let tz = jiff::tz::TimeZone::system()
            .iana_name()
            .unwrap_or("UTC")
            .to_owned();
        let account = if v2 { mac } else { operator };
        self.post(
            "updateAccountInfo",
            Some(json!({"accountId": account, "airconId": id, "remote": 0, "timezone": tz})),
            v2,
        )
        .await?;
        Ok(())
    }

    async fn write(&mut self, s: &Stat) -> Result<()> {
        let (id, mac) = self.aircon().await?;
        let frame = encode(s)?;
        let contents = json!({"airconId": id, "airconStat": frame});
        let result = |v: &Json| {
            v.get("result")
                .and_then(|r| r.as_i64().or_else(|| r.as_str()?.parse().ok()))
                .unwrap_or(0)
        };
        let r = self
            .post("setAirconStat", Some(contents.clone()), self.v2)
            .await?;
        match result(&r) {
            0 => return Ok(()),
            2 => {}
            c => return Err(Error::Device(format!("WF-RAC refused the command ({c})"))),
        }
        // Not registered: register in the current format, then in the other one.
        for v2 in [self.v2, !self.v2] {
            if v2 && mac.is_empty() {
                continue;
            }
            if self.register(v2).await.is_err() {
                continue;
            }
            let r = self.post("setAirconStat", Some(contents.clone()), v2).await?;
            if result(&r) == 0 {
                self.v2 = v2;
                return Ok(());
            }
        }
        Err(Error::Device("WF-RAC did not accept the registration".into()))
    }
}

#[async_trait]
impl Driver for WfRac {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Mitsubishi Heavy Industries".into(),
            model: "Air conditioner (WF-RAC)".into(),
            serial: self.aircon.as_ref().map(|a| a.0.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "aircon".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::SwitchState),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.status().await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let s = self.status().await?;
        let now = cx.now();
        let mut out = vec![
            ChannelUpdate::new("aircon", Channel::SwitchState, Value::Bool(s.operation), now),
            ChannelUpdate::new("aircon", Channel::Active, Value::Bool(s.compressor), now),
        ];
        for (t, role) in [(s.indoor, TempRole::Room), (s.outdoor, TempRole::Outdoor)] {
            if let Some(t) = t {
                out.push(ChannelUpdate::new(
                    "aircon",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let mut s = self.status().await?;
        match c {
            Control::Switch => s.operation = v.as_bool().unwrap_or(false),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                // 18 to 30 °C: the manufacturer's operable range for every mode.
                s.preset = ((t * 2.0).round() / 2.0).clamp(18.0, 30.0);
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        self.write(&s).await?;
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
    fn frame_round_trip() {
        let s = Stat {
            operation: true,
            mode: 2,
            air_flow: 1,
            wind_ud: 1,
            wind_lr: 4,
            preset: 22.5,
            cool_hot_judge: true,
            model_raw: 1,
            model: 1,
            ..Stat::default()
        };
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encode(&s).unwrap())
            .unwrap();
        // Two blocks of 18 + 5 + 2 bytes; each CRC covers its block.
        assert_eq!(raw.len(), 50);
        let c = crc16(&raw[..23]);
        assert_eq!(&raw[23..25], &[(c & 255) as u8, (c >> 8) as u8]);
        // A status answer: 21 header bytes with byte 18 = 0, the receive block, a segment
        // count and the indoor and outdoor segments, then a CRC.
        let mut frame = vec![0u8; 21];
        frame.extend(receive_block(&s).unwrap());
        frame.push(2);
        frame.extend([0x80, 32, 100, 0, 0x80, 16, 120, 0]);
        frame.extend([0, 0]);
        let d = decode(&base64::engine::general_purpose::STANDARD.encode(&frame)).unwrap();
        assert!(d.operation);
        assert_eq!(d.preset, 22.5);
        assert_eq!(d.mode, 2);
        assert_eq!(d.air_flow, 1);
        assert_eq!(d.wind_lr, 4);
        assert_eq!(d.indoor, Some(INDOOR[100]));
        assert_eq!(d.outdoor, Some(OUTDOOR[120]));
    }
}
