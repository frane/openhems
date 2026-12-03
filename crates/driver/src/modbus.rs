//! Modbus transports: TCP, RTU over serial, RTU over TCP, UDP, and an in-memory register
//! bank for tests and simulation. All share [`Bus`]; connections are re-established
//! lazily after errors.

use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_modbus::Slave;
use tokio_modbus::client::{Context, Reader, Writer};
use tokio_modbus::prelude::SlaveContext;

use crate::codec::{RegType, WordOrder, decode, decode_string, encode};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Table {
    Holding,
    Input,
    Coil,
    Discrete,
}

#[async_trait]
pub trait Bus: Send {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>>;
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()>;
    /// Function 16 even for a single register (devices that reject function 06).
    async fn write_multiple(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        self.write_registers(unit, addr, words).await
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()>;
    /// Drops the connection; the next call reconnects.
    async fn reset(&mut self);
    fn describe(&self) -> String;
}

/// Reads a typed value.
pub async fn read_value(
    bus: &mut dyn Bus,
    unit: u8,
    table: Table,
    addr: u16,
    ty: RegType,
    order: WordOrder,
) -> Result<Option<f64>> {
    let w = bus.read(unit, table, addr, ty.words()).await?;
    if ty.is_unimplemented(&w) {
        return Ok(None);
    }
    Ok(decode(&w, ty, order))
}

pub async fn read_string(bus: &mut dyn Bus, unit: u8, table: Table, addr: u16, words: u16) -> Result<String> {
    Ok(decode_string(&bus.read(unit, table, addr, words).await?))
}

/// Writes a typed value (single-register write for one word).
pub async fn write_value(
    bus: &mut dyn Bus,
    unit: u8,
    addr: u16,
    value: f64,
    ty: RegType,
    order: WordOrder,
) -> Result<()> {
    bus.write_registers(unit, addr, &encode(value, ty, order)).await
}

fn map_err(e: tokio_modbus::Error) -> Error {
    match e {
        tokio_modbus::Error::Transport(io) if io.kind() == std::io::ErrorKind::TimedOut => Error::Timeout,
        tokio_modbus::Error::Transport(io) => Error::Connect(io.to_string()),
        tokio_modbus::Error::Protocol(p) => Error::Protocol(p.to_string()),
    }
}

fn exception(e: tokio_modbus::ExceptionCode) -> Error {
    Error::Device(format!("Modbus exception {e:?}"))
}

/// How to reach the device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum Endpoint {
    Tcp {
        host: String,
        #[serde(default = "port502")]
        port: u16,
    },
    RtuOverTcp {
        host: String,
        port: u16,
    },
    Udp {
        host: String,
        #[serde(default = "port502")]
        port: u16,
    },
    /// Modbus RTU frames wrapped in the Solarman V5 protocol of Wi-Fi data loggers (Deye,
    /// Sofar, Solis and others), TCP port 8899, addressed by the logger's serial number.
    Solarman {
        host: String,
        #[serde(default = "port8899")]
        port: u16,
        /// Serial number of the data logger (printed on the stick).
        logger_serial: u32,
    },
    /// GoodWe inverters over their Wi-Fi module: an RTU frame per UDP datagram to port
    /// 8899, answered with `AA 55` before the unit address.
    Aa55 {
        host: String,
        #[serde(default = "port8899")]
        port: u16,
    },
    /// Through an EyeBond Wi-Fi collector (SmartESS, WatchPower, DESS Monitor), which
    /// connects to OpenHEMS: on request when `host` is the collector's address (callback),
    /// or by itself when the router points its cloud names here (redirect).
    Eybond {
        /// Address of the collector; empty to accept any collector (redirect).
        #[serde(default)]
        host: String,
        /// TCP port OpenHEMS listens on: 8899 for the callback, the cloud port (502 or
        /// 18899) for a redirect.
        #[serde(default = "port8899")]
        port: u16,
        /// Own address told to the collector; found from the route to it when empty.
        #[serde(default)]
        callback_host: String,
    },
    Rtu {
        device: String,
        #[serde(default = "baud")]
        baud: u32,
        #[serde(default = "parity")]
        parity: String,
        #[serde(default = "one")]
        stop_bits: u8,
    },
    /// Modbus ASCII on a serial line (`:`, hex digits, LRC, CR LF), as some older chargers use.
    Ascii {
        device: String,
        #[serde(default = "baud")]
        baud: u32,
        #[serde(default = "parity")]
        parity: String,
        #[serde(default = "one")]
        stop_bits: u8,
    },
    /// Modbus ASCII through a serial-to-Ethernet adapter in transparent mode.
    AsciiOverTcp {
        host: String,
        port: u16,
    },
}

fn port502() -> u16 {
    502
}
fn port8899() -> u16 {
    8899
}
fn baud() -> u32 {
    9600
}
fn parity() -> String {
    "none".into()
}
fn one() -> u8 {
    1
}

/// A Modbus client over tokio-modbus (TCP, RTU, RTU over TCP) with reconnects, a timeout
/// per request and an optional pause between requests (slow serial devices).
pub struct Client {
    endpoint: Endpoint,
    ctx: Option<Context>,
    pub timeout: Duration,
    pub pause: Duration,
}

impl Client {
    pub fn new(endpoint: Endpoint) -> Self {
        let pause = if matches!(endpoint, Endpoint::Rtu { .. }) {
            Duration::from_millis(30)
        } else {
            Duration::ZERO
        };
        Self {
            endpoint,
            ctx: None,
            timeout: Duration::from_secs(3),
            pause,
        }
    }

    async fn ctx(&mut self) -> Result<&mut Context> {
        if self.ctx.is_none() {
            let ctx = match &self.endpoint {
                Endpoint::Tcp { host, port } => {
                    let s = tokio::time::timeout(
                        self.timeout,
                        tokio::net::TcpStream::connect((host.as_str(), *port)),
                    )
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|e| Error::Connect(e.to_string()))?;
                    s.set_nodelay(true).ok();
                    tokio_modbus::client::tcp::attach(s)
                }
                Endpoint::RtuOverTcp { host, port } => {
                    let s = tokio::time::timeout(
                        self.timeout,
                        tokio::net::TcpStream::connect((host.as_str(), *port)),
                    )
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|e| Error::Connect(e.to_string()))?;
                    tokio_modbus::client::rtu::attach(s)
                }
                Endpoint::Rtu {
                    device,
                    baud,
                    parity,
                    stop_bits,
                } => {
                    let parity = match parity.as_str() {
                        "even" => tokio_serial::Parity::Even,
                        "odd" => tokio_serial::Parity::Odd,
                        _ => tokio_serial::Parity::None,
                    };
                    let stop = if *stop_bits == 2 {
                        tokio_serial::StopBits::Two
                    } else {
                        tokio_serial::StopBits::One
                    };
                    let builder = tokio_serial::new(device, *baud).parity(parity).stop_bits(stop);
                    let port = tokio_serial::SerialStream::open(&builder)
                        .map_err(|e| Error::Connect(e.to_string()))?;
                    tokio_modbus::client::rtu::attach(port)
                }
                Endpoint::Udp { .. } => return Err(Error::Config("use UdpClient for Modbus UDP".into())),
                Endpoint::Aa55 { .. } => return Err(Error::Config("use Aa55Client for AA55".into())),
                Endpoint::Solarman { .. } => {
                    return Err(Error::Config("use SolarmanClient for Solarman loggers".into()));
                }
                Endpoint::Eybond { .. } => {
                    return Err(Error::Config("use EybondClient for EyeBond collectors".into()));
                }
                Endpoint::Ascii { .. } | Endpoint::AsciiOverTcp { .. } => {
                    return Err(Error::Config("use AsciiClient for Modbus ASCII".into()));
                }
            };
            self.ctx = Some(ctx);
        }
        Ok(self.ctx.as_mut().expect("set"))
    }

    async fn run<T>(
        &mut self,
        unit: u8,
        f: impl for<'a> FnOnce(&'a mut Context) -> futures::future::BoxFuture<'a, tokio_modbus::Result<T>> + Send,
    ) -> Result<T> {
        if !self.pause.is_zero() {
            tokio::time::sleep(self.pause).await;
        }
        let timeout = self.timeout;
        let ctx = self.ctx().await?;
        ctx.set_slave(Slave(unit));
        let r = tokio::time::timeout(timeout, f(ctx)).await;
        match r {
            Err(_) => {
                self.ctx = None;
                Err(Error::Timeout)
            }
            Ok(Err(e)) => {
                self.ctx = None;
                Err(map_err(e))
            }
            Ok(Ok(Err(ex))) => Err(exception(ex)),
            Ok(Ok(Ok(v))) => Ok(v),
        }
    }
}

#[async_trait]
impl Bus for Client {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        match table {
            Table::Holding => {
                self.run(unit, move |c| Box::pin(c.read_holding_registers(addr, count)))
                    .await
            }
            Table::Input => {
                self.run(unit, move |c| Box::pin(c.read_input_registers(addr, count)))
                    .await
            }
            Table::Coil => self
                .run(unit, move |c| Box::pin(c.read_coils(addr, count)))
                .await
                .map(|v| v.into_iter().map(u16::from).collect()),
            Table::Discrete => self
                .run(unit, move |c| Box::pin(c.read_discrete_inputs(addr, count)))
                .await
                .map(|v| v.into_iter().map(u16::from).collect()),
        }
    }

    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let words = words.to_vec();
        if words.len() == 1 {
            let w = words[0];
            self.run(unit, move |c| Box::pin(c.write_single_register(addr, w)))
                .await
        } else {
            self.run(unit, move |c| {
                Box::pin(async move { c.write_multiple_registers(addr, &words).await })
            })
            .await
        }
    }

    async fn write_multiple(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let words = words.to_vec();
        self.run(unit, move |c| {
            Box::pin(async move { c.write_multiple_registers(addr, &words).await })
        })
        .await
    }

    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        self.run(unit, move |c| Box::pin(c.write_single_coil(addr, on)))
            .await
    }

    async fn reset(&mut self) {
        if let Some(mut c) = self.ctx.take() {
            use tokio_modbus::client::Client as _;
            let _ = c.disconnect().await;
        }
    }

    fn describe(&self) -> String {
        format!("{:?}", self.endpoint)
    }
}

// ---- Modbus UDP: MBAP frames over datagrams (own codec). ----

/// Encodes a request PDU into an MBAP frame.
pub fn mbap(transaction: u16, unit: u8, pdu: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(7 + pdu.len());
    f.extend_from_slice(&transaction.to_be_bytes());
    f.extend_from_slice(&0u16.to_be_bytes());
    f.extend_from_slice(&((pdu.len() + 1) as u16).to_be_bytes());
    f.push(unit);
    f.extend_from_slice(pdu);
    f
}

/// Parses an MBAP response: (transaction, unit, pdu).
pub fn parse_mbap(frame: &[u8]) -> Result<(u16, u8, &[u8])> {
    if frame.len() < 8 {
        return Err(Error::Protocol("short frame".into()));
    }
    let tid = u16::from_be_bytes([frame[0], frame[1]]);
    let len = u16::from_be_bytes([frame[4], frame[5]]) as usize;
    if frame.len() < 6 + len {
        return Err(Error::Protocol("truncated frame".into()));
    }
    Ok((tid, frame[6], &frame[7..6 + len]))
}

/// Request PDU for a read.
pub fn read_pdu(table: Table, addr: u16, count: u16) -> Vec<u8> {
    let fc = match table {
        Table::Coil => 1,
        Table::Discrete => 2,
        Table::Holding => 3,
        Table::Input => 4,
    };
    let mut p = vec![fc];
    p.extend_from_slice(&addr.to_be_bytes());
    p.extend_from_slice(&count.to_be_bytes());
    p
}

/// Decodes a read response PDU into words (bits as 0/1 words for coil tables).
pub fn parse_read(table: Table, count: u16, pdu: &[u8]) -> Result<Vec<u16>> {
    if pdu.is_empty() {
        return Err(Error::Protocol("empty response".into()));
    }
    if pdu[0] & 0x80 != 0 {
        return Err(Error::Device(format!(
            "Modbus exception {}",
            pdu.get(1).copied().unwrap_or(0)
        )));
    }
    let n = *pdu
        .get(1)
        .ok_or_else(|| Error::Protocol("no byte count".into()))? as usize;
    let data = pdu
        .get(2..2 + n)
        .ok_or_else(|| Error::Protocol("short data".into()))?;
    Ok(match table {
        Table::Holding | Table::Input => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect(),
        Table::Coil | Table::Discrete => (0..count as usize)
            .map(|i| u16::from((data[i / 8] >> (i % 8)) & 1))
            .collect(),
    })
}

pub fn write_pdu(addr: u16, words: &[u16]) -> Vec<u8> {
    if words.len() == 1 {
        let mut p = vec![6];
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&words[0].to_be_bytes());
        p
    } else {
        let mut p = vec![16];
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&(words.len() as u16).to_be_bytes());
        p.push((words.len() * 2) as u8);
        for w in words {
            p.extend_from_slice(&w.to_be_bytes());
        }
        p
    }
}

pub struct UdpClient {
    host: String,
    port: u16,
    sock: Option<tokio::net::UdpSocket>,
    tid: u16,
    pub timeout: Duration,
}

impl UdpClient {
    pub fn new(host: &str, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            sock: None,
            tid: 0,
            timeout: Duration::from_secs(2),
        }
    }

    async fn call(&mut self, unit: u8, pdu: Vec<u8>) -> Result<Vec<u8>> {
        if self.sock.is_none() {
            let s = tokio::net::UdpSocket::bind("0.0.0.0:0")
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            s.connect((self.host.as_str(), self.port))
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            self.sock = Some(s);
        }
        self.tid = self.tid.wrapping_add(1);
        let tid = self.tid;
        let sock = self.sock.as_ref().expect("set");
        sock.send(&mbap(tid, unit, &pdu))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = [0u8; 300];
        loop {
            let n = tokio::time::timeout(self.timeout, sock.recv(&mut buf))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            let (rt, _, p) = parse_mbap(&buf[..n])?;
            if rt == tid {
                return Ok(p.to_vec());
            }
        }
    }
}

#[async_trait]
impl Bus for UdpClient {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let p = self.call(unit, read_pdu(table, addr, count)).await?;
        parse_read(table, count, &p)
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let p = self.call(unit, write_pdu(addr, words)).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device(format!(
                "Modbus exception {}",
                p.get(1).copied().unwrap_or(0)
            )));
        }
        Ok(())
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let mut pdu = vec![5];
        pdu.extend_from_slice(&addr.to_be_bytes());
        pdu.extend_from_slice(&(if on { 0xFF00u16 } else { 0 }).to_be_bytes());
        let p = self.call(unit, pdu).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device("Modbus exception".into()));
        }
        Ok(())
    }
    async fn reset(&mut self) {
        self.sock = None;
    }
    fn describe(&self) -> String {
        format!("udp://{}:{}", self.host, self.port)
    }
}

// ---- GoodWe AA55 over UDP. ----

pub struct Aa55Client {
    host: String,
    port: u16,
    sock: Option<tokio::net::UdpSocket>,
    pub timeout: Duration,
}

impl Aa55Client {
    pub fn new(host: &str, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            sock: None,
            timeout: Duration::from_secs(2),
        }
    }

    async fn call(&mut self, unit: u8, pdu: Vec<u8>) -> Result<Vec<u8>> {
        if self.sock.is_none() {
            let s = tokio::net::UdpSocket::bind("0.0.0.0:0")
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            s.connect((self.host.as_str(), self.port))
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            self.sock = Some(s);
        }
        let sock = self.sock.as_ref().expect("set");
        sock.send(&rtu_frame(unit, &pdu))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = [0u8; 600];
        let n = tokio::time::timeout(self.timeout, sock.recv(&mut buf))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        aa55_pdu(&buf[..n]).map(<[u8]>::to_vec)
    }
}

/// The PDU of an `AA 55` answer (function code onwards, without the CRC).
pub fn aa55_pdu(b: &[u8]) -> Result<&[u8]> {
    if b.len() < 6 || b[0] != 0xAA || b[1] != 0x55 {
        return Err(Error::Protocol("not an AA55 answer".into()));
    }
    if b[3] & 0x80 != 0 {
        return Err(Error::Device(format!("Modbus exception {}", b[4])));
    }
    Ok(&b[3..b.len() - 2])
}

#[async_trait]
impl Bus for Aa55Client {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let p = self.call(unit, read_pdu(table, addr, count)).await?;
        parse_read(table, count, &p)
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        self.call(unit, write_pdu(addr, words)).await.map(|_| ())
    }
    async fn write_coil(&mut self, _unit: u8, _addr: u16, _on: bool) -> Result<()> {
        Err(Error::Unsupported("coils over AA55".into()))
    }
    async fn reset(&mut self) {
        self.sock = None;
    }
    fn describe(&self) -> String {
        format!("aa55://{}:{}", self.host, self.port)
    }
}

// ---- Solarman V5. ----

/// CRC-16/Modbus.
pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// An RTU frame: unit, PDU, CRC (little endian).
pub fn rtu_frame(unit: u8, pdu: &[u8]) -> Vec<u8> {
    let mut f = vec![unit];
    f.extend_from_slice(pdu);
    let c = crc16_modbus(&f);
    f.extend_from_slice(&c.to_le_bytes());
    f
}

/// The PDU of an RTU response after checking its CRC.
pub fn parse_rtu(frame: &[u8]) -> Result<&[u8]> {
    if frame.len() < 4 {
        return Err(Error::Device("short RTU frame".into()));
    }
    let (body, crc) = frame.split_at(frame.len() - 2);
    if crc16_modbus(body).to_le_bytes() != crc {
        return Err(Error::Device("RTU checksum mismatch".into()));
    }
    Ok(&body[1..])
}

/// A Solarman V5 request: header (start, length, control 0x4510, sequence, logger serial),
/// payload (frame type 2, sensor type, three zero time fields, the RTU frame), checksum
/// over everything after the start byte, end 0x15.
pub fn solarman_request(seq: u16, logger_serial: u32, rtu: &[u8]) -> Vec<u8> {
    let mut payload = vec![0x02, 0x00, 0x00];
    payload.extend_from_slice(&[0; 12]);
    payload.extend_from_slice(rtu);
    let mut f = vec![0xa5];
    f.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    f.extend_from_slice(&0x4510u16.to_le_bytes());
    f.extend_from_slice(&seq.to_le_bytes());
    f.extend_from_slice(&logger_serial.to_le_bytes());
    f.extend_from_slice(&payload);
    let sum = f[1..].iter().fold(0u8, |a, b| a.wrapping_add(*b));
    f.push(sum);
    f.push(0x15);
    f
}

/// The RTU frame of a Solarman V5 response (control 0x1510): payload after frame type,
/// status and three time fields. Other frames (heartbeats) give `None`.
pub fn solarman_response(frame: &[u8]) -> Result<Option<Vec<u8>>> {
    if frame.len() < 13 || frame[0] != 0xa5 || frame[frame.len() - 1] != 0x15 {
        return Err(Error::Device("not a Solarman frame".into()));
    }
    let len = usize::from(u16::from_le_bytes([frame[1], frame[2]]));
    if frame.len() != 11 + len + 2 {
        return Err(Error::Device("Solarman length mismatch".into()));
    }
    let sum = frame[1..frame.len() - 2]
        .iter()
        .fold(0u8, |a, b| a.wrapping_add(*b));
    if sum != frame[frame.len() - 2] {
        return Err(Error::Device("Solarman checksum mismatch".into()));
    }
    if u16::from_le_bytes([frame[3], frame[4]]) != 0x1510 {
        return Ok(None);
    }
    let payload = &frame[11..11 + len];
    Ok(payload.get(14..).map(<[u8]>::to_vec))
}

pub struct SolarmanClient {
    host: String,
    port: u16,
    serial: u32,
    stream: Option<tokio::net::TcpStream>,
    seq: u16,
    pub timeout: Duration,
}

impl SolarmanClient {
    pub fn new(host: &str, port: u16, serial: u32) -> Self {
        Self {
            host: host.into(),
            port,
            serial,
            stream: None,
            seq: 0,
            timeout: Duration::from_secs(5),
        }
    }

    async fn call(&mut self, unit: u8, pdu: Vec<u8>) -> Result<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if self.stream.is_none() {
            let s = tokio::time::timeout(
                self.timeout,
                tokio::net::TcpStream::connect((self.host.as_str(), self.port)),
            )
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
            self.stream = Some(s);
        }
        self.seq = self.seq.wrapping_add(1);
        let req = solarman_request(self.seq, self.serial, &rtu_frame(unit, &pdu));
        let timeout = self.timeout;
        let s = self.stream.as_mut().expect("set");
        let r = async {
            s.write_all(&req)
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            loop {
                let mut head = [0u8; 11];
                s.read_exact(&mut head)
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                let len = usize::from(u16::from_le_bytes([head[1], head[2]]));
                let mut rest = vec![0u8; len + 2];
                s.read_exact(&mut rest)
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                let mut frame = head.to_vec();
                frame.extend(rest);
                if let Some(rtu) = solarman_response(&frame)? {
                    return parse_rtu(&rtu).map(<[u8]>::to_vec);
                }
            }
        };
        match tokio::time::timeout(timeout, r).await {
            Ok(Ok(p)) => Ok(p),
            Ok(Err(e)) => {
                self.stream = None;
                Err(e)
            }
            Err(_) => {
                self.stream = None;
                Err(Error::Timeout)
            }
        }
    }
}

#[async_trait]
impl Bus for SolarmanClient {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let p = self.call(unit, read_pdu(table, addr, count)).await?;
        parse_read(table, count, &p)
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let p = self.call(unit, write_pdu(addr, words)).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device(format!(
                "Modbus exception {}",
                p.get(1).copied().unwrap_or(0)
            )));
        }
        Ok(())
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let mut pdu = vec![5];
        pdu.extend_from_slice(&addr.to_be_bytes());
        pdu.extend_from_slice(&(if on { 0xFF00u16 } else { 0 }).to_be_bytes());
        let p = self.call(unit, pdu).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device("Modbus exception".into()));
        }
        Ok(())
    }
    async fn reset(&mut self) {
        self.stream = None;
    }
    fn describe(&self) -> String {
        format!("solarman://{}:{} (logger {})", self.host, self.port, self.serial)
    }
}

// ---- EyeBond collectors. ----

/// Modbus RTU through an EyeBond collector.
pub struct EybondClient(pub crate::eybond::Collector);

impl EybondClient {
    pub fn new(host: &str, port: u16, callback_host: &str) -> Self {
        Self(crate::eybond::Collector::new(host, port, callback_host))
    }

    async fn call(&mut self, unit: u8, pdu: Vec<u8>) -> Result<Vec<u8>> {
        let answer = self
            .0
            .exchange(&rtu_frame(unit, &pdu), crate::eybond::rtu_complete)
            .await?;
        let n = answer.len();
        let pdu = parse_rtu(&answer)?;
        if answer.first() != Some(&unit) {
            return Err(Error::Protocol(format!(
                "answer from unit {:?}, not {unit} ({n} bytes)",
                answer.first()
            )));
        }
        Ok(pdu.to_vec())
    }
}

#[async_trait]
impl Bus for EybondClient {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let p = self.call(unit, read_pdu(table, addr, count)).await?;
        parse_read(table, count, &p)
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let p = self.call(unit, write_pdu(addr, words)).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device(format!(
                "Modbus exception {}",
                p.get(1).copied().unwrap_or(0)
            )));
        }
        Ok(())
    }
    async fn write_multiple(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let mut pdu = vec![16];
        pdu.extend_from_slice(&addr.to_be_bytes());
        pdu.extend_from_slice(&(words.len() as u16).to_be_bytes());
        pdu.push((words.len() * 2) as u8);
        for w in words {
            pdu.extend_from_slice(&w.to_be_bytes());
        }
        let p = self.call(unit, pdu).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device(format!(
                "Modbus exception {}",
                p.get(1).copied().unwrap_or(0)
            )));
        }
        Ok(())
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let mut pdu = vec![5];
        pdu.extend_from_slice(&addr.to_be_bytes());
        pdu.extend_from_slice(&(if on { 0xFF00u16 } else { 0 }).to_be_bytes());
        let p = self.call(unit, pdu).await?;
        if p.first().is_some_and(|f| f & 0x80 != 0) {
            return Err(Error::Device("Modbus exception".into()));
        }
        Ok(())
    }
    async fn reset(&mut self) {
        self.0.close();
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

// ---- Modbus ASCII. ----

/// Longitudinal redundancy check: two's complement of the byte sum.
pub fn lrc(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |a, b| a.wrapping_add(*b)).wrapping_neg()
}

/// `:` + unit, PDU and LRC as upper-case hex + CR LF.
pub fn ascii_frame(unit: u8, pdu: &[u8]) -> Vec<u8> {
    let mut raw = vec![unit];
    raw.extend_from_slice(pdu);
    raw.push(lrc(&raw));
    let mut out = vec![b':'];
    for b in raw {
        out.extend_from_slice(format!("{b:02X}").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// The unit and PDU of an ASCII frame, after checking the LRC.
pub fn parse_ascii(line: &[u8]) -> Result<(u8, Vec<u8>)> {
    let t = std::str::from_utf8(line).map_err(|_| Error::Device("ASCII frame is not text".into()))?;
    let t = t
        .trim()
        .strip_prefix(':')
        .ok_or_else(|| Error::Device("ASCII frame without ':'".into()))?;
    if t.len() < 6 || t.len() % 2 != 0 {
        return Err(Error::Device(format!("short ASCII frame: {t}")));
    }
    let raw = (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&t[i..i + 2], 16))
        .collect::<std::result::Result<Vec<u8>, _>>()
        .map_err(|_| Error::Device(format!("bad hex in ASCII frame: {t}")))?;
    let (body, l) = raw.split_at(raw.len() - 1);
    if lrc(body) != l[0] {
        return Err(Error::Device("LRC mismatch".into()));
    }
    Ok((body[0], body[1..].to_vec()))
}

trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

pub struct AsciiClient {
    endpoint: Endpoint,
    stream: Option<tokio::io::BufReader<Box<dyn Stream>>>,
    pub timeout: Duration,
}

impl AsciiClient {
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            stream: None,
            timeout: Duration::from_secs(3),
        }
    }

    async fn connect(endpoint: Endpoint, timeout: Duration) -> Result<Box<dyn Stream>> {
        match &endpoint {
            Endpoint::AsciiOverTcp { host, port } => {
                let s = tokio::time::timeout(timeout, tokio::net::TcpStream::connect((host.as_str(), *port)))
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|e| Error::Connect(e.to_string()))?;
                Ok(Box::new(s))
            }
            Endpoint::Ascii {
                device,
                baud,
                parity,
                stop_bits,
            } => {
                let parity = match parity.as_str() {
                    "even" => tokio_serial::Parity::Even,
                    "odd" => tokio_serial::Parity::Odd,
                    _ => tokio_serial::Parity::None,
                };
                let stop = if *stop_bits == 2 {
                    tokio_serial::StopBits::Two
                } else {
                    tokio_serial::StopBits::One
                };
                let builder = tokio_serial::new(device, *baud).parity(parity).stop_bits(stop);
                let port =
                    tokio_serial::SerialStream::open(&builder).map_err(|e| Error::Connect(e.to_string()))?;
                Ok(Box::new(port))
            }
            _ => Err(Error::Config("not a Modbus ASCII endpoint".into())),
        }
    }

    async fn call(&mut self, unit: u8, pdu: Vec<u8>) -> Result<Vec<u8>> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        if self.stream.is_none() {
            let st = Self::connect(self.endpoint.clone(), self.timeout).await?;
            self.stream = Some(tokio::io::BufReader::new(st));
        }
        let req = ascii_frame(unit, &pdu);
        let s = self.stream.as_mut().expect("set");
        let r = async {
            s.get_mut()
                .write_all(&req)
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            loop {
                let mut line = Vec::new();
                s.read_until(b'\n', &mut line)
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                if line.is_empty() {
                    return Err(Error::Connect("connection closed".into()));
                }
                // Skip noise and answers for other units on a shared line.
                if let Ok((u, p)) = parse_ascii(&line)
                    && u == unit
                {
                    return Ok(p);
                }
            }
        };
        match tokio::time::timeout(self.timeout, r).await {
            Ok(Ok(p)) => {
                if p.first().is_some_and(|f| f & 0x80 != 0) {
                    return Err(Error::Device(format!(
                        "Modbus exception {}",
                        p.get(1).copied().unwrap_or(0)
                    )));
                }
                Ok(p)
            }
            Ok(Err(e)) => {
                self.stream = None;
                Err(e)
            }
            Err(_) => {
                self.stream = None;
                Err(Error::Timeout)
            }
        }
    }
}

#[async_trait]
impl Bus for AsciiClient {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let p = self.call(unit, read_pdu(table, addr, count)).await?;
        parse_read(table, count, &p)
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        self.call(unit, write_pdu(addr, words)).await.map(|_| ())
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let mut pdu = vec![5];
        pdu.extend_from_slice(&addr.to_be_bytes());
        pdu.extend_from_slice(&(if on { 0xFF00u16 } else { 0 }).to_be_bytes());
        self.call(unit, pdu).await.map(|_| ())
    }
    async fn reset(&mut self) {
        self.stream = None;
    }
    fn describe(&self) -> String {
        match &self.endpoint {
            Endpoint::Ascii { device, baud, .. } => format!("modbus-ascii://{device} @ {baud}"),
            Endpoint::AsciiOverTcp { host, port } => format!("modbus-ascii+tcp://{host}:{port}"),
            _ => "modbus-ascii".into(),
        }
    }
}

/// Opens the right client for an endpoint.
pub fn open(endpoint: &Endpoint) -> Box<dyn Bus> {
    Box::new(Logged(open_raw(endpoint)))
}

fn open_raw(endpoint: &Endpoint) -> Box<dyn Bus> {
    match endpoint {
        Endpoint::Udp { host, port } => Box::new(UdpClient::new(host, *port)),
        Endpoint::Aa55 { host, port } => Box::new(Aa55Client::new(host, *port)),
        Endpoint::Solarman {
            host,
            port,
            logger_serial,
        } => Box::new(SolarmanClient::new(host, *port, *logger_serial)),
        Endpoint::Eybond {
            host,
            port,
            callback_host,
        } => Box::new(EybondClient::new(host, *port, callback_host)),
        e @ (Endpoint::Ascii { .. } | Endpoint::AsciiOverTcp { .. }) => Box::new(AsciiClient::new(e.clone())),
        e => Box::new(Client::new(e.clone())),
    }
}

// ---- Logging. ----

/// Logs every Modbus exchange: failures at debug, registers and values at trace (target
/// `openhems::modbus`), so a device that answers wrongly can be diagnosed from the logs.
pub struct Logged(pub Box<dyn Bus>);

#[async_trait]
impl Bus for Logged {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        let r = self.0.read(unit, table, addr, count).await;
        match &r {
            Ok(w) => {
                tracing::trace!(target: "openhems::modbus", bus = %self.0.describe(), unit, ?table, addr, count, words = ?w, "read")
            }
            Err(e) => {
                tracing::debug!(target: "openhems::modbus", bus = %self.0.describe(), unit, ?table, addr, count, error = %e, "read failed")
            }
        }
        r
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let r = self.0.write_registers(unit, addr, words).await;
        tracing::debug!(target: "openhems::modbus", bus = %self.0.describe(), unit, addr, ?words, ok = r.is_ok(), error = %r.as_ref().err().map(ToString::to_string).unwrap_or_default(), "write");
        r
    }
    async fn write_multiple(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let r = self.0.write_multiple(unit, addr, words).await;
        tracing::debug!(target: "openhems::modbus", bus = %self.0.describe(), unit, addr, ?words, ok = r.is_ok(), error = %r.as_ref().err().map(ToString::to_string).unwrap_or_default(), "write (16)");
        r
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let r = self.0.write_coil(unit, addr, on).await;
        tracing::debug!(target: "openhems::modbus", bus = %self.0.describe(), unit, addr, on, ok = r.is_ok(), "write coil");
        r
    }
    async fn reset(&mut self) {
        tracing::debug!(target: "openhems::modbus", bus = %self.0.describe(), "reconnect");
        self.0.reset().await;
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

// ---- In-memory register bank. ----

/// Shared registers of simulated devices: `(unit, table, address) → word`.
#[derive(Clone, Default)]
pub struct Bank {
    inner: Arc<Mutex<BankInner>>,
}

#[derive(Default)]
struct BankInner {
    regs: BTreeMap<(u8, Table, u16), u16>,
    writes: Vec<(u8, u16, Vec<u16>)>,
    /// Addresses that refuse writes with an exception.
    read_only: std::collections::BTreeSet<(u8, u16)>,
    /// Addresses the device does not have: reads touching them raise an exception.
    missing: std::collections::BTreeSet<(u8, u16)>,
    /// Number of read requests served (to check block reads).
    reads: usize,
    offline: bool,
}

impl Bank {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes reads of `addr` fail with an exception.
    pub fn missing(&self, unit: u8, addr: u16) {
        self.inner.lock().unwrap().missing.insert((unit, addr));
    }

    /// Read requests served so far.
    pub fn read_count(&self) -> usize {
        self.inner.lock().unwrap().reads
    }

    pub fn set(&self, unit: u8, table: Table, addr: u16, words: &[u16]) {
        let mut b = self.inner.lock().unwrap();
        for (i, w) in words.iter().enumerate() {
            b.regs.insert((unit, table, addr + i as u16), *w);
        }
    }

    pub fn set_value(&self, unit: u8, table: Table, addr: u16, v: f64, ty: RegType, order: WordOrder) {
        self.set(unit, table, addr, &encode(v, ty, order));
    }

    pub fn get(&self, unit: u8, table: Table, addr: u16, count: u16) -> Vec<u16> {
        let b = self.inner.lock().unwrap();
        (0..count)
            .map(|i| *b.regs.get(&(unit, table, addr + i)).unwrap_or(&0))
            .collect()
    }

    pub fn value(&self, unit: u8, table: Table, addr: u16, ty: RegType, order: WordOrder) -> Option<f64> {
        decode(&self.get(unit, table, addr, ty.words()), ty, order)
    }

    pub fn writes(&self) -> Vec<(u8, u16, Vec<u16>)> {
        self.inner.lock().unwrap().writes.clone()
    }

    pub fn clear_writes(&self) {
        self.inner.lock().unwrap().writes.clear();
    }

    pub fn protect(&self, unit: u8, addr: u16) {
        self.inner.lock().unwrap().read_only.insert((unit, addr));
    }

    pub fn set_offline(&self, off: bool) {
        self.inner.lock().unwrap().offline = off;
    }

    pub fn client(&self) -> BankClient {
        BankClient { bank: self.clone() }
    }
}

pub struct BankClient {
    bank: Bank,
}

#[async_trait]
impl Bus for BankClient {
    async fn read(&mut self, unit: u8, table: Table, addr: u16, count: u16) -> Result<Vec<u16>> {
        {
            let mut b = self.bank.inner.lock().unwrap();
            if b.offline {
                return Err(Error::Connect("offline".into()));
            }
            b.reads += 1;
            if (0..count).any(|i| b.missing.contains(&(unit, addr + i))) {
                return Err(Error::Device("Modbus exception IllegalDataAddress".into()));
            }
        }
        Ok(self.bank.get(unit, table, addr, count))
    }
    async fn write_registers(&mut self, unit: u8, addr: u16, words: &[u16]) -> Result<()> {
        let mut b = self.bank.inner.lock().unwrap();
        if b.offline {
            return Err(Error::Connect("offline".into()));
        }
        if (0..words.len() as u16).any(|i| b.read_only.contains(&(unit, addr + i))) {
            return Err(Error::Device("Modbus exception IllegalDataAddress".into()));
        }
        for (i, w) in words.iter().enumerate() {
            b.regs.insert((unit, Table::Holding, addr + i as u16), *w);
        }
        b.writes.push((unit, addr, words.to_vec()));
        Ok(())
    }
    async fn write_coil(&mut self, unit: u8, addr: u16, on: bool) -> Result<()> {
        let mut b = self.bank.inner.lock().unwrap();
        b.regs.insert((unit, Table::Coil, addr), u16::from(on));
        b.writes.push((unit, addr, vec![u16::from(on)]));
        Ok(())
    }
    async fn reset(&mut self) {}
    fn describe(&self) -> String {
        "memory".into()
    }
}

/// Wraps any stream as a TCP-framed Modbus context (for tests against in-process servers).
pub fn attach_tcp<T: AsyncRead + AsyncWrite + Send + Unpin + std::fmt::Debug + 'static>(t: T) -> Context {
    tokio_modbus::client::tcp::attach(t)
}

#[cfg(test)]
mod tests {
    #[test]
    fn aa55_answers() {
        let ans = [0xAA, 0x55, 0x7F, 0x03, 0x04, 0x00, 0x01, 0x00, 0x02, 0x12, 0x34];
        let p = super::aa55_pdu(&ans).unwrap();
        assert_eq!(
            super::parse_read(super::Table::Holding, 2, p).unwrap(),
            vec![1, 2]
        );
        assert!(super::aa55_pdu(&[0xAA, 0x55, 0x7F, 0x83, 0x02, 0, 0]).is_err());
    }

    #[test]
    fn ascii_frame_round_trip() {
        // Read holding register 0x04 of unit 1: 01 03 0004 0001, LRC F7.
        let f = super::ascii_frame(1, &[3, 0, 4, 0, 1]);
        assert_eq!(f, b":010300040001F7\r\n");
        let (u, p) = super::parse_ascii(b":0103020123D6\r\n").unwrap();
        assert_eq!((u, p), (1, vec![3, 2, 0x01, 0x23]));
        assert!(super::parse_ascii(b":0103020123D7\r\n").is_err());
    }

    use super::*;

    #[test]
    fn udp_codec() {
        let f = mbap(7, 1, &read_pdu(Table::Holding, 40000, 2));
        assert_eq!(f, vec![0, 7, 0, 0, 0, 6, 1, 3, 0x9c, 0x40, 0, 2]);
        let resp = [0, 7, 0, 0, 0, 7, 1, 3, 4, 0x12, 0x34, 0xAB, 0xCD];
        let (t, u, p) = parse_mbap(&resp).unwrap();
        assert_eq!((t, u), (7, 1));
        assert_eq!(parse_read(Table::Holding, 2, p).unwrap(), vec![0x1234, 0xABCD]);
        let coils = parse_read(Table::Coil, 3, &[1, 1, 0b101]).unwrap();
        assert_eq!(coils, vec![1, 0, 1]);
        assert!(parse_read(Table::Holding, 1, &[0x83, 2]).is_err());
        assert_eq!(write_pdu(10, &[1, 2])[..6], [16, 0, 10, 0, 2, 4]);
    }

    #[tokio::test]
    async fn bank_roundtrip() {
        let bank = Bank::new();
        bank.set_value(1, Table::Input, 30, -1500.0, RegType::I32, WordOrder::Big);
        let mut c = bank.client();
        assert_eq!(
            read_value(&mut c, 1, Table::Input, 30, RegType::I32, WordOrder::Big)
                .await
                .unwrap(),
            Some(-1500.0)
        );
        write_value(&mut c, 1, 100, 42.0, RegType::U16, WordOrder::Big)
            .await
            .unwrap();
        assert_eq!(bank.get(1, Table::Holding, 100, 1), vec![42]);
        bank.protect(1, 101);
        assert!(
            write_value(&mut c, 1, 101, 1.0, RegType::U16, WordOrder::Big)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn tcp_against_in_process_server() {
        use tokio_modbus::server::tcp::{Server, accept_tcp_connection};
        // A tiny server answering holding register reads with their address.
        #[derive(Clone)]
        struct Svc;
        impl tokio_modbus::server::Service for Svc {
            type Request = tokio_modbus::Request<'static>;
            type Response = tokio_modbus::Response;
            type Exception = tokio_modbus::ExceptionCode;
            type Future = std::future::Ready<std::result::Result<Self::Response, Self::Exception>>;
            fn call(&self, req: Self::Request) -> Self::Future {
                std::future::ready(match req {
                    tokio_modbus::Request::ReadHoldingRegisters(a, n) => {
                        Ok(tokio_modbus::Response::ReadHoldingRegisters((a..a + n).collect()))
                    }
                    tokio_modbus::Request::WriteSingleRegister(a, v) => {
                        Ok(tokio_modbus::Response::WriteSingleRegister(a, v))
                    }
                    _ => Err(tokio_modbus::ExceptionCode::IllegalFunction),
                })
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Server::new(listener);
        tokio::spawn(async move {
            let on_connected = |stream, socket_addr| async move {
                accept_tcp_connection(stream, socket_addr, |_| Ok(Some(Svc)))
            };
            let _ = server.serve(&on_connected, |e| eprintln!("{e}")).await;
        });
        let mut c = Client::new(Endpoint::Tcp {
            host: addr.ip().to_string(),
            port: addr.port(),
        });
        assert_eq!(c.read(1, Table::Holding, 10, 3).await.unwrap(), vec![10, 11, 12]);
        c.write_registers(1, 5, &[9]).await.unwrap();
        assert!(c.read(1, Table::Input, 0, 1).await.is_err());
    }
}

#[cfg(test)]
mod solarman_tests {
    use super::*;

    #[test]
    fn crc_of_a_known_request() {
        // Read 10 holding registers from 0x0000 at unit 1: 01 03 00 00 00 0A C5 CD.
        assert_eq!(
            rtu_frame(1, &[3, 0, 0, 0, 10]),
            vec![1, 3, 0, 0, 0, 10, 0xc5, 0xcd]
        );
    }

    #[test]
    fn request_and_response_frames() {
        let rtu = rtu_frame(1, &read_pdu(Table::Holding, 0x0200, 2));
        let req = solarman_request(7, 2_712_345_678, &rtu);
        assert_eq!(req[0], 0xa5);
        assert_eq!(u16::from_le_bytes([req[1], req[2]]) as usize, 15 + rtu.len());
        assert_eq!(&req[3..5], &[0x10, 0x45]);
        assert_eq!(u32::from_le_bytes(req[7..11].try_into().unwrap()), 2_712_345_678);
        assert_eq!(*req.last().unwrap(), 0x15);
        // A response with two registers 0x0102, 0x0304.
        let resp_rtu = rtu_frame(1, &[3, 4, 1, 2, 3, 4]);
        let mut payload = vec![0x02, 0x01];
        payload.extend_from_slice(&[0; 12]);
        payload.extend_from_slice(&resp_rtu);
        let mut f = vec![0xa5];
        f.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        f.extend_from_slice(&0x1510u16.to_le_bytes());
        f.extend_from_slice(&7u16.to_le_bytes());
        f.extend_from_slice(&2_712_345_678u32.to_le_bytes());
        f.extend_from_slice(&payload);
        let sum = f[1..].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        f.extend_from_slice(&[sum, 0x15]);
        let rtu = solarman_response(&f).unwrap().unwrap();
        let pdu = parse_rtu(&rtu).unwrap();
        assert_eq!(parse_read(Table::Holding, 2, pdu).unwrap(), vec![0x0102, 0x0304]);
        // A heartbeat (another control code) is skipped.
        let mut hb = f.clone();
        hb[3] = 0x10;
        hb[4] = 0x47;
        let n = hb.len();
        hb[n - 2] = hb[1..n - 2].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        assert!(solarman_response(&hb).unwrap().is_none());
    }
}
