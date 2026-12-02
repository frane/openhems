//! DEFA Power chargers through DEFA's cloud (CloudCharge, `prod.cloudcharge.se`). Sign-in
//! with the phone number of the DEFA Power app: `POST /prelogin` sends a code by SMS,
//! `POST /login` with that code returns the user id and a token, sent as `x-user` and
//! `x-authorization` on every request. openHEMS keeps them as `user_id:token`.
//!
//! `GET /chargers/private` lists the household's chargers (`data.id`); `POST
//! /chargepoints/get` returns the connectors by alias (`aliasMap`, each with `id`).
//! `GET /connector/<id>/operationaldata` has `powerConsumption` (kW), `meterValue` (kWh)
//! and the OCPP state (`ocpp.status`, `ocpp.chargingState`). `POST /charging/start` and
//! `/charging/stop` take the alias, `POST /connector/<id>/maxcurrent?current=<A>` sets
//! the current.

use async_trait::async_trait;
use openhems_driver::{AssetDescription, ChannelUpdate, DeviceDescription, Driver, DriverCx, Error, Result};
use openhems_http::{Client, Http, Request};
use openhems_model::{ApplyOutcome, AssetKind, Capability, Channel, Control, Value};
use openhems_units::{Energy, Power};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

pub const API: &str = "https://prod.cloudcharge.se/services/user";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DefaConfig {
    pub phone: String,
    /// `user_id:token` from the SMS sign-in.
    pub credentials: String,
}

pub struct Defa {
    cfg: DefaConfig,
    /// Connector id and alias.
    connector: Option<(String, String)>,
    charging: bool,
}

/// Sends the sign-in code by SMS.
pub async fn send_code(phone: &str) -> std::result::Result<(), String> {
    let r = Client::new()
        .send(Request::post(format!("{API}/prelogin")).json(&json!({"phoneNr": phone})))
        .await
        .map_err(|e| e.to_string())?;
    if r.status >= 300 {
        return Err(format!("DEFA: the code could not be sent ({})", r.status));
    }
    Ok(())
}

/// Signs in with the SMS code; returns `user_id:token`.
pub async fn sign_in(phone: &str, code: &str) -> std::result::Result<String, String> {
    let r = Client::new()
        .send(Request::post(format!("{API}/login")).json(&json!({"phoneNr": phone, "password": code.trim()})))
        .await
        .map_err(|e| e.to_string())?;
    if r.status >= 300 {
        return Err("DEFA: the code was not accepted".into());
    }
    let v: Json = r.json().map_err(|e| e.to_string())?;
    let id = match &v["id"] {
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        _ => return Err("DEFA: no user in the answer".into()),
    };
    let t = v["token"].as_str().ok_or("DEFA: no token in the answer")?;
    Ok(format!("{id}:{t}"))
}

/// Channel updates from operational data.
pub fn updates(d: &Json, now: jiff::Timestamp) -> Vec<ChannelUpdate> {
    let mut out = Vec::new();
    let mut push = |c: Channel, v: Value| out.push(ChannelUpdate::new("charger", c, v, now));
    if let Some(kw) = d.get("powerConsumption").and_then(Json::as_f64) {
        push(Channel::Power, Value::Power(Power::watts(kw * 1000.0)));
    }
    if let Some(kwh) = d.get("meterValue").and_then(Json::as_f64) {
        push(Channel::EnergyIn, Value::Energy(Energy::wh(kwh * 1000.0)));
    }
    let status = d.pointer("/ocpp/status").and_then(Json::as_str).unwrap_or("");
    let state = d
        .pointer("/ocpp/chargingState")
        .and_then(Json::as_str)
        .unwrap_or("");
    if !status.is_empty() {
        push(
            Channel::VehicleConnected,
            Value::Bool(matches!(
                status,
                "Preparing" | "Charging" | "SuspendedEV" | "SuspendedEVSE" | "Finishing"
            )),
        );
    }
    push(
        Channel::Active,
        Value::Bool(state == "Charging" || status == "Charging"),
    );
    out
}

impl Defa {
    pub fn new(cfg: DefaConfig) -> Self {
        Self {
            cfg,
            connector: None,
            charging: false,
        }
    }

    fn auth(&self, r: Request) -> Result<Request> {
        let (u, t) = self
            .cfg
            .credentials
            .split_once(':')
            .ok_or_else(|| Error::Config("DEFA: sign in with the SMS code first".into()))?;
        Ok(r.header("x-user", u).header("x-authorization", t))
    }

    async fn call(&self, cx: &DriverCx, r: Request) -> Result<openhems_http::Response> {
        let r = cx.http.send(self.auth(r)?).await?;
        if r.status == 401 {
            return Err(Error::Device(
                "DEFA: the sign-in has expired, sign in again with an SMS code".into(),
            ));
        }
        r.check()?;
        Ok(r)
    }

    async fn connector(&mut self, cx: &DriverCx) -> Result<(String, String)> {
        if let Some(c) = &self.connector {
            return Ok(c.clone());
        }
        let list: Json = self
            .call(cx, Request::get(format!("{API}/chargers/private")))
            .await?
            .json()?;
        let cp = list
            .pointer("/0/data/id")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("no charger in the DEFA account".into()))?
            .to_owned();
        let p: Json = self
            .call(
                cx,
                Request::post(format!("{API}/chargepoints/get")).json(&json!({"token": cp})),
            )
            .await?
            .json()?;
        let (alias, c) = p
            .get("aliasMap")
            .and_then(Json::as_object)
            .and_then(|m| m.iter().next())
            .ok_or_else(|| Error::Protocol("no connector at the charger".into()))?;
        let id = c
            .get("id")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Protocol("connector without id".into()))?;
        let out = (id.to_owned(), alias.clone());
        self.connector = Some(out.clone());
        Ok(out)
    }

    async fn switch(&mut self, cx: &DriverCx, on: bool) -> Result<()> {
        if on == self.charging {
            return Ok(());
        }
        let (_, alias) = self.connector(cx).await?;
        let what = if on { "start" } else { "stop" };
        self.call(
            cx,
            Request::post(format!("{API}/charging/{what}")).json(&json!({"alias": alias})),
        )
        .await?;
        self.charging = on;
        Ok(())
    }
}

#[async_trait]
impl Driver for Defa {
    fn describe(&self) -> DeviceDescription {
        DeviceDescription {
            vendor: "DEFA".into(),
            model: "Power (DEFA cloud)".into(),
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
                    Capability::Accepts(Control::Switch),
                    Capability::Accepts(Control::CurrentLimit),
                ],
            }],
        }
    }

    async fn connect(&mut self, cx: &DriverCx) -> Result<()> {
        self.connector(cx).await.map(|_| ())
    }

    async fn poll(&mut self, cx: &DriverCx) -> Result<Vec<ChannelUpdate>> {
        let (id, _) = self.connector(cx).await?;
        let d: Json = self
            .call(cx, Request::get(format!("{API}/connector/{id}/operationaldata")))
            .await?
            .json()?;
        let u = updates(&d, cx.now());
        self.charging = u
            .iter()
            .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true));
        Ok(u)
    }

    async fn apply(
        &mut self,
        cx: &DriverCx,
        _asset: &str,
        control: Control,
        value: &Value,
    ) -> Result<ApplyOutcome> {
        match control {
            Control::Switch => self.switch(cx, value.as_bool().unwrap_or(false)).await?,
            Control::CurrentLimit => {
                let a = value.as_current().map_or(0.0, |c| c.a());
                if a < 6.0 {
                    self.switch(cx, false).await?;
                } else {
                    let (id, _) = self.connector(cx).await?;
                    let n = a.round() as u32;
                    self.call(
                        cx,
                        Request::post(format!("{API}/connector/{id}/maxcurrent?current={n}")),
                    )
                    .await?;
                    self.switch(cx, true).await?;
                }
            }
            c => return Err(Error::Unsupported(format!("{c}"))),
        }
        Ok(ApplyOutcome::Applied { read_back: None })
    }

    async fn release(&mut self, cx: &DriverCx) -> Result<()> {
        self.switch(cx, true).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_operational_data() {
        let d = json!({"powerConsumption": 7.4, "meterValue": 1234.5, "ocpp": {"status": "Charging", "chargingState": "Charging"}});
        let u = updates(&d, jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(u[0].value, Value::Power(Power::watts(7400.0)));
        assert_eq!(u[1].value, Value::Energy(Energy::wh(1_234_500.0)));
        assert!(
            u.iter()
                .any(|x| x.channel == Channel::Active && x.value == Value::Bool(true))
        );
    }
}
