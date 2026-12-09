//! The UI history (docs/STATE.md §8): one point per sample record (numeric
//! values only), downsampled like the legacy `downsample` when it reaches
//! [`MAX_POINTS`].

use std::collections::BTreeMap;

use chibio_api::data::{HistoryPoint, Record, RecordBody};
use chibio_api::vars::Value;

use crate::storage::ClockCorrections;

/// Downsampling threshold.
pub const MAX_POINTS: usize = 200;
/// Newest points kept as they are when downsampling.
pub const KEEP_NEWEST: usize = 10;

/// A history point for a sample record (`None` for other kinds or samples
/// without numeric values), with known corrections applied.
pub fn point_of(r: &Record, corr: Option<&ClockCorrections>) -> Option<HistoryPoint> {
    let RecordBody::Sample { values } = &r.body else {
        return None;
    };
    let values: BTreeMap<String, f64> = values
        .iter()
        .filter_map(|(k, v)| match v {
            Value::Float(f) if f.is_finite() => Some((k.clone(), *f)),
            Value::Int(i) => Some((k.clone(), *i as f64)),
            Value::Bool(b) => Some((k.clone(), if *b { 1.0 } else { 0.0 })),
            _ => None,
        })
        .collect();
    if values.is_empty() {
        return None;
    }
    let (t_wall, t_exp, tentative) = match corr {
        Some(c) => {
            let t = c.apply(r);
            (t.t_wall, t.t_exp, t.state.is_tentative())
        }
        None => (r.t_wall, r.t_exp, r.t_tentative),
    };
    Some(HistoryPoint {
        t_exp,
        t_wall,
        t_tentative: tentative,
        segment: r.segment,
        values,
    })
}

/// Appends `p` and downsamples if the history reached [`MAX_POINTS`].
pub fn push(points: &mut Vec<HistoryPoint>, p: HistoryPoint) {
    points.push(p);
    if points.len() >= MAX_POINTS {
        downsample(points);
    }
}

/// Appends a point rebuilt from a record that was flushed after the
/// checkpoint's `last_flushed_seq`, unless the checkpoint's history already
/// has it: the checkpoint copies the history after its flush, so a sample
/// produced in between is in both (CONCURRENCY-REVIEW.md C17). Returns whether
/// the point was added. The match is on segment, `t_exp` (to 1 ms: a
/// confirmed correction may round differently) and values, among the newest
/// points only (the downsampling keeps those as they are).
pub fn push_replayed(points: &mut Vec<HistoryPoint>, p: HistoryPoint) -> bool {
    let dup = points.iter().rev().take(KEEP_NEWEST + 1).any(|q| {
        q.segment == p.segment && (q.t_exp - p.t_exp).abs() < 1e-3 && q.values == p.values
    });
    if dup {
        return false;
    }
    push(points, p);
    true
}

/// Legacy downsampling: keep the newest [`KEEP_NEWEST`] points; resample the
/// rest to `round(len / 2) − 1` points at evenly spaced `t_exp` (nearest
/// point).
pub fn downsample(points: &mut Vec<HistoryPoint>) {
    let len = points.len();
    if len <= KEEP_NEWEST + 1 {
        return;
    }
    let target = ((len as f64 / 2.0).round() as usize)
        .saturating_sub(1)
        .max(1);
    let split = len - KEEP_NEWEST;
    let (rest, newest) = points.split_at(split);
    let mut out: Vec<HistoryPoint> = Vec::with_capacity(target + KEEP_NEWEST);
    if rest.len() <= target {
        out.extend_from_slice(rest);
    } else {
        let t0 = rest[0].t_exp;
        let t1 = rest[rest.len() - 1].t_exp;
        let mut j = 0usize;
        for i in 0..target {
            let t = if target == 1 {
                t0
            } else {
                t0 + (t1 - t0) * i as f64 / (target - 1) as f64
            };
            while j + 1 < rest.len() && (rest[j + 1].t_exp - t).abs() <= (rest[j].t_exp - t).abs() {
                j += 1;
            }
            // Never pick the same point twice.
            if out.last().is_some_and(|p: &HistoryPoint| {
                p.t_exp == rest[j].t_exp && p.t_wall == rest[j].t_wall
            }) {
                continue;
            }
            out.push(rest[j].clone());
        }
    }
    out.extend_from_slice(newest);
    *points = out;
}

/// Applies a clock correction in place: tentative points of `segments` move
/// by `gap_s` and become final.
pub fn correct(points: &mut [HistoryPoint], segments: &[u32], gap_s: f64) {
    for p in points
        .iter_mut()
        .filter(|p| p.t_tentative && segments.contains(&p.segment))
    {
        p.t_exp += gap_s;
        p.t_wall = chibio_clock::EpochMs(p.t_wall.0 + (gap_s * 1000.0).round() as i64);
        p.t_tentative = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chibio_clock::EpochMs;

    fn pt(t: f64) -> HistoryPoint {
        HistoryPoint {
            t_exp: t,
            t_wall: EpochMs(t as i64 * 1000),
            t_tentative: false,
            segment: 0,
            values: [("x".to_string(), t)].into_iter().collect(),
        }
    }

    #[test]
    fn stays_bounded_and_keeps_newest() {
        let mut h = Vec::new();
        for i in 0..5000 {
            push(&mut h, pt(i as f64));
            assert!(h.len() < MAX_POINTS);
        }
        let n = h.len();
        let last: Vec<f64> = h[n - KEEP_NEWEST..].iter().map(|p| p.t_exp).collect();
        assert_eq!(last, (4990..5000).map(|i| i as f64).collect::<Vec<_>>());
        // Sorted, oldest point still near the start.
        assert!(h.windows(2).all(|w| w[0].t_exp < w[1].t_exp));
        assert_eq!(h[0].t_exp, 0.0);
    }

    #[test]
    fn replayed_points_are_not_duplicated() {
        let mut h: Vec<HistoryPoint> = (0..5).map(|i| pt(i as f64)).collect();
        // Already in the checkpoint's history: skipped.
        assert!(!push_replayed(&mut h, pt(4.0)));
        assert!(!push_replayed(&mut h, pt(2.0)));
        assert_eq!(h.len(), 5);
        // New: added, once.
        assert!(push_replayed(&mut h, pt(5.0)));
        assert!(!push_replayed(&mut h, pt(5.0)));
        assert_eq!(h.len(), 6);
        // Same time in another segment is a different point.
        let mut other = pt(5.0);
        other.segment = 1;
        assert!(push_replayed(&mut h, other));
    }

    #[test]
    fn downsample_sizes() {
        let mut h: Vec<HistoryPoint> = (0..200).map(|i| pt(i as f64)).collect();
        downsample(&mut h);
        assert_eq!(h.len(), 99 + KEEP_NEWEST);
    }
}
