//! KNX over KNXnet/IP tunnelling (UDP, port 3671): group objects of a KNX installation as
//! readings and controls — heating actuators, switching actuators, meters, contacts.
//!
//! Each configured object maps a group address and datapoint type to an asset channel or
//! control. Writes go to the object's group address; the status address (if any) is read
//! back.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Temperature};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KnxConfig {
    /// KNXnet/IP interface or router with tunnelling.
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    pub objects: Vec<KnxObject>,
}

fn port() -> u16 {
    3671
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dpt {
    /// 1.001 switch (bool)
    #[serde(rename = "1.001")]
    Switch,
    /// 5.001 percentage 0–100 %
    #[serde(rename = "5.001")]
    Percent,
    /// 5.010 unsigned count 0–255 (e.g. SG-Ready state)
    #[serde(rename = "5.010")]
    Count,
    /// 9.001 temperature °C (2-byte float)
    #[serde(rename = "9.001")]
    Temperature,
    /// 9.024 power kW (2-byte float)
    #[serde(rename = "9.024")]
    PowerKw,
    /// 14.056 power W (4-byte float)
    #[serde(rename = "14.056")]
    PowerW,
    /// 13.010 active energy Wh (4-byte signed)
    #[serde(rename = "13.010")]
    EnergyWh,
    /// 13.013 active energy kWh (4-byte signed)
    #[serde(rename = "13.013")]
    EnergyKwh,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KnxObject {
    /// Asset key; several objects may belong to one asset.
    pub key: String,
    #[serde(default = "load")]
    pub kind: AssetKind,
    /// Group address, `main/middle/sub`.
    pub address: String,
    /// Address to read the state from (defaults to `address`).
    #[serde(default)]
    pub status: Option<String>,
    pub dpt: Dpt,
    /// What the object reports …
    #[serde(default)]
    pub channel: Option<Channel>,
    /// … and/or what it controls.
    #[serde(default)]
    pub control: Option<Control>,
}

fn load() -> AssetKind {
    AssetKind::Load
}

pub fn group_address(s: &str) -> Result<u16> {
    let p: Vec<u16> = s
        .split('/')
        .map(|x| x.trim().parse::<u16>())
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| Error::Config(format!("group address `{s}`")))?;
    match p.as_slice() {
        [m, mi, s] if *m < 32 && *mi < 8 && *s < 256 => Ok((m << 11) | (mi << 8) | s),
        [m, s] if *m < 32 && *s < 2048 => Ok((m << 11) | s),
        [x] => Ok(*x),
        _ => Err(Error::Config(format!("group address `{s}`"))),
    }
}

/// KNX 2-byte float (DPT 9).
pub fn f16_encode(v: f64) -> [u8; 2] {
    let mut m = (v * 100.0).round() as i32;
    let mut e = 0u16;
    while !(-2048..=2047).contains(&m) && e < 15 {
        m /= 2;
        e += 1;
    }
    let raw = ((m as u16) & 0x7FF) | (e << 11) | if m < 0 { 0x8000 } else { 0 };
    raw.to_be_bytes()
}

pub fn f16_decode(b: [u8; 2]) -> f64 {
    let raw = u16::from_be_bytes(b);
    let e = (raw >> 11) & 0x0F;
    let mut m = i32::from(raw & 0x7FF);
    if raw & 0x8000 != 0 {
        m -= 2048;
    }
    0.01 * f64::from(m) * f64::from(1u32 << e)
}

impl Dpt {
    pub fn encode(self, v: &Value) -> Option<Vec<u8>> {
        let x = v.as_f64()?;
        Some(match self {
            Dpt::Switch => vec![u8::from(x != 0.0)],
            Dpt::Percent => vec![(x.clamp(0.0, 100.0) * 2.55).round() as u8],
            Dpt::Count => vec![x.clamp(0.0, 255.0).round() as u8],
            Dpt::Temperature => f16_encode(x).to_vec(),
            Dpt::PowerKw => f16_encode(x / 1000.0).to_vec(),
            Dpt::PowerW => (x as f32).to_be_bytes().to_vec(),
            Dpt::EnergyWh => (x.round() as i32).to_be_bytes().to_vec(),
            Dpt::EnergyKwh => ((x / 1000.0).round() as i32).to_be_bytes().to_vec(),
        })
    }

    pub fn decode(self, d: &[u8]) -> Option<Value> {
        let b2 = || d.get(..2).map(|s| [s[0], s[1]]);
        let b4 = || d.get(..4).map(|s| [s[0], s[1], s[2], s[3]]);
        Some(match self {
            Dpt::Switch => Value::Bool(d.first()? & 1 == 1),
            Dpt::Percent => Value::Number(f64::from(*d.first()?) / 2.55),
            Dpt::Count => Value::Number(f64::from(*d.first()?)),
            Dpt::Temperature => Value::Temperature(Temperature::celsius(f16_decode(b2()?))),
            Dpt::PowerKw => Value::Power(Power::watts(f16_decode(b2()?) * 1000.0)),
            Dpt::PowerW => Value::Power(Power::watts(f64::from(f32::from_be_bytes(b4()?)))),
            Dpt::EnergyWh => Value::Energy(Energy::wh(f64::from(i32::from_be_bytes(b4()?)))),
            Dpt::EnergyKwh => Value::Energy(Energy::kwh(f64::from(i32::from_be_bytes(b4()?)))),
        })
    }

    /// Up to six bits travel inside the APCI byte.
    fn small(self) -> bool {
        matches!(self, Dpt::Switch)
    }
}

// ---- KNXnet/IP frames ----

const CONNECT_REQ: u16 = 0x0205;
const CONNECT_RES: u16 = 0x0206;
const STATE_REQ: u16 = 0x0207;
const DISCONNECT_REQ: u16 = 0x0209;
const DISCONNECT_RES: u16 = 0x020A;
const TUNNEL_REQ: u16 = 0x0420;
const TUNNEL_ACK: u16 = 0x0421;

fn header(service: u16, body_len: usize) -> Vec<u8> {
    let total = (6 + body_len) as u16;
    let mut v = vec![0x06, 0x10];
    v.extend(service.to_be_bytes());
    v.extend(total.to_be_bytes());
    v
}

/// HPAI for NAT mode (0.0.0.0:0, the gateway answers to the sender).
const HPAI_NAT: [u8; 8] = [0x08, 0x01, 0, 0, 0, 0, 0, 0];

pub fn connect_request() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(HPAI_NAT);
    b.extend(HPAI_NAT);
    // CRI: tunnel connection, link layer.
    b.extend([0x04, 0x04, 0x02, 0x00]);
    let mut v = header(CONNECT_REQ, b.len());
    v.extend(b);
    v
}

pub fn state_request(channel: u8) -> Vec<u8> {
    let mut b = vec![channel, 0];
    b.extend(HPAI_NAT);
    let mut v = header(STATE_REQ, b.len());
    v.extend(b);
    v
}

pub fn disconnect_request(channel: u8) -> Vec<u8> {
    let mut b = vec![channel, 0];
    b.extend(HPAI_NAT);
    let mut v = header(DISCONNECT_REQ, b.len());
    v.extend(b);
    v
}

pub fn ack(channel: u8, seq: u8) -> Vec<u8> {
    let mut v = header(TUNNEL_ACK, 4);
    v.extend([0x04, channel, seq, 0x00]);
    v
}

/// L_Data.req to a group address. `data` None = GroupValueRead.
pub fn tunnel_request(channel: u8, seq: u8, ga: u16, data: Option<(&[u8], bool)>) -> Vec<u8> {
    let mut cemi = vec![0x11, 0x00, 0xBC, 0xE0, 0x00, 0x00];
    cemi.extend(ga.to_be_bytes());
    match data {
        None => cemi.extend([0x01, 0x00, 0x00]),
        Some((d, true)) => cemi.extend([0x01, 0x00, 0x80 | (d.first().copied().unwrap_or(0) & 0x3F)]),
        Some((d, false)) => {
            cemi.push((d.len() + 1) as u8);
            cemi.extend([0x00, 0x80]);
            cemi.extend(d);
        }
    }
    let mut v = header(TUNNEL_REQ, 4 + cemi.len());
    v.extend([0x04, channel, seq, 0x00]);
    v.extend(cemi);
    v
}

/// What a received datagram means.
#[derive(Debug, PartialEq)]
pub enum Frame {
    Connected {
        channel: u8,
        status: u8,
    },
    StateResponse {
        status: u8,
    },
    /// A group telegram (write or response) with its payload, and the sequence to ack.
    Group {
        channel: u8,
        seq: u8,
        ga: u16,
        data: Vec<u8>,
        read: bool,
    },
    /// Our own request confirmed or acknowledged, or nothing of interest.
    Other {
        channel: Option<u8>,
        seq: Option<u8>,
        service: u16,
    },
    Disconnect {
        channel: u8,
    },
}

pub fn parse(b: &[u8]) -> Option<Frame> {
    if b.len() < 6 || b[0] != 0x06 {
        return None;
    }
    let service = u16::from_be_bytes([b[2], b[3]]);
    let body = &b[6..];
    Some(match service {
        CONNECT_RES => Frame::Connected {
            channel: *body.first()?,
            status: *body.get(1)?,
        },
        0x0208 => Frame::StateResponse {
            status: *body.get(1)?,
        },
        DISCONNECT_REQ => Frame::Disconnect {
            channel: *body.first()?,
        },
        TUNNEL_REQ => {
            let (channel, seq) = (*body.get(1)?, *body.get(2)?);
            let cemi = body.get(4..)?;
            let code = *cemi.first()?;
            let add = usize::from(*cemi.get(1)?);
            let c = cemi.get(2 + add..)?;
            // L_Data.ind (0x29) or L_Data.con (0x2E)
            if code != 0x29 || c.len() < 9 || c[1] & 0x80 == 0 {
                return Some(Frame::Other {
                    channel: Some(channel),
                    seq: Some(seq),
                    service,
                });
            }
            let ga = u16::from_be_bytes([c[4], c[5]]);
            let len = usize::from(c[6]);
            let apci = (u16::from(c[7] & 0x03) << 8) | u16::from(c[8]);
            let kind = apci & 0x3C0;
            let data = if len <= 1 {
                vec![c[8] & 0x3F]
            } else {
                c.get(9..8 + len)?.to_vec()
            };
            match kind {
                0x040 | 0x080 => Frame::Group {
                    channel,
                    seq,
                    ga,
                    data,
                    read: false,
                },
                0x000 => Frame::Group {
                    channel,
                    seq,
                    ga,
                    data: Vec::new(),
                    read: true,
                },
                _ => Frame::Other {
                    channel: Some(channel),
                    seq: Some(seq),
                    service,
                },
            }
        }
        _ => Frame::Other {
            channel: None,
            seq: None,
            service,
        },
    })
}

pub struct Knx {
    cfg: KnxConfig,
    sock: Option<UdpSocket>,
    channel: u8,
    seq: u8,
    /// Last payload per group address.
    values: BTreeMap<u16, Vec<u8>>,
    last_state: Option<Instant>,
}

impl Knx {
    pub fn new(cfg: KnxConfig) -> Result<Self> {
        for o in &cfg.objects {
            group_address(&o.address)?;
            if let Some(s) = &o.status {
                group_address(s)?;
            }
        }
        Ok(Self {
            cfg,
            sock: None,
            channel: 0,
            seq: 0,
            values: BTreeMap::new(),
            last_state: None,
        })
    }

    fn status_ga(o: &KnxObject) -> u16 {
        group_address(o.status.as_deref().unwrap_or(&o.address)).unwrap_or(0)
    }

    async fn send(&self, b: &[u8]) -> Result<()> {
        let s = self
            .sock
            .as_ref()
            .ok_or_else(|| Error::Connect("not connected".into()))?;
        s.send(b).await.map_err(|e| Error::Connect(e.to_string()))?;
        Ok(())
    }

    /// Receives for up to `wait`, acking and storing group telegrams.
    async fn drain(&mut self, wait: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut buf = [0u8; 512];
        loop {
            let Some(s) = self.sock.as_ref() else {
                return Err(Error::Connect("not connected".into()));
            };
            let n = match tokio::time::timeout_at(deadline, s.recv(&mut buf)).await {
                Err(_) => return Ok(()),
                Ok(r) => r.map_err(|e| Error::Connect(e.to_string()))?,
            };
            match parse(&buf[..n]) {
                Some(Frame::Group {
                    channel,
                    seq,
                    ga,
                    data,
                    read,
                }) => {
                    self.send(&ack(channel, seq)).await?;
                    if !read {
                        self.values.insert(ga, data);
                    }
                }
                Some(Frame::Other {
                    channel: Some(c),
                    seq: Some(q),
                    service: TUNNEL_REQ,
                }) => {
                    self.send(&ack(c, q)).await?;
                }
                Some(Frame::Disconnect { channel }) => {
                    let mut v = header(DISCONNECT_RES, 2);
                    v.extend([channel, 0]);
                    let _ = self.send(&v).await;
                    self.sock = None;
                    return Err(Error::Connect("gateway closed the tunnel".into()));
                }
                Some(Frame::StateResponse { status }) if status != 0 => {
                    self.sock = None;
                    return Err(Error::Connect(format!("tunnel state {status:#x}")));
                }
                _ => {}
            }
        }
    }

    async fn telegram(&mut self, ga: u16, data: Option<(&[u8], bool)>) -> Result<()> {
        let f = tunnel_request(self.channel, self.seq, ga, data);
        self.seq = self.seq.wrapping_add(1);
        self.send(&f).await
    }
}

#[async_trait]
impl Driver for Knx {
    fn describe(&self) -> DeviceDescription {
        let mut assets: BTreeMap<String, AssetDescription> = BTreeMap::new();
        for o in &self.cfg.objects {
            let a = assets.entry(o.key.clone()).or_insert_with(|| AssetDescription {
                key: o.key.clone(),
                kind: o.kind,
                capabilities: Vec::new(),
            });
            if let Some(c) = o.channel {
                a.capabilities.push(Capability::Reads(c));
            }
            if let Some(c) = o.control {
                a.capabilities.push(Capability::Accepts(c));
            }
        }
        DeviceDescription {
            vendor: "KNX".into(),
            model: "KNXnet/IP tunnel".into(),
            serial: None,
            firmware: None,
            assets: assets.into_values().collect(),
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(10)
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let s = UdpSocket::bind("0.0.0.0:0")
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        s.connect((self.cfg.host.as_str(), self.cfg.port))
            .await
            .map_err(|e| Error::Connect(format!("{}: {e}", self.cfg.host)))?;
        s.send(&connect_request())
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = [0u8; 256];
        let n = tokio::time::timeout(Duration::from_secs(5), s.recv(&mut buf))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        match parse(&buf[..n]) {
            Some(Frame::Connected { channel, status: 0 }) => {
                self.channel = channel;
                self.seq = 0;
                self.sock = Some(s);
                self.last_state = Some(Instant::now());
                Ok(())
            }
            Some(Frame::Connected { status, .. }) => Err(Error::Device(format!(
                "tunnel refused ({status:#x}{})",
                if status == 0x24 { ": no free tunnel" } else { "" }
            ))),
            _ => Err(Error::Protocol("unexpected answer to connect".into())),
        }
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let reads: Vec<u16> = self
            .cfg
            .objects
            .iter()
            .filter(|o| o.channel.is_some())
            .map(Self::status_ga)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for ga in reads {
            self.telegram(ga, None).await?;
            self.drain(Duration::from_millis(60)).await?;
        }
        self.drain(Duration::from_millis(400)).await?;
        let now = cx.now();
        Ok(self
            .cfg
            .objects
            .iter()
            .filter_map(|o| {
                let ch = o.channel?;
                let v = o.dpt.decode(self.values.get(&Self::status_ga(o))?)?;
                Some(ChannelUpdate::new(&o.key, ch, v, now))
            })
            .collect())
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let Some(o) = self
            .cfg
            .objects
            .iter()
            .find(|o| o.key == asset && o.control == Some(control))
            .cloned()
        else {
            return Err(Error::Unsupported(format!("{control} on KNX object {asset}")));
        };
        let value = match (control, value) {
            (Control::SgReady, Value::SgReady(s)) => Value::Number(f64::from(s.number())),
            _ => value.clone(),
        };
        let data = o
            .dpt
            .encode(&value)
            .ok_or_else(|| Error::Unsupported(format!("{value} as {:?}", o.dpt)))?;
        let ga = group_address(&o.address)?;
        self.telegram(ga, Some((&data, o.dpt.small()))).await?;
        self.drain(Duration::from_millis(100)).await?;
        let st = Self::status_ga(&o);
        self.values.remove(&st);
        self.telegram(st, None).await?;
        self.drain(Duration::from_millis(500)).await?;
        let rb = self.values.get(&st).and_then(|d| o.dpt.decode(d));
        Ok(openhems_driver::outcome(&value, rb, 0.02))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        if self.sock.is_some() {
            let _ = self.send(&disconnect_request(self.channel)).await;
            self.sock = None;
        }
        Ok(())
    }

    async fn keepalive(&mut self, _cx: &DriverCx) -> Result<()> {
        if self
            .last_state
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
        {
            self.send(&state_request(self.channel)).await?;
            self.last_state = Some(Instant::now());
            self.drain(Duration::from_millis(200)).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_floats() {
        assert_eq!(group_address("1/2/3").unwrap(), 0x0A03);
        assert_eq!(group_address("31/2047").unwrap(), 0xFFFF);
        assert!(group_address("32/0/0").is_err());
        for v in [21.5, -12.3, 0.0, 670_760.0, 3.3] {
            let back = f16_decode(f16_encode(v));
            assert!((back - v).abs() <= v.abs() * 0.01 + 0.01, "{v} → {back}");
        }
        assert_eq!(f16_encode(21.5), [0x0C, 0x33]);
    }

    #[test]
    fn frames() {
        let c = connect_request();
        assert_eq!(&c[..6], &[0x06, 0x10, 0x02, 0x05, 0x00, 0x1A]);
        // Switch on 1/2/3.
        let t = tunnel_request(7, 1, 0x0A03, Some((&[1], true)));
        assert_eq!(&t[6..10], &[0x04, 7, 1, 0]);
        assert_eq!(
            &t[10..],
            &[0x11, 0x00, 0xBC, 0xE0, 0, 0, 0x0A, 0x03, 0x01, 0x00, 0x81]
        );
        // Indication: response with a 2-byte float from 1/1/1.
        let mut ind = header(TUNNEL_REQ, 4 + 13);
        ind.extend([0x04, 7, 5, 0]);
        ind.extend([
            0x29, 0x00, 0xBC, 0xE0, 0x11, 0x01, 0x09, 0x01, 0x03, 0x00, 0x40, 0x0C, 0x33,
        ]);
        match parse(&ind).unwrap() {
            Frame::Group {
                channel: 7,
                seq: 5,
                ga: 0x0901,
                data,
                read: false,
            } => {
                assert_eq!(
                    Dpt::Temperature.decode(&data),
                    Some(Value::Temperature(Temperature::celsius(21.5)))
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(Dpt::Switch.decode(&[1]), Some(Value::Bool(true)));
        assert_eq!(
            Dpt::PowerW.encode(&Value::Power(Power::watts(1500.0))),
            Some(1500f32.to_be_bytes().to_vec())
        );
    }

    #[tokio::test]
    async fn tunnel_against_a_fake_gateway() {
        let gw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = gw.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let mut temp = f16_encode(20.0).to_vec();
            loop {
                let (n, from) = gw.recv_from(&mut buf).await.unwrap();
                let b = &buf[..n];
                let service = u16::from_be_bytes([b[2], b[3]]);
                match service {
                    CONNECT_REQ => {
                        let mut v = header(CONNECT_RES, 2 + 8 + 4);
                        v.extend([9, 0]);
                        v.extend(HPAI_NAT);
                        v.extend([0x04, 0x04, 0x11, 0x0A]);
                        gw.send_to(&v, from).await.unwrap();
                    }
                    TUNNEL_REQ => {
                        let seq = b[8];
                        gw.send_to(&ack(9, seq), from).await.unwrap();
                        let cemi = &b[10..];
                        let ga = u16::from_be_bytes([cemi[6], cemi[7]]);
                        let apci = cemi[10];
                        if apci & 0xC0 == 0x80 {
                            temp = cemi[11..].to_vec();
                        } else if apci & 0xC0 == 0x00 {
                            let mut ind = header(TUNNEL_REQ, 4 + 11 + temp.len());
                            ind.extend([0x04, 9, 0, 0]);
                            ind.extend([0x29, 0x00, 0xBC, 0xE0, 0x11, 0x01]);
                            ind.extend(ga.to_be_bytes());
                            ind.extend([(temp.len() + 1) as u8, 0x00, 0x40]);
                            ind.extend(&temp);
                            gw.send_to(&ind, from).await.unwrap();
                        }
                    }
                    _ => {}
                }
            }
        });
        let mut k = Knx::new(KnxConfig {
            host: "127.0.0.1".into(),
            port,
            objects: vec![KnxObject {
                key: "room".into(),
                kind: AssetKind::HeatPump,
                address: "1/1/1".into(),
                status: None,
                dpt: Dpt::Temperature,
                channel: Some(Channel::Temperature(openhems_model::TempRole::Room)),
                control: Some(Control::TemperatureSetpoint(openhems_model::TempRole::Room)),
            }],
        })
        .unwrap();
        let cx = DriverCx::new(
            std::sync::Arc::new(openhems_driver::SystemClock),
            std::sync::Arc::new(openhems_http::ScriptedHttp::new()),
        );
        k.connect(&cx).await.unwrap();
        let u = k.poll(&cx).await.unwrap();
        assert_eq!(u[0].value, Value::Temperature(Temperature::celsius(20.0)));
        let r = k
            .apply(
                &cx,
                "room",
                Control::TemperatureSetpoint(openhems_model::TempRole::Room),
                &Value::Temperature(Temperature::celsius(22.5)),
            )
            .await
            .unwrap();
        assert!(r.is_applied(), "{r:?}");
    }
}
