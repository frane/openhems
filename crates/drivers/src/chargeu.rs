//! CHARGEU charging stations (firmware 2015 to 2018) through their web interface; they
//! have no API. Pages are HTML with `<div class=out>LABEL<div class=ins>VALUE</div></div>`
//! in Russian, English or Ukrainian.
//!
//! `/`: charge current (A) and voltage (V). `/setup`: the lifetime counter ("Total
//! transmitted power", kWh). Commands are the forms of the web interface: `POST /setup`
//! with `change=$AMPS <n>` sets the maximum current (6 to 32 A), `POST /pass` with
//! `change1=$AVAIL 0` makes the station available (a plugged-in car starts charging) and
//! `$AVAIL 1` locks it.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChargeuConfig {
    pub host: String,
}

pub struct Chargeu {
    cfg: ChargeuConfig,
    polls: u32,
    total_kwh: Option<f64>,
}

const CURRENT: &[&str] = &[
    "Текущий ток заряда",
    "Current charge current",
    "Поточний зарядний струм",
];
const VOLTAGE: &[&str] = &["Текущее напряжение", "Current voltage", "Поточна напруга"];
const TOTAL: &[&str] = &[
    "Переданная мощность всего",
    "Total transmitted power",
    "Передана потужність всього",
];

fn labelled(html: &str, labels: &[&str]) -> Option<f64> {
    let re = Regex::new(&format!(
        r"(?:{})<div[^>]*>(?:\s*<br>\s*)?([\d.]+)",
        labels
            .iter()
            .map(|l| regex::escape(l))
            .collect::<Vec<_>>()
            .join("|")
    ))
    .ok()?;
    re.captures(html)?.get(1)?.as_str().parse().ok()
}

/// Current (A) and voltage (V) from the main page.
pub fn main_page(html: &str) -> Option<(f64, f64)> {
    Some((labelled(html, CURRENT)?, labelled(html, VOLTAGE)?))
}

/// The lifetime counter (kWh) from the setup page.
pub fn total_kwh(html: &str) -> Option<f64> {
    let re = Regex::new(&format!(
        r"(?:{})[\s\S]*?([\d.]+)\s*(?:кВт|kW)",
        TOTAL
            .iter()
            .map(|l| regex::escape(l))
            .collect::<Vec<_>>()
            .join("|")
    ))
    .ok()?;
    re.captures(html)?.get(1)?.as_str().parse().ok()
}

impl Chargeu {
    pub fn new(cfg: ChargeuConfig) -> Self {
        Self {
            cfg,
            polls: 0,
            total_kwh: None,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.cfg.host.trim().trim_end_matches('/'))
    }

    async fn page(&self, cx: &DriverCx, path: &str) -> Result<String> {
        let r = cx.http.send(Request::get(self.url(path))).await?;
        r.check()?;
        Ok(r.text())
    }

    async fn form(&self, cx: &DriverCx, path: &str, k: &str, v: &str) -> Result<()> {
        let r = cx
            .http
            .send(Request::post(self.url(path)).form(&[(k, v)]))
            .await?;
        r.check()?;
        Ok(())
    }
}

#[async_trait]
impl Driver for Chargeu {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "CHARGEU".into(),
            model: "Charging station (web interface)".into(),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "charger".into(),
                kind: AssetKind::Wallbox,
                capabilities: vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::Active),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let html = self.page(cx, "/").await?;
        let (a, v) =
            main_page(&html).ok_or_else(|| Error::Protocol("no current or voltage on the page".into()))?;
        // The embedded server is slow: the counter page only every tenth poll.
        if self.polls.is_multiple_of(10)
            && let Ok(s) = self.page(cx, "/setup").await
        {
            self.total_kwh = total_kwh(&s).or(self.total_kwh);
        }
        self.polls = self.polls.wrapping_add(1);
        let now = cx.now();
        let mut out = vec![
            ChannelUpdate::new("charger", Channel::Power, Value::Power(Power::watts(a * v)), now),
            ChannelUpdate::new("charger", Channel::Active, Value::Bool(a > 0.1), now),
        ];
        if let Some(k) = self.total_kwh {
            out.push(ChannelUpdate::new(
                "charger",
                Channel::EnergyIn,
                Value::Energy(Energy::wh(k * 1000.0)),
                now,
            ));
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::Switch => {
                let on = value.as_bool().unwrap_or(false);
                self.form(cx, "/pass", "change1", if on { "$AVAIL 0" } else { "$AVAIL 1" })
                    .await?;
            }
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    self.form(cx, "/pass", "change1", "$AVAIL 1").await?;
                } else {
                    let n = a.round().clamp(6.0, 32.0) as u32;
                    self.form(cx, "/setup", "change", &format!("$AMPS {n}")).await?;
                    self.form(cx, "/pass", "change1", "$AVAIL 0").await?;
                }
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.form(cx, "/pass", "change1", "$AVAIL 0").await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_pages() {
        let ru = "<div class=out>Текущий ток заряда<div class=ins>7.50 Ампер</div></div><div class=out>Текущее напряжение<div class=ins>220 Вольт</div></div>";
        assert_eq!(super::main_page(ru), Some((7.5, 220.0)));
        let en = "<div class=out>Current charge current<div class=ins>0.00 Amps</div></div><div class=out>Current voltage<div class=ins>216 Volts</div></div>";
        assert_eq!(super::main_page(en), Some((0.0, 216.0)));
        let setup = "<div class=out>Total transmitted power<br>(updated after session)<div class=ins>1234.5 kW</div></div>";
        assert_eq!(super::total_kwh(setup), Some(1234.5));
        let ru_setup = "Переданная мощность всего<br>(обновление после окончания<br>зарядной сессии)<div class=ins>10829.91 кВт</div></div>";
        assert_eq!(super::total_kwh(ru_setup), Some(10829.91));
    }
}
