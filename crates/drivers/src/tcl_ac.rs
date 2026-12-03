//! TCL air conditioners on the Intelligent AC app (BroadLink DNA module), over UDP port 80
//! on the local network.
//!
//! Packets: magic `5AA5AA555AA5AA55`, checksum (0xBEAF plus all bytes) at 0x20, error at
//! 0x22, device type at 0x24, command at 0x26, MAC reversed at 0x2A, device ID at 0x30,
//! payload checksum at 0x34, AES-128-CBC payload from 0x38 (IV 562E17996D093D28DDB3BA695A2E6F58).
//! A discovery hello answered by the unit gives its device type (0x34). Authentication
//! (command 0x65, the well-known initial key) answers the session key (payload 4..20) and
//! device ID (0..4). Requests (command 0x6A, answer 0x3EE) carry an inner frame: length,
//! `A5A55A5A`, checksum, 1 get / 2 set, 0x0B, JSON length and JSON; `get {}` answers
//! `pwr`, `temp` (set point × 10), `envtemp` (room °C); `set` takes the changed keys.

use std::time::Duration;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

const IV: [u8; 16] = [
    0x56, 0x2e, 0x17, 0x99, 0x6d, 0x09, 0x3d, 0x28, 0xdd, 0xb3, 0xba, 0x69, 0x5a, 0x2e, 0x6f, 0x58,
];
const INIT_KEY: [u8; 16] = [
    0x09, 0x76, 0x28, 0x34, 0x3f, 0xe9, 0x9e, 0x23, 0x76, 0x5c, 0x15, 0x13, 0xac, 0xcf, 0x8b, 0x02,
];
const MAGIC: [u8; 8] = [0x5a, 0xa5, 0xaa, 0x55, 0x5a, 0xa5, 0xaa, 0x55];
const HELLO: &str =
    "5aa5aa555aa5aa5502000000ea07041f0a001805000000001002000a688d0000ffc40000000006000000000000000000";
const DEVICE_TYPE: u16 = 0x507C;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TclAcConfig {
    pub host: String,
    pub mac_address: String,
}

pub fn checksum(b: &[u8]) -> u16 {
    b.iter().fold(0xBEAFu16, |a, x| a.wrapping_add(u16::from(*x)))
}

fn encrypt(key: &[u8; 16], p: &[u8]) -> Vec<u8> {
    let mut buf = p.to_vec();
    let n = buf.len();
    cbc::Encryptor::<aes::Aes128>::new(key.into(), &IV.into())
        .encrypt_padded_mut::<NoPadding>(&mut buf, n)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

fn decrypt(key: &[u8; 16], p: &[u8]) -> Vec<u8> {
    let mut buf = p[..p.len() / 16 * 16].to_vec();
    cbc::Decryptor::<aes::Aes128>::new(key.into(), &IV.into())
        .decrypt_padded_mut::<NoPadding>(&mut buf)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

pub fn packet(
    devtype: u16,
    command: u16,
    mac: &[u8; 6],
    device_id: u32,
    key: &[u8; 16],
    plain: &[u8],
) -> Vec<u8> {
    let mut padded = plain.to_vec();
    padded.resize(plain.len().div_ceil(16) * 16, 0);
    let enc = encrypt(key, &padded);
    let mut p = vec![0u8; 0x38];
    p[..8].copy_from_slice(&MAGIC);
    p[0x24..0x26].copy_from_slice(&devtype.to_le_bytes());
    p[0x26..0x28].copy_from_slice(&command.to_le_bytes());
    p[0x28..0x2A].copy_from_slice(&rand::random::<u16>().to_le_bytes());
    let mut rev = *mac;
    rev.reverse();
    p[0x2A..0x30].copy_from_slice(&rev);
    p[0x30..0x34].copy_from_slice(&device_id.to_le_bytes());
    p[0x34..0x36].copy_from_slice(&checksum(plain).to_le_bytes());
    p.extend(enc);
    let c = checksum(&p);
    p[0x20..0x22].copy_from_slice(&c.to_le_bytes());
    p
}

/// The inner frame of a get (`set = false`) or set request.
pub fn inner(set: bool, body: &Json) -> Vec<u8> {
    let b = body.to_string().into_bytes();
    let mut p = vec![0u8; (14 + b.len()).div_ceil(16) * 16];
    p[0..2].copy_from_slice(&((12 + b.len()) as u16).to_le_bytes());
    p[2..6].copy_from_slice(&[0xa5, 0xa5, 0x5a, 0x5a]);
    p[8] = if set { 2 } else { 1 };
    p[9] = 0x0B;
    p[10..14].copy_from_slice(&(b.len() as u32).to_le_bytes());
    p[14..14 + b.len()].copy_from_slice(&b);
    let mut sum = p[2..6].to_vec();
    sum.extend(&p[8..]);
    let c = checksum(&sum);
    p[6..8].copy_from_slice(&c.to_le_bytes());
    p
}

/// The JSON of a response's inner frame.
pub fn response(key: &[u8; 16], r: &[u8]) -> Result<Json> {
    if r.len() < 0x38 || u16::from_le_bytes([r[0x26], r[0x27]]) != 0x3EE {
        return Err(Error::Protocol("TCL: unexpected answer".into()));
    }
    let err = u16::from_le_bytes([r[0x22], r[0x23]]);
    if err != 0 {
        return Err(Error::Device(format!("TCL answered error 0x{err:04x}")));
    }
    let plain = decrypt(key, &r[0x38..]);
    if checksum(&plain) != u16::from_le_bytes([r[0x34], r[0x35]]) {
        return Err(Error::Protocol("TCL: payload checksum".into()));
    }
    let len = usize::from(u16::from_le_bytes([plain[0], plain[1]])).saturating_sub(12);
    let body = plain
        .get(14..14 + len)
        .ok_or_else(|| Error::Protocol("TCL: short payload".into()))?;
    serde_json::from_slice(body).map_err(|e| Error::Protocol(format!("TCL: {e}")))
}

pub struct TclAc {
    cfg: TclAcConfig,
    session: Option<([u8; 16], u32)>,
}

impl TclAc {
    pub fn new(cfg: TclAcConfig) -> Self {
        Self { cfg, session: None }
    }

    fn mac(&self) -> Result<[u8; 6]> {
        let hex: String = self
            .cfg
            .mac_address
            .chars()
            .filter(char::is_ascii_hexdigit)
            .collect();
        let mut m = [0u8; 6];
        if hex.len() != 12 {
            return Err(Error::Config("the MAC address needs 12 hex digits".into()));
        }
        for (i, b) in m.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                .map_err(|_| Error::Config("MAC address".into()))?;
        }
        Ok(m)
    }

    async fn udp(&self, p: &[u8], tries: u32) -> Result<Vec<u8>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await.map_err(io)?;
        s.connect((self.cfg.host.trim(), 80)).await.map_err(io)?;
        let mut buf = vec![0u8; 2048];
        for _ in 0..tries {
            s.send(p).await.map_err(io)?;
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), s.recv(&mut buf)).await {
                return Ok(buf[..n].to_vec());
            }
        }
        Err(Error::Timeout)
    }

    async fn auth(&mut self) -> Result<([u8; 16], u32)> {
        if let Some(s) = self.session {
            return Ok(s);
        }
        let mac = self.mac()?;
        let hello: Vec<u8> = (0..HELLO.len() / 2)
            .map(|i| u8::from_str_radix(&HELLO[i * 2..i * 2 + 2], 16).unwrap_or(0))
            .collect();
        let devtype = match self.udp(&hello, 2).await {
            Ok(r) if r.len() >= 0x40 => u16::from_le_bytes([r[0x34], r[0x35]]),
            _ => DEVICE_TYPE,
        };
        let mut payload = [0u8; 0x50];
        payload[0x04..0x14].fill(0x31);
        payload[0x1E] = 1;
        payload[0x2D] = 1;
        payload[0x30..0x36].copy_from_slice(b"Test 1");
        let r = self
            .udp(&packet(devtype, 0x65, &mac, 0, &INIT_KEY, &payload), 3)
            .await?;
        if r.len() < 0x48 {
            return Err(Error::Protocol("TCL: short authentication answer".into()));
        }
        let err = u16::from_le_bytes([r[0x22], r[0x23]]);
        if err == 0xFFFF {
            return Err(Error::Config(
                "the air conditioner is locked against local control".into(),
            ));
        }
        if err != 0 {
            return Err(Error::Device(format!("TCL authentication error 0x{err:04x}")));
        }
        let plain = decrypt(&INIT_KEY, &r[0x38..]);
        let mut key = [0u8; 16];
        key.copy_from_slice(
            plain
                .get(4..20)
                .ok_or_else(|| Error::Protocol("TCL: no key".into()))?,
        );
        let id = u32::from_le_bytes([plain[0], plain[1], plain[2], plain[3]]);
        self.session = Some((key, id));
        Ok((key, id))
    }

    async fn request(&mut self, set: bool, body: Json) -> Result<Json> {
        let (key, id) = self.auth().await?;
        let mac = self.mac()?;
        let p = packet(DEVICE_TYPE, 0x6A, &mac, id, &key, &inner(set, &body));
        match self.udp(&p, 3).await.and_then(|r| response(&key, &r)) {
            Ok(v) => Ok(v),
            Err(e) => {
                self.session = None;
                Err(e)
            }
        }
    }
}

#[async_trait]
impl Driver for TclAc {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "TCL".into(),
            model: "Air conditioner (Intelligent AC)".into(),
            serial: Some(self.cfg.mac_address.clone()),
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
        Duration::from_secs(30)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.request(false, json!({})).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let v = self.request(false, json!({})).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = v.get("pwr").and_then(Json::as_i64) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::SwitchState,
                Value::Bool(p == 1),
                now,
            ));
        }
        if let Some(t) = v.get("envtemp").and_then(Json::as_f64) {
            out.push(ChannelUpdate::new(
                "aircon",
                Channel::Temperature(TempRole::Room),
                Value::Temperature(Temperature::celsius(t)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let body = match c {
            Control::Switch => json!({"pwr": u8::from(v.as_bool().unwrap_or(false))}),
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = v
                    .as_temperature()
                    .map(|t| t.c())
                    .or_else(|| v.as_f64())
                    .ok_or_else(|| Error::Unsupported(format!("value {v}")))?;
                json!({"temp": (t * 10.0) as i64})
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.request(true, body).await?;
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
    fn round_trip() {
        let key = [7u8; 16];
        let body = json!({"pwr": 1, "temp": 240, "envtemp": 23});
        let plain = inner(false, &body);
        assert_eq!(plain.len() % 16, 0);
        assert_eq!(&plain[2..6], &[0xa5, 0xa5, 0x5a, 0x5a]);
        // An answer is built like a request with the answer command.
        let mut p = packet(DEVICE_TYPE, 0x3EE, &[1, 2, 3, 4, 5, 6], 9, &key, &plain);
        p[0x22] = 0;
        assert_eq!(response(&key, &p).unwrap(), body);
        assert_eq!(&p[0x2A..0x30], &[6, 5, 4, 3, 2, 1]);
    }
}
