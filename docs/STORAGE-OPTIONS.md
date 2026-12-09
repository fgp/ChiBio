# Persistence options: embedded database vs. file log (2026-12-09)

Question: should the hand-rolled persistence (per-minute checkpoint
directories + rewritten JSON record packets, docs/STATE.md) be replaced by an
embedded database with a WAL? Background: VALIDATION.md §2 measured ≈ 0.7
GB/day of flash writes per reactor for ≈ 2.6 MB/day of records; REVIEW.md §5
attributes most of it to ≈ 12 fsyncs per minute (journal and metadata).

Research by a subagent; **benchmarks were run on the development host (ext4
on NVMe), not on the device's eMMC**, and none of the candidates was run on
the device. Re-measure with `tools/validation/stats.py` before relying on the
absolute numbers.

## Measured write volume per commit
Workload per commit: 1 record (400 B) + 1 checkpoint blob (4 KB), 600 commits;
bytes from the block-device counters (journal and metadata included), fsyncs
from `strace -c`. MB/day = KB/commit × 1440.

| Option | fsync/commit | KB/commit | MB/day/reactor |
|---|---|---|---|
| Current stack (on device, VALIDATION.md) | ≈ 12 (+8 creates, 9 unlinks) | ≈ 486 | ≈ 700 |
| JSONL append + single checkpoint file (tmp, fdatasync, rename; no dir fsync) — REVIEW.md step A | 2 | 87 | 125 |
| same, with dir fsync | 3 | 102 | 146 |
| SQLite WAL, `synchronous=NORMAL` | ≈ 0 (WAL checkpoints only) | ≈ 22 (likely 25–40 at 1/min) | ≈ 32–60 |
| SQLite WAL, `synchronous=FULL` | 1 | 42–44 | ≈ 62 |
| SQLite WAL, FULL, `page_size=1024` | 1 | 29 | 42 |
| SQLite rollback journal (DELETE/TRUNCATE), FULL | 4–5 | 120 | 172 |
| redb 2.6.4 | 1 | 37 | 53 |
| fjall 2.11.2 | 1 | 30 | 43 |
| sled 1.0 alpha | 3 | 37 | 54 |
| **one append-only log, records + checkpoint in one frame, 1 fdatasync** | 1 | 33 | 48 |
| same log, preallocated/zero-filled, pwrite + fdatasync | 1 | ≈ 8.7 steady state | ≈ 13–22 |

The floor for an append that changes the file size is ≈ 28 KB per fdatasync
(ext4 journal). The idle system already writes ≈ 0.16 GB/day.

## Cross-compilation (armv7 musl, `cargo zigbuild`, opt-level s, LTO, strip)
| Candidate | Result | Binary size (empty baseline 321 KB) |
|---|---|---|
| rusqlite 0.40.2, bundled SQLite 3.53.2 | builds | 1.51 MB (+1.19 MB) |
| redb 2.6.4 | builds | 690 KB (+370 KB) |
| fjall 2.11.2 | builds | 712 KB (+390 KB) |
| sled 1.0.0-alpha.124 | **fails** (assumes 64-bit `usize`) | — |

MSRV 1.85: the newest releases need 1.88–1.90 (rusqlite 0.43, redb 5,
fjall 3); the versions above pass `cargo +1.85.0 check` and would have to be
pinned.

## Assessment
* **SQLite** (WAL, FULL): most mature and robust; inspectable with standard
  tools (`sqlite3 … .mode csv`); ≈ 30–60 MB/day; +1.2 MB binary. The
  crash-injection tests of `storage/io.rs` cannot inject faults into SQLite.
* **redb / fjall**: no better on writes than a file log, opaque formats
  (custom tooling needed); fjall adds a background compaction thread (bad on
  one core). Not recommended. **sled**: unmaintained, does not build on armv7.
* **File log**: one CRC-framed append-only log per reactor; one fdatasync per
  60 s flush; checkpoint in the same frame as the records; rotate at ≈ 1 MB,
  each segment starting with the latest checkpoint (old segments deletable,
  previous segment = fallback); torn tail dropped on CRC mismatch; history
  rebuilt from records. Replaces checkpoint.rs + packets.rs (≈ 1k lines) with
  ≈ 250–350 lines; keeps the fault-injection IO layer and JSONL inspectability
  (`jq`). Crash safety of this design is not yet tested.

**Recommendation of the research:** no database; implement the file log
(≈ 22–50 MB/day/reactor expected). Choose SQLite instead if ad-hoc queries
and standard tooling matter more than simplicity. The decision is open.
