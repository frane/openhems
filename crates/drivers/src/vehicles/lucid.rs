//! Lucid vehicles through the Lucid app's gRPC service (package `mobilegateway.protos`).
//!
//! Regions: `mobile.deneb.prod.infotainment.pdx.atieva.com` (US),
//! `mobile.do.prod.eu.lcid.io` (EU), `mobile.ksag.prod.do.lucidcars.io` (SA),
//! `mobile.ksap.prod.do.lucidcars.io` (ME). `LoginSession/Login` takes `username` 1,
//! `password` 2, notification channel 3, OS 4, notification token 5, `locale` 6,
//! `device_id` 7, `client_name` 8 and answers the session (2: `id_token` 1, expiry as Unix
//! time 2, `refresh_token` 3) and the vehicles (4: `vehicle_id` 1, `config` 3 with `vin`
//! 1, `state` 4). `LoginSession/GetNewJWTToken` renews with the refresh token.
//! `VehicleStateService/GetVehicleState` (`vehicle_id` 1) answers the state (2): battery
//! (1: `remaining_range` 1 in km, `charge_percent` 2) and charging (8: `charge_state`
//! 1, `charge_limit_percent` 14, `port_power` 19). `ChargeControl` (action 1: start 1,
//! stop 2; `vehicle_id` 2) and `SetChargeLimit` (`limit_percent` 1, `vehicle_id` 2) control
//! charging. Calls carry the ID token as bearer.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_model::Control;

use super::{CloudVehicle, Cx, VehicleStatus, web};
use crate::esphome::{Wire, field_bytes, field_varint, fields, get, get_str};

const PKG: &str = "mobilegateway.protos";

fn host(region: &str) -> &'static str {
    match region.trim().to_ascii_lowercase().as_str() {
        "eu" => "mobile.do.prod.eu.lcid.io",
        "sa" => "mobile.ksag.prod.do.lucidcars.io",
        "me" => "mobile.ksap.prod.do.lucidcars.io",
        _ => "mobile.deneb.prod.infotainment.pdx.atieva.com",
    }
}

fn msg(fs: &[(u32, Wire)], f: u32) -> &[u8] {
    match get(fs, f) {
        Some(Wire::Bytes(b)) => b,
        _ => &[],
    }
}

fn double(fs: &[(u32, Wire)], f: u32) -> Option<f64> {
    match get(fs, f)? {
        Wire::Fixed64(v) => Some(f64::from_bits(*v)),
        _ => None,
    }
}

fn int(fs: &[(u32, Wire)], f: u32) -> Option<u64> {
    match get(fs, f)? {
        Wire::Varint(v) => Some(*v),
        _ => None,
    }
}

/// Charge states with a cable in the port (all but unknown 0 and not connected 1).
fn plugged(state: u64) -> bool {
    state >= 2
}

/// Status from a vehicle state message.
pub fn parse(state: &[u8]) -> VehicleStatus {
    let s = fields(state);
    let b = fields(msg(&s, 1));
    let c = fields(msg(&s, 8));
    let cs = int(&c, 1);
    VehicleStatus {
        soc: double(&b, 2),
        range_km: double(&b, 1),
        plugged: cs.filter(|x| *x != 0).map(plugged),
        charging: cs.filter(|x| *x != 0).map(|x| x == 8),
        limit_soc: double(&c, 14).filter(|l| *l > 0.0),
        status: cs.map(|x| format!("charge state {x}")),
        ..Default::default()
    }
}

#[derive(Default)]
pub struct Lucid {
    vehicle: Option<String>,
}

impl Lucid {
    fn url(cx: &Cx<'_>, service: &str, method: &str) -> String {
        format!("https://{}/{PKG}.{service}/{method}", host(&cx.cfg.region))
    }

    async fn call(url: &str, token: Option<&str>, m: &[u8]) -> Result<Vec<(u32, Wire)>> {
        let auth = token.map(|t| format!("Bearer {t}"));
        let headers: Vec<(&str, &str)> = auth.iter().map(|a| ("authorization", a.as_str())).collect();
        let r = openhems_http::grpc(url, &headers, m)
            .await
            .map_err(|e| Error::Device(format!("Lucid: {e}")))?;
        Ok(fields(&r))
    }

    fn session(cx: &mut Cx<'_>, s: &[(u32, Wire)]) -> Result<String> {
        let id = get_str(s, 1)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Device("Lucid: no session".into()))?;
        cx.state.set("access_token", id.clone());
        cx.state.set("expires_at", int(s, 2).unwrap_or(0) as i64);
        if let Some(r) = get_str(s, 3).filter(|r| !r.is_empty()) {
            cx.state.set("refresh_token", r);
        }
        cx.state.save();
        Ok(id)
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        if let Some(r) = cx.state.str("refresh_token").map(str::to_owned) {
            let mut m = Vec::new();
            field_bytes(&mut m, 1, r.as_bytes());
            if let Ok(a) = Self::call(&Self::url(cx, "LoginSession", "GetNewJWTToken"), None, &m).await
                && let Ok(t) = Self::session(cx, &fields(msg(&a, 1)))
            {
                return Ok(t);
            }
        }
        let device = match cx.state.str("device_id") {
            Some(d) => d.to_owned(),
            None => {
                let d = web::random_string(16).to_ascii_lowercase();
                cx.state.set("device_id", d.clone());
                d
            }
        };
        let mut m = Vec::new();
        field_bytes(&mut m, 1, cx.cfg.user.trim().as_bytes());
        field_bytes(&mut m, 2, cx.cfg.password.as_bytes());
        field_varint(&mut m, 3, 1);
        field_varint(&mut m, 4, 1);
        field_bytes(&mut m, 5, device.as_bytes());
        field_bytes(&mut m, 6, b"en_US");
        field_bytes(&mut m, 7, device.as_bytes());
        field_bytes(&mut m, 8, b"openhems");
        let a = Self::call(&Self::url(cx, "LoginSession", "Login"), None, &m).await?;
        if self.vehicle.is_none() {
            let want = cx.cfg.vin.trim().to_owned();
            self.vehicle = a
                .iter()
                .filter(|(f, _)| *f == 4)
                .filter_map(|(_, w)| match w {
                    Wire::Bytes(b) => Some(fields(b)),
                    _ => None,
                })
                .find(|v| want.is_empty() || get_str(&fields(msg(v, 3)), 1).as_deref() == Some(want.as_str()))
                .and_then(|v| get_str(&v, 1));
        }
        Self::session(cx, &fields(msg(&a, 2)))
    }

    async fn vehicle(&mut self, cx: &mut Cx<'_>, t: &str) -> Result<String> {
        if let Some(v) = &self.vehicle {
            return Ok(v.clone());
        }
        let a = Self::call(&Self::url(cx, "LoginSession", "GetUserVehicles"), Some(t), &[]).await?;
        let want = cx.cfg.vin.trim().to_owned();
        self.vehicle = a
            .iter()
            .filter_map(|(f, w)| match (f, w) {
                (1, Wire::Bytes(b)) => Some(fields(b)),
                _ => None,
            })
            .find(|v| want.is_empty() || get_str(&fields(msg(v, 3)), 1).as_deref() == Some(want.as_str()))
            .and_then(|v| get_str(&v, 1));
        self.vehicle
            .clone()
            .ok_or_else(|| Error::Config("vehicle not found in the account".into()))
    }
}

#[async_trait]
impl CloudVehicle for Lucid {
    fn vendor(&self) -> String {
        "Lucid".into()
    }

    fn controls(&self) -> Vec<Control> {
        vec![Control::Start, Control::TargetSoc]
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let t = self.token(cx).await?;
        let id = self.vehicle(cx, &t).await?;
        let mut m = Vec::new();
        field_bytes(&mut m, 1, id.as_bytes());
        let a = Self::call(
            &Self::url(cx, "VehicleStateService", "GetVehicleState"),
            Some(&t),
            &m,
        )
        .await?;
        Ok(parse(msg(&a, 2)))
    }

    async fn charge(&mut self, cx: &mut Cx<'_>, on: bool) -> Result<()> {
        let t = self.token(cx).await?;
        let id = self.vehicle(cx, &t).await?;
        let mut m = Vec::new();
        field_varint(&mut m, 1, if on { 1 } else { 2 });
        field_bytes(&mut m, 2, id.as_bytes());
        Self::call(
            &Self::url(cx, "VehicleStateService", "ChargeControl"),
            Some(&t),
            &m,
        )
        .await
        .map(|_| ())
    }

    async fn set_limit(&mut self, cx: &mut Cx<'_>, soc: f64) -> Result<()> {
        let t = self.token(cx).await?;
        let id = self.vehicle(cx, &t).await?;
        let mut m = Vec::new();
        field_varint(&mut m, 1, soc.clamp(50.0, 100.0) as u64);
        field_bytes(&mut m, 2, id.as_bytes());
        Self::call(
            &Self::url(cx, "VehicleStateService", "SetChargeLimit"),
            Some(&t),
            &m,
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_double(out: &mut Vec<u8>, f: u32, v: f64) {
        crate::esphome::put_varint(out, u64::from(f << 3 | 1));
        out.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    #[test]
    fn state() {
        let mut battery = Vec::new();
        put_double(&mut battery, 1, 200.0);
        put_double(&mut battery, 2, 81.5);
        let mut charging = Vec::new();
        field_varint(&mut charging, 1, 8);
        put_double(&mut charging, 14, 90.0);
        let mut state = Vec::new();
        field_bytes(&mut state, 1, &battery);
        field_bytes(&mut state, 8, &charging);
        let s = parse(&state);
        assert_eq!(s.soc, Some(81.5));
        assert_eq!(s.range_km, Some(200.0));
        assert_eq!(s.charging, Some(true));
        assert_eq!(s.plugged, Some(true));
        assert_eq!(s.limit_soc, Some(90.0));
        assert_eq!(host("EU"), "mobile.do.prod.eu.lcid.io");
    }
}
