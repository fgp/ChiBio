//! # chibio-control (WP 2.4, 3.1, 3.2)
//!
//! Library behind the `chibio-reactor` binary: the device variable store and
//! raw adapters (WP 2.4), the Rhai script runtime (WP 3.1, docs/SCRIPTING.md),
//! the experiment coordinator, the experiment database and the CSV exporter
//! (WP 3.2, docs/STATE.md), and the in-process `ReactorControl`
//! implementation. The exporter is a library module so `chibio-supervisor`
//! can call it for `ControlService::export_csv`.
//!
//! Modules: [`store`] and [`adapters`] (WP 2.4); [`runtime`] (WP 3.1);
//! [`coordinator`] and [`storage`] (WP 3.2).

pub mod adapters;
pub mod coordinator;
pub mod runtime;
pub mod store;
pub mod storage;
