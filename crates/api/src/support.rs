//! The diagnostics file for bug reports.

use jiff::Timestamp;
use openhems_units::{Interval, interval};
use serde_json::{Value, json};

use crate::{ApiError, AppState};

/// Keys whose values do not belong in a shared file.
fn private(k: &str) -> bool {
    openhems_http::redact::is_secret(k)
        || [
            "username", "user", "email", "account", "vin", "malo", "melo", "address", "street", "zip",
            "postcode",
        ]
        .contains(&k.to_ascii_lowercase().as_str())
}

fn clean(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                let lk = k.to_ascii_lowercase();
                if lk == "latitude" || lk == "longitude" {
                    // Weather and sun need the region, not the house.
                    if let Some(f) = x.as_f64() {
                        *x = json!((f * 10.0).round() / 10.0);
                    }
                } else if private(k) && (x.is_string() || x.is_number()) {
                    *x = Value::String("***".into());
                } else {
                    clean(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(clean),
        _ => {}
    }
}

pub async fn bundle(s: &AppState, hours: i64) -> Result<Value, ApiError> {
    let now = Timestamp::now();
    let cfg_text = s.config.read().await.clone();
    let mut cfg: Value = toml::from_str::<toml::Value>(&cfg_text)
        .ok()
        .and_then(|t| serde_json::to_value(t).ok())
        .unwrap_or(Value::Null);
    clean(&mut cfg);
    let live = s.live.borrow().clone();
    let mut devices = serde_json::to_value(&live.devices).unwrap_or(Value::Null);
    clean(&mut devices);
    let w = Interval::new(
        interval::sub(now, std::time::Duration::from_secs(hours as u64 * 3600)),
        now,
    );
    let logs = s
        .store
        .logs(w, openhems_store::LogLevel::Trace, None, None, 50_000)
        .unwrap_or_default();
    let mut logs = serde_json::to_value(logs).unwrap_or(Value::Null);
    clean(&mut logs);
    let mut readings = serde_json::to_value(&live.state).unwrap_or(Value::Null);
    clean(&mut readings);
    Ok(json!({
        "generated": now,
        "version": s.version,
        "system": { "os": std::env::consts::OS, "arch": std::env::consts::ARCH },
        "diagnose_until": live.diagnose_until,
        "configuration": cfg,
        "devices": devices,
        "readings": readings,
        "findings": live.findings,
        "grid_phase": live.grid_phase,
        "logs": logs,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn removes_private_values() {
        let mut v = serde_json::json!({"site": {"location": {"latitude": 52.4321, "longitude": 13.2468}},
            "device": [{"id": "wb", "host": "192.168.1.5", "password": "x", "vin": "WVW123"}]});
        super::clean(&mut v);
        assert_eq!(v["site"]["location"]["latitude"], 52.4);
        assert_eq!(v["device"][0]["password"], "***");
        assert_eq!(v["device"][0]["vin"], "***");
        assert_eq!(v["device"][0]["host"], "192.168.1.5");
    }
}
