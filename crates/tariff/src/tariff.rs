//! The tariff model and how it turns market prices into what the household pays.

use core::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use openhems_units::{Calendar, Interval, Money, Price, Quality};
use serde::{Deserialize, Serialize};

use crate::curve::{Components, PriceCurve, PricePoint};

/// A time window in local wall-clock time, optionally restricted to weekdays, months and a
/// validity period. `to` before `from` wraps past midnight; `00:00`–`00:00` is the whole day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub price: Price,
    pub from: String,
    pub to: String,
    /// ISO weekdays 1 = Monday … 7 = Sunday; empty = every day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weekdays: Vec<u8>,
    /// Months 1–12; empty = all year.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub months: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<Date>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<Date>,
}

fn hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 24 && m < 60 && h * 60 + m <= 1440).then_some(h * 60 + m)
}

impl Window {
    pub fn validate(&self) -> Result<(), String> {
        hhmm(&self.from).ok_or_else(|| format!("bad time `{}`", self.from))?;
        hhmm(&self.to).ok_or_else(|| format!("bad time `{}`", self.to))?;
        if self.weekdays.iter().any(|d| !(1..=7).contains(d)) {
            return Err("weekdays must be 1..=7".into());
        }
        if self.months.iter().any(|m| !(1..=12).contains(m)) {
            return Err("months must be 1..=12".into());
        }
        Ok(())
    }

    pub fn applies(&self, t: Timestamp, cal: &Calendar) -> bool {
        let z = cal.zoned(t);
        let date = z.date();
        if self.valid_from.is_some_and(|d| date < d) || self.valid_until.is_some_and(|d| date > d) {
            return false;
        }
        if !self.months.is_empty() && !self.months.contains(&(z.month() as u8)) {
            return false;
        }
        let (Some(from), Some(to)) = (hhmm(&self.from), hhmm(&self.to)) else {
            return false;
        };
        let minute = z.hour() as u16 * 60 + z.minute() as u16;
        let wd = z.weekday().to_monday_one_offset() as u8;
        let day_ok = |d: u8| self.weekdays.is_empty() || self.weekdays.contains(&d);
        if from == to || (from == 0 && to == 1440) {
            return day_ok(wd);
        }
        if from < to {
            day_ok(wd) && from <= minute && minute < to
        } else if minute >= from {
            // Evening part belongs to today.
            day_ok(wd)
        } else if minute < to {
            // Morning part belongs to the window that started yesterday.
            day_ok(if wd == 1 { 7 } else { wd - 1 })
        } else {
            false
        }
    }
}

/// A price by local time of use: the first matching window wins, else the default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub default: Price,
    #[serde(default)]
    pub windows: Vec<Window>,
}

impl Schedule {
    pub fn flat(p: Price) -> Self {
        Self {
            default: p,
            windows: Vec::new(),
        }
    }

    pub fn price_at(&self, t: Timestamp, cal: &Calendar) -> Price {
        self.windows
            .iter()
            .find(|w| w.applies(t, cal))
            .map_or(self.default, |w| w.price)
    }
}

/// How the energy part of the price is formed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EnergyPrice {
    Fixed {
        price: Price,
    },
    TimeOfUse {
        schedule: Schedule,
    },
    /// Day-ahead market price × factor + markup (dynamic tariffs). The market price is
    /// always net of VAT.
    Spot {
        #[serde(default = "one")]
        factor: f64,
        #[serde(default)]
        markup: Price,
    },
    /// The supplier publishes complete end-customer prices (grid fees, levies and VAT
    /// included); the configured components only serve as a fallback and for the breakdown.
    AllIn {
        /// Used when the supplier's prices are not available.
        #[serde(default)]
        fallback: Option<Price>,
    },
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    Day,
    Month,
    Year,
}

/// A fixed fee (base price, meter fee …).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fee {
    pub name: String,
    pub amount: Money,
    pub per: Period,
}

/// What exported energy earns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExportPrice {
    Fixed {
        price: Price,
    },
    Spot {
        #[serde(default = "one")]
        factor: f64,
        #[serde(default)]
        markup: Price,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportTariff {
    #[serde(flatten)]
    pub price: ExportPrice,
    /// No remuneration while the market price is negative.
    #[serde(default)]
    pub zero_when_spot_negative: bool,
}

/// A supply contract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tariff {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "eur")]
    pub currency: String,
    /// VAT rate as a fraction (0.19). Zero for businesses that reclaim VAT.
    #[serde(default)]
    pub vat: f64,
    /// Whether configured prices and fees include VAT.
    #[serde(default = "yes")]
    pub prices_include_vat: bool,
    pub energy: EnergyPrice,
    /// Network charges per kWh (time-variable where the operator offers it).
    #[serde(default)]
    pub grid_fee: Option<Schedule>,
    /// Taxes, levies and surcharges per kWh.
    #[serde(default)]
    pub levies: Option<Price>,
    #[serde(default)]
    pub fees: Vec<Fee>,
    #[serde(default)]
    pub export: Option<ExportTariff>,
}

fn default_name() -> String {
    "Tariff".into()
}
fn eur() -> String {
    "EUR".into()
}
fn yes() -> bool {
    true
}

impl Tariff {
    pub fn fixed(price: Price) -> Self {
        Self {
            name: default_name(),
            currency: eur(),
            vat: 0.0,
            prices_include_vat: true,
            energy: EnergyPrice::Fixed { price },
            grid_fee: None,
            levies: None,
            fees: Vec::new(),
            export: None,
        }
    }

    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if !(0.0..1.0).contains(&self.vat) {
            errs.push(format!("vat {} must be a fraction like 0.19", self.vat));
        }
        let mut windows: Vec<&Window> = self.grid_fee.iter().flat_map(|s| &s.windows).collect();
        if let EnergyPrice::TimeOfUse { schedule } = &self.energy {
            windows.extend(&schedule.windows);
        }
        for w in windows {
            if let Err(e) = w.validate() {
                errs.push(e);
            }
        }
        errs
    }

    pub fn needs_spot(&self) -> bool {
        matches!(self.energy, EnergyPrice::Spot { .. })
            || matches!(
                self.export.as_ref().map(|e| &e.price),
                Some(ExportPrice::Spot { .. })
            )
            || self.export.as_ref().is_some_and(|e| e.zero_when_spot_negative)
    }

    pub fn is_all_in(&self) -> bool {
        matches!(self.energy, EnergyPrice::AllIn { .. })
    }

    /// Converts a configured price to net.
    fn net(&self, p: Price) -> Price {
        if self.prices_include_vat {
            p * (1.0 / (1.0 + self.vat))
        } else {
            p
        }
    }

    /// Converts a configured fee to gross.
    fn gross_money(&self, m: Money) -> Money {
        if self.prices_include_vat {
            m
        } else {
            m * (1.0 + self.vat)
        }
    }

    /// The import price at `t` with its components. `spot` is the net market price,
    /// `all_in` the supplier's complete price, if known.
    pub fn import_price(
        &self,
        t: Timestamp,
        cal: &Calendar,
        spot: Option<Price>,
        all_in: Option<Price>,
    ) -> Option<(Price, Components)> {
        let grid = self.grid_fee.as_ref().map(|s| self.net(s.price_at(t, cal)));
        let levies = self.levies.map(|p| self.net(p));
        let energy = match &self.energy {
            EnergyPrice::Fixed { price } => self.net(*price),
            EnergyPrice::TimeOfUse { schedule } => self.net(schedule.price_at(t, cal)),
            EnergyPrice::Spot { factor, markup } => spot? * *factor + self.net(*markup),
            EnergyPrice::AllIn { fallback } => {
                // Total is given; derive the energy part from it for the breakdown.
                let total = all_in.or(*fallback)?;
                let net_total = total * (1.0 / (1.0 + self.vat));
                let energy = net_total - grid.unwrap_or_default() - levies.unwrap_or_default();
                let c = Components {
                    energy: Some(energy),
                    grid,
                    levies,
                    vat: Some(total - net_total),
                };
                return Some((total, c));
            }
        };
        let net = energy + grid.unwrap_or_default() + levies.unwrap_or_default();
        let vat = net * self.vat;
        Some((
            net + vat,
            Components {
                energy: Some(energy),
                grid,
                levies,
                vat: Some(vat),
            },
        ))
    }

    /// The export remuneration at `t`.
    pub fn export_price(&self, spot: Option<Price>) -> Option<Price> {
        let e = self.export.as_ref()?;
        if e.zero_when_spot_negative && spot.is_some_and(|s| s.raw() < 0.0) {
            return Some(Price::ZERO);
        }
        Some(match &e.price {
            ExportPrice::Fixed { price } => *price,
            ExportPrice::Spot { factor, markup } => spot? * *factor + *markup,
        })
    }

    /// The import price curve over `w` on a grid of `step`.
    pub fn import_curve(
        &self,
        w: Interval,
        step: Duration,
        cal: &Calendar,
        spot: Option<&PriceCurve>,
        all_in: Option<&PriceCurve>,
    ) -> PriceCurve {
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                let sp = spot.and_then(|c| c.mean_over(s));
                let ai = all_in.and_then(|c| c.mean_over(s));
                let (price, components) = self.import_price(s.start, cal, sp, ai)?;
                let quality = match &self.energy {
                    EnergyPrice::Spot { .. } => {
                        spot.and_then(|c| c.quality_over(s)).unwrap_or(Quality::Final)
                    }
                    EnergyPrice::AllIn { .. } => match ai {
                        Some(_) => all_in.and_then(|c| c.quality_over(s)).unwrap_or(Quality::Final),
                        None => Quality::Estimated,
                    },
                    _ => Quality::Final,
                };
                Some(PricePoint {
                    interval: s,
                    price,
                    components,
                    quality,
                })
            })
            .collect();
        PriceCurve::new(points)
    }

    /// The export price curve over `w`.
    pub fn export_curve(&self, w: Interval, step: Duration, spot: Option<&PriceCurve>) -> PriceCurve {
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                let sp = spot.and_then(|c| c.mean_over(s));
                let price = self.export_price(sp)?;
                let quality = spot.and_then(|c| c.quality_over(s)).unwrap_or(Quality::Final);
                Some(PricePoint {
                    interval: s,
                    price,
                    components: Components::default(),
                    quality,
                })
            })
            .collect();
        PriceCurve::new(points)
    }

    /// Fixed fees (gross) attributable to `w`, prorated by calendar day, month or year.
    pub fn fees_for(&self, w: Interval, cal: &Calendar) -> Money {
        let mut total = Money::ZERO;
        for f in &self.fees {
            let amount = self.gross_money(f.amount);
            let mut t = w.start;
            while t < w.end {
                let unit = match f.per {
                    Period::Day => cal.day(t),
                    Period::Month => cal.month(t),
                    Period::Year => cal.year(t),
                };
                let part = Interval::new(t, unit.end.min(w.end));
                total += amount * (part.duration().as_secs_f64() / unit.duration().as_secs_f64());
                t = part.end;
            }
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn cal() -> Calendar {
        Calendar::named("Europe/Berlin").unwrap()
    }

    fn module3() -> Schedule {
        // A typical time-variable grid fee: low at night, high in the evening.
        Schedule {
            default: Price::cents_per_kwh(10.0),
            windows: vec![
                Window {
                    price: Price::cents_per_kwh(2.0),
                    from: "22:00".into(),
                    to: "06:00".into(),
                    weekdays: vec![],
                    months: vec![],
                    valid_from: None,
                    valid_until: None,
                },
                Window {
                    price: Price::cents_per_kwh(18.0),
                    from: "17:00".into(),
                    to: "20:00".into(),
                    weekdays: vec![],
                    months: vec![1, 2, 3, 10, 11, 12],
                    valid_from: None,
                    valid_until: None,
                },
            ],
        }
    }

    #[test]
    fn windows_wrap_midnight() {
        let s = module3();
        let c = cal();
        // 23:30 local (22:30Z in winter)
        assert_eq!(
            s.price_at(ts("2026-11-30T22:30:00Z"), &c),
            Price::cents_per_kwh(2.0)
        );
        // 05:59 local
        assert_eq!(
            s.price_at(ts("2026-11-30T04:59:00Z"), &c),
            Price::cents_per_kwh(2.0)
        );
        // 18:00 local in November
        assert_eq!(
            s.price_at(ts("2026-11-30T17:00:00Z"), &c),
            Price::cents_per_kwh(18.0)
        );
        // 18:00 local in July: no high window
        assert_eq!(
            s.price_at(ts("2026-07-01T16:00:00Z"), &c),
            Price::cents_per_kwh(10.0)
        );
    }

    #[test]
    fn spot_tariff_breakdown() {
        let t = Tariff {
            name: "Dynamic".into(),
            currency: "EUR".into(),
            vat: 0.19,
            prices_include_vat: true,
            energy: EnergyPrice::Spot {
                factor: 1.0,
                markup: Price::cents_per_kwh(2.38),
            },
            grid_fee: Some(Schedule::flat(Price::cents_per_kwh(11.9))),
            levies: Some(Price::cents_per_kwh(5.95)),
            fees: vec![Fee {
                name: "Base".into(),
                amount: Money::units(12.0),
                per: Period::Month,
            }],
            export: Some(ExportTariff {
                price: ExportPrice::Fixed {
                    price: Price::cents_per_kwh(7.94),
                },
                zero_when_spot_negative: true,
            }),
        };
        let (p, c) = t
            .import_price(
                ts("2026-11-30T12:00:00Z"),
                &cal(),
                Some(Price::cents_per_kwh(10.0)),
                None,
            )
            .unwrap();
        // net: 10 + 2 + 10 + 5 = 27 ct; gross 32.13 ct
        assert!(
            (p.as_cents_per_kwh() - 32.13).abs() < 1e-9,
            "{}",
            p.as_cents_per_kwh()
        );
        assert!((c.grid.unwrap().as_cents_per_kwh() - 10.0).abs() < 1e-9);
        assert!(
            t.import_price(ts("2026-11-30T12:00:00Z"), &cal(), None, None)
                .is_none()
        );
        assert_eq!(
            t.export_price(Some(Price::cents_per_kwh(-1.0))),
            Some(Price::ZERO)
        );
        assert_eq!(
            t.export_price(Some(Price::cents_per_kwh(5.0))),
            Some(Price::cents_per_kwh(7.94))
        );
        // November has 30 days: 10 days are a third of the fee
        let w = Interval::new(ts("2026-11-09T23:00:00Z"), ts("2026-11-19T23:00:00Z"));
        assert!((t.fees_for(w, &cal()).amount() - 4.0).abs() < 1e-9);
        assert!(t.needs_spot());
    }

    #[test]
    fn all_in_breakdown() {
        let mut t = Tariff::fixed(Price::ZERO);
        t.vat = 0.19;
        t.energy = EnergyPrice::AllIn { fallback: None };
        t.grid_fee = Some(Schedule::flat(Price::cents_per_kwh(11.9)));
        let (p, c) = t
            .import_price(
                ts("2026-11-30T12:00:00Z"),
                &cal(),
                None,
                Some(Price::cents_per_kwh(35.7)),
            )
            .unwrap();
        assert_eq!(p, Price::cents_per_kwh(35.7));
        assert!((c.energy.unwrap().as_cents_per_kwh() - 20.0).abs() < 1e-9);
        assert!((c.vat.unwrap().as_cents_per_kwh() - 5.7).abs() < 1e-9);
    }

    #[test]
    fn toml_config() {
        let t: Tariff = toml::from_str(
            r#"
            vat = 0.19
            [energy]
            type = "spot"
            markup = 0.0238
            [grid_fee]
            default = 0.119
            [[grid_fee.windows]]
            price = 0.02
            from = "22:00"
            to = "06:00"
            [[fees]]
            name = "Base"
            amount = 12.0
            per = "month"
            [export]
            type = "fixed"
            price = 0.0794
            "#,
        )
        .unwrap();
        assert!(t.validate().is_empty());
        assert_eq!(t.grid_fee.unwrap().windows.len(), 1);
    }
}
