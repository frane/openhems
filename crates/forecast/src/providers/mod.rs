//! Weather and PV forecast services.

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::Http;
use openhems_model::PvParams;
use openhems_units::{Interval, Power};
use serde::{Deserialize, Serialize};

use crate::weather::WeatherForecast;
use crate::{Error, Forecast};

pub mod akkudoktor;
pub mod brightsky;
pub mod forecast_solar;
pub mod homeassistant;
pub mod open_meteo;
pub mod solarprognose;
pub mod solcast;

/// A weather service; its forecast goes through our PV and heat models.
#[async_trait]
pub trait WeatherSource: Send + Sync {
    fn id(&self) -> &str;
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<WeatherForecast, Error>;
    fn refresh(&self) -> Duration {
        Duration::from_secs(3600)
    }
}

/// A service that forecasts PV power directly.
#[async_trait]
pub trait PvSource: Send + Sync {
    fn id(&self) -> &str;
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error>;
    fn refresh(&self) -> Duration {
        Duration::from_secs(3600)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum WeatherConfig {
    /// Open-Meteo; `models` selects weather models (e.g. "icon_d2", "ecmwf_ifs025").
    OpenMeteo {
        #[serde(default)]
        models: Option<String>,
        #[serde(default)]
        api_key: Option<String>,
    },
    /// DWD MOSMIX via Bright Sky.
    Dwd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum PvConfig {
    ForecastSolar {
        #[serde(default)]
        api_key: Option<String>,
    },
    Solcast {
        api_key: String,
        /// Rooftop site resource ids (one per array as configured at the service).
        sites: Vec<String>,
    },
    /// pvnode (site id and API key); values are averages of the 15 minutes before each
    /// timestamp.
    Pvnode { site: String, api_key: String },
    /// Akkudoktor (no key; uses the arrays of the PV system).
    Akkudoktor,
    /// Solarprognose.de project (access token; item and id select a plant or module).
    Solarprognose {
        token: String,
        #[serde(default)]
        item: Option<String>,
        #[serde(default)]
        id: Option<String>,
    },
    /// Victron VRM installation forecast (site id and access token).
    Vrm { site: String, token: String },
    /// The solar forecasts of the Home Assistant energy dashboard.
    HomeAssistant { url: String, token: String },
    /// Any JSON API with PV power in W (use `scale` for kW).
    Json {
        #[serde(flatten)]
        spec: Box<openhems_tariff::series::SeriesSpec>,
    },
}

/// A separate outdoor temperature forecast that replaces the weather service's temperature
/// (for heat pump planning).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum TemperatureConfig {
    /// pvnode (site id and API key), 15-minute values.
    Pvnode { site: String, api_key: String },
    /// Any JSON API with temperatures in °C.
    Json {
        #[serde(flatten)]
        spec: Box<openhems_tariff::series::SeriesSpec>,
    },
}

impl TemperatureConfig {
    pub fn spec(&self) -> openhems_tariff::series::SeriesSpec {
        match self {
            Self::Pvnode { site, api_key } => openhems_tariff::series::SeriesSpec {
                url: format!(
                    "https://api.pvnode.com/v2/forecast/{site}?include=weather&forecast_days=2&past_days=0&timezone=utc"
                ),
                headers: [("Authorization".to_string(), format!("Bearer {api_key}"))].into(),
                items: "/values".into(),
                start: "/timestamp".into(),
                value: "/temp".into(),
                scale: 1.0,
                step_minutes: 15,
                ..Default::default()
            },
            Self::Json { spec } => (**spec).clone(),
        }
    }

    /// Fetches the temperatures and writes them into the weather forecast; intervals the
    /// temperature source does not cover keep the weather service's value.
    pub async fn apply(&self, http: &dyn Http, now: Timestamp, w: &mut WeatherForecast) -> Result<(), Error> {
        let rows = openhems_tariff::series::fetch(&self.spec(), http, now)
            .await
            .map_err(|e| Error::Parse(e.to_string()))?;
        overlay_temperature(w, &rows);
        Ok(())
    }
}

/// Replaces each weather point's temperature by the time-weighted mean of the rows.
pub fn overlay_temperature(w: &mut WeatherForecast, rows: &[(Interval, f64)]) {
    for p in &mut w.points {
        let (mut sum, mut d) = (0.0, 0.0);
        for (iv, c) in rows {
            if let Some(i) = iv.intersection(&p.interval) {
                let s = i.duration().as_secs_f64();
                sum += c * s;
                d += s;
            }
        }
        if d > 0.0 {
            p.temperature = openhems_units::Temperature::celsius(sum / d);
        }
    }
}

/// PV power forecast from a JSON series.
pub struct JsonPv {
    pub id: String,
    pub spec: openhems_tariff::series::SeriesSpec,
}

#[async_trait]
impl PvSource for JsonPv {
    fn id(&self) -> &str {
        &self.id
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Power>, Error> {
        let rows = openhems_tariff::series::fetch(&self.spec, http, now)
            .await
            .map_err(|e| Error::Parse(e.to_string()))?;
        let pts = rows
            .into_iter()
            .filter(|(iv, _)| iv.end > now)
            .map(|(iv, w)| crate::ForecastPoint::new(iv, Power::watts(w.max(0.0))))
            .collect();
        Ok(Forecast::new(self.id.clone(), now, pts))
    }
}

impl WeatherConfig {
    pub fn build(&self, latitude: f64, longitude: f64) -> Box<dyn WeatherSource> {
        match self {
            Self::OpenMeteo { models, api_key } => Box::new(open_meteo::OpenMeteo {
                latitude,
                longitude,
                models: models.clone(),
                api_key: api_key.clone(),
            }),
            Self::Dwd => Box::new(brightsky::BrightSky { latitude, longitude }),
        }
    }
}

impl PvConfig {
    pub fn build(&self, latitude: f64, longitude: f64, pv: &PvParams) -> Box<dyn PvSource> {
        match self {
            Self::ForecastSolar { api_key } => Box::new(forecast_solar::ForecastSolar {
                latitude,
                longitude,
                arrays: pv.arrays.clone(),
                api_key: api_key.clone(),
                inverter_limit: pv.inverter_limit,
            }),
            Self::Solcast { api_key, sites } => Box::new(solcast::Solcast {
                api_key: api_key.clone(),
                sites: sites.clone(),
            }),
            Self::Pvnode { site, api_key } => Box::new(JsonPv {
                id: "pvnode".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: format!(
                        "https://api.pvnode.com/v2/forecast/{site}?forecast_days=2&past_days=0&timezone=utc"
                    ),
                    headers: [("Authorization".to_string(), format!("Bearer {api_key}"))].into(),
                    items: "/values".into(),
                    filter: None,
                    start: "/timestamp".into(),
                    end: None,
                    value: "/pv_power".into(),
                    scale: 1.0,
                    step_minutes: 15,
                    time_is_end: true,
                    ..Default::default()
                },
            }),
            Self::Akkudoktor => Box::new(akkudoktor::Akkudoktor {
                latitude,
                longitude,
                arrays: pv.arrays.clone(),
                inverter_limit: pv.inverter_limit,
            }),
            Self::Solarprognose { token, item, id } => Box::new(solarprognose::Solarprognose {
                token: token.clone(),
                item: item.clone(),
                id: id.clone(),
            }),
            // Energy per hour in Wh at the hour start, which is the mean power in W.
            Self::Vrm { site, token } => Box::new(JsonPv {
                id: "vrm".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: format!(
                        "https://vrmapi.victronenergy.com/v2/installations/{site}/stats?start={{hour_unix}}&end={{in_7d_unix}}&interval=hours&type=forecast"
                    ),
                    headers: [("X-Authorization".to_string(), format!("Token {token}"))].into(),
                    items: "/records/solar_yield_forecast".into(),
                    start: "/0".into(),
                    value: "/1".into(),
                    scale: 1.0,
                    step_minutes: 60,
                    ..Default::default()
                },
            }),
            Self::HomeAssistant { url, token } => Box::new(homeassistant::HomeAssistant {
                url: url.clone(),
                token: token.clone(),
            }),
            Self::Json { spec } => Box::new(JsonPv {
                id: "json_pv".into(),
                spec: (**spec).clone(),
            }),
        }
    }
}

/// Intervals from start instants (see the tariff crate for the same rule).
pub fn intervals_from_starts(starts: &[Timestamp], fallback: Duration) -> Vec<Interval> {
    let mut steps: Vec<i64> = starts
        .windows(2)
        .map(|w| w[1].as_second() - w[0].as_second())
        .filter(|d| *d > 0)
        .collect();
    steps.sort_unstable();
    let typical = steps
        .get(steps.len() / 2)
        .map_or(fallback, |s| Duration::from_secs(*s as u64));
    starts
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let end = starts.get(i + 1).copied().filter(|n| {
                n > s && Duration::from_secs((n.as_second() - s.as_second()) as u64) <= typical * 2
            });
            Interval::new(
                *s,
                end.unwrap_or_else(|| openhems_units::interval::add(*s, typical)),
            )
        })
        .collect()
}

/// Intervals that *end* at the given instants (values averaged over the preceding period).
pub fn intervals_from_ends(ends: &[Timestamp], fallback: Duration) -> Vec<Interval> {
    let mut steps: Vec<i64> = ends
        .windows(2)
        .map(|w| w[1].as_second() - w[0].as_second())
        .filter(|d| *d > 0)
        .collect();
    steps.sort_unstable();
    let typical = steps
        .get(steps.len() / 2)
        .map_or(fallback, |s| Duration::from_secs(*s as u64));
    ends.iter()
        .map(|e| Interval::new(openhems_units::interval::sub(*e, typical), *e))
        .collect()
}
