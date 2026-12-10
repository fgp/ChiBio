//! Clock corrections (docs/design.md, "Provisional timestamps and clock corrections").
//!
//! Timestamps are never rewritten on disk. While a segment is tentative its
//! records carry `t_tentative: true`; when the clock becomes trusted the
//! coordinator appends a `clock_confirmed` record for that segment (and a
//! `clock_unresolved` record for earlier tentative segments that can no longer
//! be resolved). [`ClockCorrections`] collects those records and applies them
//! when reading.

use std::collections::{BTreeMap, BTreeSet};

use chibio_api::data::{Record, RecordBody};
use chibio_clock::EpochMs;

use crate::read::SegmentInfo;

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

    /// The corrections recorded in the database's `segments` table (the same
    /// as [`from_records`](Self::from_records) over the whole stream).
    pub fn from_segments(segments: &[SegmentInfo]) -> Self {
        let mut c = ClockCorrections::default();
        for s in segments {
            if let Some(g) = s.gap_s {
                c.confirmed.insert(s.segment, g);
            }
            if s.unresolved {
                c.unresolved.insert(s.segment);
            }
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

    /// The largest `|gap_s|` of any confirmed segment (0 if none): how far a
    /// corrected time can lie from the stored one.
    pub fn max_abs_gap_s(&self) -> f64 {
        self.confirmed.values().fold(0.0, |m, g| m.max(g.abs()))
    }

    /// Corrected `t_exp` of a record given only its stored `t_exp`,
    /// `t_tentative` flag and `segment` (as [`apply`](Self::apply), for
    /// readers that do not build whole records), with its time state.
    pub fn apply_t_exp(&self, t_tentative: bool, segment: u32, t_exp: f64) -> (f64, TimeState) {
        if !t_tentative {
            return (t_exp, TimeState::Final);
        }
        match self.confirmed.get(&segment) {
            Some(gap) => (t_exp + gap, TimeState::Corrected),
            None if self.is_unresolved(segment) => (t_exp, TimeState::Unresolved),
            None => (t_exp, TimeState::Tentative),
        }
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
