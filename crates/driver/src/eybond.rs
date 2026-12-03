//! EyeBond Wi-Fi collectors (the data loggers of SmartESS, WatchPower, DESS Monitor and
//! ShineMonitor; inside ANENJI, PowMr, MUST, SRNE, EASUN, Sandisolar and other inverters).
//!
//! The collector does not listen: it connects out to its cloud. OpenHEMS takes that
//! connection in one of two ways:
//!
//! * **Callback**: a UDP datagram `set>server=<ip>:<port>;` to port 58899 of the collector
//!   makes it open a TCP connection to that address (OpenHEMS listens on it, 8899 by
//!   default).
//! * **Redirect**: the router answers the collector's cloud names (`*.eybond.com`) with the
//!   address of OpenHEMS; OpenHEMS then listens on the cloud port (502 or 18899).
//!
//! Two session dialects exist:
//!
//! * **AT**: text lines (`AT+DTUPN?` answers `AT+DTUPN:<product number>`, `AT+HTBT?` keeps
//!   the session alive) and the inverter's raw protocol bytes (a Modbus RTU frame with
//!   CRC, or a serial ASCII command) on the same socket.
//! * **Binary**: frames `>HHHBB` = transaction ID, device code, length of what follows the
//!   first six bytes, address, function, then the payload. Function 1 is the heartbeat
//!   (payload: UTC year-2000, month, day, hour, minute, second, interval in s as u16), 2
//!   reads a collector parameter (`[parameter]`, answer `[status, parameter, value…]`), 4
//!   forwards an inverter request and carries the complete inverter answer back.
//!   Inverter requests travel on code 1 with address 1 or 255; management on code 0/1.
//!   Answers are matched by transaction ID and function.
//!
//! The session is classified from what the collector sends first; a silent collector is
//! asked with a binary heartbeat and then with `AT+DTUPN?`.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::{Error, Result};

/// UDP port of the collector's configuration service.
pub const CALLBACK_UDP_PORT: u16 = 58899;
const MAX_FRAME: usize = 4096;
/// Routes (code, address) tried for inverter requests, in order.
const ROUTES: [(u16, u8); 2] = [(1, 1), (1, 255)];

/// A binary frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub tid: u16,
    pub code: u16,
    pub address: u8,
    pub function: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(8 + self.payload.len());
        b.extend_from_slice(&self.tid.to_be_bytes());
        b.extend_from_slice(&self.code.to_be_bytes());
        b.extend_from_slice(&((self.payload.len() + 2) as u16).to_be_bytes());
        b.push(self.address);
        b.push(self.function);
        b.extend_from_slice(&self.payload);
        b
    }

    /// Total size of the frame whose first eight bytes are given.
    pub fn size(header: &[u8]) -> Result<Option<usize>> {
        if header.len() < 8 {
            return Ok(None);
        }
        let len = usize::from(u16::from_be_bytes([header[4], header[5]]));
        if len < 2 || len + 6 > MAX_FRAME {
            return Err(Error::Protocol("not an EyeBond frame".into()));
        }
        Ok(Some(len + 6))
    }

    /// A complete frame at the start of `b`, with its size.
    pub fn decode(b: &[u8]) -> Result<Option<(Frame, usize)>> {
        let Some(n) = Self::size(b)? else { return Ok(None) };
        if b.len() < n {
            return Ok(None);
        }
        Ok(Some((
            Frame {
                tid: u16::from_be_bytes([b[0], b[1]]),
                code: u16::from_be_bytes([b[2], b[3]]),
                address: b[6],
                function: b[7],
                payload: b[8..n].to_vec(),
            },
            n,
        )))
    }
}

/// The heartbeat payload for a UTC time.
pub fn heartbeat_payload(now: jiff::Timestamp, interval_s: u16) -> Vec<u8> {
    let t = jiff::tz::Offset::UTC.to_datetime(now);
    let mut p = vec![
        (t.year() - 2000).clamp(0, 255) as u8,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        t.second() as u8,
    ];
    p.extend_from_slice(&interval_s.to_be_bytes());
    p
}

/// The callback datagram.
pub fn callback_payload(ip: IpAddr, port: u16) -> Vec<u8> {
    format!("set>server={ip}:{port};").into_bytes()
}

/// The product number in an `AT+DTUPN:` line.
pub fn at_identity(b: &[u8]) -> Option<String> {
    for line in b.split(|c| *c == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(v) = line.strip_prefix(b"AT+DTUPN:") {
            let v = String::from_utf8_lossy(v)
                .trim()
                .trim_end_matches('\0')
                .to_owned();
            if !v.is_empty() && v.len() <= 64 && !matches!(v.to_ascii_uppercase().as_str(), "ERROR" | "OK") {
                return Some(v);
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    At,
    Binary,
}

struct Session {
    stream: TcpStream,
    dialect: Dialect,
    buf: Vec<u8>,
    tid: u16,
    route: Option<(u16, u8)>,
    last_io: Instant,
}

/// One collector, reached by callback or redirect.
pub struct Collector {
    /// IP address of the collector (for the callback and to accept only it); empty to
    /// accept any collector that connects (redirect).
    pub host: String,
    /// TCP port OpenHEMS listens on.
    pub port: u16,
    /// Own address told to the collector; found from the route to it when empty.
    pub callback_host: String,
    listener: Option<TcpListener>,
    session: Option<Session>,
    pub identity: Option<String>,
    pub timeout: Duration,
}

impl Collector {
    pub fn new(host: &str, port: u16, callback_host: &str) -> Self {
        Self {
            host: host.trim().to_owned(),
            port,
            callback_host: callback_host.trim().to_owned(),
            listener: None,
            session: None,
            identity: None,
            timeout: Duration::from_secs(5),
        }
    }

    pub fn describe(&self) -> String {
        if self.host.is_empty() {
            format!("eybond://*:{}", self.port)
        } else {
            format!("eybond://{} (via :{})", self.host, self.port)
        }
    }

    pub fn close(&mut self) {
        self.session = None;
    }

    async fn own_ip(&self) -> Result<IpAddr> {
        if !self.callback_host.is_empty() {
            return self
                .callback_host
                .parse()
                .map_err(|_| Error::Config("callback address must be an IP address".into()));
        }
        let s = UdpSocket::bind("0.0.0.0:0")
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.connect((self.host.as_str(), CALLBACK_UDP_PORT))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(s.local_addr().map_err(|e| Error::Connect(e.to_string()))?.ip())
    }

    async fn accept(&mut self) -> Result<TcpStream> {
        if self.listener.is_none() {
            let l = TcpListener::bind(("0.0.0.0", self.port))
                .await
                .map_err(|e| Error::Connect(format!("listening on port {}: {e}", self.port)))?;
            self.listener = Some(l);
        }
        let collector: Option<IpAddr> = if self.host.is_empty() {
            None
        } else {
            Some(
                tokio::net::lookup_host((self.host.as_str(), 0))
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?
                    .next()
                    .ok_or_else(|| Error::Connect(format!("cannot resolve {}", self.host)))?
                    .ip(),
            )
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut next_callback = Instant::now();
        loop {
            if let Some(ip) = collector
                && Instant::now() >= next_callback
            {
                let me = self.own_ip().await?;
                let u = UdpSocket::bind("0.0.0.0:0")
                    .await
                    .map_err(|e| Error::Connect(e.to_string()))?;
                u.send_to(
                    &callback_payload(me, self.port),
                    SocketAddr::new(ip, CALLBACK_UDP_PORT),
                )
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
                next_callback = Instant::now() + Duration::from_secs(10);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            let wait = left.min(Duration::from_secs(10));
            let listener = self.listener.as_ref().expect("bound");
            match tokio::time::timeout(wait, listener.accept()).await {
                Ok(Ok((s, peer))) => {
                    if collector.is_none_or(|ip| ip == peer.ip()) {
                        s.set_nodelay(true).ok();
                        return Ok(s);
                    }
                }
                Ok(Err(e)) => return Err(Error::Connect(e.to_string())),
                Err(_) => {}
            }
        }
    }

    async fn open(&mut self) -> Result<()> {
        let mut stream = self.accept().await?;
        let mut buf = Vec::new();
        // What the collector says by itself decides the dialect.
        let mut chunk = [0u8; 512];
        let until = Instant::now() + Duration::from_millis(800);
        while Instant::now() < until && buf.len() < MAX_FRAME {
            match tokio::time::timeout(until - Instant::now(), stream.read(&mut chunk)).await {
                Ok(Ok(0)) => return Err(Error::Connect("collector closed the connection".into())),
                Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
                Ok(Err(e)) => return Err(Error::Connect(e.to_string())),
                Err(_) => break,
            }
            if at_identity(&buf).is_some() || matches!(Frame::decode(&buf), Ok(Some(_))) {
                break;
            }
        }
        let dialect = if buf.starts_with(b"AT+") {
            Some(Dialect::At)
        } else if matches!(Frame::decode(&buf), Ok(Some(_))) {
            Some(Dialect::Binary)
        } else {
            None
        };
        let mut s = Session {
            stream,
            dialect: dialect.unwrap_or(Dialect::Binary),
            buf,
            tid: 0,
            route: None,
            last_io: Instant::now(),
        };
        match dialect {
            Some(Dialect::At) => {
                self.identity = at_identity(&s.buf);
                s.buf.clear();
            }
            Some(Dialect::Binary) => {
                // Answer the collector's own heartbeat.
                answer_heartbeats(&mut s).await?;
            }
            None => {
                // Silent: a binary heartbeat, then AT.
                if binary_heartbeat(&mut s, Duration::from_secs(2)).await.is_err() {
                    s.dialect = Dialect::At;
                    s.buf.clear();
                    let line = at_line(&mut s, b"AT+DTUPN?\r\n", Duration::from_secs(3)).await?;
                    self.identity = at_identity(&line);
                    if self.identity.is_none() {
                        return Err(Error::Protocol(
                            "collector answers neither EyeBond dialect".into(),
                        ));
                    }
                }
            }
        }
        if s.dialect == Dialect::Binary && self.identity.is_none() {
            // Parameter 2: the full product number.
            if let Ok(p) = binary_request(&mut s, 2, (1, 1), &[2], self.timeout).await
                && p.len() > 2
                && p[0] == 0
                && p[1] == 2
            {
                let v = String::from_utf8_lossy(&p[2..])
                    .trim()
                    .trim_end_matches('\0')
                    .to_owned();
                if !v.is_empty() {
                    self.identity = Some(v);
                }
            }
        }
        tracing::info!(target: "openhems::eybond", dialect = ?s.dialect, identity = ?self.identity, "collector connected");
        self.session = Some(s);
        Ok(())
    }

    /// Sends a raw inverter request and returns the inverter's raw answer, read until
    /// `complete` says it is whole.
    pub async fn exchange(&mut self, request: &[u8], complete: fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        if self.session.is_none() {
            self.open().await?;
        }
        let timeout = self.timeout;
        let s = self.session.as_mut().expect("open");
        let r = match s.dialect {
            Dialect::At => at_exchange(s, request, complete, timeout).await,
            Dialect::Binary => binary_exchange(s, request, timeout).await,
        };
        if r.is_err() {
            self.session = None;
        }
        r
    }
}

async fn write(s: &mut Session, b: &[u8]) -> Result<()> {
    s.stream
        .write_all(b)
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    s.last_io = Instant::now();
    Ok(())
}

async fn fill(s: &mut Session, deadline: Instant) -> Result<()> {
    let mut chunk = [0u8; 1024];
    let left = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(left, s.stream.read(&mut chunk)).await {
        Ok(Ok(0)) => Err(Error::Connect("collector closed the connection".into())),
        Ok(Ok(n)) => {
            s.buf.extend_from_slice(&chunk[..n]);
            s.last_io = Instant::now();
            if s.buf.len() > 4 * MAX_FRAME {
                return Err(Error::Protocol("collector sends too much".into()));
            }
            Ok(())
        }
        Ok(Err(e)) => Err(Error::Connect(e.to_string())),
        Err(_) => Err(Error::Timeout),
    }
}

/// Answers heartbeats already in the buffer; keeps other frames.
async fn answer_heartbeats(s: &mut Session) -> Result<()> {
    while let Some((f, n)) = Frame::decode(&s.buf)? {
        if f.function != 1 {
            break;
        }
        s.buf.drain(..n);
        let reply = Frame {
            payload: heartbeat_payload(jiff::Timestamp::now(), 60),
            ..f
        };
        write(s, &reply.encode()).await?;
    }
    Ok(())
}

async fn binary_request(
    s: &mut Session,
    function: u8,
    route: (u16, u8),
    payload: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>> {
    s.tid = s.tid.wrapping_add(1).max(1);
    let req = Frame {
        tid: s.tid,
        code: route.0,
        address: route.1,
        function,
        payload: payload.to_vec(),
    };
    write(s, &req.encode()).await?;
    let deadline = Instant::now() + timeout;
    loop {
        while let Some((f, n)) = Frame::decode(&s.buf)? {
            s.buf.drain(..n);
            if f.tid == req.tid && f.function == function {
                return Ok(f.payload);
            }
            if f.function == 1 {
                // The collector's own heartbeat.
                let reply = Frame {
                    payload: heartbeat_payload(jiff::Timestamp::now(), 60),
                    ..f
                };
                write(s, &reply.encode()).await?;
            }
        }
        fill(s, deadline).await?;
    }
}

async fn binary_heartbeat(s: &mut Session, timeout: Duration) -> Result<()> {
    binary_request(
        s,
        1,
        (0, 1),
        &heartbeat_payload(jiff::Timestamp::now(), 60),
        timeout,
    )
    .await
    .map(|_| ())
}

async fn binary_exchange(s: &mut Session, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    if s.last_io.elapsed() > Duration::from_secs(20) {
        binary_heartbeat(s, timeout).await.ok();
    }
    let routes: Vec<(u16, u8)> = match s.route {
        Some(r) => vec![r],
        None => ROUTES.to_vec(),
    };
    let mut last = Error::Timeout;
    for route in routes {
        // An empty answer means the inverter did not answer in time: ask again.
        for _ in 0..3 {
            match binary_request(s, 4, route, request, timeout).await {
                Ok(p) if !p.is_empty() => {
                    s.route = Some(route);
                    return Ok(p);
                }
                Ok(_) => {
                    last = Error::Device("collector forwarded no answer from the inverter".into());
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(Error::Timeout) => {
                    last = Error::Timeout;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Err(last)
}

async fn at_line(s: &mut Session, query: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    write(s, query).await?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(i) = s.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = s.buf.drain(..=i).collect();
            if line.starts_with(b"AT+") {
                return Ok(line);
            }
            continue;
        }
        fill(s, deadline).await?;
    }
}

async fn at_exchange(
    s: &mut Session,
    request: &[u8],
    complete: fn(&[u8]) -> bool,
    timeout: Duration,
) -> Result<Vec<u8>> {
    if s.last_io.elapsed() > Duration::from_secs(30) {
        at_line(s, b"AT+HTBT?\r\n", Duration::from_secs(3)).await.ok();
    }
    // Leftover AT lines (heartbeats) are not part of the answer.
    s.buf.clear();
    tokio::time::sleep(Duration::from_millis(50)).await;
    write(s, request).await?;
    let deadline = Instant::now() + timeout;
    loop {
        while s.buf.starts_with(b"AT+") {
            match s.buf.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    s.buf.drain(..=i);
                }
                None => break,
            }
        }
        if !s.buf.starts_with(b"AT+") && complete(&s.buf) {
            return Ok(std::mem::take(&mut s.buf));
        }
        fill(s, deadline).await?;
    }
}

/// Whether `b` holds a complete Modbus RTU answer.
pub fn rtu_complete(b: &[u8]) -> bool {
    if b.len() < 5 {
        return false;
    }
    let need = if b[1] & 0x80 != 0 {
        5
    } else {
        match b[1] {
            1..=4 => 5 + usize::from(b[2]),
            5 | 6 | 15 | 16 => 8,
            _ => b.len(),
        }
    };
    b.len() >= need
}

/// Whether `b` holds a complete serial ASCII answer (ends with CR).
pub fn line_complete(b: &[u8]) -> bool {
    b.last() == Some(&b'\r') || b.last() == Some(&b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        let f = Frame {
            tid: 0x1234,
            code: 1,
            address: 255,
            function: 4,
            payload: vec![1, 3, 0, 0xb8, 0, 1, 4, 0x2f],
        };
        let b = f.encode();
        assert_eq!(&b[..8], &[0x12, 0x34, 0, 1, 0, 10, 255, 4]);
        assert_eq!(Frame::decode(&b).unwrap(), Some((f, 16)));
        assert_eq!(Frame::decode(&b[..10]).unwrap(), None);
        assert!(Frame::decode(&[0, 0, 0, 0, 0xff, 0xff, 0, 0]).is_err());
    }

    #[test]
    fn heartbeat_and_callback() {
        let t: jiff::Timestamp = "2026-12-03T15:04:05Z".parse().unwrap();
        assert_eq!(heartbeat_payload(t, 60), vec![26, 12, 3, 15, 4, 5, 0, 60]);
        assert_eq!(
            callback_payload("192.168.1.5".parse().unwrap(), 8899),
            b"set>server=192.168.1.5:8899;".to_vec()
        );
        assert_eq!(at_identity(b"AT+DTUPN:Q0033\r\n"), Some("Q0033".into()));
        assert_eq!(at_identity(b"AT+DTUPN:ERROR\r\n"), None);
    }

    /// A collector speaking the binary dialect: heartbeat first, then forwarding.
    async fn fake_binary(port: u16) {
        let mut s = loop {
            match TcpStream::connect(("127.0.0.1", port)).await {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let hb = Frame {
            tid: 7,
            code: 0,
            address: 1,
            function: 1,
            payload: b"Q0033".to_vec(),
        };
        s.write_all(&hb.encode()).await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            let n = s.read(&mut chunk).await.unwrap();
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            while let Some((f, n)) = Frame::decode(&buf).unwrap() {
                buf.drain(..n);
                let payload = match f.function {
                    2 => b"\x00\x02Q0033123456789".to_vec(),
                    4 => {
                        // Register 184 read: protocol 4.
                        let mut r = vec![f.payload[0], 3, 2, 0, 4];
                        let c = crate::modbus::crc16_modbus(&r);
                        r.extend_from_slice(&c.to_le_bytes());
                        r
                    }
                    _ => continue,
                };
                s.write_all(&Frame { payload, ..f }.encode()).await.unwrap();
            }
        }
    }

    /// A collector speaking the AT dialect.
    async fn fake_at(port: u16) {
        let mut s = loop {
            match TcpStream::connect(("127.0.0.1", port)).await {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        s.write_all(b"AT+DTUPN:Q0088ABC\r\n").await.unwrap();
        let mut chunk = [0u8; 256];
        loop {
            let n = s.read(&mut chunk).await.unwrap();
            if n == 0 {
                return;
            }
            let req = &chunk[..n];
            if req.starts_with(b"AT+") {
                s.write_all(b"AT+HTBT:OK\r\n").await.unwrap();
                continue;
            }
            let mut r = vec![req[0], 3, 2, 0x80, 0x03];
            let c = crate::modbus::crc16_modbus(&r);
            r.extend_from_slice(&c.to_le_bytes());
            // Split in two writes like a slow UART.
            s.write_all(&r[..3]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            s.write_all(&r[3..]).await.unwrap();
        }
    }

    #[tokio::test]
    async fn binary_session() {
        let port = 38_871;
        tokio::spawn(fake_binary(port));
        let mut c = Collector::new("", port, "");
        let req =
            crate::modbus::rtu_frame(1, &crate::modbus::read_pdu(crate::modbus::Table::Holding, 184, 1));
        let a = c.exchange(&req, rtu_complete).await.unwrap();
        assert_eq!(crate::modbus::parse_rtu(&a).unwrap(), &[3, 2, 0, 4]);
        assert_eq!(c.identity.as_deref(), Some("Q0033123456789"));
    }

    #[tokio::test]
    async fn at_session() {
        let port = 38_872;
        tokio::spawn(fake_at(port));
        let mut c = Collector::new("", port, "");
        let req =
            crate::modbus::rtu_frame(1, &crate::modbus::read_pdu(crate::modbus::Table::Holding, 171, 1));
        let a = c.exchange(&req, rtu_complete).await.unwrap();
        assert_eq!(crate::modbus::parse_rtu(&a).unwrap(), &[3, 2, 0x80, 0x03]);
        assert_eq!(c.identity.as_deref(), Some("Q0088ABC"));
    }

    #[test]
    fn completeness() {
        assert!(!rtu_complete(&[1, 3, 4, 0, 1]));
        assert!(rtu_complete(&[1, 3, 2, 0, 1, 0x79, 0x84]));
        assert!(rtu_complete(&[1, 0x83, 2, 0xc0, 0xf1]));
        assert!(rtu_complete(&[1, 6, 0, 1, 0, 3, 0x98, 0x0b]));
        assert!(line_complete(b"(230.0 50.0\r"));
    }
}
