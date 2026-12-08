//! Clock trust (REFACTORING.md §5.5; docs/STATE.md §4, §6.3).
//!
//! The supervisor owns the trust state; reactor processes poll it through
//! `time_status` every 2 s and apply confirmations themselves.
//!
//! # Rules
//! * **NTP:** `Synced` when systemd-timesyncd reports synchronisation
//!   ([`NtpProbe`]: the flag file `/run/systemd/timesync/synchronized`, or
//!   `timedatectl show -p NTPSynchronized`; both read-only) **and** the wall
//!   clock is not earlier than the newest persisted `last_commit_wall`
//!   (otherwise it is definitely wrong).
//! * **User:** `confirm_time` sets the system clock (`clock_settime`, D14)
//!   and makes the state `UserConfirmed`. Only while `Unconfirmed`; a call
//!   while trusted changes nothing. The confirmation survives a supervisor
//!   restart within the same boot (`state/time_confirmation.json`, keyed by
//!   the kernel's boot ID).
//! * **Sticky:** once trusted, the state stays trusted for the life of the
//!   process (`UserConfirmed` may become `Synced` when NTP syncs). A later
//!   NTP correction is a clock *step*, not a loss of trust.
//! * **Discrepancy:** every wall-clock step (> 2 s, measured against the
//!   monotonic clock) is logged; one after a user confirmation while NTP is
//!   synchronised is the `clock_discrepancy` of §5.5 (logged as such; no data
//!   is rewritten).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chibio_api::time::{ClockTrust, TimeSource, TimeStatus};
use chibio_clock::EpochMs;
use serde::{Deserialize, Serialize};

/// systemd-timesyncd's flag file.
pub const TIMESYNC_FLAG: &str = "/run/systemd/timesync/synchronized";

/// A wall-clock step larger than this is reported.
const STEP_THRESHOLD_MS: i64 = 2000;

/// How often `timedatectl` is run at most.
const TIMEDATECTL_EVERY: Duration = Duration::from_secs(30);

/// Reads whether systemd-timesyncd has synchronised the clock.
pub struct NtpProbe {
    pub flag: PathBuf,
    /// Also ask `timedatectl show -p NTPSynchronized --value` (at most every
    /// 30 s) when the flag file is absent.
    pub timedatectl: bool,
    cache: Mutex<Option<(Instant, bool)>>,
}

impl NtpProbe {
    pub fn new(flag: impl Into<PathBuf>, timedatectl: bool) -> Self {
        NtpProbe {
            flag: flag.into(),
            timedatectl,
            cache: Mutex::new(None),
        }
    }

    pub fn synchronized(&self) -> bool {
        if self.flag.exists() {
            return true;
        }
        if !self.timedatectl {
            return false;
        }
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = *c {
            if at.elapsed() < TIMEDATECTL_EVERY {
                return v;
            }
        }
        let v = Command::new("timedatectl")
            .args(["show", "-p", "NTPSynchronized", "--value"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
        *c = Some((Instant::now(), v));
        v
    }
}

/// `state/time_confirmation.json`: a user confirmation in this boot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfirmationFile {
    pub boot_id: String,
    pub confirmed_at: EpochMs,
}

/// The kernel's boot ID (changes at every boot).
pub fn boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
}

/// What an update observed (for logging by the caller).
#[derive(Clone, Debug, PartialEq)]
pub enum TrustEvent {
    /// The state changed.
    Changed { from: ClockTrust, to: ClockTrust },
    /// The wall clock stepped by `delta_ms` relative to the monotonic clock
    /// (not by our own `confirm_time`). `discrepancy`: after a user
    /// confirmation, with NTP synchronised (§5.5).
    Stepped { delta_ms: i64, discrepancy: bool },
    /// NTP reports synchronisation but the wall clock is before the newest
    /// persisted commit.
    NtpBeforeCommit { wall: EpochMs, newest: EpochMs },
}

/// The trust state machine. Pure: time and NTP readings are passed in.
#[derive(Clone, Debug)]
pub struct TrustTracker {
    trust: ClockTrust,
    ntp: bool,
    user_confirmed: bool,
    unconfirmed_since: Option<EpochMs>,
    newest_commit_wall: Option<EpochMs>,
    last_confirmation: Option<(EpochMs, TimeSource)>,
    /// `wall − mono` at the last update, in ms.
    offset_ms: Option<i64>,
    warned_before_commit: bool,
}

impl TrustTracker {
    /// The initial state at supervisor start. `user_confirmed_at`: a
    /// confirmation from this boot (from `time_confirmation.json`).
    pub fn new(newest_commit_wall: Option<EpochMs>, user_confirmed_at: Option<EpochMs>) -> Self {
        TrustTracker {
            trust: ClockTrust::Unconfirmed,
            ntp: false,
            user_confirmed: user_confirmed_at.is_some(),
            unconfirmed_since: None,
            newest_commit_wall,
            last_confirmation: user_confirmed_at.map(|t| (t, TimeSource::User)),
            offset_ms: None,
            warned_before_commit: false,
        }
    }

    pub fn trust(&self) -> ClockTrust {
        self.trust
    }

    /// Raises the newest known commit wall time.
    pub fn note_commit_wall(&mut self, t: Option<EpochMs>) {
        if let Some(t) = t {
            if self.newest_commit_wall.is_none_or(|n| t > n) {
                self.newest_commit_wall = Some(t);
            }
        }
    }

    /// Re-evaluates with a fresh NTP reading. `mono_ms` is monotonic time in
    /// ms (any origin, the same for every call).
    pub fn update(&mut self, ntp: bool, wall: EpochMs, mono_ms: i64) -> Vec<TrustEvent> {
        let mut ev = Vec::new();
        let offset = wall.0 - mono_ms;
        if let Some(prev) = self.offset_ms {
            let delta = offset - prev;
            if delta.abs() > STEP_THRESHOLD_MS {
                ev.push(TrustEvent::Stepped {
                    delta_ms: delta,
                    discrepancy: self.user_confirmed && ntp,
                });
            }
        }
        self.offset_ms = Some(offset);
        self.ntp = ntp;

        let before_commit = self.newest_commit_wall.is_some_and(|n| wall < n);
        let from = self.trust;
        let to = if ntp && !before_commit {
            ClockTrust::Synced
        } else if from.is_trusted() {
            // Sticky; UserConfirmed stays until NTP takes over.
            from
        } else if self.user_confirmed {
            ClockTrust::UserConfirmed
        } else {
            ClockTrust::Unconfirmed
        };
        if ntp && before_commit && !self.warned_before_commit {
            self.warned_before_commit = true;
            ev.push(TrustEvent::NtpBeforeCommit {
                wall,
                newest: self.newest_commit_wall.unwrap_or(wall),
            });
        }
        if to != from {
            if to == ClockTrust::Synced && !from.is_trusted() {
                self.last_confirmation = Some((wall, TimeSource::Ntp));
            }
            self.trust = to;
            ev.push(TrustEvent::Changed { from, to });
        }
        if self.trust.is_trusted() {
            self.unconfirmed_since = None;
        } else if self.unconfirmed_since.is_none() {
            self.unconfirmed_since = Some(wall);
        }
        ev
    }

    /// Records a user confirmation applied at `now` (the system clock was
    /// already set). Resets the step baseline so our own step is not
    /// reported.
    pub fn confirm_user(&mut self, now: EpochMs, mono_ms: i64) {
        self.user_confirmed = true;
        self.last_confirmation = Some((now, TimeSource::User));
        self.offset_ms = Some(now.0 - mono_ms);
        if !self.trust.is_trusted() {
            self.trust = ClockTrust::UserConfirmed;
        }
        self.unconfirmed_since = None;
    }

    pub fn status(&self, now: EpochMs) -> TimeStatus {
        TimeStatus {
            trust: self.trust,
            now,
            unconfirmed_since: self.unconfirmed_since,
            newest_commit_wall: self.newest_commit_wall,
            ntp_synchronized: self.ntp,
            last_confirmation: self.last_confirmation,
        }
    }
}

/// The newest `last_commit_wall` in the newest checkpoint of every device
/// folder of the given experiment folders (unvalidated: `run.json` only).
pub fn newest_commit_wall<'a>(
    experiment_dirs: impl IntoIterator<Item = &'a Path>,
) -> Option<EpochMs> {
    let mut best: Option<EpochMs> = None;
    for exp in experiment_dirs {
        let Ok(devs) = std::fs::read_dir(exp) else {
            continue;
        };
        for d in devs.flatten() {
            let state = d.path().join("state");
            let Ok(ckpts) = std::fs::read_dir(&state) else {
                continue;
            };
            let newest = ckpts
                .flatten()
                .filter_map(|c| {
                    let n = c.file_name().to_string_lossy().into_owned();
                    n.strip_prefix("ckpt-")
                        .and_then(|s| s.parse::<u64>().ok())
                        .map(|seq| (seq, c.path()))
                })
                .max_by_key(|(seq, _)| *seq);
            let Some((_, path)) = newest else { continue };
            let Ok(bytes) = std::fs::read(path.join("run.json")) else {
                continue;
            };
            let Ok(run) = serde_json::from_slice::<chibio_api::data::RunCheckpoint>(&bytes) else {
                continue;
            };
            if best.is_none_or(|b| run.last_commit_wall > b) {
                best = Some(run.last_commit_wall);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: EpochMs = EpochMs(1_796_743_800_000);

    #[test]
    fn unconfirmed_until_ntp() {
        let mut t = TrustTracker::new(None, None);
        assert!(
            t.update(false, T, 0)
                .iter()
                .all(|e| !matches!(e, TrustEvent::Changed { .. }))
        );
        assert_eq!(t.trust(), ClockTrust::Unconfirmed);
        assert_eq!(t.status(T).unconfirmed_since, Some(T));
        let ev = t.update(true, EpochMs(T.0 + 2000), 2000);
        assert!(ev.contains(&TrustEvent::Changed {
            from: ClockTrust::Unconfirmed,
            to: ClockTrust::Synced
        }));
        let s = t.status(T);
        assert_eq!(s.trust, ClockTrust::Synced);
        assert_eq!(s.unconfirmed_since, None);
        assert_eq!(
            s.last_confirmation,
            Some((EpochMs(T.0 + 2000), TimeSource::Ntp))
        );
        // sticky
        t.update(false, EpochMs(T.0 + 4000), 4000);
        assert_eq!(t.trust(), ClockTrust::Synced);
    }

    #[test]
    fn wall_before_newest_commit_is_unconfirmed_even_with_ntp() {
        let mut t = TrustTracker::new(Some(EpochMs(T.0 + 10_000)), None);
        let ev = t.update(true, T, 0);
        assert_eq!(t.trust(), ClockTrust::Unconfirmed);
        assert!(matches!(ev[0], TrustEvent::NtpBeforeCommit { .. }));
        // the clock catches up
        t.update(true, EpochMs(T.0 + 11_000), 11_000);
        assert_eq!(t.trust(), ClockTrust::Synced);
    }

    #[test]
    fn user_confirmation_then_ntp_discrepancy() {
        let mut t = TrustTracker::new(None, None);
        t.update(false, EpochMs(1_600_000_000_000), 0);
        // the user sets the clock to T at mono 1000
        t.confirm_user(T, 1000);
        assert_eq!(t.trust(), ClockTrust::UserConfirmed);
        // our own step is not reported
        assert!(t.update(false, EpochMs(T.0 + 1000), 2000).is_empty());
        // NTP corrects it by +30 s
        let ev = t.update(true, EpochMs(T.0 + 2000 + 30_000), 3000);
        assert!(
            ev.contains(&TrustEvent::Stepped {
                delta_ms: 30_000,
                discrepancy: true
            }),
            "{ev:?}"
        );
        assert!(ev.contains(&TrustEvent::Changed {
            from: ClockTrust::UserConfirmed,
            to: ClockTrust::Synced
        }));
        assert_eq!(
            t.status(T).last_confirmation.map(|c| c.1),
            Some(TimeSource::User)
        );
    }

    #[test]
    fn persisted_confirmation_counts() {
        let mut t = TrustTracker::new(None, Some(T));
        t.update(false, T, 0);
        assert_eq!(t.trust(), ClockTrust::UserConfirmed);
    }

    #[test]
    fn newest_commit_wall_scans_latest_checkpoints() {
        let d = tempfile::tempdir().unwrap();
        let exp = d.path().join("exp");
        let mk = |dev: &str, seq: u64, wall: i64| {
            let p = exp.join(dev).join("state").join(format!("ckpt-{seq:06}"));
            std::fs::create_dir_all(&p).unwrap();
            let run = serde_json::json!({
                "schema": 1, "lifecycle": "running", "elapsed_s": 1.0, "last_commit_wall": wall,
                "last_commit_trusted": true, "segment": 0, "segment_tentative": false,
                "unresolved_segments": [], "last_flushed_seq": 0, "timers": {}, "scripts": {},
                "manual_owned": []
            });
            std::fs::write(p.join("run.json"), run.to_string()).unwrap();
        };
        mk("a", 1, 100);
        mk("a", 2, 300);
        mk("b", 7, 200);
        std::fs::create_dir_all(exp.join("b/state/ckpt-000009.tmp")).unwrap();
        assert_eq!(newest_commit_wall([exp.as_path()]), Some(EpochMs(300)));
        assert_eq!(newest_commit_wall([d.path().join("none").as_path()]), None);
    }
}
