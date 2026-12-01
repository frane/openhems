//! Solarprognose.de: hourly PV forecast for a project configured at the service (access
//! token, optional item and id). `data` maps unix seconds to `[kW, kWh cumulative]`.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Interval, Power};

use super::PvSource;
use crate::{Error, Forecast, ForecastPoint};

pub struct Solarprognose {
    pub token: String,
    pub item: Option<String>,
    pub id: Option<String>,
}

pub fn parse(body: &[u8], now: Timestamp) -> Result<Vec<ForecastPoint<Power>>, Error> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(Error::parse)?;
    if let Some(m) = v.get("message").and_then(|m| m.as_str())
        && v.get("status")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|s| s != 0)
    {
        return Err(Error::Parse(m.into()));
    }
    let mut rows: Vec<(i64, f64)> = v
        .get("data")
        .and_then(|d| d.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(k, x)| Some((k.parse().ok()?, x.get(0)?.as_f64()? * 1000.0)))
        .collect();
    rows.sort_by_key(|r| r.0);
    Ok(rows
        .into_iter()
        .filter_map(|(s, w)| {
            let iv = Interval::new(
                Timestamp::from_second(s).ok()?,
                Timestamp::from_second(s + 3600).ok()?,
            );
            (iv.end > now).then(|| ForecastPoint::new(iv, Power::watts(w.max(0.0))))
        })
        .collect())
}

#[async_trait]
impl PvSource for Solarprognose {
    fn id(&self) -> &str {
        "solarprognose"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let mut url = format!(
            "https://www.solarprognose.de/web/solarprediction/api/v1?_format=json&type=hourly&access-token={}",
            self.token
        );
        if let Some(item) = self.item.as_deref().filter(|s| !s.is_empty()) {
            url.push_str(&format!("&item={item}"));
            if let Some(id) = self.id.as_deref().filter(|s| !s.is_empty()) {
                url.push_str(&format!("&id={id}"));
            }
        }
        let r = http.send(Request::get(url)).await?;
        r.check()?;
        Ok(Forecast::new("solarprognose", now, parse(&r.body, now)?))
    }
    fn refresh(&self) -> core::time::Duration {
        // The service asks for at most a few requests per hour.
        core::time::Duration::from_secs(2 * 3600)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn kw_to_w() {
        let now = jiff::Timestamp::from_second(0).unwrap();
        let p = super::parse(
            br#"{"status":0,"data":{"1764583200":[1.5,1.5],"1764586800":[2.0,3.5]}}"#,
            now,
        )
        .unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].p50.w(), 2000.0);
    }
}
