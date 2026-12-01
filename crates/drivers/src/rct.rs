//! RCT Power inverters (Power Storage DC / AC) over their binary TCP protocol (port 8899).
//!
//! Datagram: `2B` start, command (1 read, 2 write, 5 response, 6 long response), length
//! (one byte, two for long ones) of the object id and data, object id (u32 BE), data,
//! CRC-16 (poly 0x1021, start 0xFFFF, the CRC stream padded with a zero to an even
//! length) over command to data. `2B` and `2D` inside are preceded by `2D`. Values are
//! f32 BE unless noted.
//!
//! Objects: 0x91617C58 grid power (positive import), 0xB5317B78 / 0xAA9AA253 PV
//! generator A/B, 0x400F015B battery power (positive discharge), 0x959930BF state of
//! charge (0–1), 0x62FBE7DC / 0x44D4C533 grid import / feed-in energy, 0xFC724A9E /
//! 0x68EEFD3D PV energy A/B (Wh), 0xFE1AA500 PV power reduction (0–1), 0xF168B748 SoC
//! strategy (u8; 2 external, 4 internal), 0xCE266F0F minimum SoC target, 0x97997C93
//! maximum SoC, 0xBD008E29 external battery power (W, negative charges), 0x36A9E9A6 use
//! grid power (bool).

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const GRID_W: u32 = 0x9161_7C58;
pub const PV_A_W: u32 = 0xB531_7B78;
pub const PV_B_W: u32 = 0xAA9A_A253;
pub const BATTERY_W: u32 = 0x400F_015B;
pub const SOC: u32 = 0x9599_30BF;
pub const GRID_IN_WH: u32 = 0x62FB_E7DC;
pub const GRID_OUT_WH: u32 = 0x44D4_C533;
pub const PV_A_WH: u32 = 0xFC72_4A9E;
pub const PV_B_WH: u32 = 0x68EE_FD3D;
pub const REDUCTION: u32 = 0xFE1A_A500;
pub const STRATEGY: u32 = 0xF168_B748;
pub const SOC_MIN: u32 = 0xCE26_6F0F;
pub const SOC_MAX: u32 = 0x9799_7C93;
pub const EXTERN_W: u32 = 0xBD00_8E29;
pub const USE_GRID: u32 = 0x36A9_E9A6;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RctConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    /// Lowest state of charge in normal operation (%).
    #[serde(default = "min_soc")]
    pub min_soc: f64,
    /// Highest state of charge (%).
    #[serde(default = "max_soc")]
    pub max_soc: f64,
    /// Charging power from the grid in charge mode (W).
    #[serde(default = "charge_w")]
    pub charge_w: f64,
}

fn port() -> u16 {
    8899
}
fn min_soc() -> f64 {
    10.0
}
fn max_soc() -> f64 {
    100.0
}
fn charge_w() -> f64 {
    5000.0
}

pub fn crc(bytes: &[u8]) -> u16 {
    let mut c: u16 = 0xFFFF;
    let mut step = |b: u8| {
        for i in 0..8 {
            let bit = (b >> (7 - i)) & 1 == 1;
            let c15 = (c >> 15) & 1 == 1;
            c <<= 1;
            if c15 != bit {
                c ^= 0x1021;
            }
        }
    };
    for b in bytes {
        step(*b);
    }
    if bytes.len() % 2 == 1 {
        step(0);
    }
    c
}

pub fn datagram(cmd: u8, id: u32, data: &[u8]) -> Vec<u8> {
    let mut body = vec![cmd, (data.len() + 4) as u8];
    body.extend(id.to_be_bytes());
    body.extend_from_slice(data);
    let c = crc(&body);
    let mut out = vec![0x2B];
    for b in body.iter().chain(c.to_be_bytes().iter()) {
        if *b == 0x2B || *b == 0x2D {
            out.push(0x2D);
        }
        out.push(*b);
    }
    out
}

/// The first complete answer in `buf`: (bytes used, object id, data).
pub fn parse(buf: &[u8]) -> Option<(usize, u32, Vec<u8>)> {
    let start = buf.iter().position(|b| *b == 0x2B)?;
    // Unescape from the start on.
    let mut raw = Vec::new();
    let mut ends = Vec::new();
    let mut i = start + 1;
    while i < buf.len() {
        let b = if buf[i] == 0x2D {
            i += 1;
            *buf.get(i)?
        } else if buf[i] == 0x2B {
            // A new start before this datagram ended: drop the broken one.
            return parse(&buf[i..]).map(|(n, id, d)| (n + i, id, d));
        } else {
            buf[i]
        };
        raw.push(b);
        ends.push(i + 1);
        i += 1;
        let long = raw.first().is_some_and(|c| *c == 6 || *c == 3);
        let hdr = if long { 3 } else { 2 };
        if raw.len() >= hdr {
            let len = if long {
                usize::from(u16::from_be_bytes([raw[1], raw[2]]))
            } else {
                usize::from(raw[1])
            };
            if raw.len() == hdr + len + 2 {
                let (body, c) = raw.split_at(hdr + len);
                if crc(body) != u16::from_be_bytes([c[0], c[1]]) || len < 4 {
                    return None;
                }
                let id = u32::from_be_bytes([body[hdr], body[hdr + 1], body[hdr + 2], body[hdr + 3]]);
                return Some((ends[ends.len() - 1], id, body[hdr + 4..].to_vec()));
            }
        }
    }
    None
}

pub struct Rct {
    cfg: RctConfig,
    stream: Option<tokio::net::TcpStream>,
    buf: Vec<u8>,
    strategy: Option<u8>,
}

impl Rct {
    pub fn new(cfg: RctConfig) -> Self {
        Self {
            cfg,
            stream: None,
            buf: Vec::new(),
            strategy: None,
        }
    }

    async fn ensure(&mut self) -> Result<()> {
        if self.stream.is_none() {
            let s = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::TcpStream::connect((self.cfg.host.as_str(), self.cfg.port)),
            )
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
            self.stream = Some(s);
            self.buf.clear();
        }
        Ok(())
    }

    async fn read(&mut self, id: u32) -> Result<Vec<u8>> {
        self.ensure().await?;
        let s = self.stream.as_mut().ok_or(Error::Timeout)?;
        s.write_all(&datagram(1, id, &[])).await.map_err(|e| {
            self.stream = None;
            Error::Connect(e.to_string())
        })?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            // The inverter also sends what other clients asked for; keep only our object.
            while let Some((n, got, data)) = parse(&self.buf) {
                self.buf.drain(..n);
                if got == id {
                    return Ok(data);
                }
            }
            let s = self.stream.as_mut().ok_or(Error::Timeout)?;
            let mut chunk = [0u8; 512];
            let n = tokio::time::timeout_at(deadline, s.read(&mut chunk))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|e| Error::Connect(e.to_string()))?;
            if n == 0 {
                self.stream = None;
                return Err(Error::Connect("closed".into()));
            }
            self.buf.extend_from_slice(&chunk[..n]);
            if self.buf.len() > 8192 {
                self.buf.drain(..4096);
            }
        }
    }

    async fn float(&mut self, id: u32) -> Result<f64> {
        let d = self.read(id).await?;
        let b: [u8; 4] = d
            .get(..4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| Error::Protocol(format!("{id:08x}: short")))?;
        Ok(f64::from(f32::from_be_bytes(b)))
    }

    async fn write(&mut self, id: u32, data: &[u8]) -> Result<()> {
        self.ensure().await?;
        tracing::debug!(target: "openhems::rct", object = format!("{id:08X}"), data = ?data, "write");
        let s = self.stream.as_mut().ok_or(Error::Timeout)?;
        s.write_all(&datagram(2, id, data))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        // The inverter drops writes that come too close together.
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(())
    }

    async fn write_f(&mut self, id: u32, v: f64) -> Result<()> {
        self.write(id, &(v as f32).to_be_bytes()).await
    }
}

#[async_trait]
impl Driver for Rct {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "RCT Power".into(),
            model: "Power Storage".into(),
            serial: None,
            firmware: None,
            assets: vec![
                AssetDescription {
                    key: "grid".into(),
                    kind: AssetKind::Grid,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::EnergyOut),
                    ],
                },
                AssetDescription {
                    key: "pv".into(),
                    kind: AssetKind::Pv,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyOut),
                        Capability::Accepts(Control::Curtailment),
                    ],
                },
                AssetDescription {
                    key: "battery".into(),
                    kind: AssetKind::Battery,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::Soc),
                        Capability::Accepts(Control::Mode),
                    ],
                },
            ],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.float(GRID_W).await?;
        // Remember the inverter's own SoC strategy to restore it in normal operation.
        if self.strategy.is_none() {
            self.strategy = self.read(STRATEGY).await.ok().and_then(|d| d.first().copied());
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        let grid = self.float(GRID_W).await?;
        out.push(ChannelUpdate::new(
            "grid",
            Channel::Power,
            Value::Power(Power::watts(grid)),
            now,
        ));
        let pv = self.float(PV_A_W).await.unwrap_or(0.0) + self.float(PV_B_W).await.unwrap_or(0.0);
        out.push(ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-pv)),
            now,
        ));
        if let Ok(b) = self.float(BATTERY_W).await {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(-b)),
                now,
            ));
        }
        if let Ok(s) = self.float(SOC).await {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::fraction(s)),
                now,
            ));
        }
        for (asset, ch, id) in [
            ("grid", Channel::EnergyIn, GRID_IN_WH),
            ("grid", Channel::EnergyOut, GRID_OUT_WH),
        ] {
            if let Ok(wh) = self.float(id).await {
                out.push(ChannelUpdate::new(
                    asset,
                    ch,
                    Value::Energy(Energy::wh(wh.abs())),
                    now,
                ));
            }
        }
        if let (Ok(a), Ok(b)) = (self.float(PV_A_WH).await, self.float(PV_B_WH).await) {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(a + b)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match (asset, control) {
            ("pv", Control::Curtailment) => {
                let f = value.as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
                self.write_f(REDUCTION, f).await?;
            }
            ("battery", Control::Mode) => {
                let mode = match value {
                    Value::Text(t) => t.as_str(),
                    _ => "normal",
                };
                let (min, max) = (self.cfg.min_soc / 100.0, self.cfg.max_soc / 100.0);
                match mode {
                    "hold" => {
                        let soc = self.float(SOC).await?;
                        self.write_f(SOC_MAX, max).await?;
                        self.write_f(SOC_MIN, soc).await?;
                        self.write(STRATEGY, &[4]).await?;
                    }
                    "charge" => {
                        self.write(USE_GRID, &[1]).await?;
                        self.write_f(EXTERN_W, -self.cfg.charge_w).await?;
                        self.write_f(SOC_MIN, 0.05).await?;
                        self.write(STRATEGY, &[2]).await?;
                    }
                    _ => {
                        if let Some(s) = self.strategy {
                            self.write(STRATEGY, &[s]).await?;
                        }
                        self.write_f(SOC_MIN, min).await?;
                        self.write_f(SOC_MAX, max).await?;
                        self.write_f(EXTERN_W, 0.0).await?;
                    }
                }
            }
            (_, c) => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.apply(cx, "battery", Control::Mode, &Value::Text("normal".into()))
            .await?;
        self.write_f(REDUCTION, 1.0).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut ans = datagram(5, GRID_W, &(1234.5f32).to_be_bytes());
        // Noise before and an escaped byte inside.
        ans.insert(0, 0x00);
        let (n, id, d) = parse(&ans).unwrap();
        assert_eq!(n, ans.len());
        assert_eq!(id, GRID_W);
        assert_eq!(f32::from_be_bytes(d[..4].try_into().unwrap()), 1234.5);
        let e = datagram(1, 0x2B2D_0000, &[]);
        assert!(e[1..].windows(2).all(|w| w != [0x00, 0x2B]));
        assert_eq!(
            parse(&{
                let mut r = datagram(5, 0x2B2D_0000, &[0x2B]);
                r[1] = 5;
                r
            })
            .map(|x| x.1),
            Some(0x2B2D_0000)
        );
    }
}
