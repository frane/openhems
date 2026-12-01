//! PV production from weather, with self-calibration against measured production.

use core::time::Duration;

use openhems_model::PvParams;
use openhems_units::{Interval, Power};
use serde::{Deserialize, Serialize};

use crate::sun::{self, Irradiance};
use crate::weather::WeatherForecast;
use crate::{Forecast, ForecastPoint};

/// Physical PV model of one site.
#[derive(Clone, Debug)]
pub struct PvModel {
    pub latitude: f64,
    pub longitude: f64,
    pub params: PvParams,
    /// Ground reflectance.
    pub albedo: f64,
    /// Power temperature coefficient per kelvin (crystalline silicon ≈ −0.004).
    pub temp_coefficient: f64,
    /// Nominal operating cell temperature, °C.
    pub noct: f64,
}

impl PvModel {
    pub fn new(latitude: f64, longitude: f64, params: PvParams) -> Self {
        Self {
            latitude,
            longitude,
            params,
            albedo: 0.2,
            temp_coefficient: -0.004,
            noct: 45.0,
        }
    }

    /// Expected AC power for one weather interval.
    pub fn power(&self, w: &crate::weather::WeatherPoint) -> Power {
        let sun = sun::position(w.interval.midpoint(), self.latitude, self.longitude);
        if !sun.is_up() || w.ghi <= 0.0 {
            return Power::ZERO;
        }
        let irr = match (w.dni, w.dhi) {
            (Some(dni), Some(dhi)) => Irradiance { ghi: w.ghi, dni, dhi },
            _ => sun::decompose(w.ghi, &sun),
        };
        let mut total = 0.0;
        for a in &self.params.arrays {
            let poa = sun::plane_of_array(&irr, &sun, a.tilt, a.azimuth, self.albedo);
            let cell = w.temperature.c() + poa * (self.noct - 20.0) / 800.0;
            let dc = a.peak_power.w() * poa / 1000.0 * (1.0 + self.temp_coefficient * (cell - 25.0));
            total += dc.max(0.0) * (1.0 - a.losses);
        }
        let p = Power::watts(total);
        match self.params.inverter_limit {
            Some(l) => p.min(l),
            None => p,
        }
    }

    /// Production forecast from a weather forecast (positive values = production).
    pub fn forecast(&self, weather: &WeatherForecast, calibration: Option<&Calibration>) -> Forecast<Power> {
        let cal = calibration.cloned().unwrap_or_default();
        let points = weather
            .points
            .iter()
            .map(|w| {
                let raw = self.power(w);
                let cap = self.params.inverter_limit.unwrap_or(Power::watts(f64::INFINITY));
                // The learned correction never lifts production above what the inverters deliver.
                let p = cal.apply(w.interval, raw, self.longitude).min(cap);
                // Uncertainty grows with cloud cover.
                let cc = w.cloud_cover.unwrap_or(0.5).clamp(0.0, 1.0);
                let lo = 1.0 - (0.15 + 0.45 * cc);
                let hi = 1.0 + (0.10 + 0.40 * cc);
                ForecastPoint {
                    interval: w.interval,
                    p50: p,
                    p10: Some(p * lo),
                    p90: Some((p * hi).min(cap)),
                }
            })
            .collect();
        Forecast::new(format!("pv:{}", weather.source), weather.issued, points)
    }

    pub fn peak(&self) -> Power {
        self.params.peak_power()
    }
}

/// Learned correction per solar hour (shading, soiling, wrong orientation in the
/// configuration). Factors start at 1 and follow measured/modelled ratios slowly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    /// Factor per solar hour 0–23.
    pub factors: [f64; 24],
    /// Number of observations per hour.
    pub samples: [u32; 24],
    /// Smoothing weight of a new observation.
    pub alpha: f64,
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            factors: [1.0; 24],
            samples: [0; 24],
            alpha: 0.05,
        }
    }
}

fn solar_hour(i: Interval, longitude: f64) -> usize {
    let mid = i.midpoint();
    let secs = mid.as_second().rem_euclid(86_400) as f64 + longitude / 15.0 * 3600.0;
    ((secs.rem_euclid(86_400.0)) / 3600.0) as usize % 24
}

impl Calibration {
    /// Adds an observation of measured vs. modelled production. Intervals with little
    /// modelled power, curtailment or missing data should not be fed in.
    pub fn observe(
        &mut self,
        interval: Interval,
        modelled: Power,
        measured: Power,
        peak: Power,
        longitude: f64,
    ) {
        // Ignore low-light periods where ratios are noise.
        if modelled.w() < 0.05 * peak.w() {
            return;
        }
        let h = solar_hour(interval, longitude);
        let ratio = (measured.w() / modelled.w()).clamp(0.2, 1.6);
        let n = self.samples[h];
        // Faster learning at the start.
        let a = self.alpha.max(1.0 / f64::from(n + 1));
        self.factors[h] = (1.0 - a) * self.factors[h] + a * ratio;
        self.samples[h] = n.saturating_add(1);
    }

    pub fn factor(&self, interval: Interval, longitude: f64) -> f64 {
        self.factors[solar_hour(interval, longitude)]
    }

    pub fn apply(&self, interval: Interval, p: Power, longitude: f64) -> Power {
        p * self.factor(interval, longitude)
    }
}

/// Converts a power forecast to the planner grid.
pub fn on_grid(f: &Forecast<Power>, w: Interval, step: Duration) -> Vec<Power> {
    f.values(w, step, Power::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weather::WeatherPoint;
    use openhems_model::PvArray;
    use openhems_units::Temperature;

    fn model() -> PvModel {
        PvModel::new(
            52.52,
            13.40,
            PvParams {
                arrays: vec![PvArray {
                    name: "south".into(),
                    peak_power: Power::kilowatts(10.0),
                    tilt: 35.0,
                    azimuth: 180.0,
                    losses: 0.14,
                }],
                inverter_limit: Some(Power::kilowatts(8.0)),
                export_cap_fraction: None,
            },
        )
    }

    fn wp(start: &str, ghi: f64) -> WeatherPoint {
        WeatherPoint {
            interval: Interval::starting(start.parse().unwrap(), Duration::from_secs(3600)),
            ghi,
            dni: None,
            dhi: None,
            temperature: Temperature::celsius(20.0),
            cloud_cover: Some(0.1),
            wind: None,
        }
    }

    #[test]
    fn clear_summer_noon_is_clipped() {
        let m = model();
        let p = m.power(&wp("2026-06-21T10:30:00Z", 850.0));
        assert!(p.w() > 6500.0 && p.w() < 8000.0, "{p}");
        let mut cool = wp("2026-06-21T10:30:00Z", 980.0);
        cool.temperature = Temperature::celsius(5.0);
        assert_eq!(m.power(&cool), Power::kilowatts(8.0));
        let p = m.power(&wp("2026-12-21T10:30:00Z", 150.0));
        assert!(p.w() > 1000.0 && p.w() < 4000.0, "{p}");
        assert_eq!(m.power(&wp("2026-06-21T22:00:00Z", 0.0)), Power::ZERO);
    }

    #[test]
    fn calibration_learns_shading() {
        let m = model();
        let mut c = Calibration::default();
        let i = Interval::starting("2026-06-21T07:00:00Z".parse().unwrap(), Duration::from_secs(3600));
        for _ in 0..200 {
            c.observe(
                i,
                Power::watts(4000.0),
                Power::watts(2000.0),
                m.peak(),
                m.longitude,
            );
        }
        assert!((c.factor(i, m.longitude) - 0.5).abs() < 0.01);
        let other = Interval::starting("2026-06-21T11:00:00Z".parse().unwrap(), Duration::from_secs(3600));
        assert_eq!(c.factor(other, m.longitude), 1.0);
    }
}
