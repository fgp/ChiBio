//! `chibio-fault-guard`: the independent guard of a T3 fault campaign
//! (docs/FAULT-TEST-PLAN.md §5.2 F5). No bus access, no lock.
//!
//! Every 2 s it reads `info` and `temps` of every ready reactor from the HAL
//! and watches the runner's state file. On a trip it SIGKILLs the supervisor,
//! the reactors and then the HAL (the hardware watchdog then cuts power to
//! the reactors), checks that the watchdog pin is static for 3 s, writes
//! `trip.json` and exits with status 3. It restarts nothing.
//!
//! ```text
//! chibio-fault-guard --socket-dir /tmp/chibio --state-dir /tmp/chibio-fault
//!                    [--gpio-value /sys/class/gpio/gpio45/value]
//! ```

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use chibio_rpc::client::HalClient;
use chibio_testkit::guard::{self, Guard, GuardBeat, Killer, Poll, ProcKiller, StateDir, now_ms};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Independent safety guard of a device fault campaign")]
struct Cli {
    /// Socket directory of the HAL under test.
    #[arg(long, default_value = "/tmp/chibio")]
    socket_dir: PathBuf,
    /// Directory shared with the campaign runner (`runner.json`, `guard.json`, `trip.json`, `guard.log`).
    #[arg(long)]
    state_dir: PathBuf,
    /// The watchdog pin's sysfs value file, read-only (checked static for 3 s after a kill).
    #[arg(long)]
    gpio_value: Option<PathBuf>,
    /// Only kill processes whose command line contains this (default: the socket dir).
    #[arg(long)]
    cmdline_match: Option<String>,
    /// Poll interval in seconds.
    #[arg(long, default_value_t = 2.0)]
    poll_secs: f64,
}

fn main() {
    let cli = Cli::parse();
    let state = StateDir(cli.state_dir.clone());
    // A trip of an earlier run must not be mistaken for this one's; the operator removes it.
    if let Some(t) = state.read_trip() {
        eprintln!("chibio-fault-guard: {} exists from an earlier trip ({}); remove it first", state.trip_path().display(), t.reason);
        std::process::exit(2);
    }
    let start = now_ms();
    state.log(&format!("guard start pid {} socket {}", std::process::id(), cli.socket_dir.display()));
    let (tx, rx) = mpsc::channel::<Poll>();
    {
        let socket = cli.socket_dir.clone();
        let every = Duration::from_secs_f64(cli.poll_secs);
        // The poll runs on its own thread: a hung RPC must not stop the guard's own clock.
        std::thread::Builder::new()
            .name("guard-poll".into())
            .spawn(move || {
                let client = HalClient::new(chibio_rpc::hal_socket(&socket));
                loop {
                    let t0 = std::time::Instant::now();
                    if tx.send(guard::poll_hal(&client)).is_err() {
                        return;
                    }
                    std::thread::sleep(every.saturating_sub(t0.elapsed()));
                }
            })
            .expect("spawning the poll thread");
    }
    let mut killer = ProcKiller {
        proc_root: "/proc".into(),
        cmdline_match: Some(cli.cmdline_match.clone().unwrap_or_else(|| cli.socket_dir.display().to_string())),
        gpio_value: cli.gpio_value.clone(),
    };
    let mut g = Guard::new(start);
    let mut latest: Option<Poll> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(p) => {
                g.observe(&p);
                latest = Some(p);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let t = guard::trip(&state, &mut killer as &mut dyn Killer, "the guard's poll thread died".into());
                eprintln!("TRIP: {}", t.reason);
                std::process::exit(3);
            }
        }
        let now = now_ms();
        let _ = state.write_beat(&GuardBeat { heartbeat_ms: now, pid: std::process::id(), polls: g.polls, last_hal_ok_ms: g.last_hal_ok_ms(), ir: g.latest_ir.clone() });
        let runner = state.read_runner();
        if let Some(reason) = g.evaluate(now, latest.as_ref(), runner.as_ref()) {
            let t = guard::trip(&state, &mut killer as &mut dyn Killer, reason);
            eprintln!("TRIP: {} (killed: {:?}, gpio static: {:?})", t.reason, t.killed, t.gpio_static);
            std::process::exit(3);
        }
    }
}
