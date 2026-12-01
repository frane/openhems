//! Chargers controlled by the "EVSE Master" app (local UDP protocol, port 28376).
//!
//! Packets: `06 01`, total length (u16), key type (0), serial (8 bytes), password
//! (6 ASCII bytes, zero padded), command (u16), payload, checksum (sum of all preceding
//! bytes modulo 0xFFFF, u16), `0F 02`. All big-endian.
//!
//! The charger broadcasts 0x0001 to port 28376; the energy manager answers 0x8001 and
//! asks for status with 0x0003. The charger then sends its keepalive 0x0003 (answered
//! with 0x8003), real-time status 0x0004 (acknowledged with 0x8004) and session status
//! 0x0005 (acknowledged with 0x0006). Commands: 0x8007 start, 0x8008 stop, 0x8107 set
//! current.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

pub const PORT: u16 = 28376;
const HEADER: u16 = 0x0601;
const TAIL: u16 = 0x0F02;
const FIXED: usize = 25;

const LOGIN_BROADCAST: u16 = 0x0001;
const HEADING: u16 = 0x0003;
const AC_STATUS: u16 = 0x0004;
const CHARGE_STATUS: u16 = 0x0005;
const LOGIN_CONFIRM: u16 = 0x8001;
const HEADING_RESP: u16 = 0x8003;
const STATUS_ACK: u16 = 0x8004;
const CHARGING_ACK: u16 = 0x0006;
const CHARGE_START: u16 = 0x8007;
const CHARGE_STOP: u16 = 0x8008;
const SET_CURRENT: u16 = 0x8107;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvseMasterConfig {
    /// Serial number as 16 hex digits (shown in the app).
    pub serial: String,
    /// The charger's 6-digit password.
    pub password: String,
    /// Address of the charger; without it OpenHEMS waits for its broadcast.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

pub fn pack(serial: &[u8; 8], password: &str, cmd: u16, payload: &[u8]) -> Vec<u8> {
    let size = FIXED + payload.len();
    let mut b = Vec::with_capacity(size);
    b.extend(HEADER.to_be_bytes());
    b.extend((size as u16).to_be_bytes());
    b.push(0);
    b.extend_from_slice(serial);
    let mut pw = [0u8; 6];
    for (d, s) in pw.iter_mut().zip(password.bytes()) {
        *d = s;
    }
    b.extend(pw);
    b.extend(cmd.to_be_bytes());
    b.extend_from_slice(payload);
    let sum: u32 = b.iter().map(|x| u32::from(*x)).sum();
    b.extend(((sum % 0xFFFF) as u16).to_be_bytes());
    b.extend(TAIL.to_be_bytes());
    b
}

/// Serial, command and payload of a packet.
pub fn unpack(b: &[u8]) -> Option<([u8; 8], u16, Vec<u8>)> {
    if b.len() < FIXED || u16::from_be_bytes([b[0], b[1]]) != HEADER {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([b[2], b[3]]));
    if len > b.len() || len < FIXED {
        return None;
    }
    let sum: u32 = b[..len - 4].iter().map(|x| u32::from(*x)).sum();
    if (sum % 0xFFFF) as u16 != u16::from_be_bytes([b[len - 4], b[len - 3]])
        || u16::from_be_bytes([b[len - 2], b[len - 1]]) != TAIL
    {
        return None;
    }
    let serial: [u8; 8] = b[5..13].try_into().ok()?;
    Some((
        serial,
        u16::from_be_bytes([b[19], b[20]]),
        b[21..len - 4].to_vec(),
    ))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AcStatus {
    /// 1 disconnected, 2 connected, 3 negotiating, 4 connected and locked.
    pub gun: u8,
    /// 0 idle, 1 charging.
    pub output: u8,
    pub power_w: f64,
    pub energy_kwh: f64,
    pub volts: [f64; 3],
    pub amps: [f64; 3],
}

pub fn parse_status(p: &[u8]) -> Option<AcStatus> {
    if p.len() < 25 {
        return None;
    }
    let u16_at = |i: usize| f64::from(u16::from_be_bytes([p[i], p[i + 1]]));
    let u32_at = |i: usize| f64::from(u32::from_be_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]));
    let mut s = AcStatus {
        gun: p[18],
        output: p[19],
        power_w: u32_at(5),
        energy_kwh: u32_at(9) * 0.01,
        ..Default::default()
    };
    s.volts[0] = u16_at(1) * 0.1;
    s.amps[0] = u16_at(3) * 0.01;
    if p.len() >= 33 {
        s.volts[1] = u16_at(25) * 0.1;
        s.amps[1] = u16_at(27) * 0.01;
        s.volts[2] = u16_at(29) * 0.1;
        s.amps[2] = u16_at(31) * 0.01;
    }
    Some(s)
}

/// Payload of a charge start with a current limit (6 to 32 A).
pub fn start_payload(amps: u8, now: i64) -> Vec<u8> {
    let mut b = vec![0u8; 47];
    b[0] = 1;
    b[1..6].copy_from_slice(b"emmgr");
    let id = now.to_string();
    let n = id.len().min(16);
    b[17..17 + n].copy_from_slice(&id.as_bytes()[..n]);
    b[34..38].copy_from_slice(&(now as u32).to_be_bytes());
    b[38] = 1;
    b[39] = 1;
    b[40..46].copy_from_slice(&[0xFF; 6]);
    b[46] = amps;
    b
}

pub struct EvseMaster {
    cfg: EvseMasterConfig,
    serial: [u8; 8],
    sock: Option<UdpSocket>,
    peer: Option<SocketAddr>,
    status: Option<AcStatus>,
    current: u8,
    last_heading: Option<jiff::Timestamp>,
}

impl EvseMaster {
    pub fn new(cfg: EvseMasterConfig) -> Result<Self> {
        let raw: Vec<u8> = (0..cfg.serial.len())
            .step_by(2)
            .filter_map(|i| {
                cfg.serial
                    .get(i..i + 2)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .collect();
        let serial: [u8; 8] = raw
            .try_into()
            .map_err(|_| Error::Config("the serial number has 16 hex digits".into()))?;
        Ok(Self {
            cfg,
            serial,
            sock: None,
            peer: None,
            status: None,
            current: 6,
            last_heading: None,
        })
    }

    fn bind(&mut self) -> Result<()> {
        if self.sock.is_some() {
            return Ok(());
        }
        // Several chargers (and the app) may listen on the same port.
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.set_reuse_address(true).ok();
        #[cfg(unix)]
        s.set_reuse_port(true).ok();
        s.set_broadcast(true).ok();
        s.set_nonblocking(true)
            .map_err(|e| Error::Connect(e.to_string()))?;
        let addr: SocketAddr = ([0, 0, 0, 0], PORT).into();
        s.bind(&addr.into())
            .map_err(|e| Error::Connect(format!("UDP port {PORT}: {e}")))?;
        let std: std::net::UdpSocket = s.into();
        self.sock = Some(UdpSocket::from_std(std).map_err(|e| Error::Connect(e.to_string()))?);
        if let Some(h) = &self.cfg.host {
            self.peer = format!("{h}:{PORT}").parse().ok();
        }
        Ok(())
    }

    async fn send(&self, cmd: u16, payload: &[u8]) -> Result<()> {
        let (Some(s), Some(p)) = (&self.sock, self.peer) else {
            return Err(Error::Connect(
                "charger not seen yet (no broadcast received)".into(),
            ));
        };
        s.send_to(&pack(&self.serial, &self.cfg.password, cmd, payload), p)
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(())
    }

    /// Answers what the charger sent, waiting up to `wait`.
    async fn receive(&mut self, wait: Duration) -> Result<()> {
        let mut buf = [0u8; 1024];
        let mut wait = wait;
        loop {
            let Some(s) = &self.sock else { return Ok(()) };
            let (n, from) = match tokio::time::timeout(wait, s.recv_from(&mut buf)).await {
                Err(_) => return Ok(()),
                Ok(r) => r.map_err(|e| Error::Connect(e.to_string()))?,
            };
            wait = Duration::from_millis(100);
            let Some((serial, cmd, payload)) = unpack(&buf[..n]) else {
                continue;
            };
            if serial != self.serial {
                continue;
            }
            match cmd {
                LOGIN_BROADCAST => {
                    self.peer = Some(from);
                    self.send(LOGIN_CONFIRM, &[0]).await?;
                    self.send(HEADING, &[]).await?;
                }
                HEADING => self.send(HEADING_RESP, &[]).await?,
                AC_STATUS => {
                    self.peer = Some(from);
                    if let Some(st) = parse_status(&payload) {
                        self.status = Some(st);
                    }
                    self.send(STATUS_ACK, &[1]).await?;
                }
                CHARGE_STATUS => self.send(CHARGING_ACK, &[0]).await?,
                0x0155 => return Err(Error::Config("the charger refused the password".into())),
                _ => {}
            }
        }
    }
}

#[async_trait]
impl Driver for EvseMaster {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EVSE Master".into(),
            model: "Wallbox (UDP)".into(),
            serial: Some(self.cfg.serial.clone()),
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
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.bind()?;
        if self.peer.is_some() {
            self.send(HEADING, &[]).await?;
        }
        self.receive(Duration::from_secs(3)).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        self.bind()?;
        if self.peer.is_some()
            && self
                .last_heading
                .is_none_or(|t| now.as_second() - t.as_second() >= 10)
        {
            self.send(HEADING, &[]).await?;
            self.last_heading = Some(now);
        }
        self.receive(Duration::from_millis(1500)).await?;
        let Some(s) = &self.status else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
        push(Channel::VehicleConnected, Value::Bool(s.gun >= 2));
        push(Channel::Active, Value::Bool(s.output == 1));
        push(Channel::Power, Value::Power(Power::watts(s.power_w)));
        push(
            Channel::EnergyIn,
            Value::Energy(Energy::wh(s.energy_kwh * 1000.0)),
        );
        for (i, ph) in Phase::ALL.iter().enumerate() {
            if s.volts[i] > 0.0 {
                push(Channel::PhaseVoltage(*ph), Value::Number(s.volts[i]));
                push(
                    Channel::PhaseCurrent(*ph),
                    Value::Current(Current::amps(s.amps[i])),
                );
            }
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
        if control != Control::CurrentLimit {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let a = value.as_current().map_or(0.0, |c| c.a());
        let charging = self.status.as_ref().is_some_and(|s| s.output == 1);
        if a < 6.0 {
            if charging {
                self.send(CHARGE_STOP, &[]).await?;
            }
        } else {
            let a = a.clamp(6.0, 32.0).floor() as u8;
            self.send(SET_CURRENT, &[1, a]).await?;
            self.current = a;
            if !charging {
                self.send(CHARGE_START, &start_payload(a, cx.now().as_second()))
                    .await?;
            }
        }
        self.send(HEADING, &[]).await?;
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
    fn packets_round_trip() {
        let serial = [1, 2, 3, 4, 5, 6, 7, 8];
        let p = pack(&serial, "123456", SET_CURRENT, &[1, 16]);
        assert_eq!(p.len(), 27);
        let (s, cmd, payload) = unpack(&p).unwrap();
        assert_eq!((s, cmd, payload), (serial, SET_CURRENT, vec![1, 16]));
        let mut bad = p.clone();
        bad[22] ^= 1;
        assert!(unpack(&bad).is_none());
    }

    #[test]
    fn status_payload() {
        let mut p = vec![0u8; 33];
        p[1..3].copy_from_slice(&2301u16.to_be_bytes());
        p[3..5].copy_from_slice(&1600u16.to_be_bytes());
        p[5..9].copy_from_slice(&11040u32.to_be_bytes());
        p[9..13].copy_from_slice(&123_456u32.to_be_bytes());
        p[18] = 4;
        p[19] = 1;
        let s = parse_status(&p).unwrap();
        assert_eq!((s.gun, s.output, s.power_w), (4, 1, 11040.0));
        assert!((s.energy_kwh - 1234.56).abs() < 1e-9);
        assert!((s.amps[0] - 16.0).abs() < 1e-9);
    }
}
