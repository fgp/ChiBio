//! Time events of one script (docs/controlscripts.md, "Events and handlers"):
//! `every` timers on a `t0 + k·p` grid, `after` one-shots, the missed-run
//! rule and the `ev` values. All times are experiment time (seconds).
//!
//! Named events delivered to this script (docs/controlscripts.md, "Event sources") queue here too, as
//! one-shots due at the event's time and tagged with its name, so timers and
//! events run in one time order and persist the same way.

use std::collections::{BTreeMap, BTreeSet};

use chibio_api::control::TimerStatus;
use chibio_api::data::TimerState;

/// Float slack when comparing times.
pub(crate) const EPS: f64 = 1e-6;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Timer {
    pub handler: String,
    /// `Some` for `every`, `None` for an `after` one-shot.
    pub period: Option<f64>,
    pub next_due: f64,
    /// Tie-breaker: declaration order, then scheduling order.
    pub seq: u64,
    /// A delivered named event (its full name); `None` for a timer.
    pub event: Option<String>,
}

/// What a due timer turns into (the fields of `ev`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fire {
    pub handler: String,
    pub period: Option<f64>,
    pub now: f64,
    pub scheduled: f64,
    pub dt: f64,
    pub missed: i64,
    pub first: bool,
    pub dt_reliable: bool,
    /// A named event (full name); then `scheduled` is the event's time.
    pub event: Option<String>,
}

/// The timers of one script plus per-handler run history.
#[derive(Clone, Debug, Default)]
pub(crate) struct Timers {
    pub timers: Vec<Timer>,
    /// Start time of each handler's previous run.
    pub last_run: BTreeMap<String, f64>,
    /// Handlers whose next run spans a resume with an unconfirmed clock.
    pub unreliable: BTreeSet<String>,
    next_seq: u64,
}

impl Timers {
    pub fn add(&mut self, handler: &str, period: Option<f64>, due: f64) {
        self.push(handler, period, due, None);
    }

    /// Queues named event `name` (full name) for `handler`, occurring at
    /// `time`.
    pub fn add_event(&mut self, handler: &str, name: &str, time: f64) {
        self.push(handler, None, time, Some(name.to_string()));
    }

    /// Number of queued named events.
    pub fn queued_events(&self) -> usize {
        self.timers.iter().filter(|t| t.event.is_some()).count()
    }

    /// Drops the earliest queued named event; returns its name.
    pub fn drop_oldest_event(&mut self) -> Option<String> {
        let i = self
            .timers
            .iter()
            .enumerate()
            .filter(|(_, t)| t.event.is_some())
            .min_by(|(_, a), (_, b)| a.next_due.total_cmp(&b.next_due).then(a.seq.cmp(&b.seq)))
            .map(|(i, _)| i)?;
        self.timers.remove(i).event
    }

    fn push(&mut self, handler: &str, period: Option<f64>, due: f64, event: Option<String>) {
        self.timers.push(Timer {
            handler: handler.to_string(),
            period,
            next_due: due,
            seq: self.next_seq,
            event,
        });
        self.next_seq += 1;
    }

    /// The earliest due timer: `(index, due)`; ties in `seq` order.
    pub fn earliest(&self) -> Option<(usize, f64)> {
        self.timers
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.next_due
                    .total_cmp(&b.next_due)
                    .then(a.seq.cmp(&b.seq))
            })
            .map(|(i, t)| (i, t.next_due))
    }

    /// Fires timer `idx` at experiment time `now` (≥ its due time): computes
    /// `ev`, advances an `every` timer to the next grid point after `now`
    /// (missed due times run once) and removes an `after` timer.
    pub fn fire(&mut self, idx: usize, now: f64) -> Fire {
        let t = self.timers[idx].clone();
        let scheduled = t.next_due;
        if t.event.is_some() {
            // A named event: no run history, no missed-run rule.
            self.timers.remove(idx);
            return Fire {
                handler: t.handler,
                period: None,
                now,
                scheduled,
                dt: 0.0,
                missed: 0,
                first: false,
                dt_reliable: true,
                event: t.event,
            };
        }
        let mut missed = 0i64;
        match t.period {
            Some(p) => {
                let late = (now - scheduled).max(0.0);
                missed = ((late + EPS) / p).floor() as i64;
                self.timers[idx].next_due = scheduled + (missed as f64 + 1.0) * p;
            }
            None => {
                self.timers.remove(idx);
            }
        }
        let prev = self.last_run.insert(t.handler.clone(), now);
        let dt_reliable = !self.unreliable.remove(&t.handler);
        if !dt_reliable {
            // The gap is unknown: it is assumed to be zero (docs/design.md, "Clock trust").
            missed = 0;
        }
        Fire {
            handler: t.handler,
            period: t.period,
            now,
            scheduled,
            dt: prev.map(|p| (now - p).max(0.0)).unwrap_or(0.0),
            missed,
            first: prev.is_none(),
            dt_reliable,
            event: None,
        }
    }

    /// Shifts every time by `g` seconds (clock confirmation, docs/design.md, "Clock trust").
    pub fn shift(&mut self, g: f64) {
        for t in &mut self.timers {
            t.next_due += g;
        }
        for v in self.last_run.values_mut() {
            *v += g;
        }
    }

    /// For checkpoints. `last_run_exp_s` is the start of the handler's
    /// previous run. (The run history of a handler without a pending timer,
    /// e.g. a completed one-shot, is not persisted.)
    pub fn persist(&self) -> Vec<TimerState> {
        let mut v: Vec<&Timer> = self.timers.iter().collect();
        v.sort_by_key(|t| t.seq);
        v.into_iter()
            .map(|t| TimerState {
                handler: t.handler.clone(),
                period_s: t.period,
                last_run_exp_s: match t.event {
                    Some(_) => None,
                    None => self.last_run.get(&t.handler).copied(),
                },
                next_due_exp_s: t.next_due,
                event: t.event.clone(),
            })
            .collect()
    }

    /// For the status API.
    pub fn status(&self) -> Vec<TimerStatus> {
        let mut v: Vec<&Timer> = self.timers.iter().collect();
        v.sort_by(|a, b| a.next_due.total_cmp(&b.next_due).then(a.seq.cmp(&b.seq)));
        v.into_iter()
            .map(|t| TimerStatus {
                handler: t.handler.clone(),
                period_s: t.period,
                next_due_exp_s: t.next_due,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runs_once_for_missed_and_stays_on_grid() {
        let mut t = Timers::default();
        t.add("a", Some(10.0), 0.0);
        let f = t.fire(0, 0.0);
        assert!(f.first);
        assert_eq!((f.dt, f.missed, t.timers[0].next_due), (0.0, 0, 10.0));
        // 35 s late: due at 10 → missed 20 and 30 (and 40 is next).
        let f = t.fire(0, 35.0);
        assert_eq!((f.scheduled, f.missed, f.dt), (10.0, 2, 35.0));
        assert!(!f.first);
        assert_eq!(t.timers[0].next_due, 40.0);
        // Exactly on time.
        let f = t.fire(0, 40.0);
        assert_eq!((f.missed, t.timers[0].next_due), (0, 50.0));
    }

    #[test]
    fn earliest_ties_in_declaration_order_and_after_is_removed() {
        let mut t = Timers::default();
        t.add("b", Some(5.0), 0.0);
        t.add("a", Some(5.0), 0.0);
        t.add("c", None, 0.0);
        assert_eq!(t.earliest(), Some((0, 0.0)));
        t.fire(0, 0.0);
        assert_eq!(t.timers[t.earliest().unwrap().0].handler, "a");
        let i = t.timers.iter().position(|x| x.handler == "c").unwrap();
        t.fire(i, 1.0);
        assert!(t.timers.iter().all(|x| x.handler != "c"));
    }

    #[test]
    fn unreliable_first_run_after_resume() {
        let mut t = Timers::default();
        t.add("a", Some(10.0), 0.0);
        t.last_run.insert("a".into(), -10.0);
        t.unreliable.insert("a".into());
        let f = t.fire(0, 25.0);
        assert!(!f.dt_reliable);
        assert_eq!(f.missed, 0);
        let f = t.fire(0, 30.0);
        assert!(f.dt_reliable);
    }
}
