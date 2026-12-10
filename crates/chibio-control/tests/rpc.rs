//! The reactor process wiring over real RPC, in real time: a simulated HAL
//! (`HalCore<SimBackend>`, watchdog off) served on a Unix socket, the
//! coordinator using it through `HalClient`, and `ReactorControl` served
//! through `Served` and called with `ReactorClient` — as `chibio-reactor`
//! does it. Includes calls that reach the HAL from the RPC thread
//! (measurements), which must not run inside the tokio context.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chibio_api::control::{
    MeasureRequest, MeasureResult, ReactorControl, RecordQuery, RunConfig, RunState, ScriptSource,
    ScriptSpec,
};
use chibio_api::hal::{Controller, HalConfig, WatchdogConfig};
use chibio_api::ids::Slot;
use chibio_api::time::ClockTrust;
use chibio_api::vars::{Value, VarName};
use chibio_clock::{Clock, SystemClock};
use chibio_control::coordinator::trust::FixedTrust;
use chibio_control::coordinator::{Coordinator, CoordinatorConfig, Served};
use chibio_control::storage::{ExperimentStore, Io, Layout};
use chibio_hal_core::{HalCore, HalCoreOptions};
use chibio_rpc::client::{HalClient, ReactorClient};
use chibio_rpc::runtime::RpcRuntime;
use chibio_sim::SimBuilder;

const PROBE: &str = r#"
export("n", #{ default: 0, record: true });
on(every(1.0), "tick");
state.n = 0;
fn tick(info) { state.n += 1; probe.n = state.n; }
"#;

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn reactor_control_over_rpc_with_a_simulated_hal() {
    let dir = tempfile::tempdir().unwrap();
    let sock_dir = dir.path().join("sock");
    let data_dir = dir.path().join("data");
    let clock: Arc<dyn Clock> = SystemClock::shared();
    let sim = SimBuilder::new(clock.clone()).seed(3).first_n(1).build();
    sim.set_temp(Slot::M0, 25.0);
    let cfg = HalConfig {
        watchdog: WatchdogConfig {
            enabled: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let hal = Arc::new(
        HalCore::start(
            Arc::new(sim.clone()),
            clock.clone(),
            cfg,
            HalCoreOptions::default(),
        )
        .unwrap(),
    );
    let id = hal.devices().unwrap()[0].device_id.clone();
    let rt = RpcRuntime::new().unwrap();
    let hal_srv = chibio_rpc::server::serve_hal(
        &rt.handle(),
        chibio_rpc::sock::bind(&chibio_rpc::hal_socket(&sock_dir)).unwrap(),
        hal.clone(),
        hal.clone(),
    )
    .unwrap();

    let exps = ExperimentStore::new(Layout::new(&data_dir), Io::new(), clock.clone());
    let e = exps
        .create_experiment(
            "rpc",
            clock.wall(),
            ClockTrust::Synced,
            BTreeMap::new(),
        )
        .unwrap();
    exps.set_current(&e.folder, clock.wall()).unwrap();

    let hal_client: Arc<dyn Controller> = Arc::new(HalClient::with_runtime(
        chibio_rpc::hal_socket(&sock_dir),
        rt.handle(),
    ));
    let mut ccfg = CoordinatorConfig::new(id.clone(), &data_dir);
    ccfg.poll_interval = Duration::from_millis(100);
    let c = Coordinator::new(
        ccfg,
        clock.clone(),
        hal_client,
        FixedTrust::new(ClockTrust::Synced),
    )
    .unwrap();
    assert_eq!(c.join_current().unwrap().unwrap().folder, e.folder);
    let rsock = chibio_rpc::reactor_socket(&sock_dir, &id);
    let srv = chibio_rpc::server::serve_reactor(
        &rt.handle(),
        chibio_rpc::sock::bind(&rsock).unwrap(),
        Arc::new(Served(c.clone())),
    )
    .unwrap();
    let client = ReactorClient::with_runtime(&rsock, rt.handle());

    wait_for("idle", || {
        matches!(client.status().unwrap().run_state, RunState::Idle { .. })
    });
    client
        .join(RunConfig {
            scripts: vec![ScriptSpec {
                name: "probe".into(),
                source: ScriptSource::Inline { code: PROBE.into() },
            }],
        })
        .unwrap();
    assert_eq!(client.status().unwrap().run_state, RunState::Joined);
    client.activate_script("probe").unwrap();
    wait_for("three runs", || {
        c.store().get_f64("probe.n").unwrap_or(0.0) >= 3.0
    });

    // HAL-reaching calls from the RPC handler thread.
    let t = client.measure(MeasureRequest::Temperatures).unwrap();
    assert!(matches!(t, MeasureResult::Temperatures { temperatures } if temperatures.ir.is_some()));
    let od = client.measure(MeasureRequest::Od { n: 1 }).unwrap();
    assert!(matches!(od, MeasureResult::Od { raw, .. } if raw.is_finite()));
    let session = chibio_api::ids::ManualSession::new("rpc-test").unwrap();
    client
        .manual_set(&session, &VarName::new("hw.stir.level").unwrap(), Value::Float(0.5))
        .unwrap();
    wait_for("stirring", || {
        sim.output_level(Slot::M0, chibio_api::ids::Output::Stir)
            .unwrap_or(0.0)
            > 0.0
    });

    client.deactivate_all().unwrap();
    let page = client
        .records(RecordQuery {
            after_seq: 0,
            limit: 1000, ..Default::default()
        })
        .unwrap();
    assert!(page.records.len() >= 5);
    assert_eq!(page.last_seq, page.records.last().unwrap().seq);
    client.leave_experiment().unwrap();
    assert!(client.status().unwrap().experiment.is_none());

    srv.shutdown();
    c.shutdown();
    hal_srv.shutdown();
}
