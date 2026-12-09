//! The checkpoint table across schema versions (SQLITE-STORAGE-PLAN.md §16):
//! readers on v1, v2 and v3 databases, and the migration 2 -> 3.

use std::path::Path;

use chibio_clock::EpochMs;
use rusqlite::Connection;

use super::tests::{DEV_A, DEV_B, ckpt, dev, new_db, now, sample};
use super::*;

/// Inserts a schema-1/2 checkpoint row (plain JSON columns).
fn legacy_row(conn: &Connection, dev: i64, seq: i64, last_record_seq: i64, ck: &CheckpointData) {
    conn.execute(
        "INSERT INTO checkpoints (dev, seq, written_at, last_record_seq, run, vars, script_state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            dev,
            seq,
            seq * 1000,
            last_record_seq,
            serde_json::to_string(&ck.run).unwrap(),
            serde_json::to_string(&ck.vars).unwrap(),
            serde_json::to_string(&ck.script_state).unwrap(),
        ],
    )
    .unwrap();
}

/// A database of the given old `version` (1 or 2) with two devices:
/// * A: checkpoints 1 and 2 valid (marker = seq), 3 broken;
/// * B: one checkpoint, broken (`vars`).
fn make_old(path: &Path, version: i32) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "page_size", schema::PAGE_SIZE).unwrap();
    conn.execute_batch(schema::SCHEMA_V1).unwrap();
    if version >= 2 {
        match &schema::MIGRATIONS[0] {
            schema::Migration::Sql(sql) => conn.execute_batch(sql).unwrap(),
            _ => unreachable!(),
        }
    }
    conn.execute(
        "INSERT INTO experiment (id, folder, name, created, created_clock, ended) VALUES (1, 'f', 'old', 1, 'user_confirmed', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO devices (dev, device_id, joined_at) VALUES (1, ?1, 10), (2, ?2, 20)",
        [DEV_A, DEV_B],
    )
    .unwrap();
    for seq in 1..=2 {
        legacy_row(&conn, 1, seq, seq * 10, &ckpt(1_000 + seq, seq));
    }
    legacy_row(&conn, 1, 3, 30, &ckpt(1_003, 3));
    conn.execute("UPDATE checkpoints SET run = '{ broken' WHERE dev = 1 AND seq = 3", []).unwrap();
    legacy_row(&conn, 2, 1, 5, &ckpt(2_000, 9));
    conn.execute("UPDATE checkpoints SET vars = 'x' WHERE dev = 2", []).unwrap();
    conn.pragma_update(None, "application_id", schema::APPLICATION_ID).unwrap();
    conn.pragma_update(None, "user_version", version).unwrap();
}

#[test]
fn readers_read_v1_and_v2_checkpoints() {
    for version in [1, 2] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("experiment.sqlite");
        make_old(&p, version);
        let r = DbReader::open(&p).unwrap();
        assert_eq!(r.version(), version);
        // Device A: the newest checkpoint that parses (3 is broken), as the
        // old writer's recovery did.
        let c = r.checkpoint(&dev(DEV_A)).unwrap().unwrap();
        assert_eq!((c.last_record_seq, c.written_at), (20, EpochMs(2000)));
        assert_eq!(c.data, ckpt(1_002, 2));
        // Device B: checkpoints exist but none parses.
        assert!(matches!(r.checkpoint(&dev(DEV_B)), Err(DbError::BadCheckpoint(_))));
        // An unknown device has none.
        assert_eq!(r.checkpoint(&dev("11111111111111111111")).unwrap(), None);
        // The newest `last_commit_wall` is read from the JSON text columns
        // (including the broken rows' valid `run` of B: 2000).
        assert_eq!(r.newest_commit_wall().unwrap(), Some(EpochMs(2_000)));
        // Nothing was changed by reading.
        let v: i32 = r.connection().query_row("PRAGMA user_version", [], |x| x.get(0)).unwrap();
        assert_eq!(v, version);
    }
}

#[test]
fn migration_2_to_3_converts_the_newest_checkpoint_per_device() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("experiment.sqlite");
    make_old(&p, 2);
    let s = SupervisorDb::open(&p).unwrap();
    let v: i32 = s.connection().query_row("PRAGMA user_version", [], |x| x.get(0)).unwrap();
    assert_eq!(v, 3);
    // The new table: one row per device, a BLOB, no leftovers.
    let cols: Vec<String> = s
        .connection()
        .prepare("SELECT name FROM pragma_table_info('checkpoints') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    assert_eq!(cols, ["dev", "written_at", "last_record_seq", "data"]);
    let n: i64 = s.connection().query_row("SELECT count(*) FROM checkpoints", [], |x| x.get(0)).unwrap();
    assert_eq!(n, 2);
    let leftover: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM sqlite_master WHERE name LIKE 'checkpoints%' AND name <> 'checkpoints'", [], |x| {
            x.get(0)
        })
        .unwrap();
    assert_eq!(leftover, 0);
    // A: the newest valid one (seq 2) with its metadata.
    let r = DbReader::open(&p).unwrap();
    assert_eq!(r.version(), 3);
    let c = r.checkpoint(&dev(DEV_A)).unwrap().unwrap();
    assert_eq!((c.last_record_seq, c.written_at), (20, EpochMs(2000)));
    assert_eq!(c.data, ckpt(1_002, 2));
    // B: nothing parsed; the texts are kept in the new container and a
    // resume reports it as before.
    assert!(matches!(r.checkpoint(&dev(DEV_B)), Err(DbError::BadCheckpoint(_))));
    let (lr, w): (i64, i64) =
        r.connection().query_row("SELECT last_record_seq, written_at FROM checkpoints WHERE dev = 2", [], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
    assert_eq!((lr, w), (5, 1000));
    // B's kept texts still hold a readable  (2000).
    assert_eq!(r.newest_commit_wall().unwrap(), Some(EpochMs(2_000)));
    drop(r);

    // A reactor resumes from the converted checkpoint and overwrites it.
    let mut a = ReactorDb::open(&p, &dev(DEV_A)).unwrap();
    let l = a.load().unwrap();
    assert_eq!(l.checkpoint.unwrap().data, ckpt(1_002, 2));
    a.commit(&Commit { checkpoint: Some(&ckpt(1_004, 4)), ..Commit::at(now()) }).unwrap();
    let n: i64 = a.connection().query_row("SELECT count(*) FROM checkpoints WHERE dev = 1", [], |x| x.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(a.load().unwrap().checkpoint.unwrap().data, ckpt(1_004, 4));
    // Opening again does not migrate again.
    drop(s);
    SupervisorDb::open(&p).unwrap();
}

#[test]
fn migration_from_v1_goes_through_v2_and_a_reactor_refuses_an_old_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("experiment.sqlite");
    make_old(&p, 1);
    // Reactors do not migrate: the supervisor does, when it opens the experiment.
    assert!(matches!(ReactorDb::open(&p, &dev(DEV_A)), Err(DbError::Invalid(m)) if m.contains("not migrated")));
    let s = SupervisorDb::open(&p).unwrap();
    assert_eq!(s.experiment().unwrap().notes, "");
    let r = ReactorDb::open(&p, &dev(DEV_A)).unwrap();
    assert_eq!(r.load().unwrap().checkpoint.unwrap().data, ckpt(1_002, 2));
}

#[test]
fn readers_read_v3_checkpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let (p, _s) = new_db(tmp.path());
    let mut a = ReactorDb::open(&p, &dev(DEV_A)).unwrap();
    assert_eq!(DbReader::open(&p).unwrap().checkpoint(&dev(DEV_A)).unwrap(), None);
    assert_eq!(DbReader::open(&p).unwrap().newest_commit_wall().unwrap(), None);
    a.commit(&Commit { records: &[sample(1, &[])], checkpoint: Some(&ckpt(5_000, 1)), ..Commit::at(EpochMs(77)) })
        .unwrap();
    let r = DbReader::open(&p).unwrap();
    assert_eq!(r.version(), 3);
    let c = r.checkpoint(&dev(DEV_A)).unwrap().unwrap();
    assert_eq!((c.last_record_seq, c.written_at, c.data), (1, EpochMs(77), ckpt(5_000, 1)));
    assert_eq!(r.newest_commit_wall().unwrap(), Some(EpochMs(5_000)));
    // A blob that does not decode is skipped by the clock scan, reported by the reader.
    a.connection().execute("UPDATE checkpoints SET data = x'ff'", []).unwrap();
    let r = DbReader::open(&p).unwrap();
    assert_eq!(r.newest_commit_wall().unwrap(), None);
    assert!(matches!(r.checkpoint(&dev(DEV_A)), Err(DbError::BadCheckpoint(_))));
}
