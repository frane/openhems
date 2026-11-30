//! One writer per control point: the highest origin wins; safety and grid caps only lower
//! values (requirements R-7.1).

use std::collections::BTreeMap;

use openhems_model::{AssetId, Command, Control, Origin, Value};

/// A cap on a control point (e.g. maximum current for fuse protection).
#[derive(Clone, Debug, PartialEq)]
pub struct Cap {
    pub asset: AssetId,
    pub control: Control,
    pub max: f64,
    pub origin: Origin,
    pub reason: openhems_model::Reason,
}

/// Whether larger values of this control mean more consumption, so caps apply.
fn cappable(c: Control) -> bool {
    matches!(
        c,
        Control::PowerSetpoint | Control::PowerLimit(_) | Control::CurrentLimit | Control::Curtailment
    )
}

fn with_value(v: &Value, x: f64) -> Value {
    match v {
        Value::Power(_) => Value::Power(openhems_units::Power::watts(x)),
        Value::Current(_) => Value::Current(openhems_units::Current::amps(x)),
        _ => Value::Number(x),
    }
}

/// Resolves commands: per (asset, control) the command with the highest origin wins (the
/// later one among equals); then caps lower numeric values. A cap without a command
/// becomes a command of its own.
pub fn resolve(commands: Vec<Command>, caps: &[Cap], now: jiff::Timestamp) -> Vec<Command> {
    let mut best: BTreeMap<(AssetId, Control), Command> = BTreeMap::new();
    for c in commands.into_iter().filter(|c| c.is_valid_at(now)) {
        let key = (c.asset.clone(), c.control);
        match best.get(&key) {
            Some(b) if b.origin > c.origin => {}
            _ => {
                best.insert(key, c);
            }
        }
    }
    for cap in caps {
        let key = (cap.asset.clone(), cap.control);
        match best.get_mut(&key) {
            Some(c) if cappable(cap.control) => {
                if let Some(x) = c.value.as_f64()
                    && x > cap.max
                {
                    c.value = with_value(&c.value, cap.max);
                    if cap.origin > c.origin {
                        c.origin = cap.origin;
                    }
                    c.reason = cap.reason.clone().with("requested", x);
                }
            }
            Some(_) => {}
            None => {
                let value = match cap.control {
                    Control::CurrentLimit => Value::Current(openhems_units::Current::amps(cap.max)),
                    Control::PowerLimit(_) | Control::PowerSetpoint => {
                        Value::Power(openhems_units::Power::watts(cap.max))
                    }
                    _ => Value::Number(cap.max),
                };
                best.insert(
                    key,
                    Command::new(
                        cap.asset.clone(),
                        cap.control,
                        value,
                        cap.origin,
                        cap.reason.clone(),
                    ),
                );
            }
        }
    }
    best.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_model::Reason;
    use openhems_units::Current;

    #[test]
    fn precedence_and_caps() {
        let id = AssetId::new("wb");
        let now: jiff::Timestamp = "2026-11-30T10:00:00Z".parse().unwrap();
        let plan = Command::new(
            id.clone(),
            Control::CurrentLimit,
            Value::Current(Current::amps(16.0)),
            Origin::Plan,
            Reason::new("plan"),
        );
        let owner = Command::new(
            id.clone(),
            Control::CurrentLimit,
            Value::Current(Current::amps(10.0)),
            Origin::Owner,
            Reason::new("owner"),
        );
        let out = resolve(vec![owner.clone(), plan.clone()], &[], now);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].origin, Origin::Owner);

        let cap = Cap {
            asset: id.clone(),
            control: Control::CurrentLimit,
            max: 8.0,
            origin: Origin::Safety,
            reason: Reason::new("fuse"),
        };
        let out = resolve(vec![plan.clone()], std::slice::from_ref(&cap), now);
        assert_eq!(out[0].value, Value::Current(Current::amps(8.0)));
        assert_eq!(out[0].origin, Origin::Safety);
        // A cap never raises.
        let low = Command::new(
            id.clone(),
            Control::CurrentLimit,
            Value::Current(Current::amps(6.0)),
            Origin::Plan,
            Reason::new("p"),
        );
        let out = resolve(vec![low], &[cap], now);
        assert_eq!(out[0].value, Value::Current(Current::amps(6.0)));
        // Expired commands drop out.
        let old = plan.until("2026-11-30T09:00:00Z".parse().unwrap());
        assert!(resolve(vec![old], &[], now).is_empty());
    }
}
