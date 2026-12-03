//! SolaX X1 Micro inverters (2-in-1) on the local network. Requests are binary packets,
//! base64-encoded, POSTed to `http://<inverter>/`; the answer is a base64 packet as well.
//! Packets start with `$$`, carry the inverter's serial number at 8 (14 bytes) and end with
//! a CRC-16 (polynomial 0x8005, initial value 0, most significant bit first, high byte
//! first).
//!
//! Data answer (little endian): AC power at 74 (W), lifetime energy at 92 (0.1 kWh, 32 bit),
//! operating mode at 90 (2 is normal). The power ratio packet sets the output limit in
//! percent of the rated power.

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Direction, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolaxMicroConfig {
    pub host: String,
    /// Serial number of the inverter (14 characters).
    pub serial: String,
    /// Rated power in W, to turn a limit in W into the inverter's percent.
    #[serde(default = "rated")]
    pub rated_power: f64,
}

fn rated() -> f64 {
    800.0
}

pub struct SolaxMicro {
    cfg: SolaxMicroConfig,
}

pub fn crc16(d: &[u8]) -> [u8; 2] {
    let mut reg: u16 = 0;
    for &b in d {
        reg ^= u16::from(b) << 8;
        for _ in 0..8 {
            reg = if reg & 0x8000 != 0 {
                (reg << 1) ^ 0x8005
            } else {
                reg << 1
            };
        }
    }
    reg.to_be_bytes()
}

fn finish(mut b: Vec<u8>, serial: &str) -> String {
    for (i, c) in serial.bytes().take(14).enumerate() {
        b[8 + i] = c;
    }
    let n = b.len();
    let c = crc16(&b[..n - 2]);
    b[n - 2] = c[0];
    b[n - 1] = c[1];
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// The request for live data.
pub fn data_packet(serial: &str) -> String {
    let mut b = vec![0u8; 69];
    b[..8].copy_from_slice(&[0x24, 0x24, 0x45, 0x00, 0x08, 0x04, 0x01, 0x1c]);
    b[64] = 0x01;
    finish(b, serial)
}

/// The request that sets the output limit in percent.
pub fn ratio_packet(serial: &str, percent: u16) -> String {
    let mut b = vec![0u8; 76];
    b[..8].copy_from_slice(&[0x24, 0x24, 0x4c, 0x00, 0x08, 0x03, 0x02, 0x1c]);
    b[29] = 0x04;
    for x in &mut b[30..62] {
        *x = rand::random();
    }
    b[62] = 0x0a;
    b[64] = 0x02;
    b[65] = 0x07;
    b[67] = 0x01;
    b[68] = 0x03;
    b[70] = 0x02;
    b[72..74].copy_from_slice(&percent.to_le_bytes());
    finish(b, serial)
}

/// Power (W) and lifetime energy (Wh) from a data answer of this inverter.
pub fn parse(answer: &str, serial: &str) -> Option<(f64, Option<f64>)> {
    let d = base64::engine::general_purpose::STANDARD
        .decode(answer.trim().replace('\n', ""))
        .ok()?;
    if d.len() < 80 || d.get(8..22)? != serial.as_bytes().get(..14)? {
        return None;
    }
    let u16le = |i: usize| f64::from(u16::from_le_bytes([d[i], d[i + 1]]));
    let total = (d.len() >= 96).then(|| f64::from(u32::from_le_bytes([d[92], d[93], d[94], d[95]])) * 100.0);
    Some((u16le(74), total))
}

impl SolaxMicro {
    pub fn new(cfg: SolaxMicroConfig) -> Self {
        Self { cfg }
    }

    async fn post(&self, cx: &DriverCx, packet: String) -> Result<String> {
        let mut r = Request::post(format!("http://{}/", self.cfg.host.trim()))
            .header("Content-Type", "application/octet-stream");
        r.body = Some(packet.into_bytes());
        let resp = cx.http.send(r).await?;
        resp.check()?;
        Ok(resp.text())
    }
}

#[async_trait]
impl Driver for SolaxMicro {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "SolaX".into(),
            model: "X1 Micro".into(),
            serial: Some(self.cfg.serial.clone()),
            firmware: None,
            assets: vec![AssetDescription {
                key: "pv".into(),
                kind: AssetKind::Pv,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyOut),
                    Capability::Accepts(Control::PowerLimit(Direction::Out)),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let a = self.post(cx, data_packet(&self.cfg.serial)).await?;
        let (w, wh) = parse(&a, &self.cfg.serial)
            .ok_or_else(|| Error::Protocol("no data from the inverter (serial number?)".into()))?;
        let now = cx.now();
        let mut out = vec![ChannelUpdate::new(
            "pv",
            Channel::Power,
            Value::Power(Power::watts(-w)),
            now,
        )];
        if let Some(wh) = wh {
            out.push(ChannelUpdate::new(
                "pv",
                Channel::EnergyOut,
                Value::Energy(Energy::wh(wh)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if c != Control::PowerLimit(Direction::Out) {
            return Err(Error::Unsupported(format!("{c}")));
        }
        let w = v
            .as_power()
            .ok_or_else(|| Error::Unsupported(format!("{v}")))?
            .w()
            .max(0.0);
        let pct = (w / self.cfg.rated_power.max(1.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u16;
        self.post(cx, ratio_packet(&self.cfg.serial, pct)).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.post(cx, ratio_packet(&self.cfg.serial, 100))
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_and_answers() {
        let p = base64::engine::general_purpose::STANDARD
            .decode(data_packet("X1M12345678901"))
            .unwrap();
        assert_eq!(p.len(), 69);
        assert_eq!(&p[8..22], b"X1M12345678901");
        assert_eq!(crc16(&p[..67]), [p[67], p[68]]);
        let mut a = vec![0u8; 102];
        a[8..22].copy_from_slice(b"X1M12345678901");
        a[74..76].copy_from_slice(&612u16.to_le_bytes());
        a[92..96].copy_from_slice(&12345u32.to_le_bytes());
        let s = base64::engine::general_purpose::STANDARD.encode(&a);
        assert_eq!(parse(&s, "X1M12345678901"), Some((612.0, Some(1_234_500.0))));
        assert_eq!(parse(&s, "OTHER123456789"), None);
    }
}
