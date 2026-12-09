//! `sqlite_bench pages`: WAL frames (pages) per commit and per WAL
//! checkpoint, deterministic and fast (no real-time waiting, no block
//! device). docs/SQLITE-STORAGE-PLAN.md §16.
//!
//! It replays the standard script's data rate (20 records and 165 sample
//! values per reactor per minute) against databases of the old and the new
//! checkpoint layout and reads the numbers from the WAL file itself: a WAL
//! frame is one page written to the WAL; a WAL checkpoint writes each
//! distinct page of the WAL once to the database file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chibio_api::data::{
    PersistedScriptState, Record, RecordBody, RunCheckpoint, SCHEMA_VERSION, ScriptStateFile,
    TimerState, VarsFile,
};
use chibio_api::ids::{DeviceId, Slot};
use chibio_api::time::ClockTrust;
use chibio_api::vars::Value;
use chibio_clock::EpochMs;
use chibio_control::storage::db::{
    CheckpointData, Commit, ExperimentMeta, ReactorDb, SupervisorDb, db_path, encode_checkpoint, schema,
};
use rusqlite::{Connection, TransactionBehavior, params};

use super::{Rng, arg};

/// Records per reactor per minute, and the sample values among them (the
/// standard script's rate).
const RECORDS: u64 = 20;
const VALUES_PER_MINUTE: u64 = 165;

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// Schema 2: `checkpoints` with the newest two rows of text columns,
    /// raw SQL as the old writer did it.
    Legacy,
    /// The schema-3 table, raw SQL, the checkpoint upserted every
    /// `ckpt_every` commits.
    Blob,
    /// The real `ReactorDb::commit`.
    Real,
}

struct Scenario {
    name: &'static str,
    layout: Layout,
    /// A checkpoint in every n-th commit; 0 = never.
    ckpt_every: u64,
    /// `wal_checkpoint(PASSIVE)` every n minutes.
    wal_every: u64,
}

/// A checkpoint of about the size of a standard run's (thermostat, OD cycle
/// and a chemostat script: persisted variables, timers, script state).
fn checkpoint(rng: &mut Rng, minute: u64) -> CheckpointData {
    let mut vars = BTreeMap::new();
    for (ns, names) in [
        ("od", &["gain", "offset", "blank", "slope", "k0", "k1", "k2", "k3"][..]),
        ("pump1", &["flow_ml_s", "min_pwm", "calib_a", "calib_b"]),
        ("pump2", &["flow_ml_s", "min_pwm", "calib_a", "calib_b"]),
        ("pump3", &["flow_ml_s", "min_pwm", "calib_a", "calib_b"]),
        ("pump4", &["flow_ml_s", "min_pwm", "calib_a", "calib_b"]),
        ("led", &["uv", "white", "r", "g", "b", "ir"]),
        ("thermostat", &["target", "kp", "ki", "kd"]),
    ] {
        for n in names {
            vars.insert(format!("{ns}.{n}").parse().unwrap(), Value::Float(rng.f() * 100.0));
        }
    }
    vars.insert("cycle.mode".parse().unwrap(), Value::String("chemostat".into()));
    vars.insert("cycle.enabled".parse().unwrap(), Value::Bool(true));
    let mut timers = BTreeMap::new();
    let mut scripts = BTreeMap::new();
    let mut script_state = BTreeMap::new();
    for s in ["thermostat", "cycle", "chemostat"] {
        let t: Vec<TimerState> = (0..3)
            .map(|i| TimerState {
                handler: format!("on_timer_{i}"),
                period_s: Some(10.0 * (i + 1) as f64),
                last_run_exp_s: Some(minute as f64 * 60.0 - rng.f() * 10.0),
                next_due_exp_s: minute as f64 * 60.0 + rng.f() * 10.0,
                event: None,
            })
            .collect();
        timers.insert(s.to_string(), t);
        scripts.insert(s.to_string(), PersistedScriptState::Active);
        let state: serde_json::Map<String, serde_json::Value> =
            (0..6).map(|i| (format!("state_{i}"), serde_json::json!(rng.f() * 50.0))).collect();
        script_state.insert(s.to_string(), ScriptStateFile { schema: SCHEMA_VERSION, script: s.into(), state });
    }
    CheckpointData {
        run: RunCheckpoint {
            schema: SCHEMA_VERSION,
            active: scripts.keys().cloned().collect(),
            last_runs: Default::default(),
            elapsed_s: minute as f64 * 60.0 + rng.f(),
            last_commit_wall: EpochMs(1_796_800_000_000 + minute as i64 * 60_000),
            last_commit_trusted: true,
            segment: 0,
            segment_tentative: false,
            unresolved_segments: vec![],
            last_flushed_seq: 0,
            timers,
            scripts,
            manual_owned: vec![],
        },
        vars: VarsFile { schema: SCHEMA_VERSION, values: vars },
        script_state,
    }
}

/// One minute of a reactor's records: 20 samples (165 values: 5 x 9 and
/// 15 x 8), and an event every tenth minute.
fn minute_records(rng: &mut Rng, first_seq: u64, minute: u64) -> Vec<Record> {
    let nine = VALUES_PER_MINUTE - RECORDS * 8;
    let wall = |ms: i64| EpochMs(1_796_800_000_000 + minute as i64 * 60_000 + ms);
    let mut v = Vec::new();
    for i in 0..RECORDS {
        let n = if i < nine { 9 } else { 8 };
        let values =
            (0..n).map(|k| (format!("script{}.variable_{k:02}", k % 3), Value::Float(rng.f() * 40.0))).collect();
        v.push(Record {
            seq: first_seq + i,
            body: RecordBody::Sample { values },
            source: "thermostat".into(),
            slot: Some(Slot::M0),
            t_wall: wall(i as i64 * 3_000),
            t_exp: minute as f64 * 60.0 + i as f64 * 3.0,
            t_tentative: false,
            segment: 0,
        });
    }
    if minute % 10 == 9 {
        v.push(Record {
            seq: first_seq + RECORDS,
            body: RecordBody::Event {
                event: "script_log".into(),
                data: serde_json::json!({"level": "warn", "message": "bench"}),
            },
            source: "runtime".into(),
            slot: Some(Slot::M0),
            t_wall: wall(59_000),
            t_exp: minute as f64 * 60.0 + 59.0,
            t_tentative: false,
            segment: 0,
        });
    }
    v
}

fn open_raw(path: &Path) -> Connection {
    let c = Connection::open(path).unwrap();
    c.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    c.pragma_update(None, "synchronous", "NORMAL").unwrap();
    c.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    c.pragma_update(None, "foreign_keys", "ON").unwrap();
    c
}

/// Frames in the WAL file and the distinct pages they hold (what a
/// checkpoint writes to the database file).
fn wal_stats(db: &Path) -> (u64, BTreeSet<u32>) {
    let mut p = db.as_os_str().to_owned();
    p.push("-wal");
    let b = std::fs::read(&p).unwrap_or_default();
    if b.len() < 32 {
        return (0, BTreeSet::new());
    }
    let ps = u32::from_be_bytes(b[8..12].try_into().unwrap()) as usize;
    let n = (b.len() - 32) / (ps + 24);
    let pages = (0..n)
        .map(|i| {
            let o = 32 + i * (ps + 24);
            u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
        })
        .collect();
    (n as u64, pages)
}

/// Page numbers of the frames from `from` on (the last commit's).
fn wal_pages_since(db: &Path, from: u64) -> Vec<u32> {
    let mut p = db.as_os_str().to_owned();
    p.push("-wal");
    let b = std::fs::read(&p).unwrap_or_default();
    if b.len() < 32 {
        return Vec::new();
    }
    let ps = u32::from_be_bytes(b[8..12].try_into().unwrap()) as usize;
    let n = (b.len() - 32) / (ps + 24);
    (from as usize..n)
        .map(|i| {
            let o = 32 + i * (ps + 24);
            u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
        })
        .collect()
}

fn insert_raw(tx: &rusqlite::Transaction<'_>, dev: i64, recs: &[Record], first: bool) {
    let mut ins = tx
        .prepare_cached(
            "INSERT INTO records (dev, seq, kind, t_wall, t_exp, t_tentative, segment, slot, source, event, data)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 'M0', ?6, ?7, ?8)",
        )
        .unwrap();
    let mut sv = tx.prepare_cached("INSERT INTO sample_values (dev, seq, var, value) VALUES (?1, ?2, ?3, ?4)").unwrap();
    if first {
        tx.execute("INSERT INTO segments (dev, segment, tentative) VALUES (?1, 0, 0)", [dev]).unwrap();
    }
    for r in recs {
        match &r.body {
            RecordBody::Sample { values } => {
                ins.execute(params![dev, r.seq as i64, 0, r.t_wall.0, r.t_exp, r.source, None::<String>, None::<String>])
                    .unwrap();
                for (k, (_, v)) in values.iter().enumerate() {
                    let Value::Float(x) = v else { unreachable!() };
                    sv.execute(params![dev, r.seq as i64, k as i64 + 1, x]).unwrap();
                }
            }
            RecordBody::Event { event, data } => {
                ins.execute(params![dev, r.seq as i64, 1, r.t_wall.0, r.t_exp, r.source, event, data.to_string()])
                    .unwrap();
            }
            _ => unreachable!(),
        }
    }
}

#[derive(Default)]
struct Stats {
    commit_frames_with: Vec<u64>,
    commit_frames_without: Vec<u64>,
    ckpt_frames: Vec<u64>,
    ckpt_pages: Vec<u64>,
    /// Frames per table or index over the commits of the last WAL window.
    by_object: BTreeMap<String, u64>,
    commits_sampled: u64,
}

fn avg(v: &[u64]) -> f64 {
    if v.is_empty() { f64::NAN } else { v.iter().sum::<u64>() as f64 / v.len() as f64 }
}

fn run_scenario(s: &Scenario, reactors: usize, minutes: u64, skip: u64) -> Stats {
    let tmp = tempfile::tempdir().unwrap();
    let path = db_path(tmp.path());
    let meta = ExperimentMeta {
        folder: "bench".into(),
        name: "bench".into(),
        created: EpochMs(1_796_800_000_000),
        created_clock: ClockTrust::UserConfirmed,
        ended: None,
        notes: String::new(),
    };
    let ids: Vec<String> = (1..=reactors).map(|d| format!("4916362302172915779{d}")).collect();
    let sup = if s.layout == Layout::Legacy {
        // A schema-2 database as the old code wrote it.
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "page_size", schema::PAGE_SIZE).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.execute_batch(schema::SCHEMA_V1).unwrap();
        let schema::Migration::Sql(m) = &schema::MIGRATIONS[0] else { unreachable!() };
        c.execute_batch(m).unwrap();
        c.execute("INSERT INTO experiment (id, folder, name, created, created_clock) VALUES (1, 'b', 'b', 1, 'synced')", [])
            .unwrap();
        c.pragma_update(None, "application_id", schema::APPLICATION_ID).unwrap();
        c.pragma_update(None, "user_version", 2).unwrap();
        None
    } else {
        Some(SupervisorDb::create(&path, &meta).unwrap())
    };
    let walc = open_raw(&path);
    let mut stats = Stats::default();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut raw: Vec<Connection> = Vec::new();
    let mut real: Vec<ReactorDb> = Vec::new();
    for (d, id) in ids.iter().enumerate() {
        match s.layout {
            Layout::Real => real.push(ReactorDb::open(&path, &DeviceId::new(id.as_str()).unwrap()).unwrap()),
            _ => {
                let c = open_raw(&path);
                c.execute("INSERT INTO devices (dev, device_id, joined_at) VALUES (?1, ?2, 1)", params![d as i64 + 1, id])
                    .unwrap();
                raw.push(c);
            }
        }
    }
    if s.layout != Layout::Real {
        for v in 0..9 {
            walc.execute(
                "INSERT INTO variables (var, name, type) VALUES (?1, ?2, 'float')",
                params![v + 1, format!("script{}.variable_{v:02}", v % 3)],
            )
            .unwrap();
        }
    }
    walc.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let mut seqs = vec![0u64; reactors];
    let mut ck_no = vec![0i64; reactors];
    let mut prev_frames = 0u64;
    for minute in 0..minutes {
        for d in 0..reactors {
            let recs = minute_records(&mut rng, seqs[d] + 1, minute);
            let with_ckpt = s.ckpt_every > 0 && (minute + 1) % s.ckpt_every == 0;
            let mut ck = checkpoint(&mut rng, minute);
            ck.run.last_flushed_seq = seqs[d] + recs.len() as u64;
            let now = EpochMs(1_796_800_000_000 + minute as i64 * 60_000 + 60_000);
            match s.layout {
                Layout::Real => {
                    real[d]
                        .commit(&Commit { now, run_config: None, records: &recs, checkpoint: with_ckpt.then_some(&ck) })
                        .unwrap();
                }
                layout => {
                    let c = &mut raw[d];
                    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
                    insert_raw(&tx, d as i64 + 1, &recs, minute == 0);
                    if with_ckpt {
                        let last = ck.run.last_flushed_seq as i64;
                        if layout == Layout::Legacy {
                            ck_no[d] += 1;
                            tx.execute(
                                "INSERT INTO checkpoints (dev, seq, written_at, last_record_seq, run, vars, script_state)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                                params![
                                    d as i64 + 1,
                                    ck_no[d],
                                    now.0,
                                    last,
                                    serde_json::to_string(&ck.run).unwrap(),
                                    serde_json::to_string(&ck.vars).unwrap(),
                                    serde_json::to_string(&ck.script_state).unwrap()
                                ],
                            )
                            .unwrap();
                            tx.execute(
                                "DELETE FROM checkpoints WHERE dev = ?1 AND seq <= ?2",
                                params![d as i64 + 1, ck_no[d] - 2],
                            )
                            .unwrap();
                        } else {
                            tx.execute(
                                "INSERT INTO checkpoints (dev, written_at, last_record_seq, data) VALUES (?1, ?2, ?3, ?4)
                                 ON CONFLICT (dev) DO UPDATE SET written_at = excluded.written_at,
                                   last_record_seq = excluded.last_record_seq, data = excluded.data",
                                params![d as i64 + 1, now.0, last, encode_checkpoint(&ck).unwrap()],
                            )
                            .unwrap();
                        }
                    }
                    tx.commit().unwrap();
                }
            }
            seqs[d] += recs.len() as u64;
            if minute + s.wal_every >= minutes {
                // The last window: which tables and indexes the frames belong to.
                for pg in wal_pages_since(&path, prev_frames) {
                    let name: String = walc
                        .query_row("SELECT name FROM dbstat WHERE pageno = ?1 LIMIT 1", [pg], |r| r.get(0))
                        .unwrap_or_else(|_| "(freed or unknown)".into());
                    *stats.by_object.entry(name).or_default() += 1;
                }
                stats.commits_sampled += 1;
            }
            let (frames, _) = wal_stats(&path);
            let delta = frames - prev_frames;
            prev_frames = frames;
            if minute >= skip {
                if with_ckpt {
                    stats.commit_frames_with.push(delta)
                } else {
                    stats.commit_frames_without.push(delta)
                }
            }
        }
        if (minute + 1) % s.wal_every == 0 {
            let (frames, pages) = wal_stats(&path);
            let (busy, log, done): (i64, i64, i64) = walc
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            assert!(busy == 0 && log as u64 == frames && done == log, "{busy} {log} {done} {frames}");
            // Empties the WAL file so the next frame counts start at 0.
            walc.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
            prev_frames = 0;
            if minute >= skip {
                stats.ckpt_frames.push(frames);
                stats.ckpt_pages.push(pages.len() as u64);
            }
        }
    }
    drop(sup);
    stats
}

pub fn run(args: &[String]) {
    let reactors: usize = arg(args, "--reactors", 4);
    let minutes: u64 = arg(args, "--minutes", 360);
    let skip: u64 = arg(args, "--skip", 60);
    let sc = |name, layout, ckpt_every, wal_every| Scenario { name, layout, ckpt_every, wal_every };
    let scenarios = [
        sc("BEFORE: checkpoint every 15th commit (2 text rows kept), WAL checkpoint every 1 min", Layout::Legacy, 15, 1),
        sc("old layout, WAL checkpoint every 15 min", Layout::Legacy, 15, 15),
        sc("new layout without any checkpoint, WAL checkpoint every 15 min", Layout::Blob, 0, 15),
        sc("AFTER (raw SQL): blob upsert in every commit, WAL checkpoint every 15 min", Layout::Blob, 1, 15),
        sc("AFTER (real ReactorDb): checkpoint in every commit, WAL checkpoint every 15 min", Layout::Real, 1, 15),
        sc("real ReactorDb without checkpoint, WAL checkpoint every 15 min", Layout::Real, 0, 15),
    ];
    println!(
        "{reactors} reactors, {minutes} min (the first {skip} not counted), {RECORDS} records and \
         {VALUES_PER_MINUTE} sample values per reactor per minute, page size {}",
        schema::PAGE_SIZE
    );
    println!(
        "frames = WAL frames (pages written to the WAL file); pages = distinct pages a WAL checkpoint writes to \
         the database file\n"
    );
    for s in &scenarios {
        let st = run_scenario(s, reactors, minutes, skip);
        let n = (st.commit_frames_with.len() + st.commit_frames_without.len()) as f64;
        let mean = (st.commit_frames_with.iter().sum::<u64>() + st.commit_frames_without.iter().sum::<u64>()) as f64 / n;
        let db_per_min = avg(&st.ckpt_pages) / (reactors as f64 * s.wal_every as f64);
        println!("{}", s.name);
        println!(
            "  frames per reactor commit: without checkpoint {:.2} (n={}), with checkpoint {:.2} (n={}), mean {:.2}",
            avg(&st.commit_frames_without),
            st.commit_frames_without.len(),
            avg(&st.commit_frames_with),
            st.commit_frames_with.len(),
            mean
        );
        println!(
            "  per WAL checkpoint (all reactors, every {} min): {:.1} frames in the WAL, {:.1} distinct pages written \
             to the database",
            s.wal_every,
            avg(&st.ckpt_frames),
            avg(&st.ckpt_pages)
        );
        let sampled = st.commits_sampled.max(1) as f64;
        let parts: Vec<String> = st.by_object.iter().map(|(k, v)| format!("{k} {:.1}", *v as f64 / sampled)).collect();
        println!("  frames per commit by table/index (last window): {}", parts.join(", "));
        println!(
            "  pages written per reactor-hour: {:.0} (WAL {:.0} + database {:.0}); WAL at its largest {:.2} MB\n",
            (mean + db_per_min) * 60.0,
            mean * 60.0,
            db_per_min * 60.0,
            st.ckpt_frames.iter().copied().max().unwrap_or(0) as f64 * 4120.0 / 1e6
        );
    }
    let mut rng = Rng(7);
    let ck = checkpoint(&mut rng, 100);
    println!(
        "the checkpoint of this bench: {} bytes of JSON, {} bytes compressed",
        serde_json::to_vec(&ck).unwrap().len(),
        encode_checkpoint(&ck).unwrap().len()
    );
}
