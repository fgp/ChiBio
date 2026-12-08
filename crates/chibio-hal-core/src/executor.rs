//! Per-slot executors (REFACTORING.md §5.2.2).
//!
//! One thread per slot owns that slot's [`SlotBackend`] and runs jobs from a
//! FIFO queue, one at a time, so operations on a reactor are atomic with
//! respect to each other. Safety jobs (safe-off, interlock reads) are pushed
//! to the **front** of the queue. The thread blocks only through
//! [`Clock::wait_until`] and registers as a virtual-time participant.
//!
//! A panicking job is caught; its reply is dropped (→ `Unavailable`) and the
//! executor carries on.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chibio_api::Slot;
use chibio_api::backend::SlotBackend;
use chibio_api::hal::ExecutorStatus;
use chibio_clock::{Clock, MonoTime, Signal};

/// A unit of work for one slot.
pub(crate) type Job<S> = Box<dyn FnOnce(&mut S) + Send + 'static>;

struct Queued<S> {
    name: &'static str,
    job: Job<S>,
}

struct ExecState<S> {
    queue: VecDeque<Queued<S>>,
    current: Option<(&'static str, MonoTime)>,
    stopped: bool,
}

/// The shared side of an executor (the thread owns the backend).
pub(crate) struct Exec<S> {
    pub(crate) slot: Slot,
    state: Mutex<ExecState<S>>,
    signal: Signal,
}

impl<S: SlotBackend> Exec<S> {
    pub(crate) fn new(slot: Slot) -> Arc<Self> {
        Arc::new(Exec {
            slot,
            state: Mutex::new(ExecState {
                queue: VecDeque::new(),
                current: None,
                stopped: false,
            }),
            signal: Signal::new(),
        })
    }

    /// Queues a job (at the front for safety work). Returns `false` (and
    /// drops the job, which answers its reply with `Unavailable`) if the
    /// executor has stopped.
    pub(crate) fn push(&self, name: &'static str, front: bool, job: Job<S>) -> bool {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.stopped {
                drop(st);
                drop(job);
                return false;
            }
            let q = Queued { name, job };
            if front {
                st.queue.push_front(q)
            } else {
                st.queue.push_back(q)
            }
        }
        self.signal.raise();
        true
    }

    /// Stops the executor: queued jobs are dropped (their callers get
    /// `Unavailable`), the thread exits after the current job.
    pub(crate) fn stop(&self) {
        let dropped: Vec<_> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stopped = true;
            st.queue.drain(..).collect()
        };
        drop(dropped);
        self.signal.raise();
    }

    pub(crate) fn status(&self, now: MonoTime, stuck_after: Duration) -> ExecutorStatus {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (current_op, busy_for) = match st.current {
            Some((n, since)) => (Some(n.to_string()), now - since),
            None => (None, Duration::ZERO),
        };
        ExecutorStatus {
            slot: self.slot,
            current_op,
            busy_for,
            queue_len: st.queue.len() as u32,
            stuck: busy_for > stuck_after,
        }
    }

    /// The executor thread's main loop.
    pub(crate) fn run(self: Arc<Self>, mut backend: S, clock: Arc<dyn Clock>) {
        let _p = clock.participant(&format!("hal-exec-{}", self.slot));
        loop {
            self.signal.take();
            loop {
                let next = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.stopped {
                        return;
                    }
                    let q = st.queue.pop_front();
                    if let Some(q) = &q {
                        st.current = Some((q.name, clock.now()));
                    }
                    q
                };
                let Some(q) = next else { break };
                let name = q.name;
                let job = q.job;
                if catch_unwind(AssertUnwindSafe(|| job(&mut backend))).is_err() {
                    tracing::error!(slot = %self.slot, op = name, "HAL executor job panicked");
                }
                self.state.lock().unwrap_or_else(|e| e.into_inner()).current = None;
            }
            clock.wait_until(None, Some(&self.signal));
        }
    }
}
