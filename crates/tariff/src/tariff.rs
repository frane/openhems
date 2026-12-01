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

use crate::capacity::{CapacityCharge, PeakCost, hhmm, in_window};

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
        let date = cal.zoned(t).date();
        if self.valid_from.is_some_and(|d| date < d) || self.valid_until.is_some_and(|d| date > d) {
            return false;
        }
        in_window(&self.from, &self.to, &self.weekdays, &self.months, t, cal)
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
    /// Day colours announced the day before with final prices per colour and period
    /// (Tempo in France). The colour curve is passed in as the final price.
    Tempo {
        #[serde(flatten)]
        prices: crate::tempo::TempoPrices,
    },
    /// EJP days with a peak price (France).
    Ejp {
        #[serde(flatten)]
        prices: crate::tempo::EjpPrices,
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
    /// What feeding in costs per kWh (supplier or grid charges on export), subtracted from
    /// the remuneration.
    #[serde(default)]
    pub fee: Price,
}

/// How import and export are settled against each other over a billing period.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Settlement {
    /// Every kWh is priced when it flows (the default).
    #[default]
    Instant,
    /// Net metering: each exported kWh cancels `ratio` kWh of import within the period at
    /// the full import price. Export beyond that earns the export price.
    NetMetering {
        #[serde(default = "year_period")]
        period: Period,
        #[serde(default = "one")]
        ratio: f64,
    },
    /// Net billing: export earns money that is credited against the bill of the period,
    /// but at most up to the import cost. Of a remaining credit, `refund` is paid out.
    NetBilling {
        #[serde(default = "month_period")]
        period: Period,
        #[serde(default)]
        refund: f64,
    },
}

fn year_period() -> Period {
    Period::Year
}
fn month_period() -> Period {
    Period::Month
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
    /// Power-based charges: peaks, steps, contracted power.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capacity: Vec<CapacityCharge>,
    #[serde(default, skip_serializing_if = "is_instant")]
    pub settlement: Settlement,
}

fn is_instant(s: &Settlement) -> bool {
    *s == Settlement::Instant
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
            capacity: Vec::new(),
            settlement: Settlement::Instant,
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
        for c in &self.capacity {
            errs.extend(c.validate());
        }
        match &self.settlement {
            Settlement::NetMetering { ratio, .. } if !(*ratio > 0.0 && *ratio <= 1.0) => {
                errs.push(format!("net metering ratio {ratio} must be in (0, 1]"));
            }
            Settlement::NetBilling { refund, .. } if !(0.0..=1.0).contains(refund) => {
                errs.push(format!("net billing refund {refund} must be in [0, 1]"));
            }
            _ => {}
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
            EnergyPrice::AllIn { .. } | EnergyPrice::Tempo { .. } | EnergyPrice::Ejp { .. } => {
                // Total is given; derive the energy part from it for the breakdown.
                let total = match &self.energy {
                    EnergyPrice::AllIn { fallback } => all_in.or(*fallback)?,
                    EnergyPrice::Tempo { prices } => {
                        all_in.unwrap_or_else(|| prices.price(t, cal, crate::tempo::DayColour::Blue))
                    }
                    EnergyPrice::Ejp { prices } => all_in.unwrap_or_else(|| prices.price(t, cal, false)),
                    _ => unreachable!(),
                };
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
            return Some(Price::ZERO - e.fee);
        }
        Some(
            match &e.price {
                ExportPrice::Fixed { price } => *price,
                ExportPrice::Spot { factor, markup } => spot? * *factor + *markup,
            } - e.fee,
        )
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
                    EnergyPrice::AllIn { .. } | EnergyPrice::Tempo { .. } | EnergyPrice::Ejp { .. } => {
                        match ai {
                            Some(_) => all_in.and_then(|c| c.quality_over(s)).unwrap_or(Quality::Final),
                            None => Quality::Estimated,
                        }
                    }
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
        self.fees
            .iter()
            .map(|f| prorate(self.gross_money(f.amount), f.per, w, cal))
            .fold(Money::ZERO, |a, b| a + b)
    }

    /// Power-based charges (gross) for `w`, given the peak measure of each charge (same
    /// order as `capacity`; contracted charges ignore it).
    pub fn capacity_for(&self, measures_kw: &[f64], w: Interval, cal: &Calendar) -> Money {
        self.capacity
            .iter()
            .enumerate()
            .map(|(i, c)| self.gross_money(c.cost_for(measures_kw.get(i).copied().unwrap_or(0.0), w, cal)))
            .fold(Money::ZERO, |a, b| a + b)
    }

    /// The combined marginal cost of raising the running period's peak, for the planner:
    /// cost per kW (gross) and the floor already reached. With several peak charges the
    /// costs add up and the lowest floor counts.
    pub fn peak_cost(&self, measures_kw: &[f64]) -> Option<PeakCost> {
        self.capacity
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.peak_cost(measures_kw.get(i).copied().unwrap_or(0.0)))
            .map(|p| PeakCost {
                per_kw: self.gross_money(p.per_kw),
                floor_kw: p.floor_kw,
            })
            .reduce(|a, b| PeakCost {
                per_kw: a.per_kw + b.per_kw,
                floor_kw: a.floor_kw.min(b.floor_kw),
            })
    }

    /// The lowest contracted power in force at `t` (kW), if any.
    pub fn contracted_limit_kw(&self, t: Timestamp, cal: &Calendar) -> Option<f64> {
        self.capacity
            .iter()
            .filter_map(|c| c.limit_kw(t, cal))
            .reduce(f64::min)
    }

    /// What an exported kWh is worth to the household at each point: under net metering
    /// it cancels import at the import price, otherwise it earns the export price.
    pub fn export_value_curve(&self, import: &PriceCurve, export: PriceCurve) -> PriceCurve {
        let Settlement::NetMetering { ratio, .. } = self.settlement else {
            return export;
        };
        PriceCurve::new(
            import
                .points()
                .iter()
                .map(|p| PricePoint {
                    price: p.price * ratio,
                    components: Components::default(),
                    ..*p
                })
                .collect(),
        )
    }

    /// Applies net metering or net billing to the costs of one settlement period.
    pub fn settle(&self, s: &mut crate::costs::CostSummary) {
        match self.settlement {
            Settlement::Instant => return,
            Settlement::NetMetering { ratio, .. } => {
                let Some(mean) = s.mean_import_price() else {
                    return;
                };
                let offset = (s.export * ratio).min(s.import);
                let used_export = offset * (1.0 / ratio);
                let surplus_share = if s.export.raw() > 0.0 {
                    ((s.export - used_export).raw() / s.export.raw()).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                s.import_cost -= offset * mean;
                s.export_revenue = s.export_revenue * surplus_share;
            }
            Settlement::NetBilling { refund, .. } => {
                let cap = s.import_cost.max(Money::ZERO);
                if s.export_revenue > cap {
                    s.export_revenue = cap + (s.export_revenue - cap) * refund;
                }
            }
        }
        s.total = s.import_cost + s.fees - s.export_revenue;
    }
}

/// `amount` per `per` prorated to `w` by calendar days, months or years.
pub(crate) fn prorate(amount: Money, per: Period, w: Interval, cal: &Calendar) -> Money {
    let mut total = Money::ZERO;
    let mut t = w.start;
    while t < w.end {
        let unit = match per {
            Period::Day => cal.day(t),
            Period::Month => cal.month(t),
            Period::Year => cal.year(t),
        };
        let part = Interval::new(t, unit.end.min(w.end));
        total += amount * (part.duration().as_secs_f64() / unit.duration().as_secs_f64());
        t = part.end;
    }
    total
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
                fee: Price::ZERO,
            }),
            capacity: Vec::new(),
            settlement: Settlement::Instant,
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

#[cfg(test)]
mod settlement_tests {
    use super::*;
    use crate::costs::CostSummary;
    use openhems_units::Energy;

    fn summary(import_kwh: f64, cost: f64, export_kwh: f64, revenue: f64) -> CostSummary {
        CostSummary {
            import: Energy::kwh(import_kwh),
            import_cost: Money::units(cost),
            export: Energy::kwh(export_kwh),
            export_revenue: Money::units(revenue),
            total: Money::units(cost - revenue),
            ..Default::default()
        }
    }

    #[test]
    fn net_metering_cancels_import() {
        let mut t = Tariff::fixed(Price::cents_per_kwh(30.0));
        t.settlement = Settlement::NetMetering {
            period: Period::Year,
            ratio: 0.8,
        };
        // 1000 kWh import for 300; 500 kWh export earned 25 at the export price.
        let mut s = summary(1000.0, 300.0, 500.0, 25.0);
        t.settle(&mut s);
        // 500 × 0.8 = 400 kWh cancelled at 0.30; no export left over.
        assert!((s.import_cost.amount() - 180.0).abs() < 1e-9);
        assert!(s.export_revenue.amount().abs() < 1e-9);
        assert!((s.total.amount() - 180.0).abs() < 1e-9);
        // More export than import: the surplus keeps its export price.
        let mut s = summary(100.0, 30.0, 500.0, 25.0);
        t.settle(&mut s);
        assert!(s.import_cost.amount().abs() < 1e-9);
        // 125 kWh used to cancel 100 kWh; 375 of 500 remain.
        assert!((s.export_revenue.amount() - 18.75).abs() < 1e-9);
    }

    #[test]
    fn net_billing_caps_credit() {
        let mut t = Tariff::fixed(Price::cents_per_kwh(30.0));
        t.settlement = Settlement::NetBilling {
            period: Period::Month,
            refund: 0.2,
        };
        let mut s = summary(100.0, 30.0, 800.0, 40.0);
        t.settle(&mut s);
        // 30 credited, 20 % of the remaining 10 paid out.
        assert!((s.export_revenue.amount() - 32.0).abs() < 1e-9);
        assert!((s.total.amount() + 2.0).abs() < 1e-9);
    }

    #[test]
    fn export_fee_and_value_curve() {
        let mut t = Tariff::fixed(Price::cents_per_kwh(30.0));
        t.export = Some(ExportTariff {
            price: ExportPrice::Spot {
                factor: 1.0,
                markup: Price::ZERO,
            },
            zero_when_spot_negative: true,
            fee: Price::cents_per_kwh(1.5),
        });
        let e = t.export_price(Some(Price::cents_per_kwh(8.0))).unwrap();
        assert!((e.as_cents_per_kwh() - 6.5).abs() < 1e-9);
        let e = t.export_price(Some(Price::cents_per_kwh(-2.0))).unwrap();
        assert!((e.as_cents_per_kwh() + 1.5).abs() < 1e-9);
        let toml_t: Tariff = toml::from_str(
            r#"
            [energy]
            type = "fixed"
            price = 0.3
            [settlement]
            type = "net_metering"
            [[capacity]]
            name = "Capaciteitstarief"
            type = "peak"
            price = 48.0
            per = "year"
            min_kw = 2.5
            "#,
        )
        .unwrap();
        assert!(toml_t.validate().is_empty(), "{:?}", toml_t.validate());
        let pc = toml_t.peak_cost(&[3.0]).unwrap();
        assert!((pc.per_kw.amount() - 4.0).abs() < 1e-9);
    }
}
