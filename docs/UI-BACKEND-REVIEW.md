# Review: backend changes for the new web UI

Range: `git diff 0c4c31c..095ca2b -- . ':!crates/chibio-web' ':!web'` (branch
`rust` at 095ca2b). Review only; nothing was changed and the device was not
touched. Host tests of `chibio-control`, `chibio-store-read` and `chibio-api`
pass at 095ca2b (`cargo test`, exit 0).

Read in full: the coordinator (`mod.rs`, `control.rs`, `manual.rs`,
`library.rs`), the script host (`runtime/host.rs`), `runtime/state.rs`,
`storage/history.rs`, `chibio-store-read` (`history.rs`, `checkpoint.rs`),
`od_calibration.rhai`, `chibioctl/src/manual.rs`. Read as diffs: the store,
the adapters, `runtime/engine.rs`, `coordinator/sink.rs`, the RPC server, the
supervisor, `thermostat.rhai`, `cycle.rhai`. Not reviewed: `chibioctl`
(other than `manual.rs`), the RPC client, the tests, the docs.

**Result: 1 serious, 12 minor, 9 simplification candidates.** No lifecycle
race, checkpoint or resume bug that breaks an experiment was found. The
ownership rules (script against script, script against manual session,
session against session) hold in the store, and the HAL interlocks are
unchanged.

---

## Serious

### S1. The dead-man switch of manual control hangs on one thread, and the adapters keep the outputs alive meanwhile

* `crates/chibio-control/src/adapters/mod.rs:422`: a manual owner is always
  healthy (`matches!(owner, Owner::Manual(_)) || ...`), so the adapter thread
  renews its HAL lease, refreshes the heater / UV TTL and repeats pump runs
  for as long as the store names the session as owner.
* `crates/chibio-control/src/coordinator/mod.rs:588`: the only thing that ends
  a session is `expire_manual`, called once per loop of the maintenance
  thread, after `poll_device`, `poll_trust` and `refresh_name` and before
  `housekeeping`.

So the HAL lease and the TTLs are **not** a backstop while the adapter thread
is alive and the maintenance thread is late or gone. docs/SAFETY.md §8 says
they are, and gives "at most the TTL plus the maintenance poll, about 2 s".

Failure scenarios:

1. **Late (bounded).** The supervisor hangs without closing its socket
   (stopped or deadlocked). `poll_trust` calls `time_status` with the default
   RPC deadline of 30 s (`chibio-rpc/src/lib.rs:95`) on every poll. A browser
   that crashed with a manual pump or heater on is released after up to about
   40 s instead of 12 s. A commit waiting for the database write lock
   (`BUSY_TIMEOUT` 5 s, eight reactors share the file) or a slow WAL
   checkpoint delays it in the same way.
2. **Never (not demonstrated).** The maintenance thread has no panic guard
   and the workspace builds with `panic = "unwind"`. If it panics, the process
   keeps serving RPCs and `manual_set` still works, but no session ever
   expires: a manual pump is repeated for ever, a manual heater is held at its
   duty with only the HAL over-temperature cut-off left. I found no panic on
   that thread; the point is that nothing would notice one.

Suggested fix: make the adapters' liveness for a manual owner the session's
own deadline, so the lease stops being renewed at the deadline whatever the
maintenance thread does. `Inner.manual` (id → deadline) already holds what is
needed: share it with `RawAdapters` and replace the `matches!` by "deadline
not passed". The maintenance thread then only does the bookkeeping (release
in the store, `manual_released` record). Also correct SAFETY.md §8, and treat
a dead maintenance thread as fatal for the process (it also flushes records,
writes checkpoints and polls the HAL).

---

## Minor

1. **History can count samples twice around a flush.**
   `chibio-store-read/src/history.rs:251` reads `db_last_seq` first, then the
   chunk queries (`:291`) run in later transactions with no upper `seq` bound.
   Records flushed in between are added from the database and again from the
   memory tail (`storage/history.rs:79`, `seq > db_last`). Fix: add
   `AND seq <= db_last_seq` to the chunk query.
2. **The memory tail is capped at 1000 records, the unflushed backlog is not**
   (`coordinator/sink.rs:258`). With more than 1000 unflushed records (a burst
   within 60 s, or commits that fail for a while) `history` and `records`
   silently miss the older unflushed ones. Only `variable_updates` reports it
   (`truncated`).
3. **`experiment_history` does not validate the folder**
   (`chibio-supervisor/src/supervisor.rs:1450`): `store.db_path(&folder)`
   without `check_folder`, unlike `set_notes` and `read_experiment`. A folder
   such as `../../x` opens `x/experiment.sqlite` read-only.
4. **A deactivation can lose the race against a handler that is just
   finishing** (`runtime/host.rs:1403-1412` against `:1081-1099`). If the
   whole `deactivate_slot`, including `reset_memory`, runs between the
   handler's last `stopped()` check and its `write_many`, export-only writes
   land after the reset: a `persist: false` export (e.g.
   `od_calibration.status = "measuring"`) stays set on an inactive script.
   Runs that also write a raw variable are safe (the write fails on
   ownership). The window is microseconds. Fix: check the stop flag under the
   lock that `reset_memory` takes, or reset after the script thread has ended.
5. **`od_calibration.status = "settled"` and the final `message` are never
   visible** (`scripts/std/od_calibration.rhai:286-287`): the script
   deactivates itself in the same run, and the deactivation resets its
   `persist: false` exports (the test at `runtime/tests/std_scripts.rs:1291`
   expects `idle`). Either drop `settled` from the choices and from
   UI-BACKEND.md B2 / SCRIPTING.md, or keep these two exports across the
   self-deactivation.
6. **The cycle's OD is now the OD of the mean raw reading**
   (`scripts/std/cycle.rhai:485`). Legacy (`app.py:2181-2187`) and the code
   before this range average the four per-reading ODs. The difference is
   second order in the noise, and B2 specifies `measure_od_raw(n)` returning
   the mean, but it is a silent change of a measurement procedure: note it in
   docs/todos.md, or let the native return the `n` readings.
7. **The coordinator knows a script by name**: `od_of`
   (`coordinator/mod.rs:1465`) reads `od_calibration.calibrated` / `.zero` and
   applies the Rust copy of the OD formula for manual OD measurements.
8. **Raw values set by a manual session are checkpointed and restored without
   an owner.** Raw variables are `persist: true`, so `host.snapshot()` and
   the shutdown values (`coordinator/mod.rs:1564`) include e.g.
   `pump1.rate = 1` of a session. After a resume the store shows that value
   with owner `none` (`runtime/host.rs:503`). Not unsafe: the adapters drive
   owned resources only, and the next claim resets the value. But the UI
   shows an output as on that is off.
9. **A failed script keeps its pending timed actions** (`fail`,
   `runtime/host.rs:1123`), while `deactivate_slot` drops them (`:1095`):
   their completions still log a warning for the failed script and publish
   its `done` event to other scripts.
10. **`od_calibration` has no time bound on `state.busy`** (the cycle has
    `MEASURE_MAX_S`). A `handle_sample` run that fails outside its `try`
    leaves `busy = true` and the stirrer at 0 for good, because the
    successful early-return ticks reset the failure counter. No such failure
    is known today.
11. **A database error that persists floods the alerts.** `housekeeping`
    (`coordinator/mod.rs:904-915`) retries the commit at every poll (2 s),
    and `persist` adds "writing data failed" each time (`:1626`); the alert
    list is capped, so other alerts are pushed out.
12. **Stale comments** left by the cleanup: `coordinator/mod.rs:82`
    (`od_calibrated`), `:229-236` and `:318` (first start, stop, configure),
    `storage/db/mod.rs:20` (`SELF_TICK`), `storage/experiment.rs:236`
    ("once a minute"; the tick is every 15 min now).

---

## Simplification candidates

1. `open_existing` reads **every** record of the run, page by page, to keep
   the last 1000 (`coordinator/mod.rs:1059-1078`), under the lifecycle lock,
   at every process start. The history rebuild that needed the scan is gone:
   read the last `TAIL_LEN` records directly.
2. A join compiles every script three times: `check_config` → `inspect`
   (`coordinator/library.rs:201`), `host.load` (`mod.rs:1410`), `host.start`
   (`runtime/host.rs:371`).
3. The checkpoint is one blob now, but still carries the file-era structure:
   three `schema` fields, `ScriptStateFile {schema, script}`, `VarsFile`,
   `check_schemas`, and `RunCheckpoint.last_flushed_seq` next to the
   `last_record_seq` column. `PersistedScriptState::Active` now means "not
   failed", for inactive scripts too.
4. The OD formula exists three times (`adapters/measure.rs:49`,
   `cycle.rhai:455`, `od_calibration.rhai:120`); the copy in
   `od_calibration.rhai` is not used by its handlers.
5. `persist.zero` and `persist.calibrated` in `od_calibration.rhai`
   (`:105-106`, `:281-282`) are written and never read; the persisted exports
   hold the same values.
6. `history_range`, `history_range_with` (`chibio-store-read/src/history.rs:186-210`)
   and `DbReader::tail` are used by tests only.
7. `guarded()` (`chibio-store-read/src/history.rs:56`) spawns a watchdog
   thread per statement, at least two per chunk; one per query would do.
8. `manual_renew` and `manual_keepalive` compute the same deadline in two
   places (`coordinator/manual.rs:81-94`), and the comment in `manual_set`
   ("under the table lock") describes a lock that is already released at the
   write.
9. `Coordinator::record_manual` (`coordinator/control.rs:27`) is a one-line
   wrapper with one caller.
