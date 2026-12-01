//! OMIE, the Iberian day-ahead market: Spanish and Portuguese prices per quarter hour from
//! OMIE's public text file of the current period (`INT_PBC_EV_H_ACUM.TXT`).
//!
//! Data rows: `DD/MM/YYYY;period;price ES;price PT;…` with a decimal comma in EUR/MWh. The
//! periods count quarter hours from midnight Spanish time (92, 96 or 100 a day).

use async_trait::async_trait;
use openhems_http::{Http, Request};
use openhems_units::{Calendar, Interval, Price};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Omie {
    portugal: bool,
    cal: Calendar,
}

impl Omie {
    pub fn new(country: &str) -> Self {
        Self {
            portugal: country.eq_ignore_ascii_case("pt"),
            cal: Calendar::named("Europe/Madrid").expect("tz"),
        }
    }
}

pub fn parse(text: &str, portugal: bool, cal: &Calendar) -> Vec<PricePoint> {
    let col = if portugal { 3 } else { 2 };
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.trim().split(';').collect();
        if f.len() <= col {
            continue;
        }
        let d: Vec<&str> = f[0].split('/').collect();
        if d.len() != 3 {
            continue;
        }
        let (Ok(day), Ok(period), Ok(eur_mwh)) = (
            format!("{}-{}-{}", d[2], d[1], d[0]).parse::<jiff::civil::Date>(),
            f[1].trim().parse::<i64>(),
            f[col].trim().replace(',', ".").parse::<f64>(),
        ) else {
            continue;
        };
        if period < 1 {
            continue;
        }
        let s = cal.day_start(day).as_second() + (period - 1) * 900;
        let (Ok(a), Ok(b)) = (
            jiff::Timestamp::from_second(s),
            jiff::Timestamp::from_second(s + 900),
        ) else {
            continue;
        };
        out.push(PricePoint::new(Interval::new(a, b), Price::per_mwh(eur_mwh)));
    }
    out.sort_by_key(|p| p.interval.start);
    out.dedup_by_key(|p| p.interval.start);
    out
}

#[async_trait]
impl PriceProvider for Omie {
    fn id(&self) -> &str {
        "omie"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        let r = http
            .send(Request::get(
                "https://www.omie.es/sites/default/files/dados/NUEVA_SECCION/INT_PBC_EV_H_ACUM.TXT",
            ))
            .await?;
        r.check()?;
        // The file is Latin-1; only ASCII matters here.
        let text = String::from_utf8_lossy(&r.body);
        Ok(clip(parse(&text, self.portugal, &self.cal), w))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spanish_and_portuguese_columns() {
        let cal = openhems_units::Calendar::named("Europe/Madrid").unwrap();
        let t = "OMIE - Mercado de electricidad;\r\nFecha;Periodo;Precio ES;Precio PT;\r\n01/12/2026;1;95,50;96,10;\r\n01/12/2026;2;90,00;91,00;\r\n";
        let es = super::parse(t, false, &cal);
        assert_eq!(es.len(), 2);
        assert_eq!(es[0].interval.start.to_string(), "2026-11-30T23:00:00Z");
        assert!((es[0].price.as_per_kwh() - 0.0955).abs() < 1e-9);
        assert!((super::parse(t, true, &cal)[1].price.as_per_kwh() - 0.091).abs() < 1e-9);
    }
}
