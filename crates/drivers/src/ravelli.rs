//! Ravelli pellet stoves with the Smart Wi-Fi (WiNET) module, over its local HTTP page.
//!
//! Requests are `POST http://<host>/ajax/...` with URL-encoded fields (sent with
//! `Content-Type: application/json; charset=utf-8`, as the module's page does).
//! `get-registers` with `key=020&category=2` answers `model` (board code) and `params`, a
//! list of `[register, value]`: 0 / 6 room temperature (per board, see below), 1 water
//! temperature, 2 status, 3 alarm, 49 water set point (81 manual), 50 room set point (41
//! manual), 51 power level. `get-registers` with `key=022&status=1|0` switches the stove;
//! `set-register` with `key=002&memory=1&regId=<r>&value=<v>&result=false` writes a
//! register. Both answer `{"result": true}`.
//!
//! Boards: 1 AIR-TOUCH, 5 KTR-AIR, 6 KTR-HYDRO, 8 KTR-AIR BLDC (room temperature in
//! register 6, whole degrees), 7 AIR-RDS (register 0, half degrees), 11 HYDRO-RDS, 12
//! ECO-RDS, 14 STILO. The stove is only switched on when the off status codes of its
//! board are known and it is not in an alarm status.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::Request;
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, TempRole, Value};
use openhems_units::Temperature;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RavelliConfig {
    pub host: String,
}

/// What is known of one board.
pub struct Board {
    pub name: &'static str,
    /// Status codes that mean off; empty while none was confirmed.
    pub off: &'static [i64],
    pub alarm: &'static [i64],
    /// Room temperature register and divisor.
    pub room: Option<(i64, f64)>,
    /// Water temperature divisor, when the board heats water.
    pub water: Option<f64>,
}

pub fn board(code: i64) -> Option<Board> {
    let b = |name, off, alarm, room, water| Board {
        name,
        off,
        alarm,
        room,
        water,
    };
    Some(match code {
        1 => b("AIR-TOUCH", &[0], &[], Some((6, 1.0)), None),
        5 => b("KTR-AIR", &[0], &[], Some((6, 1.0)), None),
        6 => b("KTR-HYDRO", &[0], &[], Some((6, 1.0)), Some(2.0)),
        7 => b("AIR-RDS", &[0, 6], &[8, 9], Some((0, 2.0)), None),
        8 => b("KTR-AIR BLDC", &[0], &[], Some((6, 1.0)), None),
        11 => b("HYDRO-RDS", &[], &[], Some((0, 2.0)), Some(1.0)),
        12 => b("ECO-RDS", &[], &[], Some((0, 2.0)), None),
        14 => b("STILO", &[], &[], None, None),
        _ => return None,
    })
}

/// The registers of a category answer.
pub fn registers(v: &Json) -> BTreeMap<i64, i64> {
    v.get("params")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let p = p.as_array()?;
            Some((p.first()?.as_i64()?, p.get(1)?.as_i64()?))
        })
        .collect()
}

fn encode(fields: &[(&str, &str)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
        .into_bytes()
}

pub struct Ravelli {
    cfg: RavelliConfig,
    model: Option<i64>,
    regs: BTreeMap<i64, i64>,
}

impl Ravelli {
    pub fn new(cfg: RavelliConfig) -> Self {
        Self {
            cfg,
            model: None,
            regs: BTreeMap::new(),
        }
    }

    async fn post(&self, cx: &DriverCx, path: &str, fields: &[(&str, &str)]) -> Result<Json> {
        let host = self.cfg.host.trim();
        let host = host.split_once("://").map_or(host, |(_, h)| h);
        let host = host.split('/').next().unwrap_or(host);
        let mut req = Request::post(format!("http://{host}/ajax/{path}"))
            .header("Content-Type", "application/json; charset=utf-8")
            .no_redirect();
        req.body = Some(encode(fields));
        let r = cx.http.send(req).await?;
        r.check()?;
        let v: Json = r.json()?;
        if v.get("result") == Some(&Json::Bool(false)) {
            return Err(Error::Device(format!("the stove refused {path}")));
        }
        Ok(v)
    }

    async fn command(&self, cx: &DriverCx, path: &str, fields: &[(&str, &str)]) -> Result<()> {
        let v = self.post(cx, path, fields).await?;
        if v.get("result") != Some(&Json::Bool(true)) {
            return Err(Error::Device(format!("the stove did not confirm {path}")));
        }
        Ok(())
    }

    async fn read(&mut self, cx: &DriverCx) -> Result<()> {
        let v = self
            .post(cx, "get-registers", &[("key", "020"), ("category", "2")])
            .await?;
        let regs = registers(&v);
        if !regs.contains_key(&2) {
            return Err(Error::Protocol("Ravelli: no status register".into()));
        }
        self.model = v.get("model").and_then(Json::as_i64);
        self.regs = regs;
        Ok(())
    }

    fn on(&self) -> Option<bool> {
        let status = *self.regs.get(&2)?;
        let b = board(self.model?)?;
        Some(!b.off.contains(&status) && !b.alarm.contains(&status))
    }
}

#[async_trait]
impl Driver for Ravelli {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "Ravelli".into(),
            model: self
                .model
                .and_then(board)
                .map_or("Smart Wi-Fi stove".into(), |b| b.name.into()),
            serial: None,
            firmware: None,
            assets: vec![AssetDescription {
                key: "stove".into(),
                kind: AssetKind::HeatPump,
                capabilities: vec![
                    Capability::Reads(Channel::Active),
                    Capability::Reads(Channel::Temperature(TempRole::Room)),
                    Capability::Reads(Channel::Temperature(TempRole::Flow)),
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Room)),
                    Capability::Accepts(Control::TemperatureSetpoint(TempRole::Flow)),
                ],
            }],
        }
    }

    fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.read(cx).await
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        self.read(cx).await?;
        let now = cx.now();
        let mut out = Vec::new();
        if let Some(on) = self.on() {
            out.push(ChannelUpdate::new("stove", Channel::Active, Value::Bool(on), now));
        }
        let b = self.model.and_then(board);
        let room = b.as_ref().and_then(|b| b.room).and_then(|(r, d)| {
            let raw = *self.regs.get(&r)?;
            (raw != 0).then(|| raw as f64 / d)
        });
        let water = b.as_ref().and_then(|b| b.water).and_then(|d| {
            let raw = *self.regs.get(&1)?;
            (raw != 0).then(|| raw as f64 / d)
        });
        for (t, role) in [(room, TempRole::Room), (water, TempRole::Flow)] {
            if let Some(t) = t {
                out.push(ChannelUpdate::new(
                    "stove",
                    Channel::Temperature(role),
                    Value::Temperature(Temperature::celsius(t)),
                    now,
                ));
            }
        }
        Ok(out)
    }

    async fn apply(&mut self, cx: &DriverCx, _a: &str, c: Control, v: &Value) -> Result<ApplyOutcome> {
        if self.model.is_none() {
            self.read(cx).await?;
        }
        let b = self
            .model
            .and_then(board)
            .ok_or_else(|| Error::Unsupported("unknown stove board".into()))?;
        let degrees = || {
            v.as_temperature()
                .map(|t| t.c())
                .or_else(|| v.as_f64())
                .ok_or_else(|| Error::Unsupported(format!("value {v}")))
        };
        match c {
            Control::Switch => {
                let on = v.as_bool().unwrap_or(false);
                if on {
                    self.read(cx).await?;
                    let status = self.regs.get(&2).copied().unwrap_or(-1);
                    if b.off.is_empty() || b.alarm.contains(&status) {
                        return Err(Error::Device(format!(
                            "{} is not switched on (status {status})",
                            b.name
                        )));
                    }
                }
                self.command(
                    cx,
                    "get-registers",
                    &[("key", "022"), ("status", if on { "1" } else { "0" })],
                )
                .await?;
            }
            Control::TemperatureSetpoint(TempRole::Room) => {
                let t = (degrees()?.round() as i64).clamp(5, 40).to_string();
                self.set(cx, "50", &t).await?;
            }
            Control::TemperatureSetpoint(TempRole::Flow) if b.water.is_some() => {
                let t = (degrees()?.round() as i64).clamp(30, 80).to_string();
                self.set(cx, "49", &t).await?;
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, _cx: &DriverCx) -> Result<()> {
        Ok(())
    }
}

impl Ravelli {
    async fn set(&self, cx: &DriverCx, reg: &str, value: &str) -> Result<()> {
        self.command(
            cx,
            "set-register",
            &[
                ("key", "002"),
                ("memory", "1"),
                ("regId", reg),
                ("value", value),
                ("result", "false"),
            ],
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_registers() {
        let v = json!({"model": 7, "params": [[0, 43], [1, 0], [2, 4], [50, 21]]});
        let r = registers(&v);
        assert_eq!(r.get(&0), Some(&43));
        assert_eq!(r.get(&2), Some(&4));
        let b = board(7).unwrap();
        assert_eq!(b.room, Some((0, 2.0)));
        assert!(b.off.contains(&6));
        assert!(board(14).unwrap().off.is_empty());
    }
}
