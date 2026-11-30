//! Plausibility of cumulative energy counters (requirements R-1.5): devices reset them on
//! reconnects or phase switches, report spurious zeros around midnight, or return garbage
//! after a firmware glitch. What leaves here is monotonic.

use std::collections::BTreeMap;

use jiff::Timestamp;

#[derive(Clone, Debug, Default)]
struct Track {
    last_raw: f64,
    last_at: Option<Timestamp>,
    offset: f64,
    zeros: u8,
}

/// Per counter (key) state.
#[derive(Clone, Debug, Default)]
pub struct CounterGuard {
    tracks: BTreeMap<String, Track>,
    /// Largest plausible power behind a counter step, W (default 1 MW).
    pub max_power_w: f64,
}

/// What became of a reading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Counter {
    /// The (continued) counter value.
    Value(f64),
    /// Dropped: a spurious zero or an implausible jump.
    Dropped,
}

impl CounterGuard {
    pub fn new() -> Self {
        Self {
            tracks: BTreeMap::new(),
            max_power_w: 1.0e6,
        }
    }

    /// Filters one reading in Wh.
    pub fn check(&mut self, key: &str, wh: f64, at: Timestamp) -> Counter {
        let max_p = self.max_power_w;
        let t = self.tracks.entry(key.to_owned()).or_default();
        let Some(prev_at) = t.last_at else {
            t.last_raw = wh;
            t.last_at = Some(at);
            return Counter::Value(wh);
        };
        if !wh.is_finite() || wh < 0.0 {
            return Counter::Dropped;
        }
        // A zero after a non-zero counter: ignore twice, then accept it as a reset.
        if wh == 0.0 && t.last_raw > 0.0 && t.zeros < 2 {
            t.zeros += 1;
            return Counter::Dropped;
        }
        t.zeros = 0;
        let hours = ((at.as_second() - prev_at.as_second()) as f64 / 3600.0).max(1.0 / 3600.0);
        if wh >= t.last_raw {
            if (wh - t.last_raw) / hours > max_p {
                // Garbage: more energy than any household connection can move.
                return Counter::Dropped;
            }
        } else {
            // The device started counting again: continue from where it was.
            t.offset += t.last_raw;
        }
        t.last_raw = wh;
        t.last_at = Some(at);
        Counter::Value(wh + t.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: i64) -> Timestamp {
        Timestamp::from_second(1_796_032_800 + s).unwrap()
    }

    #[test]
    fn resets_zeros_and_garbage() {
        let mut g = CounterGuard::new();
        assert_eq!(g.check("m", 1000.0, at(0)), Counter::Value(1000.0));
        assert_eq!(g.check("m", 1100.0, at(60)), Counter::Value(1100.0));
        // Spurious zero.
        assert_eq!(g.check("m", 0.0, at(70)), Counter::Dropped);
        assert_eq!(g.check("m", 1200.0, at(120)), Counter::Value(1200.0));
        // Garbage jump.
        assert_eq!(g.check("m", 5.0e9, at(130)), Counter::Dropped);
        // Reset to a small value: continued.
        assert_eq!(g.check("m", 50.0, at(180)), Counter::Value(1250.0));
        assert_eq!(g.check("m", 150.0, at(240)), Counter::Value(1350.0));
    }
}
