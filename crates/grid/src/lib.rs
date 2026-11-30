//! Grid operator limits (requirements §4.9).
//!
//! [`Interface`] is the state machine of one limit channel (consumption or production) as a
//! controllable system: limits arrive digitally (with heartbeat, failsafe limit and failsafe
//! duration) or through a contact input; it decides which limit is in force at any time.
//! [`allocate`] shares an allowed total among controllable devices, and [`ComplianceLog`]
//! records everything as proof for the grid operator.
//!
//! Everything here is sans-I/O: feed messages and the current time, read the outcome.

use core::time::Duration;
use std::collections::VecDeque;

use jiff::Timestamp;
use openhems_model::{AssetId, ConsumptionControl, ControlState, Direction, GridLimit, LimitSource};
use openhems_units::{Power, interval};
use serde::{Deserialize, Serialize};

/// A message from the grid operator's side.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    /// A limit write. `active = false` releases the limit.
    Limit {
        power: Power,
        active: bool,
        duration: Option<Duration>,
    },
    /// The failsafe limit to use when the heartbeat is lost.
    FailsafeLimit {
        power: Power,
    },
    /// Minimum failsafe duration.
    FailsafeDuration {
        duration: Duration,
    },
    Heartbeat,
    /// A contact input changed (control box relay): closed = limit requested.
    Contact {
        closed: bool,
    },
    /// The communication partner disconnected.
    Disconnected,
}

/// Configuration of one direction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InterfaceConfig {
    pub direction: Direction,
    /// Limit applied while the contact input is closed.
    pub contact_limit: Option<Power>,
    /// Failsafe limit until the operator sends one.
    pub failsafe_limit: Option<Power>,
    pub failsafe_duration: Duration,
    pub heartbeat_timeout: Duration,
    /// How long to wait for a first heartbeat after start before running autonomously.
    pub init_timeout: Duration,
}

impl InterfaceConfig {
    pub fn consumption(c: &ConsumptionControl) -> Self {
        Self {
            direction: Direction::In,
            contact_limit: None,
            failsafe_limit: c.failsafe_limit,
            failsafe_duration: c.failsafe_duration,
            heartbeat_timeout: c.heartbeat_timeout,
            init_timeout: Duration::from_secs(120),
        }
    }

    pub fn production() -> Self {
        Self {
            direction: Direction::Out,
            contact_limit: None,
            failsafe_limit: None,
            failsafe_duration: Duration::from_secs(7200),
            heartbeat_timeout: Duration::from_secs(120),
            init_timeout: Duration::from_secs(120),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// After start, waiting for the first heartbeat.
    Init,
    /// Heartbeat present, no limit.
    UnlimitedControlled,
    /// Heartbeat present, limit in force.
    LimitedControlled,
    /// Heartbeat lost: failsafe limit in force.
    Failsafe,
    /// No digital control (never connected, or after the failsafe period).
    UnlimitedAutonomous,
}

/// What changed; the caller logs it and informs the UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub at: Timestamp,
    pub from: Phase,
    pub to: Phase,
    pub limit: Option<Power>,
}

/// One limit channel as a controllable system.
#[derive(Clone, Debug)]
pub struct Interface {
    cfg: InterfaceConfig,
    phase: Phase,
    started: Timestamp,
    last_heartbeat: Option<Timestamp>,
    limit: Option<(Power, Timestamp, Option<Timestamp>)>,
    failsafe_limit: Option<Power>,
    failsafe_duration: Duration,
    failsafe_since: Option<Timestamp>,
    contact: bool,
    contact_since: Option<Timestamp>,
    transitions: VecDeque<Transition>,
}

impl Interface {
    pub fn new(cfg: InterfaceConfig, now: Timestamp) -> Self {
        Self {
            failsafe_limit: cfg.failsafe_limit,
            failsafe_duration: cfg.failsafe_duration,
            cfg,
            phase: Phase::Init,
            started: now,
            last_heartbeat: None,
            limit: None,
            failsafe_since: None,
            contact: false,
            contact_since: None,
            transitions: VecDeque::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn failsafe_limit(&self) -> Option<Power> {
        self.failsafe_limit
    }

    fn go(&mut self, to: Phase, now: Timestamp) {
        if to != self.phase {
            let t = Transition {
                at: now,
                from: self.phase,
                to,
                limit: None,
            };
            self.phase = to;
            let limit = self.active_limit(now).map(|l| l.power);
            self.transitions.push_back(Transition { limit, ..t });
        }
    }

    /// Feeds a message.
    pub fn input(&mut self, msg: Input, now: Timestamp) {
        match msg {
            Input::Heartbeat => {
                self.last_heartbeat = Some(now);
                match self.phase {
                    Phase::Init | Phase::UnlimitedAutonomous => {
                        let p = if self.limit_valid(now) {
                            Phase::LimitedControlled
                        } else {
                            Phase::UnlimitedControlled
                        };
                        self.go(p, now);
                    }
                    // Leaving failsafe needs a new limit write or the failsafe period to end;
                    // a heartbeat alone keeps the failsafe (the operator decides).
                    _ => {}
                }
            }
            Input::Limit {
                power,
                active,
                duration,
            } => {
                if active {
                    let until = duration.map(|d| interval::add(now, d));
                    self.limit = Some((power.abs(), now, until));
                } else {
                    self.limit = None;
                }
                // A limit write proves the link is alive.
                self.last_heartbeat = Some(now);
                self.failsafe_since = None;
                let p = if self.limit_valid(now) {
                    Phase::LimitedControlled
                } else {
                    Phase::UnlimitedControlled
                };
                if p != self.phase {
                    self.go(p, now);
                } else {
                    // Same phase, new value: still worth a record.
                    let limit = self.active_limit(now).map(|l| l.power);
                    self.transitions.push_back(Transition {
                        at: now,
                        from: self.phase,
                        to: self.phase,
                        limit,
                    });
                }
            }
            Input::FailsafeLimit { power } => self.failsafe_limit = Some(power.abs()),
            Input::FailsafeDuration { duration } => {
                self.failsafe_duration =
                    duration.max(self.cfg.failsafe_duration.min(Duration::from_secs(7200)))
            }
            Input::Contact { closed } => {
                if closed != self.contact {
                    self.contact = closed;
                    self.contact_since = closed.then_some(now);
                    let limit = self.active_limit(now).map(|l| l.power);
                    self.transitions.push_back(Transition {
                        at: now,
                        from: self.phase,
                        to: self.phase,
                        limit,
                    });
                }
            }
            Input::Disconnected => {
                if matches!(self.phase, Phase::UnlimitedControlled | Phase::LimitedControlled) {
                    self.enter_failsafe(now);
                }
            }
        }
    }

    fn enter_failsafe(&mut self, now: Timestamp) {
        self.failsafe_since = Some(now);
        self.limit = None;
        self.go(Phase::Failsafe, now);
    }

    fn limit_valid(&self, now: Timestamp) -> bool {
        self.limit
            .is_some_and(|(_, _, until)| until.is_none_or(|u| now < u))
    }

    /// Advances time; returns when `tick` must be called next at the latest.
    pub fn tick(&mut self, now: Timestamp) -> Timestamp {
        let hb_lost = self
            .last_heartbeat
            .is_some_and(|h| now.as_second() - h.as_second() > self.cfg.heartbeat_timeout.as_secs() as i64);
        match self.phase {
            Phase::Init => {
                if now.as_second() - self.started.as_second() >= self.cfg.init_timeout.as_secs() as i64 {
                    self.go(Phase::UnlimitedAutonomous, now);
                }
            }
            Phase::UnlimitedControlled | Phase::LimitedControlled => {
                if hb_lost {
                    self.enter_failsafe(now);
                } else if self.phase == Phase::LimitedControlled && !self.limit_valid(now) {
                    self.limit = None;
                    self.go(Phase::UnlimitedControlled, now);
                }
            }
            Phase::Failsafe => {
                let since = self.failsafe_since.unwrap_or(now);
                if now.as_second() - since.as_second() >= self.failsafe_duration.as_secs() as i64 {
                    self.failsafe_since = None;
                    let p = if hb_lost || self.last_heartbeat.is_none() {
                        Phase::UnlimitedAutonomous
                    } else {
                        Phase::UnlimitedControlled
                    };
                    self.go(p, now);
                }
            }
            Phase::UnlimitedAutonomous => {}
        }
        interval::add(now, Duration::from_secs(1))
    }

    /// The limit in force now (digital and contact combined: the tighter wins).
    pub fn active_limit(&self, now: Timestamp) -> Option<GridLimit> {
        let digital = match self.phase {
            Phase::LimitedControlled => {
                self.limit
                    .filter(|_| self.limit_valid(now))
                    .map(|(p, since, until)| GridLimit {
                        direction: self.cfg.direction,
                        power: p,
                        source: match self.cfg.direction {
                            Direction::In => LimitSource::Lpc,
                            Direction::Out => LimitSource::Lpp,
                        },
                        since,
                        until,
                    })
            }
            Phase::Failsafe => self.failsafe_limit.map(|p| GridLimit {
                direction: self.cfg.direction,
                power: p,
                source: LimitSource::Failsafe,
                since: self.failsafe_since.unwrap_or(now),
                until: self
                    .failsafe_since
                    .map(|s| interval::add(s, self.failsafe_duration)),
            }),
            _ => None,
        };
        let contact = self
            .contact
            .then_some(())
            .and(self.cfg.contact_limit)
            .map(|p| GridLimit {
                direction: self.cfg.direction,
                power: p,
                source: LimitSource::Contact,
                since: self.contact_since.unwrap_or(now),
                until: None,
            });
        match (digital, contact) {
            (Some(a), Some(b)) => Some(if a.power <= b.power { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    pub fn control_state(&self, now: Timestamp) -> ControlState {
        match self.phase {
            Phase::Failsafe => ControlState::Failsafe,
            _ if self.active_limit(now).is_some() => ControlState::Limited,
            _ => ControlState::Normal,
        }
    }

    /// Transitions since the last call.
    pub fn drain_transitions(&mut self) -> Vec<Transition> {
        self.transitions.drain(..).collect()
    }
}

/// A controllable device competing for an allowed total.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub asset: AssetId,
    pub priority: i32,
    /// What the device would draw without the limit.
    pub demand: Power,
    /// Power it must always be allowed while operating (legal minimum share).
    pub minimum: Power,
}

/// Shares `allowed` among claims: everyone first gets their minimum (or their demand if
/// lower), then the rest goes by priority. The result never falls below each device's
/// minimum, even if that exceeds `allowed` (the minimums are guaranteed by law).
pub fn allocate(allowed: Power, claims: &[Claim]) -> Vec<(AssetId, Power)> {
    let mut grant: Vec<Power> = claims
        .iter()
        .map(|c| c.demand.min(c.minimum).max(Power::ZERO))
        .collect();
    let mut rest = allowed - grant.iter().copied().sum::<Power>();
    let mut order: Vec<usize> = (0..claims.len()).collect();
    order.sort_by(|a, b| claims[*b].priority.cmp(&claims[*a].priority).then(a.cmp(b)));
    for i in order {
        if rest.w() <= 0.0 {
            break;
        }
        let extra = (claims[i].demand - grant[i]).max(Power::ZERO).min(rest);
        grant[i] += extra;
        rest -= extra;
    }
    claims
        .iter()
        .zip(grant)
        .map(|(c, g)| (c.asset.clone(), g))
        .collect()
}

/// The guaranteed minimum per device when an EMS allocates a limit among `n` devices.
pub fn minimum_share(control: &ConsumptionControl, n: u32) -> Power {
    if n == 0 {
        Power::ZERO
    } else {
        control.guaranteed_power(n) / f64::from(n)
    }
}

/// Entry of the compliance log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub at: Timestamp,
    pub direction: Direction,
    pub event: RecordKind,
    /// Limit in force after the event.
    pub limit: Option<Power>,
    /// Power of the controllable devices (consumption) or the plant (production) at that
    /// moment.
    pub measured: Option<Power>,
    /// Power at the grid connection.
    pub grid: Option<Power>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordKind {
    Received {
        source: LimitSource,
    },
    Applied,
    Released,
    FailsafeEntered,
    FailsafeLeft,
    Autonomous,
    /// Periodic sample while a limit is in force.
    Sample,
    /// A device did not follow (drew more than allowed).
    Exceeded {
        asset: Option<AssetId>,
    },
}

/// The proof of what was received, applied and drawn.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ComplianceLog {
    pub records: Vec<Record>,
}

impl ComplianceLog {
    pub fn push(&mut self, r: Record) {
        self.records.push(r);
    }

    /// Records an interface transition.
    pub fn transition(
        &mut self,
        dir: Direction,
        t: &Transition,
        measured: Option<Power>,
        grid: Option<Power>,
    ) {
        let event = match (t.from, t.to) {
            (_, Phase::Failsafe) => RecordKind::FailsafeEntered,
            (Phase::Failsafe, _) => RecordKind::FailsafeLeft,
            (_, Phase::UnlimitedAutonomous) => RecordKind::Autonomous,
            (_, Phase::LimitedControlled) => RecordKind::Received {
                source: match dir {
                    Direction::In => LimitSource::Lpc,
                    Direction::Out => LimitSource::Lpp,
                },
            },
            (Phase::LimitedControlled, _) => RecordKind::Released,
            _ if t.limit.is_some() => RecordKind::Received {
                source: LimitSource::Contact,
            },
            _ => RecordKind::Released,
        };
        self.push(Record {
            at: t.at,
            direction: dir,
            event,
            limit: t.limit,
            measured,
            grid,
        });
    }

    /// CSV export for the grid operator.
    pub fn to_csv(&self) -> String {
        let mut s = String::from("timestamp,direction,event,limit_w,measured_w,grid_w\n");
        for r in &self.records {
            let ev = serde_json::to_value(&r.event)
                .ok()
                .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
                .unwrap_or_default();
            let f = |p: Option<Power>| p.map_or(String::new(), |p| format!("{:.0}", p.w()));
            s.push_str(&format!(
                "{},{},{},{},{},{}\n",
                r.at,
                match r.direction {
                    Direction::In => "consumption",
                    Direction::Out => "production",
                },
                ev,
                f(r.limit),
                f(r.measured),
                f(r.grid)
            ));
        }
        s
    }

    pub fn since(&self, t: Timestamp) -> impl Iterator<Item = &Record> {
        self.records.iter().filter(move |r| r.at >= t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn at(base: Timestamp, secs: u64) -> Timestamp {
        interval::add(base, Duration::from_secs(secs))
    }

    fn iface(now: Timestamp) -> Interface {
        let mut c = ConsumptionControl::germany();
        c.failsafe_limit = Some(Power::watts(4200.0));
        Interface::new(InterfaceConfig::consumption(&c), now)
    }

    #[test]
    fn init_without_partner_goes_autonomous() {
        let t = ts("2026-11-30T10:00:00Z");
        let mut i = iface(t);
        i.tick(at(t, 60));
        assert_eq!(i.phase(), Phase::Init);
        i.tick(at(t, 121));
        assert_eq!(i.phase(), Phase::UnlimitedAutonomous);
        i.input(Input::Heartbeat, at(t, 130));
        assert_eq!(i.phase(), Phase::UnlimitedControlled);
    }

    #[test]
    fn limit_heartbeat_loss_failsafe_and_recovery() {
        let t = ts("2026-11-30T10:00:00Z");
        let mut i = iface(t);
        i.input(Input::Heartbeat, at(t, 5));
        i.input(
            Input::Limit {
                power: Power::watts(5000.0),
                active: true,
                duration: Some(Duration::from_secs(600)),
            },
            at(t, 10),
        );
        assert_eq!(i.phase(), Phase::LimitedControlled);
        assert_eq!(i.active_limit(at(t, 20)).unwrap().power, Power::watts(5000.0));
        // Limit expires.
        i.input(Input::Heartbeat, at(t, 600));
        i.tick(at(t, 611));
        assert_eq!(i.phase(), Phase::UnlimitedControlled);
        assert!(i.active_limit(at(t, 611)).is_none());
        // Heartbeat lost → failsafe with the failsafe limit for two hours.
        i.tick(at(t, 600 + 121));
        assert_eq!(i.phase(), Phase::Failsafe);
        assert_eq!(i.active_limit(at(t, 800)).unwrap().source, LimitSource::Failsafe);
        assert_eq!(i.control_state(at(t, 800)), ControlState::Failsafe);
        // A heartbeat alone does not end the failsafe; the period does.
        i.input(Input::Heartbeat, at(t, 900));
        assert_eq!(i.phase(), Phase::Failsafe);
        i.input(Input::Heartbeat, at(t, 721 + 7200 - 10));
        i.tick(at(t, 721 + 7200));
        assert_eq!(i.phase(), Phase::UnlimitedControlled);
        let tr = i.drain_transitions();
        assert!(
            tr.iter()
                .any(|x| x.to == Phase::Failsafe && x.limit == Some(Power::watts(4200.0)))
        );
    }

    #[test]
    fn new_limit_ends_failsafe() {
        let t = ts("2026-11-30T10:00:00Z");
        let mut i = iface(t);
        i.input(Input::Heartbeat, t);
        i.input(Input::Disconnected, at(t, 10));
        assert_eq!(i.phase(), Phase::Failsafe);
        i.input(
            Input::Limit {
                power: Power::watts(6000.0),
                active: true,
                duration: None,
            },
            at(t, 20),
        );
        assert_eq!(i.phase(), Phase::LimitedControlled);
        i.input(
            Input::Limit {
                power: Power::ZERO,
                active: false,
                duration: None,
            },
            at(t, 30),
        );
        assert_eq!(i.phase(), Phase::UnlimitedControlled);
    }

    #[test]
    fn contact_input_limits() {
        let t = ts("2026-11-30T10:00:00Z");
        let mut cfg = InterfaceConfig::consumption(&ConsumptionControl::germany());
        cfg.contact_limit = Some(Power::watts(4200.0));
        let mut i = Interface::new(cfg, t);
        i.input(Input::Contact { closed: true }, at(t, 1));
        assert_eq!(i.active_limit(at(t, 2)).unwrap().source, LimitSource::Contact);
        i.input(Input::Contact { closed: false }, at(t, 3));
        assert!(i.active_limit(at(t, 4)).is_none());
        assert_eq!(i.drain_transitions().len(), 2);
    }

    #[test]
    fn allocation_respects_minimums_and_priorities() {
        let claims = vec![
            Claim {
                asset: AssetId::new("hp"),
                priority: 10,
                demand: Power::watts(3000.0),
                minimum: Power::watts(4200.0),
            },
            Claim {
                asset: AssetId::new("ev"),
                priority: 1,
                demand: Power::watts(11000.0),
                minimum: Power::watts(4200.0),
            },
        ];
        let a = allocate(Power::watts(8400.0), &claims);
        assert_eq!(a[0].1, Power::watts(3000.0));
        assert_eq!(a[1].1, Power::watts(5400.0));
        let a = allocate(Power::watts(2000.0), &claims);
        // Below the minimums: the minimums still hold.
        assert_eq!(a[1].1, Power::watts(4200.0));
        assert_eq!(minimum_share(&ConsumptionControl::germany(), 3).w(), 4200.0 * 0.8);
    }

    #[test]
    fn compliance_csv() {
        let t = ts("2026-11-30T10:00:00Z");
        let mut i = iface(t);
        let mut log = ComplianceLog::default();
        i.input(Input::Heartbeat, t);
        i.input(
            Input::Limit {
                power: Power::watts(5000.0),
                active: true,
                duration: None,
            },
            at(t, 5),
        );
        i.input(
            Input::Limit {
                power: Power::ZERO,
                active: false,
                duration: None,
            },
            at(t, 65),
        );
        for tr in i.drain_transitions() {
            log.transition(Direction::In, &tr, Some(Power::watts(4800.0)), None);
        }
        let csv = log.to_csv();
        assert!(csv.contains(",consumption,received,5000,4800,"), "{csv}");
        assert!(csv.contains(",consumption,released,"), "{csv}");
    }
}
