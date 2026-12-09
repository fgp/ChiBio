# Chi.Bio OS — State and data specification (WP 1.2)

On-disk layout, the checkpoint and packet protocols, the record schema,
resume, clock corrections and the CSV export. The serde types are in
`chibio_api::data` (file formats), `chibio_api::time` and
`chibio_api::vars`. Plan: REFACTORING.md §5.4.5, §5.4.7, §5.4.8, §5.4.11, §5.5.

All files are UTF-8 JSON, pretty-printing optional. Every top-level file has
`"schema": 1` (`data::SCHEMA_VERSION`); readers reject unknown versions.
Wall times are epoch milliseconds (`EpochMs`, JSON integer); experiment
times are seconds (JSON float).

---

## 1. Layout

The data root `<root>` is `/root/chibio` in production (D7). Every binary
takes `--data-dir` (env `CHIBIO_DATA_DIR`); tests and development runs use
`/root/chibio/dev/<branch>/` or a temp dir.

```
<root>/
  state/
    current_experiment.json             # pointer; absent = no current experiment
  experiments/
    2026-12-08T15-30-00_glucose-pulse/  # <created UTC>_<sanitised name>[-n]
      experiment.json
      export/                           # CSV exports (written on request)
      49163623021729157794/             # raw device ID (§3.8)
        reactor.json
        scripts/<name>.rhai             # snapshots, written once at the first start
        state/
          ckpt-000123/                  # previous valid checkpoint
          ckpt-000124/                  # latest checkpoint
            run.json
            vars.json
            history.json
            script_state/<script>.json
            MANIFEST.json               # written last
          ckpt-000125.tmp/              # being written (deleted at start-up)
          ckpt-000119.corrupt/          # failed validation (kept, max 5)
        data/
          packet-000041.json            # finalised
          packet-000042.v000017.json    # newest packet, previous version
          packet-000042.v000018.json    # newest packet, latest version
```

* **Folder names** (`data::experiment_folder_name`): creation time as
  `YYYY-MM-DDTHH-MM-SS` in UTC, `_`, the name reduced by
  `data::sanitise_experiment_name` (runs of characters outside
  `[A-Za-z0-9._-]` → one `-`, trim `-`/`.`, ≤ 64 chars, empty →
  `experiment`). On collision append `-2`, `-3`, …
* Device folders use the raw `DeviceId` only — never readable names. The slot
  is never stored in a state file; only in records.

## 2. Atomic writes

**Single file** (`current_experiment.json`, `experiment.json`,
`reactor.json`, `scripts/*.rhai`, packet versions, CSV exports):
1. write `<name>.tmp` in the same directory, `fsync` it;
2. `rename` to `<name>`;
3. `fsync` the directory.

Leftover `*.tmp` files/directories are deleted by their owner at start-up
(the supervisor for `state/` and `experiment.json`; the reactor process for
its device folder).

Ownership: the **supervisor** writes `state/current_experiment.json`,
`experiment.json` (create, join list, names, `ended`) and `export/`. The
**reactor process** writes everything under its device folder. Nothing is
written by two processes. Joining is reported to the supervisor through the
reactor's status (`joined`), and the supervisor appends the device to
`experiment.json → devices`.

## 3. Experiment files

### 3.1 `state/current_experiment.json` — `CurrentExperimentFile`
```json
{ "schema": 1, "folder": "2026-12-08T15-30-00_glucose-pulse", "set_at": 1796743800000 }
```
Written by `create_experiment`, deleted (then directory `fsync`) by
`end_experiment` step 4. If missing **or unreadable**, the supervisor scans
`experiments/*/experiment.json` for the newest (by `created`) with
`ended == null`, uses it, rewrites the pointer and logs the fallback. No
candidate → no current experiment.

### 3.2 `experiment.json` — `ExperimentFile`
```json
{ "schema": 1, "name": "glucose pulse", "folder": "2026-12-08T15-30-00_glucose-pulse",
  "created": 1796743800000, "created_clock": "user_confirmed",
  "devices": ["49163623021729157794"], "reactor_names": {"49163623021729157794": "R1"},
  "ended": null }
```
`created` is trusted time: `create_experiment` requires `Synced`/
`UserConfirmed`, or a `confirm_time` that it applies first.

### 3.3 `reactor.json` — `ReactorFile`
Written once at the first start of the device in the experiment, together
with `scripts/`: the attached scripts (`name`, `file` = `scripts/<name>.rhai`,
`sha256` lowercase hex, `origin`), `first_start`, `initial_values`. Later
starts in the same experiment reuse the snapshots; library edits are ignored
(D18). If `reactor.json` exists but a snapshot is missing or its hash differs,
the run refuses to start (`Idle {error}`).

## 4. Experiment time and segments

* **`t_exp`** (seconds) is the elapsed time of the reactor run since its
  first start, including stopped periods and downtime when known. In a
  running process it is `t_exp = base_exp + (mono_now − mono_base)`.
* **Segments.** `segment` starts at 0 at the first start. Every later start
  (after stop) or resume (after a process/HAL/device restart) opens segment
  `n + 1`. Segments only matter for clock corrections.
* At a **start or resume** with checkpoint values `elapsed_s` and
  `last_commit_wall`, and the supervisor's trust state:
  * trusted and `wall_now ≥ last_commit_wall`: `gap = wall_now −
    last_commit_wall`, `base_exp = elapsed_s + gap`, segment not tentative;
  * otherwise (Unconfirmed, or wall clock before `last_commit_wall`): `gap =
    0`, `base_exp = elapsed_s`, **segment tentative** (`t_tentative = true`
    on all its records). If the previous segment was still tentative, it
    becomes unresolved (§6.3).
* Within one process, a stop → start needs no gap computation (monotonic
  time continues), but still opens a new segment.
* Timers (§5 of SCRIPTING.md) are kept in `t_exp`, so `ev.dt` includes the
  gap when it is known and assumes 0 when not.

## 5. Checkpoints

### 5.1 Contents of `ckpt-<seq>/`

| File | Type | Content |
|---|---|---|
| `run.json` | `RunCheckpoint` | lifecycle (`running`/`idle`), `elapsed_s` and `last_commit_wall` (taken at the same instant), `last_commit_trusted`, `segment`, `segment_tentative`, `unresolved_segments`, `last_flushed_seq`, script timers (including queued named events: `TimerState.event`, SCRIPTING.md §3.6), script health (`failed` persists), resources owned by `manual` |
| `vars.json` | `VarsFile` | every `persist` variable: desired raw outputs, calibration (`od.*`), exported and option values |
| `history.json` | `HistoryFile` | the UI history (§8) |
| `script_state/<script>.json` | `ScriptStateFile` | the committed `state` map of each script (plain JSON data) |
| `MANIFEST.json` | `CheckpointManifest` | `seq`, `device_id`, `experiment`, `written_at`, `script_hashes`, every other file with `size` and `sha256` |

`seq` increases by 1 per checkpoint, starting at 1, per device folder.

### 5.2 Write protocol (one writer thread per reactor process)
1. Create `ckpt-<seq+1>.tmp/` and `script_state/`; write every file, `fsync`
   each.
2. Write `MANIFEST.json` last; `fsync` it and the `.tmp` directory.
3. `rename` `ckpt-<seq+1>.tmp` → `ckpt-<seq+1>`; `fsync` `state/`.
4. Delete every `ckpt-*` directory older than the two newest **valid** ones
   (valid = written by this process, or validated when loaded). `.corrupt`
   directories never count; keep at most the 5 newest of them.

The snapshot is taken under the store lock and from the scripts' committed
states (never from a handler's working copy), so it is consistent.

### 5.3 When
* **Dirty marking:** any completed handler run, any variable write through
  the API, any lifecycle or ownership change, calibration.
* **Rate limit:** at most one checkpoint per 60 s; a dirty state is written
  as soon as 60 s have passed since the last one.
* **Immediately** (D20), regardless of the limit, with a data flush first:
  run start, run stop, `leave_experiment`, clean shutdown (SIGTERM).
* Not while `Idle` outside an experiment (manual-only reactors write no
  state).

### 5.4 Load (process start, or `join_experiment` of a known run)
1. Delete `*.tmp` under `state/`.
2. Try `ckpt-*` from the highest `seq` down. Valid iff:
   `MANIFEST.json` parses, `schema` supported, `device_id`/`experiment`
   match, every listed file exists with the listed size and SHA-256, every
   JSON file parses into its type, and `script_hashes` match `reactor.json`
   and the files in `scripts/`.
3. Use the first valid one. If any newer one was invalid: rename it to
   `ckpt-<seq>.corrupt` and write a `checkpoint_fallback` event
   (`{bad_seq, used_seq, error}`).
4. No valid checkpoint (but checkpoints exist): do not resume; `Idle
   {error}`; leave the directories untouched.
5. No checkpoint at all and no `reactor.json`: a fresh reactor in this
   experiment.

## 6. Records

### 6.1 Schema — `Record`
```json
{ "seq": 18342, "kind": "sample", "values": {"cycle.od": 0.512, "temp.ir": 37.02},
  "source": "cycle", "slot": "M0", "t_wall": 1765180800123, "t_exp": 86400.12,
  "t_tentative": false, "segment": 3 }
{ "seq": 18343, "kind": "event", "event": "script_failed", "data": {"script": "light", "error": "…"},
  "source": "runtime", "slot": "M0", "t_wall": …, "t_exp": …, "t_tentative": false, "segment": 3 }
{ "seq": 18400, "kind": "clock_confirmed", "gap_s": 5321.4, "true_resume_wall": 1765185000000,
  "source": "user", "slot": "M0", "t_wall": …, "t_exp": …, "t_tentative": false, "segment": 3 }
{ "seq": 18401, "kind": "clock_unresolved", "source": "runtime", "slot": "M0", …, "segment": 2 }
```
* `seq`: per device and experiment, from 1, strictly increasing, no gaps in
  what is written. The next `seq` after a resume is `max(last seq found in
  packets, last_flushed_seq) + 1`.
* `slot`: the current slot when produced (`null` if absent).
* `source`: script name, `runtime`, `manual`, `hal` (HAL-originated events),
  or for `clock_confirmed` the time source (`ntp`/`user`).

### 6.2 When records are produced
* **Samples:** after every completed handler run, one `sample` with
  `source` = the script, containing every `record`-flagged variable
  (exported, raw and sensor). A script's `record(#{k: v})` adds a sample with
  keys `<script>.<k>`. Manual measurements during a run add a `manual`
  sample. No samples while no run is active.
* **Events** (`data::events`):

| `event` | `source` | `data` |
|---|---|---|
| `start` | runtime | `{scripts: {name: sha256}, initial_values}` |
| `stop` | runtime | `{reason: "user" \| "experiment_end" \| "shutdown"}` |
| `resume` | runtime | `{checkpoint_seq, data_seq, gap_s \| null, fallback}` |
| `checkpoint_fallback` | runtime | `{bad_seq, used_seq, error}` |
| `data_fallback` | runtime | `{packet, bad_version, used_version, lost_after_seq}` |
| `script_error` | script | `{handler, error, consecutive}` |
| `script_failed` | runtime | `{script, error}` |
| `state_field_dropped` | runtime | `{script, field}` |
| `ownership_changed` | runtime | `{resource, from, to}` (owner strings) |
| `device_unavailable` | runtime | `{state, reason}` |
| `device_ready` | runtime | `{slot, boot_epoch}` |
| `slot_changed` | runtime | `{from, to}` |
| `outputs_reapplied` | runtime | `{boot_epoch}` |
| `heater_locked` / `heater_unlocked` | hal | the `HeaterLock` / `{}` |
| `variable_set` | manual | `{name, value, old}` (API writes) |
| `od_calibrated` | manual | `{raw, actual_od, od_zero}` |
| `clock_discrepancy` | runtime | `{delta_s}` |
| `script_log` | script | `{level, message}` (warn/error only) |

### 6.3 Clock corrections (§5.5)
* While a segment is tentative, its records carry `t_tentative: true`, with
  `t_wall`/`t_exp` computed on the zero-gap assumption. **Timestamps are never
  rewritten.**
* When the supervisor reports the clock trusted (NTP sync, or
  `confirm_time`), each reactor process with a tentative current segment `s`
  computes `true_resume_wall = trusted_now − (mono_now − mono_at_resume)`,
  `G = true_resume_wall − last_commit_wall_before_resume` (seconds, may be
  negative), shifts `base_exp` by `G`, appends `clock_confirmed {gap_s: G,
  true_resume_wall}` with `segment = s` and `source = ntp|user`, and marks the
  segment non-tentative. Records written afterwards have `t_tentative:
  false`.
* Earlier tentative segments (several restarts before confirmation) get one
  `clock_unresolved` record each (with their `segment`), written when the
  next tentative segment opens.
* **Readers** (exporter, UI history, analysis): for a record with
  `t_tentative: true` in segment `s`, add `gap_s` of the `clock_confirmed`
  record of segment `s` to `t_wall` (× 1000) and `t_exp`; if the segment is
  unresolved (or not yet confirmed), keep the values and flag them.
* If NTP corrects the clock after a user confirmation, the supervisor logs
  a `clock_discrepancy` event via the reactors; no data is rewritten.

## 7. Packets

### 7.1 Format — `Packet`
```json
{ "schema": 1, "experiment": "2026-12-08T15-30-00_glucose-pulse", "device_id": "49163623021729157794",
  "packet": 42, "version": 18, "first_seq": 18001, "last_seq": 18342, "records": [ … ] }
```
Names: `data::packet_file_name` (`packet-%06d.json` final,
`packet-%06d.v%06d.json` versioned). Packets and versions start at 1. A
packet is never written empty. Records in a packet are in `seq` order,
contiguous, and continue the previous packet.

### 7.2 Flush protocol (one writer thread per reactor)
Records are buffered in memory and flushed every `flush_interval` (60 s,
D21), at every lifecycle change (start, stop, resume), before every
checkpoint, and on clean shutdown. With newest packet `n` at version `k`:
1. `size = serialized size of v<k> + serialized size of the new records`.
2. **`size ≤ packet_limit`** (64 KiB = 65 536 bytes, D21): write
   `packet-n.v<k+1>.json` (all old records + new ones) via `.tmp`, `fsync`,
   `rename`, `fsync` dir; then delete `v<k-1>` (so `v<k>` and `v<k+1>`
   remain).
3. **Otherwise:** write `packet-<n+1>.v000001.json` with the new records
   (`.tmp`, `fsync`, `rename`, `fsync` dir); then `rename` `packet-n.v<k>.json`
   → `packet-n.json`, delete `packet-n.v<k-1>.json`, `fsync` dir. A single
   flush larger than the limit still goes into one packet.
4. Update `last_flushed_seq`.

At every instant a complete, synced copy of every flushed record exists.

### 7.3 Recovery / reading
* Delete leftover `*.tmp`.
* Finalised packets (`packet-n.json`): parse; a failure is reported and the
  file skipped — never deleted.
* Newest packet: take the highest version that parses, has `schema` 1, the
  right `device_id`/`experiment`, contiguous `seq` and `first_seq` = previous
  packet's `last_seq + 1`. If it had to fall back from `v<k+1>` to `v<k>`,
  the records only in `v<k+1>` are lost (≤ one flush interval) and a
  `data_fallback` event is written. Delete versions above the one used.
* If both a final `packet-n.json` and `packet-n.v*.json` exist (crash in step
  3), the final one wins; delete the versions.
* Records buffered but not flushed at a crash are lost (≤ one flush
  interval).

### 7.4 Consistency with checkpoints
A checkpoint records `last_flushed_seq`. Records with a higher `seq` found in
packets at resume are kept (they are newer than the controller state); the
`resume` event notes both `checkpoint_seq` and `data_seq`, and the UI history
is replayed from those records.

## 8. UI history (`history.json`, `ReactorControl::history`)
* One `HistoryPoint` per sample record (numeric values only), including
  `t_exp`, `t_wall`, `t_tentative`, `segment`.
* When the history reaches 200 points it is downsampled as in the legacy
  `downsample`: keep the last 10 points as they are and resample the rest
  to `round(len / 2) − 1` points at evenly spaced `t_exp` (nearest point).
* Known clock corrections are applied in place.

## 9. Resume (reactor process start-up)
1. The supervisor passes the current experiment (`join_experiment`), or none.
2. Load the checkpoint (§5.4) and the packet state (§7.3).
3. Wait in `WaitingForReactor` until the HAL reports the device Ready (any
   slot). Never wait for the clock.
4. If the persisted lifecycle is `running`: open a new segment (§4), write a
   `resume` event, re-apply the desired outputs (acquire leases first),
   restore the scripts (docs/SCRIPTING.md §8) and schedule their timers.
   Otherwise go `Idle`.

## 10. CSV export (`ControlService::export_csv`, `chibioctl export`)
* One file per device: `<experiment>/export/<label>.csv`, where `<label>` is
  the readable name sanitised like folder names, or the device ID; written
  atomically. A second run overwrites it.
* Rows: one per `sample` record, in `seq` order, with corrections applied.
* Columns, in order: `reactor` (readable name or device ID), `device_id`,
  `seq`, `time_utc` (ISO 8601 with milliseconds and `Z`), `t_wall_ms`,
  `t_exp_s`, `t_exp_h`, `segment`, `tentative` (`1` if the timestamp is
  still uncorrected, else `0`), `slot`, `source`, then one column per value
  key found in any sample, sorted by name. Missing values are empty cells.
* Rows of unresolved segments are skipped unless `include_unresolved`
  (then `tentative = 1`).
* `,` separator, `.` decimal point, `\n` line ends, RFC 4180 quoting.
* No compatibility with the legacy CSV format (D12).

---

## 11. Notes from the storage implementation (WP 3.2a, `chibio-control::storage`)

Decisions where the text above left room:

* A `current_experiment.json` that names an experiment that is already
  `ended` is the trace of an interrupted `end_experiment` (§3.1): the pointer
  is deleted and there is **no** current experiment (no fallback scan).
* Packet files are compact JSON. A "fits" rewrite keeps a 16-byte slack for
  the header, so only a single oversized flush can exceed `packet_limit`.
* Recovery of packets: an interrupted finalisation (newest packet followed by
  a higher one, no final file) is completed by promoting the newest readable
  version. Readers never modify the directory; only the writer's `open` does.
* Records are rejected before buffering if `t_exp`/`gap_s`/a float value is
  not finite (JSON `null` would make the whole packet unreadable).
* CSV: if two devices of an experiment sanitise to the same file label, the
  later ones get `-<device id>` appended; a device without data gets a
  header-only file; requesting a device outside the experiment is an error.

## 12. Notes from the coordinator (WP 3.2b, `chibio-control::coordinator`)

Decisions where the text above left room (module docs of `coordinator` have
the details):

* **First start needs a trusted clock** (`ClockUnconfirmed` otherwise). The
  zero-gap rule cannot express "t_wall wrong but t_exp right" for a run that
  has no earlier commit, and a user is present (as for `create_experiment`).
  Later starts and resumes never wait for the clock.
* **Order of the first start:** load and validate the scripts, open the
  stream, write the `start` record, start the scripts (initial values are
  validated here), *then* write `reactor.json` + `scripts/`, then flush and
  checkpoint. A start that fails leaves nothing behind (no snapshot, the
  buffered records are discarded), so the configuration can still be fixed.
* **Real gap only if** the clock is trusted, the checkpoint's segment was not
  tentative and `wall ≥ last_commit_wall`. Otherwise zero gap, tentative
  segment anchored at the checkpoint's `last_commit_wall`; while tentative,
  `t_wall = last_commit_wall + (mono − mono_at_resume)` (so `gap_s` corrects
  `t_wall` and `t_exp` alike). A previous tentative segment becomes
  `clock_unresolved` when the next tentative one opens.
* **Stop → start within one process** opens a new segment without a gap
  (monotonic time continues); if the segment was tentative, the new one shares
  its anchor, and the confirmation writes one `clock_confirmed` per segment
  (same `gap_s`).
* **Pause (device Faulted/Absent, HAL down) does not open a segment**; time is
  continuous in the process. `device_unavailable` / `device_ready` mark it.
* **No checkpoint, but `reactor.json` and records** (crash before the first
  checkpoint): the last record is the time base; the run does not resume
  (the lifecycle is unknown) but can be started.
* **Samples** are written after every *successful* handler run (a failed run
  has rolled back its `state`); manual measurements during an active run add
  a `manual` sample (`manual.od`, `manual.od_raw`, `manual.fp_*`,
  `manual.<band>`, `temp.*`).
* **Clean shutdown** writes `stop {reason: "shutdown"}` but keeps
  `lifecycle: running`, and stores the desired outputs and `manual`
  ownership from *before* the scripts stopped, so the resume re-applies them.
* **Idle runs** (joined, not started in this process): calibration and raw
  configuration values (`od.*`, `pump*.period`, …) are restored at join and
  written into the next checkpoint; everything else is carried over from the
  loaded checkpoint.
* The readable name is re-read from `experiment.json` every 30 s.

## 13. Notes from the supervisor (WP 4.2, `chibio-supervisor`)

* **`state/time_confirmation.json`** (supervisor-owned, new):
  `{"boot_id": "<kernel boot ID>", "confirmed_at": <epoch ms>}`, written
  atomically by `confirm_time`. A supervisor restarted within the same boot
  starts `UserConfirmed` again (the system clock it set is still valid); a
  different boot ID is ignored.
* **Start-up order:** leftover `*.tmp` in `state/` and experiment folders are
  deleted, the current experiment is resolved (a missing or corrupt pointer
  is rebuilt by the scan of §3.1) **before** any reactor process starts, so
  the reactors' own `join_current` reads a valid pointer.
* **`devices` in `experiment.json`** is completed from two sources: a
  reactor's `status().joined` (polled every `ping_interval`) and, at start-up,
  `end_experiment` and `export_csv`, every device folder of the current
  experiment that contains a `reactor.json`.
* **`end_experiment`** fails (the experiment stays current) if a reachable
  reactor's `leave_experiment` fails; an unreachable one (process down) is
  skipped. Then: complete `devices`, mark `ended`, delete the pointer.
* **Clock trust** (§5.5 of REFACTORING.md): the "wall clock earlier than the
  newest `last_commit_wall`" check reads the newest checkpoint's `run.json`
  of every device folder (all experiments at start-up, the current one every
  60 s) and only blocks the transition *to* `Synced`; once trusted, the state
  stays trusted for the life of the process. `confirm_time` while trusted
  changes nothing (it returns the status). The `clock_discrepancy` after a
  user confirmation is logged by the supervisor; no `clock_discrepancy`
  record is written into the reactors' data streams (no RPC carries it).
