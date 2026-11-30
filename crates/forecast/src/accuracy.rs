//! Forecast accuracy per source: error statistics, blending weights and uncertainty bands.

use serde::{Deserialize, Serialize};

/// Running error statistics of one source (exponentially weighted).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Accuracy {
    pub source: String,
    pub samples: u64,
    /// Mean absolute error in base units.
    pub mae: f64,
    /// Mean signed error (forecast − actual): positive = forecasts too high.
    pub bias: f64,
    /// Mean squared error.
    pub mse: f64,
    /// Mean absolute actual value (to normalise the MAE).
    pub mean_actual: f64,
    /// Recent relative errors for quantiles (bounded ring).
    rel_errors: Vec<f64>,
    alpha: f64,
}

const RING: usize = 500;

impl Accuracy {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            samples: 0,
            mae: 0.0,
            bias: 0.0,
            mse: 0.0,
            mean_actual: 0.0,
            rel_errors: Vec::new(),
            alpha: 0.02,
        }
    }

    pub fn record(&mut self, forecast: f64, actual: f64) {
        if !forecast.is_finite() || !actual.is_finite() {
            return;
        }
        let e = forecast - actual;
        let a = self.alpha.max(1.0 / (self.samples as f64 + 1.0));
        self.mae = (1.0 - a) * self.mae + a * e.abs();
        self.bias = (1.0 - a) * self.bias + a * e;
        self.mse = (1.0 - a) * self.mse + a * e * e;
        self.mean_actual = (1.0 - a) * self.mean_actual + a * actual.abs();
        self.samples += 1;
        if forecast.abs() > 1e-6 {
            if self.rel_errors.len() >= RING {
                self.rel_errors.remove(0);
            }
            self.rel_errors.push(actual / forecast);
        }
    }

    pub fn rmse(&self) -> f64 {
        self.mse.sqrt()
    }

    /// MAE relative to the mean actual value.
    pub fn nmae(&self) -> Option<f64> {
        (self.mean_actual > 1e-9).then(|| self.mae / self.mean_actual)
    }

    /// Weight for blending: inverse of the normalised error; unknown sources get a neutral weight.
    pub fn weight(&self) -> f64 {
        if self.samples < 20 {
            return 1.0;
        }
        1.0 / self.nmae().unwrap_or(1.0).max(0.02)
    }

    /// Multipliers for the 10 % and 90 % bands from observed actual/forecast ratios.
    pub fn band(&self) -> Option<(f64, f64)> {
        if self.rel_errors.len() < 30 {
            return None;
        }
        let mut v = self.rel_errors.clone();
        v.sort_by(f64::total_cmp);
        let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        Some((q(0.1), q(0.9)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics() {
        let mut a = Accuracy::new("x");
        for i in 0..200 {
            let actual = 100.0 + f64::from(i % 10);
            a.record(actual * 1.1, actual);
        }
        assert!(a.bias > 9.0 && a.bias < 12.0, "{}", a.bias);
        let (lo, hi) = a.band().unwrap();
        assert!((lo - 1.0 / 1.1).abs() < 1e-9 && (hi - 1.0 / 1.1).abs() < 1e-9);
        assert!(a.weight() > 5.0);
    }
}
