//! Notifications (requirements R-10.4): events of a minimum severity go to ntfy topics or
//! webhooks.

use std::sync::Arc;

use openhems_http::{Http, Request};
use openhems_model::{Event, EventKind, Severity};
use openhems_ui::i18n::{self, Lang};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// ntfy server and topic, e.g. url = "https://ntfy.sh", topic = "my-house".
    Ntfy {
        url: String,
        topic: String,
        #[serde(default)]
        token: Option<String>,
    },
    /// POSTs the event as JSON.
    Webhook {
        url: String,
        #[serde(default)]
        bearer: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotifyConfig {
    #[serde(flatten)]
    pub target: Target,
    #[serde(default = "notice")]
    pub min_severity: Severity,
    /// Language of the messages (`de`, `fr`, …); English when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

fn notice() -> Severity {
    Severity::Notice
}

/// Title and body of a notification for an event, in `lang`.
pub fn text(e: &Event, lang: Lang) -> (String, String) {
    let label = |code: &str| match i18n::tr(lang, &format!("code.{code}")) {
        "" => code.replace('_', " "),
        s => s.to_owned(),
    };
    let time = |s: &str| s.to_owned();
    match &e.kind {
        EventKind::DeviceOffline { asset, detail } => {
            (format!("{asset}: {}", label("device_offline")), detail.clone())
        }
        EventKind::DeviceFault { asset, fault } => {
            (format!("{asset}: {}", label("device_fault")), fault.clone())
        }
        EventKind::ForeignWrite { asset, detail } => {
            (format!("{asset}: {}", label("foreign_write")), detail.clone())
        }
        EventKind::GoalAtRisk { goal, detail } => {
            (format!("{}: {goal}", label("goal_at_risk")), detail.clone())
        }
        EventKind::GoalMissed { goal, detail } => {
            (format!("{}: {goal}", label("goal_missed")), detail.clone())
        }
        EventKind::GridLimitStarted { limit } => {
            (label("grid_limit_started"), format!("{:.0} W", limit.power.w()))
        }
        EventKind::GridLimitEnded { .. } => (label("grid_limit_ended"), String::new()),
        EventKind::ControlStateChanged { from, to } => {
            (label("control_state_changed"), format!("{from:?} → {to:?}"))
        }
        EventKind::PlanFailed { detail } => (label("plan_failed"), detail.clone()),
        EventKind::DataSourceFailed { source, detail } => (
            format!("{source}: {}", label("data_source_failed")),
            detail.clone(),
        ),
        EventKind::OwnerOverride { asset, detail } => {
            (format!("{asset}: {}", label("owner_override")), detail.clone())
        }
        EventKind::Message { reason } => ("openHEMS".into(), i18n::reason(lang, reason, &time)),
        other => {
            let v = serde_json::to_value(other).unwrap_or_default();
            let code = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
            ("openHEMS".into(), label(code))
        }
    }
}

fn lang_of(c: &NotifyConfig) -> Lang {
    c.language
        .as_deref()
        .and_then(Lang::from_code)
        .unwrap_or(Lang::En)
}

pub fn request(t: &Target, e: &Event, lang: Lang) -> Request {
    match t {
        Target::Ntfy { url, topic, token } => {
            let (title, body) = text(e, lang);
            let prio = match e.severity {
                Severity::Error => "high",
                Severity::Warning => "default",
                _ => "low",
            };
            let mut r = Request::post(format!("{}/{}", url.trim_end_matches('/'), topic))
                .header("Title", title)
                .header("Priority", prio)
                .header("Tags", "zap");
            r.body = Some(body.into_bytes());
            if let Some(t) = token {
                r = r.bearer(t);
            }
            r
        }
        Target::Webhook { url, bearer } => {
            let mut r = Request::post(url).json(e);
            if let Some(b) = bearer {
                r = r.bearer(b);
            }
            r
        }
    }
}

/// Forwards events until the channel closes. Repeated identical titles within ten minutes
/// are sent once.
pub async fn run(cfg: Vec<NotifyConfig>, http: Arc<dyn Http>, mut events: broadcast::Receiver<Event>) {
    let mut recent: std::collections::HashMap<String, std::time::Instant> = Default::default();
    loop {
        let e = match events.recv().await {
            Ok(e) => e,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        let key = text(&e, Lang::En).0;
        if recent
            .get(&key)
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(600))
        {
            continue;
        }
        let mut sent = false;
        for c in cfg.iter().filter(|c| e.severity >= c.min_severity) {
            if let Err(err) = http.send(request(&c.target, &e, lang_of(c))).await {
                tracing::warn!("notification: {err}");
            }
            sent = true;
        }
        if sent {
            recent.insert(key, std::time::Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openhems_model::AssetId;

    #[test]
    fn ntfy_request() {
        let e = Event::new(
            "2026-11-30T10:00:00Z".parse().unwrap(),
            EventKind::DeviceOffline {
                asset: AssetId::new("wallbox"),
                detail: "timeout".into(),
            },
        );
        let r = request(
            &Target::Ntfy {
                url: "https://ntfy.sh/".into(),
                topic: "house".into(),
                token: None,
            },
            &e,
            Lang::En,
        );
        assert_eq!(r.url, "https://ntfy.sh/house");
        assert!(
            r.headers
                .iter()
                .any(|(k, v)| k == "Title" && v == "wallbox: Device not reachable"),
            "{:?}",
            r.headers
        );
        assert_eq!(text(&e, Lang::De).0, "wallbox: Gerät nicht erreichbar");
        assert_eq!(e.severity, Severity::Warning);
    }
}
