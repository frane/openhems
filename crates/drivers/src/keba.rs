//! KEBA KeContact P20/P30 over UDP (port 7090): reports as JSON, plain-text commands.
//!
//! Quirks:
//! - Commands need at least 100 ms between them; the charger answers `TCH-OK :done`.
//! - The charger answers to the sender's port 7090; only one client can listen per host.
//! - Currents are in mA; `currtime` sets a current with a timeout, `failsafe` configures the
//!   fallback when OpenHEMS goes silent.

use core::time::Duration;

use async_trait::async_trait;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde_json::Value as Json;
use tokio::net::UdpSocket;

pub const PORT: u16 = 7090;

/// Parsed values of reports 2 and 3.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub state: Option<u8>,
    pub plug: Option<u8>,
    pub enabled: Option<bool>,
    pub max_current_ma: Option<f64>,
    pub currents_ma: [Option<f64>; 3],
    pub voltages: [Option<f64>; 3],
    pub power_mw: Option<f64>,
    /// Total energy in 0.1 Wh.
    pub energy_total: Option<f64>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    /// RFID tag of the current session (report 100), `None` without one.
    pub rfid: Option<String>,
}

pub fn parse(json: &str, r: &mut Report) -> Result<()> {
    let v: Json = serde_json::from_str(json).map_err(|e| Error::Protocol(e.to_string()))?;
    let n = |k: &str| v.get(k).and_then(Json::as_f64);
    match v.get("ID").and_then(Json::as_str) {
        Some("1") => {
            r.serial = v.get("Serial").and_then(Json::as_str).map(str::to_owned);
            r.firmware = v.get("Firmware").and_then(Json::as_str).map(str::to_owned);
        }
        Some("2") => {
            r.state = n("State").map(|x| x as u8);
            r.plug = n("Plug").map(|x| x as u8);
            r.enabled = n("Enable sys").map(|x| x != 0.0);
            r.max_current_ma = n("Max curr");
        }
        Some("3") => {
            r.currents_ma = [n("I1"), n("I2"), n("I3")];
            r.voltages = [n("U1"), n("U2"), n("U3")];
            r.power_mw = n("P");
            r.energy_total = n("E total");
        }
        Some("100") => {
            r.rfid = v
                .get("RFID tag")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty() && !t.chars().all(|c| c == '0'))
                .map(str::to_owned);
        }
        _ => {}
    }
    Ok(())
}

pub struct Keba {
    host: String,
    sock: Option<UdpSocket>,
    report: Report,
    /// Failsafe timeout and current sent on connect.
    failsafe: Option<(u32, u32)>,
    /// The box did not answer report 100; not asked again.
    no_sessions: bool,
}

impl Keba {
    pub fn new(host: &str, failsafe: Option<(u32, u32)>) -> Self {
        Self {
            host: host.into(),
            sock: None,
            report: Report::default(),
            failsafe,
            no_sessions: false,
        }
    }

    async fn sock(&mut self) -> Result<&UdpSocket> {
        if self.sock.is_none() {
            let s = UdpSocket::bind(("0.0.0.0", PORT))
                .await
                .map_err(|e| Error::Connect(format!("bind {PORT}: {e}")))?;
            s.connect((self.host.as_str(), PORT))
                .await
                .map_err(|e| Error::Connect(e.to_string()))?;
            self.sock = Some(s);
        }
        Ok(self.sock.as_ref().expect("set"))
    }

    async fn call(&mut self, cmd: &str) -> Result<String> {
        let s = self.sock().await?;
        s.send(cmd.as_bytes())
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        let mut buf = [0u8; 2048];
        let n = tokio::time::timeout(Duration::from_secs(2), s.recv(&mut buf))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Connect(e.to_string()))?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
}

#[async_trait]
impl Driver for Keba {
    fn describe(&self) -> DeviceDescription {
        let mut caps = vec![
            Capability::Reads(Channel::Power),
            Capability::Reads(Channel::EnergyIn),
            Capability::Reads(Channel::VehicleConnected),
            Capability::Reads(Channel::Active),
            Capability::Reads(Channel::CurrentLimit),
            Capability::Reads(Channel::Identifier),
            Capability::Accepts(Control::CurrentLimit),
            Capability::Accepts(Control::Switch),
        ];
        for p in Phase::ALL {
            caps.push(Capability::Reads(Channel::PhaseCurrent(p)));
        }
        DeviceDescription {
            vendor: "KEBA".into(),
            model: "KeContact P30".into(),
            serial: self.report.serial.clone(),
            firmware: self.report.firmware.clone(),
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: caps,
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        let r = self.call("report 1").await?;
        parse(&r, &mut self.report)?;
        if let Some((timeout, ma)) = self.failsafe {
            self.call(&format!("failsafe {timeout} {ma} 0")).await?;
        }
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        for c in ["report 2", "report 3"] {
            let r = self.call(c).await?;
            parse(&r, &mut self.report)?;
        }
        // The current session's RFID tag (P30); older firmware does not answer report 100.
        if !self.no_sessions {
            match self.call("report 100").await {
                Ok(r) => {
                    let _ = parse(&r, &mut self.report);
                }
                Err(Error::Timeout) => self.no_sessions = true,
                Err(e) => return Err(e),
            }
        }
        let r = &self.report;
        let mut out = Vec::new();
        if let Some(p) = r.power_mw {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Power,
                Value::Power(Power::watts(p / 1000.0)),
                now,
            ));
        }
        if let Some(e) = r.energy_total {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(e / 10.0)),
                now,
            ));
        }
        if let Some(p) = r.plug {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::VehicleConnected,
                Value::Bool(p >= 5),
                now,
            ));
        }
        if let Some(s) = r.state {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Active,
                Value::Bool(s == 3),
                now,
            ));
        }
        if let Some(t) = &r.rfid {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::Identifier,
                Value::Text(t.clone()),
                now,
            ));
        }
        if let Some(m) = r.max_current_ma {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::CurrentLimit,
                Value::Current(Current::amps(m / 1000.0)),
                now,
            ));
        }
        for (i, p) in Phase::ALL.iter().enumerate() {
            if let Some(a) = r.currents_ma[i] {
                out.push(ChannelUpdate::new(
                    "charger",
                    Channel::PhaseCurrent(*p),
                    Value::Current(Current::amps(a / 1000.0)),
                    now,
                ));
            }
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
        if asset != "charger" {
            return Err(Error::Unsupported(asset.into()));
        }
        match control {
            Control::CurrentLimit => {
                let a = value
                    .as_current()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .a();
                if a < 6.0 {
                    let resp = self.call("ena 0").await?;
                    if !resp.contains("TCH-OK") {
                        return Ok(ApplyOutcome::Failed { detail: resp });
                    }
                    return Ok(ApplyOutcome::Applied { read_back: None });
                }
                let ma = (a.min(63.0) * 1000.0).round() as u32;
                let resp = self.call(&format!("curr {ma}")).await?;
                if !resp.contains("TCH-OK") {
                    return Ok(ApplyOutcome::Failed { detail: resp });
                }
                if self.report.enabled == Some(false) {
                    self.call("ena 1").await?;
                }
                let r = self.call("report 2").await?;
                parse(&r, &mut self.report)?;
                let rb = self
                    .report
                    .max_current_ma
                    .map(|m| Value::Current(Current::amps(m / 1000.0)));
                Ok(outcome(
                    &Value::Current(Current::amps(f64::from(ma) / 1000.0)),
                    rb,
                    0.1,
                ))
            }
            Control::Switch => {
                let on = value.as_bool().unwrap_or(false);
                let resp = self.call(if on { "ena 1" } else { "ena 0" }).await?;
                Ok(if resp.contains("TCH-OK") {
                    ApplyOutcome::Applied { read_back: None }
                } else {
                    ApplyOutcome::Failed { detail: resp }
                })
            }
            c => Err(Error::Unsupported(format!("{c}"))),
        }
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        self.call("ena 1").await?;
        self.call("curr 63000").await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reports() {
        let mut r = Report::default();
        parse(
            r#"{"ID": "2","State": 3,"Error1": 0,"Plug": 7,"Enable sys": 1,"Max curr": 16000,"Serial": "1"}"#,
            &mut r,
        )
        .unwrap();
        parse(r#"{"ID": "3","U1": 230,"U2": 231,"U3": 229,"I1": 15900,"I2": 15800,"I3": 16000,"P": 10950000,"PF": 998,"E pres": 41300,"E total": 123456789}"#, &mut r).unwrap();
        assert_eq!(r.state, Some(3));
        assert_eq!(r.plug, Some(7));
        assert_eq!(r.power_mw, Some(10_950_000.0));
        assert_eq!(r.currents_ma[1], Some(15_800.0));
        parse(r#"{"ID": "100","Session ID": 35,"RFID tag": "e3f76b8d00000000","RFID class": "01010400000000000000"}"#, &mut r).unwrap();
        assert_eq!(r.rfid.as_deref(), Some("e3f76b8d00000000"));
        parse(r#"{"ID": "100","RFID tag": "0000000000000000"}"#, &mut r).unwrap();
        assert_eq!(r.rfid, None);
    }
}
