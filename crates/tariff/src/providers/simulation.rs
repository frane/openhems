//! Day-ahead prices for the simulated household: a plausible market day without any
//! outside service, so the simulation and the public demo plan without the internet.
//!
//! Every day has a cheap night, a morning and an evening peak and a dip at midday when
//! the sun floods the market. How deep and high these are varies from day to day, the
//! same for everyone on that day. Like the real market, tomorrow's prices appear at 13:00.

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use openhems_http::Http;
use openhems_units::{Interval, Price, Quality};

use super::{Error, PriceKind, PriceProvider, clip};
use crate::curve::{PriceCurve, PricePoint};

pub struct Simulation {
    tz: TimeZone,
}

impl Simulation {
    pub fn new(timezone: &str) -> Self {
        Self {
            tz: TimeZone::get(timezone).unwrap_or(TimeZone::UTC),
        }
    }

    /// Quarter-hour prices of the local days `first` to `last`, both included.
    pub fn days(&self, first: jiff::civil::Date, last: jiff::civil::Date) -> Result<PriceCurve, Error> {
        let mut points = Vec::new();
        let mut d = first;
        while d <= last {
            let start = d
                .to_zoned_datetime(self.tz.clone())
                .map_err(Error::parse)?
                .timestamp();
            let next = d
                .tomorrow()
                .map_err(Error::parse)?
                .to_zoned_datetime(self.tz.clone())
                .map_err(Error::parse)?
                .timestamp();
            let day = d
                .to_zoned_datetime(TimeZone::UTC)
                .map_err(Error::parse)?
                .timestamp()
                .as_second()
                / 86_400;
            let mut t = start;
            while t < next {
                let e = Timestamp::from_second(t.as_second() + 900).map_err(Error::parse)?;
                let lt = t.to_zoned_datetime(self.tz.clone());
                let hour = f64::from(lt.hour()) + f64::from(lt.minute()) / 60.0;
                let mut p = PricePoint::new(
                    Interval::new(t, e),
                    Price::per_kwh(price_at(day, hour, d.month())),
                );
                p.quality = Quality::Measured;
                points.push(p);
                t = e;
            }
            d = d.tomorrow().map_err(Error::parse)?;
        }
        Ok(PriceCurve::new(points))
    }
}

/// A number in [0, 1) that stays the same for a day.
fn day_noise(day: i64, salt: u64) -> f64 {
    let mut x = (day as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// Spot price in EUR/kWh at a local hour of the day.
pub fn price_at(day: i64, hour: f64, month: i8) -> f64 {
    let bell = |center: f64, width: f64| (-((hour - center) / width).powi(2)).exp();
    // Summer brings more sun at midday, winter higher evenings.
    let summer = (1.0 - ((f64::from(month) - 6.5) / 6.0).abs()).clamp(0.0, 1.0);
    let base = 0.085 + 0.03 * day_noise(day, 1);
    let morning = (0.025 + 0.03 * day_noise(day, 2)) * bell(8.0, 1.4);
    let evening = (0.05 + 0.06 * day_noise(day, 3) + 0.03 * (1.0 - summer)) * bell(19.0, 1.8);
    let night = -0.025 * bell(3.5, 2.2);
    let solar = -(0.02 + 0.09 * summer) * (0.5 + day_noise(day, 4)) * bell(13.0, 2.3);
    let quarter = 0.004 * ((hour * 4.0).fract() - 0.5);
    base + morning + evening + night + solar + quarter
}

#[async_trait]
impl PriceProvider for Simulation {
    fn id(&self) -> &str {
        "simulation"
    }
    fn kind(&self) -> PriceKind {
        PriceKind::Spot
    }
    async fn fetch(&self, _http: &dyn Http, w: Interval) -> Result<PriceCurve, Error> {
        // The window runs from a day before now; prices exist up to the end of today, and
        // of tomorrow from 13:00 on.
        let now = Timestamp::from_second(w.start.as_second() + 86_400).map_err(Error::parse)?;
        let local = now.to_zoned_datetime(self.tz.clone());
        let today = local.date();
        let last = if local.hour() >= 13 {
            today.tomorrow().map_err(Error::parse)?
        } else {
            today
        };
        let first = w.start.to_zoned_datetime(self.tz.clone()).date();
        Ok(clip(self.days(first, last)?.points().to_vec(), w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_of_a_day() {
        let (day, month) = (20_500, 6);
        let night = price_at(day, 3.0, month);
        let noon = price_at(day, 13.0, month);
        let evening = price_at(day, 19.0, month);
        assert!(evening > night && evening > noon, "{night} {noon} {evening}");
        assert!((0.0..0.4).contains(&evening));
        assert_eq!(price_at(day, 19.0, month), price_at(day, 19.0, month));
    }

    #[tokio::test]
    async fn tomorrow_from_one_o_clock() {
        let sim = Simulation::new("Europe/Berlin");
        let http = openhems_http::ScriptedHttp::new();
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let window = |now: Timestamp| {
            Interval::new(
                Timestamp::from_second(now.as_second() - 86_400).unwrap(),
                Timestamp::from_second(now.as_second() + 2 * 86_400).unwrap(),
            )
        };
        let morning = sim
            .fetch(&http, window(at("2026-12-02T08:00:00Z")))
            .await
            .unwrap();
        let afternoon = sim
            .fetch(&http, window(at("2026-12-02T13:00:00Z")))
            .await
            .unwrap();
        let end = |c: &PriceCurve| c.span().unwrap().end;
        assert_eq!(end(&morning), at("2026-12-02T23:00:00Z"));
        assert_eq!(end(&afternoon), at("2026-12-03T23:00:00Z"));
    }
}
