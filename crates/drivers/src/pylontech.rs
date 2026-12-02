//! Pylontech high-voltage battery systems (and compatible BMS) through their ASCII console
//! over TCP (a serial server on the console port, 1234 by default).
//!
//! A command is sent with CR; the answer echoes the command, then `@`, then the lines, and
//! ends with the prompt `pylon>`. Line endings mix LF and CR LF. In the answer to `pwr`,
//! line 5 (counting the lines after `@` from 1) holds space-separated values: voltage (mV),
//! current (mA, flowing into the battery, negative while discharging), ... and in column 16
//! the state of charge as `NN%`.

use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Power, Soc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PylontechConfig {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    1234
}

pub struct Pylontech {
    cfg: PylontechConfig,
}

/// The lines of a console answer after the echo and `@`.
pub fn lines(raw: &str, cmd: &str) -> Option<Vec<String>> {
    let mut l: Vec<String> = raw
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty() && *x != "pylon>" && *x != "$$")
        .map(str::to_string)
        .collect();
    let echo = l.iter().position(|x| x == cmd)?;
    l.drain(..=echo);
    if l.first().map(String::as_str) != Some("@") {
        return None;
    }
    l.remove(0);
    Some(l)
}

/// State of charge from the answer to `pwr`.
pub fn soc(pwr: &[String]) -> Option<f64> {
    pwr.get(4)?
        .split_whitespace()
        .nth(15)?
        .trim_end_matches('%')
        .parse()
        .ok()
}

/// Battery power (positive while charging) from the answer to `pwr`.
pub fn power(pwr: &[String]) -> Option<f64> {
    let mut c = pwr.get(4)?.split_whitespace();
    let mv: f64 = c.next()?.parse().ok()?;
    let ma: f64 = c.next()?.parse().ok()?;
    Some((mv / 1000.0 * ma / 1000.0 * 10.0).round() / 10.0)
}

impl Pylontech {
    pub fn new(cfg: PylontechConfig) -> Self {
        Self { cfg }
    }

    async fn command(&self, cmd: &str) -> Result<Vec<String>> {
        let io = |e: std::io::Error| Error::Connect(e.to_string());
        let mut s = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect((self.cfg.host.trim(), self.cfg.port)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(io)?;
        s.write_all(format!("{cmd}\r").as_bytes()).await.map_err(io)?;
        let mut out = Vec::new();
        let mut b = [0u8; 120];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !out.ends_with(b"pylon>") {
            let n = tokio::time::timeout_at(deadline, s.read(&mut b))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(io)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&b[..n]);
            while out
                .last()
                .is_some_and(|c| *c == b'\r' || *c == b'\n' || *c == b' ')
            {
                out.pop();
            }
        }
        lines(&String::from_utf8_lossy(&out), cmd)
            .ok_or_else(|| Error::Protocol("unexpected console answer".into()))
    }
}

#[async_trait]
impl Driver for Pylontech {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Pylontech".into(),
            model: "High-voltage battery (console)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "battery".into(),
                kind: AssetKind::Battery,
                capabilities: vec![Capability::Reads(Channel::Soc), Capability::Reads(Channel::Power)],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        self.command("pwr").await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let l = self.command("pwr").await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(s) = soc(&l) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Soc,
                Value::Soc(Soc::percent(s)),
                now,
            ));
        }
        if let Some(w) = power(&l) {
            out.push(ChannelUpdate::new(
                "battery",
                Channel::Power,
                Value::Power(Power::watts(w)),
                now,
            ));
        }
        Ok(out)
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
    fn reads_the_state_of_charge() {
        let raw = "pwr\r\n@\r\nAverage temperature : 21000\r\nDC Voltage : 400000\r\nBat Voltage : 399000\r\nheader\r\n399000 -5000 21000 20000 22000 3300 3340 20000 22000 3300 3340 Normal Normal Normal Normal 87% 43000 mAH 86% 9000 Wh x y z Normal Normal Normal Normal 0\r\n$$\r\n\rpylon>";
        let l = lines(raw, "pwr").unwrap();
        assert_eq!(soc(&l), Some(87.0));
        assert_eq!(power(&l), Some(-1995.0));
    }
}
