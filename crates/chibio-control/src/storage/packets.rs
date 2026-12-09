//! The record stream: `RecordWriter`, `RecordReader`, recovery
//! (docs/STATE.md §6, §7; REFACTORING.md §5.4.11).
//!
//! Records of one device in one experiment go to `data/packet-NNNNNN[.vNNNNNN].json`.
//! The newest packet is rewritten as a new *version* at every flush (old
//! records plus the new ones, via `.tmp`, `fsync`, `rename`, `fsync` dir) and
//! the two newest versions are kept; when the next flush would exceed the
//! packet limit, a new packet is started and the old one is finalised by
//! renaming its newest version to `packet-NNNNNN.json`. At every instant a
//! complete synced copy of every flushed record exists.
//!
//! # Writer
//! [`RecordWriter::push`] buffers a record (assigning its `seq`);
//! [`RecordWriter::flush`] writes the buffer. The owner calls `flush` on
//! lifecycle changes, before every checkpoint and at shutdown, and
//! [`RecordWriter::tick`] regularly (it flushes when the interval has passed).
//!
//! # Reader and recovery
//! [`RecordReader`] never modifies anything, so it can run while the writer
//! works (exporter, history replay). [`RecordWriter::open`] does the repair
//! (STATE.md 7.3): deletes `*.tmp`, finishes an interrupted finalisation,
//! removes stale versions, and reports a fallback to an older version of the
//! newest packet as a [`DataFallback`] for the coordinator's `data_fallback`
//! event. Unparseable finalised packets are reported as [`PacketProblem`]s and
//! never deleted.
//!
//! Records are validated on `push`: non-finite floats would be written as JSON
//! `null` and make the whole packet unreadable, so they are rejected.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chibio_api::data::{Packet, Record, RecordBody, SCHEMA_VERSION, packet_file_name, parse_packet_file_name};
use chibio_api::ids::{DeviceId, Slot};
use chibio_api::vars::Value;
use chibio_clock::{Clock, EpochMs, MonoTime};

use super::io::list_names;
use super::{Io, Result, StorageConfig, StorageError};

/// Header and separator slack added to the size estimate of a rewrite.
const SIZE_SLACK: usize = 16;

/// A record before it has a `seq`.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordDraft {
    pub body: RecordBody,
    pub source: String,
    pub slot: Option<Slot>,
    pub t_wall: EpochMs,
    pub t_exp: f64,
    pub t_tentative: bool,
    pub segment: u32,
}

/// The newest version of the newest packet was unreadable and the previous one
/// was used; becomes the `data_fallback` event.
#[derive(Clone, Debug, PartialEq)]
pub struct DataFallback {
    pub packet: u64,
    pub bad_version: u64,
    pub used_version: u64,
    /// `last_seq` of the version used: records after it are lost.
    pub lost_after_seq: u64,
}

/// A packet file that could not be used, or an inconsistency between packets.
#[derive(Clone, Debug, PartialEq)]
pub struct PacketProblem {
    pub file: String,
    pub error: String,
}

/// Result of [`RecordReader::read_all`].
#[derive(Clone, Debug, Default)]
pub struct ReadResult {
    /// All usable records in `seq` order.
    pub records: Vec<Record>,
    pub problems: Vec<PacketProblem>,
    pub fallbacks: Vec<DataFallback>,
}

/// What [`RecordWriter::open`] found.
#[derive(Clone, Debug, Default)]
pub struct OpenReport {
    /// Highest `seq` found in packets (0 if none).
    pub last_seq_in_packets: u64,
    pub fallbacks: Vec<DataFallback>,
    pub problems: Vec<PacketProblem>,
}

// ---------------------------------------------------------------------------
// Scanning (shared by reader and writer)
// ---------------------------------------------------------------------------

struct ScannedPacket {
    number: u64,
    packet: Packet,
    /// Size in bytes of the file read.
    bytes: usize,
    /// The chosen file is the final `packet-N.json`.
    finalised: bool,
}

#[derive(Default)]
struct Scan {
    packets: Vec<ScannedPacket>,
    problems: Vec<PacketProblem>,
    fallbacks: Vec<DataFallback>,
    /// Highest packet number of any file seen (usable or not).
    max_number_seen: u64,
}

fn check_packet(
    p: &Packet,
    number: u64,
    version: Option<u64>,
    experiment: &str,
    device: &DeviceId,
) -> std::result::Result<(), String> {
    if p.schema != SCHEMA_VERSION {
        return Err(format!("unsupported schema {}", p.schema));
    }
    if p.packet != number {
        return Err(format!("packet number {} in file for {number}", p.packet));
    }
    if let Some(v) = version
        && p.version != v
    {
        return Err(format!("version {} in file for {v}", p.version));
    }
    if &p.device_id != device || p.experiment != experiment {
        return Err("device id or experiment mismatch".into());
    }
    let (Some(first), Some(last)) = (p.records.first(), p.records.last()) else {
        return Err("empty packet".into());
    };
    if p.first_seq != first.seq || p.last_seq != last.seq {
        return Err("first_seq/last_seq do not match the records".into());
    }
    if p.records.windows(2).any(|w| w[1].seq != w[0].seq + 1) {
        return Err("records are not contiguous".into());
    }
    Ok(())
}

fn scan_dir(dir: &Path, experiment: &str, device: &DeviceId) -> Scan {
    for _attempt in 0..5 {
        let (scan, raced) = scan_once(dir, experiment, device);
        if !raced {
            return scan;
        }
    }
    scan_once(dir, experiment, device).0
}

/// Returns the scan and whether a file vanished while reading (the writer
/// deleted or renamed it: scan again).
fn scan_once(dir: &Path, experiment: &str, device: &DeviceId) -> (Scan, bool) {
    // packet number -> (has final, versions)
    let mut groups: BTreeMap<u64, (bool, Vec<u64>)> = BTreeMap::new();
    for name in list_names(dir) {
        if let Some((n, v)) = parse_packet_file_name(&name) {
            let g = groups.entry(n).or_default();
            match v {
                None => g.0 = true,
                Some(v) => g.1.push(v),
            }
        }
    }
    let mut scan = Scan { max_number_seen: groups.keys().next_back().copied().unwrap_or(0), ..Default::default() };
    let mut raced = false;
    for (number, (has_final, mut versions)) in groups {
        versions.sort_unstable_by(|a, b| b.cmp(a));
        let mut candidates: Vec<Option<u64>> = Vec::new();
        if has_final {
            candidates.push(None);
        }
        candidates.extend(versions.iter().map(|v| Some(*v)));
        let mut failed: Vec<(Option<u64>, String)> = Vec::new();
        let mut chosen = None;
        for c in candidates {
            let file = packet_file_name(number, c);
            let bytes = match std::fs::read(dir.join(&file)) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    raced = true;
                    continue;
                }
                Err(e) => {
                    failed.push((c, e.to_string()));
                    continue;
                }
            };
            let res = serde_json::from_slice::<Packet>(&bytes)
                .map_err(|e| e.to_string())
                .and_then(|p| check_packet(&p, number, c, experiment, device).map(|()| p));
            match res {
                Ok(packet) => {
                    chosen = Some((c, packet, bytes.len()));
                    break;
                }
                Err(e) => failed.push((c, e)),
            }
        }
        for (c, e) in &failed {
            scan.problems.push(PacketProblem { file: packet_file_name(number, *c), error: e.clone() });
        }
        if let Some((c, packet, bytes)) = chosen {
            // Fell back from a newer, unreadable version.
            if c.is_some()
                && let Some((Some(bad), _)) = failed.iter().find(|(f, _)| f.is_some_and(|v| v > c.unwrap()))
            {
                scan.fallbacks.push(DataFallback {
                    packet: number,
                    bad_version: *bad,
                    used_version: c.unwrap(),
                    lost_after_seq: packet.last_seq,
                });
            }
            scan.packets.push(ScannedPacket { number, packet, bytes, finalised: c.is_none() });
        }
    }
    // Informational: gaps between packets.
    for w in scan.packets.windows(2) {
        if w[1].packet.first_seq != w[0].packet.last_seq + 1 {
            let file = packet_file_name(w[1].number, None);
            let error = format!("seq {} follows {}", w[1].packet.first_seq, w[0].packet.last_seq);
            scan.problems.push(PacketProblem { file, error });
        }
    }
    (scan, raced)
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

/// Read-only access to the records of one device in one experiment.
#[derive(Clone, Debug)]
pub struct RecordReader {
    data_dir: PathBuf,
    experiment: String,
    device_id: DeviceId,
}

impl RecordReader {
    /// `data_dir` is `<device>/data` (`Layout::data_dir`).
    pub fn new(data_dir: PathBuf, experiment: impl Into<String>, device_id: DeviceId) -> Self {
        RecordReader { data_dir, experiment: experiment.into(), device_id }
    }

    /// All usable records, oldest first, plus what went wrong. A missing
    /// directory is an empty result. Never modifies the directory.
    pub fn read_all(&self) -> ReadResult {
        let scan = scan_dir(&self.data_dir, &self.experiment, &self.device_id);
        let mut records = Vec::new();
        for p in scan.packets {
            records.extend(p.packet.records);
        }
        ReadResult { records, problems: scan.problems, fallbacks: scan.fallbacks }
    }

    /// Records with `seq > after_seq`.
    pub fn read_after(&self, after_seq: u64) -> ReadResult {
        let mut r = self.read_all();
        r.records.retain(|rec| rec.seq > after_seq);
        r
    }
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

struct Newest {
    packet: u64,
    version: u64,
    /// Size of the file of this version.
    bytes: usize,
    first_seq: u64,
    records: Vec<Record>,
}

/// Buffers and writes the records of one reactor run.
pub struct RecordWriter {
    io: Io,
    data_dir: PathBuf,
    experiment: String,
    device_id: DeviceId,
    config: StorageConfig,
    clock: Arc<dyn Clock>,
    buffer: Vec<Record>,
    buffer_bytes: usize,
    newest: Option<Newest>,
    next_packet: u64,
    next_seq: u64,
    last_flushed_seq: u64,
    last_flush: MonoTime,
}

impl RecordWriter {
    /// Opens (and repairs) the packet directory. `min_last_seq` is the
    /// checkpoint's `last_flushed_seq` (0 for a fresh run): the next `seq` is
    /// `max(last seq in packets, min_last_seq) + 1`.
    pub fn open(
        io: Io,
        data_dir: PathBuf,
        experiment: impl Into<String>,
        device_id: DeviceId,
        config: StorageConfig,
        clock: Arc<dyn Clock>,
        min_last_seq: u64,
    ) -> Result<(RecordWriter, OpenReport)> {
        let experiment = experiment.into();
        io.create_dir_all(&data_dir)?;
        for n in list_names(&data_dir) {
            if n.ends_with(".tmp") {
                io.remove_file(&data_dir.join(&n))?;
            }
        }
        let scan = scan_dir(&data_dir, &experiment, &device_id);
        let newest_number = scan.packets.last().map(|p| p.number).filter(|n| *n == scan.max_number_seen);

        // Repair: finalise or clean up every usable packet except the newest.
        let mut newest: Option<Newest> = None;
        let mut last_found = 0;
        let mut changed = false;
        for p in scan.packets {
            last_found = last_found.max(p.packet.last_seq);
            let is_newest = Some(p.number) == newest_number && !p.finalised;
            let versions = versions_of(&data_dir, p.number);
            if is_newest {
                let used = p.packet.version;
                for v in versions.iter().filter(|v| **v > used) {
                    io.remove_file(&data_dir.join(packet_file_name(p.number, Some(*v))))?;
                    changed = true;
                }
                newest = Some(Newest {
                    packet: p.number,
                    version: used,
                    bytes: p.bytes,
                    first_seq: p.packet.first_seq,
                    records: p.packet.records,
                });
            } else if p.finalised {
                for v in &versions {
                    io.remove_file(&data_dir.join(packet_file_name(p.number, Some(*v))))?;
                    changed = true;
                }
            } else if data_dir.join(packet_file_name(p.number, None)).exists() {
                // The final file exists but is unreadable: keep the version
                // we fell back to as it is; the damage is in the report.
            } else {
                // Interrupted finalisation: the newest usable version becomes the final file.
                finalise(&io, &data_dir, p.number, p.packet.version)?;
                changed = true;
            }
        }
        if changed {
            io.sync(&data_dir)?;
        }
        let report = OpenReport { last_seq_in_packets: last_found, fallbacks: scan.fallbacks, problems: scan.problems };
        let next_packet = match &newest {
            Some(n) => n.packet + 1,
            None => scan.max_number_seen + 1,
        };
        let last_flushed_seq = last_found.max(min_last_seq);
        let now = clock.now();
        let w = RecordWriter {
            io,
            data_dir,
            experiment,
            device_id,
            config,
            clock,
            buffer: Vec::new(),
            buffer_bytes: 0,
            newest,
            next_packet,
            next_seq: last_flushed_seq + 1,
            last_flushed_seq,
            last_flush: now,
        };
        Ok((w, report))
    }

    /// Highest `seq` written to disk.
    pub fn last_flushed_seq(&self) -> u64 {
        self.last_flushed_seq
    }

    /// The `seq` the next pushed record gets.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Number of buffered (not yet flushed) records.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// Buffers a record and returns its `seq`.
    pub fn push(&mut self, d: RecordDraft) -> Result<u64> {
        if !d.t_exp.is_finite() {
            return Err(StorageError::Invalid("t_exp is not finite".into()));
        }
        if let RecordBody::Sample { values } = &d.body
            && let Some((k, _)) = values.iter().find(|(_, v)| matches!(v, Value::Float(f) if !f.is_finite()))
        {
            return Err(StorageError::Invalid(format!("non-finite value for {k}")));
        }
        if let RecordBody::ClockConfirmed { gap_s, .. } = &d.body
            && !gap_s.is_finite()
        {
            return Err(StorageError::Invalid("gap_s is not finite".into()));
        }
        let seq = self.next_seq;
        let rec = Record {
            seq,
            body: d.body,
            source: d.source,
            slot: d.slot,
            t_wall: d.t_wall,
            t_exp: d.t_exp,
            t_tentative: d.t_tentative,
            segment: d.segment,
        };
        self.buffer_bytes += json_len(&rec)? + 1;
        self.buffer.push(rec);
        self.next_seq += 1;
        Ok(seq)
    }

    /// Whether the flush interval has passed and there is something to write.
    pub fn flush_due(&self) -> bool {
        !self.buffer.is_empty()
            && self.clock.now().saturating_duration_since(self.last_flush) >= self.config.flush_interval()
    }

    /// When the next periodic flush is due (`None`: nothing buffered).
    pub fn next_flush_deadline(&self) -> Option<MonoTime> {
        (!self.buffer.is_empty()).then(|| self.last_flush.saturating_add(self.config.flush_interval()))
    }

    /// Flushes if [`flush_due`](Self::flush_due).
    pub fn tick(&mut self) -> Result<()> {
        if self.flush_due() { self.flush().map(|_| ()) } else { Ok(()) }
    }

    /// Writes the buffer (STATE.md 7.2); returns `last_flushed_seq`. A no-op
    /// if nothing is buffered. On error the buffer is kept and the next call
    /// retries; the disk stays consistent.
    pub fn flush(&mut self) -> Result<u64> {
        if self.buffer.is_empty() {
            return Ok(self.last_flushed_seq);
        }
        let last_seq = self.buffer.last().unwrap().seq;
        let first_seq = self.buffer[0].seq;
        let fits = self.newest.as_ref().is_some_and(|n| {
            // A packet must stay contiguous: after a fallback to an older
            // version, `seq` continues from the checkpoint, so the newest
            // packet may end before the buffer starts (REVIEW.md B9).
            let contiguous = n.records.last().map_or(n.first_seq, |r| r.seq + 1) == first_seq;
            contiguous && n.bytes + self.buffer_bytes + SIZE_SLACK <= self.config.packet_limit_bytes
        });
        if fits {
            self.rewrite_newest(last_seq)?;
        } else {
            self.start_new_packet(last_seq)?;
        }
        self.buffer.clear();
        self.buffer_bytes = 0;
        self.last_flushed_seq = last_seq;
        self.last_flush = self.clock.now();
        Ok(last_seq)
    }

    fn packet_path(&self, packet: u64, version: Option<u64>) -> PathBuf {
        self.data_dir.join(packet_file_name(packet, version))
    }

    /// Step 2: write version `k+1` with all records, then delete versions
    /// older than `k`.
    fn rewrite_newest(&mut self, last_seq: u64) -> Result<()> {
        let n = self.newest.as_ref().expect("checked by caller");
        let mut records = n.records.clone();
        records.extend(self.buffer.iter().cloned());
        let version = n.version + 1;
        let packet = Packet {
            schema: SCHEMA_VERSION,
            experiment: self.experiment.clone(),
            device_id: self.device_id.clone(),
            packet: n.packet,
            version,
            first_seq: n.first_seq,
            last_seq,
            records,
        };
        let number = n.packet;
        let first_seq = n.first_seq;
        let bytes = serde_json::to_vec(&packet).map_err(|source| StorageError::Json { path: self.data_dir.clone(), source })?;
        self.io.write_atomic(&self.packet_path(number, Some(version)), &bytes)?;
        let size = bytes.len();
        self.newest = Some(Newest { packet: number, version, bytes: size, first_seq, records: packet.records });
        // Keep v<k> and v<k+1>.
        for v in versions_of(&self.data_dir, number) {
            if v + 1 < version {
                self.io.remove_file(&self.packet_path(number, Some(v)))?;
            }
        }
        Ok(())
    }

    /// Step 3: write the new packet, then finalise the old one.
    fn start_new_packet(&mut self, last_seq: u64) -> Result<()> {
        let number = self.next_packet;
        let packet = Packet {
            schema: SCHEMA_VERSION,
            experiment: self.experiment.clone(),
            device_id: self.device_id.clone(),
            packet: number,
            version: 1,
            first_seq: self.buffer[0].seq,
            last_seq,
            records: self.buffer.clone(),
        };
        let bytes = serde_json::to_vec(&packet).map_err(|source| StorageError::Json { path: self.data_dir.clone(), source })?;
        self.io.write_atomic(&self.packet_path(number, Some(1)), &bytes)?;
        let old = self.newest.replace(Newest {
            packet: number,
            version: 1,
            bytes: bytes.len(),
            first_seq: packet.first_seq,
            records: packet.records,
        });
        self.next_packet = number + 1;
        if let Some(old) = old {
            finalise(&self.io, &self.data_dir, old.packet, old.version)?;
            self.io.sync(&self.data_dir)?;
        }
        Ok(())
    }
}

fn json_len(r: &Record) -> Result<usize> {
    serde_json::to_vec(r)
        .map(|v| v.len())
        .map_err(|source| StorageError::Json { path: PathBuf::from("<record>"), source })
}

fn versions_of(dir: &Path, packet: u64) -> Vec<u64> {
    let mut v: Vec<u64> = list_names(dir)
        .iter()
        .filter_map(|n| match parse_packet_file_name(n) {
            Some((p, Some(v))) if p == packet => Some(v),
            _ => None,
        })
        .collect();
    v.sort_unstable();
    v
}

/// Makes `packet-n.v<version>.json` the final `packet-n.json` and deletes the
/// other versions. Idempotent (a crash may have done part of it).
fn finalise(io: &Io, dir: &Path, packet: u64, version: u64) -> Result<()> {
    let fin = dir.join(packet_file_name(packet, None));
    let ver = dir.join(packet_file_name(packet, Some(version)));
    if fin.exists() {
        io.remove_file(&ver)?;
    } else {
        io.rename(&ver, &fin)?;
    }
    for v in versions_of(dir, packet) {
        io.remove_file(&dir.join(packet_file_name(packet, Some(v))))?;
    }
    Ok(())
}
