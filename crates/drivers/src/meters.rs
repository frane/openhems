//! Utility meter interfaces: SML (German smart meters, optical or RS-485), DSMR P1
//! (Netherlands, Belgium, Luxembourg, Sweden, …), IEC 62056-21 D0 (optical, ASCII),
//! DLMS/COSEM push data (HAN ports in Norway, Denmark, Finland, the Austrian customer
//! interface; see [`crate::dlms`]) and the French Linky TIC.
//!
//! Parsers are sans-I/O; the driver reads a serial port or a TCP bridge (ser2net, ESP
//! readers) in the background and reports the latest telegram.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

/// Values read from a meter (base units: W, Wh, A, V).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub import_wh: Option<f64>,
    pub export_wh: Option<f64>,
    /// Net active power, positive = import.
    pub power_w: Option<f64>,
    pub phase_power_w: [Option<f64>; 3],
    pub phase_current_a: [Option<f64>; 3],
    pub phase_voltage_v: [Option<f64>; 3],
    pub meter_id: Option<String>,
    /// Tariff period in force (Linky `PTEC`).
    pub tariff_period: Option<String>,
    /// Day colour announced for tomorrow (Linky `DEMAIN`).
    pub tariff_tomorrow: Option<String>,
}

// ---------------------------------------------------------------- SML

/// A parsed SML value.
#[derive(Clone, Debug, PartialEq)]
pub enum Sml {
    Bytes(Vec<u8>),
    Bool(bool),
    Int(i64),
    UInt(u64),
    List(Vec<Sml>),
    EndOfMessage,
}

fn sml_tl(buf: &[u8], pos: &mut usize) -> Option<(u8, usize)> {
    let first = *buf.get(*pos)?;
    *pos += 1;
    let ty = (first >> 4) & 0x7;
    let mut len = usize::from(first & 0x0f);
    let mut more = first & 0x80 != 0;
    let mut tl_bytes = 1;
    while more {
        let b = *buf.get(*pos)?;
        *pos += 1;
        tl_bytes += 1;
        len = (len << 4) | usize::from(b & 0x0f);
        more = b & 0x80 != 0;
    }
    // For non-list types the length counts the TL bytes too.
    let len = if ty == 7 { len } else { len.checked_sub(tl_bytes)? };
    Some((ty, len))
}

/// Parses one SML element at `pos`.
pub fn sml_parse(buf: &[u8], pos: &mut usize) -> Option<Sml> {
    if buf.get(*pos) == Some(&0x00) {
        *pos += 1;
        return Some(Sml::EndOfMessage);
    }
    // 0x01 is an "optional element not set".
    if buf.get(*pos) == Some(&0x01) {
        *pos += 1;
        return Some(Sml::Bytes(Vec::new()));
    }
    let (ty, len) = sml_tl(buf, pos)?;
    match ty {
        7 => {
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(sml_parse(buf, pos)?);
            }
            Some(Sml::List(items))
        }
        _ => {
            let data = buf.get(*pos..*pos + len)?.to_vec();
            *pos += len;
            Some(match ty {
                0 => Sml::Bytes(data),
                4 => Sml::Bool(data.first().is_some_and(|b| *b != 0)),
                5 => {
                    let mut v: i64 = if data.first().is_some_and(|b| b & 0x80 != 0) {
                        -1
                    } else {
                        0
                    };
                    for b in &data {
                        v = (v << 8) | i64::from(*b);
                    }
                    Sml::Int(v)
                }
                6 => Sml::UInt(data.iter().fold(0u64, |a, b| (a << 8) | u64::from(*b))),
                _ => Sml::Bytes(data),
            })
        }
    }
}

/// Finds complete SML transport frames (escape sequence to end sequence) in a buffer.
/// Returns the frame payloads and how many bytes were consumed.
pub fn sml_frames(buf: &[u8]) -> (Vec<Vec<u8>>, usize) {
    const START: [u8; 8] = [0x1b, 0x1b, 0x1b, 0x1b, 0x01, 0x01, 0x01, 0x01];
    let mut frames = Vec::new();
    let mut consumed = 0;
    let mut i = 0;
    while let Some(s) = buf[i..].windows(8).position(|w| w == START).map(|p| p + i) {
        let body = s + 8;
        let end = buf[body..]
            .windows(5)
            .position(|w| w[..4] == [0x1b; 4] && w[4] == 0x1a)
            .map(|p| p + body);
        match end {
            Some(e) if e + 8 <= buf.len() => {
                frames.push(buf[body..e].to_vec());
                consumed = e + 8;
                i = consumed;
            }
            _ => {
                consumed = s;
                break;
            }
        }
    }
    if frames.is_empty() && buf.len() > 4096 {
        consumed = buf.len() - 8;
    }
    (frames, consumed)
}

fn obis(b: &[u8]) -> Option<[u8; 6]> {
    b.try_into().ok()
}

/// Extracts meter values from an SML frame payload.
pub fn sml_reading(frame: &[u8]) -> Reading {
    let mut r = Reading::default();
    let mut pos = 0;
    let mut entries = Vec::new();
    fn walk(v: &Sml, out: &mut Vec<Vec<Sml>>) {
        if let Sml::List(items) = v {
            // A list entry: objName, status, valTime, unit, scaler, value, signature.
            if items.len() == 7 && matches!(&items[0], Sml::Bytes(b) if b.len() == 6) {
                out.push(items.clone());
                return;
            }
            for i in items {
                walk(i, out);
            }
        }
    }
    while pos < frame.len() {
        match sml_parse(frame, &mut pos) {
            Some(v) => walk(&v, &mut entries),
            None => break,
        }
    }
    for e in entries {
        let Sml::Bytes(name) = &e[0] else { continue };
        let Some(code) = obis(name) else { continue };
        let scaler = match &e[4] {
            Sml::Int(s) => *s as i32,
            Sml::UInt(s) => *s as i32,
            _ => 0,
        };
        let raw = match &e[5] {
            Sml::Int(v) => *v as f64,
            Sml::UInt(v) => *v as f64,
            Sml::Bytes(b) if code[2] == 0 && code[3] == 0 => {
                r.meter_id = Some(b.iter().map(|x| format!("{x:02x}")).collect());
                continue;
            }
            _ => continue,
        };
        let v = raw * 10f64.powi(scaler);
        match (code[2], code[3], code[4]) {
            (1, 8, 0) => r.import_wh = Some(v),
            (2, 8, 0) => r.export_wh = Some(v),
            (16, 7, 0) => r.power_w = Some(v),
            (36, 7, 0) => r.phase_power_w[0] = Some(v),
            (56, 7, 0) => r.phase_power_w[1] = Some(v),
            (76, 7, 0) => r.phase_power_w[2] = Some(v),
            (31, 7, 0) => r.phase_current_a[0] = Some(v),
            (51, 7, 0) => r.phase_current_a[1] = Some(v),
            (71, 7, 0) => r.phase_current_a[2] = Some(v),
            (32, 7, 0) => r.phase_voltage_v[0] = Some(v),
            (52, 7, 0) => r.phase_voltage_v[1] = Some(v),
            (72, 7, 0) => r.phase_voltage_v[2] = Some(v),
            _ => {}
        }
    }
    r
}

// ---------------------------------------------------------------- DSMR P1 and D0

/// CRC-16/ARC as used by DSMR 4/5 telegrams.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for b in data {
        crc ^= u16::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Parses `code(value*unit)` lines of a P1 or D0 telegram.
pub fn ascii_reading(telegram: &str) -> Reading {
    let mut r = Reading::default();
    let (mut imp, mut exp) = (None::<f64>, None::<f64>);
    let (mut p_in, mut p_out) = (None::<f64>, None::<f64>);
    let mut ph_in = [None; 3];
    let mut ph_out = [None; 3];
    for line in telegram.lines() {
        let line = line.trim();
        let Some(open) = line.find('(') else { continue };
        let code = line[..open].trim();
        let code = code.split_once(':').map_or(code, |(_, c)| c);
        // D0 meters append the billing period: `1.8.0*255`.
        let code = code.split('*').next().unwrap_or(code);
        let first = &line[open + 1..line[open..].find(')').map_or(line.len(), |c| c + open)];
        let (num, unit) = first.split_once('*').unwrap_or((first, ""));
        let Ok(v) = num.trim().parse::<f64>() else {
            if code == "96.1.1" || code == "0.0.0" || code == "C.1.0" {
                r.meter_id = Some(first.to_owned());
            }
            continue;
        };
        let k = match unit.trim().to_ascii_lowercase().as_str() {
            "kwh" | "kw" => 1000.0,
            _ => 1.0,
        };
        let v = v * k;
        let add = |o: &mut Option<f64>, x: f64| *o = Some(o.unwrap_or(0.0) + x);
        match code {
            "1.8.0" => imp = Some(v),
            "1.8.1" | "1.8.2" => add(&mut imp, v),
            "2.8.0" => exp = Some(v),
            "2.8.1" | "2.8.2" => add(&mut exp, v),
            "1.7.0" | "16.7.0" => p_in = Some(v),
            "2.7.0" => p_out = Some(v),
            "21.7.0" => ph_in[0] = Some(v),
            "41.7.0" => ph_in[1] = Some(v),
            "61.7.0" => ph_in[2] = Some(v),
            "22.7.0" => ph_out[0] = Some(v),
            "42.7.0" => ph_out[1] = Some(v),
            "62.7.0" => ph_out[2] = Some(v),
            "31.7.0" => r.phase_current_a[0] = Some(v),
            "51.7.0" => r.phase_current_a[1] = Some(v),
            "71.7.0" => r.phase_current_a[2] = Some(v),
            "32.7.0" => r.phase_voltage_v[0] = Some(v),
            "52.7.0" => r.phase_voltage_v[1] = Some(v),
            "72.7.0" => r.phase_voltage_v[2] = Some(v),
            _ => {}
        }
    }
    r.import_wh = imp;
    r.export_wh = exp;
    r.power_w = match (p_in, p_out) {
        (Some(a), Some(b)) => Some(a - b),
        (a, b) => a.or(b.map(|x| -x)),
    };
    for i in 0..3 {
        r.phase_power_w[i] = match (ph_in[i], ph_out[i]) {
            (Some(a), Some(b)) => Some(a - b),
            (a, b) => a.or(b.map(|x| -x)),
        };
    }
    r
}

/// Finds a complete P1 telegram (`/` … `!CRC`) and checks its CRC where present.
pub fn p1_telegram(buf: &str) -> Option<(String, usize)> {
    let start = buf.find('/')?;
    let bang = buf[start..].find('!')? + start;
    let rest = &buf[bang + 1..];
    let eol = rest.find('\n')?;
    let crc_txt = rest[..eol].trim();
    let telegram = &buf[start..=bang];
    if crc_txt.len() == 4 {
        let want = u16::from_str_radix(crc_txt, 16).ok()?;
        if crc16(telegram.as_bytes()) != want {
            return Some((String::new(), bang + 1 + eol + 1));
        }
    }
    Some((telegram.to_owned(), bang + 1 + eol + 1))
}

// ---------------------------------------------------------------- driver

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Sml,
    P1,
    D0,
    /// DLMS/COSEM push data in HDLC or M-Bus frames, plain or encrypted.
    Dlms,
    /// Linky TIC, historic (1200 baud) or standard mode (9600 baud).
    Tic,
    /// SMA Energy Meter / Sunny Home Manager multicast datagrams.
    Speedwire,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum Link {
    Serial {
        device: String,
        #[serde(default)]
        baud: Option<u32>,
    },
    /// A TCP bridge (ser2net, ESP-based readers).
    Tcp { host: String, port: u16 },
    /// A WebSocket that streams the telegrams as text (P1 dongles such as the Homey
    /// Energy Dongle at `ws://<host>/ws`).
    #[serde(rename = "websocket")]
    WebSocket { url: String },
    /// UDP multicast in the local network (Speedwire).
    Multicast {
        /// Only datagrams of this meter serial number (all meters when absent).
        #[serde(default)]
        serial: Option<u32>,
        /// Local interface address to join the group on (default: any).
        #[serde(default)]
        interface: Option<std::net::Ipv4Addr>,
    },
}

// ---------------------------------------------------------------- TIC

/// Splits Linky TIC frames (`STX … ETX`) off `buf`: the last complete frame and how many
/// bytes were consumed.
pub fn tic_frame(buf: &[u8]) -> Option<(Vec<u8>, usize)> {
    let end = buf.iter().rposition(|b| *b == 0x03)?;
    let start = buf[..end].iter().rposition(|b| *b == 0x02)?;
    Some((buf[start + 1..end].to_vec(), end + 1))
}

/// Parses a TIC frame. Groups are `LF label SEP [date SEP] value SEP checksum CR` with
/// SP (historic mode) or HT (standard mode) as separator; groups with a wrong checksum are
/// skipped. Power is apparent power (VA), the closest a TIC frame offers.
pub fn tic_reading(frame: &[u8]) -> Reading {
    let mut r = Reading::default();
    let (mut s_in, mut s_out) = (None::<f64>, None::<f64>);
    let mut hc = [None::<f64>; 2];
    for g in frame.split(|b| *b == 0x0a) {
        let g = g.strip_suffix(&[0x0d]).unwrap_or(g);
        if g.len() < 4 {
            continue;
        }
        let standard = g.contains(&0x09);
        let sep = if standard { 0x09 } else { b' ' };
        let (body, ck) = (&g[..g.len() - 1], g[g.len() - 1]);
        // Standard mode sums the separator before the checksum, historic mode does not.
        let summed = if standard {
            body
        } else {
            &body[..body.len().saturating_sub(1)]
        };
        let sum = summed.iter().fold(0u32, |a, b| a + u32::from(*b));
        if ((sum & 0x3f) + 0x20) as u8 != ck {
            continue;
        }
        let parts: Vec<&[u8]> = body.split(|b| *b == sep).filter(|p| !p.is_empty()).collect();
        let (Some(label), Some(value)) = (parts.first(), parts.last()) else {
            continue;
        };
        let label = String::from_utf8_lossy(label);
        let text = String::from_utf8_lossy(value).into_owned();
        let num = text.trim().parse::<f64>().ok();
        match label.as_ref() {
            "ADCO" | "ADSC" => r.meter_id = Some(text),
            "PTEC" => r.tariff_period = Some(text.trim_end_matches('.').to_owned()),
            "DEMAIN" => r.tariff_tomorrow = Some(text),
            "BASE" | "EAST" => r.import_wh = num,
            "HCHC" => hc[0] = num,
            "HCHP" => hc[1] = num,
            // Tempo and EJP registers add up to the total.
            "BBRHCJB" | "BBRHPJB" | "BBRHCJW" | "BBRHPJW" | "BBRHCJR" | "BBRHPJR" | "EJPHN" | "EJPHPM" => {
                hc[0] = Some(hc[0].unwrap_or(0.0) + num.unwrap_or(0.0))
            }
            "EAIT" => r.export_wh = num,
            "PAPP" | "SINSTS" => s_in = num,
            "SINSTI" => s_out = num,
            "IINST" | "IINST1" | "IRMS1" => r.phase_current_a[0] = num,
            "IINST2" | "IRMS2" => r.phase_current_a[1] = num,
            "IINST3" | "IRMS3" => r.phase_current_a[2] = num,
            "URMS1" => r.phase_voltage_v[0] = num,
            "URMS2" => r.phase_voltage_v[1] = num,
            "URMS3" => r.phase_voltage_v[2] = num,
            _ => {}
        }
    }
    if r.import_wh.is_none() && (hc[0].is_some() || hc[1].is_some()) {
        r.import_wh = Some(hc[0].unwrap_or(0.0) + hc[1].unwrap_or(0.0));
    }
    if s_in.is_some() || s_out.is_some() {
        r.power_w = Some(s_in.unwrap_or(0.0) - s_out.unwrap_or(0.0));
    }
    r
}

// ---------------------------------------------------------------- Speedwire

/// Multicast group and port of SMA energy meter datagrams.
pub const SPEEDWIRE_GROUP: std::net::Ipv4Addr = std::net::Ipv4Addr::new(239, 12, 255, 254);
pub const SPEEDWIRE_PORT: u16 = 9522;

/// Parses an energy meter datagram: serial number and reading.
///
/// Layout: `SMA\0`, a 4-byte tag block, the group, then a data block with protocol id
/// 0x6069 (or 0x6081), SUSy id, serial number and a millisecond ticker, followed by OBIS
/// entries `[channel, index, type, tariff]` with 4-byte (instantaneous) or 8-byte
/// (counter) big-endian values.
pub fn speedwire_reading(d: &[u8]) -> Option<(u32, Reading)> {
    if d.len() < 28 || &d[..4] != b"SMA\0" {
        return None;
    }
    let proto = u16::from_be_bytes([d[16], d[17]]);
    if proto != 0x6069 && proto != 0x6081 {
        return None;
    }
    let data_len = usize::from(u16::from_be_bytes([d[12], d[13]]));
    let serial = u32::from_be_bytes([d[20], d[21], d[22], d[23]]);
    let end = (16 + data_len).min(d.len());
    let mut r = Reading {
        meter_id: Some(serial.to_string()),
        ..Default::default()
    };
    let (mut p_in, mut p_out) = (None, None);
    let mut ph_in = [None; 3];
    let mut ph_out = [None; 3];
    let mut i = 28;
    while i + 4 <= end {
        let (channel, index, ty) = (d[i], d[i + 1], d[i + 2]);
        i += 4;
        let n = match (channel, ty) {
            (144, _) => 4, // software version
            (_, 4) => 4,
            (_, 8) => 8,
            _ if channel == 0 && index == 0 => break, // end marker
            _ => break,
        };
        if i + n > end {
            break;
        }
        let v = if n == 4 {
            f64::from(u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]))
        } else {
            u64::from_be_bytes(d[i..i + 8].try_into().ok()?) as f64
        };
        i += n;
        if channel == 144 {
            continue;
        }
        match (index, ty) {
            (1, 4) => p_in = Some(v / 10.0),
            (2, 4) => p_out = Some(v / 10.0),
            // Counters in Ws.
            (1, 8) => r.import_wh = Some(v / 3600.0),
            (2, 8) => r.export_wh = Some(v / 3600.0),
            (21 | 41 | 61, 4) => ph_in[usize::from((index - 21) / 20)] = Some(v / 10.0),
            (22 | 42 | 62, 4) => ph_out[usize::from((index - 22) / 20)] = Some(v / 10.0),
            (31 | 51 | 71, 4) => r.phase_current_a[usize::from((index - 31) / 20)] = Some(v / 1000.0),
            (32 | 52 | 72, 4) => r.phase_voltage_v[usize::from((index - 32) / 20)] = Some(v / 1000.0),
            _ => {}
        }
    }
    if let (Some(a), Some(b)) = (p_in, p_out) {
        r.power_w = Some(a - b);
    }
    for k in 0..3 {
        if let (Some(a), Some(b)) = (ph_in[k], ph_out[k]) {
            r.phase_power_w[k] = Some(a - b);
        }
    }
    Some((serial, r))
}

fn speedwire_socket(interface: Option<std::net::Ipv4Addr>) -> std::io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol as SockProto, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(SockProto::UDP))?;
    // Other listeners (inverters' own software, a second HEMS) share the port.
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.bind(&std::net::SocketAddr::from(([0, 0, 0, 0], SPEEDWIRE_PORT)).into())?;
    s.join_multicast_v4(
        &SPEEDWIRE_GROUP,
        &interface.unwrap_or(std::net::Ipv4Addr::UNSPECIFIED),
    )?;
    s.set_nonblocking(true)?;
    tokio::net::UdpSocket::from_std(s.into())
}

async fn speedwire_reader(
    serial: Option<u32>,
    interface: Option<std::net::Ipv4Addr>,
    latest: Arc<Mutex<Option<(Reading, Timestamp)>>>,
) {
    loop {
        let sock = match speedwire_socket(interface) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("speedwire: {e}");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        let mut buf = [0u8; 1500];
        loop {
            let n = match tokio::time::timeout(Duration::from_secs(60), sock.recv(&mut buf)).await {
                Ok(Ok(n)) => n,
                _ => break,
            };
            if let Some((sn, r)) = speedwire_reading(&buf[..n])
                && serial.is_none_or(|want| want == sn)
                && r.power_w.is_some()
            {
                *latest.lock().unwrap() = Some((r, Timestamp::now()));
            }
        }
    }
}

pub struct MeterDriver {
    protocol: Protocol,
    link: Link,
    /// Decryption key for encrypted DLMS (from the grid operator).
    key: Option<[u8; 16]>,
    latest: Arc<Mutex<Option<(Reading, Timestamp)>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl MeterDriver {
    pub fn new(protocol: Protocol, link: Link) -> Self {
        Self {
            protocol,
            link,
            key: None,
            latest: Arc::new(Mutex::new(None)),
            task: None,
        }
    }
}

impl MeterDriver {
    /// With the AES key (32 hex digits) for encrypted DLMS push data.
    pub fn with_key(mut self, key: Option<&str>) -> Self {
        self.key = key.and_then(crate::dlms::parse_key);
        self
    }
}

impl Drop for MeterDriver {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// The text and binary frames of a WebSocket as one byte stream.
async fn ws_stream(url: &str) -> std::result::Result<Box<dyn tokio::io::AsyncRead + Unpin + Send>, String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::tungstenite::Message;
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| "websocket: timeout".to_owned())?
        .map_err(|e| e.to_string())?;
    let (rd, mut wr) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        while let Some(Ok(m)) = ws.next().await {
            let bytes = match m {
                Message::Text(t) => t.as_bytes().to_vec(),
                Message::Binary(b) => b.to_vec(),
                Message::Close(_) => break,
                _ => continue,
            };
            if wr.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    Ok(Box::new(rd))
}

async fn reader(
    protocol: Protocol,
    link: Link,
    key: Option<[u8; 16]>,
    latest: Arc<Mutex<Option<(Reading, Timestamp)>>>,
) {
    if let Link::Multicast { serial, interface } = link {
        return speedwire_reader(serial, interface, latest).await;
    }
    loop {
        let stream: std::result::Result<Box<dyn tokio::io::AsyncRead + Unpin + Send>, String> = match &link {
            Link::Tcp { host, port } => tokio::net::TcpStream::connect((host.as_str(), *port))
                .await
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>)
                .map_err(|e| e.to_string()),
            Link::Serial { device, baud } => {
                let default = match protocol {
                    Protocol::Sml | Protocol::Speedwire => 9600,
                    Protocol::P1 => 115_200,
                    Protocol::D0 => 9600,
                    Protocol::Dlms => 2400,
                    Protocol::Tic => 1200,
                };
                let b = tokio_serial::new(device, baud.unwrap_or(default));
                let b = match protocol {
                    Protocol::D0 | Protocol::Tic => b
                        .data_bits(tokio_serial::DataBits::Seven)
                        .parity(tokio_serial::Parity::Even),
                    // M-Bus HAN ports: 8E1.
                    Protocol::Dlms => b.parity(tokio_serial::Parity::Even),
                    _ => b,
                };
                tokio_serial::SerialStream::open(&b)
                    .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>)
                    .map_err(|e| e.to_string())
            }
            Link::WebSocket { url } => ws_stream(url).await,
            Link::Multicast { .. } => unreachable!("handled above"),
        };
        let mut s = match stream {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("meter: {e}");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        let mut buf: Vec<u8> = Vec::with_capacity(8192);
        let mut chunk = [0u8; 1024];
        loop {
            let n = match tokio::time::timeout(Duration::from_secs(60), s.read(&mut chunk)).await {
                Ok(Ok(n)) if n > 0 => n,
                _ => break,
            };
            buf.extend_from_slice(&chunk[..n]);
            let now = Timestamp::now();
            match protocol {
                Protocol::Sml => {
                    let (frames, used) = sml_frames(&buf);
                    if let Some(f) = frames.last() {
                        let r = sml_reading(f);
                        if r.import_wh.is_some() || r.power_w.is_some() {
                            *latest.lock().unwrap() = Some((r, now));
                        }
                    }
                    buf.drain(..used.min(buf.len()));
                }
                Protocol::Speedwire => buf.clear(),
                Protocol::Dlms => {
                    let (h, hu) = crate::dlms::hdlc_frames(&buf);
                    let (m, mu) = crate::dlms::mbus_frames(&buf);
                    let used = hu.max(mu);
                    if let Some(r) = h
                        .iter()
                        .chain(&m)
                        .rev()
                        .find_map(|apdu| crate::dlms::apdu_reading(apdu, key.as_ref()))
                    {
                        *latest.lock().unwrap() = Some((r, now));
                    }
                    buf.drain(..used.min(buf.len()));
                    if buf.len() > 16_384 {
                        buf.clear();
                    }
                }
                Protocol::Tic => {
                    // TIC is 7-bit; strip the parity bit a raw 8N1 bridge may pass on.
                    if let Some((f, used)) = tic_frame(&buf) {
                        let f: Vec<u8> = f.iter().map(|b| b & 0x7f).collect();
                        let r = tic_reading(&f);
                        if r.import_wh.is_some() || r.power_w.is_some() {
                            *latest.lock().unwrap() = Some((r, now));
                        }
                        buf.drain(..used.min(buf.len()));
                    } else if buf.len() > 16_384 {
                        buf.clear();
                    }
                }
                Protocol::P1 | Protocol::D0 => {
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((t, used)) = p1_telegram(&text) {
                        if !t.is_empty() {
                            *latest.lock().unwrap() = Some((ascii_reading(&t), now));
                        }
                        buf.drain(..used.min(buf.len()));
                    } else if buf.len() > 16_384 {
                        buf.clear();
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[async_trait]
impl Driver for MeterDriver {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
            Capability::Reads(Channel::EnergyOut),
            Capability::Reads(Channel::TariffPeriod),
            Capability::Reads(Channel::TariffTomorrow),
        ];
        for p in Phase::ALL {
            caps.push(Capability::Reads(Channel::PhasePower(p)));
            caps.push(Capability::Reads(Channel::PhaseCurrent(p)));
            caps.push(Capability::Reads(Channel::PhaseVoltage(p)));
        }
        let id = self
            .latest
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|(r, _)| r.meter_id.clone());
        DeviceDescription {
            vendor: "Meter".into(),
            model: format!("{:?}", self.protocol),
            serial: id,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: caps,
            }],
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(2)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.task.is_none() {
            self.task = Some(tokio::spawn(reader(
                self.protocol,
                self.link.clone(),
                self.key,
                self.latest.clone(),
            )));
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let Some((r, at)) = self.latest.lock().unwrap().clone() else {
            return Ok(Vec::new());
        };
        // Values older than a minute are stale.
        if cx.now().as_second() - at.as_second() > 60 {
            return Err(Error::Timeout);
        }
        let mut out = Vec::new();
        let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("meter", c, v, at));
        if let Some(p) = r.power_w {
            push(Channel::Power, Value::Power(Power::watts(p)));
        }
        if let Some(e) = r.import_wh {
            push(Channel::EnergyIn, Value::Energy(Energy::wh(e)));
        }
        if let Some(e) = r.export_wh {
            push(Channel::EnergyOut, Value::Energy(Energy::wh(e)));
        }
        if let Some(t) = &r.tariff_period {
            push(Channel::TariffPeriod, Value::Text(t.clone()));
        }
        if let Some(t) = &r.tariff_tomorrow {
            push(Channel::TariffTomorrow, Value::Text(t.clone()));
        }
        for (i, p) in Phase::ALL.iter().enumerate() {
            if let Some(w) = r.phase_power_w[i] {
                push(Channel::PhasePower(*p), Value::Power(Power::watts(w)));
            }
            if let Some(a) = r.phase_current_a[i] {
                push(Channel::PhaseCurrent(*p), Value::Current(Current::amps(a)));
            }
            if let Some(v) = r.phase_voltage_v[i] {
                push(Channel::PhaseVoltage(*p), Value::Number(v));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}: meters are read-only")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an SML list entry.
    fn entry(obis: [u8; 6], unit: u8, scaler: i8, value: i64) -> Vec<u8> {
        let mut v = vec![0x77, 0x07];
        v.extend_from_slice(&obis);
        v.push(0x01); // status
        v.push(0x01); // valTime
        v.extend_from_slice(&[0x62, unit]);
        v.extend_from_slice(&[0x52, scaler as u8]);
        v.push(0x59); // Int64
        v.extend_from_slice(&value.to_be_bytes());
        v.push(0x01); // signature
        v
    }

    #[test]
    fn sml_values() {
        let mut list = vec![0x73];
        list.extend(entry([1, 0, 1, 8, 0, 255], 30, -1, 123_456_789));
        list.extend(entry([1, 0, 2, 8, 0, 255], 30, -1, 5_000));
        list.extend(entry([1, 0, 16, 7, 0, 255], 27, 0, -1234));
        let mut frame = vec![0x1b, 0x1b, 0x1b, 0x1b, 1, 1, 1, 1];
        frame.extend(&list);
        frame.extend([0x00, 0x1b, 0x1b, 0x1b, 0x1b, 0x1a, 0x01, 0xab, 0xcd]);
        let (frames, used) = sml_frames(&frame);
        assert_eq!(frames.len(), 1);
        assert_eq!(used, frame.len());
        let r = sml_reading(&frames[0]);
        assert_eq!(r.import_wh, Some(12_345_678.9));
        assert_eq!(r.export_wh, Some(500.0));
        assert_eq!(r.power_w, Some(-1234.0));
    }

    #[test]
    fn p1_telegram_with_crc() {
        let body = "/ISk5\\2MT382-1000\r\n\r\n1-3:0.2.8(50)\r\n0-0:96.1.1(4B384547303034303436333935353037)\r\n\
1-0:1.8.1(000123.456*kWh)\r\n1-0:1.8.2(000100.000*kWh)\r\n1-0:2.8.1(000010.000*kWh)\r\n1-0:2.8.2(000005.000*kWh)\r\n\
1-0:1.7.0(01.193*kW)\r\n1-0:2.7.0(00.000*kW)\r\n1-0:21.7.0(00.500*kW)\r\n1-0:31.7.0(002*A)\r\n1-0:32.7.0(230.1*V)\r\n!";
        let crc = crc16(body.as_bytes());
        let text = format!("garbage{body}{crc:04X}\r\n");
        let (t, used) = p1_telegram(&text).unwrap();
        assert_eq!(used, text.len());
        let r = ascii_reading(&t);
        assert_eq!(r.import_wh, Some(223_456.0));
        assert_eq!(r.export_wh, Some(15_000.0));
        assert_eq!(r.power_w, Some(1193.0));
        assert_eq!(r.phase_power_w[0], Some(500.0));
        assert_eq!(r.phase_voltage_v[0], Some(230.1));
        // Corrupted telegrams are skipped.
        let bad = format!("{}{:04X}\r\n", body.replace("123.456", "923.456"), crc);
        assert_eq!(p1_telegram(&bad).unwrap().0, "");
    }

    #[test]
    fn d0_lines() {
        let r = ascii_reading(
            "/EBZ5DD3BZ06ETA_107\r\n\r\n1-0:0.0.0*255(1EBZ0100507409)\r\n1-0:1.8.0*255(00012345.6789*kWh)\r\n1-0:16.7.0*255(000123.45*W)\r\n!\r\n",
        );
        assert_eq!(r.import_wh, Some(12_345_678.9));
        assert!(r.power_w.is_some());
    }

    #[test]
    fn speedwire_datagram() {
        let mut body: Vec<u8> = vec![0x60, 0x69, 0x01, 0x74];
        body.extend(1_900_000_001u32.to_be_bytes());
        body.extend(1234u32.to_be_bytes());
        let mut obis = |c: u8, t: u8, v: u64| {
            body.extend([0, c, t, 0]);
            if t == 8 {
                body.extend(v.to_be_bytes());
            } else {
                body.extend((v as u32).to_be_bytes());
            }
        };
        obis(1, 4, 12_345);
        obis(1, 8, 3_600_000);
        obis(2, 4, 0);
        obis(2, 8, 1_800_000);
        obis(21, 4, 5000);
        obis(22, 4, 0);
        obis(32, 4, 230_123);
        body.extend([144, 0, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0]);
        let mut d = b"SMA\0\x00\x04\x02\xa0\x00\x00\x00\x01".to_vec();
        d.extend((body.len() as u16).to_be_bytes());
        d.extend([0x00, 0x10]);
        d.extend(body);
        let (sn, r) = speedwire_reading(&d).unwrap();
        assert_eq!(sn, 1_900_000_001);
        assert_eq!(r.power_w, Some(1234.5));
        assert_eq!(r.import_wh, Some(1000.0));
        assert_eq!(r.export_wh, Some(500.0));
        assert_eq!(r.phase_power_w[0], Some(500.0));
        assert_eq!(r.phase_voltage_v[0], Some(230.123));
    }
}

#[cfg(test)]
mod tic_tests {
    use super::*;

    /// A TIC group with its checksum.
    fn group(parts: &[&str], standard: bool) -> Vec<u8> {
        let sep = if standard { '\t' } else { ' ' };
        let mut body = parts.join(&sep.to_string());
        if standard {
            body.push(sep);
        }
        let sum: u32 = body.bytes().map(u32::from).sum();
        let ck = ((sum & 0x3f) + 0x20) as u8 as char;
        if !standard {
            body.push(sep);
        }
        format!("\n{body}{ck}\r").into_bytes()
    }

    #[test]
    fn historic_mode() {
        let mut f = vec![0x02];
        f.extend(group(&["ADCO", "031762120000"], false));
        f.extend(group(&["HCHC", "001234567"], false));
        f.extend(group(&["HCHP", "000100000"], false));
        f.extend(group(&["IINST", "005"], false));
        f.extend(group(&["PAPP", "01150"], false));
        f.extend(group(&["PTEC", "HPJR"], false));
        f.extend(group(&["DEMAIN", "BLEU"], false));
        // A group with a broken checksum is ignored.
        f.extend(b"\nIMAX 090 X\r");
        f.push(0x03);
        let (frame, used) = tic_frame(&f).unwrap();
        assert_eq!(used, f.len());
        let r = tic_reading(&frame);
        assert_eq!(r.meter_id.as_deref(), Some("031762120000"));
        assert_eq!(r.import_wh, Some(1_334_567.0));
        assert_eq!(r.power_w, Some(1150.0));
        assert_eq!(r.phase_current_a[0], Some(5.0));
        assert_eq!(r.tariff_period.as_deref(), Some("HPJR"));
        assert_eq!(r.tariff_tomorrow.as_deref(), Some("BLEU"));
    }

    #[test]
    fn standard_mode_with_injection() {
        let mut f = vec![0x02];
        f.extend(group(&["ADSC", "041876097104"], true));
        f.extend(group(&["EAST", "008345093"], true));
        f.extend(group(&["EAIT", "000123456"], true));
        f.extend(group(&["SINSTS", "00000"], true));
        f.extend(group(&["SINSTI", "02350"], true));
        f.extend(group(&["URMS1", "238"], true));
        f.extend(group(&["SMAXSN", "H240101123000", "05500"], true));
        f.push(0x03);
        let (frame, _) = tic_frame(&f).unwrap();
        let r = tic_reading(&frame);
        assert_eq!(r.import_wh, Some(8_345_093.0));
        assert_eq!(r.export_wh, Some(123_456.0));
        assert_eq!(r.power_w, Some(-2350.0));
        assert_eq!(r.phase_voltage_v[0], Some(238.0));
    }
}
