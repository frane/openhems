//! A read-only view on the latest measurements of the whole site, for drivers whose
//! device needs values measured by other devices (an external optimizer that is sent the
//! site's figures, a ventilation unit that takes the room temperature of a thermostat).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use jiff::Timestamp;
use openhems_model::{AssetId, AssetKind, Channel, Value};

/// The latest value of each channel of each asset, with the asset kinds.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub kinds: BTreeMap<AssetId, AssetKind>,
    pub values: BTreeMap<(AssetId, Channel), (Value, Timestamp)>,
}

impl Snapshot {
    /// Latest value of a channel of an asset.
    pub fn latest(&self, asset: &str, channel: Channel) -> Option<(Value, Timestamp)> {
        self.values.get(&(AssetId::new(asset), channel)).cloned()
    }

    /// Assets of a kind.
    pub fn assets(&self, kind: AssetKind) -> Vec<AssetId> {
        self.kinds
            .iter()
            .filter(|(_, k)| **k == kind)
            .map(|(a, _)| a.clone())
            .collect()
    }

    /// Sum of a channel over all assets of a kind that report it, if any does and the
    /// value is not older than `max_age_s` at `now`.
    pub fn total(&self, kind: AssetKind, channel: Channel, now: Timestamp, max_age_s: i64) -> Option<f64> {
        let mut sum = None;
        for a in self.assets(kind) {
            if let Some((v, at)) = self.values.get(&(a, channel))
                && now.as_second() - at.as_second() <= max_age_s
                && let Some(x) = v.as_f64()
            {
                *sum.get_or_insert(0.0) += x;
            }
        }
        sum
    }
}

/// The view shared between the runtime (writer) and drivers (readers).
#[derive(Clone, Debug, Default)]
pub struct SiteView(Arc<RwLock<Snapshot>>);

impl SiteView {
    pub fn new() -> Self {
        Self::default()
    }

    /// A copy of the current snapshot.
    pub fn snapshot(&self) -> Snapshot {
        self.0.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn set_kinds(&self, kinds: impl IntoIterator<Item = (AssetId, AssetKind)>) {
        if let Ok(mut s) = self.0.write() {
            s.kinds = kinds.into_iter().collect();
        }
    }

    pub fn record(&self, asset: &AssetId, channel: Channel, value: Value, at: Timestamp) {
        if let Ok(mut s) = self.0.write() {
            s.values.insert((asset.clone(), channel), (value, at));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_units::Power;

    #[test]
    fn totals_by_kind() {
        let v = SiteView::new();
        v.set_kinds([
            (AssetId::new("pv1"), AssetKind::Pv),
            (AssetId::new("pv2"), AssetKind::Pv),
            (AssetId::new("grid"), AssetKind::Grid),
        ]);
        let t = Timestamp::from_second(1000).unwrap();
        v.record(
            &AssetId::new("pv1"),
            Channel::Power,
            Value::Power(Power::watts(-1000.0)),
            t,
        );
        v.record(
            &AssetId::new("pv2"),
            Channel::Power,
            Value::Power(Power::watts(-500.0)),
            t,
        );
        let s = v.snapshot();
        assert_eq!(s.total(AssetKind::Pv, Channel::Power, t, 60), Some(-1500.0));
        assert_eq!(s.total(AssetKind::Grid, Channel::Power, t, 60), None);
        let later = Timestamp::from_second(2000).unwrap();
        assert_eq!(s.total(AssetKind::Pv, Channel::Power, later, 60), None);
    }
}
