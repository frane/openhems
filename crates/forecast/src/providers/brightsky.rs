//! DWD MOSMIX forecasts through the Bright Sky JSON API (Germany, no key).

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::Temperature;
use serde::Deserialize;

use super::{WeatherSource, intervals_from_ends};
use crate::Error;
use crate::weather::{WeatherForecast, WeatherPoint};

pub struct BrightSky {
    pub latitude: f64,
    pub longitude: f64,
}

impl BrightSky {
    pub fn request(&self, now: Timestamp) -> Request {
        let end = openhems_units::interval::add(now, Duration::from_secs(3 * 86_400));
        Request::get("https://api.brightsky.dev/weather").query(&[
            ("lat", &format!("{:.4}", self.latitude)),
            ("lon", &format!("{:.4}", self.longitude)),
            ("date", &now.to_string()),
            ("last_date", &end.to_string()),
            ("tz", "Etc/UTC"),
        ])
    }
}

#[derive(Deserialize)]
struct Body {
    weather: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    timestamp: String,
    /// kWh/m² over the preceding hour.
    solar: Option<f64>,
    temperature: Option<f64>,
    cloud_cover: Option<f64>,
    wind_speed: Option<f64>,
}

pub fn parse(body: &[u8], issued: Timestamp) -> Result<WeatherForecast, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let ends: Vec<Timestamp> = b
        .weather
        .iter()
        .map(|i| {
            i.timestamp
                .parse::<jiff::ZonedDateTime>()
                .map(|z| z.timestamp())
                .or_else(|_| i.timestamp.parse())
        })
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let ivs = intervals_from_ends(&ends, Duration::from_secs(3600));
    let points = b
        .weather
        .iter()
        .zip(ivs)
        .filter_map(|(i, iv)| {
            let hours = iv.duration().as_secs_f64() / 3600.0;
            Some(WeatherPoint {
                interval: iv,
                ghi: i.solar? * 1000.0 / hours,
                dni: None,
                dhi: None,
                temperature: Temperature::celsius(i.temperature?),
                cloud_cover: i.cloud_cover.map(|c| c / 100.0),
                // km/h
                wind: i.wind_speed.map(|w| w / 3.6),
            })
        })
        .collect();
    Ok(WeatherForecast {
        source: "dwd".into(),
        issued,
        points,
    })
}

#[async_trait]
impl WeatherSource for BrightSky {
    fn id(&self) -> &str {
        "dwd"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<WeatherForecast, Error> {
        let r = http.send(self.request(now)).await?;
        r.check()?;
        parse(&r.body, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"weather":[
            {"timestamp":"2026-11-30T10:00:00+00:00","solar":0.12,"temperature":4.0,"cloud_cover":75,"wind_speed":10.8},
            {"timestamp":"2026-11-30T11:00:00+00:00","solar":0.2,"temperature":5.0,"cloud_cover":50,"wind_speed":7.2}],"sources":[]}"#;
        let f = parse(body, "2026-11-30T09:00:00Z".parse().unwrap()).unwrap();
        assert_eq!(f.points.len(), 2);
        assert!((f.points[0].ghi - 120.0).abs() < 1e-9);
        assert_eq!(
            f.points[1].interval.start,
            "2026-11-30T10:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert!((f.points[1].wind.unwrap() - 2.0).abs() < 1e-9);
    }
}
