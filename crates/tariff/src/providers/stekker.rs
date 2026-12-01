//! Stekker (NL/BE and other EPEX zones): day-ahead market prices and Stekker's forecast for
//! the following days, published on the public forecast page as chart data in an HTML
//! attribute (`data-epex-forecast-graph-data-value`): series with `name`, `x` (RFC 3339
//! times) and `y` (EUR/MWh).

use async_trait::async_trait;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Price, Quality};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Stekker {
    region: String,
}

impl Stekker {
    pub fn new(region: &str) -> Self {
        Self {
            region: region.into(),
        }
    }
}

/// Market prices and forecasts from the forecast page.
pub fn parse(html: &str, step_s: i64) -> Result<Vec<PricePoint>, Error> {
    const ATTR: &str = "data-epex-forecast-graph-data-value=\"";
    let start = html
        .find(ATTR)
        .ok_or_else(|| Error::Parse("no forecast data on the page".into()))?
        + ATTR.len();
    let end = html[start..]
        .find('"')
        .ok_or_else(|| Error::Parse("unterminated forecast data".into()))?;
    let raw = html[start..start + end]
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let series: Vec<serde_json::Value> = serde_json::from_str(&raw).map_err(Error::parse)?;
    let mut out: Vec<PricePoint> = Vec::new();
    // Published prices first; the forecast only fills the intervals after them.
    for want_forecast in [false, true] {
        for s in &series {
            let name = s.get("name").and_then(|n| n.as_str()).unwrap_or_default();
            let forecast = name.contains("Forecast");
            if forecast != want_forecast || !(name.contains("Market") || forecast) {
                continue;
            }
            let xs = s.get("x").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let ys = s.get("y").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            for (x, y) in xs.iter().zip(ys.iter()) {
                let (Some(t), Some(v)) = (crate::series::time(x), y.as_f64()) else {
                    continue;
                };
                if out.iter().any(|p| p.interval.start == t) {
                    continue;
                }
                let e = jiff::Timestamp::from_second(t.as_second() + step_s).map_err(Error::parse)?;
                let mut p = PricePoint::new(Interval::new(t, e), Price::per_mwh(v));
                if forecast {
                    p.quality = Quality::Forecast;
                }
                out.push(p);
            }
        }
    }
    out.sort_by_key(|p| p.interval.start);
    out.dedup_by_key(|p| p.interval.start);
    Ok(out)
}

#[async_trait]
impl PriceProvider for Stekker {
    fn id(&self) -> &str {
        "stekker"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http
            .send(Request::get(format!(
                "https://stekker.app/epex-forecast?advanced_view=&region={}&unit=MWh",
                self.region
            )))
            .await?;
        r.check()?;
        Ok(clip(parse(&r.text(), 3600)?, w))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn market_and_forecast_series() {
        let html = r#"<div data-epex-forecast-graph-data-value="[{&quot;name&quot;:&quot;Market price&quot;,&quot;x&quot;:[&quot;2026-12-01T10:00:00+01:00&quot;],&quot;y&quot;:[95.5]},{&quot;name&quot;:&quot;Forecast&quot;,&quot;x&quot;:[&quot;2026-12-01T10:00:00+01:00&quot;,&quot;2026-12-01T11:00:00+01:00&quot;],&quot;y&quot;:[90.0,80.0]}]"></div>"#;
        let p = super::parse(html, 3600).unwrap();
        assert_eq!(p.len(), 2);
        assert!((p[0].price.as_per_kwh() - 0.0955).abs() < 1e-9);
        assert_eq!(p[1].quality, openhems_units::Quality::Forecast);
    }
}
