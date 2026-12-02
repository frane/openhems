//! EARN-E P1 meter readers: they broadcast JSON datagrams to UDP port 16121, a
//! "realtime" one with the power and a "telegram" one with the meter counters. Power in
//! kW, energy in kWh, per tariff.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use tokio::net::UdpSocket;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EarnEConfig {
    /// Address of the reader; datagrams from other senders are ignored.
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
}

fn port() -> u16 {
    16121
}

pub struct EarnE {
    cfg: EarnEConfig,
    socket: Option<UdpSocket>,
    /// The latest value of every key the reader sent.
    last: Map<String, Json>,
}

/// Channel updates from the keys received so far.
pub fn updates(d: &Map<String, Json>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let f = |k: &str| d.get(k).and_then(Json::as_f64);
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("meter", c, v, now));
    if let Some(p) = f("power_delivered") {
        let w = (p - f("power_returned").unwrap_or(0.0)) * 1000.0;
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    let sum = |a: &str, b: &str| match (f(a), f(b)) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0.0) + y.unwrap_or(0.0)),
    };
    if let Some(e) = sum("energy_delivered_tariff1", "energy_delivered_tariff2") {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e * 1000.0)));
    }
    if let Some(e) = sum("energy_returned_tariff1", "energy_returned_tariff2") {
        push(Channel::EnergyOut, Value::Energy(Energy::wh(e * 1000.0)));
    }
    for (p, (i, u)) in Phase::ALL.iter().zip([
        ("current_l1", "voltage_l1"),
        ("current_l2", "voltage_l2"),
        ("current_l3", "voltage_l3"),
    ]) {
        if let Some(a) = f(i) {
            push(Channel::PhaseCurrent(*p), Value::Current(Current::amps(a)));
        }
        if let Some(v) = f(u) {
            push(Channel::PhaseVoltage(*p), Value::Number(v));
        }
    }
    out
}

impl EarnE {
    pub fn new(cfg: EarnEConfig) -> Self {
        Self {
            cfg,
            socket: None,
            last: Map::new(),
        }
    }
}

#[async_trait]
impl Driver for EarnE {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "EARN-E".into(),
            model: "P1 Meter".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "meter".into(),
                kind: AssetKind::Meter,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let s = UdpSocket::bind(("0.0.0.0", self.cfg.port))
            .await
            .map_err(|e| Error::Connect(format!("UDP port {}: {e}", self.cfg.port)))?;
        self.socket = Some(s);
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        if self.socket.is_none() {
            self.connect(cx).await?;
        }
        let Some(s) = self.socket.as_ref() else {
            return Ok(Vec::new());
        };
        let want: Option<IpAddr> = self.cfg.host.parse().ok();
        let mut buf = vec![0u8; 4096];
        let mut wait = Duration::from_secs(3);
        while let Ok(Ok((n, from))) = tokio::time::timeout(wait, s.recv_from(&mut buf)).await {
            if want.is_none_or(|ip| ip == from.ip())
                && let Ok(Json::Object(m)) = serde_json::from_slice::<Json>(&buf[..n])
            {
                self.last.extend(m);
            }
            wait = Duration::from_millis(50);
        }
        if self.last.is_empty() {
            return Err(Error::Timeout);
        }
        Ok(updates(&self.last, cx.now()))
    }

    async fn apply(
        &mut self,
        _cx: &DriverCx,
        _asset: &str,
        control: Control,
        _value: &Value,
    ) -> Result<ApplyOutcome> {
        Err(Error::Unsupported(format!("{control}")))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_packets() {
        let mut m = Map::new();
        let rt: Json =
            serde_json::from_str(r#"{"power_delivered":1.25,"power_returned":0.05,"current_l1":3.1}"#)
                .unwrap();
        let tg: Json = serde_json::from_str(
            r#"{"energy_delivered_tariff1":100.5,"energy_delivered_tariff2":200.0,"energy_returned_tariff1":10.0}"#,
        )
        .unwrap();
        m.extend(rt.as_object().unwrap().clone());
        m.extend(tg.as_object().unwrap().clone());
        let u = updates(&m, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(1200.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(300_500.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyOut && x.value == Value::Energy(Energy::wh(10_000.0)))
        );
    }
}
