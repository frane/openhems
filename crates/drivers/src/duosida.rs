//! Duosida (UCHEN) wallboxes on the local network, TCP port 9988. The wallbox speaks OCPP
//! 1.6 messages encoded as Protobuf: each outer message is one field whose number is the
//! message type (odd numbers are confirmations), then field 100 (client or device ID) and
//! field 101 (message ID); a message ends with field 101.
//!
//! The opening `TriggerMessage(BootNotification)` with client ID `IOS` makes the wallbox
//! answer a `BootNotificationReq` (4) whose field 3 is its device ID, used as client ID
//! from then on. Triggers (52) for `StatusNotification` (5) and `MeterValues` (4) ask for
//! the state. Incoming requests are confirmed: status 48 → 47, meter values 32 → 31,
//! start transaction 46 → 45 (with a transaction ID), stop 50 → 49, heartbeat 30 → 29,
//! vendor data transfer 16 → 15.
//!
//! Status: field 4 (0 available, 1 preparing, 2 charging, 3 suspended by the charger,
//! 4 suspended by the vehicle, 5 finishing, ...). Meter values: field 3, its field 2 the
//! samples with the value as text in field 1 and the measurand in field 4 (1 energy
//! register kWh, 9 power W). Controls: `ChangeConfiguration` (10) `VendorMaxWorkCurrent`
//! (6 to 32 A), `RemoteStartTransaction` (34), `RemoteStopTransaction` (36).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const HELLO: [u8; 16] = [
    0xa2, 0x03, 0x04, 0x08, 0x00, 0x10, 0x00, 0xa2, 0x06, 0x03, 0x49, 0x4f, 0x53, 0xa8, 0x06, 0x00,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DuosidaConfig {
    pub host: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Varint(u64),
    Bytes(Vec<u8>),
    Fixed(Vec<u8>),
}

pub fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while v > 0x7F {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

fn read_varint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut r = 0u64;
    let mut shift = 0;
    loop {
        let x = *b.get(*pos)?;
        *pos += 1;
        r |= u64::from(x & 0x7F) << shift;
        if x & 0x80 == 0 {
            return Some(r);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

/// The fields of one message, or `None` when it is incomplete.
pub fn decode(b: &[u8]) -> Option<Vec<(u64, Field)>> {
    let mut pos = 0;
    let mut out = Vec::new();
    while pos < b.len() {
        let key = read_varint(b, &mut pos)?;
        let f = match key & 7 {
            0 => Field::Varint(read_varint(b, &mut pos)?),
            1 | 5 => {
                let n = if key & 7 == 1 { 8 } else { 4 };
                let v = b.get(pos..pos + n)?.to_vec();
                pos += n;
                Field::Fixed(v)
            }
            2 => {
                let n = usize::try_from(read_varint(b, &mut pos)?).ok()?;
                let v = b.get(pos..pos + n)?.to_vec();
                pos += n;
                Field::Bytes(v)
            }
            _ => return None,
        };
        out.push((key >> 3, f));
    }
    Some(out)
}

/// Cuts whole outer messages (each ending with field 101) off the front of `buf`.
pub fn split(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let (mut pos, mut start) = (0, 0);
    while pos < buf.len() {
        let Some(key) = read_varint(buf, &mut pos) else {
            break;
        };
        let ok = match key & 7 {
            0 => read_varint(buf, &mut pos).is_some(),
            1 => {
                pos += 8;
                pos <= buf.len()
            }
            5 => {
                pos += 4;
                pos <= buf.len()
            }
            2 => match read_varint(buf, &mut pos).and_then(|n| usize::try_from(n).ok()) {
                Some(n) => {
                    pos += n;
                    pos <= buf.len()
                }
                None => false,
            },
            _ => {
                buf.clear();
                return frames;
            }
        };
        if !ok {
            break;
        }
        if key >> 3 == 101 {
            frames.push(buf[start..pos].to_vec());
            start = pos;
        }
    }
    buf.drain(..start);
    frames
}

fn field_bytes(n: u64, v: &[u8]) -> Vec<u8> {
    let mut o = varint((n << 3) | 2);
    o.extend(varint(v.len() as u64));
    o.extend_from_slice(v);
    o
}

fn field_varint(n: u64, v: u64) -> Vec<u8> {
    let mut o = varint(n << 3);
    o.extend(varint(v));
    o
}

pub fn outer(kind: u64, payload: &[u8], client: &str, id: u64) -> Vec<u8> {
    let mut o = field_bytes(kind, payload);
    o.extend(field_bytes(100, client.as_bytes()));
    o.extend(field_varint(101, id));
    o
}

fn bytes_of(f: &[(u64, Field)], n: u64) -> Option<&[u8]> {
    f.iter().find_map(|(k, v)| match v {
        Field::Bytes(b) if *k == n => Some(b.as_slice()),
        _ => None,
    })
}

fn varint_of(f: &[(u64, Field)], n: u64) -> Option<u64> {
    f.iter().find_map(|(k, v)| match v {
        Field::Varint(x) if *k == n => Some(*x),
        _ => None,
    })
}

/// Power (W) and energy register (kWh) from a meter values payload.
pub fn meter(payload: &[u8]) -> (Option<f64>, Option<f64>) {
    let (mut p, mut e) = (None, None);
    for (n, v) in decode(payload).unwrap_or_default() {
        let (3, Field::Bytes(mv)) = (n, v) else { continue };
        for (m, s) in decode(&mv).unwrap_or_default() {
            let (2, Field::Bytes(sample)) = (m, s) else {
                continue;
            };
            let f = decode(&sample).unwrap_or_default();
            let val = bytes_of(&f, 1)
                .and_then(|t| std::str::from_utf8(t).ok())
                .and_then(|t| t.trim().parse::<f64>().ok());
            match varint_of(&f, 4) {
                Some(9) => p = val.or(p),
                Some(1) => e = val.or(e),
                _ => {}
            }
        }
    }
    (p, e)
}

#[derive(Default)]
struct State {
    status: Option<u64>,
    power: Option<f64>,
    energy: Option<f64>,
    transaction: Option<u64>,
}

pub struct Duosida {
    cfg: DuosidaConfig,
    conn: Option<TcpStream>,
    buf: Vec<u8>,
    device: String,
    next_id: u64,
    state: State,
    stopped: bool,
}

impl Duosida {
    pub fn new(cfg: DuosidaConfig) -> Self {
        Self {
            cfg,
            conn: None,
            buf: Vec::new(),
            device: String::new(),
            next_id: 0,
            state: State::default(),
            stopped: false,
        }
    }

    async fn write(&mut self, b: &[u8]) -> Result<()> {
        let c = self.conn.as_mut().ok_or(Error::Timeout)?;
        if let Err(e) = c.write_all(b).await {
            self.conn = None;
            return Err(Error::Connect(e.to_string()));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }

    async fn send(&mut self, kind: u64, payload: &[u8]) -> Result<()> {
        self.next_id = (self.next_id + 1) & 0x0FFF_FFFF;
        let m = outer(kind, payload, &self.device.clone(), self.next_id);
        self.write(&m).await
    }

    /// Reads and handles incoming messages for `wait`.
    async fn pump(&mut self, wait: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let mut b = [0u8; 4096];
            let c = self.conn.as_mut().ok_or(Error::Timeout)?;
            let n = match tokio::time::timeout_at(deadline, c.read(&mut b)).await {
                Err(_) => return Ok(()),
                Ok(Ok(0)) | Ok(Err(_)) => {
                    self.conn = None;
                    return Err(Error::Connect("wallbox closed the connection".into()));
                }
                Ok(Ok(n)) => n,
            };
            self.buf.extend_from_slice(&b[..n]);
            for raw in split(&mut self.buf) {
                self.handle(&raw).await?;
            }
        }
    }

    async fn handle(&mut self, raw: &[u8]) -> Result<()> {
        let f = decode(raw).unwrap_or_default();
        let id = varint_of(&f, 101).unwrap_or(0);
        let Some((kind, payload)) = f.iter().find_map(|(k, v)| match v {
            Field::Bytes(b) if *k != 100 => Some((*k, b.clone())),
            _ => None,
        }) else {
            return Ok(());
        };
        let reply = |k: u64, p: Vec<u8>, dev: &str| outer(k, &p, dev, id);
        let dev = self.device.clone();
        match kind {
            4 if self.device.is_empty() => {
                let p = decode(&payload).unwrap_or_default();
                self.device = bytes_of(&p, 3)
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .or_else(|| bytes_of(&f, 100).map(|b| String::from_utf8_lossy(b).to_string()))
                    .unwrap_or_default();
            }
            48 => {
                self.write(&reply(47, vec![], &dev)).await?;
                let s = varint_of(&decode(&payload).unwrap_or_default(), 4).unwrap_or(0);
                self.state.status = Some(s);
                if matches!(s, 0 | 5 | 7 | 8) {
                    self.state.power = Some(0.0);
                }
                if matches!(s, 0 | 5) {
                    self.state.transaction = None;
                }
            }
            32 => {
                self.write(&reply(31, vec![], &dev)).await?;
                let (p, e) = meter(&payload);
                self.state.power = p.or(self.state.power);
                self.state.energy = e.or(self.state.energy);
                if let Some(t) = varint_of(&decode(&payload).unwrap_or_default(), 2).filter(|t| *t != 0) {
                    self.state.transaction = Some(t);
                }
            }
            46 => {
                let t = self
                    .state
                    .transaction
                    .unwrap_or_else(|| jiff::Timestamp::now().as_second() as u64 & 0x7FFF_FFFF);
                let mut p = field_bytes(1, &field_varint(3, 0));
                p.extend(field_varint(2, t));
                self.write(&reply(45, p, &dev)).await?;
                self.state.transaction = Some(t);
            }
            50 => {
                self.write(&reply(49, vec![], &dev)).await?;
                self.state.transaction = None;
            }
            30 => {
                let now = jiff::Timestamp::now().as_second();
                let zz = ((now << 1) ^ (now >> 63)) as u64;
                self.write(&reply(29, field_varint(1, zz), &dev)).await?;
            }
            16 => {
                let mut p = field_varint(1, 0);
                p.extend(field_bytes(11, &[]));
                self.write(&reply(15, p, &dev)).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn ensure(&mut self) -> Result<()> {
        if self.conn.is_some() && !self.device.is_empty() {
            return Ok(());
        }
        let c = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect((self.cfg.host.trim(), 9988)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::Connect(e.to_string()))?;
        self.conn = Some(c);
        self.buf.clear();
        self.device.clear();
        self.write(&HELLO).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.device.is_empty() && tokio::time::Instant::now() < deadline {
            self.pump(Duration::from_secs(1)).await?;
        }
        if self.device.is_empty() {
            self.conn = None;
            return Err(Error::Protocol("wallbox did not identify itself".into()));
        }
        Ok(())
    }

    async fn change(&mut self, key: &str, value: &str) -> Result<()> {
        let mut p = field_bytes(1, key.as_bytes());
        p.extend(field_bytes(2, value.as_bytes()));
        self.send(10, &p).await
    }
}

#[async_trait]
impl Driver for Duosida {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Duosida".into(),
            model: "Wallbox (local protocol)".into(),
            serial: (!self.device.is_empty()).then(|| self.device.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.ensure().await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.ensure().await?;
        let mut trig = field_varint(1, 5);
        trig.extend(field_varint(2, 1));
        self.send(52, &trig).await?;
        let mut trig = field_varint(1, 4);
        trig.extend(field_varint(2, 1));
        self.send(52, &trig).await?;
        self.pump(Duration::from_secs(2)).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(p) = self.state.power {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Power,
                Value::Power(Power::watts(p)),
                now,
            ));
        }
        if let Some(e) = self.state.energy {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e * 1000.0)),
                now,
            ));
        }
        if let Some(s) = self.state.status {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(matches!(s, 1..=5)),
                now,
            ));
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Active,
                Value::Bool(s == 2),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        self.ensure().await?;
        let on = match c {
            Control::CurrentLimit => {
                let a = v.as_current().map_or(0.0, |c| c.a());
                if a >= 6.0 {
                    let a = a.floor().min(32.0) as u32;
                    self.change("VendorMaxWorkCurrent", &a.to_string()).await?;
                    true
                } else {
                    false
                }
            }
            Control::Switch => v.as_bool().unwrap_or(false),
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        if on && self.stopped {
            let mut p = field_varint(1, 1);
            p.extend(field_bytes(2, b"XC_Remote_Tag"));
            self.send(34, &p).await?;
            self.stopped = false;
        } else if !on {
            if let Some(t) = self.state.transaction {
                self.send(36, &field_varint(1, t)).await?;
            }
            self.stopped = true;
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        if self.stopped {
            self.apply(cx, "charger", Control::Switch, &Value::Bool(true))
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_meter_values() {
        // The opening message decodes as a trigger with client ID IOS and message ID 0.
        let f = decode(&HELLO).unwrap();
        assert_eq!(bytes_of(&f, 100), Some(&b"IOS"[..]));
        assert_eq!(varint_of(&f, 101), Some(0));
        let sample = |m: u64, v: &str| {
            let mut s = field_bytes(1, v.as_bytes());
            s.extend(field_varint(4, m));
            field_bytes(2, &s)
        };
        let mut mv = sample(9, "7360");
        mv.extend(sample(1, "123.4"));
        let payload = [field_varint(2, 77), field_bytes(3, &mv)].concat();
        assert_eq!(meter(&payload), (Some(7360.0), Some(123.4)));
        let mut buf = [
            outer(32, &payload, "D1", 5),
            outer(48, &field_varint(4, 2), "D1", 6),
        ]
        .concat();
        buf.extend_from_slice(&[0xa2]);
        let frames = split(&mut buf);
        assert_eq!(frames.len(), 2);
        assert_eq!(buf, vec![0xa2]);
    }
}
