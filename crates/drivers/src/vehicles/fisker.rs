//! Fisker Ocean through the Ocean Pulse aftermarket device and its cloud
//! (`https://www.oceanlinkpulse.com`); the manufacturer's own cloud is switched off.
//!
//! The Pulse dashboard creates a pairing code ("Pair a phone"); `GET /api/pairing/<code>`
//! answers `deviceId`, `carDeviceId` (absent on older firmware: the device id),
//! `apiBaseUrl`, `accessToken` and `refreshToken`. Requests carry the access token (a JWT)
//! as bearer token; `POST <base>/api/devices/<car>/tokens/refresh` with
//! `{refresh_token}` answers a new pair (refresh tokens work once).
//! `GET <base>/api/devices/<car>/status` answers `status` with `SOC` (%), `RANGE` (km),
//! `INSTANT_POWER_KW` (positive while charging), `CHARGING` (0 disconnected, 1 AC
//! charging, 2 DC charging, 3 connected) and `LOCATION` (`lat`, `lon`). The device takes no
//! charging commands.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, at, num, web};

const BASE: &str = "https://www.oceanlinkpulse.com";

pub fn parse(v: &serde_json::Value) -> VehicleStatus {
    let s = at(v, "status");
    let charging = num(at(s, "CHARGING"));
    let lat = num(at(s, "LOCATION/lat"));
    let lon = num(at(s, "LOCATION/lon"));
    VehicleStatus {
        soc: num(at(s, "SOC")),
        range_km: num(at(s, "RANGE")),
        plugged: charging.map(|c| c != 0.0),
        charging: charging.map(|c| c == 1.0 || c == 2.0),
        position: lat.zip(lon),
        ..Default::default()
    }
}

#[derive(Default)]
pub struct Fisker;

impl Fisker {
    fn base(cx: &Cx<'_>) -> String {
        cx.state
            .str("api_base_url")
            .unwrap_or(BASE)
            .trim_end_matches('/')
            .to_owned()
    }

    fn car(cx: &Cx<'_>) -> Result<String> {
        cx.state
            .str("car_device_id")
            .map(str::to_owned)
            .ok_or_else(|| Error::Config("pair the device first".into()))
    }

    async fn pair(&self, cx: &mut Cx<'_>) -> Result<()> {
        let code = cx.cfg.token.trim().to_owned();
        if code.is_empty() {
            return Err(Error::Config(
                "enter a pairing code from the Pulse dashboard (Pair a phone)".into(),
            ));
        }
        let r = cx
            .session
            .send(Request::get(format!("{BASE}/api/pairing/{code}")))
            .await?;
        if r.status == 404 || r.status == 410 {
            return Err(Error::Config("pairing code invalid or expired".into()));
        }
        r.check()?;
        let v: serde_json::Value = r.json()?;
        let device = v["deviceId"]
            .as_str()
            .ok_or_else(|| Error::Protocol("pairing answer without deviceId".into()))?
            .to_owned();
        cx.state.set(
            "car_device_id",
            v["carDeviceId"].as_str().unwrap_or(&device).to_owned(),
        );
        cx.state.set(
            "api_base_url",
            v["apiBaseUrl"].as_str().unwrap_or(BASE).to_owned(),
        );
        for (from, to) in [("accessToken", "access_token"), ("refreshToken", "refresh_token")] {
            let t = v[from]
                .as_str()
                .ok_or_else(|| Error::Protocol(format!("pairing answer without {from}")))?;
            cx.state.set(to, t);
        }
        cx.state.set("paired_code", code);
        cx.state.save();
        Ok(())
    }

    async fn token(&self, cx: &mut Cx<'_>) -> Result<String> {
        if cx.state.str("paired_code") != Some(cx.cfg.token.trim()) {
            self.pair(cx).await?;
        }
        let t = cx.state.str("access_token").unwrap_or_default().to_owned();
        let exp = web::jwt_claims(&t).and_then(|c| c["exp"].as_i64()).unwrap_or(0);
        if exp > cx.now + 60 {
            return Ok(t);
        }
        let refresh = cx.state.str("refresh_token").unwrap_or_default().to_owned();
        let url = format!("{}/api/devices/{}/tokens/refresh", Self::base(cx), Self::car(cx)?);
        let r = cx
            .session
            .send(Request::post(url).json(&serde_json::json!({ "refresh_token": refresh })))
            .await?;
        if r.status == 401 || r.status == 403 {
            return Err(Error::Config(
                "the pairing was revoked; enter a new pairing code".into(),
            ));
        }
        r.check()?;
        let v: serde_json::Value = r.json()?;
        let access = v["access_token"]
            .as_str()
            .ok_or_else(|| Error::Protocol("no access token".into()))?
            .to_owned();
        cx.state.set("access_token", access.clone());
        if let Some(rt) = v["refresh_token"].as_str() {
            cx.state.set("refresh_token", rt);
        }
        cx.state.save();
        Ok(access)
    }
}

#[async_trait]
impl CloudVehicle for Fisker {
    fn vendor(&self) -> String {
        "Fisker".into()
    }

    fn controls(&self) -> Vec<Control> {
        Vec::new()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        let url = format!("{}/api/devices/{}/status", Self::base(cx), Self::car(cx)?);
        let v = cx.json(Request::get(url).bearer(&t)).await?;
        Ok(parse(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status() {
        let v = serde_json::json!({"status": {"SOC": 81, "RANGE": 402.5, "CHARGING": 1,
            "INSTANT_POWER_KW": 10.8, "LOCATION": {"lat": 55.6, "lon": 12.5}}});
        let s = parse(&v);
        assert_eq!(s.soc, Some(81.0));
        assert_eq!(s.range_km, Some(402.5));
        assert_eq!(s.plugged, Some(true));
        assert_eq!(s.charging, Some(true));
        assert_eq!(s.position, Some((55.6, 12.5)));
    }
}
