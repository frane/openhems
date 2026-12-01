//! Octopus Energy Germany and Italy, on the Kraken platform's GraphQL API: the customer's
//! active agreement with its unit rate (fixed, time of use or a dynamic forecast).
//!
//! Sign-in: `obtainKrakenToken(input: {email, password})` returns a token, sent as the
//! `Authorization` header (no scheme). Germany: account → properties → electricityMalos →
//! agreements with `unitRateInformation` (simple or time-of-use rates in ct/kWh gross) and
//! `unitRateForecast` (dynamic tariffs). Italy: account → properties →
//! electricitySupplyPoints → agreements → product prices (`consumptionCharge`, €/kWh).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Calendar, Interval, Price};
use serde_json::{Value as Json, json};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Country {
    De,
    It,
}

pub struct Kraken {
    country: Country,
    email: String,
    password: String,
    account: String,
    token: tokio::sync::Mutex<Option<(String, Timestamp)>>,
    cal: Calendar,
}

const DE_QUERY: &str = "query($accountNumber: String!) { account(accountNumber: $accountNumber) { properties { electricityMalos { agreements { isActive validFrom validTo unitRateInformation { ... on SimpleProductUnitRateInformation { latestGrossUnitRateCentsPerKwh } ... on TimeOfUseProductUnitRateInformation { rates { latestGrossUnitRateCentsPerKwh timeslotActivationRules { activeFromTime activeToTime } } } } unitRateForecast { validFrom validTo unitRateInformation { ... on SimpleProductUnitRateInformation { latestGrossUnitRateCentsPerKwh } ... on TimeOfUseProductUnitRateInformation { rates { latestGrossUnitRateCentsPerKwh } } } } } } } } }";

const IT_QUERY: &str = "query($accountNumber: String!) { account(accountNumber: $accountNumber) { properties { electricitySupplyPoints { agreements(first: 10) { edges { node { isActive validFrom validTo product { ... on ElectricityProductType { code prices { productType consumptionCharge consumptionChargeF2 consumptionChargeF3 } } } } } } } } } }";

fn num(v: &Json) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

impl Kraken {
    pub fn new(country: Country, email: &str, password: &str, account: &str) -> Self {
        Self {
            country,
            email: email.into(),
            password: password.into(),
            account: account.into(),
            token: tokio::sync::Mutex::new(None),
            cal: Calendar::named(if country == Country::De {
                "Europe/Berlin"
            } else {
                "Europe/Rome"
            })
            .expect("tz"),
        }
    }

    fn url(&self) -> &'static str {
        match self.country {
            Country::De => "https://api.oeg-kraken.energy/v1/graphql/",
            Country::It => "https://api.oeit-kraken.energy/v1/graphql/",
        }
    }

    async fn post(&self, http: &dyn Http, body: Json, token: Option<&str>) -> Result<Json, Error> {
        let mut r = Request::post(self.url()).json(&body);
        if let Some(t) = token {
            r = r.header("Authorization", t);
        }
        let resp = http.send(r).await?;
        resp.check()?;
        let v: Json = resp.json()?;
        if let Some(e) = v.get("errors").and_then(|e| e.get(0)) {
            return Err(Error::Parse(format!(
                "Octopus: {}",
                e.get("message").and_then(Json::as_str).unwrap_or("error")
            )));
        }
        Ok(v)
    }

    async fn token(&self, http: &dyn Http, now: Timestamp) -> Result<String, Error> {
        let mut t = self.token.lock().await;
        if let Some((tok, until)) = t.as_ref()
            && now < *until
        {
            return Ok(tok.clone());
        }
        let v = self
            .post(
                http,
                json!({
                    "query": "mutation($email: String!, $password: String!) { obtainKrakenToken(input: {email: $email, password: $password}) { token } }",
                    "variables": { "email": self.email, "password": self.password }
                }),
                None,
            )
            .await?;
        let tok = v
            .pointer("/data/obtainKrakenToken/token")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::Parse("Octopus: sign-in refused".into()))?
            .to_owned();
        // Kraken tokens last an hour; renew after 50 minutes.
        *t = Some((
            tok.clone(),
            Timestamp::from_second(now.as_second() + 3000).unwrap_or(now),
        ));
        Ok(tok)
    }
}

fn ts(v: Option<&Json>) -> Option<Timestamp> {
    v.and_then(crate::series::time)
}

/// Price points of the active German agreement within `w`.
pub fn de_points(v: &Json, w: Interval, cal: &Calendar) -> Vec<PricePoint> {
    let agreements = v
        .pointer("/data/account/properties")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| p.get("electricityMalos").and_then(Json::as_array))
        .flatten()
        .filter_map(|m| m.get("agreements").and_then(Json::as_array))
        .flatten();
    let mut out = Vec::new();
    for a in agreements {
        if a.get("isActive") != Some(&Json::Bool(true)) {
            continue;
        }
        let from = ts(a.get("validFrom")).unwrap_or(w.start).max(w.start);
        let to = ts(a.get("validTo")).unwrap_or(w.end).min(w.end);
        if to <= from {
            continue;
        }
        // Dynamic tariff: per-slot forecast.
        let fc: Vec<&Json> = a
            .get("unitRateForecast")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .collect();
        for f in &fc {
            let (Some(s), Some(e)) = (ts(f.get("validFrom")), ts(f.get("validTo"))) else {
                continue;
            };
            let info = f.get("unitRateInformation");
            let ct = info
                .and_then(|i| i.get("latestGrossUnitRateCentsPerKwh"))
                .and_then(num)
                .or_else(|| {
                    info.and_then(|i| i.pointer("/rates/0/latestGrossUnitRateCentsPerKwh"))
                        .and_then(num)
                });
            if let Some(ct) = ct {
                out.push(PricePoint::new(Interval::new(s, e), Price::cents_per_kwh(ct)));
            }
        }
        if !out.is_empty() {
            continue;
        }
        let info = a.get("unitRateInformation");
        if let Some(ct) = info
            .and_then(|i| i.get("latestGrossUnitRateCentsPerKwh"))
            .and_then(num)
        {
            out.push(PricePoint::new(Interval::new(from, to), Price::cents_per_kwh(ct)));
            continue;
        }
        // Time of use: daily windows, local time.
        let rates = info
            .and_then(|i| i.get("rates"))
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default();
        let mut day = cal.date(from);
        while cal.day_start(day) < to {
            let start = cal.day_start(day);
            for r in &rates {
                let Some(ct) = r.get("latestGrossUnitRateCentsPerKwh").and_then(num) else {
                    continue;
                };
                for rule in r
                    .get("timeslotActivationRules")
                    .and_then(Json::as_array)
                    .into_iter()
                    .flatten()
                {
                    let secs = |k: &str| -> Option<i64> {
                        let t = rule.get(k)?.as_str()?;
                        let mut it = t.split(':').map(|x| x.parse::<i64>().ok());
                        Some(it.next()?? * 3600 + it.next().flatten().unwrap_or(0) * 60)
                    };
                    let (Some(a0), Some(b0)) = (secs("activeFromTime"), secs("activeToTime")) else {
                        continue;
                    };
                    let b0 = if b0 <= a0 { b0 + 86_400 } else { b0 };
                    let (Ok(s), Ok(e)) = (
                        Timestamp::from_second(start.as_second() + a0),
                        Timestamp::from_second(start.as_second() + b0),
                    ) else {
                        continue;
                    };
                    let (s, e) = (s.max(from), e.min(to));
                    if e > s {
                        out.push(PricePoint::new(Interval::new(s, e), Price::cents_per_kwh(ct)));
                    }
                }
            }
            let Ok(next) = day.tomorrow() else { break };
            day = next;
        }
    }
    out.sort_by_key(|p| p.interval.start);
    out
}

/// Price points of the active Italian agreement within `w` (fixed price products).
pub fn it_points(v: &Json, w: Interval) -> Result<Vec<PricePoint>, Error> {
    let nodes = v
        .pointer("/data/account/properties")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| p.get("electricitySupplyPoints").and_then(Json::as_array))
        .flatten()
        .filter_map(|s| s.pointer("/agreements/edges").and_then(Json::as_array))
        .flatten()
        .filter_map(|e| e.get("node"));
    for n in nodes {
        if n.get("isActive") != Some(&Json::Bool(true)) {
            continue;
        }
        let prices = n.pointer("/product/prices");
        let f2 = prices
            .and_then(|p| p.get("consumptionChargeF2"))
            .and_then(Json::as_str)
            .unwrap_or("");
        let f3 = prices
            .and_then(|p| p.get("consumptionChargeF3"))
            .and_then(Json::as_str)
            .unwrap_or("");
        if !f2.is_empty() || !f3.is_empty() {
            return Err(Error::Parse(
                "Octopus Italy: F1/F2/F3 products are entered as time-of-use prices".into(),
            ));
        }
        let eur = prices
            .and_then(|p| p.get("consumptionCharge"))
            .and_then(num)
            .ok_or_else(|| Error::Parse("Octopus Italy: no consumption charge".into()))?;
        let from = ts(n.get("validFrom")).unwrap_or(w.start).max(w.start);
        let to = ts(n.get("validTo")).unwrap_or(w.end).min(w.end);
        if to > from {
            return Ok(vec![PricePoint::new(
                Interval::new(from, to),
                Price::per_kwh(eur),
            )]);
        }
    }
    Err(Error::Parse("Octopus Italy: no active agreement".into()))
}

#[async_trait]
impl PriceProvider for Kraken {
    fn id(&self) -> &str {
        match self.country {
            Country::De => "octopus_de",
            Country::It => "octopus_it",
        }
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let tok = self.token(http, w.start).await?;
        let q = if self.country == Country::De {
            DE_QUERY
        } else {
            IT_QUERY
        };
        let v = self
            .post(
                http,
                json!({ "query": q, "variables": { "accountNumber": self.account } }),
                Some(&tok),
            )
            .await?;
        let pts = match self.country {
            Country::De => de_points(&v, w, &self.cal),
            Country::It => it_points(&v, w)?,
        };
        Ok(clip(pts, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w() -> Interval {
        Interval::new(
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2026-12-02T00:00:00Z".parse().unwrap(),
        )
    }

    #[test]
    fn german_forecast_simple_and_time_of_use() {
        let cal = Calendar::utc();
        let fc = json!({"data":{"account":{"properties":[{"electricityMalos":[{"agreements":[{"isActive":true,"validFrom":"2026-01-01T00:00:00Z","validTo":null,
            "unitRateInformation":{},"unitRateForecast":[{"validFrom":"2026-12-01T10:00:00Z","validTo":"2026-12-01T11:00:00Z","unitRateInformation":{"latestGrossUnitRateCentsPerKwh":"25.5"}}]}]}]}]}}});
        let p = de_points(&fc, w(), &cal);
        assert_eq!(p.len(), 1);
        assert!((p[0].price.as_per_kwh() - 0.255).abs() < 1e-9);
        let simple = json!({"data":{"account":{"properties":[{"electricityMalos":[{"agreements":[{"isActive":true,"validFrom":"2026-01-01T00:00:00Z","validTo":null,"unitRateInformation":{"latestGrossUnitRateCentsPerKwh":"30.1"},"unitRateForecast":[]}]}]}]}}});
        assert_eq!(de_points(&simple, w(), &cal).len(), 1);
        let tou = json!({"data":{"account":{"properties":[{"electricityMalos":[{"agreements":[{"isActive":true,"validFrom":"2026-01-01T00:00:00Z","unitRateInformation":{"rates":[
            {"latestGrossUnitRateCentsPerKwh":"20","timeslotActivationRules":[{"activeFromTime":"22:00:00","activeToTime":"06:00:00"}]},
            {"latestGrossUnitRateCentsPerKwh":"32","timeslotActivationRules":[{"activeFromTime":"06:00:00","activeToTime":"22:00:00"}]}]},"unitRateForecast":[]}]}]}]}}});
        let p = de_points(&tou, w(), &cal);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].interval.start.to_string(), "2026-12-01T06:00:00Z");
    }

    #[test]
    fn italian_fixed_price() {
        let v = json!({"data":{"account":{"properties":[{"electricitySupplyPoints":[{"agreements":{"edges":[{"node":{"isActive":true,"validFrom":"2026-01-01T00:00:00Z","product":{"prices":{"consumptionCharge":"0.1234","consumptionChargeF2":"","consumptionChargeF3":""}}}}]}}]}]}}});
        let p = it_points(&v, w()).unwrap();
        assert!((p[0].price.as_per_kwh() - 0.1234).abs() < 1e-9);
    }
}
