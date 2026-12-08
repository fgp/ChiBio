//! The hardware lock and the legacy-service check, shared by the HAL server
//! and the diagnostics (CLAUDE.md: any code touching the I2C bus or the GPIOs
//! on the device holds `flock /tmp/chibio-hw.lock`).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lock file every hardware user takes.
pub const HW_LOCK_PATH: &str = "/tmp/chibio-hw.lock";

/// Is the legacy `app.py` (or gunicorn serving it) running? It would drive
/// the same multiplexer, so nothing new may touch the bus meanwhile.
pub fn legacy_running() -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        std::fs::read(e.path().join("cmdline"))
            .map(|c| {
                let mut args = c.split(|b| *b == 0);
                let gunicorn = args.next().is_some_and(|a| a.windows(8).any(|w| w == b"gunicorn"));
                gunicorn || c.split(|b| *b == 0).any(|a| a.ends_with(b"app.py"))
            })
            .unwrap_or(false)
    })
}

/// A held `flock` on the hardware lock file; released when dropped (or when
/// the process exits).
#[derive(Debug)]
pub struct HwLock {
    _file: File,
    path: PathBuf,
}

impl HwLock {
    /// Takes the lock without waiting. `Err` of kind `WouldBlock` if another
    /// process holds it.
    pub fn try_acquire(path: &Path) -> io::Result<HwLock> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        // SAFETY: plain flock on an open fd.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            Ok(HwLock { _file: file, path: path.to_path_buf() })
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Takes the lock, retrying until `timeout`.
    pub fn acquire_wait(path: &Path, timeout: Duration) -> io::Result<HwLock> {
        let start = Instant::now();
        loop {
            match HwLock::try_acquire(path) {
                Ok(l) => return Ok(l),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
