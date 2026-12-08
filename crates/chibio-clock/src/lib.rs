//! Time for Chi.Bio OS: the [`Clock`] trait and its two implementations.
//!
//! Every component reads time and blocks through a [`Clock`] (REFACTORING.md
//! §5.4.4, §5.5), never through `std::time`/`std::thread::sleep` directly:
//!
//! * [`SystemClock`] is the real clock: `CLOCK_MONOTONIC` for intervals and
//!   scheduling, `CLOCK_REALTIME` for wall timestamps, and
//!   [`Clock::set_system_time`] (via `clock_settime`) for a user-confirmed time
//!   (D14).
//! * [`VirtualClock`] is a deterministic, simulated clock for tests and the
//!   simulator. Time advances only when told to, or — in auto-advance mode —
//!   when every registered participant thread is blocked in a clock wait
//!   (§3.7, §5.4.4). **Its implementation is owned by WP 2.3**; this crate
//!   fixes the interface.
//!
//! # Two kinds of time
//! * [`MonoTime`] — monotonic time since an arbitrary origin of the clock
//!   instance. Never jumps; unaffected by `set_system_time`. Use it for
//!   deadlines, TTLs, lease expiry, `dt`, and elapsed experiment time.
//! * [`EpochMs`] — wall-clock time, milliseconds since the Unix epoch (UTC).
//!   May jump (NTP, user confirmation). Use it only for timestamps in data
//!   and on-disk metadata.
//!
//! # Interruptible waits
//! Blocking calls that must be stoppable (script `sleep`, waiting for the next
//! event, executor queues on virtual time) wait through
//! [`Clock::wait_until`] with a [`Signal`]. Raising the signal ends the wait at
//! once. On a [`VirtualClock`] this is also what keeps the "all participants
//! blocked" accounting exact: a participant woken by a signal is marked
//! running by the raiser, atomically, so time cannot advance in between.
//!
//! # Thread-safety
//! All types are `Send + Sync`; a clock is shared as `Arc<dyn Clock>`.

use std::fmt;
use std::ops::{Add, Sub};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Time values
// ---------------------------------------------------------------------------

/// Wall-clock time: milliseconds since 1970-01-01T00:00:00Z.
///
/// Serialised as a bare integer (e.g. `1765180800123`), which is the format of
/// `t_wall` in data records (docs/STATE.md). Wall time is *untrusted* until the
/// supervisor reports the clock as `Synced` or `UserConfirmed` (§5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EpochMs(pub i64);

impl EpochMs {
    /// Converts a [`SystemTime`]. Times before the epoch become negative.
    pub fn from_system_time(t: SystemTime) -> Self {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => EpochMs(d.as_millis() as i64),
            Err(e) => EpochMs(-(e.duration().as_millis() as i64)),
        }
    }

    /// The signed difference `self - earlier` in seconds.
    pub fn seconds_since(self, earlier: EpochMs) -> f64 {
        (self.0 - earlier.0) as f64 / 1000.0
    }

    /// `self + d` (saturating).
    pub fn plus(self, d: Duration) -> Self {
        EpochMs(self.0.saturating_add(d.as_millis() as i64))
    }
}

impl fmt::Display for EpochMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}ms", self.0)
    }
}

/// A point in monotonic time: nanoseconds since the origin of the clock that
/// produced it.
///
/// Values from different clock instances must not be compared. (All
/// [`SystemClock`]s in a process share one origin, so they are comparable with
/// each other.) Not serialisable on purpose: monotonic time means nothing in
/// another process or after a restart; persist experiment time (`t_exp`,
/// seconds) or wall time instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonoTime {
    nanos: u64,
}

impl MonoTime {
    /// The clock origin.
    pub const ZERO: MonoTime = MonoTime { nanos: 0 };

    /// Constructs a time from nanoseconds since the clock origin.
    pub const fn from_nanos(nanos: u64) -> Self {
        MonoTime { nanos }
    }

    /// Nanoseconds since the clock origin.
    pub const fn as_nanos(self) -> u64 {
        self.nanos
    }

    /// Time since the origin as a [`Duration`].
    pub const fn since_origin(self) -> Duration {
        Duration::from_nanos(self.nanos)
    }

    /// `self - earlier`, or zero if `earlier` is later.
    pub fn saturating_duration_since(self, earlier: MonoTime) -> Duration {
        Duration::from_nanos(self.nanos.saturating_sub(earlier.nanos))
    }

    /// `self + d`, saturating at the maximum representable time.
    pub fn saturating_add(self, d: Duration) -> MonoTime {
        MonoTime { nanos: self.nanos.saturating_add(d.as_nanos().min(u64::MAX as u128) as u64) }
    }
}

impl Add<Duration> for MonoTime {
    type Output = MonoTime;
    fn add(self, d: Duration) -> MonoTime {
        self.saturating_add(d)
    }
}

impl Sub<MonoTime> for MonoTime {
    type Output = Duration;
    /// Saturating difference (never panics).
    fn sub(self, earlier: MonoTime) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

// ---------------------------------------------------------------------------
// Signal
// ---------------------------------------------------------------------------

/// A level-triggered wake-up flag that can interrupt a [`Clock::wait_until`].
///
/// * [`raise`](Signal::raise) sets the flag and wakes every thread currently
///   waiting on it (through any clock).
/// * The flag stays set until [`clear`](Signal::clear) or
///   [`take`](Signal::take); a wait that starts while it is set returns
///   immediately.
/// * Cloning gives another handle to the same flag.
///
/// Typical uses: a script's stop flag, "new event queued" for a script thread,
/// "request queued" for an executor running on virtual time.
#[derive(Clone, Default)]
pub struct Signal {
    inner: Arc<SignalInner>,
}

#[derive(Default)]
struct SignalInner {
    state: Mutex<SignalState>,
    cv: Condvar,
}

#[derive(Default)]
struct SignalState {
    raised: bool,
    next_key: u64,
    wakers: Vec<(u64, Arc<dyn Fn() + Send + Sync>)>,
}

/// Registration handle returned by [`Signal::add_waker`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WakerKey(u64);

impl Signal {
    /// A new, lowered signal.
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the flag and wakes all current waiters. Idempotent.
    ///
    /// Never blocks for long and never holds the signal's lock while calling
    /// clock wakers (lock order: clock → signal only).
    pub fn raise(&self) {
        let wakers: Vec<_> = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.raised = true;
            st.wakers.iter().map(|(_, w)| w.clone()).collect()
        };
        self.inner.cv.notify_all();
        for w in wakers {
            w();
        }
    }

    /// Whether the flag is set.
    pub fn is_raised(&self) -> bool {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).raised
    }

    /// Lowers the flag.
    pub fn clear(&self) {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).raised = false;
    }

    /// Returns whether the flag was set, and lowers it.
    pub fn take(&self) -> bool {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut st.raised, false)
    }

    /// For clock implementations: registers `waker`, to be called (without
    /// the signal lock held) on every future `raise`, and atomically returns
    /// whether the signal is already raised.
    #[doc(hidden)]
    pub fn add_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) -> (WakerKey, bool) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = st.next_key;
        st.next_key += 1;
        st.wakers.push((key, waker));
        (WakerKey(key), st.raised)
    }

    /// For clock implementations: removes a waker added by
    /// [`add_waker`](Signal::add_waker).
    #[doc(hidden)]
    pub fn remove_waker(&self, key: WakerKey) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.wakers.retain(|(k, _)| *k != key.0);
    }

    /// Blocks on the real (OS) clock until the signal is raised or `deadline`
    /// (an [`Instant`]) passes. Used by [`SystemClock`].
    fn wait_real(&self, deadline: Option<Instant>) -> WaitOutcome {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.raised {
                return WaitOutcome::Signalled;
            }
            match deadline {
                None => st = self.inner.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return WaitOutcome::DeadlineReached;
                    }
                    st = self.inner.cv.wait_timeout(st, d - now).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
        }
    }
}

impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Signal").field("raised", &self.is_raised()).finish()
    }
}

// ---------------------------------------------------------------------------
// Clock trait
// ---------------------------------------------------------------------------

/// Why a [`Clock::wait_until`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    /// The deadline was reached (or had already passed).
    DeadlineReached,
    /// The signal was (or already had been) raised. Takes precedence when both
    /// hold.
    Signalled,
}

/// Errors from [`Clock::set_system_time`].
#[derive(Debug, thiserror::Error)]
pub enum ClockError {
    /// The OS refused (`EPERM`: missing `CAP_SYS_TIME`, `EINVAL`, …).
    #[error("setting the system clock failed: {0}")]
    Os(#[from] std::io::Error),
    /// The requested time is implausible (before 2020-01-01 or after 2100).
    #[error("implausible wall time {0}")]
    Implausible(EpochMs),
}

/// Earliest wall time [`Clock::set_system_time`] accepts: 2020-01-01T00:00:00Z.
pub const MIN_PLAUSIBLE_WALL: EpochMs = EpochMs(1_577_836_800_000);
/// Latest wall time [`Clock::set_system_time`] accepts: 2100-01-01T00:00:00Z.
pub const MAX_PLAUSIBLE_WALL: EpochMs = EpochMs(4_102_444_800_000);

/// The source of time for every component.
///
/// Implementations: [`SystemClock`] (real) and [`VirtualClock`] (tests,
/// simulator). Shared as `Arc<dyn Clock>`; all methods take `&self` and are
/// safe to call from any thread.
pub trait Clock: Send + Sync + fmt::Debug + 'static {
    /// Current monotonic time. Never decreases.
    fn now(&self) -> MonoTime;

    /// Current wall time (may jump; untrusted until confirmed, §5.5).
    fn wall(&self) -> EpochMs;

    /// Blocks the calling thread until `deadline` is reached or `signal` is
    /// raised, whichever comes first.
    ///
    /// * `deadline = None` waits for the signal only.
    /// * `signal = None` is a plain sleep.
    /// * With neither, returns `DeadlineReached` immediately (and is a bug in
    ///   the caller; debug builds may panic).
    /// * A deadline in the past, or an already-raised signal, returns at once.
    /// * Spurious early returns do not happen: the outcome is accurate.
    /// * The signal is **not** cleared; call [`Signal::take`] if needed.
    ///
    /// On a [`VirtualClock`], this is the only blocking primitive that counts
    /// as "blocked" for auto-advance.
    fn wait_until(&self, deadline: Option<MonoTime>, signal: Option<&Signal>) -> WaitOutcome;

    /// Sleeps for `d` (uninterruptible). Equivalent to
    /// `wait_until(Some(now + d), None)`.
    fn sleep(&self, d: Duration) {
        let deadline = self.now() + d;
        self.wait_until(Some(deadline), None);
    }

    /// Sets the wall clock (`CLOCK_REALTIME`) to `wall` (D14, §5.5).
    ///
    /// Monotonic time is unaffected. On [`SystemClock`] this calls
    /// `clock_settime` and needs `CAP_SYS_TIME` (the supervisor runs as root);
    /// it does not touch `systemd-timesyncd`. Rejects times outside
    /// [`MIN_PLAUSIBLE_WALL`]..[`MAX_PLAUSIBLE_WALL`]. On [`VirtualClock`] it
    /// just shifts the simulated wall time.
    fn set_system_time(&self, wall: EpochMs) -> Result<(), ClockError>;

    /// `true` for simulated clocks. Lets code skip real-time-only checks
    /// (e.g. reading `NTPSynchronized`) in simulations.
    fn is_virtual(&self) -> bool {
        false
    }

    /// Registers the **current thread** as a virtual-time participant for as
    /// long as the returned guard lives (see [`VirtualClock`]). Generic code
    /// (script threads, HAL-core executors) calls this unconditionally at
    /// thread start; on [`SystemClock`] it is a no-op.
    fn participant(&self, name: &str) -> Participant {
        let _ = name;
        Participant::none()
    }

    /// Takes a guard that prevents virtual time from auto-advancing while it
    /// lives (see [`VirtualClock`]). No-op on [`SystemClock`].
    fn hold(&self) -> Hold {
        Hold::none()
    }
}

/// Registration of the current thread as a virtual-time participant
/// ([`Clock::participant`]). Deregisters on drop. Not `Send`: it belongs to
/// the thread that created it.
pub struct Participant {
    _guard: Option<Box<dyn std::any::Any>>,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Participant {
    /// A no-op registration (real clocks).
    pub fn none() -> Self {
        Participant { _guard: None, _not_send: std::marker::PhantomData }
    }

    /// For clock implementations: wraps a guard whose `Drop` deregisters.
    #[doc(hidden)]
    pub fn from_guard(guard: Box<dyn std::any::Any>) -> Self {
        Participant { _guard: Some(guard), _not_send: std::marker::PhantomData }
    }
}

impl fmt::Debug for Participant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Participant").field("virtual", &self._guard.is_some()).finish()
    }
}

/// Prevents virtual-time auto-advance while alive ([`Clock::hold`]). `Send`,
/// so it can travel with a request to another thread and be dropped there
/// when the work is done.
pub struct Hold {
    _guard: Option<Box<dyn std::any::Any + Send>>,
}

impl Hold {
    /// A no-op hold (real clocks).
    pub fn none() -> Self {
        Hold { _guard: None }
    }

    /// For clock implementations: wraps a guard whose `Drop` releases.
    #[doc(hidden)]
    pub fn from_guard(guard: Box<dyn std::any::Any + Send>) -> Self {
        Hold { _guard: Some(guard) }
    }
}

impl fmt::Debug for Hold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hold").field("virtual", &self._guard.is_some()).finish()
    }
}

// ---------------------------------------------------------------------------
// SystemClock
// ---------------------------------------------------------------------------

fn process_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// The real clock: `CLOCK_MONOTONIC` (via [`Instant`]) and `CLOCK_REALTIME`.
///
/// All instances share one process-wide monotonic origin.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl SystemClock {
    /// A shareable handle.
    pub fn shared() -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn to_instant(t: MonoTime) -> Instant {
        process_origin() + t.since_origin()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> MonoTime {
        let d = Instant::now().saturating_duration_since(process_origin());
        MonoTime::from_nanos(d.as_nanos().min(u64::MAX as u128) as u64)
    }

    fn wall(&self) -> EpochMs {
        EpochMs::from_system_time(SystemTime::now())
    }

    fn wait_until(&self, deadline: Option<MonoTime>, signal: Option<&Signal>) -> WaitOutcome {
        let deadline_i = deadline.map(Self::to_instant);
        match signal {
            Some(s) => s.wait_real(deadline_i),
            None => {
                let Some(d) = deadline_i else {
                    debug_assert!(false, "wait_until without deadline and signal");
                    return WaitOutcome::DeadlineReached;
                };
                loop {
                    let now = Instant::now();
                    if now >= d {
                        return WaitOutcome::DeadlineReached;
                    }
                    std::thread::sleep(d - now);
                }
            }
        }
    }

    fn set_system_time(&self, wall: EpochMs) -> Result<(), ClockError> {
        if wall < MIN_PLAUSIBLE_WALL || wall > MAX_PLAUSIBLE_WALL {
            return Err(ClockError::Implausible(wall));
        }
        let ts = libc::timespec {
            tv_sec: (wall.0.div_euclid(1000)) as libc::time_t,
            tv_nsec: (wall.0.rem_euclid(1000) * 1_000_000) as libc::c_long,
        };
        // SAFETY: plain syscall with a valid, initialised timespec.
        let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
        if rc == 0 { Ok(()) } else { Err(ClockError::Os(std::io::Error::last_os_error())) }
    }
}

// ---------------------------------------------------------------------------
// VirtualClock (interface; implementation: WP 2.3)
// ---------------------------------------------------------------------------

/// A deterministic simulated clock (WP 2.3 implements it; the interface is
/// fixed here).
///
/// # Time model
/// * Monotonic time starts at [`MonoTime::ZERO`]; wall time starts at the
///   `start_wall` given to [`VirtualClock::new`] and moves in lock-step
///   (plus any shift from `set_system_time`).
/// * Time only moves through [`advance`](VirtualClock::advance) /
///   [`advance_to`](VirtualClock::advance_to), or through auto-advance.
/// * Waiters whose deadline is reached are woken in deadline order; waiters
///   with equal deadlines are woken in the order they started waiting.
///
/// # Auto-advance ("advance when all participants are blocked", §5.4.4)
/// With [`set_auto_advance(true)`](VirtualClock::set_auto_advance), the clock
/// jumps to the earliest pending deadline as soon as **all** of these hold:
/// 1. at least one [`Participant`] is registered;
/// 2. every registered participant thread is inside
///    [`Clock::wait_until`] on this clock (that is "blocked");
/// 3. no [`Hold`] is alive;
/// 4. at least one waiter (participant or not) has a deadline.
///
/// If 1–3 hold but no waiter has a deadline, the simulation is deadlocked:
/// the clock records it ([`VirtualClock::is_stalled`]) and does nothing.
///
/// A participant woken by a deadline or by a [`Signal`] is marked running
/// *by the waker, atomically*, so no advance can slip in between "woken" and
/// "running".
///
/// # Rules for code running on virtual time
/// * Every thread that does simulated work (script threads, simulator
///   executors, the HAL-core safety thread when run on virtual time) registers
///   as a participant for its whole life.
/// * Participants block **only** through [`Clock::wait_until`] (using a
///   [`Signal`] for hand-offs between threads), never on bare channels,
///   condvars or `std::thread::sleep` — otherwise time could advance while
///   they are logically busy. Where that is impossible (e.g. a blocking call
///   into a component that is not virtual-time aware), cover the work with a
///   [`Hold`].
/// * Hand-off pattern: the sender enqueues, then raises the receiver's
///   `Signal`, then waits on its own reply `Signal`. Because raising marks the
///   receiver running before the sender starts waiting, the clock never sees
///   "everyone blocked" during the hand-off.
pub struct VirtualClock {
    _private: (),
}

impl fmt::Debug for VirtualClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualClock").finish_non_exhaustive()
    }
}

const WP23: &str = "VirtualClock is implemented in WP 2.3";

impl VirtualClock {
    /// A new virtual clock at monotonic zero and wall time `start_wall`, with
    /// auto-advance off.
    pub fn new(start_wall: EpochMs) -> Arc<VirtualClock> {
        let _ = start_wall;
        todo!("{WP23}")
    }

    /// Advances time by `d`, waking every waiter whose deadline is reached,
    /// in deadline order. Returns when all woken participants are blocked
    /// again (so a test can assert on their effects deterministically), or
    /// immediately if there are no participants.
    pub fn advance(&self, d: Duration) {
        let _ = d;
        todo!("{WP23}")
    }

    /// Advances to `t` (no-op if `t` is not in the future). Same semantics as
    /// [`advance`](VirtualClock::advance).
    pub fn advance_to(&self, t: MonoTime) {
        let _ = t;
        todo!("{WP23}")
    }

    /// Turns auto-advance on or off (see the type docs).
    pub fn set_auto_advance(&self, on: bool) {
        let _ = on;
        todo!("{WP23}")
    }

    /// Runs auto-advance until simulated time reaches `t` or the simulation
    /// stalls, then turns auto-advance off. Returns the reached time.
    pub fn run_until(&self, t: MonoTime) -> MonoTime {
        let _ = t;
        todo!("{WP23}")
    }

    /// Whether auto-advance found every participant blocked with no deadline
    /// pending (a deadlock in the simulated system).
    pub fn is_stalled(&self) -> bool {
        todo!("{WP23}")
    }
}

impl Clock for VirtualClock {
    fn now(&self) -> MonoTime {
        todo!("{WP23}")
    }
    fn wall(&self) -> EpochMs {
        todo!("{WP23}")
    }
    fn wait_until(&self, deadline: Option<MonoTime>, signal: Option<&Signal>) -> WaitOutcome {
        let _ = (deadline, signal);
        todo!("{WP23}")
    }
    fn set_system_time(&self, wall: EpochMs) -> Result<(), ClockError> {
        let _ = wall;
        todo!("{WP23}")
    }
    fn is_virtual(&self) -> bool {
        true
    }
    fn participant(&self, name: &str) -> Participant {
        let _ = name;
        todo!("{WP23}")
    }
    fn hold(&self) -> Hold {
        todo!("{WP23}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_ms_serialises_as_integer() {
        assert_eq!(serde_json::to_string(&EpochMs(1765180800123)).unwrap(), "1765180800123");
        let t: EpochMs = serde_json::from_str("42").unwrap();
        assert_eq!(t, EpochMs(42));
    }

    #[test]
    fn mono_time_arithmetic_saturates() {
        let a = MonoTime::from_nanos(5);
        let b = MonoTime::from_nanos(10);
        assert_eq!(a - b, Duration::ZERO);
        assert_eq!(b - a, Duration::from_nanos(5));
        assert_eq!(MonoTime::from_nanos(u64::MAX) + Duration::from_secs(1), MonoTime::from_nanos(u64::MAX));
    }

    #[test]
    fn system_clock_sleep_and_signal() {
        let c = SystemClock;
        let t0 = c.now();
        assert_eq!(c.wait_until(Some(t0 + Duration::from_millis(20)), None), WaitOutcome::DeadlineReached);
        assert!(c.now() - t0 >= Duration::from_millis(20));

        let s = Signal::new();
        let s2 = s.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            s2.raise();
        });
        let t1 = c.now();
        assert_eq!(c.wait_until(Some(t1 + Duration::from_secs(10)), Some(&s)), WaitOutcome::Signalled);
        assert!(c.now() - t1 < Duration::from_secs(5));
        h.join().unwrap();
        // Level-triggered: still raised until taken.
        assert_eq!(c.wait_until(None, Some(&s)), WaitOutcome::Signalled);
        assert!(s.take());
        assert!(!s.is_raised());
    }

    #[test]
    fn set_system_time_rejects_implausible() {
        assert!(matches!(SystemClock.set_system_time(EpochMs(0)), Err(ClockError::Implausible(_))));
    }
}
