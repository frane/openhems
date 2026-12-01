//! Home Assistant: the solar forecasts set up in its energy dashboard, read over the
//! websocket API (`energy/solar_forecast`, energy in Wh per hour by ISO time, one map per
//! forecast integration). Needs a long-lived access token.

use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use jiff::Timestamp;
use openhems_http::Http;
use openhems_units::Power;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

use super::PvSource;
use crate::{Error, Forecast, ForecastPoint};

pub struct HomeAssistant {
    /// Base address, e.g. `http://homeassistant.local:8123`.
    pub url: String,
    pub token: String,
}

/// Power per hour from the `result` map: the forecasts of all integrations add up.
pub fn parse(result: &serde_json::Value, now: Timestamp) -> Vec<ForecastPoint<Power>> {
    let mut sum: BTreeMap<Timestamp, f64> = BTreeMap::new();
    for f in result.as_object().into_iter().flat_map(|m| m.values()) {
        for (k, wh) in f
            .get("wh_hours")
            .and_then(|w| w.as_object())
            .into_iter()
            .flatten()
        {
            if let (Some(t), Some(wh)) = (openhems_tariff::series::time(&json!(k)), wh.as_f64()) {
                *sum.entry(t).or_insert(0.0) += wh.max(0.0);
            }
        }
    }
    let starts: Vec<Timestamp> = sum.keys().copied().collect();
    let ivs = super::intervals_from_starts(&starts, core::time::Duration::from_secs(3600));
    sum.values()
        .zip(ivs)
        .filter(|(_, iv)| iv.end > now)
        .map(|(wh, iv)| {
            let h = (iv.end.as_second() - iv.start.as_second()) as f64 / 3600.0;
            ForecastPoint::new(iv, Power::watts(wh / h.max(1e-9)))
        })
        .collect()
}

fn ws_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    let b = b
        .strip_prefix("https://")
        .map(|r| format!("wss://{r}"))
        .or_else(|| b.strip_prefix("http://").map(|r| format!("ws://{r}")))
        .unwrap_or_else(|| format!("ws://{b}"));
    format!("{b}/api/websocket")
}

async fn query(url: &str, token: &str) -> Result<serde_json::Value, Error> {
    let to = |e: &dyn std::fmt::Display| Error::Parse(format!("Home Assistant: {e}"));
    let (mut ws, _) = tokio::time::timeout(
        core::time::Duration::from_secs(10),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .map_err(|e| to(&e))?
    .map_err(|e| to(&e))?;
    let deadline = tokio::time::Instant::now() + core::time::Duration::from_secs(20);
    loop {
        let msg = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|e| to(&e))?
            .ok_or_else(|| to(&"closed"))?
            .map_err(|e| to(&e))?;
        let Message::Text(t) = msg else { continue };
        let v: serde_json::Value = serde_json::from_str(&t).map_err(Error::parse)?;
        match v.get("type").and_then(|x| x.as_str()) {
            Some("auth_required") => {
                let m = json!({"type": "auth", "access_token": token}).to_string();
                ws.send(Message::Text(m.into())).await.map_err(|e| to(&e))?;
            }
            Some("auth_ok") => {
                let m = json!({"id": 1, "type": "energy/solar_forecast"}).to_string();
                ws.send(Message::Text(m.into())).await.map_err(|e| to(&e))?;
            }
            Some("auth_invalid") => return Err(to(&"access token rejected")),
            Some("result") if v.get("id") == Some(&json!(1)) => {
                let _ = ws.close(None).await;
                if v.get("success") != Some(&json!(true)) {
                    return Err(to(&v.get("error").cloned().unwrap_or_default()));
                }
                return Ok(v.get("result").cloned().unwrap_or_default());
            }
            _ => {}
        }
    }
}

#[async_trait]
impl PvSource for HomeAssistant {
    fn id(&self) -> &str {
        "homeassistant"
    }
    async fn forecast(&self, _http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let r = query(&ws_url(&self.url), &self.token).await?;
        let pts = parse(&r, now);
        if pts.is_empty() {
            return Err(Error::Parse(
                "no solar forecast in the Home Assistant energy dashboard".into(),
            ));
        }
        Ok(Forecast::new("homeassistant", now, pts))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn adds_integrations() {
        let now = jiff::Timestamp::from_second(0).unwrap();
        let r = serde_json::json!({
            "a": {"wh_hours": {"2026-12-01T10:00:00+00:00": 500, "2026-12-01T11:00:00+00:00": 800}},
            "b": {"wh_hours": {"2026-12-01T10:00:00+00:00": 100}}
        });
        let p = super::parse(&r, now);
        assert_eq!(p[0].p50.w(), 600.0);
        assert_eq!(
            super::ws_url("https://ha.local:8123/"),
            "wss://ha.local:8123/api/websocket"
        );
    }
}
