//! Plugwise Smile P1 gateways on the local network. HTTP basic authentication with the
//! user `smile` and the Smile ID printed on the gateway. Firmware 4 and later report the
//! meter in the logs of the building location of `/core/domain_objects` (power in W per
//! tariff, counters in Wh); older firmware reports it in the services of `/core/modules`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Energy, Power};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlugwiseConfig {
    pub host: String,
    /// The Smile ID (eight letters on the gateway's label).
    pub smile_id: String,
    #[serde(default = "smile")]
    pub username: String,
}

fn smile() -> String {
    "smile".into()
}

pub struct Plugwise {
    cfg: PlugwiseConfig,
    legacy: Option<bool>,
}

/// Point values (W, V) and counters (Wh) by measurement name, summed over the tariffs.
#[derive(Debug, Default, PartialEq)]
pub struct Readings {
    pub point: BTreeMap<String, f64>,
    pub cumulative: BTreeMap<String, f64>,
}

#[derive(Default)]
struct Frame {
    name: String,
    typ: Option<String>,
    text: String,
    direction: Option<String>,
    vals: Vec<(Option<String>, f64)>,
    found: Vec<(bool, String, f64)>,
}

/// Meter readings from a `/core/domain_objects` or `/core/modules` document.
pub fn parse(xml: &str) -> Readings {
    let mut r = Reader::from_str(xml);
    let mut stack: Vec<Frame> = Vec::new();
    let mut out = Readings::default();
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let direction = (name == "measurement")
                    .then(|| {
                        e.attributes().flatten().find_map(|a| {
                            (a.key.as_ref() == b"directionality")
                                .then(|| String::from_utf8_lossy(&a.value).into_owned())
                        })
                    })
                    .flatten();
                stack.push(Frame {
                    name,
                    direction,
                    ..Frame::default()
                });
            }
            Ok(Event::Text(t)) => {
                if let Some(f) = stack.last_mut() {
                    f.text.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Ok(Event::End(_)) => {
                let Some(f) = stack.pop() else { break };
                let parent = stack.last_mut();
                match f.name.as_str() {
                    "type" => {
                        if let Some(p) = parent {
                            p.typ = Some(f.text.trim().to_owned());
                        }
                    }
                    "measurement" => {
                        if let (Ok(v), Some(log)) = (
                            f.text.trim().parse::<f64>(),
                            stack.iter_mut().rev().find(|x| is_log(&x.name)),
                        ) {
                            log.vals.push((f.direction, v));
                        }
                    }
                    n if is_log(n) => {
                        let point = n == "point_log" || n == "electricity_point_meter";
                        let legacy = n.starts_with("electricity_");
                        let found: Vec<(bool, String, f64)> = f
                            .vals
                            .into_iter()
                            .filter_map(|(d, v)| {
                                let m = if legacy {
                                    format!("electricity_{}", d?)
                                } else {
                                    f.typ.clone()?
                                };
                                Some((point, m, v))
                            })
                            .collect();
                        if let Some(holder) = stack
                            .iter_mut()
                            .rev()
                            .find(|x| x.name == "location" || x.name == "module")
                        {
                            holder.found.extend(found);
                        }
                    }
                    "location" | "module" if f.name == "module" || f.typ.as_deref() == Some("building") => {
                        for (point, m, v) in f.found {
                            let map = if point {
                                &mut out.point
                            } else {
                                &mut out.cumulative
                            };
                            *map.entry(m).or_default() += v;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn is_log(n: &str) -> bool {
    matches!(
        n,
        "point_log" | "cumulative_log" | "electricity_point_meter" | "electricity_cumulative_meter"
    )
}

/// Channel updates from the readings.
pub fn updates(r: &Readings, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("meter", c, v, now));
    let p = |k: &str| r.point.get(k).copied();
    if p("electricity_consumed").is_some() || p("electricity_produced").is_some() {
        let w = p("electricity_consumed").unwrap_or(0.0) - p("electricity_produced").unwrap_or(0.0);
        push(Channel::Power, Value::Power(Power::watts(w)));
    }
    if let Some(e) = r.cumulative.get("electricity_consumed") {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(*e)));
    }
    if let Some(e) = r.cumulative.get("electricity_produced") {
        push(Channel::EnergyOut, Value::Energy(Energy::wh(*e)));
    }
    for (ph, n) in Phase::ALL.iter().zip(["one", "two", "three"]) {
        let c = p(&format!("electricity_phase_{n}_consumed"));
        let o = p(&format!("electricity_phase_{n}_produced"));
        if c.is_some() || o.is_some() {
            let w = c.unwrap_or(0.0) - o.unwrap_or(0.0);
            push(Channel::PhasePower(*ph), Value::Power(Power::watts(w)));
        }
        if let Some(v) = p(&format!("voltage_phase_{n}")) {
            push(Channel::PhaseVoltage(*ph), Value::Number(v));
        }
    }
    out
}

impl Plugwise {
    pub fn new(cfg: PlugwiseConfig) -> Self {
        Self { cfg, legacy: None }
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<String> {
        let r = cx
            .http
            .send(
                Request::get(format!("http://{}{path}", self.cfg.host))
                    .basic(&self.cfg.username, &self.cfg.smile_id),
            )
            .await?;
        if r.status == 401 {
            return Err(Error::Device("Plugwise: Smile ID not accepted".into()));
        }
        r.check()?;
        Ok(r.text())
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<Readings> {
        if self.legacy != Some(true) {
            let r = parse(&self.get(cx, "/core/domain_objects").await?);
            if !r.point.is_empty() || self.legacy == Some(false) {
                self.legacy = Some(false);
                return Ok(r);
            }
        }
        let r = parse(&self.get(cx, "/core/modules").await?);
        if r.point.is_empty() && r.cumulative.is_empty() {
            return Err(Error::Protocol("no P1 meter data on this Smile".into()));
        }
        self.legacy = Some(true);
        Ok(r)
    }
}

#[async_trait]
impl Driver for Plugwise {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Plugwise".into(),
            model: "Smile P1".into(),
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

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.read(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let r = self.read(cx).await?;
        Ok(updates(&r, cx.now()))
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

    const NEW: &str = r#"<domain_objects>
      <location id="a"><name>Home</name><type>building</type><logs>
        <point_log id="1"><type>electricity_consumed</type><unit>W</unit><period>
          <measurement log_date="x" tariff="nl_peak">0.00</measurement>
          <measurement log_date="x" tariff="nl_offpeak">486.00</measurement></period></point_log>
        <point_log id="2"><type>electricity_produced</type><unit>W</unit><period>
          <measurement log_date="x" tariff="nl_peak">0.00</measurement>
          <measurement log_date="x" tariff="nl_offpeak">0.00</measurement></period></point_log>
        <cumulative_log id="3"><type>electricity_consumed</type><unit>Wh</unit><period>
          <measurement log_date="x" tariff="nl_peak">13966608.00</measurement>
          <measurement log_date="x" tariff="nl_offpeak">17643423.00</measurement></period></cumulative_log>
        <point_log id="4"><type>voltage_phase_one</type><unit>V</unit><period>
          <measurement log_date="x">233.20</measurement></period></point_log>
      </logs></location>
      <location id="b"><name>Living</name><type>room</type><logs>
        <point_log id="5"><type>electricity_consumed</type><period>
          <measurement log_date="x">55.00</measurement></period></point_log>
      </logs></location>
    </domain_objects>"#;

    const LEGACY: &str = r#"<modules><module id="m"><services>
      <electricity_point_meter id="p">
        <measurement log_date="x" directionality="consumed" unit="W">458.0</measurement>
        <measurement log_date="x" directionality="produced" unit="W">0.0</measurement>
      </electricity_point_meter>
      <electricity_cumulative_meter id="c">
        <measurement log_date="x" directionality="consumed" tariff_indicator="nl_peak" unit="Wh">1622000.0</measurement>
        <measurement log_date="x" directionality="consumed" tariff_indicator="nl_offpeak" unit="Wh">1000.0</measurement>
        <measurement log_date="x" directionality="produced" tariff_indicator="nl_peak" unit="Wh">2000.0</measurement>
      </electricity_cumulative_meter>
    </services></module></modules>"#;

    #[test]
    fn reads_the_building_of_new_firmware() {
        let r = parse(NEW);
        assert_eq!(r.point.get("electricity_consumed"), Some(&486.0));
        assert_eq!(r.cumulative.get("electricity_consumed"), Some(&31_610_031.0));
        let u = updates(&r, jiff::Timestamp::UNIX_EPOCH);
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(486.0)))
        );
        assert!(u.iter().any(|x| x.channel == Channel::PhaseVoltage(Phase::L1)));
    }

    #[test]
    fn reads_the_modules_of_old_firmware() {
        let r = parse(LEGACY);
        assert_eq!(r.point.get("electricity_consumed"), Some(&458.0));
        assert_eq!(r.cumulative.get("electricity_consumed"), Some(&1_623_000.0));
        assert_eq!(r.cumulative.get("electricity_produced"), Some(&2000.0));
    }
}
