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

/// National Grid ESO Carbon Intensity API (Great Britain, no key); regional with a postcode
/// district (e.g. "RG10").
pub struct UkCarbonIntensity {
    pub postcode: Option<String>,
}

#[derive(Deserialize)]
struct UkItem {
    from: String,
    to: String,
    intensity: UkIntensity,
}

#[derive(Deserialize)]
struct UkIntensity {
    forecast: Option<f64>,
    #[serde(default)]
    actual: Option<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum UkBody {
    Regional { data: UkRegion },
    National { data: Vec<UkItem> },
}

#[derive(Deserialize)]
struct UkRegion {
    data: Vec<UkItem>,
}

fn uk_time(s: &str) -> Result<Timestamp, Error> {
    // "2026-11-30T10:00Z": no seconds.
    let full = if s.len() == 17 {
        format!("{}:00Z", &s[..16])
    } else {
        s.to_owned()
    };
    full.parse().map_err(Error::parse)
}

pub fn parse_uk(body: &[u8], issued: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
    let items = match serde_json::from_slice::<UkBody>(body).map_err(Error::parse)? {
        UkBody::Regional { data } => data.data,
        UkBody::National { data } => data,
    };
    let mut pts = Vec::new();
    for i in items {
        let Some(v) = i.intensity.actual.or(i.intensity.forecast) else {
            continue;
        };
        pts.push(ForecastPoint::new(
            Interval::new(uk_time(&i.from)?, uk_time(&i.to)?),
            Co2Intensity::grams_per_kwh(v),
        ));
    }
    Ok(Forecast::new("uk_carbon_intensity", issued, pts))
}

#[async_trait]
impl CarbonSource for UkCarbonIntensity {
    fn id(&self) -> &str {
        "uk_carbon_intensity"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
        let from = now.strftime("%Y-%m-%dT%H:%MZ").to_string();
        let url = match &self.postcode {
            Some(pc) => {
                format!("https://api.carbonintensity.org.uk/regional/intensity/{from}/fw48h/postcode/{pc}")
            }
            None => format!("https://api.carbonintensity.org.uk/intensity/{from}/fw48h"),
        };
        let r = http
            .send(Request::get(url).header("Accept", "application/json"))
            .await?;
        r.check()?;
        parse_uk(&r.body, now)
    }
}

/// Corrently GrünstromIndex (Germany, by postcode, no key): forecast of the CO₂ intensity
/// of the regional mix.
pub struct Corrently {
    pub zip: String,
}

#[derive(Deserialize)]
struct CoBody {
    forecast: Vec<CoItem>,
}

#[derive(Deserialize)]
struct CoItem {
    #[serde(rename = "timeStamp")]
    time_stamp: i64,
    co2_g_standard: Option<f64>,
}

pub fn parse_corrently(body: &[u8], issued: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
    let b: CoBody = serde_json::from_slice(body).map_err(Error::parse)?;
    let items: Vec<(Timestamp, Option<f64>)> = b
        .forecast
        .iter()
        .map(|i| Timestamp::from_millisecond(i.time_stamp).map(|t| (t, i.co2_g_standard)))
        .collect::<Result<_, _>>()
        .map_err(Error::parse)?;
    let starts: Vec<Timestamp> = items.iter().map(|(t, _)| *t).collect();
    let ivs = intervals_from_starts(&starts, core::time::Duration::from_secs(3600));
    let pts = ivs
        .into_iter()
        .zip(items)
        .filter_map(|(iv, (_, v))| Some(ForecastPoint::new(iv, Co2Intensity::grams_per_kwh(v?))))
        .collect();
    Ok(Forecast::new("corrently", issued, pts))
}

#[async_trait]
impl CarbonSource for Corrently {
    fn id(&self) -> &str {
        "corrently"
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
        let r = http
            .send(Request::get("https://api.corrently.io/v2.0/gsi/prediction").query(&[("zip", &self.zip)]))
            .await?;
        r.check()?;
        parse_corrently(&r.body, now)
    }
}

/// Carbon intensity source (one entry in the config file).
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum CarbonConfig {
    /// Energy-Charts (Germany and neighbours, no key).
    EnergyCharts {
        #[serde(default = "de")]
        country: String,
    },
    /// Electricity Maps (worldwide, API key).
    ElectricityMaps { token: String, zone: String },
    /// Carbon Intensity API (Great Britain, optional postcode district for regional values).
    UkCarbonIntensity {
        #[serde(default)]
        postcode: Option<String>,
    },
    /// Corrently GrünstromIndex (Germany, by postcode).
    Corrently { zip: String },
    /// Energinet CO₂ emission forecast (Denmark, DK1 or DK2), 5-minute values.
    Energinet { area: String },
    /// Green Grid Compass CO₂ intensity forecast (European zones, e.g. "DE", "NL").
    GreenGridCompass { zone: String },
    /// Any JSON API with values in g/kWh.
    /// NED (NL): emission factor of the Dutch grid with forecast (API key).
    Ned { token: String },
    /// Fingrid (FI): current emission factor of consumption (API key).
    Fingrid { token: String },
    /// Spotový Radar (CZ): CO2 forecast (API key).
    Spotovyradar { token: String },
    /// energypriceforecast.eu / stroomprijsprognose.nl: CO2 forecast by bidding zone.
    EnergyPriceForecast {
        region: String,
        #[serde(default)]
        token: Option<String>,
    },
    Json {
        #[serde(flatten)]
        spec: Box<openhems_tariff::series::SeriesSpec>,
    },
}

/// CO₂ intensity from a JSON series.
pub struct JsonCarbon {
    pub id: String,
    pub spec: openhems_tariff::series::SeriesSpec,
}

#[async_trait]
impl CarbonSource for JsonCarbon {
    fn id(&self) -> &str {
        &self.id
    }
    async fn forecast(&self, http: &dyn Http, now: Timestamp) -> Result<Forecast<Co2Intensity>, Error> {
        let rows = openhems_tariff::series::fetch(&self.spec, http, now)
            .await
            .map_err(|e| Error::Parse(e.to_string()))?;
        let pts = rows
            .into_iter()
            .filter(|(iv, _)| iv.end > now)
            .map(|(iv, v)| ForecastPoint::new(iv, Co2Intensity::grams_per_kwh(v)))
            .collect();
        Ok(Forecast::new(self.id.clone(), now, pts))
    }
}

fn series(
    url: String,
    items: &str,
    start: &str,
    value: &str,
    step: u32,
) -> openhems_tariff::series::SeriesSpec {
    openhems_tariff::series::SeriesSpec {
        url,
        headers: Default::default(),
        items: items.into(),
        filter: None,
        start: start.into(),
        end: None,
        value: value.into(),
        scale: 1.0,
        step_minutes: step,
        time_is_end: false,
        ..Default::default()
    }
}

fn de() -> String {
    "de".into()
}

impl CarbonConfig {
    pub fn build(&self) -> Box<dyn CarbonSource> {
        match self {
            Self::EnergyCharts { country } => Box::new(EnergyChartsCo2 {
                country: country.clone(),
            }),
            Self::ElectricityMaps { token, zone } => Box::new(ElectricityMaps {
                token: token.clone(),
                zone: zone.clone(),
            }),
            Self::UkCarbonIntensity { postcode } => Box::new(UkCarbonIntensity {
                postcode: postcode.clone(),
            }),
            Self::Corrently { zip } => Box::new(Corrently { zip: zip.clone() }),
            Self::Energinet { area } => Box::new(JsonCarbon {
                id: "energinet_co2".into(),
                spec: series(
                    format!(
                        "https://api.energidataservice.dk/dataset/CO2EmisProg?filter=%7B%22PriceArea%22:%5B%22{}%22%5D%7D&start=now-PT15M&sort=Minutes5UTC%20asc",
                        area.to_ascii_uppercase()
                    ),
                    "/records",
                    "/Minutes5UTC",
                    "/CO2Emission",
                    5,
                ),
            }),
            Self::GreenGridCompass { zone } => Box::new(JsonCarbon {
                id: "green_grid_compass".into(),
                spec: series(
                    format!(
                        "https://explore.traxes.io/explore/greengrid-compass/v1/co2-intensity-forecast?zone={zone}&start={{today}}T00:00:00Z&end={{day_after}}T23:00:00Z"
                    ),
                    "/measurements/0/measurementValues",
                    "/timestamp",
                    "/value",
                    60,
                ),
            }),
            // Emission factor in kg/kWh.
            Self::Ned { token } => Box::new(JsonCarbon {
                id: "ned".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: "https://api.ned.nl/v1/utilizations?point=0&type=27&granularity=4&granularitytimezone=0&classification=1&activity=1&validfrom[strictly_before]={day_after}&validfrom[after]={today}".into(),
                    headers: [
                        ("X-AUTH-TOKEN".to_string(), token.clone()),
                        ("Accept".to_string(), "application/json".to_string()),
                    ]
                    .into(),
                    end: Some("/validto".into()),
                    scale: 1000.0,
                    ..series(String::new(), "/hydra:member", "/validfrom", "/emissionfactor", 60)
                },
            }),
            // Dataset 265: emission factor of consumption, gCO2/kWh, every 3 minutes.
            Self::Fingrid { token } => Box::new(JsonCarbon {
                id: "fingrid".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: "https://data.fingrid.fi/api/datasets/265/data/latest".into(),
                    headers: [("x-api-key".to_string(), token.clone())].into(),
                    end: Some("/endTime".into()),
                    ..series(String::new(), "", "/startTime", "/value", 3)
                },
            }),
            Self::Spotovyradar { token } => Box::new(JsonCarbon {
                id: "spotovyradar_co2".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: "https://spotovyradar.cz/api/v1/co2?hours=72".into(),
                    headers: [("Authorization".to_string(), format!("Bearer {token}"))].into(),
                    end: Some("/end".into()),
                    ..series(String::new(), "/points", "/start", "/co2", 60)
                },
            }),
            Self::EnergyPriceForecast { region, token } => Box::new(JsonCarbon {
                id: "energypriceforecast_co2".into(),
                spec: openhems_tariff::series::SeriesSpec {
                    url: format!(
                        "https://api.energypriceforecast.eu/api/v1/evcc/tariff?country={region}&type=co2&hours=120"
                    ),
                    headers: token
                        .iter()
                        .filter(|t| !t.is_empty())
                        .map(|t| ("Authorization".to_string(), format!("Bearer {t}")))
                        .collect(),
                    end: Some("/end".into()),
                    ..series(String::new(), "", "/start", "/value", 15)
                },
            }),
            Self::Json { spec } => Box::new(JsonCarbon {
                id: "json_co2".into(),
                spec: (**spec).clone(),
            }),
        }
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

    #[test]
    fn ned_and_fingrid_series() {
        use openhems_tariff::series::parse;
        let ned = CarbonConfig::Ned { token: "k".into() };
        let built = ned.build();
        assert_eq!(built.id(), "ned");
        let spec = series(
            String::new(),
            "/hydra:member",
            "/validfrom",
            "/emissionfactor",
            60,
        );
        let spec = openhems_tariff::series::SeriesSpec {
            end: Some("/validto".into()),
            scale: 1000.0,
            ..spec
        };
        let b = br#"{"hydra:member":[{"validfrom":"2026-12-01T10:00:00+00:00","validto":"2026-12-01T11:00:00+00:00","emissionfactor":0.312}]}"#;
        let r = parse(&spec, b).unwrap();
        assert!((r[0].1 - 312.0).abs() < 1e-9);
        let fg = openhems_tariff::series::SeriesSpec {
            end: Some("/endTime".into()),
            ..series(String::new(), "", "/startTime", "/value", 3)
        };
        let b = br#"{"datasetId":265,"startTime":"2026-12-01T10:00:00.000Z","endTime":"2026-12-01T10:03:00.000Z","value":95.2}"#;
        assert_eq!(parse(&fg, b).unwrap()[0].1, 95.2);
    }

    #[test]
    fn parses_uk_and_corrently() {
        let now: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let national = br#"{"data":[{"from":"2026-11-30T10:00Z","to":"2026-11-30T10:30Z","intensity":{"forecast":180,"actual":null,"index":"moderate"}},
            {"from":"2026-11-30T10:30Z","to":"2026-11-30T11:00Z","intensity":{"forecast":172,"index":"moderate"}}]}"#;
        let f = parse_uk(national, now).unwrap();
        assert_eq!(f.points.len(), 2);
        assert_eq!(f.points[1].p50, Co2Intensity::grams_per_kwh(172.0));
        let regional = br#"{"data":{"regionid":12,"shortname":"South England","postcode":"RG10","data":[
            {"from":"2026-11-30T10:00Z","to":"2026-11-30T10:30Z","intensity":{"forecast":95,"index":"low"},"generationmix":[]}]}}"#;
        assert_eq!(parse_uk(regional, now).unwrap().points.len(), 1);
        let co = br#"{"forecast":[{"epochtime":1796032800,"eevalue":61,"co2_g_standard":310,"co2_g_oekostrom":120,"timeStamp":1796032800000},
            {"epochtime":1796036400,"eevalue":64,"co2_g_standard":295,"timeStamp":1796036400000}],"location":{"zip":"69168"}}"#;
        let f = parse_corrently(co, now).unwrap();
        assert_eq!(f.points.len(), 2);
        assert_eq!(f.points[0].interval.end, f.points[1].interval.start);
        let c: CarbonConfig =
            serde_json::from_str(r#"{"provider":"uk_carbon_intensity","postcode":"RG10"}"#).unwrap();
        assert_eq!(c.build().id(), "uk_carbon_intensity");
    }

    #[test]
    fn energinet_preset() {
        let c = CarbonConfig::Energinet { area: "dk1".into() };
        assert_eq!(c.build().id(), "energinet_co2");
        let spec = series("u".into(), "/records", "/Minutes5UTC", "/CO2Emission", 5);
        let body = br#"{"records":[{"Minutes5UTC":"2026-11-30T10:00:00","Minutes5DK":"2026-11-30T11:00:00","PriceArea":"DK1","CO2Emission":112.0},
            {"Minutes5UTC":"2026-11-30T10:05:00","PriceArea":"DK1","CO2Emission":118.0}]}"#;
        let r = openhems_tariff::series::parse(&spec, body).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[1].0.end.as_second() - r[1].0.start.as_second(), 300);
    }
}
