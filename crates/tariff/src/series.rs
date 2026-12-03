//! Time series from any JSON API: a list of items, each with a start (and optionally an
//! end) and a value. Prices, CO₂ intensity and PV forecasts of many services fit this
//! shape, so a service is a few lines of configuration instead of code.

use std::collections::BTreeMap;

use jiff::Timestamp;
use openhems_http::{Http, Request};
use openhems_units::Interval;
use serde::{Deserialize, Serialize};

use crate::providers::Error;

/// Where the series is and how its items read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeriesSpec {
    /// URL; `{today}`, `{yesterday}`, `{tomorrow}`, `{day_after}` (dates, UTC),
    /// `{hour}` (this hour, RFC 3339), `{in_48h}`, `{hour_unix}` and `{in_7d_unix}` are filled in.
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Pointer to the array of items ("" when the response is the array).
    #[serde(default)]
    pub items: String,
    /// Only items whose field equals the value, as `field=value`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Pointer (within an item) to the start time: RFC 3339, a UTC date-time without
    /// offset, or Unix seconds / milliseconds.
    pub start: String,
    /// Pointer to the end time; without it, intervals run to the next start.
    #[serde(default)]
    pub end: Option<String>,
    /// Pointer to the value.
    pub value: String,
    #[serde(default = "one")]
    pub scale: f64,
    /// Interval length in minutes when it cannot be derived (last item, single item).
    #[serde(default = "sixty")]
    pub step_minutes: u32,
    /// The time marks the end of the interval, not its start.
    #[serde(default)]
    pub time_is_end: bool,
    /// Further arrays of items in the same answer (e.g. `/today` and `/tomorrow`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_items: Vec<String>,
    /// Further addresses whose answers have the same shape (today's and tomorrow's file).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_urls: Vec<String>,
    /// Times and values in two parallel arrays instead of items: pointers to both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<(String, String)>,
    /// A JSON body to POST (GraphQL and similar); date placeholders are filled in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Further bodies posted to the same address (tomorrow's query).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_bodies: Vec<String>,
    /// IANA time zone of date-times without an offset (UTC when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

impl Default for SeriesSpec {
    fn default() -> Self {
        Self {
            url: String::new(),
            headers: BTreeMap::new(),
            items: String::new(),
            filter: None,
            start: String::new(),
            end: None,
            value: String::new(),
            scale: 1.0,
            step_minutes: 60,
            time_is_end: false,
            more_items: Vec::new(),
            more_urls: Vec::new(),
            columns: None,
            body: None,
            more_bodies: Vec::new(),
            timezone: None,
        }
    }
}

fn one() -> f64 {
    1.0
}
fn sixty() -> u32 {
    60
}

/// Resolves a JSON pointer with `[field=value]` selection and negative indices.
pub fn lookup<'a>(v: &'a serde_json::Value, pointer: &str) -> Option<&'a serde_json::Value> {
    if pointer.is_empty() || pointer == "/" {
        return Some(v);
    }
    let mut cur = v;
    for seg in pointer.trim_start_matches('/').split('/') {
        let seg = seg.replace("~1", "/").replace("~0", "~");
        cur = match cur {
            serde_json::Value::Array(a) if seg.starts_with('[') && seg.ends_with(']') => {
                let (k, want) = seg[1..seg.len() - 1].split_once('=')?;
                a.iter().find(|e| e.get(k).is_some_and(|f| field_eq(f, want)))?
            }
            serde_json::Value::Object(m) => m.get(&seg)?,
            serde_json::Value::Array(a) => {
                let i: i64 = seg.parse().ok()?;
                let i = if i < 0 { a.len() as i64 + i } else { i };
                a.get(usize::try_from(i).ok()?)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

fn field_eq(f: &serde_json::Value, want: &str) -> bool {
    match f {
        serde_json::Value::String(t) => t == want,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|x| want.parse::<f64>() == Ok(x)),
        serde_json::Value::Bool(b) => want == if *b { "true" } else { "false" },
        _ => false,
    }
}

fn number(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// A timestamp in any of the usual encodings.
pub fn time(v: &serde_json::Value) -> Option<Timestamp> {
    if let Some(n) = v.as_f64() {
        let n = n as i64;
        return if n > 100_000_000_000 {
            Timestamp::from_millisecond(n).ok()
        } else {
            Timestamp::from_second(n).ok()
        };
    }
    let s = v.as_str()?.trim();
    // "+0100" offsets without a colon.
    let colon = |s: &str| -> Option<String> {
        let b = s.as_bytes();
        let n = b.len();
        (n > 5 && (b[n - 5] == b'+' || b[n - 5] == b'-') && b[n - 4..].iter().all(u8::is_ascii_digit))
            .then(|| format!("{}:{}", &s[..n - 2], &s[n - 2..]))
    };
    s.parse::<Timestamp>()
        .ok()
        .or_else(|| colon(s).and_then(|c| c.parse().ok()))
        .or_else(|| format!("{s}Z").parse().ok())
        .or_else(|| format!("{s}:00Z").parse().ok())
        // "2026-12-01T10:00Z", "2026-12-01 10:00:00".
        .or_else(|| s.strip_suffix('Z').and_then(|x| format!("{x}:00Z").parse().ok()))
        .or_else(|| format!("{}Z", s.replacen(' ', "T", 1)).parse().ok())
        .or_else(|| s.parse::<i64>().ok().and_then(|n| time(&serde_json::json!(n))))
}

/// A timestamp; date-times without an offset are read in `tz` when given.
pub fn time_in(v: &serde_json::Value, tz: Option<&jiff::tz::TimeZone>) -> Option<Timestamp> {
    if let (Some(tz), Some(s)) = (tz, v.as_str())
        && let Ok(dt) = s.trim().replacen(' ', "T", 1).parse::<jiff::civil::DateTime>()
        && let Ok(t) = tz.to_timestamp(dt)
    {
        return Some(t);
    }
    time(v)
}

/// Fills the date placeholders of a URL.
pub fn fill_url(url: &str, now: Timestamp) -> String {
    let day = |d: i64| {
        Timestamp::from_second(now.as_second() + d * 86_400)
            .map(|t| t.strftime("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let hour = Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(3600)).unwrap_or(now);
    let in48 = Timestamp::from_second(hour.as_second() + 48 * 3600).unwrap_or(now);
    url.replace("{today}", &day(0))
        .replace("{yesterday}", &day(-1))
        .replace("{tomorrow}", &day(1))
        .replace("{day_after}", &day(2))
        .replace("{hour}", &hour.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .replace("{in_48h}", &in48.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .replace("{hour_unix}", &hour.as_second().to_string())
        .replace("{in_7d_unix}", &(hour.as_second() + 7 * 86_400).to_string())
}

/// Parses a response into intervals and scaled values, sorted by start.
pub fn parse(spec: &SeriesSpec, body: &[u8]) -> Result<Vec<(Interval, f64)>, Error> {
    let doc: serde_json::Value = serde_json::from_slice(body).map_err(Error::parse)?;
    // Parallel arrays become items of the form [time, value].
    let zipped: Vec<serde_json::Value>;
    let (items, spec) = if let Some((t, v)) = &spec.columns {
        let ts = lookup(&doc, t)
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        let vs = lookup(&doc, v)
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        zipped = ts
            .into_iter()
            .zip(vs)
            .map(|(a, b)| serde_json::json!([a, b]))
            .collect();
        let mut sp = spec.clone();
        sp.start = "/0".into();
        sp.value = "/1".into();
        sp.end = None;
        (zipped.iter().collect::<Vec<_>>(), std::borrow::Cow::Owned(sp))
    } else {
        // A single object (an API that reports only the latest value) is a list of one.
        let found =
            lookup(&doc, &spec.items).ok_or_else(|| Error::Parse(format!("no array at `{}`", spec.items)))?;
        let mut all: Vec<&serde_json::Value> = match found.as_array() {
            Some(a) => a.iter().collect(),
            None if found.is_object() => vec![found],
            None => return Err(Error::Parse(format!("no array at `{}`", spec.items))),
        };
        for p in &spec.more_items {
            if let Some(a) = lookup(&doc, p).and_then(|v| v.as_array()) {
                all.extend(a.iter());
            }
        }
        (all, std::borrow::Cow::Borrowed(spec))
    };
    let spec: &SeriesSpec = &spec;
    let tz = match spec.timezone.as_deref() {
        Some(z) => Some(jiff::tz::TimeZone::get(z).map_err(Error::parse)?),
        None => None,
    };
    let tz = tz.as_ref();
    let filter = spec.filter.as_deref().and_then(|f| f.split_once('='));
    let step = i64::from(spec.step_minutes) * 60;
    let mut rows: Vec<(Timestamp, Option<Timestamp>, f64)> = Vec::new();
    for it in items {
        if let Some((k, want)) = filter
            && !lookup(it, k).is_some_and(|f| field_eq(f, want))
        {
            continue;
        }
        let (Some(t), Some(v)) = (
            lookup(it, &spec.start).and_then(|x| time_in(x, tz)),
            lookup(it, &spec.value).and_then(number),
        ) else {
            continue;
        };
        let end = spec
            .end
            .as_deref()
            .and_then(|e| lookup(it, e))
            .and_then(|x| time_in(x, tz));
        let (s, e) = if spec.time_is_end {
            (
                Timestamp::from_second(t.as_second() - step).map_err(Error::parse)?,
                Some(t),
            )
        } else {
            (t, end)
        };
        rows.push((s, e, v * spec.scale));
    }
    rows.sort_by_key(|r| r.0);
    rows.dedup_by_key(|r| r.0);
    let mut out = Vec::with_capacity(rows.len());
    for (i, (s, e, v)) in rows.iter().enumerate() {
        let next = rows
            .get(i + 1)
            .map(|r| r.0)
            .filter(|n| n.as_second() - s.as_second() <= 2 * step);
        let end = e
            .or(next)
            .unwrap_or_else(|| Timestamp::from_second(s.as_second() + step).unwrap_or(*s));
        if end > *s {
            out.push((Interval::new(*s, end), *v));
        }
    }
    Ok(out)
}

/// Fetches and parses a series.
pub async fn fetch(
    spec: &SeriesSpec,
    http: &dyn Http,
    now: Timestamp,
) -> Result<Vec<(Interval, f64)>, Error> {
    let mut out = Vec::new();
    let calls: Vec<(&String, Option<&String>)> = std::iter::once((&spec.url, spec.body.as_ref()))
        .chain(spec.more_urls.iter().map(|u| (u, spec.body.as_ref())))
        .chain(spec.more_bodies.iter().map(|b| (&spec.url, Some(b))))
        .collect();
    for (i, (url, body)) in calls.into_iter().enumerate() {
        let mut req = match body {
            Some(b) => {
                let mut r = Request::post(fill_url(url, now)).header("Content-Type", "application/json");
                r.body = Some(fill_url(b, now).into_bytes());
                r
            }
            None => Request::get(fill_url(url, now)),
        };
        for (k, v) in &spec.headers {
            req = req.header(k, v);
        }
        let r = http.send(req).await?;
        // Later files (tomorrow's prices) may not exist yet.
        if i > 0 && !r.is_success() {
            continue;
        }
        r.check()?;
        out.extend(parse(spec, &r.body)?);
    }
    out.sort_by_key(|r| r.0.start);
    out.dedup_by_key(|r| r.0.start);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_filters_units_and_time_formats() {
        let spec = SeriesSpec {
            url: "https://x/{today}".into(),
            headers: BTreeMap::new(),
            items: "/indicator/values".into(),
            filter: Some("geo_name=Península".into()),
            start: "/datetime_utc".into(),
            end: None,
            value: "/value".into(),
            scale: 0.001,
            step_minutes: 60,
            time_is_end: false,
            ..Default::default()
        };
        let body = r#"{"indicator":{"values":[
            {"value":120.5,"datetime_utc":"2026-11-30T10:00:00Z","geo_name":"Península"},
            {"value":99.0,"datetime_utc":"2026-11-30T10:00:00Z","geo_name":"Canarias"},
            {"value":110.0,"datetime_utc":"2026-11-30T11:00:00Z","geo_name":"Península"}]}}"#;
        let r = parse(&spec, body.as_bytes()).unwrap();
        assert_eq!(r.len(), 2);
        assert!((r[0].1 - 0.1205).abs() < 1e-12);
        assert_eq!(r[0].0.end, r[1].0.start);
        assert_eq!(r[1].0.end.as_second() - r[1].0.start.as_second(), 3600);
        // Values selected by unit, naive UTC times, epoch milliseconds.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"integrated":[{"unit":"CHF_m","value":1},{"unit":"CHF_kWh","value":0.27}]}"#,
        )
        .unwrap();
        assert_eq!(
            lookup(&v, "/integrated/[unit=CHF_kWh]/value").and_then(number),
            Some(0.27)
        );
        assert_eq!(
            time(&serde_json::json!("2026-11-30T10:05:00")),
            "2026-11-30T10:05:00Z".parse().ok()
        );
        assert_eq!(
            time(&serde_json::json!(1_796_032_800_000_i64)),
            Timestamp::from_second(1_796_032_800).ok()
        );
        let now: Timestamp = "2026-11-30T10:42:00Z".parse().unwrap();
        assert_eq!(
            fill_url("a={today}&b={hour}", now),
            "a=2026-11-30&b=2026-11-30T10:00:00Z"
        );
    }
}
