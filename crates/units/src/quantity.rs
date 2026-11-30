//! Physical quantities and money as distinct types.
//!
//! Every quantity is stored in one base unit (W, Wh, A, V, °C, fraction, currency units)
//! so values cannot be mixed up silently. Conversions happen at the edges through the
//! named constructors and accessors.
//!
//! Sign convention for power and energy flows: positive means *into* the thing measured
//! (grid import, battery charging, consumption), negative means *out of* it (export,
//! discharging, production).

use core::fmt;
use core::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};
use core::time::Duration;

use serde::{Deserialize, Serialize};

/// Common view of every quantity: a number in its base unit.
pub trait Quantity: Copy + PartialOrd + core::fmt::Debug + Send + Sync + 'static {
    const UNIT: &'static str;
    fn raw(self) -> f64;
    fn from_raw(value: f64) -> Self;
}

macro_rules! quantity {
    ($(#[$meta:meta])* $name:ident, $unit:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(f64);

        impl $name {
            pub const ZERO: Self = Self(0.0);

            /// The value in the base unit.
            pub const fn raw(self) -> f64 {
                self.0
            }

            /// Builds the quantity from a value in the base unit.
            pub const fn from_raw(value: f64) -> Self {
                Self(value)
            }

            pub fn abs(self) -> Self {
                Self(self.0.abs())
            }

            pub fn min(self, other: Self) -> Self {
                Self(self.0.min(other.0))
            }

            pub fn max(self, other: Self) -> Self {
                Self(self.0.max(other.0))
            }

            pub fn clamp(self, lo: Self, hi: Self) -> Self {
                Self(self.0.max(lo.0).min(hi.0))
            }

            pub fn is_finite(self) -> bool {
                self.0.is_finite()
            }

            /// The positive part (`max(self, 0)`).
            pub fn positive(self) -> Self {
                Self(self.0.max(0.0))
            }

            /// The magnitude of the negative part (`max(-self, 0)`).
            pub fn negative(self) -> Self {
                Self((-self.0).max(0.0))
            }

            /// Unit symbol of the base unit.
            pub const UNIT: &'static str = $unit;
        }

        impl Quantity for $name {
            const UNIT: &'static str = $unit;
            fn raw(self) -> f64 {
                self.0
            }
            fn from_raw(value: f64) -> Self {
                Self(value)
            }
        }

        impl Add for $name {
            type Output = Self;
            fn add(self, rhs: Self) -> Self {
                Self(self.0 + rhs.0)
            }
        }
        impl Sub for $name {
            type Output = Self;
            fn sub(self, rhs: Self) -> Self {
                Self(self.0 - rhs.0)
            }
        }
        impl AddAssign for $name {
            fn add_assign(&mut self, rhs: Self) {
                self.0 += rhs.0;
            }
        }
        impl SubAssign for $name {
            fn sub_assign(&mut self, rhs: Self) {
                self.0 -= rhs.0;
            }
        }
        impl Neg for $name {
            type Output = Self;
            fn neg(self) -> Self {
                Self(-self.0)
            }
        }
        impl Mul<f64> for $name {
            type Output = Self;
            fn mul(self, rhs: f64) -> Self {
                Self(self.0 * rhs)
            }
        }
        impl Div<f64> for $name {
            type Output = Self;
            fn div(self, rhs: f64) -> Self {
                Self(self.0 / rhs)
            }
        }
        /// Ratio of two quantities of the same kind.
        impl Div for $name {
            type Output = f64;
            fn div(self, rhs: Self) -> f64 {
                self.0 / rhs.0
            }
        }
        impl core::iter::Sum for $name {
            fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
                Self(iter.map(|q| q.0).sum())
            }
        }
        impl<'a> core::iter::Sum<&'a $name> for $name {
            fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
                Self(iter.map(|q| q.0).sum())
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match f.precision() {
                    Some(p) => write!(f, "{:.*} {}", p, self.0, $unit),
                    None => write!(f, "{} {}", self.0, $unit),
                }
            }
        }
    };
}

quantity!(
    /// Electrical power in watts.
    Power,
    "W"
);
quantity!(
    /// Energy in watt-hours.
    Energy,
    "Wh"
);
quantity!(
    /// Electrical current in amperes.
    Current,
    "A"
);
quantity!(
    /// Voltage in volts.
    Voltage,
    "V"
);
quantity!(
    /// Temperature in degrees Celsius.
    Temperature,
    "°C"
);
quantity!(
    /// Temperature difference in kelvin.
    TemperatureDelta,
    "K"
);
quantity!(
    /// State of charge as a fraction from 0 to 1.
    Soc,
    ""
);
quantity!(
    /// Price per kilowatt-hour in currency units (e.g. EUR/kWh).
    Price,
    "/kWh"
);
quantity!(
    /// An amount of money in currency units (e.g. EUR).
    Money,
    ""
);
quantity!(
    /// Thermal capacity in watt-hours per kelvin.
    HeatCapacity,
    "Wh/K"
);
quantity!(
    /// Volume flow in litres per minute.
    Flow,
    "l/min"
);
quantity!(
    /// Pressure in bar.
    Pressure,
    "bar"
);
quantity!(
    /// Mass of CO₂ in grams.
    Co2,
    "g"
);
quantity!(
    /// CO₂ intensity in grams per kilowatt-hour.
    Co2Intensity,
    "g/kWh"
);
quantity!(
    /// Frequency in hertz.
    Frequency,
    "Hz"
);

const HOUR_SECS: f64 = 3600.0;

fn hours(d: Duration) -> f64 {
    d.as_secs_f64() / HOUR_SECS
}

impl Power {
    pub const fn watts(w: f64) -> Self {
        Self(w)
    }
    pub const fn kilowatts(kw: f64) -> Self {
        Self(kw * 1000.0)
    }
    pub const fn w(self) -> f64 {
        self.0
    }
    pub fn kw(self) -> f64 {
        self.0 / 1000.0
    }
    /// Energy delivered at this power over a duration.
    pub fn over(self, d: Duration) -> Energy {
        Energy(self.0 * hours(d))
    }
    /// Power of a three-phase (or single-phase) load from current per phase.
    pub fn from_current(current: Current, voltage: Voltage, phases: u8) -> Self {
        Self(current.0 * voltage.0 * f64::from(phases))
    }
    /// Current per phase for this power.
    pub fn to_current(self, voltage: Voltage, phases: u8) -> Current {
        if phases == 0 || voltage.0 == 0.0 {
            return Current::ZERO;
        }
        Current(self.0 / (voltage.0 * f64::from(phases)))
    }
}

impl Energy {
    pub const fn wh(wh: f64) -> Self {
        Self(wh)
    }
    pub const fn kwh(kwh: f64) -> Self {
        Self(kwh * 1000.0)
    }
    pub const fn mwh(mwh: f64) -> Self {
        Self(mwh * 1_000_000.0)
    }
    pub const fn as_wh(self) -> f64 {
        self.0
    }
    pub fn as_kwh(self) -> f64 {
        self.0 / 1000.0
    }
    /// Average power if this energy was delivered over the duration.
    pub fn per(self, d: Duration) -> Power {
        let h = hours(d);
        if h == 0.0 { Power::ZERO } else { Power(self.0 / h) }
    }
    /// Cost of this energy at a price per kWh.
    pub fn cost(self, price: Price) -> Money {
        Money(self.as_kwh() * price.0)
    }
}

impl Mul<Duration> for Power {
    type Output = Energy;
    fn mul(self, d: Duration) -> Energy {
        self.over(d)
    }
}

impl Div<Duration> for Energy {
    type Output = Power;
    fn div(self, d: Duration) -> Power {
        self.per(d)
    }
}

impl Mul<Price> for Energy {
    type Output = Money;
    fn mul(self, p: Price) -> Money {
        self.cost(p)
    }
}

impl Current {
    pub const fn amps(a: f64) -> Self {
        Self(a)
    }
    pub const fn a(self) -> f64 {
        self.0
    }
}

impl Voltage {
    pub const fn volts(v: f64) -> Self {
        Self(v)
    }
    pub const fn v(self) -> f64 {
        self.0
    }
    /// Nominal low-voltage phase voltage in Europe.
    pub const NOMINAL_EU: Self = Self(230.0);
}

impl Temperature {
    pub const fn celsius(c: f64) -> Self {
        Self(c)
    }
    pub const fn c(self) -> f64 {
        self.0
    }
    pub fn kelvin(self) -> f64 {
        self.0 + 273.15
    }
}

impl Temperature {
    /// Difference between two temperatures.
    pub fn delta(self, other: Temperature) -> TemperatureDelta {
        TemperatureDelta(self.0 - other.0)
    }
    pub fn plus(self, d: TemperatureDelta) -> Temperature {
        Temperature(self.0 + d.0)
    }
}

impl TemperatureDelta {
    pub const fn kelvin(k: f64) -> Self {
        Self(k)
    }
    pub const fn k(self) -> f64 {
        self.0
    }
}

impl Soc {
    /// From a fraction 0..=1 (clamped).
    pub fn fraction(f: f64) -> Self {
        Self(f.clamp(0.0, 1.0))
    }
    /// From a percentage 0..=100 (clamped).
    pub fn percent(p: f64) -> Self {
        Self::fraction(p / 100.0)
    }
    pub const fn as_fraction(self) -> f64 {
        self.0
    }
    pub fn as_percent(self) -> f64 {
        self.0 * 100.0
    }
    pub const EMPTY: Self = Self(0.0);
    pub const FULL: Self = Self(1.0);
    /// Stored energy for a battery of the given capacity.
    pub fn of(self, capacity: Energy) -> Energy {
        Energy(capacity.0 * self.0)
    }
    /// State of charge for the stored energy in a battery of the given capacity.
    pub fn from_energy(stored: Energy, capacity: Energy) -> Self {
        if capacity.0 <= 0.0 {
            Self::EMPTY
        } else {
            Self::fraction(stored.0 / capacity.0)
        }
    }
}

impl Price {
    /// From currency units per kWh (e.g. 0.30 EUR/kWh).
    pub const fn per_kwh(v: f64) -> Self {
        Self(v)
    }
    /// From hundredths of the currency per kWh (e.g. 30 ct/kWh).
    pub const fn cents_per_kwh(ct: f64) -> Self {
        Self(ct / 100.0)
    }
    /// From currency units per MWh (market prices, e.g. 85 EUR/MWh).
    pub const fn per_mwh(v: f64) -> Self {
        Self(v / 1000.0)
    }
    pub const fn as_per_kwh(self) -> f64 {
        self.0
    }
    pub fn as_cents_per_kwh(self) -> f64 {
        self.0 * 100.0
    }
}

impl Money {
    pub const fn units(v: f64) -> Self {
        Self(v)
    }
    pub const fn cents(ct: f64) -> Self {
        Self(ct / 100.0)
    }
    pub const fn amount(self) -> f64 {
        self.0
    }
    /// Rounded to whole cents.
    pub fn rounded(self) -> Self {
        Self((self.0 * 100.0).round() / 100.0)
    }
}

impl Co2Intensity {
    pub const fn grams_per_kwh(v: f64) -> Self {
        Self(v)
    }
    pub const fn as_grams_per_kwh(self) -> f64 {
        self.0
    }
}

impl Mul<Co2Intensity> for Energy {
    type Output = Co2;
    fn mul(self, i: Co2Intensity) -> Co2 {
        Co2(self.as_kwh() * i.0)
    }
}

impl HeatCapacity {
    pub const fn wh_per_k(v: f64) -> Self {
        Self(v)
    }
    pub const fn kwh_per_k(v: f64) -> Self {
        Self(v * 1000.0)
    }
}

/// Heat needed to change a body's temperature.
impl Mul<TemperatureDelta> for HeatCapacity {
    type Output = Energy;
    fn mul(self, d: TemperatureDelta) -> Energy {
        Energy(self.0 * d.0)
    }
}

impl Flow {
    pub const fn litres_per_minute(v: f64) -> Self {
        Self(v)
    }
}

impl Pressure {
    pub const fn bar(v: f64) -> Self {
        Self(v)
    }
}

impl Frequency {
    pub const fn hz(v: f64) -> Self {
        Self(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_over_quarter_hour() {
        let e = Power::kilowatts(4.0) * Duration::from_secs(900);
        assert_eq!(e, Energy::kwh(1.0));
        assert_eq!(e / Duration::from_secs(900), Power::kilowatts(4.0));
    }

    #[test]
    fn energy_cost() {
        assert_eq!(Energy::kwh(2.0) * Price::cents_per_kwh(30.0), Money::units(0.6));
        assert_eq!(Price::per_mwh(85.0), Price::per_kwh(0.085));
    }

    #[test]
    fn current_and_power() {
        let p = Power::from_current(Current::amps(6.0), Voltage::NOMINAL_EU, 3);
        assert_eq!(p, Power::watts(4140.0));
        assert_eq!(p.to_current(Voltage::NOMINAL_EU, 3), Current::amps(6.0));
        assert_eq!(p.to_current(Voltage::NOMINAL_EU, 0), Current::ZERO);
    }

    #[test]
    fn soc_clamps_and_converts() {
        assert_eq!(Soc::percent(150.0), Soc::FULL);
        assert_eq!(Soc::percent(50.0).of(Energy::kwh(10.0)), Energy::kwh(5.0));
        assert_eq!(
            Soc::from_energy(Energy::kwh(2.5), Energy::kwh(10.0)),
            Soc::fraction(0.25)
        );
    }

    #[test]
    fn sign_helpers() {
        let p = Power::watts(-1200.0);
        assert_eq!(p.positive(), Power::ZERO);
        assert_eq!(p.negative(), Power::watts(1200.0));
    }

    #[test]
    fn display_with_precision() {
        assert_eq!(format!("{:.1}", Power::watts(1234.56)), "1234.6 W");
        assert_eq!(format!("{}", Energy::wh(5.0)), "5 Wh");
    }

    #[test]
    fn serde_is_transparent() {
        let s = serde_json::to_string(&Power::watts(42.0)).unwrap();
        assert_eq!(s, "42.0");
        let p: Power = serde_json::from_str("7.5").unwrap();
        assert_eq!(p, Power::watts(7.5));
    }

    #[test]
    fn heat() {
        let q = HeatCapacity::kwh_per_k(0.2) * TemperatureDelta::kelvin(5.0);
        assert_eq!(q, Energy::kwh(1.0));
        assert_eq!(
            Temperature::celsius(45.0).delta(Temperature::celsius(40.0)),
            TemperatureDelta::kelvin(5.0)
        );
    }
}
