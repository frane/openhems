//! Weather forecasts as used by the PV and heat models.

use jiff::Timestamp;
use openhems_units::{Interval, Temperature};
use serde::{Deserialize, Serialize};

/// Mean weather over one interval.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherPoint {
    pub interval: Interval,
    /// Global horizontal irradiance, W/m² (mean over the interval).
    pub ghi: f64,
    /// Direct normal irradiance, if the source provides it.
    #[serde(default)]
    pub dni: Option<f64>,
    /// Diffuse horizontal irradiance, if the source provides it.
    #[serde(default)]
    pub dhi: Option<f64>,
    pub temperature: Temperature,
    /// Cloud cover 0–1.
    #[serde(default)]
    pub cloud_cover: Option<f64>,
    /// Wind speed at 10 m, m/s.
    #[serde(default)]
    pub wind: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherForecast {
    pub source: String,
    pub issued: Timestamp,
    pub points: Vec<WeatherPoint>,
}

impl WeatherForecast {
    pub fn at(&self, t: Timestamp) -> Option<&WeatherPoint> {
        self.points.iter().find(|p| p.interval.contains(t))
    }

    /// Mean outdoor temperature over `w` (time-weighted, partial coverage allowed).
    pub fn mean_temperature(&self, w: Interval) -> Option<Temperature> {
        let mut sum = 0.0;
        let mut d = 0.0;
        for p in &self.points {
            if let Some(i) = p.interval.intersection(&w) {
                let s = i.duration().as_secs_f64();
                sum += p.temperature.c() * s;
                d += s;
            }
        }
        (d > 0.0).then(|| Temperature::celsius(sum / d))
    }

    pub fn span(&self) -> Option<Interval> {
        Some(Interval::new(
            self.points.first()?.interval.start,
            self.points.last()?.interval.end,
        ))
    }
}
