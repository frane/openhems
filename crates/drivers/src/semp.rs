//! SEMP (Simple Energy Management Protocol) client: appliances and gateways that expose
//! their devices as `Device2EM` XML over HTTP and accept `EM2Device` control messages.
//!
//! A gateway may host several devices; each becomes an asset keyed by its `DeviceId`.
//! Planning requests (earliest start, latest end, running time) are reported as status
//! text and as the `Active` flag; switching on a device that asked for a timeframe starts
//! it.

use std::collections::BTreeMap;

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::Power;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

pub const NS: &str = "http://www.sma.de/communication/schema/SEMP/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SempConfig {
    /// Base URL of the SEMP endpoint, e.g. `http://192.168.1.60:8080/semp`.
    pub url: String,
    /// Only these device ids (default: all the endpoint reports).
    #[serde(default)]
    pub devices: Vec<String>,
}

/// A parsed XML element: name (without namespace prefix), text and children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    pub fn path(&self, p: &[&str]) -> Option<&Node> {
        p.iter().try_fold(self, |n, s| n.child(s))
    }
    pub fn text_at(&self, p: &[&str]) -> Option<&str> {
        self.path(p).map(|n| n.text.trim())
    }
    pub fn num_at(&self, p: &[&str]) -> Option<f64> {
        self.text_at(p)?.parse().ok()
    }
}

pub fn parse(xml: &str) -> Result<Node> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(true);
    let mut stack: Vec<Node> = vec![Node::default()];
    loop {
        match r
            .read_event()
            .map_err(|e| Error::Protocol(format!("SEMP XML: {e}")))?
        {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                stack.push(Node {
                    name,
                    ..Default::default()
                });
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if let Some(top) = stack.last_mut() {
                    top.children.push(Node {
                        name,
                        ..Default::default()
                    });
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text
                        .push_str(&t.unescape().map_err(|e| Error::Protocol(e.to_string()))?);
                }
            }
            Event::End(_) => {
                let n = stack.pop().unwrap_or_default();
                match stack.last_mut() {
                    Some(top) => top.children.push(n),
                    None => return Ok(n),
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack
        .pop()
        .and_then(|root| root.children.into_iter().next())
        .ok_or_else(|| Error::Protocol("SEMP: empty document".into()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SempDevice {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub vendor: String,
    pub serial: String,
    pub max_power: Option<f64>,
    pub min_power: Option<f64>,
    pub interruptible: bool,
    pub accepts_signals: bool,
    pub on: Option<bool>,
    pub power: Option<f64>,
    /// (earliest start, latest end, min running time, max running time) in seconds from now.
    pub timeframes: Vec<(f64, f64, f64, f64)>,
}

impl SempDevice {
    pub fn kind(&self) -> AssetKind {
        match self.device_type.as_str() {
            "DishWasher" | "WashingMachine" | "Dryer" | "WasherDryer" => AssetKind::Appliance,
            "EVCharger" => AssetKind::Wallbox,
            "HeatPump" => AssetKind::HeatPump,
            "Heater" | "HeatingRod" | "WaterHeating" => AssetKind::HeatingRod,
            _ => AssetKind::Load,
        }
    }

    /// Whether the device takes a recommended power (variable consumers).
    pub fn modulated(&self) -> bool {
        matches!((self.min_power, self.max_power), (Some(a), Some(b)) if b > a + 1.0)
    }
}

pub fn devices(doc: &Node) -> Vec<SempDevice> {
    let mut by_id: BTreeMap<String, SempDevice> = BTreeMap::new();
    for info in doc.all("DeviceInfo") {
        let Some(id) = info.text_at(&["Identification", "DeviceId"]) else {
            continue;
        };
        let d = by_id.entry(id.to_owned()).or_default();
        d.id = id.to_owned();
        d.name = info
            .text_at(&["Identification", "DeviceName"])
            .unwrap_or(id)
            .to_owned();
        d.device_type = info
            .text_at(&["Identification", "DeviceType"])
            .unwrap_or("Other")
            .to_owned();
        d.vendor = info
            .text_at(&["Identification", "DeviceVendor"])
            .unwrap_or("")
            .to_owned();
        d.serial = info
            .text_at(&["Identification", "DeviceSerial"])
            .unwrap_or("")
            .to_owned();
        d.max_power = info.num_at(&["Characteristics", "MaxPowerConsumption"]);
        d.min_power = info.num_at(&["Characteristics", "MinPowerConsumption"]);
        d.interruptible =
            info.text_at(&["Capabilities", "Interruptions", "InterruptionsAllowed"]) == Some("true");
    }
    for st in doc.all("DeviceStatus") {
        let Some(id) = st.text_at(&["DeviceId"]) else {
            continue;
        };
        let d = by_id.entry(id.to_owned()).or_default();
        d.id = id.to_owned();
        d.accepts_signals = st.text_at(&["EMSignalsAccepted"]) == Some("true");
        d.on = st.text_at(&["Status"]).map(|s| s == "On");
        d.power = st.num_at(&["PowerConsumption", "PowerInfo", "AveragePower"]);
    }
    for pr in doc.all("PlanningRequest") {
        for tf in pr.all("Timeframe") {
            let Some(id) = tf.text_at(&["DeviceId"]) else {
                continue;
            };
            if let Some(d) = by_id.get_mut(id) {
                d.timeframes.push((
                    tf.num_at(&["EarliestStart"]).unwrap_or(0.0),
                    tf.num_at(&["LatestEnd"]).unwrap_or(0.0),
                    tf.num_at(&["MinRunningTime"]).unwrap_or(0.0),
                    tf.num_at(&["MaxRunningTime"]).unwrap_or(0.0),
                ));
            }
        }
    }
    by_id.into_values().collect()
}

/// The control message for one device.
pub fn control(id: &str, on: bool, power_w: Option<f64>) -> String {
    let p = power_w
        .map(|p| {
            format!(
                "<RecommendedPowerConsumption>{:.0}</RecommendedPowerConsumption>",
                p.max(0.0)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><EM2Device xmlns="{NS}"><DeviceControl><DeviceId>{}</DeviceId><On>{on}</On>{p}<Timestamp>0</Timestamp></DeviceControl></EM2Device>"#,
        xml_escape(id)
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub struct Semp {
    cfg: SempConfig,
    devices: Vec<SempDevice>,
}

impl Semp {
    pub fn new(cfg: SempConfig) -> Self {
        Self {
            cfg,
            devices: Vec::new(),
        }
    }

    fn base(&self) -> String {
        let u = self.cfg.url.trim_end_matches('/');
        if u.starts_with("http") {
            u.to_owned()
        } else {
            format!("http://{u}")
        }
    }

    async fn fetch(&mut self, cx: &DriverCx) -> Result<()> {
        let r = cx.http.send(Request::get(format!("{}/", self.base()))).await?;
        let doc = parse(&r.text())?;
        let mut d = devices(&doc);
        if !self.cfg.devices.is_empty() {
            d.retain(|x| self.cfg.devices.contains(&x.id));
        }
        self.devices = d;
        Ok(())
    }
}

#[async_trait]
impl Driver for Semp {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: self.devices.first().map_or("SEMP".into(), |d| d.vendor.clone()),
            model: "SEMP".into(),
            serial: None,
            firmware: None,
            assets: self
                .devices
                .iter()
                .map(|d| {
                    let mut caps = vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::SwitchState),
                        Capability::Reads(Channel::Active),
                        Capability::Reads(Channel::Status),
                    ];
                    if d.accepts_signals {
                        caps.push(Capability::Accepts(Control::Switch));
                        if d.kind() == AssetKind::Appliance {
                            caps.push(Capability::Accepts(Control::Start));
                        }
                        if d.modulated() {
                            caps.push(Capability::Accepts(Control::PowerSetpoint));
                        }
                    }
                    AssetDescription {
                        key: d.id.clone(),
                        kind: d.kind(),
                        capabilities: caps,
                    }
                })
                .collect(),
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.fetch(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.fetch(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        for d in &self.devices {
            if let Some(p) = d.power {
                out.push(ChannelUpdate::new(
                    &d.id,
                    Channel::Power,
                    Value::Power(Power::watts(p)),
                    now,
                ));
            }
            if let Some(on) = d.on {
                out.push(ChannelUpdate::new(
                    &d.id,
                    Channel::SwitchState,
                    Value::Bool(on),
                    now,
                ));
            }
            out.push(ChannelUpdate::new(
                &d.id,
                Channel::Active,
                Value::Bool(!d.timeframes.is_empty() || d.on == Some(true)),
                now,
            ));
            let status = d
                .timeframes
                .iter()
                .map(|(e, l, min, max)| {
                    format!(
                        "window +{:.0}–+{:.0} min, run {:.0}–{:.0} min",
                        e / 60.0,
                        l / 60.0,
                        min / 60.0,
                        max / 60.0
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            out.push(ChannelUpdate::new(
                &d.id,
                Channel::Status,
                Value::Text(status),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control_: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        let Some(d) = self.devices.iter().find(|d| d.id == asset).cloned() else {
            return Err(Error::Unsupported(format!("no SEMP device {asset}")));
        };
        let (on, power) = match (control_, value) {
            (Control::Switch | Control::Start, Value::Bool(b)) => (*b, None),
            (Control::Start, _) => (true, None),
            (Control::PowerSetpoint, v) => {
                let w = v.as_power().map_or(0.0, |p| p.w());
                (w > 1.0, Some(w))
            }
            _ => return Err(Error::Unsupported(format!("{control_} on SEMP"))),
        };
        let mut r = Request::post(format!("{}/", self.base()));
        r = r.header("Content-Type", "application/xml");
        r.body = Some(control(&d.id, on, power).into_bytes());
        cx.http.send(r).await?;
        self.fetch(cx).await?;
        let now_on = self.devices.iter().find(|x| x.id == asset).and_then(|x| x.on);
        Ok(match now_on {
            Some(x) if x == on => ApplyOutcome::Applied {
                read_back: Some(Value::Bool(x)),
            },
            // Devices may take a moment or wait for their own start window.
            Some(x) => ApplyOutcome::Ignored {
                detail: format!("device reports on={x}"),
                read_back: Some(Value::Bool(x)),
            },
            None => ApplyOutcome::Applied { read_back: None },
        })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        // SEMP devices fall back to their own timeframe handling when no control arrives.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Device2EM xmlns="http://www.sma.de/communication/schema/SEMP/v1">
  <DeviceInfo>
    <Identification><DeviceId>F-00000001-000000000001-00</DeviceId><DeviceName>Dishwasher</DeviceName>
      <DeviceType>DishWasher</DeviceType><DeviceSerial>1</DeviceSerial><DeviceVendor>Example</DeviceVendor></Identification>
    <Characteristics><MaxPowerConsumption>2000</MaxPowerConsumption></Characteristics>
    <Capabilities><CurrentPower><Method>Measurement</Method></CurrentPower>
      <Interruptions><InterruptionsAllowed>false</InterruptionsAllowed></Interruptions></Capabilities>
  </DeviceInfo>
  <DeviceInfo>
    <Identification><DeviceId>F-00000001-000000000002-00</DeviceId><DeviceName>Heater</DeviceName>
      <DeviceType>Heater</DeviceType></Identification>
    <Characteristics><MaxPowerConsumption>3000</MaxPowerConsumption><MinPowerConsumption>500</MinPowerConsumption></Characteristics>
  </DeviceInfo>
  <DeviceStatus><DeviceId>F-00000001-000000000001-00</DeviceId><EMSignalsAccepted>true</EMSignalsAccepted>
    <Status>Off</Status><PowerConsumption><PowerInfo><AveragePower>3</AveragePower><Timestamp>0</Timestamp>
    <AveragingInterval>60</AveragingInterval></PowerInfo></PowerConsumption></DeviceStatus>
  <DeviceStatus><DeviceId>F-00000001-000000000002-00</DeviceId><EMSignalsAccepted>true</EMSignalsAccepted>
    <Status>On</Status><PowerConsumption><PowerInfo><AveragePower>1500</AveragePower></PowerInfo></PowerConsumption></DeviceStatus>
  <PlanningRequest><Timeframe><DeviceId>F-00000001-000000000001-00</DeviceId><EarliestStart>0</EarliestStart>
    <LatestEnd>21600</LatestEnd><MinRunningTime>7200</MinRunningTime><MaxRunningTime>7200</MaxRunningTime></Timeframe></PlanningRequest>
</Device2EM>"#;

    #[test]
    fn parses_gateway() {
        let d = devices(&parse(DOC).unwrap());
        assert_eq!(d.len(), 2);
        let dw = &d[0];
        assert_eq!(dw.kind(), AssetKind::Appliance);
        assert_eq!(dw.on, Some(false));
        assert_eq!(dw.power, Some(3.0));
        assert_eq!(dw.timeframes, vec![(0.0, 21600.0, 7200.0, 7200.0)]);
        assert!(!dw.modulated());
        let h = &d[1];
        assert_eq!(h.kind(), AssetKind::HeatingRod);
        assert!(h.modulated());
        assert_eq!(h.power, Some(1500.0));
        let c = control(&h.id, true, Some(1200.0));
        let n = parse(&c).unwrap();
        assert_eq!(
            n.text_at(&["DeviceControl", "RecommendedPowerConsumption"]),
            Some("1200")
        );
        assert_eq!(n.text_at(&["DeviceControl", "On"]), Some("true"));
    }
}
