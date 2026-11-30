//! Carbon intensity of grid electricity.

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::{Co2Intensity, Interval};
use serde::Deserialize;

use crate::providers::intervals_from_starts;
use crate::{Error, Forecast, ForecastPoint};

#[async_trait]
pub trait CarbonSource: Send + Sync {
    fn id(&self) -> &str;
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error>;
}

/// Electricity Maps (API key).
pub struct ElectricityMaps {
    pub token: String,
    pub zone: String,
}

#[derive(Deserialize)]
struct EmBody {
    forecast: Vec<EmItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmItem {
    carbon_intensity: f64,
    datetime: String,
}

pub fn parse_electricity_maps(body: &[u8], issued: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
    let b: EmBody = serde_json::from_slice(body).map_err(Error::parse)?;
    let starts: Vec<Timestamp> = b
        .forecast
        .iter()
        .map(|i| i.datetime.parse())
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(3600));
    let pts = b
        .forecast
        .iter()
        .zip(ivs)
        .map(|(i, iv)| ForecastPoint::new(iv, Co2Intensity::grams_per_kwh(i.carbon_intensity)))
        .collect();
    Ok(Forecast::new("electricity_maps", issued, pts))
}

#[async_trait]
impl CarbonSource for ElectricityMaps {
    fn id(&self) -> &str {
        "electricity_maps"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
        let r = http
            .send(
                Request::get("https://api.electricitymap.org/v3/carbon-intensity/forecast")
                    .query(&[("zone", &self.zone)])
                    .header("auth-token", &self.token),
            )
            .await?;
        r.check()?;
        parse_electricity_maps(&r.body, now)
    }
}

/// Energy-Charts CO₂ signal (Germany, no key): measured and forecast intensity.
pub struct EnergyChartsCo2 {
    pub country: String,
}

#[derive(Deserialize)]
struct EcBody {
    unix_seconds: Vec<i64>,
    #[serde(default)]
    co2eq: Vec<Option<f64>>,
    #[serde(default)]
    co2eq_forecast: Vec<Option<f64>>,
}

pub fn parse_energy_charts(body: &[u8], issued: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
    let b: EcBody = serde_json::from_slice(body).map_err(Error::parse)?;
    let starts: Vec<Timestamp> = b
        .unix_seconds
        .iter()
        .map(|s| Timestamp::from_second(*s))
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(900));
    let pts = ivs
        .into_iter()
        .enumerate()
        .filter_map(|(i, iv)| {
            let v = b
                .co2eq
                .get(i)
                .copied()
                .flatten()
                .or_else(|| b.co2eq_forecast.get(i).copied().flatten())?;
            Some(ForecastPoint::new(iv, Co2Intensity::grams_per_kwh(v)))
        })
        .collect();
    Ok(Forecast::new("energy_charts_co2", issued, pts))
}

#[async_trait]
impl CarbonSource for EnergyChartsCo2 {
    fn id(&self) -> &str {
        "energy_charts_co2"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
        let r = http
            .send(Request::get("https://api.energy-charts.info/co2eq").query(&[("country", &self.country)]))
            .await?;
        r.check()?;
        let f = parse_energy_charts(&r.body, now)?;
        Ok(Forecast {
            points: f.points.into_iter().filter(|p| p.interval.end > now).collect(),
            ..f
        })
    }
}

/// Mean intensity over an interval for reporting.
pub fn mean(f: &Forecast<Co2Intensity>, w: Interval) -> Option<Co2Intensity> {
    f.mean_over(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both() {
        let now: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let em = br#"{"zone":"DE","forecast":[{"carbonIntensity":320,"datetime":"2026-11-30T10:00:00.000Z"},
            {"carbonIntensity":300,"datetime":"2026-11-30T11:00:00.000Z"}],"updatedAt":"2026-11-30T09:00:00.000Z"}"#;
        let f = parse_electricity_maps(em, now).unwrap();
        assert_eq!(f.points.len(), 2);
        assert_eq!(f.points[1].p50, Co2Intensity::grams_per_kwh(300.0));
        let ec =
            br#"{"unix_seconds":[1796032800,1796033700],"co2eq":[350.0,null],"co2eq_forecast":[null,340.0]}"#;
        let f = parse_energy_charts(ec, now).unwrap();
        assert_eq!(f.points[1].p50, Co2Intensity::grams_per_kwh(340.0));
    }
}
