//! Nomos: complete end-customer prices, consumption and invoices of the customer's
//! subscription (API key from the customer portal, OAuth client credentials).

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request, TokenCache};
use openhems_units::{Calendar, Energy, Interval, Money, Price, Quality};
use serde::Deserialize;

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{Components, PriceCurve, PricePoint};
use crate::invoice::{Invoice, InvoiceKind, InvoiceStatus};

const BASE: &str = "https://api.nomos.energy";
const API_VERSION: &str = "2026-09-08.gauss";

pub struct Nomos {
    base: String,
    client_id: String,
    client_secret: String,
    subscription: String,
    forecast: bool,
    token: TokenCache,
    cal: Calendar,
}

impl Nomos {
    pub fn new(client_id: &str, client_secret: &str, subscription: &str, forecast: bool) -> Self {
        Self {
            base: BASE.into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            subscription: subscription.into(),
            forecast,
            token: TokenCache::new(),
            cal: Calendar::named("Europe/Berlin").expect("tz"),
        }
    }

    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').into();
        self
    }

    async fn get(&self, http: &dyn Http, path: &str, query: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        for attempt in 0..2 {
            let token = self
                .token
                .get(http, || {
                    TokenCache::client_credentials(
                        &format!("{}/oauth/token", self.base),
                        &self.client_id,
                        &self.client_secret,
                    )
                })
                .await?;
            let req = Request::get(format!("{}{path}", self.base))
                .query(query)
                .bearer(&token)
                .header("X-API-Version", API_VERSION);
            let r = http.send(req).await?;
            if r.status == 401 && attempt == 0 {
                self.token.invalidate().await;
                continue;
            }
            r.check()?;
            return Ok(r.body);
        }
        unreachable!()
    }

    async fn list(
        &self,
        http: &dyn Http,
        path: &str,
        filter: &[(&str, &str)],
    ) -> Result<Vec<serde_json::Value>, Error> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let mut q: Vec<(&str, &str)> = vec![("limit", "100")];
            q.extend_from_slice(filter);
            if let Some(c) = cursor.as_deref() {
                q.push(("cursor", c));
            }
            let page: Page =
                serde_json::from_slice(&self.get(http, path, &q).await?).map_err(Error::parse)?;
            items.extend(page.items);
            match (page.has_more, page.next_page) {
                (true, Some(n)) => cursor = Some(n),
                _ => break,
            }
        }
        Ok(items)
    }
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    has_more: bool,
    next_page: Option<String>,
}

#[derive(Deserialize)]
struct Prices {
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    items: Vec<PriceItem>,
}

#[derive(Deserialize)]
struct PriceItem {
    timestamp: String,
    amount: f64,
    #[serde(default)]
    components: Vec<Component>,
}

#[derive(Deserialize)]
struct Component {
    #[serde(rename = "type")]
    kind: String,
    amount: Option<f64>,
}

/// Prices in ct/kWh including VAT.
pub fn parse_prices(body: &[u8], quality: Quality) -> Result<Vec<PricePoint>, Error> {
    let p: Prices = serde_json::from_slice(body).map_err(Error::parse)?;
    let step = match p.resolution.as_deref() {
        Some("15min") => core::time::Duration::from_secs(900),
        _ => core::time::Duration::from_secs(3600),
    };
    p.items
        .into_iter()
        .map(|i| {
            let start: Timestamp = i.timestamp.parse().map_err(Error::parse)?;
            let part = |k: &str| {
                i.components
                    .iter()
                    .find(|c| c.kind == k)
                    .and_then(|c| c.amount)
                    .map(Price::cents_per_kwh)
            };
            Ok(PricePoint {
                interval: Interval::starting(start, step),
                price: Price::cents_per_kwh(i.amount),
                components: Components {
                    energy: part("electricity"),
                    grid: part("grid"),
                    levies: part("levies"),
                    vat: None,
                },
                quality,
            })
        })
        .collect()
}

pub fn parse_invoice(v: &serde_json::Value) -> Option<Invoice> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str());
    let period = Interval::new(s("period_start")?.parse().ok()?, s("period_end")?.parse().ok()?);
    Some(Invoice {
        id: s("id")?.to_owned(),
        number: s("number").map(str::to_owned),
        period,
        kind: match s("type") {
            Some("usage") => InvoiceKind::Usage,
            Some("advance") | Some("installment") => InvoiceKind::Advance,
            Some("final") | Some("settlement") => InvoiceKind::Settlement,
            Some("credit") | Some("credit_note") => InvoiceKind::Credit,
            _ => InvoiceKind::Other,
        },
        status: match s("status") {
            Some("draft") => InvoiceStatus::Draft,
            Some("open") => InvoiceStatus::Open,
            Some("paid") => InvoiceStatus::Paid,
            Some("void") => InvoiceStatus::Void,
            _ => InvoiceStatus::Unknown,
        },
        energy: v.get("usage").and_then(|x| x.as_f64()).map(Energy::kwh),
        total: Money::units(v.get("total").and_then(|x| x.as_f64())?),
        currency: Some("EUR".into()),
        document: Some(format!("/invoices/{}/file", s("id")?)),
    })
}

#[async_trait]
impl PriceProvider for Nomos {
    fn id(&self) -> &str {
        "nomos"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::AllIn
    }

    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        // The API takes local delivery dates, both inclusive.
        let start = self.cal.date(w.start).to_string();
        let end = self
            .cal
            .date(openhems_units::interval::sub(
                w.end,
                core::time::Duration::from_secs(1),
            ))
            .to_string();
        let path = format!("/subscriptions/{}/prices", self.subscription);
        let body = self.get(http, &path, &[("start", &start), ("end", &end)]).await?;
        let mut curve = PriceCurve::new(parse_prices(&body, Quality::Final)?);
        if self.forecast {
            // Optional; the supplier may not have enabled it.
            match self
                .get(
                    http,
                    &path,
                    &[("start", &start), ("end", &end), ("type", "day_ahead_forecast")],
                )
                .await
            {
                Ok(b) => curve.merge(&PriceCurve::new(parse_prices(&b, Quality::Forecast)?)),
                Err(e) => tracing::debug!("price forecast unavailable: {e}"),
            }
        }
        Ok(clip(curve.points().to_vec(), w))
    }

    async fn invoices(&self, http: &dyn Http) -> Result<Vec<Invoice>, Error> {
        let items = self
            .list(
                http,
                "/invoices",
                &[("filter[subscription][eq]", &self.subscription)],
            )
            .await?;
        Ok(items.iter().filter_map(parse_invoice).collect())
    }

    fn refresh(&self) -> core::time::Duration {
        core::time::Duration::from_secs(900)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_http::{Response, ScriptedHttp};

    const PRICES: &str = r#"{"object":"list","resolution":"15min","type":"day_ahead","items":[
        {"timestamp":"2026-11-29T23:00:00Z","amount":30.0,"components":[{"type":"electricity","amount":10.0},{"type":"grid","amount":12.0},{"type":"levies","amount":8.0}]},
        {"timestamp":"2026-11-29T23:15:00Z","amount":31.0,"components":[]}]}"#;

    #[tokio::test]
    async fn fetch_with_token() {
        let http = ScriptedHttp::new();
        http.on(
            "/oauth/token",
            Response::ok(r#"{"access_token":"t","expires_in":3600}"#),
        );
        http.on("/prices", Response::ok(PRICES));
        let n = Nomos::new("id", "secret", "sub_1", false);
        let w = Interval::new(
            "2026-11-29T23:00:00Z".parse().unwrap(),
            "2026-11-30T23:00:00Z".parse().unwrap(),
        );
        let c = n.fetch(&http, w).await.unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c.points()[0].components.grid, Some(Price::cents_per_kwh(12.0)));
        let sent = http.sent();
        assert!(
            sent[1].url.contains("start=2026-11-30&end=2026-11-30"),
            "{}",
            sent[1].url
        );
        assert!(
            sent[1]
                .headers
                .iter()
                .any(|(k, v)| k == "X-API-Version" && v == API_VERSION)
        );
    }

    #[test]
    fn invoices() {
        let v = serde_json::json!({"object":"invoice","id":"inv_1","number":"R-1","type":"usage","status":"paid",
            "period_start":"2026-08-31T22:00:00Z","period_end":"2026-09-30T22:00:00Z","usage":450,"total":160.2});
        let i = parse_invoice(&v).unwrap();
        assert_eq!(i.kind, InvoiceKind::Usage);
        assert_eq!(i.energy, Some(Energy::kwh(450.0)));
        assert_eq!(i.total, Money::units(160.2));
    }
}
