//! go-e Charger, local HTTP API v2.
//!
//! Quirks:
//! - `amp` is stored in flash; `amx` sets the current without saving (used here).
//! - `frc`: 0 neutral, 1 off, 2 on. `psm`: 0 auto, 1 single phase, 2 three phases.

use async_trait::async_trait;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde_json::Value as Json;

pub struct GoE {
    base: String,
}

impl GoE {
    pub fn new(host: &str) -> Self {
        let base = if host.starts_with("http") {
            host.trim_end_matches('/').to_owned()
        } else {
            format!("http://{host}")
        };
        Self { base }
    }

    async fn status(&self, cx: &DriverCx) -> Result<Json> {
        let r = cx
            .http
            .send(Request::get(format!(
                "{}/api/status?filter=car,amp,amx,nrg,psm,frc,eto,alw,sse,fwv,trx,cards",
                self.base
            )))
            .await?;
        Ok(r.json()?)
    }

    async fn set(&self, cx: &DriverCx, key: &str, v: &str) -> Result<Json> {
        let r = cx
            .http
            .send(Request::get(format!("{}/api/set?{key}={v}", self.base)))
            .await?;
        Ok(r.json()?)
    }
}

pub fn updates(v: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, val: Value| out.push(ChannelUpdate::new("charger", c, val, now));
    if let Some(car) = v.get("car").and_then(Json::as_i64) {
        // 1 idle, 2 charging, 3 waiting for car, 4 complete.
        push(Channel::VehicleConnected, Value::Bool(car >= 2));
        push(Channel::Active, Value::Bool(car == 2));
    }
    if let Some(nrg) = v.get("nrg").and_then(Json::as_array) {
        let f = |i: usize| nrg.get(i).and_then(Json::as_f64);
        if let Some(p) = f(11) {
            push(Channel::Power, Value::Power(Power::watts(p)));
        }
        for (i, ph) in Phase::ALL.iter().enumerate() {
            if let Some(a) = f(4 + i) {
                push(Channel::PhaseCurrent(*ph), Value::Current(Current::amps(a)));
            }
            if let Some(u) = f(i) {
                push(Channel::PhaseVoltage(*ph), Value::Number(u));
            }
        }
    }
    if let Some(e) = v.get("eto").and_then(Json::as_f64) {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(e)));
    }
    if let Some(a) = v.get("amx").or_else(|| v.get("amp")).and_then(Json::as_f64) {
        push(Channel::CurrentLimit, Value::Current(Current::amps(a)));
    }
    // The RFID card of the session: `trx` is its 1-based index into `cards`, 0 without one.
    if let Some(name) = v
        .get("trx")
        .and_then(Json::as_u64)
        .filter(|t| *t > 0)
        .and_then(|t| v.get("cards")?.get(t as usize - 1)?.get("name")?.as_str())
        .filter(|n| !n.is_empty())
    {
        push(Channel::Identifier, Value::Text(name.to_owned()));
    }
    if let Some(p) = v.get("psm").and_then(Json::as_i64) {
        push(
            Channel::PhasesInUse,
            Value::Number(if p == 1 { 1.0 } else { 3.0 }),
        );
    }
    out
}

#[async_trait]
impl Driver for GoE {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "go-e".into(),
            model: "Charger".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::VehicleConnected),
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::CurrentLimit),
                    Capability::Reads(Channel::PhasesInUse),
                    Capability::Reads(Channel::Identifier),
                    Capability::Accepts(Control::CurrentLimit),
                    Capability::Accepts(Control::Phases),
                    Capability::Accepts(Control::Switch),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.status(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        Ok(updates(&self.status(cx).await?, cx.now()))
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::CurrentLimit => {
                let a = value
                    .as_current()
                    .ok_or_else(|| Error::Unsupported(format!("{value}")))?
                    .a();
                if a < 6.0 {
                    self.set(cx, "frc", "1").await?;
                    return Ok(ApplyOutcome::Applied { read_back: None });
                }
                let a = a.clamp(6.0, 32.0).floor();
                self.set(cx, "amx", &format!("{a}")).await?;
                self.set(cx, "frc", "0").await?;
                let s = self.status(cx).await?;
                let rb = s
                    .get("amx")
                    .and_then(Json::as_f64)
                    .map(|x| Value::Current(Current::amps(x)));
                Ok(outcome(&Value::Current(Current::amps(a)), rb, 0.5))
            }
            Control::Phases => {
                let p = value.as_f64().unwrap_or(3.0);
                self.set(cx, "psm", if p <= 1.0 { "1" } else { "2" }).await?;
                Ok(ApplyOutcome::Applied { read_back: None })
            }
            Control::Switch => {
                self.set(
                    cx,
                    "frc",
                    if value.as_bool().unwrap_or(false) {
                        "0"
                    } else {
                        "1"
                    },
                )
                .await?;
                Ok(ApplyOutcome::Applied { read_back: None })
            }
            c => Err(Error::Unsupported(format!("{c}"))),
        }
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.set(cx, "frc", "0").await?;
        self.set(cx, "psm", "0").await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status() {
        let v: Json = serde_json::from_str(
            r#"{"car":2,"amx":10,"nrg":[230,231,229,0,9.9,10.0,10.1,2270,2300,2290,0,6860,0.99,1,1,1],"psm":2,"eto":1234567,
                "trx":2,"cards":[{"name":"Anna","energy":0,"cardId":true},{"name":"Ben","energy":0,"cardId":true}]}"#,
        )
        .unwrap();
        let u = updates(&v, "2026-11-30T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Identifier && x.value == Value::Text("Ben".into()))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(6860.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::PhasesInUse && x.value == Value::Number(3.0))
        );
    }
}
