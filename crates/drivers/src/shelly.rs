//! Shelly devices over their local HTTP API: Gen2+/Gen3/Gen4 RPC (switches, Pro 3EM and EM
//! meters) and Gen1 REST (relays, plugs, EM).
//!
//! Quirks:
//! - Gen1 `total` energy is in watt-minutes; Gen2+ reports watt-hours.
//! - Pro 3EM reports grid power positive for import when the clamps face the house.

use async_trait::async_trait;
use openhems_driver::{
    AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result, outcome,
};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Phase, Value};
use openhems_units::{Current, Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Gen2+ switch channel(s) (Plus 1PM, Pro 2PM, Plug S Gen3 …).
    Switch,
    /// Gen2+ three-phase meter (Pro 3EM).
    ThreePhaseMeter,
    /// Gen1 relay or plug.
    Gen1Relay,
    /// Gen1 energy meter (Shelly EM, 3EM).
    Gen1Meter,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShellyConfig {
    pub host: String,
    pub kind: Kind,
    /// Switch channel ids (default 0).
    #[serde(default)]
    pub channels: Vec<u8>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// Flip the meter sign (clamps mounted the other way round).
    #[serde(default)]
    pub invert: bool,
}

pub struct Shelly {
    cfg: ShellyConfig,
    base: String,
}

impl Shelly {
    pub fn new(cfg: ShellyConfig) -> Self {
        let base = if cfg.host.starts_with("http") {
            cfg.host.trim_end_matches('/').to_owned()
        } else {
            format!("http://{}", cfg.host)
        };
        Self { cfg, base }
    }

    fn channels(&self) -> Vec<u8> {
        if self.cfg.channels.is_empty() {
            vec![0]
        } else {
            self.cfg.channels.clone()
        }
    }

    fn key(&self, ch: u8) -> String {
        if self.channels().len() == 1 {
            "switch".into()
        } else {
            format!("switch{ch}")
        }
    }

    async fn get(&self, cx: &DriverCx, path: &str) -> Result<Json> {
        let mut r = Request::get(format!("{}{path}", self.base));
        if let (Some(u), Some(p)) = (&self.cfg.username, &self.cfg.password) {
            r = r.basic(u, p);
        }
        Ok(cx.http.send(r).await?.json()?)
    }
}

fn f(v: &Json, p: &str) -> Option<f64> {
    v.pointer(p).and_then(Json::as_f64)
}

pub fn switch_updates(key: &str, v: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    if let Some(p) = f(v, "/apower") {
        out.push(ChannelUpdate::new(
            key,
            Channel::Power,
            Value::Power(Power::watts(p)),
            now,
        ));
    }
    if let Some(e) = f(v, "/aenergy/total") {
        out.push(ChannelUpdate::new(
            key,
            Channel::EnergyIn,
            Value::Energy(Energy::wh(e)),
            now,
        ));
    }
    if let Some(o) = v.get("output").and_then(Json::as_bool) {
        out.push(ChannelUpdate::new(key, Channel::SwitchState, Value::Bool(o), now));
    }
    if let Some(t) = f(v, "/temperature/tC") {
        out.push(ChannelUpdate::new(
            key,
            Channel::Temperature(openhems_model::TempRole::Device),
            Value::Number(t),
            now,
        ));
    }
    out
}

pub fn em_updates(
    status: &Json,
    data: Option<&Json>,
    invert: bool,
    now: jiff::Timestamp,
) -> Vec<ChannelUpdate> {
    let s = if invert { -1.0 } else { 1.0 };
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("meter", c, v, now));
    if let Some(p) = f(status, "/total_act_power") {
        push(Channel::Power, Value::Power(Power::watts(s * p)));
    }
    for (p, x) in Phase::ALL.iter().zip(["a", "b", "c"]) {
        if let Some(w) = f(status, &format!("/{x}_act_power")) {
            push(Channel::PhasePower(*p), Value::Power(Power::watts(s * w)));
        }
        if let Some(a) = f(status, &format!("/{x}_current")) {
            push(Channel::PhaseCurrent(*p), Value::Current(Current::amps(a)));
        }
        if let Some(v) = f(status, &format!("/{x}_voltage")) {
            push(Channel::PhaseVoltage(*p), Value::Number(v));
        }
    }
    if let Some(d) = data {
        let (imp, exp) = (f(d, "/total_act"), f(d, "/total_act_ret"));
        let (imp, exp) = if invert { (exp, imp) } else { (imp, exp) };
        if let Some(e) = imp {
            push(Channel::EnergyIn, Value::Energy(Energy::wh(e)));
        }
        if let Some(e) = exp {
            push(Channel::EnergyOut, Value::Energy(Energy::wh(e)));
        }
    }
    out
}

#[async_trait]
impl Driver for Shelly {
    fn describe(&self) -> DeviceDescription {
        let assets = match self.cfg.kind {
            Kind::Switch | Kind::Gen1Relay => self
                .channels()
                .into_iter()
                .map(|c| AssetDescription {
                    key: self.key(c),
                    kind: AssetKind::Load,
                    capabilities: vec![
                        Capability::Reads(Channel::Power),
                        Capability::Reads(Channel::EnergyIn),
                        Capability::Reads(Channel::SwitchState),
                        Capability::Accepts(Control::Switch),
                    ],
                })
                .collect(),
            Kind::ThreePhaseMeter | Kind::Gen1Meter => {
                let mut caps = vec![
                    Capability::Reads(Channel::Power),
                    Capability::Reads(Channel::EnergyIn),
                    Capability::Reads(Channel::EnergyOut),
                ];
                for p in Phase::ALL {
                    caps.push(Capability::Reads(Channel::PhasePower(p)));
                    caps.push(Capability::Reads(Channel::PhaseCurrent(p)));
                    caps.push(Capability::Reads(Channel::PhaseVoltage(p)));
                }
                vec![AssetDescription {
                    key: "meter".into(),
                    kind: AssetKind::Meter,
                    capabilities: caps,
                }]
            }
        };
        DeviceDescription {
            vendor: "Shelly".into(),
            model: format!("{:?}", self.cfg.kind),
            serial: None,
            firmware: None,
            assets,
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        let path = match self.cfg.kind {
            Kind::Switch | Kind::ThreePhaseMeter => "/rpc/Shelly.GetDeviceInfo",
            _ => "/shelly",
        };
        self.get(cx, path).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let now = cx.now();
        let mut out = Vec::new();
        match self.cfg.kind {
            Kind::Switch => {
                for c in self.channels() {
                    let v = self.get(cx, &format!("/rpc/Switch.GetStatus?id={c}")).await?;
                    out.extend(switch_updates(&self.key(c), &v, now));
                }
            }
            Kind::ThreePhaseMeter => {
                let s = self.get(cx, "/rpc/EM.GetStatus?id=0").await?;
                let d = self.get(cx, "/rpc/EMData.GetStatus?id=0").await.ok();
                out.extend(em_updates(&s, d.as_ref(), self.cfg.invert, now));
            }
            Kind::Gen1Relay => {
                for c in self.channels() {
                    let m = self.get(cx, &format!("/meter/{c}")).await?;
                    let r = self.get(cx, &format!("/relay/{c}")).await?;
                    let key = self.key(c);
                    if let Some(p) = f(&m, "/power") {
                        out.push(ChannelUpdate::new(
                            &key,
                            Channel::Power,
                            Value::Power(Power::watts(p)),
                            now,
                        ));
                    }
                    if let Some(t) = f(&m, "/total") {
                        out.push(ChannelUpdate::new(
                            &key,
                            Channel::EnergyIn,
                            Value::Energy(Energy::wh(t / 60.0)),
                            now,
                        ));
                    }
                    if let Some(o) = r.get("ison").and_then(Json::as_bool) {
                        out.push(ChannelUpdate::new(
                            &key,
                            Channel::SwitchState,
                            Value::Bool(o),
                            now,
                        ));
                    }
                }
            }
            Kind::Gen1Meter => {
                let s = self.get(cx, "/status").await?;
                let sign = if self.cfg.invert { -1.0 } else { 1.0 };
                if let Some(em) = s.get("emeters").and_then(Json::as_array) {
                    let mut total = 0.0;
                    let (mut imp, mut exp) = (0.0, 0.0);
                    for (i, m) in em.iter().enumerate() {
                        let p = f(m, "/power").unwrap_or(0.0) * sign;
                        total += p;
                        imp += f(m, "/total").unwrap_or(0.0);
                        exp += f(m, "/total_returned").unwrap_or(0.0);
                        if let Some(ph) = Phase::ALL.get(i) {
                            out.push(ChannelUpdate::new(
                                "meter",
                                Channel::PhasePower(*ph),
                                Value::Power(Power::watts(p)),
                                now,
                            ));
                            if let Some(a) = f(m, "/current") {
                                out.push(ChannelUpdate::new(
                                    "meter",
                                    Channel::PhaseCurrent(*ph),
                                    Value::Current(Current::amps(a)),
                                    now,
                                ));
                            }
                        }
                    }
                    let (imp, exp) = if self.cfg.invert { (exp, imp) } else { (imp, exp) };
                    out.push(ChannelUpdate::new(
                        "meter",
                        Channel::Power,
                        Value::Power(Power::watts(total)),
                        now,
                    ));
                    out.push(ChannelUpdate::new(
                        "meter",
                        Channel::EnergyIn,
                        Value::Energy(Energy::wh(imp)),
                        now,
                    ));
                    out.push(ChannelUpdate::new(
                        "meter",
                        Channel::EnergyOut,
                        Value::Energy(Energy::wh(exp)),
                        now,
                    ));
                }
            }
        }
        Ok(out)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        if control != Control::Switch {
            return Err(Error::Unsupported(format!("{control}")));
        }
        let ch = self
            .channels()
            .into_iter()
            .find(|c| self.key(*c) == asset)
            .ok_or_else(|| Error::Unsupported(asset.into()))?;
        let on = value.as_bool().unwrap_or(false);
        let rb = match self.cfg.kind {
            Kind::Switch => {
                self.get(cx, &format!("/rpc/Switch.Set?id={ch}&on={on}")).await?;
                self.get(cx, &format!("/rpc/Switch.GetStatus?id={ch}"))
                    .await?
                    .get("output")
                    .and_then(Json::as_bool)
            }
            Kind::Gen1Relay => self
                .get(cx, &format!("/relay/{ch}?turn={}", if on { "on" } else { "off" }))
                .await?
                .get("ison")
                .and_then(Json::as_bool),
            _ => return Err(Error::Unsupported("meter has no switch".into())),
        };
        Ok(outcome(&Value::Bool(on), rb.map(Value::Bool), 0.0))
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        // Relays keep their state; the controller decides what release means per asset.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_em() {
        let s: Json = serde_json::from_str(
            r#"{"id":0,"a_current":4.1,"a_voltage":230.1,"a_act_power":900.0,"b_current":0.5,"b_voltage":231.0,"b_act_power":-100.0,
            "c_current":1.0,"c_voltage":229.0,"c_act_power":200.0,"total_act_power":1000.0}"#,
        )
        .unwrap();
        let d: Json = serde_json::from_str(r#"{"id":0,"total_act":12345.6,"total_act_ret":789.0}"#).unwrap();
        let u = em_updates(&s, Some(&d), false, "2026-11-30T10:00:00Z".parse().unwrap());
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Power && x.value == Value::Power(Power::watts(1000.0)))
        );
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::EnergyOut && x.value == Value::Energy(Energy::wh(789.0)))
        );
        let inv = em_updates(&s, Some(&d), true, "2026-11-30T10:00:00Z".parse().unwrap());
        assert!(
            inv.iter()
                .any(|x| x.channel == Channel::EnergyIn && x.value == Value::Energy(Energy::wh(789.0)))
        );
    }
}
