//! Jaguar and Land Rover through the InControl cloud.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const IF9: &str = "https://if9.prod-row.jlrmotor.com/if9/jlr";
const IFOP: &str = "https://ifop.prod-row.jlrmotor.com/ifop/jlr";
const IFAS: &str = "https://ifas.prod-row.jlrmotor.com/ifas/jlr";

#[derive(Default)]
pub struct Jlr {
    user_id: Option<String>,
    vin: Option<String>,
}

fn headers(device: &str, r: Request) -> Request {
    r.header("X-Device-Id", device.to_owned())
        .header("x-App-Id", "ICR_JAGUAR")
        .header("x-App-Secret", "018dd168-6271-707f-9fd4-aed2bf76905e")
}

/// The value of a key in a `[{key, value}]` list.
fn kv<'a>(list: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    list.as_array()?
        .iter()
        .find(|e| at(e, "key").as_str() == Some(key))
        .map(|e| at(e, "value"))
}

impl Jlr {
    fn device(cx: &mut Cx<'_>) -> String {
        if let Some(d) = cx.state.str("device_id") {
            return d.to_owned();
        }
        let d = web::random_string(32);
        cx.state.set("device_id", d.clone());
        cx.state.save();
        d
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let dev = Self::device(cx);
        let body = match cx.state.str("refresh_token") {
            Some(r) => serde_json::json!({"grant_type": "refresh_token", "refresh_token": r}),
            None => {
                serde_json::json!({"grant_type": "password", "username": cx.cfg.user, "password": cx.cfg.password})
            }
        };
        let r = cx
            .json(
                headers(
                    &dev,
                    Request::post(format!("{IFAS}/tokens")).basic("as", "aspass"),
                )
                .json(&body),
            )
            .await;
        let v = match r {
            Ok(v) => v,
            Err(e) if cx.state.str("refresh_token").is_some() => {
                cx.state.remove("refresh_token");
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        let t = cx.state.store_tokens(&v, cx.now)?;
        // A new device is registered once per token.
        let user = cx.cfg.user.clone();
        let reg = headers(
            &dev,
            Request::post(format!("{IFOP}/users/{}/clients", urlencode(&user))),
        )
        .bearer(&t)
        .header("x-telematicsprogramtype", "jlrpy")
        .json(&serde_json::json!({
            "access_token": t,
            "authorization_token": v["authorization_token"],
            "expires_in": "86400",
            "deviceID": dev,
        }));
        let _ = cx.session.send(reg).await;
        Ok(t)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, url: String, accept: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        let dev = Self::device(cx);
        let r = cx
            .json(
                headers(&dev, Request::get(url))
                    .bearer(&t)
                    .header("x-telematicsprogramtype", "jlrpy")
                    .header("Accept", accept.to_owned()),
            )
            .await;
        if r.is_err() {
            cx.state.remove("access_token");
        }
        r
    }
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let ev = at(v, "vehicleStatus/evStatus");
    let cs = kv(ev, "EV_CHARGING_STATUS")
        .and_then(|x| x.as_str())
        .map(str::to_owned);
    let (plugged, charging) = match cs.as_deref() {
        Some("NOTCONNECTED") => (Some(false), Some(false)),
        Some("INITIALIZATION" | "PAUSED") => (Some(true), Some(false)),
        Some("CHARGING") => (Some(true), Some(true)),
        _ => (None, None),
    };
    VehicleStatus {
        soc: kv(ev, "EV_STATE_OF_CHARGE").and_then(num),
        range_km: kv(ev, "EV_RANGE_ON_BATTERY_KM").and_then(num),
        plugged,
        charging,
        status: cs,
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Jlr {
    fn vendor(&self) -> String {
        "Jaguar Land Rover".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.user_id.is_none() {
            let u = urlencode(&cx.cfg.user);
            let v = self
                .get(
                    cx,
                    format!("{IF9}/users?loginName={u}"),
                    "application/vnd.wirelesscar.ngtp.if9.User-v3+json",
                )
                .await?;
            self.user_id = at(&v, "userId").as_str().map(str::to_owned);
        }
        let uid = self
            .user_id
            .clone()
            .ok_or_else(|| Error::Device("user not found".into()))?;
        if self.vin.is_none() {
            let v = self
                .get(
                    cx,
                    format!("{IF9}/users/{uid}/vehicles?primaryOnly=true"),
                    "application/json",
                )
                .await?;
            let vins: Vec<String> = at(&v, "vehicles")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| at(c, "vin").as_str().map(str::to_owned))
                .collect();
            self.vin = Some(if cx.cfg.vin.is_empty() {
                vins.first()
                    .cloned()
                    .ok_or_else(|| Error::Config("no vehicle in the account".into()))?
            } else {
                cx.cfg.vin.clone()
            });
        }
        let vin = self.vin.clone().unwrap_or_default();
        let v = self
            .get(
                cx,
                format!("{IF9}/vehicles/{vin}/status?includeInactive=true"),
                "application/vnd.ngtp.org.if9.healthstatus-v3+json",
            )
            .await?;
        let mut s = parse(&v);
        if cx.cfg.home.is_some()
            && let Ok(p) = self
                .get(cx, format!("{IF9}/vehicles/{vin}/position"), "application/json")
                .await
        {
            s.position = num(at(&p, "position/latitude")).zip(num(at(&p, "position/longitude")));
        }
        Ok(s)
    }
}
