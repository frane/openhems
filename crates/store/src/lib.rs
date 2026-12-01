//! SQLite storage in WAL mode (architecture §9).
//!
//! Samples are kept for a retention period and aggregated into rollups (1 min, 15 min,
//! 1 h, 1 day) kept forever. Queries pick the finest resolution that covers the range.

use std::path::Path;
use std::sync::Mutex;

use jiff::Timestamp;
use openhems_model::{AssetId, Channel, Command, Event};
use openhems_tariff::{PriceCurve, PricePoint};
use openhems_units::{Interval, Quality};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = core::result::Result<T, Error>;

/// Rollup resolutions in seconds.
pub const RESOLUTIONS: [i64; 4] = [60, 900, 3600, 86_400];

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS samples (
    asset TEXT NOT NULL, channel TEXT NOT NULL, ts INTEGER NOT NULL, value REAL NOT NULL, quality INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS samples_key ON samples(asset, channel, ts);
CREATE INDEX IF NOT EXISTS samples_ts ON samples(ts);
CREATE TABLE IF NOT EXISTS rollups (
    asset TEXT NOT NULL, channel TEXT NOT NULL, res INTEGER NOT NULL, ts INTEGER NOT NULL,
    avg REAL NOT NULL, min REAL NOT NULL, max REAL NOT NULL, first REAL NOT NULL, last REAL NOT NULL, n INTEGER NOT NULL,
    PRIMARY KEY (asset, channel, res, ts)
);
CREATE TABLE IF NOT EXISTS rollup_state (res INTEGER PRIMARY KEY, done_until INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS prices (
    kind TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, price REAL NOT NULL, quality INTEGER NOT NULL,
    components TEXT, PRIMARY KEY (kind, start)
);
CREATE TABLE IF NOT EXISTS plans (created INTEGER PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS decisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, asset TEXT NOT NULL, control TEXT NOT NULL,
    origin TEXT NOT NULL, command TEXT NOT NULL, outcome TEXT
);
CREATE INDEX IF NOT EXISTS decisions_ts ON decisions(ts);
CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, severity TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
CREATE TABLE IF NOT EXISTS compliance (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS journal (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS journal_ts ON journal(ts);
CREATE TABLE IF NOT EXISTS config_history (ts INTEGER PRIMARY KEY, body TEXT NOT NULL, note TEXT);
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, ts INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS invoices (id TEXT PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, start INTEGER NOT NULL, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, level INTEGER NOT NULL,
    target TEXT NOT NULL, message TEXT NOT NULL, fields TEXT
);
CREATE INDEX IF NOT EXISTS logs_ts ON logs(ts);
"#;

/// Log severity (higher = more severe).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace = 0,
    Debug = 1,
    #[default]
    Info = 2,
    Warn = 3,
    Error = 4,
}

impl LogLevel {
    pub fn from_i64(n: i64) -> Self {
        match n {
            0 => Self::Trace,
            1 => Self::Debug,
            3 => Self::Warn,
            4 => Self::Error,
            _ => Self::Info,
        }
    }
}

/// One log record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    #[serde(default)]
    pub id: i64,
    pub at: Timestamp,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
}

/// How long each kind of record is kept (days; 0 = forever).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Retention {
    /// Raw samples (rollups are kept).
    #[serde(default = "d14")]
    pub samples: u64,
    /// One-minute rollups.
    #[serde(default = "d90")]
    pub minute_rollups: u64,
    #[serde(default = "d30")]
    pub logs: u64,
    #[serde(default = "d365")]
    pub events: u64,
    #[serde(default = "d365")]
    pub decisions: u64,
    /// Input journal for replay and what-if.
    #[serde(default = "d30")]
    pub journal: u64,
    #[serde(default = "d30")]
    pub plans: u64,
}

fn d14() -> u64 {
    14
}
fn d30() -> u64 {
    30
}
fn d90() -> u64 {
    90
}
fn d365() -> u64 {
    365
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            samples: 14,
            minute_rollups: 90,
            logs: 30,
            events: 365,
            decisions: 365,
            journal: 30,
            plans: 30,
        }
    }
}

/// Rows removed by [`Store::apply_retention`], per table.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pruned {
    pub samples: usize,
    pub rollups: usize,
    pub logs: usize,
    pub events: usize,
    pub decisions: usize,
    pub journal: usize,
    pub plans: usize,
}

/// Aggregates samples in [?3, ?4) into buckets of ?2 ms at resolution ?1.
const ROLLUP_SQL: &str =
    "INSERT OR REPLACE INTO rollups (asset, channel, res, ts, avg, min, max, first, last, n)
 SELECT asset, channel, ?1, (ts / ?2) * ?2 AS bucket, AVG(value), MIN(value), MAX(value),
        (SELECT s2.value FROM samples s2 WHERE s2.asset = s.asset AND s2.channel = s.channel
           AND s2.ts >= (s.ts / ?2) * ?2 AND s2.ts < (s.ts / ?2) * ?2 + ?2 ORDER BY s2.ts ASC LIMIT 1),
        (SELECT s2.value FROM samples s2 WHERE s2.asset = s.asset AND s2.channel = s.channel
           AND s2.ts >= (s.ts / ?2) * ?2 AND s2.ts < (s.ts / ?2) * ?2 + ?2 ORDER BY s2.ts DESC LIMIT 1),
        COUNT(*)
 FROM samples s WHERE ts >= ?3 AND ts < ?4 GROUP BY asset, channel, bucket";

fn ms(t: Timestamp) -> i64 {
    t.as_millisecond()
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn q(q: Quality) -> i64 {
    q as i64
}

fn quality(n: i64) -> Quality {
    match n {
        0 => Quality::Forecast,
        1 => Quality::Substituted,
        2 => Quality::Estimated,
        3 => Quality::Preliminary,
        5 => Quality::Final,
        _ => Quality::Measured,
    }
}

/// One stored point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub at: Timestamp,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub id: i64,
    pub at: Timestamp,
    pub command: Command,
    pub outcome: Option<openhems_model::ApplyOutcome>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn c(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- samples ----

    pub fn insert_samples(&self, rows: &[(AssetId, Channel, Timestamp, f64, Quality)]) -> Result<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO samples (asset, channel, ts, value, quality) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (a, ch, t, v, qu) in rows {
                if v.is_finite() {
                    st.execute(params![a.as_str(), ch.to_string(), ms(*t), v, q(*qu)])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Latest stored value per (asset, channel).
    pub fn latest(&self, asset: &AssetId, channel: Channel) -> Result<Option<(Timestamp, f64)>> {
        Ok(self
            .c()
            .query_row(
                "SELECT ts, value FROM samples WHERE asset = ?1 AND channel = ?2 ORDER BY ts DESC LIMIT 1",
                params![asset.as_str(), channel.to_string()],
                |r| Ok((ts(r.get(0)?), r.get(1)?)),
            )
            .optional()?)
    }

    /// Values over `w`: raw samples for short ranges, else the coarsest rollup giving at
    /// least `points` points.
    pub fn series(
        &self,
        asset: &AssetId,
        channel: Channel,
        w: Interval,
        points: usize,
    ) -> Result<Vec<Point>> {
        let span = (ms(w.end) - ms(w.start)) / 1000;
        let res = RESOLUTIONS
            .iter()
            .rev()
            .copied()
            .find(|r| span / r >= points as i64);
        let c = self.c();
        match res {
            None => {
                let mut st = c.prepare_cached(
                    "SELECT ts, value FROM samples WHERE asset = ?1 AND channel = ?2 AND ts >= ?3 AND ts < ?4 ORDER BY ts",
                )?;
                let rows = st.query_map(
                    params![asset.as_str(), channel.to_string(), ms(w.start), ms(w.end)],
                    |r| {
                        Ok(Point {
                            at: ts(r.get(0)?),
                            value: r.get(1)?,
                            min: None,
                            max: None,
                        })
                    },
                )?;
                Ok(rows.collect::<core::result::Result<_, _>>()?)
            }
            Some(res) => {
                let mut st = c.prepare_cached(
                    "SELECT ts, avg, min, max FROM rollups WHERE asset = ?1 AND channel = ?2 AND res = ?3 AND ts >= ?4 AND ts < ?5 ORDER BY ts",
                )?;
                let rows = st.query_map(
                    params![asset.as_str(), channel.to_string(), res, ms(w.start), ms(w.end)],
                    |r| {
                        Ok(Point {
                            at: ts(r.get(0)?),
                            value: r.get(1)?,
                            min: Some(r.get(2)?),
                            max: Some(r.get(3)?),
                        })
                    },
                )?;
                Ok(rows.collect::<core::result::Result<_, _>>()?)
            }
        }
    }

    /// Rollups of one resolution (e.g. daily energy counters: `last − first`).
    pub fn rollups(
        &self,
        asset: &AssetId,
        channel: Channel,
        res: i64,
        w: Interval,
    ) -> Result<Vec<(Timestamp, f64, f64, f64, f64)>> {
        let c = self.c();
        let mut st = c.prepare_cached(
            "SELECT ts, avg, first, last, n FROM rollups WHERE asset = ?1 AND channel = ?2 AND res = ?3 AND ts >= ?4 AND ts < ?5 ORDER BY ts",
        )?;
        let rows = st.query_map(
            params![asset.as_str(), channel.to_string(), res, ms(w.start), ms(w.end)],
            |r| {
                Ok((
                    ts(r.get(0)?),
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)? as f64,
                ))
            },
        )?;
        Ok(rows.collect::<core::result::Result<_, _>>()?)
    }

    /// Aggregates complete buckets up to `now` for every resolution. Rollups of coarser
    /// resolutions are built from samples directly (simple and exact).
    pub fn rollup(&self, now: Timestamp) -> Result<usize> {
        let mut total = 0;
        let mut c = self.c();
        let tx = c.transaction()?;
        for res in RESOLUTIONS {
            let r_ms = res * 1000;
            let until = ms(now) - ms(now).rem_euclid(r_ms);
            let from: i64 = tx
                .query_row(
                    "SELECT done_until FROM rollup_state WHERE res = ?1",
                    params![res],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| {
                    tx.query_row("SELECT MIN(ts) FROM samples", [], |r| r.get::<_, Option<i64>>(0))
                        .ok()
                        .flatten()
                        .map_or(until, |m| m - m.rem_euclid(r_ms))
                });
            if from >= until {
                continue;
            }
            total += tx.execute(ROLLUP_SQL, params![res, r_ms, from, until])?;
            tx.execute(
                "INSERT OR REPLACE INTO rollup_state (res, done_until) VALUES (?1, ?2)",
                params![res, until],
            )?;
        }
        tx.commit()?;
        Ok(total)
    }

    /// Recomputes rollups touching `w` (after late or corrected data).
    pub fn recompute(&self, w: Interval) -> Result<()> {
        let c = self.c();
        for res in RESOLUTIONS {
            let r_ms = res * 1000;
            let from = ms(w.start) - ms(w.start).rem_euclid(r_ms);
            let to = ms(w.end) - ms(w.end).rem_euclid(r_ms) + r_ms;
            c.execute(
                "DELETE FROM rollups WHERE res = ?1 AND ts >= ?2 AND ts < ?3",
                params![res, from, to],
            )?;
            c.execute(ROLLUP_SQL, params![res, r_ms, from, to])?;
        }
        Ok(())
    }

    /// Applies the retention of every table; compliance records and daily data are kept.
    pub fn apply_retention(&self, now: Timestamp, r: &Retention) -> Result<Pruned> {
        let cut = |days: u64| ms(now) - (days as i64) * 86_400_000;
        let mut out = Pruned::default();
        if r.samples > 0 {
            out.samples = self.prune(now, core::time::Duration::from_secs(r.samples * 86_400))?;
        }
        let c = self.c();
        if r.minute_rollups > 0 {
            out.rollups = c.execute(
                "DELETE FROM rollups WHERE res = 60 AND ts < ?1",
                params![cut(r.minute_rollups)],
            )?;
        }
        for (days, sql, slot) in [
            (r.logs, "DELETE FROM logs WHERE ts < ?1", &mut out.logs),
            (r.events, "DELETE FROM events WHERE ts < ?1", &mut out.events),
            (
                r.decisions,
                "DELETE FROM decisions WHERE ts < ?1",
                &mut out.decisions,
            ),
            (r.journal, "DELETE FROM journal WHERE ts < ?1", &mut out.journal),
            (r.plans, "DELETE FROM plans WHERE created < ?1", &mut out.plans),
        ] {
            if days > 0 {
                *slot = c.execute(sql, params![cut(days)])?;
            }
        }
        Ok(out)
    }

    /// Appends log records.
    pub fn insert_logs(&self, logs: &[LogRecord]) -> Result<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO logs (ts, level, target, message, fields) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for l in logs {
                st.execute(params![
                    ms(l.at),
                    l.level as i64,
                    l.target,
                    l.message,
                    l.fields.as_ref().map(|f| f.to_string())
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Log records in `w`, newest first, at or above `min`, optionally by target prefix
    /// and text.
    pub fn logs(
        &self,
        w: Interval,
        min: LogLevel,
        target: Option<&str>,
        text: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LogRecord>> {
        let c = self.c();
        let mut st = c.prepare_cached(
            "SELECT id, ts, level, target, message, fields FROM logs
             WHERE ts >= ?1 AND ts < ?2 AND level >= ?3
               AND (?4 IS NULL OR target LIKE ?4 || '%')
               AND (?5 IS NULL OR message LIKE '%' || ?5 || '%' OR fields LIKE '%' || ?5 || '%')
             ORDER BY ts DESC, id DESC LIMIT ?6",
        )?;
        let rows = st.query_map(
            params![ms(w.start), ms(w.end), min as i64, target, text, limit as i64],
            |r| {
                let fields: Option<String> = r.get(5)?;
                Ok(LogRecord {
                    id: r.get(0)?,
                    at: ts(r.get(1)?),
                    level: LogLevel::from_i64(r.get(2)?),
                    target: r.get(3)?,
                    message: r.get(4)?,
                    fields: fields.and_then(|f| serde_json::from_str(&f).ok()),
                })
            },
        )?;
        Ok(rows.collect::<core::result::Result<_, _>>()?)
    }

    /// Row counts and database size, for the settings page.
    pub fn table_sizes(&self) -> Result<Vec<(String, i64)>> {
        let c = self.c();
        let mut out = Vec::new();
        for t in [
            "samples",
            "rollups",
            "logs",
            "events",
            "decisions",
            "journal",
            "plans",
            "sessions",
            "compliance",
        ] {
            let n: i64 = c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?;
            out.push((t.to_owned(), n));
        }
        let pages: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let size: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        out.push(("bytes".into(), pages * size));
        Ok(out)
    }

    /// Deletes samples older than the retention.
    pub fn prune(&self, now: Timestamp, retention: core::time::Duration) -> Result<usize> {
        let cut = ms(now) - retention.as_millis() as i64;
        let c = self.c();
        // Never prune what has not been rolled up yet.
        let done: i64 = c.query_row("SELECT COALESCE(MIN(done_until), 0) FROM rollup_state", [], |r| {
            r.get(0)
        })?;
        Ok(c.execute("DELETE FROM samples WHERE ts < ?1", params![cut.min(done)])?)
    }

    // ---- prices ----

    pub fn save_prices(&self, kind: &str, curve: &PriceCurve) -> Result<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO prices (kind, start, end, price, quality, components) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(kind, start) DO UPDATE SET end = excluded.end, price = excluded.price,
                   quality = excluded.quality, components = excluded.components WHERE excluded.quality >= prices.quality",
            )?;
            for p in curve.points() {
                st.execute(params![
                    kind,
                    ms(p.interval.start),
                    ms(p.interval.end),
                    p.price.raw(),
                    q(p.quality),
                    serde_json::to_string(&p.components)?
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn prices(&self, kind: &str, w: Interval) -> Result<PriceCurve> {
        let c = self.c();
        let mut st = c.prepare_cached(
            "SELECT start, end, price, quality, components FROM prices WHERE kind = ?1 AND end > ?2 AND start < ?3 ORDER BY start",
        )?;
        let rows = st.query_map(params![kind, ms(w.start), ms(w.end)], |r| {
            let comp: Option<String> = r.get(4)?;
            Ok(PricePoint {
                interval: Interval::new(ts(r.get(0)?), ts(r.get(1)?)),
                price: openhems_units::Price::from_raw(r.get(2)?),
                quality: quality(r.get(3)?),
                components: comp
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default(),
            })
        })?;
        Ok(PriceCurve::new(rows.collect::<core::result::Result<_, _>>()?))
    }

    // ---- plans, decisions, events, compliance ----

    pub fn save_plan<T: Serialize>(&self, created: Timestamp, plan: &T) -> Result<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO plans (created, body) VALUES (?1, ?2)",
            params![ms(created), serde_json::to_string(plan)?],
        )?;
        Ok(())
    }

    pub fn plan_at<T: for<'de> Deserialize<'de>>(&self, at: Timestamp) -> Result<Option<T>> {
        let body: Option<String> = self
            .c()
            .query_row(
                "SELECT body FROM plans WHERE created <= ?1 ORDER BY created DESC LIMIT 1",
                params![ms(at)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    pub fn log_decision(
        &self,
        at: Timestamp,
        cmd: &Command,
        outcome: Option<&openhems_model::ApplyOutcome>,
    ) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO decisions (ts, asset, control, origin, command, outcome) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                ms(at),
                cmd.asset.as_str(),
                cmd.control.to_string(),
                serde_json::to_string(&cmd.origin)?,
                serde_json::to_string(cmd)?,
                outcome.map(serde_json::to_string).transpose()?
            ],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn decisions(&self, w: Interval, asset: Option<&AssetId>, limit: usize) -> Result<Vec<Decision>> {
        let c = self.c();
        let mut st = c.prepare_cached(
            "SELECT id, ts, command, outcome FROM decisions WHERE ts >= ?1 AND ts < ?2 AND (?3 IS NULL OR asset = ?3)
             ORDER BY ts DESC LIMIT ?4",
        )?;
        let rows = st.query_map(
            params![
                ms(w.start),
                ms(w.end),
                asset.map(|a| a.as_str().to_owned()),
                limit as i64
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (id, t, cmd, o) = row?;
            out.push(Decision {
                id,
                at: ts(t),
                command: serde_json::from_str(&cmd)?,
                outcome: o.map(|s| serde_json::from_str(&s)).transpose()?,
            });
        }
        Ok(out)
    }

    pub fn log_event(&self, e: &Event) -> Result<()> {
        self.c().execute(
            "INSERT INTO events (ts, severity, body) VALUES (?1, ?2, ?3)",
            params![
                ms(e.at),
                serde_json::to_string(&e.severity)?,
                serde_json::to_string(e)?
            ],
        )?;
        Ok(())
    }

    pub fn events(&self, w: Interval, limit: usize) -> Result<Vec<Event>> {
        let c = self.c();
        let mut st =
            c.prepare_cached("SELECT body FROM events WHERE ts >= ?1 AND ts < ?2 ORDER BY ts DESC LIMIT ?3")?;
        let rows = st.query_map(params![ms(w.start), ms(w.end), limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn log_compliance<T: Serialize>(&self, at: Timestamp, record: &T) -> Result<()> {
        self.c().execute(
            "INSERT INTO compliance (ts, body) VALUES (?1, ?2)",
            params![ms(at), serde_json::to_string(record)?],
        )?;
        Ok(())
    }

    pub fn compliance<T: for<'de> Deserialize<'de>>(&self, w: Interval) -> Result<Vec<T>> {
        let c = self.c();
        let mut st =
            c.prepare_cached("SELECT body FROM compliance WHERE ts >= ?1 AND ts < ?2 ORDER BY ts")?;
        let rows = st.query_map(params![ms(w.start), ms(w.end)], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    // ---- journal ----

    pub fn journal<T: Serialize>(&self, at: Timestamp, kind: &str, body: &T) -> Result<()> {
        self.c().execute(
            "INSERT INTO journal (ts, kind, body) VALUES (?1, ?2, ?3)",
            params![ms(at), kind, serde_json::to_string(body)?],
        )?;
        Ok(())
    }

    /// Journal entries in order: (time, kind, JSON body).
    pub fn journal_range(&self, w: Interval) -> Result<Vec<(Timestamp, String, serde_json::Value)>> {
        let c = self.c();
        let mut st =
            c.prepare_cached("SELECT ts, kind, body FROM journal WHERE ts >= ?1 AND ts < ?2 ORDER BY id")?;
        let rows = st.query_map(params![ms(w.start), ms(w.end)], |r| {
            Ok((ts(r.get(0)?), r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (t, k, b) = r?;
            out.push((t, k, serde_json::from_str(&b)?));
        }
        Ok(out)
    }

    // ---- configuration history, key-value, invoices ----

    pub fn save_config(&self, at: Timestamp, body: &str, note: Option<&str>) -> Result<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO config_history (ts, body, note) VALUES (?1, ?2, ?3)",
            params![ms(at), body, note],
        )?;
        Ok(())
    }

    pub fn config_versions(&self, limit: usize) -> Result<Vec<(Timestamp, Option<String>)>> {
        let c = self.c();
        let mut st = c.prepare_cached("SELECT ts, note FROM config_history ORDER BY ts DESC LIMIT ?1")?;
        let rows = st.query_map(params![limit as i64], |r| Ok((ts(r.get(0)?), r.get(1)?)))?;
        Ok(rows.collect::<core::result::Result<_, _>>()?)
    }

    pub fn config_at(&self, at: Timestamp) -> Result<Option<String>> {
        Ok(self
            .c()
            .query_row(
                "SELECT body FROM config_history WHERE ts <= ?1 ORDER BY ts DESC LIMIT 1",
                params![ms(at)],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T, at: Timestamp) -> Result<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO kv (key, value, ts) VALUES (?1, ?2, ?3)",
            params![key, serde_json::to_string(value)?, ms(at)],
        )?;
        Ok(())
    }

    pub fn get<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>> {
        let v: Option<String> = self
            .c()
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?;
        Ok(v.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    pub fn save_invoice(&self, inv: &openhems_tariff::Invoice) -> Result<()> {
        self.c().execute(
            "INSERT OR REPLACE INTO invoices (id, body) VALUES (?1, ?2)",
            params![inv.id, serde_json::to_string(inv)?],
        )?;
        Ok(())
    }

    pub fn save_session(&self, s: &openhems_model::Session) -> Result<()> {
        self.c().execute(
            "INSERT INTO sessions (start, body) VALUES (?1, ?2)",
            params![s.start.map_or(0, ms), serde_json::to_string(s)?],
        )?;
        Ok(())
    }

    /// Sessions that started in `w`, oldest first.
    pub fn sessions(&self, w: Interval) -> Result<Vec<openhems_model::Session>> {
        let c = self.c();
        let mut st =
            c.prepare_cached("SELECT body FROM sessions WHERE start >= ?1 AND start < ?2 ORDER BY start")?;
        let rows = st.query_map(params![ms(w.start), ms(w.end)], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn invoices(&self) -> Result<Vec<openhems_tariff::Invoice>> {
        let c = self.c();
        let mut st = c.prepare_cached("SELECT body FROM invoices")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        let mut out: Vec<openhems_tariff::Invoice> = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        out.sort_by_key(|i| i.period.start);
        Ok(out)
    }

    /// Online backup to another file.
    pub fn backup(&self, to: &Path) -> Result<()> {
        let c = self.c();
        c.execute("VACUUM INTO ?1", params![to.to_string_lossy()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::time::Duration;
    use openhems_model::{Control, Origin, Reason, Value};
    use openhems_units::{Power, Price};

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_796_032_800 + s).unwrap()
    }

    #[test]
    fn samples_rollups_and_queries() {
        let s = Store::memory().unwrap();
        let a = AssetId::new("grid");
        let rows: Vec<_> = (0..3600)
            .step_by(10)
            .map(|i| (a.clone(), Channel::Power, t(i), i as f64, Quality::Measured))
            .collect();
        s.insert_samples(&rows).unwrap();
        assert_eq!(s.latest(&a, Channel::Power).unwrap().unwrap().1, 3590.0);
        let n = s.rollup(t(3600)).unwrap();
        assert!(n > 0);
        let w = Interval::new(t(0), t(3600));
        let raw = s.series(&a, Channel::Power, w, 1000).unwrap();
        assert_eq!(raw.len(), 360);
        let mins = s.series(&a, Channel::Power, w, 50).unwrap();
        assert_eq!(mins.len(), 60);
        assert_eq!(mins[0].value, 25.0);
        let quarter = s.rollups(&a, Channel::Power, 900, w).unwrap();
        assert_eq!(quarter.len(), 4);
        assert_eq!(quarter[0].2, 0.0); // first
        assert_eq!(quarter[0].3, 890.0); // last
        // Pruning keeps what is not rolled up.
        let pruned = s
            .prune(t(3600 + 86_400 * 15), Duration::from_secs(14 * 86_400))
            .unwrap();
        assert!(pruned <= 360);
    }

    #[test]
    fn prices_decisions_events_kv() {
        let s = Store::memory().unwrap();
        let w = Interval::new(t(0), t(7200));
        let c = PriceCurve::new(
            w.steps(Duration::from_secs(3600))
                .into_iter()
                .map(|i| PricePoint::forecast(i, Price::per_kwh(0.3)))
                .collect(),
        );
        s.save_prices("import", &c).unwrap();
        // Final price replaces forecast; forecast does not replace final.
        s.save_prices(
            "import",
            &PriceCurve::new(vec![PricePoint::new(
                Interval::new(t(0), t(3600)),
                Price::per_kwh(0.2),
            )]),
        )
        .unwrap();
        s.save_prices(
            "import",
            &PriceCurve::new(vec![PricePoint::forecast(
                Interval::new(t(0), t(3600)),
                Price::per_kwh(0.9),
            )]),
        )
        .unwrap();
        let back = s.prices("import", w).unwrap();
        assert_eq!(back.price_at(t(10)), Some(Price::per_kwh(0.2)));
        assert_eq!(back.len(), 2);

        let cmd = Command::new(
            AssetId::new("bat"),
            Control::PowerSetpoint,
            Value::Power(Power::watts(1000.0)),
            Origin::Plan,
            Reason::new("x"),
        );
        s.log_decision(
            t(5),
            &cmd,
            Some(&openhems_model::ApplyOutcome::Applied { read_back: None }),
        )
        .unwrap();
        let d = s.decisions(w, None, 10).unwrap();
        assert_eq!(d[0].command, cmd);

        s.log_event(&Event::new(t(6), openhems_model::EventKind::ConfigReloaded))
            .unwrap();
        assert_eq!(s.events(w, 10).unwrap().len(), 1);

        s.put("calibration", &vec![1.0, 0.9], t(7)).unwrap();
        assert_eq!(s.get::<Vec<f64>>("calibration").unwrap(), Some(vec![1.0, 0.9]));

        s.journal(t(8), "price", &serde_json::json!({"x": 1})).unwrap();
        assert_eq!(s.journal_range(w).unwrap()[0].1, "price");
        s.save_config(t(9), "[site]", Some("first")).unwrap();
        assert_eq!(s.config_at(t(10)).unwrap().as_deref(), Some("[site]"));
    }

    #[test]
    fn file_backup() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.sqlite")).unwrap();
        s.put("k", &1, t(0)).unwrap();
        let to = dir.path().join("backup.sqlite");
        s.backup(&to).unwrap();
        let b = Store::open(&to).unwrap();
        assert_eq!(b.get::<i32>("k").unwrap(), Some(1));
    }

    #[test]
    fn logs_and_retention() {
        let s = Store::memory().unwrap();
        let now: Timestamp = "2026-11-30T12:00:00Z".parse().unwrap();
        let old = Timestamp::from_second(now.as_second() - 40 * 86_400).unwrap();
        s.insert_logs(&[
            LogRecord {
                id: 0,
                at: old,
                level: LogLevel::Info,
                target: "openhems::runtime".into(),
                message: "old".into(),
                fields: None,
            },
            LogRecord {
                id: 0,
                at: now,
                level: LogLevel::Warn,
                target: "openhems_drivers::ocpp".into(),
                message: "charge point offline".into(),
                fields: Some(serde_json::json!({"cp":"G1"})),
            },
            LogRecord {
                id: 0,
                at: now,
                level: LogLevel::Debug,
                target: "openhems::runtime".into(),
                message: "tick".into(),
                fields: None,
            },
        ])
        .unwrap();
        let w = Interval::new(
            Timestamp::UNIX_EPOCH,
            Timestamp::from_second(now.as_second() + 1).unwrap(),
        );
        assert_eq!(s.logs(w, LogLevel::Info, None, None, 10).unwrap().len(), 2);
        let warn = s
            .logs(w, LogLevel::Warn, Some("openhems_drivers"), Some("offline"), 10)
            .unwrap();
        assert_eq!(warn[0].fields, Some(serde_json::json!({"cp":"G1"})));
        let p = s.apply_retention(now, &Retention::default()).unwrap();
        assert_eq!(p.logs, 1);
        assert!(
            s.table_sizes()
                .unwrap()
                .iter()
                .any(|(t, n)| t == "logs" && *n == 2)
        );
    }
}
