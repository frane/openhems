//! Log capture: a tracing layer that hands records to the database writer, so logs can be
//! searched in the app and kept for a configured time.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use openhems_store::{LogLevel, LogRecord};
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::Context;

static SINK: OnceLock<mpsc::Sender<LogRecord>> = OnceLock::new();
/// Minimum level stored (as [`LogLevel`] number); changed at runtime from the settings.
static MIN: AtomicU8 = AtomicU8::new(LogLevel::Info as u8);

/// Connects the layer to a writer; records before this are not stored.
pub fn connect(capacity: usize) -> mpsc::Receiver<LogRecord> {
    let (tx, rx) = mpsc::channel(capacity);
    let _ = SINK.set(tx);
    rx
}

pub fn set_min_level(l: LogLevel) {
    MIN.store(l as u8, Ordering::Relaxed);
}

/// Whether the store wants records of this level now.
pub fn wanted(m: &tracing::Metadata<'_>) -> bool {
    // Only our own crates below info; libraries stay at info and above.
    let ours = m.target().starts_with("openhems");
    let l = level(m.level());
    (l as u8) >= MIN.load(Ordering::Relaxed) && (ours || l as u8 >= LogLevel::Info as u8)
}

pub struct StoreLayer;

fn level(l: &Level) -> LogLevel {
    match *l {
        Level::TRACE => LogLevel::Trace,
        Level::DEBUG => LogLevel::Debug,
        Level::INFO => LogLevel::Info,
        Level::WARN => LogLevel::Warn,
        Level::ERROR => LogLevel::Error,
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: serde_json::Map<String, serde_json::Value>,
}

impl Visit for Fields {
    fn record_str(&mut self, f: &Field, v: &str) {
        if f.name() == "message" {
            self.message = v.to_owned();
        } else {
            self.rest.insert(f.name().into(), v.into());
        }
    }
    fn record_i64(&mut self, f: &Field, v: i64) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_u64(&mut self, f: &Field, v: u64) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_f64(&mut self, f: &Field, v: f64) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_bool(&mut self, f: &Field, v: bool) {
        self.rest.insert(f.name().into(), v.into());
    }
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        if f.name() == "message" {
            self.message = format!("{v:?}");
        } else {
            self.rest.insert(f.name().into(), format!("{v:?}").into());
        }
    }
}

/// Fields of a span (e.g. the device a driver runs for), added to its events.
struct SpanFields(serde_json::Map<String, serde_json::Value>);

impl<S> tracing_subscriber::Layer<S> for StoreLayer
where
    S: Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, cx: Context<'_, S>) {
        let mut f = Fields::default();
        attrs.record(&mut f);
        if let Some(span) = cx.span(id) {
            span.extensions_mut().insert(SpanFields(f.rest));
        }
    }

    fn on_event(&self, event: &Event<'_>, cx: Context<'_, S>) {
        let lvl = level(event.metadata().level());
        if (lvl as u8) < MIN.load(Ordering::Relaxed) {
            return;
        }
        let Some(tx) = SINK.get() else { return };
        let mut f = Fields::default();
        event.record(&mut f);
        if let Some(scope) = cx.event_scope(event) {
            for span in scope {
                if let Some(sf) = span.extensions().get::<SpanFields>() {
                    for (k, v) in &sf.0 {
                        f.rest.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }
        let rec = LogRecord {
            id: 0,
            at: jiff::Timestamp::now(),
            level: lvl,
            target: event.metadata().target().to_owned(),
            message: f.message,
            fields: (!f.rest.is_empty()).then_some(serde_json::Value::Object(f.rest)),
        };
        // Never block the caller; a full queue drops the record.
        let _ = tx.try_send(rec);
    }
}

/// Writes records in batches until the channel closes.
pub async fn writer(mut rx: mpsc::Receiver<LogRecord>, store: std::sync::Arc<openhems_store::Store>) {
    let mut buf = Vec::with_capacity(256);
    loop {
        let n = rx.recv_many(&mut buf, 256).await;
        if n == 0 {
            return;
        }
        let batch = std::mem::take(&mut buf);
        let s = store.clone();
        let _ = tokio::task::spawn_blocking(move || s.insert_logs(&batch)).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}
