//! Prices from any JSON API (see [`crate::series`]), and the services built on it.

use async_trait::async_trait;
use openhems_http::Http;
use openhems_units::{Interval, Price};
use serde::{Deserialize, Serialize};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};
use crate::series::{self, SeriesSpec};

/// Unit of the values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PriceUnit {
    #[default]
    PerKwh,
    PerMwh,
    CentsPerKwh,
}

pub struct JsonPrices {
    pub id: String,
    pub spec: SeriesSpec,
    pub unit: PriceUnit,
    pub kind: PriceKind,
}

impl JsonPrices {
    pub fn points(&self, rows: Vec<(Interval, f64)>) -> Vec<PricePoint> {
        rows.into_iter()
            .map(|(iv, v)| {
                let p = match self.unit {
                    PriceUnit::PerKwh => Price::per_kwh(v),
                    PriceUnit::PerMwh => Price::per_mwh(v),
                    PriceUnit::CentsPerKwh => Price::per_kwh(v / 100.0),
                };
                PricePoint::new(iv, p)
            })
            .collect()
    }

    /// Spanish PVPC (or another indicator) from REE's ESIOS API (token).
    pub fn esios(token: &str, indicator: u32, region: &str) -> Self {
        Self {
            id: "esios".into(),
            spec: SeriesSpec {
                url: format!(
                    "https://api.esios.ree.es/indicators/{indicator}?start_date={{today}}T00:00&end_date={{tomorrow}}T23:59"
                ),
                headers: [
                    ("x-api-key".to_string(), token.to_string()),
                    (
                        "Accept".to_string(),
                        "application/json; application/vnd.esios-api-v1+json".to_string(),
                    ),
                ]
                .into(),
                items: "/indicator/values".into(),
                filter: Some(format!("geo_name={region}")),
                start: "/datetime_utc".into(),
                end: None,
                value: "/value".into(),
                scale: 1.0,
                step_minutes: 60,
                time_is_end: false,
                ..Default::default()
            },
            unit: PriceUnit::PerMwh,
            kind: PriceKind::AllIn,
        }
    }

    fn simple(
        id: &str,
        url: String,
        items: &str,
        start: &str,
        end: Option<&str>,
        value: &str,
        step: u32,
        unit: PriceUnit,
        kind: PriceKind,
    ) -> Self {
        Self {
            id: id.into(),
            spec: SeriesSpec {
                url,
                items: items.into(),
                start: start.into(),
                end: end.map(Into::into),
                value: value.into(),
                step_minutes: step,
                ..Default::default()
            },
            unit,
            kind,
        }
    }

    /// The `[{start, end, value}]` lists of services that publish in this shared format.
    pub fn listed(id: &str, url: String, kind: PriceKind) -> Self {
        Self::simple(
            id,
            url,
            "",
            "/start",
            Some("/end"),
            "/value",
            15,
            PriceUnit::PerKwh,
            kind,
        )
    }

    fn with_header(mut self, k: &str, v: String) -> Self {
        self.spec.headers.insert(k.into(), v);
        self
    }

    /// EWS Schönau dynamic green tariff: total price in ct/kWh per quarter hour.
    pub fn ews(token: &str) -> Self {
        let mut p = Self::simple(
            "ews",
            "https://api.ews-schoenau.de/v1/dynamicprices/EWS-OEKO-DYN".into(),
            "/today",
            "/startsAt",
            None,
            "/total",
            15,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        )
        .with_header("X-API-Key", token.into());
        p.spec.more_items = vec!["/tomorrow".into()];
        p
    }

    /// Corrently market prices (€/MWh) for a German postcode, quarter-hourly.
    pub fn corrently(zip: &str) -> Self {
        Self::simple(
            "corrently",
            format!(
                "https://api.corrently.io/v2.0/gsi/marketdata?zip={}&resolution=900",
                zip.trim()
            ),
            "/data",
            "/start_timestamp",
            Some("/end_timestamp"),
            "/marketprice",
            15,
            PriceUnit::PerMwh,
            PriceKind::Spot,
        )
    }

    /// Stadtwerke Haßfurt haStrom FLEX / FLEX PRO: hourly all-in prices in ct/kWh, local
    /// German time without offset.
    pub fn hassfurt(pro: bool) -> Self {
        let (path, value) = if pro {
            ("/flexpro", "/t_price_has_pro_incl_vat")
        } else {
            ("", "/t_price_has_incl_vat")
        };
        let mut p = Self::simple(
            "hassfurt",
            format!("http://eex.stwhas.de/api/spotprices{path}?start_date={{today}}&end_date={{day_after}}"),
            "/data",
            "/start_timestamp",
            Some("/end_timestamp"),
            value,
            60,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        );
        p.spec.timezone = Some("Europe/Berlin".into());
        p
    }

    /// Swisspower dynamic tariffs (CHF/kWh) by metering code.
    pub fn swisspower(token: &str, metering_code: &str) -> Self {
        let mut p = Self::swiss(
            "swisspower",
            format!(
                "https://portal.dynamische-stromtarife.ch/api/v2/metering_code?start_timestamp={{hour}}&end_timestamp={{in_48h}}&metering_code={}",
                metering_code.trim()
            ),
        )
        .with_header("Authorization", format!("Bearer {}", token.trim()));
        p.spec.value = "/integrated/0/value".into();
        p
    }

    /// All in Power (NL): parallel arrays of hourly times and prices.
    pub fn allinpower() -> Self {
        let mut p = Self::simple(
            "allinpower",
            "https://api.allinpower.nl/troodon/api/p/spot_market/prices/?product_type=ELK".into(),
            "",
            "",
            None,
            "",
            60,
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        );
        p.spec.columns = Some(("/timestamps".into(), "/prices".into()));
        p
    }

    /// EPEX Predictor (self-hosted or public instance): known and predicted prices.
    pub fn epex_predictor(base: &str, region: &str) -> Self {
        Self::simple(
            "epex_predictor",
            format!(
                "{}/prices?region={region}&unit=EUR_PER_KWH&timezone=UTC",
                base.trim_end_matches('/')
            ),
            "/prices",
            "/startsAt",
            None,
            "/total",
            15,
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        )
    }

    /// Spotty Energie (AT): price per quarter hour in ct/kWh for one contract.
    pub fn spotty(pricetype: &str, contract: &str) -> Self {
        Self::simple(
            "spotty",
            format!("https://i.spottyenergie.at/api/prices/{pricetype}/{contract}"),
            "",
            "/from",
            None,
            "/price",
            15,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        )
    }

    /// Voltcast: day-ahead forecast (median) per bidding zone in currency/MWh.
    pub fn voltcast(zone: &str, token: &str) -> Self {
        Self::simple(
            "voltcast",
            format!("https://voltcast.com/api/v1/forecasts/{zone}?horizon=48h"),
            "/data",
            "/target_start",
            None,
            "/p50",
            15,
            PriceUnit::PerMwh,
            PriceKind::Spot,
        )
        .with_header("Authorization", format!("Bearer {token}"))
    }

    /// energypriceforecast.eu (also stroomprijsprognose.nl): grid price with forecast.
    pub fn energypriceforecast(region: &str, currency: &str, token: Option<&str>) -> Self {
        let p = Self::listed(
            "energypriceforecast",
            format!(
                "https://api.energypriceforecast.eu/api/v1/evcc/tariff?country={region}&type=grid&currency={currency}&hours=72"
            ),
            PriceKind::AllIn,
        );
        match token {
            Some(t) if !t.is_empty() => p.with_header("Authorization", format!("Bearer {t}")),
            _ => p,
        }
    }

    /// Localvolts (AU): price of the chosen circuit (e.g. E1) per 5-minute interval in
    /// ct/kWh; times mark the interval end.
    pub fn localvolts(token: &str, partner: &str, nmi: &str, channel: &str) -> Self {
        let mut p = Self::simple(
            "localvolts",
            format!("https://api.localvolts.com/v2/customer/interval?NMI={nmi}&from=current&to=1day"),
            "",
            "/intervalEnd",
            None,
            "/flexUp",
            5,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        )
        .with_header("Authorization", format!("apikey {token}"))
        .with_header("partner", partner.into());
        p.spec.filter = Some(format!("circuit={channel}"));
        p.spec.time_is_end = true;
        p
    }

    /// lekker Energie (NL): prices in ct/kWh.
    pub fn lekker(token: &str) -> Self {
        Self::simple(
            "lekker",
            "https://api.lekker.energy/v1/energy-prices".into(),
            "",
            "/start",
            Some("/end"),
            "/value",
            60,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        )
        .with_header("X-API-Key", token.into())
        .with_header("Accept", "application/json".into())
    }

    /// elpriser.org: Nordic and other zones, optionally with grid tariff (DK, by GLN).
    pub fn elpriser(zone: &str, currency: &str, mode: Option<&str>, gln: Option<&str>) -> Self {
        let mut url = format!("https://elpriser.org/api/slots?zone={zone}&currency={currency}");
        if let Some(m) = mode.filter(|m| !m.is_empty()) {
            url.push_str(&format!("&mode={m}"));
        }
        if let Some(g) = gln.filter(|g| !g.is_empty()) {
            url.push_str(&format!("&gln={g}"));
        }
        Self::simple(
            "elpriser",
            url,
            "/slots",
            "/start",
            Some("/end"),
            "/price",
            15,
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        )
    }

    /// epexprijzen.be / epexprijzen.nl: today's and tomorrow's prices of a supplier.
    pub fn epexprijzen(country: &str, provider: &str, quarterly: bool, region: Option<&str>) -> Self {
        let interval = if quarterly { "quarterly" } else { "hourly" };
        let mut url = format!("https://epexprijzen.{country}/api/v1/prices/{provider}/{interval}");
        if let Some(r) = region.filter(|r| !r.is_empty()) {
            url.push_str(&format!("?region={r}"));
        }
        let mut p = Self::simple(
            "epexprijzen",
            url,
            "/today",
            "/t",
            None,
            "/price",
            if quarterly { 15 } else { 60 },
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        );
        p.spec.more_items = vec!["/tomorrow".into()];
        p
    }

    /// spotovaelektrina.cz (CZ): spot prices in the shared list format.
    pub fn spotovaelektrina(currency: &str) -> Self {
        Self::listed(
            "spotovaelektrina",
            format!(
                "https://spotovaelektrina.cz/api/v1/price/get-prices-evcc-{}",
                currency.to_lowercase()
            ),
            PriceKind::Spot,
        )
    }

    /// Pstryk (PL): gross prices of the account's meter, hourly.
    pub fn pstryk(token: &str, prosumer: bool) -> Self {
        let field = if prosumer {
            "price_prosumer_gross"
        } else {
            "price_gross"
        };
        Self::simple(
            "pstryk",
            "https://api.pstryk.pl/integrations/meter-data/unified-metrics/?metrics=pricing&resolution=hour&window_start={yesterday}T00:00:00Z&window_end={day_after}T23:00:00Z".into(),
            "/frames",
            "/start",
            Some("/end"),
            &format!("/metrics/pricing/{field}"),
            60,
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        )
        .with_header("Authorization", token.into())
        .with_header("Accept", "application/json".into())
    }

    /// energyforecast.de: total price with forecast, in ct/kWh.
    pub fn energyforecast(token: &str, zone: Option<&str>) -> Self {
        let mut url = format!("https://www.energyforecast.de/api/v2/forecast?token={token}");
        if let Some(z) = zone.filter(|z| !z.is_empty()) {
            url.push_str(&format!("&market_zone={z}"));
        }
        Self::simple(
            "energyforecast",
            url,
            "/data",
            "/start",
            Some("/end"),
            "/total_ct_kwh",
            60,
            PriceUnit::CentsPerKwh,
            PriceKind::AllIn,
        )
    }

    /// Enever (NL): today's and tomorrow's price of a supplier (`prijs<supplier>`).
    pub fn enever(token: &str, supplier: &str, quarterly: bool) -> Self {
        let res = if quarterly { "&resolution=15" } else { "" };
        let mut p = Self::simple(
            "enever",
            format!("https://enever.nl/apiv3/stroomprijs_vandaag.php?token={token}{res}"),
            "/data",
            "/datum",
            None,
            &format!("/prijs{supplier}"),
            if quarterly { 15 } else { 60 },
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        );
        p.spec.more_urls = vec![format!(
            "https://enever.nl/apiv3/stroomprijs_morgen.php?token={token}{res}"
        )];
        p
    }

    /// Spotový Radar (CZ): spot or final price with forecast.
    pub fn spotovyradar(token: &str, final_price: bool) -> Self {
        Self::simple(
            "spotovyradar",
            "https://spotovyradar.cz/api/v1/forecast?hours=72".into(),
            "/points",
            "/start",
            Some("/end"),
            if final_price { "/final" } else { "/spot" },
            15,
            PriceUnit::PerKwh,
            if final_price {
                PriceKind::AllIn
            } else {
                PriceKind::Spot
            },
        )
        .with_header("Authorization", format!("Bearer {token}"))
    }

    /// Strømligning (DK): consumption price of a supplier product, or the production price.
    pub fn stromligning(token: &str, supplier: &str, product: Option<&str>, group: Option<&str>) -> Self {
        let mut url = match product.filter(|p| !p.is_empty()) {
            Some(p) => format!("https://stromligning.dk/api/prices?supplierId={supplier}&productId={p}"),
            None => format!("https://stromligning.dk/api/prices/production?supplierId={supplier}"),
        };
        if let Some(g) = group.filter(|g| !g.is_empty()) {
            url.push_str(&format!("&customerGroupId={g}"));
        }
        url.push_str("&forecast=true&lean=true");
        Self::simple(
            "stromligning",
            url,
            "",
            "/date",
            None,
            "/price",
            60,
            PriceUnit::PerKwh,
            PriceKind::AllIn,
        )
        .with_header("Authorization", format!("Bearer {token}"))
    }

    /// Frank Energie (NL), GraphQL: all-in price, or the market price for export.
    pub fn frank_energie(market: bool) -> Self {
        let q = |day: &str| {
            serde_json::json!({
                "query": "query MarketPrices($date: String!, $resolution: PriceResolution!) { marketPrices(date: $date, resolution: $resolution) { electricityPrices { from till marketPrice allInPrice } } }",
                "variables": { "date": day, "resolution": "PT15M" }
            })
            .to_string()
        };
        let mut p = Self::simple(
            "frank_energie",
            "https://graphql.frankenergie.nl/".into(),
            "/data/marketPrices/electricityPrices",
            "/from",
            Some("/till"),
            if market { "/marketPrice" } else { "/allInPrice" },
            15,
            PriceUnit::PerKwh,
            if market { PriceKind::Spot } else { PriceKind::AllIn },
        );
        p.spec.body = Some(q("{today}"));
        p.spec.more_bodies = vec![q("{tomorrow}")];
        p
    }

    /// BKW (CH): dynamic feed-in remuneration.
    pub fn bkw() -> Self {
        let mut p = Self::swiss("bkw", "https://api.bkw.ch/api/dyntariffs/v1/tariffs".into());
        p.spec.value = "/feed_in/[unit=CHF_kWh]/value".into();
        p
    }

    /// PSE (Poland) RCE: `value[]` items with the end of each quarter hour in UTC
    /// (`dtime_utc`, `YYYY-MM-DD HH:MM:SS`) and the price in PLN/MWh (`rce_pln`).
    pub fn pse_rce() -> Self {
        Self {
            id: "pse_rce".into(),
            spec: SeriesSpec {
                url: "https://api.raporty.pse.pl/api/rce-pln?$filter=business_date%20ge%20%27{yesterday}%27"
                    .into(),
                headers: Default::default(),
                items: "/value".into(),
                filter: None,
                start: "/dtime_utc".into(),
                end: None,
                value: "/rce_pln".into(),
                scale: 1.0,
                step_minutes: 15,
                time_is_end: true,
                ..Default::default()
            },
            unit: PriceUnit::PerMwh,
            kind: PriceKind::Spot,
        }
    }

    /// Swiss dynamic tariffs with the common "integrated" price format (EKZ, Groupe E).
    pub fn swiss(id: &str, url: String) -> Self {
        Self {
            id: id.into(),
            spec: SeriesSpec {
                url,
                headers: Default::default(),
                items: "/prices".into(),
                filter: None,
                start: "/start_timestamp".into(),
                end: Some("/end_timestamp".into()),
                value: "/integrated/[unit=CHF_kWh]/value".into(),
                scale: 1.0,
                step_minutes: 15,
                time_is_end: false,
                ..Default::default()
            },
            unit: PriceUnit::PerKwh,
            kind: PriceKind::AllIn,
        }
    }
}

#[async_trait]
impl PriceProvider for JsonPrices {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> PriceKind {
        self.kind
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let rows = series::fetch(&self.spec, http, w.start).await?;
        Ok(clip(self.points(rows), w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_read_their_formats() {
        let p = JsonPrices::allinpower();
        let body = br#"{"timestamps":["2026-12-01T10:00:00.000+01:00","2026-12-01T11:00:00.000+01:00"],"prices":[0.21,0.25]}"#;
        let rows = series::parse(&p.spec, body).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0.start.to_string(), "2026-12-01T09:00:00Z");
        let p = JsonPrices::ews("k");
        let body = br#"{"today":[{"startsAt":"2026-12-01T10:00:00.000+0100","total":31.5}],"tomorrow":[{"startsAt":"2026-12-02T10:00:00.000+0100","total":29.0}]}"#;
        let pts = p.points(series::parse(&p.spec, body).unwrap());
        assert_eq!(pts.len(), 2);
        assert!((pts[0].price.as_per_kwh() - 0.315).abs() < 1e-9);
        let p = JsonPrices::swiss("ckw", "x".into());
        let body = br#"{"prices":[{"start_timestamp":"2026-12-01T10:00Z","end_timestamp":"2026-12-01T10:15Z","integrated":[{"unit":"CHF_kWh","value":0.3}]}]}"#;
        assert_eq!(series::parse(&p.spec, body).unwrap().len(), 1);
    }

    #[test]
    fn pse_rce_format() {
        let p = JsonPrices::pse_rce();
        let body = br#"{"value":[
            {"dtime":"2026-11-30 00:15:00","period":"00:00 - 00:15","rce_pln":731.39,"dtime_utc":"2026-11-29 23:15:00","business_date":"2026-11-30"},
            {"dtime":"2026-11-30 00:30:00","period":"00:15 - 00:30","rce_pln":785.43,"dtime_utc":"2026-11-29 23:30:00","business_date":"2026-11-30"}]}"#;
        let pts = p.points(series::parse(&p.spec, body).unwrap());
        assert_eq!(pts.len(), 2);
        // The first quarter hour starts at midnight local time (23:00 UTC).
        assert_eq!(pts[0].interval.start, "2026-11-29T23:00:00Z".parse().unwrap());
        assert!((pts[0].price.as_per_kwh() - 0.73139).abs() < 1e-9);
    }

    #[test]
    fn swiss_format() {
        let p = JsonPrices::swiss("ekz", "https://x".into());
        let body = br#"{"publication_timestamp":"2026-11-30T17:00:00+01:00","prices":[
            {"start_timestamp":"2026-11-30T10:00:00+01:00","end_timestamp":"2026-11-30T10:15:00+01:00",
             "integrated":[{"unit":"CHF_m","value":0.0},{"unit":"CHF_kWh","value":0.2731}]}]}"#;
        let pts = p.points(series::parse(&p.spec, body).unwrap());
        assert_eq!(pts.len(), 1);
        assert!((pts[0].price.as_cents_per_kwh() - 27.31).abs() < 1e-9);
        assert_eq!(
            pts[0].interval.end.as_second() - pts[0].interval.start.as_second(),
            900
        );
    }
}

#[cfg(test)]
mod localvolts_tests {
    #[test]
    fn circuit_and_interval_end() {
        let p = super::JsonPrices::localvolts("k", "p", "123", "E1");
        let b =
            br#"[{"circuit":"E1","intervalEnd":"2026-12-01T00:05:00Z","intervalDuration":"5","flexUp":31.5},
            {"circuit":"B1","intervalEnd":"2026-12-01T00:05:00Z","intervalDuration":"5","flexUp":9.0}]"#;
        let r = openhems_tariff_parse(&p, b);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0.start.to_string(), "2026-12-01T00:00:00Z");
        assert!((r[0].1 - 31.5).abs() < 1e-9);
    }

    #[test]
    fn corrently_hassfurt_swisspower() {
        let c = super::JsonPrices::corrently("69168");
        let b = br#"{"object":"list","data":[{"start_timestamp":1716328800000,"end_timestamp":1716329700000,"marketprice":80.5,"unit":"Eur/MWh"}]}"#;
        let r = openhems_tariff_parse(&c, b);
        assert_eq!(r.len(), 1);
        assert!((c.points(r)[0].price.as_per_kwh() - 0.0805).abs() < 1e-9);

        let h = super::JsonPrices::hassfurt(true);
        assert!(h.spec.url.contains("/flexpro?start_date="));
        let b = br#"{"object":"list","data":[{"start_timestamp":"2024-05-22 00:00:00","end_timestamp":"2024-05-22 01:00:00","t_price_has_pro_incl_vat":25.58,"unit":"ct/kWh"}]}"#;
        let r = openhems_tariff_parse(&h, b);
        // 00:00 in Berlin (summer time) is 22:00 UTC the day before.
        assert_eq!(r[0].0.start.to_string(), "2024-05-21T22:00:00Z");
        assert!((h.points(r)[0].price.as_per_kwh() - 0.2558).abs() < 1e-9);

        let s = super::JsonPrices::swisspower("t", "CH123");
        assert_eq!(s.spec.headers["Authorization"], "Bearer t");
        let b = br#"{"status":"ok","prices":[{"start_timestamp":"2024-05-22T00:00:00+02:00","end_timestamp":"2024-05-22T00:15:00+02:00","integrated":[{"value":0.2331,"unit":"CHF_kWh"}]}]}"#;
        let r = openhems_tariff_parse(&s, b);
        assert!((r[0].1 - 0.2331).abs() < 1e-9);
    }

    fn openhems_tariff_parse(p: &super::JsonPrices, b: &[u8]) -> Vec<(openhems_units::Interval, f64)> {
        crate::series::parse(&p.spec, b).unwrap()
    }
}
