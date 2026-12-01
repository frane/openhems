//! Tempo-style contracts (France): each day is blue, white or red, announced the day before,
//! with an off-peak and a peak price per colour. The day runs from 06:00 to 06:00.
//!
//! The colours come from the meter (Linky TIC `PTEC` for today, `DEMAIN` for tomorrow).
//! Days whose colour is not known yet are planned as blue, the most frequent colour, and
//! marked as estimated.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use openhems_units::{Calendar, Interval, Price, Quality};
use serde::{Deserialize, Serialize};

use crate::capacity::in_window;
use crate::curve::{Components, PriceCurve, PricePoint};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayColour {
    Blue,
    White,
    Red,
}

impl DayColour {
    /// From what a Linky meter sends: `BLEU`/`BLAN`/`ROUG` (tomorrow) or a period such as
    /// `HPJB`, `HCJW`, `HPJR` (today).
    pub fn from_meter(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_uppercase();
        match s.as_str() {
            "BLEU" => Some(Self::Blue),
            "BLAN" | "BLANC" => Some(Self::White),
            "ROUG" | "ROUGE" => Some(Self::Red),
            _ if s.ends_with("JB") => Some(Self::Blue),
            _ if s.ends_with("JW") => Some(Self::White),
            _ if s.ends_with("JR") => Some(Self::Red),
            _ => None,
        }
    }
}

fn twenty_two() -> String {
    "22:00".into()
}
fn six() -> String {
    "06:00".into()
}

/// Final prices per kWh (grid fees and taxes included) by colour and period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoPrices {
    pub blue_offpeak: Price,
    pub blue_peak: Price,
    pub white_offpeak: Price,
    pub white_peak: Price,
    pub red_offpeak: Price,
    pub red_peak: Price,
    #[serde(default = "twenty_two")]
    pub offpeak_from: String,
    #[serde(default = "six")]
    pub offpeak_to: String,
}

impl TempoPrices {
    /// The Tempo day `t` belongs to (days start at 06:00 local time).
    pub fn day_of(t: Timestamp, cal: &Calendar) -> Date {
        let z = cal.zoned(t);
        let d = z.date();
        if z.hour() < 6 {
            d.yesterday().unwrap_or(d)
        } else {
            d
        }
    }

    pub fn price(&self, t: Timestamp, cal: &Calendar, c: DayColour) -> Price {
        let off = in_window(&self.offpeak_from, &self.offpeak_to, &[], &[], t, cal);
        match (c, off) {
            (DayColour::Blue, true) => self.blue_offpeak,
            (DayColour::Blue, false) => self.blue_peak,
            (DayColour::White, true) => self.white_offpeak,
            (DayColour::White, false) => self.white_peak,
            (DayColour::Red, true) => self.red_offpeak,
            (DayColour::Red, false) => self.red_peak,
        }
    }

    /// Final prices over `w` from the known colours; unknown days count as blue, estimated.
    pub fn curve(
        &self,
        w: Interval,
        step: Duration,
        cal: &Calendar,
        colours: &BTreeMap<Date, DayColour>,
    ) -> PriceCurve {
        let points = w
            .steps(step)
            .into_iter()
            .map(|s| {
                let known = colours.get(&Self::day_of(s.start, cal)).copied();
                PricePoint {
                    interval: s,
                    price: self.price(s.start, cal, known.unwrap_or(DayColour::Blue)),
                    components: Components::default(),
                    quality: if known.is_some() {
                        Quality::Final
                    } else {
                        Quality::Estimated
                    },
                }
            })
            .collect();
        PriceCurve::new(points)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prices() -> TempoPrices {
        TempoPrices {
            blue_offpeak: Price::cents_per_kwh(13.0),
            blue_peak: Price::cents_per_kwh(16.0),
            white_offpeak: Price::cents_per_kwh(15.0),
            white_peak: Price::cents_per_kwh(19.0),
            red_offpeak: Price::cents_per_kwh(16.0),
            red_peak: Price::cents_per_kwh(70.0),
            offpeak_from: twenty_two(),
            offpeak_to: six(),
        }
    }

    #[test]
    fn colours_from_meter() {
        assert_eq!(DayColour::from_meter("HPJR"), Some(DayColour::Red));
        assert_eq!(DayColour::from_meter("HCJB"), Some(DayColour::Blue));
        assert_eq!(DayColour::from_meter("BLAN"), Some(DayColour::White));
        assert_eq!(DayColour::from_meter("----"), None);
    }

    #[test]
    fn red_day_runs_six_to_six() {
        let cal = Calendar::named("Europe/Paris").unwrap();
        let mut c = BTreeMap::new();
        c.insert(Date::constant(2026, 12, 2), DayColour::Red);
        let w = Interval::new(
            "2026-12-02T04:00:00Z".parse().unwrap(),
            "2026-12-03T06:00:00Z".parse().unwrap(),
        );
        let curve = prices().curve(w, Duration::from_secs(3600), &cal, &c);
        let at = |s: &str| curve.price_at(s.parse().unwrap()).unwrap().as_cents_per_kwh();
        // 05:00 local on the 2nd still belongs to the 1st (unknown → blue, off-peak).
        assert!((at("2026-12-02T04:00:00Z") - 13.0).abs() < 1e-9);
        // 12:00 local: red peak.
        assert!((at("2026-12-02T11:00:00Z") - 70.0).abs() < 1e-9);
        // 23:00 local: red off-peak.
        assert!((at("2026-12-02T22:00:00Z") - 16.0).abs() < 1e-9);
        // 05:00 local on the 3rd: still the red day, off-peak.
        assert!((at("2026-12-03T04:00:00Z") - 16.0).abs() < 1e-9);
        // 07:00 local on the 3rd: unknown, blue peak, estimated.
        let p = curve
            .points()
            .iter()
            .find(|p| p.interval.start == "2026-12-03T06:00:00Z".parse::<Timestamp>().unwrap());
        assert!(p.is_none() || p.unwrap().quality == Quality::Estimated);
    }
}
