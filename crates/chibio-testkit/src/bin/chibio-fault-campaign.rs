//! `chibio-fault-campaign`: runs the device scenario sets of
//! docs/FAULT-TEST-PLAN.md §6.3 against a running stack, under the guard.
//!
//! ```text
//! chibio-fault-campaign --list [--set device-h0,device-h1]
//! chibio-fault-campaign --set device-h0 --dry-run  ...   # default: plans only, never attaches
//! chibio-fault-campaign --set device-h0,device-h1 --execute --state-dir D --report-dir R
//! ```
//!
//! It refuses to run unless the HAL reports the test safety profile (and the
//! backend the set needs) and a live `chibio-fault-guard` heartbeat is in
//! `--state-dir`. Exit status: 0 all scenarios passed, 1 some failed, 2
//! refused (a rule of F8 does not hold), 3 the guard tripped.
//!
//! The scenario bodies (stack set-up, named hooks and checks) need the
//! process rig of FT-7: until `StackRig` is wired in (see
//! `chibio_testkit::device`), they are reported as unwired.

use std::path::PathBuf;

use chibio_testkit::device::{self, Abort, Campaign, Config, Mode, RpcRig, Set};
use chibio_testkit::strace::{self, Tools};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Device fault campaign runner (docs/FAULT-TEST-PLAN.md, FT-8)")]
struct Cli {
    /// Sets to run: device-sim, device-h0, device-h2, device-h1 (comma separated;
    /// run in that order, H2 before H1).
    #[arg(long, default_value = "device-h0")]
    set: String,
    /// List the scenarios of the sets and exit.
    #[arg(long)]
    list: bool,
    /// Plan only: validate every `strace` step against F1/F2/F4 and print the
    /// commands; on the real backend nothing else runs either. This is the default.
    #[arg(long, conflicts_with = "execute")]
    dry_run: bool,
    /// Really attach `strace`, send signals and run the steps.
    #[arg(long)]
    execute: bool,
    /// Socket directory of the HAL.
    #[arg(long, default_value = "/tmp/chibio")]
    socket_dir: PathBuf,
    /// Directory shared with `chibio-fault-guard`.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Where `fault-report.md` / `.jsonl` are written.
    #[arg(long, default_value = "fault-campaign-report")]
    report_dir: PathBuf,
    /// Only scenarios whose name contains this.
    #[arg(long)]
    only: Option<String>,
    /// The file `strace -P` traces (the device's I2C bus).
    #[arg(long, default_value = strace::I2C_PATH)]
    trace_path: PathBuf,
}

fn main() {
    let cli = Cli::parse();
    let sets = match Set::parse_list(&cli.set) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if cli.list {
        for s in &sets {
            for l in device::describe(*s) {
                println!("{l}");
            }
        }
        return;
    }
    let state_dir = cli.state_dir.clone().unwrap_or_else(|| cli.socket_dir.join("fault-state"));
    let mode = if cli.execute { Mode::Execute } else { Mode::DryRun };
    if mode == Mode::Execute {
        if let Err(e) = strace::check_strace_installed("strace") {
            eprintln!("refused: {e}");
            std::process::exit(2);
        }
    }
    let cfg = Config {
        mode,
        tools: Tools { trace_path: cli.trace_path.clone(), ..Tools::default() },
        state_dir,
        only: cli.only.clone(),
        report_dir: cli.report_dir.clone(),
        check_all_strace: true,
    };
    // TODO(FT-7): construct the StackRig adapter here and pass it instead of the RPC-only rig.
    let mut rig = RpcRig::new(&cli.socket_dir);
    let mut campaign = Campaign::new(cfg, &mut rig);
    let res = campaign.run_sets(&sets);
    let report = campaign.report.clone();
    print!("{}", report.to_markdown());
    match res {
        Err(Abort::Tripped(r)) => {
            eprintln!("GUARD TRIPPED: {r}");
            std::process::exit(3);
        }
        Err(Abort::Refused(r)) => {
            eprintln!("refused: {r}");
            std::process::exit(2);
        }
        Ok(()) => std::process::exit(if report.all_passed() { 0 } else { 1 }),
    }
}
