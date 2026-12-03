//! Heat meters read through an optical probe on a serial port.
//!
//! **Landis+Gyr Ultraheat** (IEC 62056-21): 40 zero bytes and `/?!\r\n` at 300 baud, 7E2,
//! wake the meter; it answers its identification (`/LUGCUH50` and similar) and then, at
//! 2400 baud, data lines until `!`. `6.8(<value>*GJ|MWh|kWh)` is the heat counter, `6.26`
//! the volume (m³).
//!
//! **Kamstrup 403** (Kamstrup Meter Protocol, 1200 baud 8N1): a request is `0x80`, then
//! destination 0x3F, command 0x10 (get register), count 1 and the register number (two
//! bytes), followed by a CRC-16/XMODEM over these bytes, with 0x06, 0x0D, 0x1B, 0x40 and
//! 0x80 escaped as 0x1B and the byte XOR 0xFF, ending with 0x0D. The answer runs from 0x40 to
//! 0x0D (same escaping, CRC over the unescaped body is zero); after destination and command
//! come register (2 bytes), unit code, length, sign/exponent byte (bit 7: negative value,
//! bit 6: negative exponent, bits 0..5: exponent) and the mantissa. Registers: 60 heat
//! energy, 80 thermal power, 86 flow temperature, 87 return temperature, 74 flow.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::{Energy, Power, Temperature};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeatMeterKind {
    #[default]
    Ultraheat,
    Kamstrup,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatMeterConfig {
    /// Serial port of the optical probe, e.g. `/dev/ttyUSB0`.
    pub device_path: String,
    #[serde(default)]
    pub kind: HeatMeterKind,
}

pub struct HeatMeter {
    cfg: HeatMeterConfig,
}

/// Heat counter in Wh from an Ultraheat data block.
pub fn ultraheat_energy(text: &str) -> Option<f64> {
    let re = regex::Regex::new(r"(?m)(?:^|[^.*\d])6\.8\(([\d.]+)\*(GJ|MWh|kWh)\)").ok()?;
    let c = re.captures(text)?;
    let v: f64 = c.get(1)?.as_str().parse().ok()?;
    Some(match c.get(2)?.as_str() {
        "GJ" => v / 0.000_003_6,
        "MWh" => v * 1_000_000.0,
        _ => v * 1000.0,
    })
}

/// CRC-16/XMODEM (polynomial 0x1021, start 0).
pub fn crc_1021(data: &[u8]) -> u16 {
    let mut reg: u16 = 0;
    for b in data {
        reg ^= u16::from(*b) << 8;
        for _ in 0..8 {
            reg = if reg & 0x8000 != 0 {
                (reg << 1) ^ 0x1021
            } else {
                reg << 1
            };
        }
    }
    reg
}

const ESCAPED: [u8; 5] = [0x06, 0x0D, 0x1B, 0x40, 0x80];

/// The KMP request for one register.
pub fn kmp_request(register: u16) -> Vec<u8> {
    let mut body = vec![0x3F, 0x10, 0x01, (register >> 8) as u8, register as u8];
    let crc = crc_1021(&body);
    body.extend_from_slice(&crc.to_be_bytes());
    let mut out = vec![0x80];
    for b in body {
        if ESCAPED.contains(&b) {
            out.extend_from_slice(&[0x1B, b ^ 0xFF]);
        } else {
            out.push(b);
        }
    }
    out.push(0x0D);
    out
}

/// Value and unit code of a KMP answer (from 0x40 to 0x0D) for `register`.
pub fn kmp_value(frame: &[u8], register: u16) -> Option<(f64, u8)> {
    let start = frame.iter().position(|b| *b == 0x40)?;
    let end = start + frame[start..].iter().position(|b| *b == 0x0D)?;
    let mut d = Vec::new();
    let mut i = start + 1;
    while i < end {
        if frame[i] == 0x1B {
            d.push(*frame.get(i + 1)? ^ 0xFF);
            i += 2;
        } else {
            d.push(frame[i]);
            i += 1;
        }
    }
    if d.len() < 4 || crc_1021(&d) != 0 {
        return None;
    }
    let d = &d[..d.len() - 2];
    if d.first() != Some(&0x3F) || d.get(1) != Some(&0x10) {
        return None;
    }
    let r = &d[2..];
    if r.len() < 5 || u16::from_be_bytes([r[0], r[1]]) != register {
        return None;
    }
    let (unit, len, se) = (r[2], usize::from(r[3]), r[4]);
    let mantissa = r
        .get(5..5 + len)?
        .iter()
        .fold(0f64, |a, b| a * 256.0 + f64::from(*b));
    let mut exp = i32::from(se & 0x3F);
    if se & 0x40 != 0 {
        exp = -exp;
    }
    let mut v = mantissa * 10f64.powi(exp);
    if se & 0x80 != 0 {
        v = -v;
    }
    Some((v, unit))
}

/// Energy in Wh for a KMP energy unit code.
fn kmp_wh(v: f64, unit: u8) -> Option<f64> {
    Some(match unit {
        1 => v,
        2 => v * 1e3,
        3 => v * 1e6,
        4 => v * 1e9,
        5 => v / 3600.0,
        6 => v / 3.6,
        7 => v / 0.0036,
        8 => v / 0.0000036,
        57 => v * 10.0 / 0.0000036,
        _ => return None,
    })
}

impl HeatMeter {
    pub fn new(cfg: HeatMeterConfig) -> Self {
        Self { cfg }
    }

    #[cfg(unix)]
    async fn ultraheat(&self) -> Result<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_serial::SerialPort;
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio_serial::SerialStream::open(
            &tokio_serial::new(self.cfg.device_path.trim(), 300)
                .data_bits(tokio_serial::DataBits::Seven)
                .parity(tokio_serial::Parity::Even)
                .stop_bits(tokio_serial::StopBits::Two),
        )
        .map_err(|e| Error::Connect(e.to_string()))?;
        let mut wake = vec![0u8; 40];
        wake.extend_from_slice(b"/?!\r\n");
        s.write_all(&wake).await.map_err(io)?;
        let mut buf = Vec::new();
        let mut b = [0u8; 256];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        // Identification line, then the data block at 2400 baud.
        loop {
            let n = tokio::time::timeout_at(deadline, s.read(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            buf.extend_from_slice(&b[..n]);
            let t = String::from_utf8_lossy(&buf);
            if let Some(p) = t
                .find('/')
                .filter(|p| t[*p..].contains('\n') && !t[*p..].starts_with("/?"))
                && t[p..].contains('\n')
            {
                break;
            }
        }
        s.set_baud_rate(2400).map_err(|e| Error::Connect(e.to_string()))?;
        buf.clear();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !buf.contains(&b'!') {
            let n = tokio::time::timeout_at(deadline, s.read(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&b[..n]);
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    #[cfg(unix)]
    async fn kamstrup(&self, registers: &[u16]) -> Result<Vec<Option<(f64, u8)>>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio_serial::SerialStream::open(&tokio_serial::new(self.cfg.device_path.trim(), 1200))
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut out = Vec::new();
        for r in registers {
            s.write_all(&kmp_request(*r)).await.map_err(io)?;
            let mut buf = Vec::new();
            let mut b = [0u8; 64];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let v = loop {
                match tokio::time::timeout_at(deadline, s.read(&mut b)).await {
                    Ok(Ok(n)) if n > 0 => {
                        buf.extend_from_slice(&b[..n]);
                        if let Some(p) = buf.iter().position(|x| *x == 0x40)
                            && buf[p..].contains(&0x0D)
                        {
                            break kmp_value(&buf, *r);
                        }
                    }
                    Ok(Err(e)) => return Err(io(e)),
                    _ => break None,
                }
            };
            out.push(v);
        }
        Ok(out)
    }

    #[cfg(not(unix))]
    async fn ultraheat(&self) -> Result<String> {
        Err(Error::Unsupported("serial ports need Linux or macOS".into()))
    }

    #[cfg(not(unix))]
    async fn kamstrup(&self, _r: &[u16]) -> Result<Vec<Option<(f64, u8)>>> {
        Err(Error::Unsupported("serial ports need Linux or macOS".into()))
    }
}

#[async_trait]
impl Driver for HeatMeter {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![Capability::Reads(Channel::HeatEnergy)];
        if self.cfg.kind == HeatMeterKind::Kamstrup {
            caps.extend([
                Capability::Reads(Channel::HeatPower),
                Capability::Reads(Channel::Temperature(TempRole::Flow)),
                Capability::Reads(Channel::Temperature(TempRole::Return)),
                Capability::Reads(Channel::Flow),
            ]);
        }
        DeviceDescription {
            vendor: match self.cfg.kind {
                HeatMeterKind::Ultraheat => "Landis+Gyr",
                HeatMeterKind::Kamstrup => "Kamstrup",
            }
            .into(),
            model: match self.cfg.kind {
                HeatMeterKind::Ultraheat => "Ultraheat heat meter (optical probe)",
                HeatMeterKind::Kamstrup => "403 heat meter (optical probe)",
            }
            .into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_meter".into(),
                kind: AssetKind::Meter,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.poll(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let up = |c: Channel, v: Value| ChannelUpdate::new("heat_meter", c, v, now);
        match self.cfg.kind {
            HeatMeterKind::Ultraheat => {
                let t = self.ultraheat().await?;
                let wh = ultraheat_energy(&t)
                    .ok_or_else(|| Error::Protocol("no heat counter in the meter's answer".into()))?;
                Ok(vec![up(Channel::HeatEnergy, Value::Energy(Energy::wh(wh)))])
            }
            HeatMeterKind::Kamstrup => {
                let v = self.kamstrup(&[60, 80, 86, 87, 74]).await?;
                let mut out = Vec::new();
                if let Some(wh) = v[0].and_then(|(x, u)| kmp_wh(x, u)) {
                    out.push(up(Channel::HeatEnergy, Value::Energy(Energy::wh(wh))));
                }
                if let Some((kw, _)) = v[1] {
                    out.push(up(Channel::HeatPower, Value::Power(Power::watts(kw * 1000.0))));
                }
                for (i, role) in [(2, TempRole::Flow), (3, TempRole::Return)] {
                    if let Some((c, _)) = v[i] {
                        out.push(up(
                            Channel::Temperature(role),
                            Value::Temperature(Temperature::celsius(c)),
                        ));
                    }
                }
                if let Some((lh, _)) = v[4] {
                    out.push(up(Channel::Flow, Value::Number(lh)));
                }
                if out.is_empty() {
                    return Err(Error::Timeout);
                }
                Ok(out)
            }
        }
    }

    fn poll_interval(&self) -> Duration {
        Duration::from_secs(300)
    }

    async fn apply(&mut self, _cx: &DriverCx, _a: &str, c: Control, _v: &Value) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{c}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ultraheat_block() {
        let t = "6.8(0328.872*MWh)6.26(03329.68*m3)9.21(66153690)\r\n6.26*01(03181.94*m3)6.8*01(0315.193*MWh)\r\n!";
        assert_eq!(ultraheat_energy(t), Some(328_872_000.0));
        assert_eq!(ultraheat_energy("6.8(0012.345*GJ)"), Some(12.345 / 0.000_003_6));
    }

    #[test]
    fn kmp_frames() {
        let q = kmp_request(60);
        assert_eq!(&q[..6], &[0x80, 0x3F, 0x10, 0x01, 0x00, 0x3C]);
        assert_eq!(*q.last().unwrap(), 0x0D);
        // Answer: register 60, unit 2 (kWh), 4 bytes, exponent 0, value 12345.
        let mut body = vec![0x3F, 0x10, 0x00, 0x3C, 0x02, 0x04, 0x00, 0x00, 0x00, 0x30, 0x39];
        let crc = crc_1021(&body);
        body.extend_from_slice(&crc.to_be_bytes());
        let mut f = vec![0x40];
        for b in body {
            if ESCAPED.contains(&b) {
                f.extend_from_slice(&[0x1B, b ^ 0xFF]);
            } else {
                f.push(b);
            }
        }
        f.push(0x0D);
        assert_eq!(kmp_value(&f, 60), Some((12345.0, 2)));
        assert_eq!(kmp_wh(12345.0, 2), Some(12_345_000.0));
        assert_eq!(kmp_value(&f, 61), None);
        // Negative exponent: 1234 * 10^-1.
        let mut body = vec![0x3F, 0x10, 0x00, 0x56, 0x25, 0x02, 0x41, 0x04, 0xD2];
        let crc = crc_1021(&body);
        body.extend_from_slice(&crc.to_be_bytes());
        let mut f = vec![0x40];
        f.extend(body);
        f.push(0x0D);
        assert_eq!(kmp_value(&f, 86), Some((123.4, 0x25)));
    }
}
