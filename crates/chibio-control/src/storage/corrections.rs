//! Clock corrections (docs/STATE.md §6.3; REFACTORING.md §5.5).
//!
//! Timestamps are never rewritten on disk. While a segment is tentative its
//! records carry `t_tentative: true`; when the clock becomes trusted the
//! coordinator appends a `clock_confirmed` record for that segment (and a
//! `clock_unresolved` record for earlier tentative segments that can no longer
//! be resolved). [`ClockCorrections`] collects those records and applies them
//! when reading.

use std::collections::{BTreeMap, BTreeSet};

use chibio_api::data::{Record, RecordBody};
use chibio_api::ids::Slot;
use chibio_api::time::TimeSource;
use chibio_clock::EpochMs;

use super::packets::RecordDraft;

/// How trustworthy a record's timestamps are after applying corrections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeState {
    /// Written with a trusted clock; nothing to correct.
    Final,
    /// Tentative, corrected with the gap of the segment's `clock_confirmed`.
    Corrected,
    /// Tentative, and the segment is marked unresolved: timestamps are only
    /// approximate (zero-gap assumption).
    Unresolved,
    /// Tentative, not (yet) confirmed.
    Tentative,
}

impl TimeState {
    /// `true` unless the timestamp is final or corrected (the CSV `tentative`
    /// column).
    pub fn is_tentative(self) -> bool {
        matches!(self, TimeState::Unresolved | TimeState::Tentative)
    }
}

/// A record's timestamps after correction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CorrectedTime {
    pub t_wall: EpochMs,
    pub t_exp: f64,
    pub state: TimeState,
}

/// The corrections found in a record stream.
#[derive(Clone, Debug, Default)]
pub struct ClockCorrections {
    /// Segment to `gap_s` of its (last) `clock_confirmed` record.
    confirmed: BTreeMap<u32, f64>,
    unresolved: BTreeSet<u32>,
}

impl ClockCorrections {
    /// Collects the `clock_confirmed` / `clock_unresolved` records.
    pub fn from_records<'a>(records: impl IntoIterator<Item = &'a Record>) -> Self {
        let mut c = ClockCorrections::default();
        for r in records {
            c.add(r);
        }
        c
    }

    /// Takes note of `r` if it is a correction record. Feed new records
    /// as they are written to keep the history up to date.
    pub fn add(&mut self, r: &Record) {
        match &r.body {
            RecordBody::ClockConfirmed { gap_s, .. } => {
                self.confirmed.insert(r.segment, *gap_s);
            }
            RecordBody::ClockUnresolved {} => {
                self.unresolved.insert(r.segment);
            }
            _ => {}
        }
    }

    /// The gap of a confirmed segment, in seconds.
    pub fn gap_s(&self, segment: u32) -> Option<f64> {
        self.confirmed.get(&segment).copied()
    }

    /// Whether `segment` was marked unresolved (and never confirmed).
    pub fn is_unresolved(&self, segment: u32) -> bool {
        self.unresolved.contains(&segment) && !self.confirmed.contains_key(&segment)
    }

    /// Corrected timestamps of `r`: for a tentative record, adds the gap of its
    /// segment (`gap_s * 1000` ms to `t_wall`, `gap_s` to `t_exp`); otherwise
    /// returns the values as they are.
    pub fn apply(&self, r: &Record) -> CorrectedTime {
        if !r.t_tentative {
            return CorrectedTime { t_wall: r.t_wall, t_exp: r.t_exp, state: TimeState::Final };
        }
        match self.confirmed.get(&r.segment) {
            Some(gap) => CorrectedTime {
                t_wall: EpochMs(r.t_wall.0 + (gap * 1000.0).round() as i64),
                t_exp: r.t_exp + gap,
                state: TimeState::Corrected,
            },
            None => CorrectedTime {
                t_wall: r.t_wall,
                t_exp: r.t_exp,
                state: if self.is_unresolved(r.segment) { TimeState::Unresolved } else { TimeState::Tentative },
            },
        }
    }
}

/// Draft of the `clock_confirmed` record for `segment` (`source` = `ntp` /
/// `user`). The record itself is not tentative.
pub fn clock_confirmed_draft(
    segment: u32,
    gap_s: f64,
    true_resume_wall: EpochMs,
    source: TimeSource,
    slot: Option<Slot>,
    t_wall: EpochMs,
    t_exp: f64,
) -> RecordDraft {
    RecordDraft {
        body: RecordBody::ClockConfirmed { gap_s, true_resume_wall },
        source: source.as_str().to_string(),
        slot,
        t_wall,
        t_exp,
        t_tentative: false,
        segment,
    }
}

/// Draft of the `clock_unresolved` record for the earlier tentative `segment`.
/// `t_wall`/`t_exp`/`t_tentative`: the time at which it is written (the
/// record's `segment` field is the unresolved one).
pub fn clock_unresolved_draft(
    segment: u32,
    slot: Option<Slot>,
    t_wall: EpochMs,
    t_exp: f64,
    t_tentative: bool,
) -> RecordDraft {
    RecordDraft {
        body: RecordBody::ClockUnresolved {},
        source: "runtime".to_string(),
        slot,
        t_wall,
        t_exp,
        t_tentative,
        segment,
    }
}
