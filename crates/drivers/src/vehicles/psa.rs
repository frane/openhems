//! Peugeot, Citroën, DS, Opel and Vauxhall through the Stellantis connected car API.
//!
//! The sign-in page of the makers cannot be filled in by a program, so the household
//! signs in once in a browser ([`auth_url`]) and the code from the address the browser
//! ends on is exchanged for tokens ([`exchange`]). The refresh token then renews itself.

use async_trait::async_trait;
use base64::Engine;
use openhems_driver::{Error, Result};
use openhems_http::{Http, Request};

use super::{CloudVehicle, Cx, VehicleStatus, at, num};

const API: &str = "https://api.groupe-psa.com/connectedcar/v4";

pub struct Brand {
    pub key: &'static str,
    pub name: &'static str,
    pub realm: &'static str,
    pub client_id: &'static str,
    pub client_secret: &'static str,
    pub host: &'static str,
    pub scheme: &'static str,
}

pub const BRANDS: &[Brand] = &[
    Brand {
        key: "peugeot",
        name: "Peugeot",
        realm: "clientsB2CPeugeot",
        client_id: "1eebc2d5-5df3-459b-a624-20abfcf82530",
        client_secret: "T5tP7iS0cO8sC0lA2iE2aR7gK6uE5rF3lJ8pC3nO1pR7tL8vU1",
        host: "https://idpcvs.peugeot.com",
        scheme: "mymap",
    },
    Brand {
        key: "citroen",
        name: "Citroën",
        realm: "clientsB2CCitroen",
        client_id: "5364defc-80e6-447b-bec6-4af8d1542cae",
        client_secret: "iE0cD8bB0yJ0dS6rO3nN1hI2wU7uA5xR4gP7lD6vM0oH0nS8dN",
        host: "https://idpcvs.citroen.com",
        scheme: "mymacsdk",
    },
    Brand {
        key: "ds",
        name: "DS",
        realm: "clientsB2CDS",
        client_id: "cbf74ee7-a303-4c3d-aba3-29f5994e2dfa",
        client_secret: "X6bE6yQ3tH1cG5oA6aW4fS6hK0cR0aK5yN2wE4hP8vL8oW5gU3",
        host: "https://idpcvs.driveds.com",
        scheme: "mymdssdk",
    },
    Brand {
        key: "opel",
        name: "Opel",
        realm: "clientsB2COpel",
        client_id: "07364655-93cb-4194-8158-6b035ac2c24c",
        client_secret: "F2kK7lC5kF5qN7tM0wT8kE3cW1dP0wC5pI6vC0sQ5iP5cN8cJ8",
        host: "https://idpcvs.opel.com",
        scheme: "mymopsdk",
    },
    Brand {
        key: "vauxhall",
        name: "Vauxhall",
        realm: "clientsB2CVauxhall",
        client_id: "122f3511-4f74-4a0c-bcda-af2f3b2e3a65",
        client_secret: "N1iY3jO4jI1sF2yS6yJ3rG7xQ4kL4kK1dO3xT5uX6dF3kW8gI6",
        host: "https://idpcvs.vauxhall.co.uk",
        scheme: "mymvxsdk",
    },
];

pub fn brand(key: &str) -> Option<&'static Brand> {
    BRANDS.iter().find(|b| b.key == key)
}

fn redirect(b: &Brand, country: &str) -> String {
    let c = if country.is_empty() {
        if b.key == "vauxhall" { "gb" } else { "de" }
    } else {
        country
    };
    format!("{}://oauth2redirect/{}", b.scheme, c.to_ascii_lowercase())
}

/// The address where the household signs in.
pub fn auth_url(b: &Brand, country: &str) -> String {
    let mut u = url::Url::parse(&format!("{}/am/oauth2/authorize", b.host)).expect("url");
    u.query_pairs_mut()
        .append_pair("client_id", b.client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &redirect(b, country))
        .append_pair("scope", "openid profile")
        .append_pair("state", &super::web::random_string(16));
    u.into()
}

fn basic(b: &Brand) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", b.client_id, b.client_secret))
}

/// Exchanges the code from the address the browser ended on for a refresh token.
pub async fn exchange(http: &dyn Http, b: &Brand, country: &str, back: &str) -> Result<String> {
    let code = url::Url::parse(back.trim())
        .ok()
        .and_then(|u| super::web::param(&u, "code"))
        .unwrap_or_else(|| back.trim().to_owned());
    let r = http
        .send(
            Request::post(format!("{}/am/oauth2/access_token", b.host))
                .header("Authorization", format!("Basic {}", basic(b)))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("redirect_uri", &redirect(b, country)),
                ]),
        )
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    if !r.is_success() {
        return Err(Error::Device(format!(
            "sign-in refused: {}",
            super::short(&r.text())
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&r.body).map_err(|e| Error::Protocol(e.to_string()))?;
    v["refresh_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol("no refresh token".into()))
}

pub struct Psa {
    b: &'static Brand,
    vehicle: Option<(String, String)>,
}

impl Psa {
    pub fn new(b: &'static Brand) -> Self {
        Self { b, vehicle: None }
    }

    async fn token(&mut self, cx: &mut Cx<'_>) -> Result<String> {
        if let Some(t) = cx.state.access_token(cx.now) {
            return Ok(t);
        }
        let refresh = cx
            .state
            .str("refresh_token")
            .map(str::to_owned)
            .unwrap_or_else(|| cx.cfg.refresh_token.clone());
        if refresh.is_empty() {
            return Err(Error::Config("sign in with the browser first".into()));
        }
        let v = cx
            .json(
                Request::post(format!("{}/am/oauth2/access_token", self.b.host))
                    .header("Authorization", format!("Basic {}", basic(self.b)))
                    .form(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)]),
            )
            .await?;
        cx.state.store_tokens(&v, cx.now)
    }

    async fn get(&mut self, cx: &mut Cx<'_>, path: &str) -> Result<serde_json::Value> {
        let t = self.token(cx).await?;
        cx.json(
            Request::get(format!("{API}{path}"))
                .query(&[("client_id", self.b.client_id)])
                .bearer(&t)
                .header("Accept", "application/hal+json")
                .header("X-Introspect-Realm", self.b.realm),
        )
        .await
    }
}

pub fn parse_status(v: &serde_json::Value) -> VehicleStatus {
    let mut s = VehicleStatus::default();
    if let Some(e) = at(v, "energy")
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| at(e, "type").as_str() == Some("Electric"))
    {
        s.soc = num(at(e, "level"));
        s.range_km = num(at(e, "autonomy"));
        let plugged = at(e, "charging/plugged").as_bool();
        s.plugged = plugged;
        s.charging = plugged.map(|p| {
            p && at(e, "charging/status")
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case("InProgress"))
        });
    }
    if let Some(st) = at(v, "preconditionning/airConditioning/status").as_str() {
        s.climate = Some(st.eq_ignore_ascii_case("Enabled"));
    }
    // GeoJSON: longitude first.
    let c = at(v, "lastPosition/geometry/coordinates");
    s.position = num(at(c, "1")).zip(num(at(c, "0")));
    s
}

#[async_trait]
impl CloudVehicle for Psa {
    fn vendor(&self) -> String {
        self.b.name.into()
    }

    async fn status(&mut self, cx: &mut Cx<'_>) -> Result<VehicleStatus> {
        if self.vehicle.is_none() {
            let v = self.get(cx, "/user/vehicles").await?;
            let car = at(&v, "_embedded/vehicles")
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| cx.cfg.vin.is_empty() || at(c, "vin").as_str() == Some(cx.cfg.vin.as_str()))
                .ok_or_else(|| Error::Config("vehicle not found in the account".into()))?;
            self.vehicle = Some((
                at(car, "id").as_str().unwrap_or("").to_owned(),
                at(car, "vin").as_str().unwrap_or("").to_owned(),
            ));
        }
        let id = self.vehicle.as_ref().map(|v| v.0.clone()).unwrap_or_default();
        Ok(parse_status(
            &self.get(cx, &format!("/user/vehicles/{id}/status")).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn electric_energy_and_position() {
        let v = serde_json::json!({
            "energy": [{"type": "Fuel", "level": 10}, {"type": "Electric", "level": 77, "autonomy": 250,
                "charging": {"plugged": true, "status": "InProgress"}}],
            "preconditionning": {"airConditioning": {"status": "Disabled"}},
            "lastPosition": {"geometry": {"coordinates": [13.4, 52.5, 30]}}});
        let s = parse_status(&v);
        assert_eq!(
            (s.soc, s.range_km, s.plugged, s.charging, s.climate),
            (Some(77.0), Some(250.0), Some(true), Some(true), Some(false))
        );
        assert_eq!(s.position, Some((52.5, 13.4)));
        assert!(auth_url(brand("opel").unwrap(), "").contains("mymopsdk%3A%2F%2Foauth2redirect%2Fde"));
    }
}
