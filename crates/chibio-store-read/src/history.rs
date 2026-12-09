//! Long-range history: min/max/mean per bucket over a `t_exp` range, read
//! straight from the experiment database (docs/UI-BACKEND.md B4,
//! docs/STATE.md §14).
//!
//! [`history_range`] follows the reader rules: it reads in bounded chunks,
//! each chunk is materialised and its read transaction ended before the next
//! statement (no cursor is held, so the WAL can always be reset), every
//! statement has a time limit ([`ReadLimits::statement_timeout`], enforced by
//! interrupting the statement), and the schema version is checked at open.
//! The range is found with the index `records_t_exp (dev, t_exp)` (schema 2);
//! clock corrections (STATE.md §6.3) are applied from the `segments` table.
//!
//! The database lags the reactor by up to one flush interval (60 s): the
//! caller joins the result with the live stream by `seq`
//! ([`HistoryRange::db_last_seq`]).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use chibio_api::ids::DeviceId;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::corrections::{ClockCorrections, TimeState};
use crate::{DbError, Result, dev_of, last_seq, open_ro, read_segments};

/// Most points per series a caller may ask for.
pub const MAX_POINTS: usize = 10_000;
/// Most variable names per query.
pub const MAX_NAMES: usize = 64;

/// Limits of a long read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadLimits {
    /// Time limit per statement; a slower one is interrupted
    /// ([`DbError::Timeout`]).
    pub statement_timeout: Duration,
    /// How long a statement waits for a lock (readers rarely wait).
    pub busy_timeout: Duration,
    /// Records per chunk (each chunk is one short read).
    pub chunk_records: usize,
}

impl Default for ReadLimits {
    fn default() -> Self {
        ReadLimits { statement_timeout: Duration::from_secs(5), busy_timeout: Duration::from_secs(2), chunk_records: 2000 }
    }
}

/// One bucket of one variable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RangePoint {
    /// Mean corrected `t_exp` of the samples in the bucket (seconds).
    pub t_exp: f64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    /// Samples in the bucket.
    pub n: u32,
    /// At least one sample's time is still uncorrected: its segment was
    /// recorded with an unconfirmed clock and has no `clock_confirmed` gap
    /// (UI-REDESIGN D5).
    pub tentative: bool,
    /// At least one such segment is marked `clock_unresolved`: its time
    /// can never be corrected.
    pub unresolved: bool,
}

/// The points of one variable, ordered by time. Empty if the variable has no
/// samples in the range (or does not exist).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RangeSeries {
    pub name: String,
    pub points: Vec<RangePoint>,
}

/// The result of [`history_range`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryRange {
    /// The requested range (corrected `t_exp`, seconds).
    pub from_t_exp: f64,
    pub to_t_exp: f64,
    /// Width of a bucket: `(to - from) / max_points`.
    pub bucket_s: f64,
    /// One entry per requested name, in the order requested.
    pub series: Vec<RangeSeries>,
    /// The highest `seq` of the device in the database when the query ran;
    /// records above it are only in the reactor's memory (join with the live
    /// stream here).
    pub db_last_seq: u64,
}

/// Runs `f` (which must materialise its result) on `conn` with a time limit:
/// a watchdog thread interrupts the statement when the limit passes.
pub fn guarded<T>(conn: &Connection, limit: Duration, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let handle = conn.get_interrupt_handle();
    let (stop, rx) = mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if rx.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            handle.interrupt();
        }
    });
    let r = f();
    let _ = stop.send(());
    let _ = watchdog.join();
    match r {
        Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(e, _))) if e.code == ErrorCode::OperationInterrupted => {
            Err(DbError::Timeout(limit))
        }
        r => r,
    }
}

#[derive(Default)]
struct Acc {
    min: f64,
    max: f64,
    sum: f64,
    sum_t: f64,
    n: u32,
    tentative: bool,
    unresolved: bool,
}

impl Acc {
    fn add(&mut self, v: f64, t: f64, state: TimeState) {
        if self.n == 0 {
            self.min = v;
            self.max = v;
        } else {
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
        self.sum += v;
        self.sum_t += t;
        self.n += 1;
        self.tentative |= state.is_tentative();
        self.unresolved |= state == TimeState::Unresolved;
    }
}

/// Downsampled history of `names` for `device` between `from_t_exp` and
/// `to_t_exp` (corrected `t_exp`, seconds), at most `max_points` points per
/// variable: the range is cut into `max_points` equal buckets, and each
/// non-empty one gives min, max and mean. Numeric values (float, int, bool as
/// 0/1) only; unresolved segments are included and flagged. An unknown device
/// or variable gives empty series. [`ReadLimits::default`] applies.
pub fn history_range(
    db_path: &Path,
    device: &DeviceId,
    names: &[String],
    from_t_exp: f64,
    to_t_exp: f64,
    max_points: usize,
) -> Result<HistoryRange> {
    history_range_with(db_path, device, names, from_t_exp, to_t_exp, max_points, &ReadLimits::default())
}

/// [`history_range`] with explicit limits.
pub fn history_range_with(
    db_path: &Path,
    device: &DeviceId,
    names: &[String],
    from_t_exp: f64,
    to_t_exp: f64,
    max_points: usize,
    limits: &ReadLimits,
) -> Result<HistoryRange> {
    let invalid = |m: String| Err(DbError::Invalid(m));
    if !(from_t_exp.is_finite() && to_t_exp.is_finite() && from_t_exp < to_t_exp) {
        return invalid(format!("the range [{from_t_exp}, {to_t_exp}] is empty or not finite"));
    }
    if !(1..=MAX_POINTS).contains(&max_points) {
        return invalid(format!("max_points {max_points} is not in 1..={MAX_POINTS}"));
    }
    if names.len() > MAX_NAMES {
        return invalid(format!("{} names; at most {MAX_NAMES}", names.len()));
    }
    let (conn, _version) = open_ro(db_path)?;
    conn.busy_timeout(limits.busy_timeout)?;
    let lim = limits.statement_timeout;
    let bucket_s = (to_t_exp - from_t_exp) / max_points as f64;
    let mut out = HistoryRange {
        from_t_exp,
        to_t_exp,
        bucket_s,
        series: names.iter().map(|n| RangeSeries { name: n.clone(), points: Vec::new() }).collect(),
        db_last_seq: 0,
    };
    let Some(dev) = guarded(&conn, lim, || dev_of(&conn, device))? else {
        return Ok(out);
    };
    out.db_last_seq = guarded(&conn, lim, || last_seq(&conn, dev))?;
    if names.is_empty() {
        return Ok(out);
    }

    // The variables: (var id) -> series index. Strings are not numeric.
    let vars: HashMap<i64, usize> = guarded(&conn, lim, || {
        let marks = vec!["?"; names.len()].join(",");
        let mut st = conn.prepare(&format!("SELECT var, name, type FROM variables WHERE name IN ({marks})"))?;
        let rows = st
            .query_map(params_from_iter(names.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })?
    .into_iter()
    .filter(|(_, _, t)| t != "string")
    .filter_map(|(var, name, _)| names.iter().position(|n| *n == name).map(|i| (var, i)))
    .collect();
    if vars.is_empty() {
        return Ok(out);
    }

    let corrections = ClockCorrections::from_segments(&guarded(&conn, lim, || read_segments(&conn, dev))?);
    // Corrected = raw + gap for tentative records of a confirmed segment, so
    // the raw range to scan is wider by the largest gap.
    let pad = corrections.max_abs_gap_s();
    let (lo, hi) = (from_t_exp - pad, to_t_exp + pad);

    let var_list = vars.keys().map(i64::to_string).collect::<Vec<_>>().join(",");
    let values_sql = format!(
        "SELECT seq, var, value FROM sample_values WHERE dev = ?1 AND seq BETWEEN ?2 AND ?3 AND var IN ({var_list})"
    );
    let mut acc: Vec<BTreeMap<usize, Acc>> = names.iter().map(|_| BTreeMap::new()).collect();
    let chunk = limits.chunk_records.max(1) as i64;
    let (mut cur_t, mut cur_seq) = (lo, 0i64);
    loop {
        // One chunk of sample records in raw `t_exp` order (keyset paging on
        // the index), materialised; the transaction ends with the statement.
        let recs: Vec<(i64, f64, bool, i64)> = guarded(&conn, lim, || {
            let mut st = conn.prepare_cached(
                "SELECT seq, t_exp, t_tentative, segment FROM records
                 WHERE dev = ?1 AND kind = 0 AND (t_exp, seq) > (?2, ?3) AND t_exp <= ?4
                 ORDER BY t_exp, seq LIMIT ?5",
            )?;
            let rows = st
                .query_map(params![dev, cur_t, cur_seq, hi, chunk], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        let Some(&(last_seq_in_chunk, last_t, _, _)) = recs.last() else { break };
        let (min_seq, max_seq) = recs.iter().fold((i64::MAX, i64::MIN), |(a, b), r| (a.min(r.0), b.max(r.0)));
        let by_seq: HashMap<i64, (f64, bool, i64)> = recs.iter().map(|r| (r.0, (r.1, r.2, r.3))).collect();
        // Their values, in a second short read.
        let values: Vec<(i64, i64, f64)> = guarded(&conn, lim, || {
            let mut st = conn.prepare(&values_sql)?;
            let mut rows = st.query(params![dev, min_seq, max_seq])?;
            let mut v = Vec::new();
            while let Some(r) = rows.next()? {
                let x = match r.get_ref(2)? {
                    ValueRef::Integer(i) => i as f64,
                    ValueRef::Real(f) => f,
                    _ => continue,
                };
                v.push((r.get(0)?, r.get(1)?, x));
            }
            Ok(v)
        })?;
        for (seq, var, x) in values {
            let (Some(&(t_raw, tentative, segment)), Some(&series)) = (by_seq.get(&seq), vars.get(&var)) else {
                continue;
            };
            let (t, state) = corrections.apply_t_exp(tentative, segment as u32, t_raw);
            if t < from_t_exp || t > to_t_exp {
                continue;
            }
            let idx = (((t - from_t_exp) / bucket_s).floor() as usize).min(max_points - 1);
            acc[series].entry(idx).or_default().add(x, t, state);
        }
        if (recs.len() as i64) < chunk {
            break;
        }
        (cur_t, cur_seq) = (last_t, last_seq_in_chunk);
    }
    for (s, buckets) in out.series.iter_mut().zip(acc) {
        s.points = buckets
            .into_values()
            .map(|a| RangePoint {
                t_exp: a.sum_t / a.n as f64,
                min: a.min,
                max: a.max,
                mean: a.sum / a.n as f64,
                n: a.n,
                tentative: a.tentative,
                unresolved: a.unresolved,
            })
            .collect();
    }
    Ok(out)
}
