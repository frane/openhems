//! Price sources: day-ahead markets and supplier APIs.
//!
//! Each provider builds requests and parses responses as plain functions, so parsing is
//! tested against recorded payloads; fetching goes through [`openhems_http::Http`].

use core::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use openhems_http::Http;
use openhems_units::Interval;
use serde::{Deserialize, Serialize};

use crate::curve::{PriceCurve, PricePoint};
use crate::invoice::Invoice;

pub mod amber;
pub mod awattar;
pub mod elering;
pub mod energi_data_service;
pub mod energy_charts;
pub mod entsoe;
pub mod json;
pub mod kraken;
pub mod nomos;
pub mod nordpool;
pub mod octopus;
pub mod omie;
pub mod ostrom;
pub mod pun;
pub mod simulation;
pub mod smard;
pub mod smartenergy;
pub mod stekker;
pub mod tibber;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Http(#[from] openhems_http::Error),
    #[error("unexpected response: {0}")]
    Parse(String),
    #[error("configuration: {0}")]
    Config(String),
}

impl Error {
    pub fn parse(e: impl core::fmt::Display) -> Self {
        Error::Parse(e.to_string())
    }
}

/// What a provider's prices contain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceKind {
    /// Wholesale day-ahead price, net of VAT, without grid fees and levies.
    Spot,
    /// Complete end-customer price (gross).
    AllIn,
}

#[async_trait]
pub trait PriceProvider: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> PriceKind;
    /// Prices covering `w` as far as published.
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error>;
    /// Invoices, for providers that are also the supplier.
    async fn invoices(&self, _http: &dyn Http) -> Result<Vec<Invoice>, Error> {
        Ok(Vec::new())
    }
    /// Suggested refresh interval.
    fn refresh(&self) -> Duration {
        Duration::from_secs(3600)
    }
}

/// Provider configuration (one entry in the config file).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ProviderConfig {
    Awattar {
        #[serde(default = "de")]
        country: String,
    },
    EnergyCharts {
        #[serde(default = "de_lu")]
        zone: String,
    },
    Entsoe {
        token: String,
        #[serde(default = "de_lu")]
        zone: String,
    },
    Tibber {
        token: String,
        #[serde(default)]
        home: Option<String>,
    },
    Octopus {
        product: String,
        tariff: String,
    },
    /// Nord Pool day-ahead (area code such as "SE3", "NO1", "FI", "DK1"; currency EUR, SEK, NOK, DKK).
    NordPool {
        area: String,
        #[serde(default = "eur")]
        currency: String,
    },
    /// Energi Data Service (Denmark, DK1 or DK2).
    EnergiDataService {
        area: String,
    },
    /// Elering (ee, lv, lt, fi).
    Elering {
        country: String,
    },
    /// smartENERGY (Austria).
    SmartEnergy,
    /// Made-up day-ahead prices for the simulated household (no outside service).
    Simulation {
        #[serde(default = "berlin")]
        timezone: String,
    },
    /// Amber Electric (Australia): API token and site id.
    Amber {
        token: String,
        site: String,
    },
    /// Localvolts (Australia): API key, partner id, NMI and circuit.
    Localvolts {
        token: String,
        partner: String,
        nmi: String,
        #[serde(default = "e1")]
        channel: String,
    },
    /// REE ESIOS (Spain): PVPC by default (indicator 1001), region "Península",
    /// "Canarias", "Baleares", "Ceuta" or "Melilla".
    Esios {
        token: String,
        #[serde(default = "pvpc")]
        indicator: u32,
        #[serde(default = "peninsula")]
        region: String,
    },
    /// Polish market price RCE from PSE (15-minute day-ahead price for net billing).
    PseRce,
    /// EKZ dynamic tariff (Switzerland), e.g. "400D".
    Ekz {
        tariff: String,
    },
    /// Groupe E dynamic tariff (Switzerland).
    GroupeE,
    /// Any JSON API: URL, item array, start/end/value pointers, unit.
    /// OMIE Iberian day-ahead prices (ES or PT).
    Omie {
        #[serde(default = "es")]
        country: String,
    },
    /// Octopus Energy Germany (Kraken account).
    OctopusDe {
        email: String,
        password: String,
        account: String,
    },
    /// Octopus Energy Italy (Kraken account).
    OctopusIt {
        email: String,
        password: String,
        account: String,
    },
    /// Stekker market prices and forecast (EPEX zones, e.g. NL, BE, DE-LU).
    Stekker {
        #[serde(default = "nl_upper")]
        region: String,
    },
    /// Italian day-ahead market: PUN or a zone (NORD, CNOR, CSUD, SUD, CALA, SICI, SARD).
    Pun {
        #[serde(default = "pun_zone")]
        zone: String,
    },
    /// Ostrom (DE) dynamic tariff: client credentials from the developer portal.
    Ostrom {
        client_id: String,
        client_secret: String,
        #[serde(default)]
        contract: Option<String>,
    },
    /// Frank Energie (NL); `market` for the market price instead of the all-in price.
    FrankEnergie {
        #[serde(default)]
        market: bool,
    },
    /// EWS Schönau Ökostrom dynamisch (API key).
    Ews {
        token: String,
    },
    /// SMARD (Bundesnetzagentur) day-ahead prices: DE-LU, AT, BE, NL or CZ.
    Smard {
        #[serde(default = "de_lu")]
        zone: String,
    },
    /// Corrently market prices for a German postcode.
    Corrently {
        zip: String,
    },
    /// Stadtwerke Haßfurt haStrom FLEX (`pro` for FLEX PRO): all-in hourly prices.
    Hassfurt {
        #[serde(default)]
        pro: bool,
    },
    /// Swisspower dynamic tariffs by metering code (access token).
    Swisspower {
        token: String,
        metering_code: String,
    },
    /// Primeo Energie NetzDynamisch (CH).
    Primeo {
        tariff: String,
    },
    /// CKW Home / Business dynamic (CH).
    Ckw {
        tariff: String,
    },
    /// BKW dynamic feed-in remuneration (CH).
    Bkw,
    AllInPower,
    EpexPredictor {
        url: String,
        region: String,
    },
    Spotty {
        #[serde(default = "spotty_type")]
        pricetype: String,
        contract: String,
    },
    Voltcast {
        zone: String,
        token: String,
    },
    /// energypriceforecast.eu and stroomprijsprognose.nl.
    EnergyPriceForecast {
        region: String,
        #[serde(default = "eur")]
        currency: String,
        #[serde(default)]
        token: Option<String>,
    },
    Lekker {
        token: String,
    },
    Elpriser {
        zone: String,
        #[serde(default = "local")]
        currency: String,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        gln: Option<String>,
    },
    /// epexprijzen.be / epexprijzen.nl.
    Epexprijzen {
        #[serde(default = "nl")]
        country: String,
        supplier: String,
        #[serde(default)]
        quarterly: bool,
        #[serde(default)]
        region: Option<String>,
    },
    Spotovaelektrina {
        #[serde(default = "czk")]
        currency: String,
    },
    Pstryk {
        token: String,
        #[serde(default)]
        prosumer: bool,
    },
    EnergyForecast {
        token: String,
        #[serde(default)]
        zone: Option<String>,
    },
    Enever {
        token: String,
        supplier: String,
        #[serde(default)]
        quarterly: bool,
    },
    Spotovyradar {
        token: String,
        #[serde(default)]
        final_price: bool,
    },
    Stromligning {
        token: String,
        supplier: String,
        #[serde(default)]
        product: Option<String>,
        #[serde(default)]
        group: Option<String>,
    },
    Json {
        #[serde(flatten)]
        spec: Box<crate::series::SeriesSpec>,
        #[serde(default)]
        unit: json::PriceUnit,
        #[serde(default = "all_in")]
        kind: PriceKind,
    },
    Nomos {
        client_id: String,
        client_secret: String,
        subscription: String,
        /// Also use the supplier's day-ahead forecast beyond published prices.
        #[serde(default)]
        forecast: bool,
    },
}

fn es() -> String {
    "ES".into()
}
fn nl_upper() -> String {
    "NL".into()
}
fn pun_zone() -> String {
    "PUN".into()
}
fn spotty_type() -> String {
    "energy".into()
}
fn local() -> String {
    "local".into()
}
fn nl() -> String {
    "nl".into()
}
fn czk() -> String {
    "CZK".into()
}

fn pvpc() -> u32 {
    1001
}
fn peninsula() -> String {
    "Península".into()
}
fn all_in() -> PriceKind {
    PriceKind::AllIn
}
fn eur() -> String {
    "EUR".into()
}
fn de() -> String {
    "de".into()
}
fn berlin() -> String {
    "Europe/Berlin".into()
}
fn de_lu() -> String {
    "DE-LU".into()
}

impl ProviderConfig {
    pub fn build(&self) -> Result<Box<dyn PriceProvider>, Error> {
        Ok(match self {
            Self::Awattar { country } => Box::new(awattar::Awattar::new(country)?),
            Self::EnergyCharts { zone } => Box::new(energy_charts::EnergyCharts::new(zone)),
            Self::Entsoe { token, zone } => Box::new(entsoe::Entsoe::new(token, zone)?),
            Self::Tibber { token, home } => Box::new(tibber::Tibber::new(token, home.clone())),
            Self::Octopus { product, tariff } => Box::new(octopus::Octopus::new(product, tariff)),
            Self::NordPool { area, currency } => Box::new(nordpool::NordPool::new(area, currency)),
            Self::EnergiDataService { area } => Box::new(energi_data_service::EnergiDataService::new(area)?),
            Self::Elering { country } => Box::new(elering::Elering::new(country)?),
            Self::SmartEnergy => Box::new(smartenergy::SmartEnergy),
            Self::Simulation { timezone } => Box::new(simulation::Simulation::new(timezone)),
            Self::Amber { token, site } => Box::new(amber::Amber::new(token, site)),
            Self::Esios {
                token,
                indicator,
                region,
            } => Box::new(json::JsonPrices::esios(token, *indicator, region)),
            Self::Ekz { tariff } => Box::new(json::JsonPrices::swiss(
                "ekz",
                format!(
                    "https://api.tariffs.ekz.ch/v1/tariffs?tariff_name=integrated_{tariff}&start_timestamp={{hour}}&end_timestamp={{in_48h}}"
                ),
            )),
            Self::PseRce => Box::new(json::JsonPrices::pse_rce()),
            Self::GroupeE => Box::new(json::JsonPrices::swiss(
                "groupe_e",
                "https://api.tariffs.groupe-e.ch/v2/tariffs?start_timestamp={hour}&end_timestamp={in_48h}"
                    .into(),
            )),
            Self::Omie { country } => Box::new(omie::Omie::new(country)),
            Self::OctopusDe {
                email,
                password,
                account,
            } => Box::new(kraken::Kraken::new(kraken::Country::De, email, password, account)),
            Self::OctopusIt {
                email,
                password,
                account,
            } => Box::new(kraken::Kraken::new(kraken::Country::It, email, password, account)),
            Self::Stekker { region } => Box::new(stekker::Stekker::new(region)),
            Self::Pun { zone } => Box::new(pun::Pun::new(zone)),
            Self::Ostrom {
                client_id,
                client_secret,
                contract,
            } => Box::new(ostrom::Ostrom::new(client_id, client_secret, contract.as_deref())),
            Self::FrankEnergie { market } => Box::new(json::JsonPrices::frank_energie(*market)),
            Self::Ews { token } => Box::new(json::JsonPrices::ews(token)),
            Self::Smard { zone } => Box::new(smard::Smard::new(zone)?),
            Self::Corrently { zip } => Box::new(json::JsonPrices::corrently(zip)),
            Self::Hassfurt { pro } => Box::new(json::JsonPrices::hassfurt(*pro)),
            Self::Swisspower { token, metering_code } => {
                Box::new(json::JsonPrices::swisspower(token, metering_code))
            }
            Self::Primeo { tariff } => Box::new(json::JsonPrices::swiss(
                "primeo",
                format!(
                    "https://tarife.primeo-energie.ch/api/v1/tariffs?tariff_type=integrated&tariff_name={tariff}&start_timestamp={{hour}}"
                ),
            )),
            Self::Ckw { tariff } => Box::new(json::JsonPrices::swiss(
                "ckw",
                format!(
                    "https://e-ckw-public-data.de-c1.eu1.cloudhub.io/api/v1/netzinformationen/energie/dynamische-preise?tariff_type=integrated&tariff_name={tariff}&start_timestamp={{yesterday}}T00:00:00Z&end_timestamp={{day_after}}T00:00:00Z"
                ),
            )),
            Self::Bkw => Box::new(json::JsonPrices::bkw()),
            Self::AllInPower => Box::new(json::JsonPrices::allinpower()),
            Self::EpexPredictor { url, region } => Box::new(json::JsonPrices::epex_predictor(url, region)),
            Self::Spotty { pricetype, contract } => Box::new(json::JsonPrices::spotty(pricetype, contract)),
            Self::Voltcast { zone, token } => Box::new(json::JsonPrices::voltcast(zone, token)),
            Self::EnergyPriceForecast {
                region,
                currency,
                token,
            } => Box::new(json::JsonPrices::energypriceforecast(
                region,
                currency,
                token.as_deref(),
            )),
            Self::Lekker { token } => Box::new(json::JsonPrices::lekker(token)),
            Self::Localvolts {
                token,
                partner,
                nmi,
                channel,
            } => Box::new(json::JsonPrices::localvolts(token, partner, nmi, channel)),
            Self::Elpriser {
                zone,
                currency,
                mode,
                gln,
            } => Box::new(json::JsonPrices::elpriser(
                zone,
                currency,
                mode.as_deref(),
                gln.as_deref(),
            )),
            Self::Epexprijzen {
                country,
                supplier,
                quarterly,
                region,
            } => Box::new(json::JsonPrices::epexprijzen(
                country,
                supplier,
                *quarterly,
                region.as_deref(),
            )),
            Self::Spotovaelektrina { currency } => Box::new(json::JsonPrices::spotovaelektrina(currency)),
            Self::Pstryk { token, prosumer } => Box::new(json::JsonPrices::pstryk(token, *prosumer)),
            Self::EnergyForecast { token, zone } => {
                Box::new(json::JsonPrices::energyforecast(token, zone.as_deref()))
            }
            Self::Enever {
                token,
                supplier,
                quarterly,
            } => Box::new(json::JsonPrices::enever(token, supplier, *quarterly)),
            Self::Spotovyradar { token, final_price } => {
                Box::new(json::JsonPrices::spotovyradar(token, *final_price))
            }
            Self::Stromligning {
                token,
                supplier,
                product,
                group,
            } => Box::new(json::JsonPrices::stromligning(
                token,
                supplier,
                product.as_deref(),
                group.as_deref(),
            )),
            Self::Json { spec, unit, kind } => Box::new(json::JsonPrices {
                id: "json".into(),
                spec: (**spec).clone(),
                unit: *unit,
                kind: *kind,
            }),
            Self::Nomos {
                client_id,
                client_secret,
                subscription,
                forecast,
            } => Box::new(nomos::Nomos::new(
                client_id,
                client_secret,
                subscription,
                *forecast,
            )),
        })
    }
}

/// Builds intervals from start instants: each ends where the next starts; the last one gets
/// the most common step (or `fallback`).
pub(crate) fn intervals_from_starts(starts: &[Timestamp], fallback: Duration) -> Vec<Interval> {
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
                n > s && {
                    let d = Duration::from_secs((n.as_second() - s.as_second()) as u64);
                    d <= typical * 2
                }
            });
            Interval::new(
                *s,
                end.unwrap_or_else(|| openhems_units::interval::add(*s, typical)),
            )
        })
        .collect()
}

/// Keeps the points overlapping `w`.
pub(crate) fn clip(points: Vec<PricePoint>, w: Interval) -> PriceCurve {
    PriceCurve::new(points.into_iter().filter(|p| p.interval.overlaps(&w)).collect())
}

fn e1() -> String {
    "E1".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_inference() {
        let s: Vec<Timestamp> = [
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:15:00Z",
            "2026-01-01T00:30:00Z",
        ]
        .iter()
        .map(|x| x.parse().unwrap())
        .collect();
        let i = intervals_from_starts(&s, Duration::from_secs(3600));
        assert_eq!(i[2].end, "2026-01-01T00:45:00Z".parse::<Timestamp>().unwrap());
    }

    #[test]
    fn config_builds() {
        let c: ProviderConfig =
            serde_json::from_str(r#"{"provider":"entsoe","token":"x","zone":"AT"}"#).unwrap();
        assert_eq!(c.build().unwrap().kind(), PriceKind::Spot);
        let c: ProviderConfig =
            serde_json::from_str(r#"{"provider":"entsoe","token":"x","zone":"XX"}"#).unwrap();
        assert!(c.build().is_err());
    }
}
