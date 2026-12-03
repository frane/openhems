//! NIO vehicles in Europe through NIO Open Telematics, with the household's own
//! application (client id and secret from NIO's developer portal). Read only.
//!
//! Sign-in at `open-eu.nio.com/oauth2/authorize` (PKCE), token at
//! `open-eu.nio.com/api/2/oauth/token` with the client as basic authentication; token
//! answers are wrapped in `{"result_code": "success", "data": {..}}`.
//! `GET open-api-eu.nio.com/api/1/telematics/vehicles/<vin>/soc_status/changes` answers the
//! changes of the last ten minutes (`data[]` with `soc`, `remaining_range`, `chrg_state`,
//! `max_soc`, `sample_timestamp`), `.../vehicle_status/latest` the latest record, whose
//! `soc` of 0 can be a placeholder.

use async_trait::async_trait;
use openhems_driver::{Error, Result};
use openhems_http::Request;

use super::{CloudVehicle, Cx, OAuthApp, VehicleStatus, at, num};

pub const APP: OAuthApp = OAuthApp {
    auth: "https://open-eu.nio.com/oauth2/authorize",
    token: "https://open-eu.nio.com/api/2/oauth/token",
    scopes: "vehicle:read vehicle:location:read vehicle:energy:read",
    basic: true,
};

const API: &str = "https://open-api-eu.nio.com/api/1/telematics";

#[derive(Default)]
pub struct Nio;

/// Newest non-null value per field over the change records.
pub fn merge(v: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut recs: Vec<&serde_json::Value> = at(v, "data").as_array().into_iter().flatten().collect();
    recs.sort_by_key(|r| at(r, "sample_timestamp").as_i64().unwrap_or(0));
    let mut out = serde_json::Map::new();
    for r in recs {
        for (k, x) in r.as_object().into_iter().flatten() {
            if !x.is_null() {
                out.insert(k.clone(), x.clone());
            }
        }
    }
    out
}

pub fn parse(m: &serde_json::Map<String, serde_json::Value>) -> VehicleStatus {
    let g = |k: &str| m.get(k).unwrap_or(&serde_json::Value::Null);
    VehicleStatus {
        soc: num(g("soc")),
        range_km: num(g("remaining_range")),
        limit_soc: num(g("max_soc")).filter(|s| *s > 0.0),
        status: g("chrg_state")
            .as_str()
            .map(str::to_owned)
            .or_else(|| g("chrg_state").as_i64().map(|c| c.to_string())),
        ..Default::default()
    }
}

#[async_trait]
impl CloudVehicle for Nio {
    fn vendor(&self) -> String {
        "NIO".into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        let vin = cx.cfg.vin.trim().to_owned();
        if vin.is_empty() {
            return Err(Error::Config("VIN needed".into()));
        }
        let (id, secret) = (cx.cfg.client_id.clone(), cx.cfg.token.clone());
        let t = APP.access(cx, &id, &secret).await?;
        let get = |path: String| {
            Request::get(format!("{API}/vehicles/{vin}/{path}"))
                .bearer(&t)
                .header("Accept", "application/json")
        };
        let changes = cx
            .json(get("soc_status/changes".into()))
            .await
            .unwrap_or_default();
        let mut s = parse(&merge(&changes));
        if s.soc.is_none() {
            let latest = cx.json(get("vehicle_status/latest".into())).await?;
            let m = at(&latest, "data").as_object().cloned().unwrap_or_default();
            let l = parse(&m);
            s.soc = l.soc.filter(|x| *x > 0.0);
            s.range_km = s.range_km.or(l.range_km);
            s.limit_soc = s.limit_soc.or(l.limit_soc);
            s.status = s.status.or(l.status);
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes() {
        let v = serde_json::json!({"result_code": "success", "data": [
            {"sample_timestamp": 2, "soc": 71.5, "remaining_range": null},
            {"sample_timestamp": 1, "soc": 70.0, "remaining_range": 380, "max_soc": 90}
        ]});
        let s = parse(&merge(&v));
        assert_eq!(s.soc, Some(71.5));
        assert_eq!(s.range_km, Some(380.0));
        assert_eq!(s.limit_soc, Some(90.0));
        let t = serde_json::json!({"result_code": "success", "data": {"access_token": "a", "refresh_token": "r",
            "expires_in": 3600, "token_type": "Bearer"}});
        assert_eq!(super::super::envelope(&t)["refresh_token"], "r");
    }
}
