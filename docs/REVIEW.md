# Chi.Bio OS (Rust rewrite) — independent review

Reviewed: branch `rust` at 46ea45d, 2026-12-09. Scope: all ten crates,
`scripts/std`, `deploy/`, the docs.

**How this review was done, and its limits.** Everything here comes from
reading the code. Nothing was built, no test was run, nothing was run on the
device. No finding was reproduced in a test. Three sub-reviews read the
HAL/RPC, control/storage and supervisor/web/ctl sources in full; the findings
marked **R** in §4 were re-read by me at the cited lines and I agree with
them; those marked **1** rest on one reading only. Line savings are estimates
(±30 %). The flash-write breakdown in §5 is partly inferred from a residual,
not measured (said where it matters).

Size for orientation: 32.6k lines of production Rust (legacy `app.py`: 2.3k),
15.4k lines of tests (374 `#[test]`), 580 lines of standard Rhai scripts,
4.5k lines of docs.

---

## 1. Executive summary

**Overall verdict on the main concern.** The bulk of the code is there because
of explicit requirements in the plan (HAL as a safety layer with leases,
interlock and jam handling; user-editable scripts; resume; simulator and
virtual time; clock trust), not because of gratuitous layering. Pure
pass-through boilerplate is about 1.1k lines (≈ 3 %). There is very little DTO
duplication: web and `chibioctl` serialise the `chibio-api` types directly.
Without giving up any requirement, about 1.5–2k lines (≈ 5 %) can go; the only
larger lever is the process topology (another ≈ 1.2–1.5k), which the plan
decided deliberately and which I would not undo now. The places where the
design is heavier than its requirement are the **storage layer** (which also
causes the flash-write problem) and the **five-fold RPC method listing**.

The more important result is elsewhere: the HAL has a recurring safety hole
(outputs are dropped from the bookkeeping without a confirmed switch-off), and
the reactor process has a real lock-order deadlock.

Recommendations, ranked by value / effort:

| # | Recommendation | Effort | Why |
|---|---|---|---|
| 1 | HAL: never forget an output without a confirmed off. A reactor that goes `Absent`/`Unidentified`/`Faulted` with outputs on gets an all-off; if that fails, the slot is "hot" and escalates to the controlled power cycle (as a jam already does). Fixes B1, B2, B3, B5. | 1–2 days | A heater or pump can stay on with no TTL and no interlock. |
| 2 | Fix the `timers`/`status` lock order in `runtime/host.rs` (B4). | 10 min | Deadlock freezes a reactor process with its outputs held. |
| 3 | Flash writes: single-file compact checkpoint without `history.json` (§5, step A). Removes ≈ 150 lines too. | 0.5–1 day | ~10 fsyncs/min → 4; expected 0.7 → ≈ 0.25 GB/day. Re-measure, then decide on step B. |
| 4 | Re-check the heater lock when `set_outputs` records its result (B6). | 15 min | Heater can be re-armed after a stale-reading trip. |
| 5 | Resume: do not load the whole record stream (twice) on join; bind the socket before joining (B7). | 0.5 day | Multi-week runs: slow join → supervisor kill loop, memory pressure with 8 reactors. |
| 6 | Supervisor: adopt reactors by `SO_PEERCRED` on every spawn (as for the HAL), and take a per-device lock before `join_current` (B8). | 0.5 day | A second reactor process can touch a live run's files. |
| 7 | Packets: refuse to append across a seq gap (B9); longer term replace the versioned rewrite with append-only JSONL (§5, step B; −300 lines, fixes B9/B10). | 15 min / 1–2 days | Records become unreadable after a fallback. |
| 8 | Script liveness should mean "the script thread made progress", not "not marked failed" (D3). | 0.5 day | A dead script thread keeps its outputs renewed for ever. |
| 9 | RPC boilerplate: generate the blocking facades from the existing `async_client!` list; delete `coordinator/served.rs` (obsolete); merge `chibio-hal-client` into `chibioctl hal`; drop unused flags and dead items (§2). | 1 day | ≈ −700 lines, no behaviour change. |
| 10 | Give nested RPC calls shorter inner deadlines (B11). | 1 h | A hung HAL blanks the UI instead of showing its banner. |

---

## 2. Simplification candidates

"Req." = is the complexity required by an explicit requirement or decision in
REFACTORING.md?

| # | Layer / indirection | Size now | Req.? | What could be removed or merged | Saved | What is lost | Recommendation |
|---|---|---|---|---|---|---|---|
| S1 | Process topology: supervisor + HAL + one process per reactor + web | supervisor 2.0k; `ReactorService` plumbing ≈ 250; `served.rs` 96 | Yes (§3.2, §3.4, D1; G1, G2) | Run the reactors as thread groups inside the supervisor process (HAL and web stay separate). Drops `children.rs`, adoption, per-reactor polling/back-off, `ReactorService`, the `SupervisorTrust` path. | ≈ 1.2–1.5k + ≈ 500 test | A wedged Rust thread in one reactor can only be cured by restarting all reactors (they resume from checkpoints; outputs are bounded by the 30 s lease/TTL meanwhile). No memory isolation between reactors' Rhai engines (budgets exist). | **Keep.** It is a decided requirement, it is built and validated on the device (27 MB RSS total, 2.4 % CPU), and the saving is < 5 % of the code. If starting again I would choose two daemons (HAL, control) plus web; I would not pay the migration risk now. Fix B8 instead. |
| S2 | Separate HAL process | hal 3.9k + hal-core 3.8k | Yes (§3.2) | — | — | — | **Justified.** One owner of the bus and the watchdog, small, survives control restarts. This is the layer that must stay. |
| S3 | `chibio-api` / `chibio-hal-core` / `chibio-hal` / `chibio-sim`, `Backend`/`SlotBackend` | split itself ≈ 0 lines; traits 285 | Yes (G5, §5.2.8) | — | — | — | **Justified.** Every trait here has ≥ 2 real implementations (real + sim, plus fakes). The crate split costs only manifests and keeps Linux I2C out of sim and `chibioctl script test`. |
| S4 | Each of 47 RPC methods written 5 times (api trait, `service.rs`, server impl, `async_client!` list, blocking facade) | ≈ 620 lines pass-through + ≈ 500 in test fakes | Partly (D3 tarpc; the sync traits are §3.3) | Generate the blocking facades from the `async_client!` method list. | ≈ 200 | Nothing. | **Do.** |
| S5 | tarpc + tokio under blocking code (facade, helper runtime, `block_in_place`, `spawn_blocking` per request) | `chibio-rpc` 1.46k | Yes (D3; hand-rolled RPC is the stated fallback) | Hand-rolled JSON-lines request/response enums on blocking sockets; tokio only in web. | ≈ 700–900; fewer threads (HAL 20, supervisor 11 today) | tarpc's deadlines, cancellation and pipelining would have to be re-made (≈ 300 lines); new risk in validated code. | **Not now.** Take S4. Revisit only if the async/blocking bridge causes trouble. |
| S6 | `coordinator/served.rs`: a thread per lifecycle/measure call | 96 | No | Delete; serve `Arc<Coordinator>` directly. Its premise ("the blocking HAL client refuses to run inside a runtime context") is no longer true: `chibio-rpc/src/client.rs:337-360` handles that case with the helper runtime. | ≈ 90 | Nothing, if a test confirms the measure path from an RPC handler. | **Do** (with that test). |
| S7 | `ReactorControl` / `ControlService` sync traits + in-process and RPC impls | 96 + 50 + 48 pass-through | Partly (§5.4.9) | Could be dropped in favour of the generated clients. | ≈ 150 | The web and RPC tests use them for fakes. | **Keep**; cheap seam that the tests use. |
| S8 | Variable store + raw adapters + Rhai resolver | store 760, adapters ≈ 1.5k, runtime ≈ 2.9k | Yes (G4, D16, §5.4.1–5.4.6) | Small items only: `Liveness` + `AlwaysHealthy` (one production impl, ≈ 65), `RuntimeEnv` vs `Env` (≈ 60), `HookId`/`unsubscribe` (tests only), two experiment-time clocks kept in step by hand (`Timeline` and sink `Stream`, ≈ 40). | ≈ 150–200 | Nothing. | **Core is justified** — this is the product. Do the small items opportunistically; merging the two timelines also removes a class of drift bugs. |
| S9 | Checkpoint directories with manifest, per-file size + SHA-256, `script_state/` sub-directory, tmp-directory protocol | `checkpoint.rs` 394 | Yes, as written (§5.4.8, §11) — but the requirement is "detect corruption, fall back to the previous one" | One compact file per checkpoint with one embedded checksum, written with `write_atomic`. `LoadedCheckpoint`/`CheckpointPayload` merge. | ≈ 150 | Per-file corruption diagnostics; hand-editing a single script's state. | **Do** — it is also the flash fix (§5). |
| S10 | Versioned packet rewrite (`packet-N.v(k).json`, keep two versions, finalise) | `packets.rs` 574 | Yes (§5.4.11, D12, D21) | Append-only JSON-lines packets, one `fdatasync` per flush, drop a torn last line on open. Also `RecordDraft` vs `Record` double seq assignment (≈ 50) and the unused second flush timer (≈ 20). | ≈ 300 | A packet is no longer one valid JSON document (export and tools must read lines). | **Do as step B** if step A does not get the write volume far enough; it also removes B9 and B10. |
| S11 | Clock trust, provisional timestamps, corrections | supervisor `trust.rs` 372, control `trust.rs` 96, `corrections.rs` 154, segment handling in sink/history | Yes (D2, D14, §5.5) | "Refuse to run until the clock is confirmed" would remove ≈ 400 lines. | ≈ 400 | Unattended resume after a power cut without network — a real case on a board without a battery-backed clock. | **Keep.** Required and useful. Remove only the duplicated NTP flag probe and the three copies of civil-date arithmetic (≈ 60). |
| S12 | `VirtualClock` + participant/hold protocol | 497 + ≈ 330 test; ≈ 440 lines of `chibio-clock` are used by the daemons | Yes (G5) | Unused surface: `participant_count`, `is_virtual`, `EpochMs::plus`, public `advance_to`. | ≈ 20 | — | **Justified.** Control loops with 30–60 s periods cannot be tested otherwise, and `chibioctl script test` depends on it. Not on any daemon path. |
| S13 | `chibioctl` as a second front-end; `chibio-hal-client`; `chibio-hal-diag` | 1.77k + 367 + 686 | Partly (WP 4.2) | Fold `chibio-hal-client` into `chibioctl hal` (they overlap on devices/health/scan/info/temps/reprobe/all-off). | ≈ 300 | Nothing. | **Do.** Keep `chibioctl` itself: test limits, `script test` and offline export are unique, and it is the tool for working on the device. |
| S14 | Config surfaces nobody sets | `StorageConfig` (5 knobs, never deserialised), runtime `Limits` (10), supervisor flags set only by one test file, reactor `--no-supervisor`/`--hal-socket` (no caller), `ClientOptions.method_deadlines`, sim pass-through flags | No | Make them constants or test-only overrides. | ≈ 100–150 | Tuning without a rebuild — nobody does that today. | **Do**, low priority. |
| S15 | Dead items | `as_async()` ×3, `PROD_SOCKET_DIR`, `time_source_str`, `Slot::from_index`, `MAX_FAN_OUT`, `catch_unwind` in `executor.rs` (the panic hook aborts first in the binary), two `all_off` job helpers, bus-unusable tracking kept twice (core state and `bus.rs`) | ≈ 120 | No | Delete / merge. | ≈ 120 | Nothing. | **Do.** |
| S16 | DTO duplication API / RPC / web | ≈ 35 (experiment identity in three shapes) | — | — | — | — | **No problem here.** |

Total without touching requirements (S4, S6, S8 small items, S9, S13, S14,
S15): ≈ 1.2k lines; with S10 ≈ 1.5k.

---

## 3. Design findings

**D1. The architecture meets its stated goals in the normal paths.** HAL as
the only bus owner with per-slot executors and a bus lock scoped to one burst;
leases and TTLs enforced below the scripts; watchdog gated on executor and bus
health without ever taking the bus mutex; a panic hook that aborts the HAL on
any panic in a `hal-*` thread; checkpoints with fallback; ordered shutdown.
The on-device results (VALIDATION.md) support this. Lock order in the HAL
(state → executor queue) is respected everywhere it was checked, and no state
lock is held across a backend call.

**D2. One invariant is missing in the HAL: "bookkeeping may be cleared only
after a confirmed off".** `reset_outputs()` is called on the transitions to
`Absent`, `Faulted` and paused, and after it the safety thread no longer looks
at the device (`threads.rs:96-98`). Each of those paths assumes the reactor is
unpowered or was switched off; several do not check. B1, B2, B3 and B5 are all
instances. A single rule would cover them: if outputs were on and the off
write did not succeed, mark the slot hot and let the existing power-cycle
escalation deal with it. This is the most valuable design change in the review.

**D3. Liveness is defined as "not failed".** The adapter thread renews leases
and the heater/UV TTL for every owner that is not marked unhealthy
(`adapters/mod.rs:377-379`). Nothing checks that a script thread is still
running. So the lease/TTL mechanism protects against a dead *process*, but not
against a dead or deadlocked script *thread* (B4 is a concrete way to get
one). A per-script heartbeat (time of the last loop iteration, compared with
its shortest timer period) would close this. The thermal interlock still caps
the temperature in that state; pumps have no such backstop.

**D4. Concurrency model.** Plain threads for all logic, tokio only for RPC,
bridged by blocking facades with a helper runtime. That is a reasonable choice
for this hardware and the bridge is implemented correctly (no `block_on`
inside a runtime). Costs: thread counts (HAL 20), one `spawn_blocking` per
request with no ordering guarantee between pipelined requests on one
connection, and no deadline check when a queued mutating job finally runs
(a `run_pump` that timed out at the client still runs later). All bounded by
lease, TTL and the pump envelope; worth a note in RPC.md rather than code.

**D5. Nested deadlines are equal** (web → supervisor → HAL both 2 s;
`create_experiment` 15 s outside a 60 s join). The outer call always loses, so
error reporting degrades exactly when a component hangs (B11).

**D6. Safety writes queue behind the running job.** A front-of-queue safety
pass waits for the job in progress, up to ≈ 1.9 s for a full spectrum and
≈ 3.7 s with retries. A 1 s pump dose can therefore overrun noticeably, and
3.7 s is a thin margin against the 5 s stuck-executor threshold that stops the
watchdog for *all* reactors. Inherent in one executor per slot; consider
splitting the spectrum job between bands, or raising the threshold.

**D7. Error handling** is consistent: typed errors per layer, poisoned locks
recovered, script errors as values, RPC handler panics mapped to `Internal`.
No finding.

---

## 4. Bugs

Confidence is in the code path as read; "trigger" says how likely the
precondition is. **R** = re-read and confirmed by me; **1** = one reading only.

| # | Sev. | Where | Scenario | Conf. |
|---|---|---|---|---|
| B1 | High | `chibio-hal-core/src/scan.rs:164-171, 243-252`; probe policy `chibio-hal/src/bus.rs:256` | A Ready reactor has the heater (or a pump) on. The supervisor's 60 s scan probes it: three immediate attempts with no back-off. Three NACKs give `Probe::Empty`; an unreadable ID chip gives `Probe::Unidentified`. The device becomes `Absent`, `reset_outputs()` runs, **no all-off is queued**. The PWM chip keeps driving the heater with no TTL, no lease and no interlock reads; the watchdog keeps toggling. Ends only when a later scan identifies the reactor again and `init` runs — never, if the probed thermometer or the ID chip is dead while the PWM chip still works. | **R** High; trigger medium |
| B2 | High | `chibio-hal-core/src/lib.rs:381-402`, `state.rs:185-191` | Chips start NACKing with the heater on. After 5 failures `fault()` clears outputs and leases; `best_effort_all_off` fails too and is only logged. Nothing retries; the next scan marks the device `Absent`. Heater stays at its last duty. A jam has an escalation (emergency off → power cycle); this error class has none. | **R** (fault path) High; trigger medium |
| B3 | Med–High | `scan.rs:164-171` vs `threads.rs:229-238` | A slot jammed with the heater on and a failed emergency off has a power cycle pending. A re-probe before it (automatic after 30 s, or operator reset) returns Empty/Unidentified, which overwrites `Jammed{hot:true}`; the power cycle is dropped as "no longer needed". | **1** High; trigger medium |
| B4 | Med–High | `chibio-control/src/runtime/host.rs:728-732` (takes `timers`, then `status`) vs `:500-508` (takes `status`, then `timers`) | A handler finishes while a status RPC (supervisor poll every 5 s, UI polling) is in between the two locks: AB-BA deadlock. The script thread and every later status call hang; the maintenance thread blocks, so flushes and checkpoints stop; the adapter thread keeps renewing the lease and heater TTL at the last values (D3). Recovery only when the supervisor kills the process after 6 failed polls. The window is a few instructions wide, but it is hit-tested every handler run for weeks. Fix: end the `timers` guard before line 732. | **R** High; trigger low per run |
| B5 | Medium | `state.rs:403-417`; `chibio-hal/src/backend.rs:192-206` | Only HEAT and UV make a jammed slot "hot", and `emergency_off` writes only the reactor PWM chip, not the pump board. A pump running when the slot jams loses its stop timer and runs until a re-probe succeeds. Vessel overflow or drain. | **1** High |
| B6 | Medium | `chibio-hal-core/src/ops.rs:279-295` | `set_outputs` checks `heater_allowed()` (`:207`), releases the state lock for the I2C write, and on return re-checks only lease and readiness. If the stale-reading rule trips in between, the record step re-inserts HEAT and the next safety pass writes it **on** with the lock set; `check_stale` then returns early (`interlock.rs:188`). Off only at TTL expiry (30 s test, 120 s production) — and the client refreshes periodically, so it can recur. Fix: re-check `interlock.heater_allowed()` in the record step. | **R** High; window = one write |
| B7 | High for long runs | `chibio-control/src/storage/packets.rs:323` (scan parses and holds every packet), `coordinator/mod.rs:936` (`read_all()` again); `main.rs:101-109` binds the socket after `join_current()` | On every process start the whole record stream is parsed and held twice. At the measured 2.6 MB/day that is ≈ 73 MB of JSON per reactor after four weeks, larger in memory. After a reboot up to 8 processes do this at once on one core and 483 MB. Independently, a join that takes > 60 s gets the process killed by the supervisor, in a loop. Only the corrections, the last record, the tail and the newest packet are needed. | **R** (mechanism) High; thresholds estimated |
| B8 | Med–High | `chibio-supervisor/src/supervisor.rs:547-564, 595` | Adoption of a running reactor needs a ping answer within 1 s and is tried once. If the supervisor restarts while a reactor is slow (see B7) or hung, it force-releases that reactor's leases and spawns a second process for the same device, which cleans the live run's `*.tmp` files and opens its run directory before failing to bind. Repeats with back-off; the hung original is never killed. Fix: adopt by socket peer pid on every spawn (as the HAL path does); bind or `flock` before joining. | **R** (spawn path) High; trigger medium |
| B9 | Medium | `packets.rs:369, 382, 481-494` | After a fallback to an older packet version, `next_seq` continues from the checkpoint's `last_flushed_seq`, and `rewrite_newest` appends without checking contiguity. The packet then holds a seq gap and is rejected as "not contiguous" at the next open: up to 64 KB of good records become invisible to resume and export. The existing fallback test uses `min_last_seq = 0`. Fix: treat a gap as "does not fit" in `flush()` and start a new packet. | **R** (append) High; needs a damaged newest version |
| B10 | Low | `packets.rs:501-507, 526-537`; `checkpoint.rs:310-311` with `coordinator/mod.rs:1593-1597` | An I/O error after the commit point: the flush returns an error before clearing the buffer, the retry appends the same records again (duplicates, same rejection as B9). For checkpoints, a failed directory fsync after the rename leaves `next_seq` unadvanced; every retry fails on the rename, and housekeeping retries every ≤ 2 s, each time writing a full checkpoint. | **1** High; needs an I/O error |
| B11 | Medium | `supervisor.rs:1000-1004`, `chibio-rpc/src/client.rs:304` | Supervisor `health` calls HAL `health` with the same 2 s deadline the web uses for the supervisor. With a hung HAL the outer call expires first: `/getSysdata/` and `/api/v1/health` return 504 for ≈ 40 s until the HAL is killed, and the "HAL not reachable" branch (`legacy.rs:1196`) is never reached. Same pattern: `create_experiment` (15 s) around `join_experiment` (60 s) — a timeout although the experiment exists, then `ExperimentActive` on retry. | **1** High |
| B12 | Medium | `chibio-hal-core/src/threads.rs:331-347`, `state.rs:458-466` | The watchdog pause clears the output bookkeeping at the first failed gate, but the reactors only lose power ≈ 1.5–1.9 s after the last toggle. A stop shorter than that leaves outputs physically on and untracked until the re-initialisation scan succeeds. No minimum off time is enforced here (the controlled power cycle does enforce one). | **1** Medium |
| B13 | Low–Med | `chibio-web/src/api.rs:218-262`, `chibio-control/src/storage/export.rs:71-75` | Every export GET re-runs a full in-memory export in the supervisor and holds one of its 10 guards for up to 120 s; ten downloads block every supervisor-backed endpoint. Memory unbounded (same root as B7). | **1** High |
| B14 | Low–Med | `chibioctl/src/limits.rs:72-76` | The test limits key on the script *name* `thermostat`. Starting the thermostat library under another name skips the ≤ 35 °C target check. The HAL test profile remains the guard. | **1** High |
| B15 | Low | `chibio-control/src/runtime/engine.rs:808-826, 314-326, 668-679` | No bound on records per handler run; `sleep(0)` resets the operation budget, so a looping script can fill memory until its deadline and then write one oversized packet. A persistently failing flush (disk full) also grows the writer's buffer without limit. | **1** Medium |
| B16 | Low | `supervisor.rs:1027-1039`; `children.rs:192-199`; `supervisor.rs:472-476, 582-592` | (a) `restart_reactor` racing shutdown can spawn a reactor nobody stops. (b) A child killed for never becoming ready counts as "ran long enough", so back-off never grows. (c) `list_reactors` reports the last known state of dead processes. | **1** Medium |
| B17 | Low | `chibio-web/src/legacy.rs:312-317, 964` | The legacy UI shows thermostat/OD control as ON when the reactor process is unreachable or the run has no such script. | **1** High |
| B18 | Low | `chibio-hal-core/src/interlock.rs:191-198` | The stale-reading rule restarts on every 0 → on transition, so on-pulses shorter than 6 s heat with a dead IR sensor indefinitely. Follows the spec as written; the interlock is then not independent of client behaviour. | **1** High |
| B19 | Low | `scan.rs:94-98` | `st.scan` is not cleared by a guard; a panic in `do_scan` on an RPC thread (not a `hal-*` thread, so no abort) would block all later scans, including bus recovery. No concrete panic source found. | **R** (no guard) |
| — | Nits | `deploy/chibio-control.service` points to a missing `docs/DEPLOYMENT.md`; `chibio-web` handles only SIGINT; `sink.rs:435` `after + 1` overflows for `u64::MAX`. | | |

Checked and found sound (not exhaustive): monotonic time arithmetic saturates
and leases/TTLs use `Instant`, so wall-clock steps do not affect them; mux
selection is verified per burst and re-established after errors; a revoke or
`all_off` racing a running job ends in the safe state; SIGTERM path (stop RPC
→ all-off → stop threads → pin low; second signal exits); checkpoint pruning
never deletes the only valid checkpoint and never reuses a sequence number;
checkpoint load quarantines bad ones and refuses to resume with none valid;
stop, script failure and deadline overrun all release ownership; zero writes
are always applied; supervisor death leaves children running and the HAL is
re-adopted; HAL death drops the watchdog and powers all reactors down.

---

## 5. Flash-write fix

**Where the 0.7 GB/day goes** (per reactor, ≈ 486 KB/min):

| Contributor | Per minute | Share |
|---|---|---|
| `history.json` (43–78 KB, pretty-printed, rewritten whole) | ≈ 60 KB | ≈ 12 % |
| five other checkpoint files (≥ one block each) | ≈ 20 KB | ≈ 4 % |
| packet rewrite (mean 32 KB) — this alone was the plan's 46 MB/day | ≈ 32 KB | ≈ 7 % |
| **residual: journal and metadata for ≈ 12 fsyncs, 8 inode creations, 9 unlinks** | ≈ 375 KB | ≈ 77 % |

The first three rows follow from the code (`checkpoint.rs:269-312, 316-335`;
`packets.rs:481-509`; `io.rs:200-212`). The last row is what remains of the
measured total; ≈ 30 KB per fsync is plausible for an ext4 journal commit but
was **not measured**. If it holds, the lever is the **number of fsyncs**, not
the payload. Compact JSON alone would save < 10 %.

**Step A — minimal, recommended now** (also S9; ≈ −150 lines):
1. Write each checkpoint as **one compact file** `ckpt-NNNNNN.json` (header
   with schema, seq, device, experiment, script hashes and one checksum over
   the body; then run, vars, script states) with the existing
   `Io::write_atomic`. The rename is the commit; the previous checkpoint is
   untouched, so the crash guarantee is the same as today.
2. **Leave `history` out of it.** Rebuild it on resume from the records; that
   path exists (`coordinator/mod.rs:994-999`). When B7 is fixed, rebuild from
   the record tail only, or write a separate history file every ~10 min.
3. Delete the superseded checkpoint **without** a directory fsync. A stale
   file is harmless: the loader takes the newest valid one.

Result: per minute 2 fsyncs for the checkpoint + 2 for the packet instead of
≈ 12, one small file instead of six files in two directories. Estimate:
≈ 165 KB/min ≈ **0.25 GB/day** per reactor. Re-measure with the WP 6.1
tooling before doing more; that also checks the per-commit figure.

**Step B — if A is not enough** (also S10; ≈ −300 lines, fixes B9/B10):
4. Append-only JSON-lines packets: append the new records, one `fdatasync`,
   start a new file at 64 KB; on open, drop a torn last line. No rewrite, no
   versions, no rename per flush.
5. Checkpoint every 5 min instead of every minute (plus the forced ones of
   D20). Only script `state` and timers are exposed; the data is in the
   packets, and the standard scripts are written so that re-running a cycle is
   harmless. This changes a plan decision, so it needs the user's agreement.

Estimate after A + B: ≈ 50–100 KB/min ≈ 0.07–0.15 GB/day. Note that the idle
system already writes ≈ 0.16 GB/day, so going below ≈ 0.1 GB/day per reactor
has little practical value.

Not recommended: only reordering "write all files, then fsync all" (each file
still gets its own commit), or only switching to compact JSON.

---

## 6. Test suite

* **Proportion.** 15.4k test lines for 32.6k production lines; 374 tests. For
  a safety layer this is not excessive, and the distribution is sensible:
  hal-core 2.5k (leases, interlock, jam escalation, faults), control 6.2k,
  web 2.2k, rpc 1.6k. I did not run the suite, so I cannot report failures or
  flakiness; `chibio-control` reportedly takes ≈ 4 min, which is the one
  figure worth reducing (most of it should be able to run on the virtual
  clock).
* **Boilerplate in tests.** Two hand-written fakes each for `ReactorControl`
  and `ControlService` (`chibio-rpc/tests/common` 783 lines,
  `chibio-web/tests/common` 789). One shared fake in a test-support module
  would save ≈ 400 lines. `chibio-hal/src/fake.rs` (717) and
  `adapters/testutil.rs` (339) are test support living in `src`; fine, but
  gate them behind a feature so they stay out of the device binaries.
* **Likely brittle.** `chibio-rpc/tests/latency.rs` (wall-clock assertions)
  and `chibio-supervisor/tests/full_stack.rs` (real processes, real time,
  672 lines) will be the first to fail on a loaded machine. Keep full_stack —
  it is the only test of the process topology — but keep it small.
* **Gaps — every bug in §4 marks one.** The most useful additions:
  1. HAL: scan returns Empty/Unidentified for a slot whose heater or pump is
     on → assert an off write or the power-cycle escalation (B1, B3, B5).
  2. HAL: all writes NACK with the heater on → assert escalation (B2).
  3. HAL: stale-reading trip during a `set_outputs` write (B6); the sim's
     latency injection can open the window deterministically.
  4. Control: `status()` hammered from a second thread while handlers
     complete (B4); a lock-order assertion in debug builds would be cheaper
     and catch the whole class.
  5. Storage: fallback with `min_last_seq > 0`, then flush, then re-open
     (B9); a failing step after the commit point, then retry (B10). The `Io`
     crash injection already supports this.
  6. Resume with a large record stream: time and peak memory of `join` (B7).
  7. Supervisor: restart while a reactor does not answer the ping (B8).
* **No test on the device or simulator covers a script thread that silently
  stops** (D3).
