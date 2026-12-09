//! Read-only access ([`DbReader`]) and the queries shared with the writers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chibio_api::data::Record;
use chibio_api::ids::DeviceId;
use chibio_api::vars::Value;
use chibio_clock::EpochMs;
use rusqlite::{Connection, OptionalExtension, params};

use super::convert::{RECORD_COLUMNS, RecordRow, VType, value_from};
use super::reactor::{RunConfig, load_run_config};
use super::supervisor::{DeviceInfo, ExperimentMeta, read_devices, read_experiment};
use super::{Result, open_ro};

/// A segment of a device's stream with its clock correction state
/// (STATE.md §4, §6.3).
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentInfo {
    pub segment: u32,
    /// The segment's records were written with an unconfirmed clock.
    pub tentative: bool,
    /// Correction from its `clock_confirmed` record.
    pub gap_s: Option<f64>,
    pub true_resume_wall: Option<EpochMs>,
    /// Marked `clock_unresolved`.
    pub unresolved: bool,
}

/// `dev` of a device, if it has a row.
pub(crate) fn dev_of(conn: &Connection, device: &DeviceId) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT dev FROM devices WHERE device_id = ?1", [device.as_str()], |r| r.get(0))
        .optional()?)
}

pub(crate) fn last_seq(conn: &Connection, dev: i64) -> Result<u64> {
    let s: Option<i64> = conn.query_row("SELECT max(seq) FROM records WHERE dev = ?1", [dev], |r| r.get(0))?;
    Ok(s.unwrap_or(0) as u64)
}

/// Records of `dev` with `seq > after`, in `seq` order, at most `limit`.
pub(crate) fn read_records(conn: &Connection, dev: i64, after: u64, limit: Option<usize>) -> Result<Vec<Record>> {
    let limit = limit.map(|l| l as i64).unwrap_or(-1);
    let mut st = conn.prepare_cached(&format!(
        "SELECT {RECORD_COLUMNS} FROM records WHERE dev = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3"
    ))?;
    let rows: Vec<RecordRow> = st.query_map(params![dev, after as i64, limit], RecordRow::from_row)?.collect::<std::result::Result<_, _>>()?;
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Ok(Vec::new());
    };
    let mut values = sample_values(conn, dev, first.seq, last.seq)?;
    rows.into_iter()
        .map(|r| {
            let v = values.remove(&r.seq);
            r.into_record(v)
        })
        .collect()
}

/// Sample values of `dev` for `seq` in `[from, to]`, by `seq`.
fn sample_values(conn: &Connection, dev: i64, from: i64, to: i64) -> Result<BTreeMap<i64, BTreeMap<String, Value>>> {
    let mut st = conn.prepare_cached(
        "SELECT sv.seq, v.name, v.type, sv.value FROM sample_values sv JOIN variables v ON v.var = sv.var
         WHERE sv.dev = ?1 AND sv.seq BETWEEN ?2 AND ?3",
    )?;
    let mut out: BTreeMap<i64, BTreeMap<String, Value>> = BTreeMap::new();
    let mut rows = st.query(params![dev, from, to])?;
    while let Some(r) = rows.next()? {
        let seq: i64 = r.get(0)?;
        let name: String = r.get(1)?;
        let t: String = r.get(2)?;
        let v = value_from(VType::parse(&t)?, r.get_ref(3)?)?;
        out.entry(seq).or_default().insert(name, v);
    }
    Ok(out)
}

pub(crate) fn read_segments(conn: &Connection, dev: i64) -> Result<Vec<SegmentInfo>> {
    let mut st = conn.prepare_cached(
        "SELECT segment, tentative, gap_s, true_resume_wall, unresolved FROM segments WHERE dev = ?1 ORDER BY segment",
    )?;
    let v = st
        .query_map([dev], |r| {
            Ok(SegmentInfo {
                segment: r.get::<_, i64>(0)? as u32,
                tentative: r.get(1)?,
                gap_s: r.get(2)?,
                true_resume_wall: r.get::<_, Option<i64>>(3)?.map(EpochMs),
                unresolved: r.get(4)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(v)
}

/// Newest `last_commit_wall` over all checkpoints (clock-trust check).
pub(crate) fn newest_commit_wall(conn: &Connection) -> Result<Option<EpochMs>> {
    let v: Option<i64> =
        conn.query_row("SELECT max(json_extract(run, '$.last_commit_wall')) FROM checkpoints", [], |r| r.get(0))?;
    Ok(v.map(EpochMs))
}

/// A read-only connection to an experiment database. Safe to use while
/// writers run, from any process; each call sees a committed snapshot.
pub struct DbReader {
    conn: Connection,
    path: PathBuf,
    version: i32,
}

impl DbReader {
    pub fn open(path: &Path) -> Result<DbReader> {
        let (conn, version) = open_ro(path)?;
        Ok(DbReader { conn, path: path.to_path_buf(), version })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn experiment(&self) -> Result<ExperimentMeta> {
        read_experiment(&self.conn, self.version)
    }

    pub fn devices(&self) -> Result<Vec<DeviceInfo>> {
        read_devices(&self.conn)
    }

    /// Records of `device` with `seq > after`, at most `limit`. Empty for an
    /// unknown device.
    pub fn records(&self, device: &DeviceId, after: u64, limit: Option<usize>) -> Result<Vec<Record>> {
        match dev_of(&self.conn, device)? {
            Some(dev) => read_records(&self.conn, dev, after, limit),
            None => Ok(Vec::new()),
        }
    }

    /// The newest `n` records of `device`, in `seq` order.
    pub fn tail(&self, device: &DeviceId, n: usize) -> Result<Vec<Record>> {
        match dev_of(&self.conn, device)? {
            Some(dev) => {
                let last = last_seq(&self.conn, dev)?;
                read_records(&self.conn, dev, last.saturating_sub(n as u64), None)
            }
            None => Ok(Vec::new()),
        }
    }

    pub fn last_seq(&self, device: &DeviceId) -> Result<u64> {
        match dev_of(&self.conn, device)? {
            Some(dev) => last_seq(&self.conn, dev),
            None => Ok(0),
        }
    }

    pub fn segments(&self, device: &DeviceId) -> Result<Vec<SegmentInfo>> {
        match dev_of(&self.conn, device)? {
            Some(dev) => read_segments(&self.conn, dev),
            None => Ok(Vec::new()),
        }
    }

    pub fn run_config(&self, device: &DeviceId) -> Result<Option<RunConfig>> {
        match dev_of(&self.conn, device)? {
            Some(dev) => load_run_config(&self.conn, dev),
            None => Ok(None),
        }
    }

    /// Newest `last_commit_wall` over every device's checkpoints.
    pub fn newest_commit_wall(&self) -> Result<Option<EpochMs>> {
        newest_commit_wall(&self.conn)
    }

    /// The connection, for ad-hoc queries (export, tests).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}
