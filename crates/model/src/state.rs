//! Live state: the latest value of every channel of every asset.

use std::collections::BTreeMap;

use jiff::Timestamp;
use openhems_units::{Power, Quality, Soc, Temperature};
use serde::{Deserialize, Serialize};

use crate::asset::AssetId;
use crate::capability::{Channel, TempRole};
use crate::command::Value;
use crate::grid::{ControlState, GridLimit};

/// One reading.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub value: Value,
    pub at: Timestamp,
    pub quality: Quality,
}

/// Connection health of an asset's driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    #[default]
    Unknown,
    Online,
    /// Answering, but some reads fail or values are stale.
    Degraded,
    Offline,
}

/// Live state of one asset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct AssetState {
    pub health: Health,
    pub last_seen: Option<Timestamp>,
    #[serde(with = "channel_map")]
    pub readings: BTreeMap<Channel, Reading>,
    /// Active faults as human-readable strings.
    #[serde(default)]
    pub faults: Vec<String>,
}

impl AssetState {
    pub fn get(&self, ch: Channel) -> Option<&Reading> {
        self.readings.get(&ch)
    }

    /// Value of a channel if not older than `max_age` relative to `now`.
    pub fn fresh(&self, ch: Channel, now: Timestamp, max_age: std::time::Duration) -> Option<&Value> {
        let r = self.readings.get(&ch)?;
        let age = now.as_second() - r.at.as_second();
        (age >= 0 && age as u64 <= max_age.as_secs()).then_some(&r.value)
    }

    pub fn power(&self) -> Option<Power> {
        self.get(Channel::Power)?.value.as_power()
    }

    pub fn soc(&self) -> Option<Soc> {
        self.get(Channel::Soc)?.value.as_soc()
    }

    pub fn temperature(&self, role: TempRole) -> Option<Temperature> {
        self.get(Channel::Temperature(role))?.value.as_temperature()
    }

    pub fn flag(&self, ch: Channel) -> Option<bool> {
        self.get(ch)?.value.as_bool()
    }

    pub fn set(&mut self, ch: Channel, value: Value, at: Timestamp, quality: Quality) {
        self.readings.insert(ch, Reading { value, at, quality });
        self.last_seen = Some(self.last_seen.map_or(at, |l| l.max(at)));
    }
}

/// Live state of the site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct SiteState {
    pub at: Option<Timestamp>,
    pub assets: BTreeMap<AssetId, AssetState>,
    #[serde(default)]
    pub grid_limits: Vec<GridLimit>,
    #[serde(default)]
    pub control_state: ControlState,
}

impl SiteState {
    pub fn asset(&self, id: &AssetId) -> Option<&AssetState> {
        self.assets.get(id)
    }

    pub fn asset_mut(&mut self, id: &AssetId) -> &mut AssetState {
        self.assets.entry(id.clone()).or_default()
    }

    pub fn power_of(&self, id: &AssetId) -> Option<Power> {
        self.asset(id)?.power()
    }

    /// The tightest active limit in a direction.
    pub fn grid_limit(&self, dir: crate::capability::Direction, now: Timestamp) -> Option<&GridLimit> {
        self.grid_limits
            .iter()
            .filter(|l| l.direction == dir && l.is_active_at(now))
            .min_by(|a, b| a.power.raw().total_cmp(&b.power.raw()))
    }
}

/// Serde for maps keyed by `Channel` (JSON keys must be strings).
mod channel_map {
    use super::*;
    use serde::{Deserializer, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Entry {
        #[serde(flatten)]
        channel: Channel,
        #[serde(flatten)]
        reading: Reading,
    }

    pub fn serialize<S: Serializer>(m: &BTreeMap<Channel, Reading>, s: S) -> Result<S::Ok, S::Error> {
        let v: Vec<Entry> = m
            .iter()
            .map(|(c, r)| Entry {
                channel: *c,
                reading: r.clone(),
            })
            .collect();
        v.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<Channel, Reading>, D::Error> {
        let v: Vec<Entry> = Vec::deserialize(d)?;
        Ok(v.into_iter().map(|e| (e.channel, e.reading)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn freshness_and_roundtrip() {
        let t0: Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let mut s = SiteState::default();
        let a = s.asset_mut(&AssetId::new("battery"));
        a.set(
            Channel::Soc,
            Value::Soc(Soc::percent(55.0)),
            t0,
            Quality::Measured,
        );
        a.set(
            Channel::Power,
            Value::Power(Power::watts(-1200.0)),
            t0,
            Quality::Measured,
        );
        let st = s.asset(&AssetId::new("battery")).unwrap();
        assert_eq!(st.soc(), Some(Soc::percent(55.0)));
        let later: Timestamp = "2026-11-30T10:01:00Z".parse().unwrap();
        assert!(st.fresh(Channel::Power, later, Duration::from_secs(90)).is_some());
        assert!(st.fresh(Channel::Power, later, Duration::from_secs(30)).is_none());

        let json = serde_json::to_string(&s).unwrap();
        let back: SiteState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }
}
