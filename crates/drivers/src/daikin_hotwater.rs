//! Daikin heat pump hot water systems with the AirBase / BRP15B61 controller, local HTTP.
//!
//! `GET /skyfi/hotwater/get_unit_info` answers `ret=OK,pow=1,boost=0,boil_level=0,
//! temp_set=..,temp_tank=..,temp_outside=..,...` (comma separated, `-` or empty when a value
//! is missing). `GET /skyfi/hotwater/set_control_info?pow=1` switches it, `boost=1` heats
//! once to the boil level. `get_day_power` answers `ep_day0_2hours`, the energy of the
//! twelve 2-hour periods of the day in kWh separated by `/`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DaikinHotWaterConfig {
    pub host: String,
}

/// The fields of an answer; `None` unless `ret=OK`.
pub fn parse(body: &str) -> Option<BTreeMap<String, String>> {
    let m: BTreeMap<String, String> = body
        .trim()
        .split(',')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    (m.get("ret").map(String::as_str) == Some("OK")).then_some(m)
}

pub fn updates(m: &BTreeMap<String, String>, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let num = |k: &str| m.get(k).and_then(|v| v.parse::<f64>().ok());
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("heat_pump", c, v, now));
    if let Some(p) = m.get("pow").and_then(|v| v.parse::<u8>().ok()) {
        push(Channel::Active, Value::Bool(p == 1));
    }
    for (k, role) in [
        ("temp_tank", TempRole::HotWater),
        ("temp_outside", TempRole::Outdoor),
    ] {
        if let Some(t) = num(k) {
            push(
                Channel::Temperature(role),
                Value::Temperature(Temperature::celsius(t)),
            );
        }
    }
    out
}

pub struct DaikinHotWater {
    cfg: DaikinHotWaterConfig,
}

impl DaikinHotWater {
    pub fn new(cfg: DaikinHotWaterConfig) -> Self {
        Self { cfg }
    }

    async fn get(&self, cx: &DriverCx, path: &str, q: &[(&str, &str)]) -> Result<BTreeMap<String, String>> {
        let mut r = Request::get(format!(
            "http://{}/skyfi/hotwater/{path}",
            self.cfg.host.trim().trim_end_matches('/')
        ));
        if !q.is_empty() {
            r = r.query(q);
        }
        let resp = cx.http.send(r).await?;
        resp.check()?;
        parse(&resp.text()).ok_or_else(|| Error::Device(format!("Daikin hot water: {}", resp.text())))
    }
}

#[async_trait]
impl Driver for DaikinHotWater {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Daikin".into(),
            model: "AirBase hot water (BRP15B61)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "heat_pump".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::HotWater)),
                    Capability::Reads(Channel::Temperature(TempRole::Outdoor)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::Start),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.get(cx, "get_unit_info", &[]).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let m = self.get(cx, "get_unit_info", &[]).await?;
        Ok(updates(&m, cx.now()))
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        let on = if v.as_bool().unwrap_or(true) { "1" } else { "0" };
        let key = match c {
            Control::Switch => "pow",
            // A one-off heating to the boil level.
            Control::Start => "boost",
            c => return Err(Error::Unsupported(format!("{c}"))),
        };
        self.get(cx, "set_control_info", &[(key, on)]).await?;
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let m = parse("ret=OK,pow=1,boost=0,boil_level=0,temp_set=55,temp_tank=48,temp_outside=-").unwrap();
        let u = updates(&m, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].value, Value::Bool(true));
        assert_eq!(u[1].value, Value::Temperature(Temperature::celsius(48.0)));
        assert!(parse("ret=PARAM NG").is_none());
    }
}
