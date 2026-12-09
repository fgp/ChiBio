//! Variable history for the API (docs/UI-BACKEND.md B9): the experiment
//! database alone ([`from_db`], ended experiments) or the database plus the
//! reactor's in-memory tail ([`with_tail`], a running reactor). Both answer a
//! [`HistoryQuery`] with the same [`HistoryRange`]; `chibio_store_read::
//! history_range` is only used from here.

use std::path::Path;

use chibio_api::control::{ControlError, ControlResult, HistoryQuery, HistoryRange};
use chibio_api::data::{Record, RecordBody};
use chibio_api::ids::DeviceId;
use chibio_api::vars::Value;
use chibio_store_read::{Buckets, DbError, ReadLimits, history_buckets, last_sample_t_exp};

fn err(e: DbError) -> ControlError {
    match e {
        DbError::Invalid(message) => ControlError::InvalidArgument { message },
        DbError::NotFound(p) => ControlError::NotFound { what: p.display().to_string() },
        DbError::Timeout(d) => ControlError::Timeout { message: format!("history query timed out after {d:?}") },
        e => ControlError::Io { message: e.to_string() },
    }
}

/// The range and buckets of `query`; `newest` is the end of the recorded data
/// (the default of `to_t_exp`).
fn buckets(query: &HistoryQuery, newest: Option<f64>) -> ControlResult<Buckets> {
    let from = query.from_t_exp.unwrap_or(0.0);
    let to = query.to_t_exp.unwrap_or_else(|| newest.filter(|t| *t > from).unwrap_or(from + 1.0));
    Buckets::new(&query.names, from, to, query.max_points as usize).map_err(err)
}

/// Answers from the database alone.
pub fn from_db(db_path: &Path, device: &DeviceId, query: &HistoryQuery) -> ControlResult<HistoryRange> {
    let newest = match query.to_t_exp {
        Some(_) => None,
        None => last_sample_t_exp(db_path, device).map_err(err)?,
    };
    let mut b = buckets(query, newest)?;
    let (last, _) = history_buckets(db_path, device, &mut b, &ReadLimits::default(), &[]).map_err(err)?;
    Ok(b.finish(last))
}

/// What the reactor's memory knows beyond the database.
pub struct Tail<'a> {
    /// The newest `t_exp` in memory (default end of the range).
    pub newest_t_exp: Option<f64>,
    /// All records in memory with `seq > after`, oldest first (called with
    /// 0: the whole tail).
    pub newer: &'a dyn Fn(u64) -> Vec<Record>,
}

/// Answers from the database plus the uncommitted tail: records with `seq`
/// above the database's highest are added from memory. No gaps and no
/// duplicates around a flush: the memory snapshot is taken *before* the
/// database is read, so the database's highest `seq` is at least that of the
/// last flush the snapshot saw, and the split is by `seq`. Clock corrections
/// (`clock_confirmed` / `clock_unresolved`) still in memory are applied to
/// the committed samples too.
pub fn with_tail(
    db_path: &Path,
    device: &DeviceId,
    query: &HistoryQuery,
    tail: &Tail<'_>,
) -> ControlResult<HistoryRange> {
    let mem = (tail.newer)(0);
    let newest = match query.to_t_exp {
        Some(_) => None,
        None => {
            let db = last_sample_t_exp(db_path, device).map_err(err)?;
            match (db, tail.newest_t_exp) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            }
        }
    };
    let mut b = buckets(query, newest)?;
    let (db_last, corr) = history_buckets(db_path, device, &mut b, &ReadLimits::default(), &mem).map_err(err)?;
    let mut last = db_last;
    for r in mem.iter().filter(|r| r.seq > db_last) {
        last = last.max(r.seq);
        let RecordBody::Sample { values } = &r.body else { continue };
        let (t, state) = corr.apply_t_exp(r.t_tentative, r.segment, r.t_exp);
        for (name, v) in values {
            let (Some(i), Some(x)) = (b.series_of(name), numeric(v)) else { continue };
            b.add(i, x, t, state);
        }
    }
    Ok(b.finish(last))
}

/// Numeric view of a value: ints and floats, booleans as 0/1 (as in the
/// database); strings are not plotted.
pub fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        v => v.as_f64(),
    }
}
