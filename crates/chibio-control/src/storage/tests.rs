//! Tests of the storage layer, including crash injection at every step of the
//! checkpoint and packet protocols (`Io::crash_after`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chibio_api::control::ExportRequest;
use chibio_api::data::{
    HistoryFile, PersistedLifecycle, RecordBody, RunCheckpoint, SCHEMA_VERSION, ScriptStateFile, VarsFile,
};
use chibio_api::ids::{DeviceId, Slot};
use chibio_api::time::{ClockTrust, TimeSource};
use chibio_api::vars::Value;
use chibio_clock::{EpochMs, VirtualClock};

use super::corrections::{clock_confirmed_draft, clock_unresolved_draft};
use super::io::list_names;
use super::*;

const T0: EpochMs = EpochMs(1_796_743_800_000); // 2026-12-08T15:30:00Z

fn dev(s: &str) -> DeviceId {
    DeviceId::new(s).unwrap()
}

fn vclock() -> Arc<VirtualClock> {
    VirtualClock::new(T0)
}

// ---------------------------------------------------------------------------
// Checkpoints
// ---------------------------------------------------------------------------

fn payload(marker: u64) -> CheckpointPayload {
    CheckpointPayload {
        run: RunCheckpoint {
            schema: SCHEMA_VERSION,
            lifecycle: PersistedLifecycle::Running,
            elapsed_s: marker as f64,
            last_commit_wall: T0,
            last_commit_trusted: true,
            segment: 0,
            segment_tentative: false,
            unresolved_segments: vec![],
            last_flushed_seq: marker,
            timers: BTreeMap::new(),
            scripts: BTreeMap::new(),
            manual_owned: vec![],
        },
        vars: VarsFile { schema: SCHEMA_VERSION, values: BTreeMap::new() },
        history: HistoryFile { schema: SCHEMA_VERSION, points: vec![] },
        script_state: [(
            "cycle".to_string(),
            ScriptStateFile {
                schema: SCHEMA_VERSION,
                script: "cycle".into(),
                state: serde_json::json!({"n": marker}).as_object().unwrap().clone(),
            },
        )]
        .into(),
        script_hashes: [("cycle".to_string(), "abc".to_string())].into(),
    }
}

fn cp_writer(io: Io, dir: &Path, clock: &Arc<VirtualClock>) -> CheckpointWriter {
    CheckpointWriter::new(io, dir.to_path_buf(), dev("D1"), "exp".into(), StorageConfig::default(), clock.clone())
        .unwrap()
}

fn cp_load(dir: &Path) -> Result<LoadOutcome> {
    CheckpointLoader::load(&Io::new(), dir, &dev("D1"), "exp", None, &StorageConfig::default())
}

fn loaded(o: Result<LoadOutcome>) -> (LoadedCheckpoint, Vec<CheckpointFallback>) {
    match o.unwrap() {
        LoadOutcome::Loaded { checkpoint, fallbacks } => (*checkpoint, fallbacks),
        LoadOutcome::Fresh => panic!("expected a checkpoint"),
    }
}

fn final_ckpts(dir: &Path) -> Vec<String> {
    list_names(dir).into_iter().filter(|n| n.starts_with("ckpt-") && !n.contains('.')).collect()
}

#[test]
fn checkpoint_roundtrip_keeps_two() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let mut w = cp_writer(Io::new(), t.path(), &clock);
    assert!(matches!(cp_load(t.path()).unwrap(), LoadOutcome::Fresh));
    for i in 1..=5 {
        assert_eq!(w.write(&payload(i), true).unwrap(), WriteOutcome::Written { seq: i });
    }
    assert_eq!(final_ckpts(t.path()), ["ckpt-000004", "ckpt-000005"]);
    let (cp, fb) = loaded(cp_load(t.path()));
    assert!(fb.is_empty());
    assert_eq!(cp.seq, 5);
    assert_eq!(cp.run, payload(5).run);
    assert_eq!(cp.script_state, payload(5).script_state);
    assert_eq!(cp.manifest.script_hashes["cycle"], "abc");
    assert_eq!(cp.manifest.written_at, T0);
    assert!(list_names(t.path()).iter().all(|n| !n.ends_with(".tmp")));
}

#[test]
fn checkpoint_rate_limit_and_force() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let mut w = cp_writer(Io::new(), t.path(), &clock);
    assert!(w.is_due());
    assert_eq!(w.write(&payload(1), false).unwrap(), WriteOutcome::Written { seq: 1 });
    assert!(!w.is_due());
    clock.advance(Duration::from_secs(59));
    assert_eq!(w.write(&payload(2), false).unwrap(), WriteOutcome::RateLimited);
    // Forced writes ignore the limit and restart it.
    assert_eq!(w.write(&payload(2), true).unwrap(), WriteOutcome::Written { seq: 2 });
    clock.advance(Duration::from_secs(59));
    assert_eq!(w.write(&payload(3), false).unwrap(), WriteOutcome::RateLimited);
    clock.advance(Duration::from_secs(1));
    assert!(w.is_due());
    assert_eq!(w.write(&payload(3), false).unwrap(), WriteOutcome::Written { seq: 3 });
    assert_eq!(loaded(cp_load(t.path())).0.seq, 3);
}

/// Crash at every step of a checkpoint write: the loader always finds a valid
/// checkpoint, either the previous one or the new one (never a torn mix).
#[test]
fn checkpoint_crash_at_every_step() {
    for prior in [0u64, 1, 2, 3] {
        let build = |io: Io| {
            let t = tempfile::tempdir().unwrap();
            let clock = vclock();
            let mut w = cp_writer(Io::new(), t.path(), &clock);
            for i in 1..=prior {
                w.write(&payload(i), true).unwrap();
            }
            drop(w);
            let w = CheckpointWriter::new(
                io,
                t.path().to_path_buf(),
                dev("D1"),
                "exp".into(),
                StorageConfig::default(),
                clock.clone(),
            );
            (t, clock, w)
        };
        // Count the steps of an uninterrupted write.
        let io = Io::new();
        let (_t, _c, w) = build(io.clone());
        let mut w = w.unwrap();
        let before = io.steps();
        w.write(&payload(prior + 1), true).unwrap();
        let total = io.steps();
        assert!(total - before >= 10);
        for k in 0..=total {
            let io = Io::crash_after(k);
            let (t, clock, w) = build(io.clone());
            let res = match w {
                Ok(mut w) => w.write(&payload(prior + 1), true),
                Err(e) => Err(e), // crashed while creating the state directory
            };
            let state = cp_load(t.path());
            match state {
                Ok(LoadOutcome::Loaded { checkpoint, fallbacks }) => {
                    assert!(fallbacks.is_empty(), "k={k}: {fallbacks:?}");
                    assert_eq!(checkpoint.seq as f64, checkpoint.run.elapsed_s, "k={k}: contents match their seq");
                    if res.is_ok() {
                        assert_eq!(checkpoint.seq, prior + 1, "k={k}");
                    } else {
                        assert!(
                            checkpoint.seq == prior || checkpoint.seq == prior + 1,
                            "k={k}: got {} after crash",
                            checkpoint.seq
                        );
                    }
                    assert_eq!(checkpoint.script_state, payload(checkpoint.seq).script_state);
                }
                Ok(LoadOutcome::Fresh) => {
                    assert_eq!(prior, 0, "k={k}: lost all checkpoints");
                    assert!(res.is_err(), "k={k}");
                }
                Err(e) => panic!("k={k}: {e}"),
            }
            // A new writer carries on and ends with exactly two valid ones.
            let mut w2 = cp_writer(Io::new(), t.path(), &clock);
            let next = w2.next_seq();
            w2.write(&payload(next), true).unwrap();
            w2.write(&payload(next + 1), true).unwrap();
            assert_eq!(final_ckpts(t.path()).len(), 2, "k={k}");
            assert_eq!(loaded(cp_load(t.path())).0.seq, next + 1);
        }
    }
}

fn corrupt_file(dir: &Path, seq: u64, rel: &str, f: impl FnOnce(Vec<u8>) -> Vec<u8>) {
    let p = dir.join(format!("ckpt-{seq:06}")).join(rel);
    let b = fs::read(&p).unwrap();
    fs::write(p, f(b)).unwrap();
}

#[test]
fn corrupt_latest_checkpoint_falls_back() {
    let clock = vclock();
    for how in 0..4 {
        let t = tempfile::tempdir().unwrap();
        let mut w = cp_writer(Io::new(), t.path(), &clock);
        w.write(&payload(1), true).unwrap();
        w.write(&payload(2), true).unwrap();
        match how {
            0 => corrupt_file(t.path(), 2, "vars.json", |b| b[..b.len() / 2].to_vec()), // truncated
            1 => corrupt_file(t.path(), 2, "run.json", |mut b| {
                b[3] ^= 1;
                b
            }), // bit flip: same size, wrong hash
            2 => fs::remove_file(t.path().join("ckpt-000002/MANIFEST.json")).unwrap(),
            _ => fs::remove_file(t.path().join("ckpt-000002/script_state/cycle.json")).unwrap(),
        }
        let (cp, fb) = loaded(cp_load(t.path()));
        assert_eq!(cp.seq, 1, "how={how}");
        assert_eq!(fb.len(), 1);
        assert_eq!((fb[0].bad_seq, fb[0].used_seq), (2, 1));
        assert!(!fb[0].error.is_empty());
        assert!(t.path().join("ckpt-000002.corrupt").is_dir());
        assert!(!t.path().join("ckpt-000002").exists());
        // The next checkpoint does not reuse the number.
        let mut w = cp_writer(Io::new(), t.path(), &clock);
        assert_eq!(w.write(&payload(3), true).unwrap(), WriteOutcome::Written { seq: 3 });
    }
}

#[test]
fn no_valid_checkpoint_is_an_error_and_leaves_files() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let mut w = cp_writer(Io::new(), t.path(), &clock);
    w.write(&payload(1), true).unwrap();
    w.write(&payload(2), true).unwrap();
    corrupt_file(t.path(), 1, "run.json", |_| b"{".to_vec());
    corrupt_file(t.path(), 2, "run.json", |_| b"{".to_vec());
    match cp_load(t.path()) {
        Err(StorageError::NoValidCheckpoint { errors }) => {
            assert_eq!(errors.iter().map(|e| e.0).collect::<Vec<_>>(), [2, 1]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(final_ckpts(t.path()), ["ckpt-000001", "ckpt-000002"]);
}

#[test]
fn checkpoint_identity_and_script_hash_checks() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let mut w = cp_writer(Io::new(), t.path(), &clock);
    w.write(&payload(1), true).unwrap();
    let load = |d: &str, e: &str, h: Option<&BTreeMap<String, String>>| {
        CheckpointLoader::load(&Io::new(), t.path(), &dev(d), e, h, &StorageConfig::default())
    };
    let ok_hashes: BTreeMap<String, String> = [("cycle".to_string(), "abc".to_string())].into();
    let bad_hashes: BTreeMap<String, String> = [("cycle".to_string(), "xyz".to_string())].into();
    assert!(load("D1", "exp", Some(&ok_hashes)).is_ok());
    assert!(matches!(load("D2", "exp", None), Err(StorageError::NoValidCheckpoint { .. })));
    assert!(matches!(load("D1", "other", None), Err(StorageError::NoValidCheckpoint { .. })));
    assert!(matches!(load("D1", "exp", Some(&bad_hashes)), Err(StorageError::NoValidCheckpoint { .. })));
    // Nothing was renamed: still loadable afterwards.
    assert_eq!(final_ckpts(t.path()), ["ckpt-000001"]);
}

#[test]
fn leftover_tmp_is_deleted_and_corrupt_dirs_capped() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    for i in 1..=8 {
        fs::create_dir_all(t.path().join(format!("ckpt-{i:06}.corrupt"))).unwrap();
    }
    fs::create_dir_all(t.path().join("ckpt-000099.tmp/script_state")).unwrap();
    // The tmp number is not reused either.
    let mut w = cp_writer(Io::new(), t.path(), &clock);
    assert_eq!(w.next_seq(), 100);
    w.write(&payload(100), true).unwrap();
    let corrupt: Vec<String> = list_names(t.path()).into_iter().filter(|n| n.ends_with(".corrupt")).collect();
    assert_eq!(corrupt.len(), 5);
    assert_eq!(corrupt[0], "ckpt-000004.corrupt");
    drop(w);
    fs::create_dir_all(t.path().join("ckpt-000150.tmp")).unwrap();
    let _ = loaded(cp_load(t.path()));
    assert!(!t.path().join("ckpt-000150.tmp").exists());
    assert!(!t.path().join("ckpt-000099.tmp").exists());
}

// ---------------------------------------------------------------------------
// Packets
// ---------------------------------------------------------------------------

fn draft(i: u64) -> RecordDraft {
    RecordDraft {
        body: RecordBody::Sample { values: [("cycle.od".to_string(), Value::Float(i as f64 / 10.0))].into() },
        source: "cycle".into(),
        slot: Some(Slot::M0),
        t_wall: EpochMs(T0.0 + i as i64 * 1000),
        t_exp: i as f64,
        t_tentative: false,
        segment: 0,
    }
}

fn open_writer(io: Io, dir: &Path, limit: usize, clock: &Arc<VirtualClock>, min_seq: u64) -> (RecordWriter, OpenReport) {
    let cfg = StorageConfig { packet_limit_bytes: limit, ..Default::default() };
    RecordWriter::open(io, dir.to_path_buf(), "exp", dev("D1"), cfg, clock.clone(), min_seq).unwrap()
}

fn reader(dir: &Path) -> RecordReader {
    RecordReader::new(dir.to_path_buf(), "exp", dev("D1"))
}

fn seqs(r: &ReadResult) -> Vec<u64> {
    r.records.iter().map(|r| r.seq).collect()
}

fn assert_contiguous(r: &ReadResult, upto: u64) {
    assert_eq!(seqs(r), (1..=upto).collect::<Vec<_>>());
}

fn push_flush(w: &mut RecordWriter, n: u64) -> Result<u64> {
    for _ in 0..n {
        let s = w.next_seq();
        w.push(draft(s))?;
    }
    w.flush()
}

fn data_files(dir: &Path) -> Vec<String> {
    list_names(dir)
}

#[test]
fn packets_basic_versions_and_flush_timing() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, rep) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    assert_eq!(rep.last_seq_in_packets, 0);
    assert_eq!(w.push(draft(1)).unwrap(), 1);
    assert_eq!(w.push(draft(2)).unwrap(), 2);
    assert!(!w.flush_due());
    assert_eq!(w.next_flush_deadline(), Some(w.next_flush_deadline().unwrap()));
    clock.advance(Duration::from_secs(59));
    w.tick().unwrap();
    assert_eq!(w.buffered(), 2);
    clock.advance(Duration::from_secs(1));
    assert!(w.flush_due());
    w.tick().unwrap();
    assert_eq!((w.buffered(), w.last_flushed_seq()), (0, 2));
    assert_eq!(data_files(t.path()), ["packet-000001.v000001.json"]);
    // Empty flush writes nothing.
    w.flush().unwrap();
    for _ in 0..3 {
        push_flush(&mut w, 1).unwrap();
    }
    // Two newest versions kept.
    assert_eq!(data_files(t.path()), ["packet-000001.v000003.json", "packet-000001.v000004.json"]);
    let r = reader(t.path()).read_all();
    assert_contiguous(&r, 5);
    assert!(r.problems.is_empty() && r.fallbacks.is_empty());
    assert_eq!(reader(t.path()).read_after(3).records.len(), 2);
}

#[test]
fn packets_rollover_and_limit() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let limit = 1500;
    let (mut w, _) = open_writer(Io::new(), t.path(), limit, &clock, 0);
    for _ in 0..40 {
        push_flush(&mut w, 2).unwrap();
    }
    let files = data_files(t.path());
    let finals: Vec<&String> = files.iter().filter(|f| !f.contains(".v")).collect();
    let versions: Vec<&String> = files.iter().filter(|f| f.contains(".v")).collect();
    assert!(finals.len() >= 5, "{files:?}");
    assert!(versions.len() <= 2, "{files:?}");
    // Final packets are the previous newest version, never above the limit, never empty.
    for f in &files {
        let n = fs::metadata(t.path().join(f)).unwrap().len() as usize;
        assert!(n <= limit, "{f}: {n} bytes");
    }
    let r = reader(t.path()).read_all();
    assert_contiguous(&r, 80);
    assert!(r.problems.is_empty());
    // Packets are consecutive and numbered from 1.
    let nums: Vec<u64> = finals.iter().map(|f| chibio_api::data::parse_packet_file_name(f).unwrap().0).collect();
    assert_eq!(nums, (1..=nums.len() as u64).collect::<Vec<_>>());
}

#[test]
fn oversized_flush_goes_into_one_packet() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 500, &clock, 0);
    push_flush(&mut w, 1).unwrap();
    push_flush(&mut w, 20).unwrap();
    push_flush(&mut w, 1).unwrap();
    let r = reader(t.path()).read_all();
    assert_contiguous(&r, 22);
    // v1 of packet 1 was finalised, the 20 went into packet 2, the last one into packet 3.
    let files = data_files(t.path());
    assert!(files.contains(&"packet-000001.json".to_string()), "{files:?}");
    assert!(files.contains(&"packet-000002.json".to_string()), "{files:?}");
}

#[test]
fn reopen_continues_seq_and_uses_checkpoint_floor() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    {
        let (mut w, _) = open_writer(Io::new(), t.path(), 1200, &clock, 0);
        for _ in 0..6 {
            push_flush(&mut w, 2).unwrap();
        }
    }
    let (mut w, rep) = open_writer(Io::new(), t.path(), 1200, &clock, 0);
    assert_eq!(rep.last_seq_in_packets, 12);
    assert_eq!(w.next_seq(), 13);
    push_flush(&mut w, 2).unwrap();
    assert_contiguous(&reader(t.path()).read_all(), 14);
    drop(w);
    // The checkpoint says more was flushed than the packets hold: never reuse a seq.
    let (w, _) = open_writer(Io::new(), t.path(), 1200, &clock, 20);
    assert_eq!(w.next_seq(), 21);
}

/// Crash at every step of a series of flushes (rewrites and several
/// rollovers): every acknowledged record survives, nothing is torn, reading
/// never needs repair, repair never loses anything, and writing continues.
#[test]
fn packets_crash_at_every_step() {
    const FLUSHES: u64 = 14;
    let run = |io: Io, dir: &Path| -> u64 {
        let clock: Arc<dyn chibio_clock::Clock> = vclock();
        let cfg = StorageConfig { packet_limit_bytes: 1000, ..Default::default() };
        let Ok((mut w, _)) = RecordWriter::open(io, dir.to_path_buf(), "exp", dev("D1"), cfg, clock, 0) else {
            return 0; // crashed while opening
        };
        let mut acked = 0;
        for _ in 0..FLUSHES {
            match push_flush(&mut w, 3) {
                Ok(s) => acked = s,
                Err(_) => break,
            }
        }
        acked
    };
    let io = Io::new();
    let t = tempfile::tempdir().unwrap();
    assert_eq!(run(io.clone(), t.path()), FLUSHES * 3);
    let total = io.steps();
    assert!(total > 60);
    for k in 0..=total {
        let t = tempfile::tempdir().unwrap();
        let acked = run(Io::crash_after(k), t.path());
        // Read without repair.
        let r = reader(t.path()).read_all();
        assert!(r.problems.is_empty() && r.fallbacks.is_empty(), "k={k}: {:?} {:?}", r.problems, r.fallbacks);
        let m = r.records.len() as u64;
        assert_contiguous(&r, m);
        assert!(m >= acked, "k={k}: acked {acked} but only {m} on disk");
        assert!(m <= FLUSHES * 3);
        // Repair and continue.
        let clock = vclock();
        let (mut w, rep) = open_writer(Io::new(), t.path(), 1000, &clock, 0);
        assert!(rep.fallbacks.is_empty() && rep.problems.is_empty(), "k={k}");
        assert_eq!(rep.last_seq_in_packets, m, "k={k}");
        push_flush(&mut w, 3).unwrap();
        push_flush(&mut w, 3).unwrap();
        let r = reader(t.path()).read_all();
        assert_contiguous(&r, m + 6);
        assert!(r.problems.is_empty(), "k={k}");
        let files = data_files(t.path());
        assert!(files.iter().all(|f| !f.ends_with(".tmp")), "k={k}: {files:?}");
        let versions = files.iter().filter(|f| f.contains(".v")).count();
        assert!(versions <= 2, "k={k}: {files:?}");
    }
}

#[test]
fn append_after_fallback_with_a_seq_gap_starts_a_new_packet() {
    // REVIEW.md B9: the checkpoint says seq 9 was flushed, but the newest
    // usable packet version ends at 6. Appending seq 10 to that packet would
    // make it non-contiguous (and unreadable at the next open).
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    push_flush(&mut w, 3).unwrap();
    push_flush(&mut w, 3).unwrap();
    push_flush(&mut w, 3).unwrap();
    drop(w);
    let p = t.path().join("packet-000001.v000003.json");
    let b = fs::read(&p).unwrap();
    fs::write(&p, &b[..b.len() / 2]).unwrap();
    let (mut w, rep) = open_writer(Io::new(), t.path(), 65536, &clock, 9);
    assert_eq!(rep.last_seq_in_packets, 6);
    assert_eq!(w.next_seq(), 10);
    push_flush(&mut w, 2).unwrap();
    drop(w);
    let r = reader(t.path()).read_all();
    let seqs: Vec<u64> = r.records.iter().map(|x| x.seq).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 10, 11], "{:?}", r.problems);
    // Re-opening finds every packet valid; the gap between packets (the
    // records lost by the fallback) is only reported.
    let (_, rep) = open_writer(Io::new(), t.path(), 65536, &clock, 11);
    assert!(rep.fallbacks.is_empty(), "{:?}", rep.fallbacks);
    assert!(rep.problems.iter().all(|p| p.error == "seq 10 follows 6"), "{:?}", rep.problems);
    assert_eq!(rep.last_seq_in_packets, 11);
}

#[test]
fn truncated_newest_version_falls_back() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    push_flush(&mut w, 3).unwrap();
    push_flush(&mut w, 3).unwrap();
    push_flush(&mut w, 3).unwrap();
    drop(w);
    let p = t.path().join("packet-000001.v000003.json");
    let b = fs::read(&p).unwrap();
    fs::write(&p, &b[..b.len() / 2]).unwrap();
    // Reading falls back without modifying anything.
    let r = reader(t.path()).read_all();
    assert_contiguous(&r, 6);
    assert_eq!(
        r.fallbacks,
        [DataFallback { packet: 1, bad_version: 3, used_version: 2, lost_after_seq: 6 }]
    );
    assert_eq!(r.problems.len(), 1);
    assert!(p.exists());
    // Opening repairs: reports it, removes the bad version, carries on.
    fs::write(t.path().join("packet-000001.v000004.json.tmp"), b"junk").unwrap();
    let (mut w, rep) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    assert_eq!(rep.fallbacks.len(), 1);
    assert_eq!(rep.last_seq_in_packets, 6);
    assert!(!p.exists());
    assert!(!t.path().join("packet-000001.v000004.json.tmp").exists());
    assert_eq!(w.next_seq(), 7);
    push_flush(&mut w, 1).unwrap();
    assert_contiguous(&reader(t.path()).read_all(), 7);
}

#[test]
fn garbage_newest_version_and_corrupt_final_packet_are_reported() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 700, &clock, 0);
    for _ in 0..8 {
        push_flush(&mut w, 2).unwrap();
    }
    drop(w);
    let before = reader(t.path()).read_all();
    assert_contiguous(&before, 16);
    // Destroy a finalised packet in the middle.
    fs::write(t.path().join("packet-000002.json"), b"not json").unwrap();
    let r = reader(t.path()).read_all();
    assert!(r.problems.iter().any(|p| p.file == "packet-000002.json"));
    assert!(r.problems.iter().any(|p| p.error.contains("seq")), "gap reported: {:?}", r.problems);
    assert!(r.records.len() < before.records.len());
    // It is never deleted, not even by open.
    let (mut w, rep) = open_writer(Io::new(), t.path(), 700, &clock, 0);
    assert!(rep.problems.iter().any(|p| p.file == "packet-000002.json"));
    assert!(t.path().join("packet-000002.json").exists());
    assert_eq!(w.next_seq(), 17);
    push_flush(&mut w, 1).unwrap();
}

#[test]
fn final_packet_wins_over_leftover_versions() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 700, &clock, 0);
    for _ in 0..6 {
        push_flush(&mut w, 2).unwrap();
    }
    drop(w);
    let r = reader(t.path()).read_all();
    // Plant a stale (shorter) version next to final packet 1.
    let stale = fs::read(t.path().join("packet-000001.json")).unwrap();
    let mut p: chibio_api::data::Packet = serde_json::from_slice(&stale).unwrap();
    p.version = 9;
    p.records.truncate(1);
    p.last_seq = p.records[0].seq;
    fs::write(t.path().join("packet-000001.v000009.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    assert_eq!(reader(t.path()).read_all().records.len(), r.records.len());
    let (_w, _) = open_writer(Io::new(), t.path(), 700, &clock, 0);
    assert!(!t.path().join("packet-000001.v000009.json").exists());
    assert_eq!(reader(t.path()).read_all().records.len(), r.records.len());
}

#[test]
fn push_rejects_non_finite() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    let mut d = draft(1);
    d.t_exp = f64::NAN;
    assert!(w.push(d).is_err());
    let mut d = draft(1);
    d.body = RecordBody::Sample { values: [("a.b".to_string(), Value::Float(f64::INFINITY))].into() };
    assert!(w.push(d).is_err());
    assert_eq!(w.next_seq(), 1);
}

// ---------------------------------------------------------------------------
// Experiments
// ---------------------------------------------------------------------------

fn estore(root: &Path, clock: &Arc<VirtualClock>) -> ExperimentStore {
    ExperimentStore::new(Layout::new(root), Io::new(), clock.clone())
}

#[test]
fn experiment_folders_and_metadata() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let s = estore(t.path(), &clock);
    let names: BTreeMap<DeviceId, String> = [(dev("D1"), "R1".to_string())].into();
    let a = s.create_experiment("glucose pulse", T0, ClockTrust::Synced, vec![dev("D1")], names.clone()).unwrap();
    assert_eq!(a.folder, "2026-12-08T15-30-00_glucose-pulse");
    assert_eq!(a.name, "glucose pulse");
    let b = s.create_experiment("glucose pulse", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    let c = s.create_experiment("glucose pulse", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    assert_eq!(b.folder, "2026-12-08T15-30-00_glucose-pulse-2");
    assert_eq!(c.folder, "2026-12-08T15-30-00_glucose-pulse-3");
    let weird = s.create_experiment("../../etc/ä", T0, ClockTrust::Unconfirmed, vec![], BTreeMap::new()).unwrap();
    assert_eq!(weird.folder, "2026-12-08T15-30-00_etc");
    assert_eq!(s.read_experiment(&a.folder).unwrap(), a);
    assert!(s.read_experiment("../x").is_err());
    assert_eq!(s.list_experiments().len(), 4);

    let e = s.add_device(&a.folder, &dev("D2")).unwrap();
    assert_eq!(e.devices, [dev("D1"), dev("D2")]);
    assert_eq!(s.add_device(&a.folder, &dev("D2")).unwrap().devices.len(), 2);
    s.set_reactor_name(&a.folder, &dev("D2"), Some("Second")).unwrap();
    let e = s.end_experiment(&a.folder, EpochMs(T0.0 + 5)).unwrap();
    assert_eq!(e.ended, Some(EpochMs(T0.0 + 5)));
    assert_eq!(s.end_experiment(&a.folder, EpochMs(T0.0 + 9)).unwrap().ended, Some(EpochMs(T0.0 + 5)));
    let e = s.read_experiment(&a.folder).unwrap();
    assert_eq!(e.reactor_names.len(), 2);
}

#[test]
fn current_experiment_pointer_and_fallback() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let s = estore(t.path(), &clock);
    assert_eq!(s.current_experiment().unwrap(), None);
    let a = s.create_experiment("a", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    let b = s.create_experiment("b", EpochMs(T0.0 + 60_000), ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    let pointer = t.path().join("state/current_experiment.json");
    // No pointer yet: newest non-ended wins and the pointer is rewritten.
    let cur = s.current_experiment().unwrap().unwrap();
    assert_eq!((cur.folder.as_str(), cur.recovered), (b.folder.as_str(), true));
    assert!(pointer.exists());
    s.set_current(&a.folder, T0).unwrap();
    let cur = s.current_experiment().unwrap().unwrap();
    assert_eq!((cur.folder.as_str(), cur.recovered), (a.folder.as_str(), false));
    // Corrupt pointer: scan again.
    fs::write(&pointer, b"{ broken").unwrap();
    let cur = s.current_experiment().unwrap().unwrap();
    assert_eq!((cur.folder.as_str(), cur.recovered), (b.folder.as_str(), true));
    // Pointer names a missing folder: scan.
    s.set_current("2020-01-01T00-00-00_gone", T0).unwrap();
    assert_eq!(s.current_experiment().unwrap().unwrap().folder, b.folder);
    // Experiment b ended and the pointer still names it (crash between the two steps):
    // no current experiment; the pointer is cleaned up; a is not revived.
    s.end_experiment(&b.folder, T0).unwrap();
    assert_eq!(s.current_experiment().unwrap(), None);
    assert!(!pointer.exists());
    // Pointer gone and only a non-ended one left: it becomes current (the spec'd fallback).
    assert_eq!(s.current_experiment().unwrap().unwrap().folder, a.folder);
    s.end_experiment(&a.folder, T0).unwrap();
    s.clear_current().unwrap();
    assert_eq!(s.current_experiment().unwrap(), None);
}

#[test]
fn pointer_write_is_atomic_at_every_step() {
    let t0 = tempfile::tempdir().unwrap();
    let clock = vclock();
    let io = Io::new();
    let s = ExperimentStore::new(Layout::new(t0.path()), io.clone(), clock.clone());
    s.set_current("2020-01-01T00-00-00_x", T0).unwrap();
    let total = io.steps();
    for k in 0..=total + 3 {
        let t = tempfile::tempdir().unwrap();
        let setup = estore(t.path(), &clock);
        let a = setup.create_experiment("old", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
        let b = setup.create_experiment("new", EpochMs(T0.0 + 1000), ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
        setup.set_current(&a.folder, T0).unwrap();
        let crashing = ExperimentStore::new(Layout::new(t.path()), Io::crash_after(k), clock.clone());
        let _ = crashing.set_current(&b.folder, T0);
        let cur = estore(t.path(), &clock).current_experiment().unwrap().unwrap();
        assert!(cur.folder == a.folder || cur.folder == b.folder, "k={k}");
        estore(t.path(), &clock).cleanup_stale_tmp().unwrap();
        assert!(list_names(&t.path().join("state")).iter().all(|n| !n.ends_with(".tmp")));
    }
}

#[test]
fn reactor_snapshot_is_immutable_and_verified() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let s = estore(t.path(), &clock);
    let e = s.create_experiment("x", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    let d = dev("49163623021729157794");
    assert_eq!(s.read_reactor(&e.folder, &d).unwrap(), None);
    let scripts = [
        ScriptSource { name: "cycle".into(), origin: "scripts/std/cycle.rhai".into(), source: "fn x() {}\n".into() },
        ScriptSource { name: "light".into(), origin: "scripts/std/light.rhai".into(), source: "// light\n".into() },
    ];
    let initial: BTreeMap<_, _> = [("light.on".parse().unwrap(), Value::Bool(true))].into();
    let rf = s.write_reactor_snapshot(&e.folder, &d, T0, &scripts, initial.clone()).unwrap();
    assert_eq!(rf.scripts[0].file, "scripts/cycle.rhai");
    assert_eq!(rf.scripts[0].sha256, sha256_hex(b"fn x() {}\n"));
    assert_eq!(s.read_reactor(&e.folder, &d).unwrap().unwrap(), rf);
    s.verify_snapshot(&e.folder, &d, &rf).unwrap();
    assert_eq!(ExperimentStore::script_hashes(&rf)["light"], sha256_hex(b"// light\n"));
    assert!(matches!(
        s.write_reactor_snapshot(&e.folder, &d, T0, &scripts, initial),
        Err(StorageError::AlreadyExists(_))
    ));
    // Bad names are refused.
    let bad = [ScriptSource { name: "../x".into(), origin: String::new(), source: String::new() }];
    assert!(s.write_reactor_snapshot(&e.folder, &dev("D9"), T0, &bad, BTreeMap::new()).is_err());
    // Tampering is detected; a missing file too.
    let p = s.layout().scripts_dir(&e.folder, &d).join("cycle.rhai");
    fs::write(&p, "fn x() { evil() }").unwrap();
    assert!(matches!(s.verify_snapshot(&e.folder, &d, &rf), Err(StorageError::Invalid(_))));
    fs::remove_file(&p).unwrap();
    assert!(matches!(s.verify_snapshot(&e.folder, &d, &rf), Err(StorageError::NotFound(_))));
    // The data/state paths hang off the device folder.
    assert!(s.layout().data_dir(&e.folder, &d).starts_with(s.layout().device_dir(&e.folder, &d)));
}

#[test]
fn snapshot_crash_never_commits_a_partial_reactor_json() {
    let clock = vclock();
    let scripts = [ScriptSource { name: "cycle".into(), origin: "o".into(), source: "fn x() {}".into() }];
    let d = dev("D1");
    let io = Io::new();
    let t0 = tempfile::tempdir().unwrap();
    let s0 = ExperimentStore::new(Layout::new(t0.path()), io.clone(), clock.clone());
    let e0 = s0.create_experiment("x", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
    let before = io.steps();
    s0.write_reactor_snapshot(&e0.folder, &d, T0, &scripts, BTreeMap::new()).unwrap();
    let total = io.steps();
    for k in before..=total {
        let t = tempfile::tempdir().unwrap();
        let setup = estore(t.path(), &clock);
        let e = setup.create_experiment("x", T0, ClockTrust::Synced, vec![], BTreeMap::new()).unwrap();
        let s = ExperimentStore::new(Layout::new(t.path()), Io::crash_after(k - before), clock.clone());
        let res = s.write_reactor_snapshot(&e.folder, &d, T0, &scripts, BTreeMap::new());
        let rf = setup.read_reactor(&e.folder, &d).unwrap();
        if let Some(rf) = rf {
            setup.verify_snapshot(&e.folder, &d, &rf).unwrap();
        } else {
            assert!(res.is_err());
            // A retry works.
            setup.cleanup_device_tmp(&e.folder, &d).unwrap();
            setup.write_reactor_snapshot(&e.folder, &d, T0, &scripts, BTreeMap::new()).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------
// Corrections and CSV export
// ---------------------------------------------------------------------------

fn sample_at(seg: u32, tentative: bool, t_exp: f64, t_wall: i64, v: f64) -> RecordDraft {
    RecordDraft {
        body: RecordBody::Sample {
            values: [("cycle.od".to_string(), Value::Float(v)), ("temp.ir".to_string(), Value::Float(37.0))].into(),
        },
        source: "cycle".into(),
        slot: Some(Slot::M2),
        t_wall: EpochMs(t_wall),
        t_exp,
        t_tentative: tentative,
        segment: seg,
    }
}

#[test]
fn corrections_apply_to_tentative_records_only() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let (mut w, _) = open_writer(Io::new(), t.path(), 65536, &clock, 0);
    w.push(sample_at(0, false, 10.0, T0.0, 1.0)).unwrap();
    w.push(sample_at(1, true, 20.0, T0.0 + 10_000, 2.0)).unwrap();
    w.push(sample_at(2, true, 30.0, T0.0 + 20_000, 3.0)).unwrap();
    w.push(clock_unresolved_draft(1, None, EpochMs(T0.0 + 20_000), 30.0, true)).unwrap();
    w.push(clock_confirmed_draft(2, -4.5, EpochMs(T0.0 + 15_000), TimeSource::Ntp, None, EpochMs(T0.0 + 21_000), 31.0))
        .unwrap();
    w.push(sample_at(2, false, 32.0, T0.0 + 22_000, 4.0)).unwrap();
    w.push(sample_at(3, true, 40.0, T0.0 + 30_000, 5.0)).unwrap();
    w.flush().unwrap();
    let recs = reader(t.path()).read_all().records;
    let c = ClockCorrections::from_records(&recs);
    assert_eq!(c.gap_s(2), Some(-4.5));
    assert!(c.is_unresolved(1) && !c.is_unresolved(2));
    let tt: Vec<CorrectedTime> = recs.iter().filter(|r| r.kind() == "sample").map(|r| c.apply(r)).collect();
    assert_eq!(tt[0].state, TimeState::Final);
    assert_eq!(tt[1].state, TimeState::Unresolved);
    assert_eq!(tt[1].t_exp, 20.0);
    assert_eq!(tt[2].state, TimeState::Corrected);
    assert_eq!(tt[2].t_exp, 25.5);
    assert_eq!(tt[2].t_wall, EpochMs(T0.0 + 15_500));
    assert_eq!(tt[3].state, TimeState::Final);
    assert_eq!(tt[3].t_exp, 32.0);
    assert_eq!(tt[4].state, TimeState::Tentative);
    // Records on disk keep their original timestamps.
    assert_eq!(recs[2].t_exp, 30.0);
}

#[test]
fn csv_export() {
    let t = tempfile::tempdir().unwrap();
    let clock = vclock();
    let s = estore(t.path(), &clock);
    let names: BTreeMap<DeviceId, String> =
        [(dev("D1"), "Reactor, \"A\"".to_string()), (dev("D2"), "Reactor/A".to_string())].into();
    let e = s
        .create_experiment("exp", T0, ClockTrust::Synced, vec![dev("D1"), dev("D2"), dev("D3")], names)
        .unwrap();
    s.set_current(&e.folder, T0).unwrap();
    let layout = s.layout().clone();
    let write = |d: &str, f: &dyn Fn(&mut RecordWriter)| {
        let (mut w, _) = RecordWriter::open(
            Io::new(),
            layout.data_dir(&e.folder, &dev(d)),
            e.folder.clone(),
            dev(d),
            StorageConfig::default(),
            clock.clone(),
            0,
        )
        .unwrap();
        f(&mut w);
        w.flush().unwrap();
    };
    write("D1", &|w| {
        w.push(sample_at(0, false, 3600.0, T0.0, 0.5)).unwrap();
        w.push(RecordDraft {
            body: RecordBody::Event { event: "start".into(), data: serde_json::json!({}) },
            source: "runtime".into(),
            slot: None,
            t_wall: T0,
            t_exp: 0.0,
            t_tentative: false,
            segment: 0,
        })
        .unwrap();
        w.push(sample_at(1, true, 7200.0, T0.0 + 1000, 0.6)).unwrap();
        w.push(sample_at(2, true, 9000.0, T0.0 + 2000, 0.7)).unwrap();
        w.push(clock_unresolved_draft(1, None, T0, 9000.0, true)).unwrap();
        w.push(clock_confirmed_draft(2, 100.0, EpochMs(T0.0 + 50), TimeSource::User, None, T0, 9100.0)).unwrap();
        w.push(RecordDraft {
            body: RecordBody::Sample {
                values: [("manual.note".to_string(), Value::String("a,b\"c".into())), ("x.flag".to_string(), Value::Bool(true))]
                    .into(),
            },
            source: "manual".into(),
            slot: None,
            t_wall: EpochMs(T0.0 + 5000),
            t_exp: 9200.0,
            t_tentative: false,
            segment: 2,
        })
        .unwrap();
    });
    write("D2", &|w| {
        w.push(sample_at(0, false, 1.0, T0.0, 9.0)).unwrap();
    });
    let req = ExportRequest { experiment: None, devices: None, include_unresolved: false };
    let res = export_csv(&s, &req).unwrap();
    assert_eq!(res.files.len(), 3);
    assert_eq!(res.rows, 3 + 1);
    for f in &res.files {
        assert!(Path::new(f).is_absolute() && Path::new(f).exists(), "{f}");
    }
    let dir = t.path().join("experiments").join(&e.folder).join("export");
    assert_eq!(list_names(&dir), ["D3.csv", "Reactor-A-D2.csv", "Reactor-A.csv"]);
    let csv = fs::read_to_string(dir.join("Reactor-A.csv")).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(
        lines[0],
        "reactor,device_id,seq,time_utc,t_wall_ms,t_exp_s,t_exp_h,segment,tentative,slot,source,cycle.od,manual.note,temp.ir,x.flag"
    );
    assert_eq!(lines.len(), 4, "{csv}");
    assert_eq!(
        lines[1],
        format!("\"Reactor, \"\"A\"\"\",D1,1,2026-12-08T15:30:00.000Z,{},3600,1,0,0,M2,cycle,0.5,,37,", T0.0)
    );
    // seq 3 is in the unresolved segment 1 and skipped; seq 4 in segment 2 is corrected by +100 s.
    assert!(lines[2].starts_with(&format!("\"Reactor, \"\"A\"\"\",D1,4,2026-12-08T15:31:42.000Z,{},9100,", T0.0 + 102_000)), "{}", lines[2]);
    assert!(lines[2].contains(",2,0,M2,cycle,0.7,,37,"));
    assert!(lines[3].ends_with(",2,0,,manual,,\"a,b\"\"c\",,true"), "{}", lines[3]);
    // D3 has no data: header only. D2 uses the sanitised readable name plus the id.
    let d3 = fs::read_to_string(dir.join("D3.csv")).unwrap();
    assert_eq!(d3.lines().count(), 1);

    // Including unresolved rows flags them as tentative.
    let res2 = export_csv(
        &s,
        &ExportRequest { experiment: Some(e.folder.clone()), devices: Some(vec![dev("D1")]), include_unresolved: true },
    )
    .unwrap();
    assert_eq!((res2.files.len(), res2.rows), (1, 4));
    let csv = fs::read_to_string(dir.join("Reactor-A.csv")).unwrap();
    assert!(csv.lines().any(|l| l.contains(",D1,3,") && l.contains(",7200,2,1,1,M2,")), "{csv}");
    // Unknown device and missing experiment are errors.
    assert!(export_csv(&s, &ExportRequest { experiment: None, devices: Some(vec![dev("D9")]), include_unresolved: false }).is_err());
    s.end_experiment(&e.folder, T0).unwrap();
    s.clear_current().unwrap();
    assert!(export_csv(&s, &req).is_err());
}

#[test]
fn iso_time_format() {
    use super::export::iso_utc;
    assert_eq!(iso_utc(EpochMs(0)), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_utc(EpochMs(T0.0 + 123)), "2026-12-08T15:30:00.123Z");
    assert_eq!(iso_utc(EpochMs(951_782_400_000)), "2000-02-29T00:00:00.000Z");
    assert_eq!(iso_utc(EpochMs(-1)), "1969-12-31T23:59:59.999Z");
}
