//! Heat demand from outdoor temperature, learned from history (degree-day regression).

use core::time::Duration;

use openhems_units::{Calendar, Energy, Interval, Power, Temperature};
use serde::{Deserialize, Serialize};

use crate::weather::WeatherForecast;
use crate::{Error, Forecast, ForecastPoint};

/// Daily demand = base + slope × max(0, balance point − mean outdoor temperature).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatModel {
    pub balance_point: Temperature,
    /// Energy per kelvin-day below the balance point.
    pub per_kelvin_day: Energy,
    /// Temperature-independent daily energy (hot water).
    pub base_per_day: Energy,
    /// Coefficient of determination of the fit.
    pub r2: f64,
}

impl HeatModel {
    /// Fits the model to days of (mean outdoor temperature, energy). Energy may be heat or
    /// electricity; the forecast is in the same terms.
    pub fn fit(days: &[(Temperature, Energy)]) -> Result<Self, Error> {
        if days.len() < 7 {
            return Err(Error::NoHistory(format!("{} days", days.len())));
        }
        let ys: Vec<f64> = days.iter().map(|(_, e)| e.as_kwh()).collect();
        let mean_y = ys.iter().sum::<f64>() / ys.len() as f64;
        let sst: f64 = ys.iter().map(|y| (y - mean_y).powi(2)).sum();
        let mut best: Option<(f64, HeatModel)> = None;
        let mut bp = 10.0;
        while bp <= 22.0 {
            let xs: Vec<f64> = days.iter().map(|(t, _)| (bp - t.c()).max(0.0)).collect();
            let n = xs.len() as f64;
            let mx = xs.iter().sum::<f64>() / n;
            let sxx: f64 = xs.iter().map(|x| (x - mx).powi(2)).sum();
            let sxy: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - mx) * (y - mean_y)).sum();
            let (slope, base) = if sxx > 1e-9 {
                let s = (sxy / sxx).max(0.0);
                (s, (mean_y - s * mx).max(0.0))
            } else {
                (0.0, mean_y)
            };
            let sse: f64 = xs
                .iter()
                .zip(&ys)
                .map(|(x, y)| (y - (base + slope * x)).powi(2))
                .sum();
            if best.as_ref().is_none_or(|(b, _)| sse < *b) {
                let r2 = if sst > 0.0 { 1.0 - sse / sst } else { 1.0 };
                best = Some((
                    sse,
                    HeatModel {
                        balance_point: Temperature::celsius(bp),
                        per_kelvin_day: Energy::kwh(slope),
                        base_per_day: Energy::kwh(base),
                        r2,
                    },
                ));
            }
            bp += 0.5;
        }
        Ok(best.expect("at least one candidate").1)
    }

    pub fn daily(&self, mean_outdoor: Temperature) -> Energy {
        self.base_per_day + self.per_kelvin_day * (self.balance_point.c() - mean_outdoor.c()).max(0.0)
    }

    /// Demand as mean power per step over `w`, from the hourly temperature forecast:
    /// the base is spread evenly, the heating part follows the hourly temperature gap.
    pub fn forecast(&self, weather: &WeatherForecast, w: Interval, step: Duration) -> Forecast<Power> {
        let day = Duration::from_secs(86_400);
        let points = w
            .steps(step)
            .into_iter()
            .filter_map(|s| {
                let t = weather.mean_temperature(s)?;
                let base = self.base_per_day.per(day);
                let heat = self.per_kelvin_day.per(day) * (self.balance_point.c() - t.c()).max(0.0);
                let p = base + heat;
                // Residual spread of the fit translates to a band.
                let band = (1.0 - self.r2).clamp(0.05, 0.5);
                Some(ForecastPoint {
                    interval: s,
                    p50: p,
                    p10: Some(p * (1.0 - band)),
                    p90: Some(p * (1.0 + band)),
                })
            })
            .collect();
        Forecast::new("heat:degree_days", weather.issued, points)
    }
}

/// Aggregates (interval, energy) and hourly temperatures into daily pairs for fitting.
pub fn daily_pairs(
    cal: &Calendar,
    energy: &[(Interval, Energy)],
    temperature: &[(Interval, Temperature)],
) -> Vec<(Temperature, Energy)> {
    use std::collections::BTreeMap;
    let mut e: BTreeMap<jiff::civil::Date, (f64, f64)> = BTreeMap::new();
    for (i, v) in energy {
        let x = e.entry(cal.date(i.start)).or_default();
        x.0 += v.as_kwh();
        x.1 += i.duration().as_secs_f64();
    }
    let mut t: BTreeMap<jiff::civil::Date, (f64, f64)> = BTreeMap::new();
    for (i, v) in temperature {
        let x = t.entry(cal.date(i.start)).or_default();
        let d = i.duration().as_secs_f64();
        x.0 += v.c() * d;
        x.1 += d;
    }
    e.into_iter()
        .filter(|(d, (_, cover))| *cover >= cal.day_of(*d).duration().as_secs_f64() * 0.95)
        .filter_map(|(d, (kwh, _))| {
            let (sum, dur) = t.get(&d)?;
            (*dur > 0.0).then(|| (Temperature::celsius(sum / dur), Energy::kwh(kwh)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_recovers_parameters() {
        let days: Vec<(Temperature, Energy)> = (-10..=25)
            .map(|t| {
                let t = f64::from(t);
                (
                    Temperature::celsius(t),
                    Energy::kwh(5.0 + 3.0 * (16.0 - t).max(0.0)),
                )
            })
            .collect();
        let m = HeatModel::fit(&days).unwrap();
        assert!((m.balance_point.c() - 16.0).abs() < 0.01, "{m:?}");
        assert!((m.per_kelvin_day.as_kwh() - 3.0).abs() < 0.01);
        assert!((m.base_per_day.as_kwh() - 5.0).abs() < 0.01);
        assert!(m.r2 > 0.99);
        assert!((m.daily(Temperature::celsius(0.0)).as_kwh() - 53.0).abs() < 0.1);
    }
}
