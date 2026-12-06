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
    /// The catalog entry the device is added from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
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
    // EEBUS devices pair through the EEBUS service, which runs with an `[eebus]` section.
    // The demo simulates every device and runs neither service.
    let demo = crate::demo_mode();
    if matches!(dev.driver, DriverConfig::Eebus { .. }) && d.get("eebus").is_none() && !demo {
        d.insert("eebus", Item::Table(Table::new()));
    }
    // Charge points connect to the OCPP central system, which runs with an `[ocpp]` section.
    if matches!(dev.driver, DriverConfig::Ocpp { .. }) && d.get("ocpp").is_none() && !demo {
        d.insert("ocpp", Item::Table(Table::new()));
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

/// The value at a dotted path (`site`, `site.grid`, `api.listen`) as JSON; `null` when
/// absent.
pub fn get(cfg: &str, path: &str) -> serde_json::Value {
    let v: toml::Value = toml::from_str(cfg).unwrap_or(toml::Value::Table(Default::default()));
    let mut cur = &v;
    for p in path.split('.').filter(|p| !p.is_empty()) {
        let next = match p.parse::<usize>() {
            Ok(i) => cur.as_array().and_then(|a| a.get(i)),
            Err(_) => cur.get(p),
        };
        match next {
            Some(x) => cur = x,
            None => return serde_json::Value::Null,
        }
    }
    serde_json::to_value(cur).unwrap_or(serde_json::Value::Null)
}

fn json_to_item(v: &serde_json::Value, nested: bool) -> Result<Item, String> {
    // Through a one-key document so tables become real tables, not inline ones.
    let t: toml::Value = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    let mut wrap = toml::map::Map::new();
    wrap.insert("x".into(), t);
    let text = toml::to_string(&toml::Value::Table(wrap)).map_err(|e| e.to_string())?;
    let d = text.parse::<DocumentMut>().map_err(|e| e.to_string())?;
    // A list of tables set at a path stays an inline list (`steps = [{ … }, { … }]`): as
    // `[[…]]` sections it would land after the table it belongs to.
    // Tables set inside another table are written inline (`settlement = { type = … }`)
    // next to the other keys of their parent; top-level ones stay sections (`[mqtt]`).
    Ok(match d.get("x").cloned().unwrap_or(Item::None) {
        Item::ArrayOfTables(a) => Item::Value(toml_edit::Value::Array(a.into_array())),
        Item::Table(t) if nested => Item::Value(toml_edit::Value::InlineTable(t.into_inline_table())),
        i => i,
    })
}

/// Sets (or with `null` removes) the value at a dotted path, keeping everything else,
/// comments included. Tables in between are created as needed.
pub fn set(cfg: &str, path: &str, v: &serde_json::Value) -> Result<String, String> {
    if v.is_null() && get(cfg, path).is_null() {
        return Ok(cfg.to_owned());
    }
    let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
    let (last, parents) = parts.split_last().ok_or("empty path")?;
    // `list.N` removed: the list is rewritten without that entry.
    if v.is_null()
        && let Ok(n) = last.parse::<usize>()
    {
        let list_path = parents.join(".");
        let mut list = get(cfg, &list_path).as_array().cloned().unwrap_or_default();
        if n < list.len() {
            list.remove(n);
        }
        let next = if list.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Array(list)
        };
        return set(cfg, &list_path, &next);
    }
    let mut d = doc(cfg)?;
    let mut t: &mut dyn toml_edit::TableLike = d.as_table_mut();
    let mut i = 0;
    while i < parents.len() {
        let p = parents[i];
        // `name.N` addresses the N-th entry of an array of tables (`[[name]]`).
        if let Some(n) = parents.get(i + 1).and_then(|x| x.parse::<usize>().ok()) {
            if t.get(p).is_none() {
                t.insert(p, Item::ArrayOfTables(ArrayOfTables::new()));
            }
            t = match t.get_mut(p) {
                Some(Item::ArrayOfTables(a)) => {
                    if n == a.len() {
                        a.push(Table::new());
                    }
                    a.get_mut(n).ok_or_else(|| format!("`{p}` has no entry {n}"))?
                }
                // An inline list of tables (`capacity = [{ … }]`).
                Some(Item::Value(toml_edit::Value::Array(a))) => {
                    if n == a.len() {
                        a.push(toml_edit::InlineTable::new());
                    }
                    a.get_mut(n)
                        .and_then(toml_edit::Value::as_inline_table_mut)
                        .ok_or_else(|| format!("`{p}` has no entry {n}"))?
                }
                _ => return Err(format!("`{p}` is not a list")),
            };
            i += 2;
            continue;
        }
        if t.get(p).is_none() {
            t.insert(p, Item::Table(Table::new()));
        }
        // Plain tables and inline tables (`location = { … }`) alike.
        t = t
            .get_mut(p)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("`{p}` is not a table"))?;
        i += 1;
    }
    if v.is_null() {
        t.remove(last);
    } else {
        let item = json_to_item(v, !parents.is_empty())?;
        // Keep the comment above an existing key.
        let decor = t.key(last).map(|k| k.leaf_decor().clone());
        t.insert(last, item);
        if let (Some(dec), Some(mut k)) = (decor, t.key_mut(last)) {
            *k.leaf_decor_mut() = dec;
        }
    }
    Ok(d.to_string())
}

/// Replaces the device with the same id.
pub fn update_device(cfg: &str, dev: &NewDevice) -> Result<String, String> {
    let mut d = doc(cfg)?;
    let new = table(dev)?;
    let a = d
        .get_mut("device")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or("no devices")?;
    let t = a
        .iter_mut()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(dev.id.as_str()))
        .ok_or_else(|| format!("no device `{}`", dev.id))?;
    let decor = t.decor().clone();
    let mut new = new;
    // What the device form does not edit stays as it was.
    for k in ["catalog", "simulate", "enabled", "poll"] {
        if !new.contains_key(k)
            && let Some(v) = t.get(k)
        {
            new.insert(k, v.clone());
        }
    }
    *t = new;
    *t.decor_mut() = decor;
    Ok(d.to_string())
}

/// Replaces the asset with the same id.
pub fn update_asset(cfg: &str, asset: &NewAsset) -> Result<String, String> {
    let mut d = doc(cfg)?;
    let new = table(asset)?;
    let a = d
        .get_mut("asset")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or("no assets")?;
    let t = a
        .iter_mut()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(asset.id.as_str()))
        .ok_or_else(|| format!("no asset `{}`", asset.id))?;
    let decor = t.decor().clone();
    *t = new;
    *t.decor_mut() = decor;
    Ok(d.to_string())
}

fn remove_where(d: &mut DocumentMut, array: &str, f: impl Fn(&Table) -> bool) -> usize {
    let Some(a) = d.get_mut(array).and_then(Item::as_array_of_tables_mut) else {
        return 0;
    };
    let before = a.len();
    a.retain(|t| !f(t));
    before - a.len()
}

/// Removes a device together with the assets that belong to it.
pub fn remove_device(cfg: &str, id: &str) -> Result<String, String> {
    let mut d = doc(cfg)?;
    if remove_where(&mut d, "device", |t| {
        t.get("id").and_then(|v| v.as_str()) == Some(id)
    }) == 0
    {
        return Err(format!("no device `{id}`"));
    }
    remove_where(&mut d, "asset", |t| {
        t.get("device").and_then(|v| v.as_str()) == Some(id)
    });
    Ok(d.to_string())
}

/// Removes an asset and the goals that refer to it.
pub fn remove_asset(cfg: &str, id: &str) -> Result<String, String> {
    let mut d = doc(cfg)?;
    if remove_where(&mut d, "asset", |t| {
        t.get("id").and_then(|v| v.as_str()) == Some(id)
    }) == 0
    {
        return Err(format!("no asset `{id}`"));
    }
    remove_where(&mut d, "goal", |t| {
        t.get("asset").and_then(|v| v.as_str()) == Some(id)
    });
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
    fn an_eebus_device_brings_the_eebus_section() {
        let dev: NewDevice = serde_json::from_value(serde_json::json!({
            "id": "wallbox", "driver": "eebus", "ski": "0123456789abcdef0123456789abcdef01234567", "kind": "wallbox"
        }))
        .unwrap();
        let out = add_device(CFG, &dev).unwrap();
        assert!(out.contains("[eebus]"), "{out}");
        let v: toml::Value = toml::from_str(&out).unwrap();
        assert!(v.get("eebus").is_some_and(toml::Value::is_table));
    }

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
        let out = set(&out, "site.grid.fuse", &serde_json::json!(35.0)).unwrap();
        let out = set(
            &out,
            "site.location",
            &serde_json::json!({"latitude": 1.0, "longitude": 2.0}),
        )
        .unwrap();
        let inline = "[site]\nlocation = { latitude = 52.5, longitude = 13.4 }\n";
        let out2 = set(inline, "site.location.latitude", &serde_json::json!(48.1)).unwrap();
        assert!(out2.contains("latitude = 48.1"), "{out2}");
        assert!(out.starts_with("# my house"));
        assert_eq!(get(&out, "site.grid.fuse"), serde_json::json!(35.0));
        assert_eq!(get(&out, "site.name"), serde_json::json!("Home"));
        let out = set(&out, "mqtt", &serde_json::json!({"host": "broker", "port": 1883})).unwrap();
        assert!(out.contains("[mqtt]"), "{out}");
        let out = set(&out, "mqtt", &serde_json::Value::Null).unwrap();
        let out = set(&out, "prices.0.provider", &serde_json::json!("energy_charts")).unwrap();
        let out = set(&out, "prices.0.zone", &serde_json::json!("NL")).unwrap();
        assert!(out.contains("[[prices]]"), "{out}");
        assert_eq!(get(&out, "prices.0.zone"), serde_json::json!("NL"));
        assert!(!out.contains("[mqtt]"));
        let out = remove_device(&out, "meter").unwrap();
        assert!(!out.contains("id = \"meter\""));
        assert!(!out.contains("[[asset]]"), "{out}");
        let (r2, l) = storage(&out);
        assert_eq!(r2.logs, 7);
        assert_eq!(l, LogLevel::Debug);
    }
}

#[cfg(test)]
mod list_in_table_tests {
    use super::*;

    #[test]
    fn new_list_inside_a_table_with_later_tables() {
        let cfg = "[tariff]\nvat = 0.19\nexport = { type = \"fixed\", price = 0.08 }\n\n[[prices]]\nprovider = \"x\"\n\n[forecast]\na = 1\n";
        let c = set(cfg, "tariff.capacity.0.type", &serde_json::json!("peak")).unwrap();
        let c = set(&c, "tariff.capacity.0.price", &serde_json::json!(48.0)).unwrap();
        let c = set(&c, "tariff.export.fee", &serde_json::json!(0.01)).unwrap();
        let steps = serde_json::json!([{ "up_to_kw": 2.0, "amount": 120.0 }, { "amount": 420.0 }]);
        // An inline list (as country templates write it) is edited in place too.
        let inline = set(
            "[tariff]\nvat = 0.2\n",
            "tariff.capacity",
            &serde_json::json!([{ "type": "peak", "price": 0.0 }]),
        )
        .unwrap();
        let inline = set(&inline, "tariff.capacity.0.price", &serde_json::json!(48.0)).unwrap();
        let inline = set(
            &inline,
            "tariff.capacity.1.type",
            &serde_json::json!("contracted"),
        )
        .unwrap();
        let iv: toml::Value = toml::from_str(&inline).unwrap_or_else(|e| panic!("{e}\n{inline}"));
        assert_eq!(iv["tariff"]["capacity"][0]["price"].as_float(), Some(48.0));
        assert_eq!(iv["tariff"]["capacity"][1]["type"].as_str(), Some("contracted"));
        let inline = set(&inline, "tariff.capacity.0", &serde_json::Value::Null).unwrap();
        let iv: toml::Value = toml::from_str(&inline).unwrap();
        assert_eq!(
            iv["tariff"]["capacity"].as_array().map(Vec::len),
            Some(1),
            "{inline}"
        );
        let c = set(&c, "tariff.capacity.0.steps", &steps).unwrap();
        let v: toml::Value = toml::from_str(&c).unwrap_or_else(|e| panic!("{e}\n{c}"));
        assert_eq!(v["tariff"]["capacity"][0]["type"].as_str(), Some("peak"));
        assert_eq!(
            v["tariff"]["capacity"][0]["steps"][1]["amount"].as_float(),
            Some(420.0)
        );
        assert_eq!(v["prices"][0]["provider"].as_str(), Some("x"));
        let c = set(&c, "tariff.capacity", &serde_json::Value::Null).unwrap();
        let v: toml::Value = toml::from_str(&c).unwrap();
        assert!(v["tariff"].get("capacity").is_none(), "{c}");
    }
}

/// Moves secrets out of the settings text: passwords, tokens, client secrets and meter keys
/// that are written in plain text are replaced by `"secret:<name>"`; the values are returned
/// for `secrets.toml`. Values that already refer to a secret are left alone.
pub fn extract_secrets(cfg: &str) -> Result<(String, Vec<(String, String)>), String> {
    let mut d = doc(cfg)?;
    let mut out = Vec::new();
    let mut take = |t: &mut dyn toml_edit::TableLike, keys: &[&str], prefix: &str| {
        for k in keys {
            let Some(v) = t.get(k).and_then(|i| i.as_str()).map(str::to_owned) else {
                continue;
            };
            if v.is_empty() || v.starts_with("secret:") {
                continue;
            }
            let name: String = format!("{prefix}_{k}")
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if let Some(i) = t.get_mut(k) {
                *i = toml_edit::value(format!("secret:{name}"));
            }
            out.push((name, v));
        }
    };
    if let Some(t) = d.get_mut("mqtt").and_then(Item::as_table_like_mut) {
        take(t, &["password"], "mqtt");
    }
    for section in ["prices", "device", "notify"] {
        let Some(a) = d.get_mut(section).and_then(Item::as_array_of_tables_mut) else {
            continue;
        };
        for (i, t) in a.iter_mut().enumerate() {
            let id = t
                .get("id")
                .and_then(|v| v.as_str())
                .map_or_else(|| i.to_string(), str::to_owned);
            let prefix = format!("{section}_{id}");
            let mut keys = vec!["password", "token", "client_secret", "api_key", "bearer"];
            // `key` is a secret only for meters; elsewhere it names a device part.
            if t.get("driver").and_then(|v| v.as_str()) == Some("meter") {
                keys.push("key");
            }
            take(t, &keys, &prefix);
        }
    }
    Ok((d.to_string(), out))
}

/// Adds or replaces entries in the text of `secrets.toml`.
pub fn merge_secrets(text: &str, new: &[(String, String)]) -> Result<String, String> {
    let mut d = doc(text)?;
    for (k, v) in new {
        d[k.as_str()] = toml_edit::value(v.as_str());
    }
    Ok(d.to_string())
}

#[cfg(test)]
mod secret_tests {
    use super::*;

    #[test]
    fn plain_secrets_move_out() {
        let cfg = "[mqtt]\nhost = \"b\"\npassword = \"hunter2\"\n\n[[prices]]\nprovider = \"tibber\"\ntoken = \"t0k\"\n\n[[device]]\nid = \"grid-meter\"\ndriver = \"meter\"\nkey = \"0011\"\n\n[[device]]\nid = \"x\"\ndriver = \"shelly\"\nkey = \"part\"\n\n[[asset]]\nid = \"a\"\nkey = \"inverter\"\n";
        let (out, s) = extract_secrets(cfg).unwrap();
        assert!(out.contains("password = \"secret:mqtt_password\""), "{out}");
        assert!(out.contains("token = \"secret:prices_0_token\""), "{out}");
        assert!(out.contains("key = \"secret:device_grid-meter_key\""), "{out}");
        assert!(
            out.contains("key = \"part\"") && out.contains("key = \"inverter\""),
            "{out}"
        );
        assert_eq!(s.len(), 3);
        // Running it again changes nothing.
        let (again, s2) = extract_secrets(&out).unwrap();
        assert_eq!(again, out);
        assert!(s2.is_empty());
        let merged = merge_secrets("# mine\nold = \"1\"\n", &s).unwrap();
        assert!(
            merged.starts_with("# mine") && merged.contains("mqtt_password = \"hunter2\""),
            "{merged}"
        );
    }
}
