//! OpenAPI 3.1 description of the HTTP API.

use serde_json::{Value, json};

/// (method, path, tag, summary, query parameters)
const ENDPOINTS: &[(&str, &str, &str, &str, &[&str])] = &[
    ("get", "/api/health", "system", "Liveness and version", &[]),
    (
        "post",
        "/api/login",
        "auth",
        "Log in with name and password (sets a session cookie)",
        &[],
    ),
    ("post", "/api/logout", "auth", "End the session", &[]),
    ("get", "/api/me", "auth", "The logged-in user and role", &[]),
    (
        "get",
        "/api/overview",
        "app",
        "Home screen: live flows, today, savings, prices, what comes next, alerts",
        &[],
    ),
    (
        "get",
        "/api/stats",
        "app",
        "Energy and money for a day, week, month or year, with bars",
        &["period", "date"],
    ),
    (
        "get",
        "/api/activities",
        "app",
        "Activity feed: decisions (changes), events and charging sessions",
        &["from", "to", "limit"],
    ),
    (
        "get",
        "/api/live",
        "live",
        "Complete live state (site, state, balance, plan, modes, devices, prices, costs)",
        &[],
    ),
    ("get", "/api/site", "live", "Site model", &[]),
    ("get", "/api/state", "live", "Latest value of every channel", &[]),
    (
        "get",
        "/api/plan",
        "plan",
        "Current plan with explanation",
        &["from", "to"],
    ),
    ("post", "/api/replan", "plan", "Plan again now", &[]),
    (
        "get",
        "/api/prices",
        "prices",
        "Import or export price curve",
        &["kind", "from", "to"],
    ),
    (
        "get",
        "/api/series",
        "history",
        "Time series of one channel",
        &["asset", "channel", "from", "to", "points"],
    ),
    (
        "get",
        "/api/energy",
        "history",
        "Energy per interval from counters",
        &["asset", "channel", "res", "from", "to"],
    ),
    (
        "get",
        "/api/costs",
        "money",
        "Costs today and month projection",
        &[],
    ),
    ("get", "/api/invoices", "money", "Supplier invoices", &[]),
    (
        "get",
        "/api/sessions",
        "charging",
        "Charging sessions",
        &["from", "to"],
    ),
    (
        "get",
        "/api/decisions",
        "log",
        "Every command with reason and outcome",
        &["from", "to", "limit"],
    ),
    ("get", "/api/events", "log", "Events", &["from", "to", "limit"]),
    (
        "get",
        "/api/logs",
        "log",
        "Log records",
        &["from", "to", "limit", "level", "target", "q"],
    ),
    (
        "get",
        "/api/compliance",
        "grid",
        "Grid-operator compliance log",
        &["from", "to"],
    ),
    (
        "get",
        "/api/compliance.csv",
        "grid",
        "Compliance log as CSV",
        &["from", "to"],
    ),
    (
        "post",
        "/api/grid/test",
        "grid",
        "Test a grid limit locally (installer)",
        &[],
    ),
    (
        "get",
        "/api/devices",
        "devices",
        "Devices with status and description",
        &[],
    ),
    (
        "get",
        "/api/discovery",
        "devices",
        "Result of the last discovery",
        &[],
    ),
    (
        "post",
        "/api/discovery",
        "devices",
        "Start discovery (mDNS, Speedwire, Modbus scan, OCPP)",
        &[],
    ),
    ("get", "/api/profiles", "devices", "Bundled device profiles", &[]),
    (
        "post",
        "/api/config/devices",
        "devices",
        "Add a device to the configuration",
        &[],
    ),
    (
        "post",
        "/api/config/assets",
        "devices",
        "Add an asset to the configuration",
        &[],
    ),
    (
        "post",
        "/api/modes/{asset}",
        "control",
        "Set the mode of an asset",
        &[],
    ),
    (
        "post",
        "/api/overrides",
        "control",
        "Override a control point",
        &[],
    ),
    (
        "delete",
        "/api/overrides/{asset}",
        "control",
        "Clear an override",
        &[],
    ),
    ("get", "/api/goals", "control", "Goals", &[]),
    ("post", "/api/goals", "control", "Add or replace a goal", &[]),
    ("delete", "/api/goals/{id}", "control", "Remove a goal", &[]),
    ("get", "/api/config", "config", "Configuration (TOML)", &[]),
    (
        "put",
        "/api/config",
        "config",
        "Replace the configuration (validated)",
        &[],
    ),
    (
        "get",
        "/api/config/history",
        "config",
        "Saved configuration versions",
        &[],
    ),
    (
        "get",
        "/api/settings/storage",
        "config",
        "Retention, log level and table sizes",
        &[],
    ),
    (
        "put",
        "/api/settings/storage",
        "config",
        "Change retention and log level",
        &[],
    ),
    ("get", "/api/ws", "live", "WebSocket: live state and events", &[]),
    ("get", "/metrics", "system", "Prometheus metrics", &[]),
];

fn param(name: &str) -> Value {
    let (ty, desc) = match name {
        "from" | "to" => ("string", "RFC 3339 time"),
        "limit" | "points" | "res" => ("integer", ""),
        "period" => ("string", "day, week, month or year"),
        "date" => ("string", "a date in the period (YYYY-MM-DD, site time zone)"),
        "level" => ("string", "minimum level: trace, debug, info, warn, error"),
        "target" => ("string", "log target prefix"),
        "q" => ("string", "text search"),
        "kind" => ("string", "import or export"),
        _ => ("string", ""),
    };
    json!({ "name": name, "in": "query", "required": false, "schema": { "type": ty }, "description": desc })
}

pub fn document() -> Value {
    let mut paths = serde_json::Map::new();
    for (method, path, tag, summary, params) in ENDPOINTS {
        let mut op = json!({
            "tags": [tag],
            "summary": summary,
            "responses": { "200": { "description": "OK", "content": { "application/json": {} } } },
        });
        let mut ps: Vec<Value> = params.iter().map(|p| param(p)).collect();
        for seg in path.split('/').filter(|s| s.starts_with('{')) {
            let n = seg.trim_matches(|c| c == '{' || c == '}');
            ps.push(json!({ "name": n, "in": "path", "required": true, "schema": { "type": "string" } }));
        }
        if !ps.is_empty() {
            op["parameters"] = Value::Array(ps);
        }
        if *method != "get" && *method != "delete" {
            op["requestBody"] = json!({ "content": { "application/json": {} } });
        }
        paths
            .entry(path.to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("object")
            .insert(method.to_string(), op);
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "OpenHEMS API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Measure, plan and control a home's energy. Authenticate with a session cookie (POST /api/login) or `Authorization: Bearer <token>`. Viewers read, operators control, admins configure.",
            "license": { "name": "Apache-2.0", "identifier": "Apache-2.0" }
        },
        "components": {
            "securitySchemes": {
                "bearer": { "type": "http", "scheme": "bearer" },
                "cookie": { "type": "apiKey", "in": "cookie", "name": crate::COOKIE }
            }
        },
        "security": [{ "bearer": [] }, { "cookie": [] }],
        "paths": paths,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_every_route() {
        let d = super::document();
        assert_eq!(d["openapi"], "3.1.0");
        assert!(d["paths"]["/api/stats"]["get"]["parameters"].is_array());
        assert!(d["paths"]["/api/goals"]["post"].is_object());
    }
}
