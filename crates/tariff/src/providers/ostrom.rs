//! Ostrom (DE): hourly end-customer prices of the dynamic tariff from the Ostrom API
//! (client ID and secret from the Ostrom developer portal, OAuth client credentials).
//!
//! `/contracts` gives the postcode of the contract; `/spot-prices` the gross price per kWh
//! and the gross taxes and levies per kWh, both in ct, by hour.

use async_trait::async_trait;
use openhems_http::{Http, Request, TokenCache};
use openhems_units::{Interval, Price};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

const AUTH: &str = "https://auth.production.ostrom-api.io/oauth2/token";
const API: &str = "https://production.ostrom-api.io";

pub struct Ostrom {
    client_id: String,
    client_secret: String,
    contract: Option<String>,
    token: TokenCache,
    zip: tokio::sync::Mutex<Option<String>>,
}

#[derive(Deserialize)]
struct Contracts {
    data: Vec<Contract>,
}

#[derive(Deserialize)]
struct Contract {
    id: serde_json::Value,
    address: Address,
}

#[derive(Deserialize)]
struct Address {
    zip: String,
}

#[derive(Deserialize)]
struct Prices {
    data: Vec<Hour>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hour {
    date: String,
    gross_kwh_price: f64,
    gross_kwh_tax_and_levies: f64,
}

impl Ostrom {
    pub fn new(client_id: &str, client_secret: &str, contract: Option<&str>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            contract: contract.filter(|c| !c.is_empty()).map(Into::into),
            token: TokenCache::new(),
            zip: tokio::sync::Mutex::new(None),
        }
    }

    async fn get(&self, http: &dyn Http, url: String) -> Result<Vec<u8>, Error> {
        let t = self
            .token
            .get(http, || {
                TokenCache::client_credentials(AUTH, &self.client_id, &self.client_secret)
            })
            .await?;
        let r = http
            .send(Request::get(url).bearer(&t).header("Accept", "application/json"))
            .await?;
        if r.status == 401 {
            self.token.invalidate().await;
        }
        r.check()?;
        Ok(r.body)
    }

    async fn zip(&self, http: &dyn Http) -> Result<String, Error> {
        let mut z = self.zip.lock().await;
        if let Some(z) = z.as_ref() {
            return Ok(z.clone());
        }
        let c: Contracts = serde_json::from_slice(&self.get(http, format!("{API}/contracts")).await?)
            .map_err(Error::parse)?;
        let pick = match &self.contract {
            Some(id) => c
                .data
                .iter()
                .find(|x| x.id.as_str().map_or_else(|| x.id.to_string(), str::to_owned) == *id),
            None => c.data.first(),
        }
        .ok_or_else(|| Error::Parse("no Ostrom contract found".into()))?;
        *z = Some(pick.address.zip.clone());
        Ok(pick.address.zip.clone())
    }
}

/// Price points of a `/spot-prices` answer: price plus taxes and levies, ct per kWh.
fn points(body: &[u8]) -> Result<Vec<PricePoint>, Error> {
    let p: Prices = serde_json::from_slice(body).map_err(Error::parse)?;
    let mut out = Vec::new();
    for h in p.data {
        let Some(t) = crate::series::time(&serde_json::Value::String(h.date)) else {
            continue;
        };
        let end = jiff::Timestamp::from_second(t.as_second() + 3600).map_err(Error::parse)?;
        out.push(PricePoint::new(
            Interval::new(t, end),
            Price::per_kwh((h.gross_kwh_price + h.gross_kwh_tax_and_levies) / 100.0),
        ));
    }
    Ok(out)
}

#[async_trait]
impl PriceProvider for Ostrom {
    fn id(&self) -> &str {
        "ostrom"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let zip = self.zip(http).await?;
        let fmt = |t: jiff::Timestamp| t.strftime("%Y-%m-%dT%H:%M:%S.000Z").to_string();
        let start = jiff::Timestamp::from_second(w.start.as_second() - w.start.as_second().rem_euclid(3600))
            .map_err(Error::parse)?;
        let url = format!(
            "{API}/spot-prices?startDate={}&endDate={}&resolution=HOUR&zip={zip}",
            fmt(start),
            fmt(w.end)
        );
        Ok(clip(points(&self.get(http, url).await?)?, w))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn adds_levies_to_the_price() {
        let p = super::points(br#"{"data":[{"date":"2026-12-01T10:00:00.000Z","grossKwhPrice":12.0,"grossKwhTaxAndLevies":18.5}]}"#)
            .unwrap();
        assert_eq!(p.len(), 1);
        assert!((p[0].price.as_per_kwh() - 0.305).abs() < 1e-9);
    }
}
