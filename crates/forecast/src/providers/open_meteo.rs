//! Open-Meteo: global weather models, free for non-commercial use (key for commercial).

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::Temperature;
use serde::Deserialize;

use super::{WeatherSource, intervals_from_ends};
use crate::Error;
use crate::weather::{WeatherForecast, WeatherPoint};

pub struct OpenMeteo {
    pub latitude: f64,
    pub longitude: f64,
    pub models: Option<String>,
    pub api_key: Option<String>,
}

const VARS: &str = "shortwave_radiation,direct_normal_irradiance,diffuse_radiation,temperature_2m,cloud_cover,wind_speed_10m";

impl OpenMeteo {
    pub fn request(&self) -> Request {
        let host = if self.api_key.is_some() {
            "customer-api.open-meteo.com"
        } else {
            "api.open-meteo.com"
        };
        let mut q: Vec<(&str, String)> = vec![
            ("latitude", format!("{:.4}", self.latitude)),
            ("longitude", format!("{:.4}", self.longitude)),
            ("minutely_15", VARS.into()),
            ("forecast_days", "3".into()),
            ("past_minutely_15", "8".into()),
            ("timeformat", "unixtime".into()),
            ("wind_speed_unit", "ms".into()),
        ];
        if let Some(m) = &self.models {
            q.push(("models", m.clone()));
        }
        if let Some(k) = &self.api_key {
            q.push(("apikey", k.clone()));
        }
        let pairs: Vec<(&str, &str)> = q.iter().map(|(k, v)| (*k, v.as_str())).collect();
        Request::get(format!("https://{host}/v1/forecast")).query(&pairs)
    }
}

#[derive(Deserialize)]
struct Body {
    minutely_15: Block,
}

#[derive(Deserialize)]
struct Block {
    time: Vec<i64>,
    shortwave_radiation: Vec<Option<f64>>,
    #[serde(default)]
    direct_normal_irradiance: Vec<Option<f64>>,
    #[serde(default)]
    diffuse_radiation: Vec<Option<f64>>,
    temperature_2m: Vec<Option<f64>>,
    #[serde(default)]
    cloud_cover: Vec<Option<f64>>,
    #[serde(default)]
    wind_speed_10m: Vec<Option<f64>>,
}

pub fn parse(body: &[u8], issued: Timestamp) -> Result<WeatherForecast, Error> {
    let b: Body = serde_json::from_slice(body).map_err(Error::parse)?;
    let m = b.minutely_15;
    let ends: Vec<Timestamp> = m
        .time
        .iter()
        .map(|s| Timestamp::from_second(*s))
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    // Radiation is the mean over the preceding 15 minutes.
    let ivs = intervals_from_ends(&ends, Duration::from_secs(900));
    let g = |v: &Vec<Option<f64>>, i: usize| v.get(i).copied().flatten();
    let points = ivs
        .into_iter()
        .enumerate()
        .filter_map(|(i, iv)| {
            Some(WeatherPoint {
                interval: iv,
                ghi: g(&m.shortwave_radiation, i)?,
                dni: g(&m.direct_normal_irradiance, i),
                dhi: g(&m.diffuse_radiation, i),
                temperature: Temperature::celsius(g(&m.temperature_2m, i)?),
                cloud_cover: g(&m.cloud_cover, i).map(|c| c / 100.0),
                wind: g(&m.wind_speed_10m, i),
            })
        })
        .collect();
    Ok(WeatherForecast {
        source: "open_meteo".into(),
        issued,
        points,
    })
}

#[async_trait]
impl WeatherSource for OpenMeteo {
    fn id(&self) -> &str {
        "open_meteo"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<WeatherForecast, Error> {
        let r = http.send(self.request()).await?;
        r.check()?;
        parse(&r.body, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let body = br#"{"latitude":52.5,"longitude":13.4,"minutely_15":{
            "time":[1796032800,1796033700],
            "shortwave_radiation":[120.0,140.0],"direct_normal_irradiance":[50.0,60.0],"diffuse_radiation":[100.0,110.0],
            "temperature_2m":[3.1,null],"cloud_cover":[80,90],"wind_speed_10m":[2.0,3.0]}}"#;
        let f = parse(body, "2026-11-30T09:00:00Z".parse().unwrap()).unwrap();
        assert_eq!(f.points.len(), 1);
        assert_eq!(
            f.points[0].interval.end,
            Timestamp::from_second(1796032800).unwrap()
        );
        assert_eq!(f.points[0].cloud_cover, Some(0.8));
        let r = OpenMeteo {
            latitude: 52.5,
            longitude: 13.4,
            models: Some("icon_d2".into()),
            api_key: None,
        }
        .request();
        assert!(
            r.url
                .starts_with("https://api.open-meteo.com/v1/forecast?latitude=52.5000")
        );
        assert!(r.url.contains("models=icon_d2"));
    }
}
