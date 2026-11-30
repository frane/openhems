//! Edits of the configuration file that keep its comments and layout: adding devices and
//! assets (from discovery or by hand) and storage settings.

use openhems_drivers::DriverConfig;
use openhems_model::{AssetId, AssetKind};
use openhems_store::{LogLevel, Retention};
use serde::{Deserialize, Serialize};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

/// A device to add.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewDevice {
    pub id: String,
    #[serde(flatten)]
    pub driver: DriverConfig,
    #[serde(default)]
    pub read_only: bool,
}

/// An asset to add (what a device's part is in the house).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewAsset {
    pub id: AssetId,
    pub name: String,
    pub kind: AssetKind,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub parent: Option<AssetId>,
    /// Kind-specific parameters (as in the configuration file).
    #[serde(default)]
    pub params: Option<serde_json::Value>,
}

fn valid_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("`{id}`: use letters, digits, - and _"));
    }
    Ok(())
}

fn doc(cfg: &str) -> Result<DocumentMut, String> {
    cfg.parse::<DocumentMut>().map_err(|e| e.to_string())
}

fn ids(d: &DocumentMut, array: &str) -> Vec<String> {
    d.get(array)
        .and_then(Item::as_array_of_tables)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("id").and_then(|v| v.as_str()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Converts any serialisable value to a TOML table.
fn table<T: Serialize>(v: &T) -> Result<Table, String> {
    let text = toml::to_string(v).map_err(|e| e.to_string())?;
    let d = text.parse::<DocumentMut>().map_err(|e| e.to_string())?;
    Ok(d.as_table().clone())
}

fn push(d: &mut DocumentMut, array: &str, t: Table) {
    if d.get(array).and_then(Item::as_array_of_tables).is_none() {
        d.insert(array, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    if let Some(a) = d.get_mut(array).and_then(Item::as_array_of_tables_mut) {
        a.push(t);
    }
}

pub fn add_device(cfg: &str, dev: &NewDevice) -> Result<String, String> {
    valid_id(&dev.id)?;
    let mut d = doc(cfg)?;
    if ids(&d, "device").contains(&dev.id) {
        return Err(format!("a device `{}` exists already", dev.id));
    }
    push(&mut d, "device", table(dev)?);
    Ok(d.to_string())
}

pub fn add_asset(cfg: &str, a: &NewAsset) -> Result<String, String> {
    valid_id(a.id.as_str())?;
    let mut d = doc(cfg)?;
    if ids(&d, "asset").contains(&a.id.to_string()) {
        return Err(format!("an asset `{}` exists already", a.id));
    }
    push(&mut d, "asset", table(a)?);
    Ok(d.to_string())
}

/// The storage settings in a configuration.
pub fn storage(cfg: &str) -> (Retention, LogLevel) {
    #[derive(Deserialize, Default)]
    struct Store {
        #[serde(default)]
        retention_days: Option<u64>,
        #[serde(default)]
        retention: Option<Retention>,
    }
    #[derive(Deserialize, Default)]
    struct Logging {
        #[serde(default)]
        level: LogLevel,
    }
    #[derive(Deserialize, Default)]
    struct Cfg {
        #[serde(default)]
        store: Store,
        #[serde(default)]
        logging: Logging,
    }
    let c: Cfg = toml::from_str(cfg).unwrap_or_default();
    let mut r = c.store.retention.unwrap_or_default();
    if let Some(d) = c.store.retention_days.filter(|d| *d != 14) {
        r.samples = d;
    }
    (r, c.logging.level)
}

pub fn set_storage(cfg: &str, r: &Retention, level: LogLevel) -> Result<String, String> {
    let mut d = doc(cfg)?;
    if !d.contains_key("store") {
        d.insert("store", Item::Table(Table::new()));
    }
    let store = d["store"].as_table_mut().ok_or("[store] is not a table")?;
    store.remove("retention_days");
    let mut t = Table::new();
    for (k, v) in [
        ("samples", r.samples),
        ("minute_rollups", r.minute_rollups),
        ("logs", r.logs),
        ("events", r.events),
        ("decisions", r.decisions),
        ("journal", r.journal),
        ("plans", r.plans),
    ] {
        t[k] = value(v as i64);
    }
    store.insert("retention", Item::Table(t));
    if !d.contains_key("logging") {
        d.insert("logging", Item::Table(Table::new()));
    }
    let lvl = serde_json::to_value(level)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "info".into());
    d["logging"]["level"] = value(lvl);
    Ok(d.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = "# my house\n[site]\nname = \"Home\"\n\n[[device]]\nid = \"inverter\"\ndriver = \"sunspec\"\nhost = \"192.168.1.50\"\n";

    #[test]
    fn adds_and_keeps_comments() {
        let dev: NewDevice = serde_json::from_value(serde_json::json!({
            "id": "meter", "driver": "shelly", "host": "192.168.1.40", "kind": "three_phase_meter"
        }))
        .unwrap();
        let out = add_device(CFG, &dev).unwrap();
        assert!(out.starts_with("# my house"));
        assert!(out.contains("[[device]]\nid = \"meter\""), "{out}");
        assert!(add_device(&out, &dev).is_err());
        let a = NewAsset {
            id: AssetId::new("grid"),
            name: "Grid".into(),
            kind: AssetKind::Grid,
            device: Some("meter".into()),
            key: Some("meter".into()),
            parent: None,
            params: None,
        };
        let out = add_asset(&out, &a).unwrap();
        assert!(out.contains("[[asset]]"));
        let r = Retention {
            logs: 7,
            ..Retention::default()
        };
        let out = set_storage(&out, &r, LogLevel::Debug).unwrap();
        let (r2, l) = storage(&out);
        assert_eq!(r2.logs, 7);
        assert_eq!(l, LogLevel::Debug);
    }
}
