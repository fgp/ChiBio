//! Child processes: spawning, adopting survivors of an earlier supervisor,
//! exit detection, signals, back-off.
//!
//! Children run in their own process group, so a Ctrl-C in the terminal
//! reaches only the supervisor, which then stops them in order (reactors
//! first, then the HAL). If the supervisor dies, its children keep running;
//! a new supervisor finds them by their sockets and **adopts** them
//! ([`Proc::Adopted`]): it cannot `wait` for them, so it watches
//! the process table (`/proc/<pid>/stat` on Linux: gone, zombie, or a
//! different start time = exited).

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A running child.
pub enum Proc {
    /// Spawned by this supervisor.
    Owned(Child),
    /// Found running at start-up (spawned by an earlier supervisor).
    Adopted { pid: u32, start_time: Option<u64> },
}

pub use sys::{proc_cmdline, socket_peer_pid};
use sys::proc_stat;

fn describe(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(c), _) => format!("exit code {c}"),
        (None, Some(s)) => format!("killed by signal {s}"),
        _ => format!("{status}"),
    }
}

impl Proc {
    /// Spawns `program args…` in its own process group, stdin from
    /// `/dev/null`, stdout/stderr inherited (journald in production),
    /// `NO_COLOR=1` (plain log lines).
    pub fn spawn(program: &Path, args: &[String]) -> std::io::Result<Proc> {
        let child = Command::new(program)
            .args(args)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()?;
        Ok(Proc::Owned(child))
    }

    /// Adopts a running process.
    pub fn adopt(pid: u32) -> Proc {
        Proc::Adopted {
            pid,
            start_time: proc_stat(pid).map(|s| s.1),
        }
    }

    pub fn pid(&self) -> u32 {
        match self {
            Proc::Owned(c) => c.id(),
            Proc::Adopted { pid, .. } => *pid,
        }
    }

    /// `Some(description)` once the process has exited (reaped for owned
    /// children).
    pub fn try_exited(&mut self) -> Option<String> {
        match self {
            Proc::Owned(c) => match c.try_wait() {
                Ok(Some(st)) => Some(describe(st)),
                Ok(None) => None,
                Err(e) => Some(format!("wait failed: {e}")),
            },
            Proc::Adopted { pid, start_time } => match proc_stat(*pid) {
                None => Some("exited (adopted; status unknown)".into()),
                Some(('Z', _)) => Some("exited (adopted zombie)".into()),
                Some((_, st)) if start_time.is_some_and(|s| s != st) => {
                    Some("exited (adopted; pid reused)".into())
                }
                Some(_) => None,
            },
        }
    }

    pub fn signal(&self, sig: libc::c_int) {
        let pid = self.pid() as libc::pid_t;
        if pid > 0 {
            // SAFETY: plain kill(2) on a pid we spawned or adopted.
            unsafe { libc::kill(pid, sig) };
        }
    }

    /// Polls for exit for up to `timeout`.
    pub fn wait_timeout(&mut self, timeout: Duration) -> Option<String> {
        let t0 = Instant::now();
        loop {
            if let Some(d) = self.try_exited() {
                return Some(d);
            }
            if t0.elapsed() >= timeout {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// SIGTERM, wait up to `grace`, then SIGKILL (and wait briefly).
    pub fn terminate(&mut self, grace: Duration) -> String {
        if let Some(d) = self.try_exited() {
            return d;
        }
        self.signal(libc::SIGTERM);
        if let Some(d) = self.wait_timeout(grace) {
            return d;
        }
        tracing::warn!(
            pid = self.pid(),
            "did not exit within {grace:?} after SIGTERM: SIGKILL"
        );
        self.kill()
    }

    /// SIGKILL and wait (up to 5 s).
    pub fn kill(&mut self) -> String {
        self.signal(libc::SIGKILL);
        self.wait_timeout(Duration::from_secs(5))
            .unwrap_or_else(|| "did not die after SIGKILL".into())
    }
}

/// Exponential back-off for respawns: 1 s, 2 s, 4 s, … up to `max`; reset
/// once a child has run for `stable`.
#[derive(Clone, Debug)]
pub struct Backoff {
    pub attempt: u32,
    pub max: Duration,
    pub stable: Duration,
}

impl Backoff {
    pub fn new(max: Duration) -> Self {
        Backoff {
            attempt: 0,
            max,
            stable: Duration::from_secs(60),
        }
    }

    /// The delay before the next spawn, given how long the child ran.
    pub fn next_delay(&mut self, ran_for: Duration) -> Duration {
        if ran_for >= self.stable {
            self.attempt = 0;
        }
        let d = Duration::from_secs(1u64 << self.attempt.min(16)).min(self.max);
        self.attempt += 1;
        d
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

/// Process queries on Linux.
#[cfg(target_os = "linux")]
mod sys {
    use std::path::Path;

    /// `(state, starttime)` from `/proc/<pid>/stat`.
    pub fn proc_stat(pid: u32) -> Option<(char, u64)> {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &s[s.rfind(')')? + 1..];
        let mut f = rest.split_whitespace();
        let state = f.next()?.chars().next()?;
        // fields after the state: ppid(4) … starttime is field 22 overall, i.e.
        // the 20th after the state.
        let start = f.nth(18)?.parse().ok()?;
        Some((state, start))
    }

    /// The command line of `pid` (arguments joined with spaces).
    pub fn proc_cmdline(pid: u32) -> Option<String> {
        let b = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(
            b.split(|c| *c == 0)
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// The pid of the process serving the Unix socket `path` (`SO_PEERCRED`).
    pub fn socket_peer_pid(path: &Path) -> Option<u32> {
        use std::os::fd::AsRawFd;
        let s = std::os::unix::net::UnixStream::connect(path).ok()?;
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: getsockopt with a correctly sized ucred buffer.
        let r = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (r == 0 && cred.pid > 0).then_some(cred.pid as u32)
    }
}

/// Process queries on macOS (for development; production runs on Linux).
#[cfg(target_os = "macos")]
mod sys {
    use std::path::Path;

    /// `(state, start time)` of `pid`, or `None` if it is gone or a zombie.
    /// The state is `Z` for a process that is about to become a zombie.
    pub fn proc_stat(pid: u32) -> Option<(char, u64)> {
        // SAFETY: proc_bsdinfo is plain data, for which all zeros is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: proc_pidinfo with a buffer of the size passed.
        let n = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if n != size {
            return None;
        }
        let state = if info.pbi_status == libc::SZOMB { 'Z' } else { 'R' };
        Some((state, info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec))
    }

    /// The command line of `pid` (arguments joined with spaces).
    pub fn proc_cmdline(pid: u32) -> Option<String> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut sysctl = |buf: *mut libc::c_void, len: &mut usize| {
            // SAFETY: sysctl with a valid mib; `buf` is null (only the size
            // is wanted) or has `len` bytes.
            let r = unsafe {
                libc::sysctl(mib.as_mut_ptr(), 3, buf, len, std::ptr::null_mut(), 0)
            };
            (r == 0).then_some(())
        };
        let mut len = 0;
        sysctl(std::ptr::null_mut(), &mut len)?;
        let mut buf = vec![0u8; len];
        sysctl(buf.as_mut_ptr().cast(), &mut len)?;
        buf.truncate(len);
        // argc, the path of the executable, NULs, the arguments, the environment.
        let (argc, rest) = buf.split_first_chunk::<4>()?;
        let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
        let path_end = rest.iter().position(|c| *c == 0)?;
        let args = &rest[path_end..];
        let args = &args[args.iter().position(|c| *c != 0)?..];
        Some(
            args.split(|c| *c == 0)
                .take(argc)
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// The pid of the process serving the Unix socket `path` (`LOCAL_PEERPID`).
    pub fn socket_peer_pid(path: &Path) -> Option<u32> {
        use std::os::fd::AsRawFd;
        let s = std::os::unix::net::UnixStream::connect(path).ok()?;
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: getsockopt with a correctly sized pid_t buffer.
        let r = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            )
        };
        (r == 0 && pid > 0).then_some(pid as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_resets() {
        let mut b = Backoff::new(Duration::from_secs(10));
        let short = Duration::from_secs(1);
        let v: Vec<u64> = (0..6).map(|_| b.next_delay(short).as_secs()).collect();
        assert_eq!(v, [1, 2, 4, 8, 10, 10]);
        assert_eq!(b.next_delay(Duration::from_secs(61)).as_secs(), 1);
    }

    #[test]
    fn owned_and_adopted_exit_detection() {
        let mut p = Proc::spawn(Path::new("/bin/sleep"), &["30".into()]).unwrap();
        assert!(p.try_exited().is_none());
        let mut a = Proc::adopt(p.pid());
        assert!(a.try_exited().is_none());
        // (right after the fork the child may not have exec'd yet)
        let t0 = Instant::now();
        while !proc_cmdline(p.pid())
            .unwrap_or_default()
            .contains("sleep 30")
        {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(p.terminate(Duration::from_secs(5)).contains("signal 15"));
        assert!(a.try_exited().is_some());
    }

    #[test]
    fn peer_pid_of_a_socket() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s.sock");
        let _l = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(socket_peer_pid(&path), Some(std::process::id()));
        assert_eq!(socket_peer_pid(&d.path().join("none")), None);
    }
}
