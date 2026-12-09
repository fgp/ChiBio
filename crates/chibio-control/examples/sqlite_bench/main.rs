//! S0 of docs/SQLITE-STORAGE-PLAN.md: flash writes and lock waits of the
//! shared experiment database, in real time, on the device. No hardware.
//!
//! ```text
//! sqlite_bench run --dir /tmp/s0/a --mode tick --page-size 4096 --writers 4 --minutes 60 \
//!                  --history-every 15 [--disk mmcblk1] > a.jsonl
//! sqlite_bench run --dir /tmp/s0/idle --writers 0 --minutes 30     # baseline
//! ```
//! `run` creates a database with the real schema, spawns `--writers` writer
//! processes (each commits every `--interval` s: `--samples` sample records
//! of `--values` values, an event every 10th commit, a checkpoint row of
//! ≈ 3 KB, the history row of ≈ 52 KB every `--history-every` commits) and,
//! in `tick` mode, one ticker process (`PRAGMA wal_checkpoint(PASSIVE)` every
//! 60 s). `full` mode: `synchronous=FULL`, default autocheckpoint, no ticker.
//! Every 60 s one JSON line with the block device's write counters; at the
//! end one summary line per child and a total.
//!
//! ```text
//! sqlite_bench pages [--reactors 4] [--minutes 360] [--skip 60]
//! ```
//! `pages` (SQLITE-STORAGE-PLAN.md §16, see `pages.rs`) needs neither a device
//! nor waiting: it replays the standard script's data rate against the old and
//! the new checkpoint layout and reports, from the WAL file itself, the WAL
//! frames (pages) per reactor commit with and without a checkpoint, and per
//! WAL checkpoint the frames in the WAL and the pages written to the database.

mod pages;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chibio_control::storage::db::schema;
use rusqlite::{Connection, TransactionBehavior, params};

static BUSY_CALLS: AtomicU64 = AtomicU64::new(0);

fn busy(n: i32) -> bool {
    BUSY_CALLS.fetch_add(1, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(2));
    n < 2500
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn arg<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse().ok().unwrap_or_else(|| panic!("bad value for {name}")))
        .unwrap_or(default)
}

fn disk_counters(disk: &str) -> (u64, u64) {
    let s = std::fs::read_to_string(format!("/sys/block/{disk}/stat")).unwrap_or_default();
    let f: Vec<u64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    if f.len() < 7 { (0, 0) } else { (f[4], f[6]) } // write ios, write sectors
}

/// Names of other processes that could write to the disk (for spotting noise).
fn foreign_procs() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(c) = std::fs::read_to_string(e.path().join("comm")) {
                let c = c.trim().to_string();
                if c.starts_with("chibio") || c.starts_with("python") || c.contains("gunicorn") || c == "cargo" {
                    out.push(c);
                }
            }
        }
    }
    out.sort();
    out
}

fn open(db: &str, mode: &str) -> Connection {
    let c = Connection::open(db).unwrap();
    c.busy_handler(Some(busy)).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    c.pragma_update(None, "foreign_keys", "ON").unwrap();
    if mode == "full" {
        c.pragma_update(None, "synchronous", "FULL").unwrap();
    } else {
        c.pragma_update(None, "synchronous", "NORMAL").unwrap();
        c.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    }
    c
}

fn create(db: &str, page_size: u32, writers: usize, values: usize) {
    let _ = std::fs::remove_file(db);
    let _ = std::fs::remove_file(format!("{db}-wal"));
    let _ = std::fs::remove_file(format!("{db}-shm"));
    let mut c = Connection::open(db).unwrap();
    c.pragma_update(None, "page_size", page_size).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    c.pragma_update(None, "application_id", schema::APPLICATION_ID).unwrap();
    let tx = c.transaction().unwrap();
    // The S0 layout (schema 2; the checkpoint table was a pair of text rows).
    tx.execute_batch(schema::SCHEMA_V1).unwrap();
    let schema::Migration::Sql(m) = &schema::MIGRATIONS[0] else { unreachable!() };
    tx.execute_batch(m).unwrap();
    // S0 ran with a stored UI history (dropped from the schema afterwards:
    // it is rebuilt from the records); kept here to reproduce the numbers.
    tx.execute_batch(
        "CREATE TABLE history (dev INTEGER PRIMARY KEY REFERENCES devices, last_record_seq INTEGER NOT NULL,
           written_at INTEGER NOT NULL, points TEXT NOT NULL) STRICT;",
    )
    .unwrap();
    tx.execute(
        "INSERT INTO experiment VALUES (1, 'bench', 'bench', ?1, 'synced', NULL)",
        params![now_ms()],
    )
    .unwrap();
    for d in 1..=writers {
        tx.execute(
            "INSERT INTO devices (dev, device_id, name, joined_at) VALUES (?1, ?2, NULL, ?3)",
            params![d as i64, format!("4916362302172915779{d}"), now_ms()],
        )
        .unwrap();
    }
    for v in 0..values {
        tx.execute("INSERT INTO variables (var, name, type) VALUES (?1, ?2, 'float')", params![
            v as i64 + 1,
            format!("script{}.variable_{v:02}", v % 3)
        ])
        .unwrap();
    }
    tx.pragma_update(None, "user_version", 2).unwrap();
    tx.commit().unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

fn json_blob(rng: &mut Rng, target: usize) -> String {
    let mut s = String::from("{\"points\":[");
    while s.len() < target {
        s.push_str(&format!(
            "{{\"t_exp\":{:.9},\"t_wall\":{},\"v\":[{},{},{},{},{},{},{},{}]}},",
            rng.f() * 1e5,
            1_796_790_400_753u64 + rng.next() % 100_000_000,
            rng.f(),
            rng.f() * 30.0,
            rng.f(),
            rng.f(),
            rng.f(),
            rng.f(),
            rng.f(),
            rng.f() * 30.0
        ));
    }
    s.pop();
    s.push_str("]}");
    s
}

#[allow(clippy::too_many_arguments)]
fn writer(args: &[String]) {
    let db: String = arg(args, "--db", String::new());
    let mode: String = arg(args, "--mode", "tick".to_string());
    let dev: i64 = arg(args, "--dev", 1);
    let start: i64 = arg(args, "--start", now_ms());
    let phase_ms: i64 = arg(args, "--phase-ms", 0);
    let interval_ms: i64 = arg::<i64>(args, "--interval", 60) * 1000;
    let minutes: i64 = arg(args, "--minutes", 60);
    let samples: usize = arg(args, "--samples", 4);
    let values: usize = arg(args, "--values", 12);
    let history_every: u64 = arg(args, "--history-every", 15);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ dev as u64);
    let mut c = open(&db, &mode);
    let end = start + minutes * 60_000;
    let (mut seq, mut ck, mut commits, mut failures) = (0i64, 0i64, 0u64, 0u64);
    let (mut max_wait, mut max_commit, mut sum_commit) = (0f64, 0f64, 0f64);
    let mut slow = 0u64;
    let mut k = 0i64;
    loop {
        let due = start + phase_ms + k * interval_ms;
        if due >= end {
            break;
        }
        let now = now_ms();
        if due > now {
            std::thread::sleep(Duration::from_millis((due - now) as u64));
        }
        k += 1;
        // Prepare everything before BEGIN.
        let t_wall = now_ms();
        let run = json_blob(&mut rng, 800);
        let vars = json_blob(&mut rng, 1600);
        let st = json_blob(&mut rng, 500);
        let hist = (history_every > 0 && (k as u64 - 1) % history_every == 0).then(|| json_blob(&mut rng, 52_000));
        let vals: Vec<Vec<f64>> = (0..samples).map(|_| (0..values).map(|_| rng.f() * 40.0).collect()).collect();
        let t0 = Instant::now();
        let r: rusqlite::Result<()> = (|| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let waited = t0.elapsed().as_secs_f64() * 1e3;
            max_wait = max_wait.max(waited);
            {
                let mut rec = tx.prepare_cached(
                    "INSERT INTO records (dev, seq, kind, t_wall, t_exp, t_tentative, segment, slot, source, event, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 'M0', ?6, ?7, ?8)",
                )?;
                let mut sv = tx.prepare_cached("INSERT INTO sample_values (dev, seq, var, value) VALUES (?1, ?2, ?3, ?4)")?;
                for v in &vals {
                    seq += 1;
                    rec.execute(params![dev, seq, 0, t_wall, t_wall as f64 / 1e3, "thermostat", None::<String>, None::<String>])?;
                    for (i, x) in v.iter().enumerate() {
                        sv.execute(params![dev, seq, i as i64 + 1, x])?;
                    }
                }
                if k % 10 == 0 {
                    seq += 1;
                    rec.execute(params![dev, seq, 1, t_wall, t_wall as f64 / 1e3, "runtime", "script_log", r#"{"level":"warn","message":"bench event"}"#])?;
                }
                ck += 1;
                tx.execute(
                    "INSERT INTO checkpoints (dev, seq, written_at, last_record_seq, run, vars, script_state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![dev, ck, t_wall, seq, run, vars, st],
                )?;
                tx.execute("DELETE FROM checkpoints WHERE dev = ?1 AND seq <= ?2", params![dev, ck - 2])?;
                if let Some(h) = &hist {
                    tx.execute(
                        "INSERT INTO history (dev, last_record_seq, written_at, points) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (dev) DO UPDATE SET last_record_seq = excluded.last_record_seq,
                           written_at = excluded.written_at, points = excluded.points",
                        params![dev, seq, t_wall, h],
                    )?;
                }
            }
            tx.commit()
        })();
        let took = t0.elapsed().as_secs_f64() * 1e3;
        match r {
            Ok(()) => {
                commits += 1;
                sum_commit += took;
                max_commit = max_commit.max(took);
                if took > 100.0 {
                    slow += 1;
                }
            }
            Err(e) => {
                failures += 1;
                eprintln!("writer {dev}: commit failed: {e}");
            }
        }
    }
    println!(
        "{{\"role\":\"writer\",\"dev\":{dev},\"commits\":{commits},\"failures\":{failures},\"busy_calls\":{},\"max_lock_wait_ms\":{max_wait:.1},\"max_commit_ms\":{max_commit:.1},\"avg_commit_ms\":{:.1},\"commits_over_100ms\":{slow},\"records\":{seq}}}",
        BUSY_CALLS.load(Ordering::Relaxed),
        if commits > 0 { sum_commit / commits as f64 } else { 0.0 }
    );
}

fn ticker(args: &[String]) {
    let db: String = arg(args, "--db", String::new());
    let start: i64 = arg(args, "--start", now_ms());
    let minutes: i64 = arg(args, "--minutes", 60);
    let c = open(&db, "tick");
    let end = start + minutes * 60_000;
    let (mut ticks, mut busy_ticks, mut max_ms, mut sum_ms, mut frames) = (0u64, 0u64, 0f64, 0f64, 0i64);
    let mut k = 1i64;
    loop {
        let due = start + k * 60_000;
        if due > end + 5_000 {
            break;
        }
        let now = now_ms();
        if due > now {
            std::thread::sleep(Duration::from_millis((due - now) as u64));
        }
        k += 1;
        let t0 = Instant::now();
        let r: rusqlite::Result<(i64, i64, i64)> =
            c.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        ticks += 1;
        sum_ms += ms;
        max_ms = max_ms.max(ms);
        match r {
            Ok((b, _log, ckpt)) => {
                busy_ticks += b as u64;
                frames += ckpt.max(0);
            }
            Err(e) => eprintln!("ticker: {e}"),
        }
    }
    println!(
        "{{\"role\":\"ticker\",\"ticks\":{ticks},\"busy\":{busy_ticks},\"frames_checkpointed\":{frames},\"max_ms\":{max_ms:.1},\"avg_ms\":{:.1},\"busy_calls\":{}}}",
        if ticks > 0 { sum_ms / ticks as f64 } else { 0.0 },
        BUSY_CALLS.load(Ordering::Relaxed)
    );
}

fn run(args: &[String]) {
    let dir: String = arg(args, "--dir", "/tmp/s0".to_string());
    let mode: String = arg(args, "--mode", "tick".to_string());
    let page_size: u32 = arg(args, "--page-size", schema::PAGE_SIZE);
    let writers: usize = arg(args, "--writers", 4);
    let minutes: i64 = arg(args, "--minutes", 60);
    let interval: i64 = arg(args, "--interval", 60);
    let samples: usize = arg(args, "--samples", 4);
    let values: usize = arg(args, "--values", 12);
    let history_every: u64 = arg(args, "--history-every", 15);
    let disk: String = arg(args, "--disk", "mmcblk1".to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let db = format!("{dir}/experiment.sqlite");
    create(&db, page_size, writers, values);
    // Let the creation's writeback settle before the baseline counter.
    std::thread::sleep(Duration::from_secs(40));
    let exe = std::env::current_exe().unwrap();
    let start = now_ms() + 2_000;
    let s = |v: &dyn ToString| v.to_string();
    let mut children: Vec<Child> = Vec::new();
    for d in 1..=writers {
        let phase = (d as i64 * 2 - 1) * interval * 1000 / (2 * writers as i64);
        children.push(
            Command::new(&exe)
                .args(["writer", "--db", &db, "--mode", &mode])
                .args(["--dev", &s(&d), "--start", &s(&start), "--phase-ms", &s(&phase)])
                .args(["--interval", &s(&interval), "--minutes", &s(&minutes)])
                .args(["--samples", &s(&samples), "--values", &s(&values), "--history-every", &s(&history_every)])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    if mode == "tick" && writers > 0 {
        children.push(
            Command::new(&exe)
                .args(["ticker", "--db", &db, "--start", &s(&start), "--minutes", &s(&minutes)])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    println!(
        "{{\"config\":{{\"mode\":\"{mode}\",\"page_size\":{page_size},\"writers\":{writers},\"minutes\":{minutes},\"interval_s\":{interval},\"samples\":{samples},\"values\":{values},\"history_every\":{history_every}}}}}"
    );
    let (ios0, sec0) = disk_counters(&disk);
    let t_start = now_ms();
    let end = start + minutes * 60_000 + 10_000;
    let mut m = 0;
    while now_ms() < end {
        std::thread::sleep(Duration::from_secs(60).min(Duration::from_millis((end - now_ms()).max(0) as u64)));
        m += 1;
        let (ios, sec) = disk_counters(&disk);
        let wal = std::fs::metadata(format!("{db}-wal")).map(|m| m.len()).unwrap_or(0);
        let dbs = std::fs::metadata(&db).map(|m| m.len()).unwrap_or(0);
        println!(
            "{{\"minute\":{m},\"write_ios\":{},\"write_mb\":{:.3},\"wal_bytes\":{wal},\"db_bytes\":{dbs},\"procs\":{:?}}}",
            ios - ios0,
            (sec - sec0) as f64 * 512.0 / 1e6,
            foreign_procs()
        );
    }
    let (ios, sec) = disk_counters(&disk);
    let elapsed_h = (now_ms() - t_start) as f64 / 3.6e6;
    for c in children {
        let out = c.stdout.unwrap();
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            println!("{line}");
        }
    }
    let mb = (sec - sec0) as f64 * 512.0 / 1e6;
    let integrity: String = Connection::open(&db)
        .and_then(|c| c.query_row("PRAGMA integrity_check", [], |r| r.get(0)))
        .unwrap_or_else(|e| e.to_string());
    println!(
        "{{\"total\":true,\"hours\":{elapsed_h:.3},\"write_ios\":{},\"write_mb\":{mb:.2},\"mb_per_day\":{:.1},\"mb_per_day_per_writer\":{:.1},\"integrity\":\"{integrity}\"}}",
        ios - ios0,
        mb / elapsed_h * 24.0,
        if writers > 0 { mb / elapsed_h * 24.0 / writers as f64 } else { 0.0 }
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("run") => run(&args),
        Some("writer") => writer(&args),
        Some("ticker") => ticker(&args),
        Some("pages") => pages::run(&args),
        _ => eprintln!("usage: sqlite_bench run|writer|ticker|pages …"),
    }
}
