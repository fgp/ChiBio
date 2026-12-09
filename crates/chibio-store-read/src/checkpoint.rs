//! The controller checkpoint as stored (docs/STATE.md §5).
//!
//! Schema 3: one row per device in `checkpoints`, overwritten in place; the
//! `data` column is the zlib (deflate) compression of the JSON of one
//! [`CheckpointData`] object `{"run": …, "vars": …, "script_state": …}`.
//! Schemas 1 and 2: a table with the newest two checkpoints per device and
//! three plain-JSON text columns; [`read_checkpoint`] reads both.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use chibio_api::data::{RunCheckpoint, SCHEMA_VERSION as DATA_SCHEMA, ScriptStateFile, VarsFile};
use chibio_clock::EpochMs;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{DbError, Result};

/// Upper limit of a decompressed checkpoint (protects against a corrupt
/// blob that inflates without end).
pub const MAX_CHECKPOINT_JSON_BYTES: u64 = 64 << 20;

/// What a checkpoint stores (the UI history is not stored: it is rebuilt
/// from the sample records).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointData {
    pub run: RunCheckpoint,
    pub vars: VarsFile,
    /// Committed `state` of each script, keyed by script name.
    pub script_state: BTreeMap<String, ScriptStateFile>,
}

/// A `checkpoints` row, decoded.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCheckpoint {
    pub written_at: EpochMs,
    /// Every record with `seq ≤ last_record_seq` was committed with it.
    pub last_record_seq: u64,
    pub data: CheckpointData,
}

/// The JSON of a checkpoint (what the blob holds, uncompressed).
pub fn checkpoint_json(data: &CheckpointData) -> Result<Vec<u8>> {
    serde_json::to_vec(data).map_err(super::json_err("checkpoint"))
}

/// Compresses the JSON of a checkpoint into the `data` column's blob.
pub fn compress_checkpoint_json(json: &[u8]) -> Result<Vec<u8>> {
    let io = |source| DbError::Io { path: "checkpoint".into(), source };
    let mut enc = ZlibEncoder::new(Vec::with_capacity(json.len() / 4 + 64), Compression::default());
    enc.write_all(json).map_err(io)?;
    enc.finish().map_err(io)
}

/// The blob for the `data` column.
pub fn encode_checkpoint(data: &CheckpointData) -> Result<Vec<u8>> {
    compress_checkpoint_json(&checkpoint_json(data)?)
}

/// Decompresses a blob to the JSON text.
pub fn decompress_checkpoint(blob: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(blob.len() * 4);
    ZlibDecoder::new(blob)
        .take(MAX_CHECKPOINT_JSON_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| DbError::BadCheckpoint(format!("decompression failed: {e}")))?;
    if out.len() as u64 > MAX_CHECKPOINT_JSON_BYTES {
        return Err(DbError::BadCheckpoint("decompressed size over the limit".into()));
    }
    Ok(out)
}

fn check_schemas(data: &CheckpointData) -> Result<()> {
    if data.run.schema != DATA_SCHEMA || data.vars.schema != DATA_SCHEMA {
        return Err(DbError::BadCheckpoint(format!(
            "unsupported schema (run {}, vars {})",
            data.run.schema, data.vars.schema
        )));
    }
    for (name, s) in &data.script_state {
        if s.schema != DATA_SCHEMA || &s.script != name {
            return Err(DbError::BadCheckpoint(format!("script_state {name}: wrong schema or script name")));
        }
    }
    Ok(())
}

/// Decodes the `data` column's blob. A clear [`DbError::BadCheckpoint`] if
/// it does not decompress, parse or validate: a resume needs it.
pub fn decode_checkpoint(blob: &[u8]) -> Result<CheckpointData> {
    let json = decompress_checkpoint(blob)?;
    let data: CheckpointData =
        serde_json::from_slice(&json).map_err(|e| DbError::BadCheckpoint(format!("not a checkpoint: {e}")))?;
    check_schemas(&data)?;
    Ok(data)
}

/// A schema-1/2 checkpoint row: `(seq, written_at, last_record_seq, run, vars, script_state)`.
pub type LegacyRow = (i64, i64, i64, String, String, String);

/// The schema-1/2 rows of a device, newest first.
pub fn legacy_checkpoint_rows(conn: &Connection, dev: i64) -> Result<Vec<LegacyRow>> {
    let mut st = conn.prepare_cached(
        "SELECT seq, written_at, last_record_seq, run, vars, script_state FROM checkpoints
         WHERE dev = ?1 ORDER BY seq DESC",
    )?;
    let rows = st
        .query_map([dev], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Parses the three text columns of a schema-1/2 row.
pub fn parse_legacy_checkpoint(run: &str, vars: &str, ss: &str) -> Result<CheckpointData> {
    let bad = |what: &str, e: serde_json::Error| DbError::BadCheckpoint(format!("{what}: {e}"));
    let data = CheckpointData {
        run: serde_json::from_str(run).map_err(|e| bad("run", e))?,
        vars: serde_json::from_str(vars).map_err(|e| bad("vars", e))?,
        script_state: serde_json::from_str(ss).map_err(|e| bad("script_state", e))?,
    };
    check_schemas(&data)?;
    Ok(data)
}

/// The stored checkpoint of device `dev`; `version` is the database's
/// `user_version`. `None` if the device has none. Schema 3: a row that does
/// not decode is [`DbError::BadCheckpoint`] (there is no older one to fall
/// back to). Schemas 1/2: the newest of the rows that parse, as the old
/// writer's recovery did; [`DbError::BadCheckpoint`] if rows exist but none
/// parses.
pub fn read_checkpoint(conn: &Connection, version: i32, dev: i64) -> Result<Option<StoredCheckpoint>> {
    if version >= 3 {
        let row: Option<(i64, i64, Vec<u8>)> = conn
            .query_row("SELECT written_at, last_record_seq, data FROM checkpoints WHERE dev = ?1", [dev], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        return row
            .map(|(written_at, last, blob)| {
                Ok(StoredCheckpoint {
                    written_at: EpochMs(written_at),
                    last_record_seq: last as u64,
                    data: decode_checkpoint(&blob)?,
                })
            })
            .transpose();
    }
    let rows = legacy_checkpoint_rows(conn, dev)?;
    let mut errors = Vec::new();
    for (seq, written_at, last, run, vars, ss) in &rows {
        match parse_legacy_checkpoint(run, vars, ss) {
            Ok(data) => {
                return Ok(Some(StoredCheckpoint {
                    written_at: EpochMs(*written_at),
                    last_record_seq: *last as u64,
                    data,
                }));
            }
            Err(e) => errors.push(format!("#{seq}: {e}")),
        }
    }
    if errors.is_empty() { Ok(None) } else { Err(DbError::BadCheckpoint(errors.join("; "))) }
}

#[derive(Deserialize)]
struct PeekRun {
    last_commit_wall: i64,
}
#[derive(Deserialize)]
struct Peek {
    run: PeekRun,
}

/// Newest `last_commit_wall` over all checkpoints (clock-trust check).
/// Checkpoints that do not decode are skipped (the clock check is
/// best-effort; a resume reports them).
pub fn newest_commit_wall(conn: &Connection, version: i32) -> Result<Option<EpochMs>> {
    if version < 3 {
        let v: Option<i64> =
            conn.query_row("SELECT max(json_extract(run, '$.last_commit_wall')) FROM checkpoints WHERE json_valid(run)", [], |r| r.get(0))?;
        return Ok(v.map(EpochMs));
    }
    let blobs: Vec<Vec<u8>> = conn
        .prepare_cached("SELECT data FROM checkpoints")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(blobs
        .iter()
        .filter_map(|b| decompress_checkpoint(b).ok())
        .filter_map(|j| serde_json::from_slice::<Peek>(&j).ok())
        .map(|p| p.run.last_commit_wall)
        .max()
        .map(EpochMs))
}
