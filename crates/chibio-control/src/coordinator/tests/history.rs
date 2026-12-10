//! Variable history (docs/design.md, "Variable history and live updates"): database plus uncommitted tail,
//! downsampling, ended experiments, live updates.

use super::*;
use chibio_api::control::{HistoryQuery, RecordQuery};
use chibio_api::data::RecordBody;

const TICKER: &str = r#"
export("n", #{ default: 0, record: true });
on(every(2.0), "tick");
fn tick(info) { ticker.n += 1; }
"#;

fn q(max_points: u32) -> HistoryQuery {
    HistoryQuery { names: vec!["ticker.n".into()], max_points, ..Default::default() }
}

fn total(h: &chibio_api::control::HistoryRange) -> u32 {
    h.series[0].points.iter().map(|p| p.n).sum()
}

/// Sample records that carry `ticker.n`.
fn ticker_samples(c: &Coordinator) -> Vec<Record> {
    all_records(c)
        .into_iter()
        .filter(|r| matches!(&r.body, RecordBody::Sample { values } if values.contains_key("ticker.n")))
        .collect()
}

#[test]
fn history_spans_the_commit_boundary_without_gaps_or_duplicates() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("ticker", TICKER)]);
    rig.run_for(41.0);
    // Nothing committed yet beyond the join: the history is all tail.
    let n1 = ticker_samples(&c).len() as u32;
    assert!(n1 >= 20, "{n1}");
    let h = c.history(q(10)).unwrap();
    assert_eq!(total(&h), n1);
    // Commit, then add uncommitted samples: both are present, once each.
    c.inner.sink.flush().unwrap();
    assert!(c.inner.sink.last_flushed_seq() >= c.status().unwrap().last_flushed_seq);
    rig.run_for(20.0);
    let n2 = ticker_samples(&c).len() as u32;
    assert!(n2 > n1 + 5);
    assert!(c.inner.sink.last_flushed_seq() < c.inner.sink.last_seq(), "an uncommitted tail exists");
    let h = c.history(q(10)).unwrap();
    assert_eq!(total(&h), n2, "committed and uncommitted values, once each");
    // Mean over the whole series is the mean of the counter's values.
    let all = ticker_samples(&c);
    let want: f64 = all.iter().map(|r| val(r, "ticker.n").as_f64().unwrap()).sum::<f64>() / all.len() as f64;
    let got: f64 = h.series[0].points.iter().map(|p| p.mean * p.n as f64).sum::<f64>() / n2 as f64;
    assert!((want - got).abs() < 1e-9, "{want} vs {got}");
    // Flushing again changes nothing (the same values now come from the database).
    c.inner.sink.flush().unwrap();
    let h2 = c.history(q(10)).unwrap();
    assert_eq!(total(&h2), n2);
    assert_eq!(h2.series, h.series);
    assert_eq!(h2.last_seq, c.inner.sink.last_seq());
    // The range ends at the newest sample.
    assert!((h2.to_t_exp - all.last().unwrap().t_exp).abs() < 1e-9);
}

#[test]
fn history_is_downsampled_and_ranges_apply() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("ticker", TICKER)]);
    rig.run_for(101.0);
    c.inner.sink.flush().unwrap();
    rig.run_for(20.0);
    let all = ticker_samples(&c);
    for pts in [1u32, 4, 7, 200] {
        let h = c.history(q(pts)).unwrap();
        let s = &h.series[0].points;
        assert!(!s.is_empty() && s.len() <= pts as usize, "{pts}: {}", s.len());
        assert_eq!(total(&h), all.len() as u32);
        assert!(s.iter().all(|p| p.min <= p.mean && p.mean <= p.max));
        assert!(s.windows(2).all(|w| w[0].t_exp < w[1].t_exp));
        assert!((h.bucket_s * f64::from(pts) - (h.to_t_exp - h.from_t_exp)).abs() < 1e-6);
    }
    // Min and max are the extremes of the counter in the bucket (it only grows).
    let one = &c.history(q(1)).unwrap().series[0].points[0];
    assert_eq!(one.min, 1.0);
    assert_eq!(one.max, all.len() as f64);
    // A sub-range counts only its samples, from both sides of the boundary.
    let (from, to) = (50.0, 110.0);
    let want = all.iter().filter(|r| r.t_exp >= from && r.t_exp <= to).count() as u32;
    let h = c.history(HistoryQuery { from_t_exp: Some(from), to_t_exp: Some(to), ..q(5) }).unwrap();
    assert_eq!(total(&h), want);
    // Unknown names give empty series; bad queries are refused.
    let h = c.history(HistoryQuery { names: vec!["nope.x".into()], ..q(5) }).unwrap();
    assert!(h.series[0].points.is_empty());
    assert!(matches!(c.history(q(0)), Err(chibio_api::control::ControlError::InvalidArgument { .. })));
    assert!(matches!(
        c.history(HistoryQuery { from_t_exp: Some(5.0), to_t_exp: Some(5.0), ..q(5) }),
        Err(chibio_api::control::ControlError::InvalidArgument { .. })
    ));
}

#[test]
fn an_ended_experiment_is_answered_from_the_database_alone() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("ticker", TICKER)]);
    rig.run_for(61.0);
    let live = c.history(q(10)).unwrap();
    rig.drive(|| c.leave_experiment().unwrap());
    // No reactor attached: the database has everything the reactor had.
    let db = rig.exps.db_path(&rig.exp.folder);
    let ended = crate::storage::history::from_db(&db, &rig.id, &q(10)).unwrap();
    assert_eq!(total(&ended), total(&live));
    assert!(ended.last_seq >= live.last_seq);
    assert_eq!(ended.series[0].points.len(), live.series[0].points.len());
}

#[test]
fn variable_updates_follow_the_stream() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("ticker", TICKER)]);
    rig.run_for(21.0);
    let first = c.variable_updates(0, vec!["ticker.n".into()], 1000).unwrap();
    assert!(!first.truncated);
    assert!(first.updates.len() >= 8, "{}", first.updates.len());
    assert!(first.updates.iter().all(|u| u.name == "ticker.n"));
    assert!(first.updates.windows(2).all(|w| w[0].t_exp < w[1].t_exp && w[0].seq < w[1].seq));
    // The history joins with the updates by seq: nothing twice, nothing missing.
    let h = c.history(q(10)).unwrap();
    assert_eq!(total(&h) as usize, first.updates.len());
    rig.run_for(11.0);
    let next = c.variable_updates(h.last_seq, vec!["ticker.n".into()], 1000).unwrap();
    assert!(!next.updates.is_empty() && next.updates.iter().all(|u| u.seq > h.last_seq));
    assert_eq!(total(&c.history(q(10)).unwrap()) as usize, first.updates.len() + next.updates.len());
    // Nothing new: the cursor stays.
    let none = c.variable_updates(next.last_seq, vec![], 10).unwrap();
    assert!(none.updates.is_empty());
    assert_eq!(none.last_seq, next.last_seq.max(c.inner.sink.last_seq()));
    // No name filter: every recorded value; the limit counts records.
    let some = c.variable_updates(0, vec![], 2).unwrap();
    assert!(some.last_seq <= 2 + some.updates.iter().map(|u| u.seq).min().unwrap_or(0) + 1);
    assert!(matches!(
        c.variable_updates(0, vec![], 0),
        Err(chibio_api::control::ControlError::InvalidArgument { .. })
    ));
    // `records` agrees about the stream's end.
    let page = c.records(RecordQuery { after_seq: 0, limit: 1000, ..Default::default() }).unwrap();
    assert!(page.last_seq >= next.last_seq);
}
