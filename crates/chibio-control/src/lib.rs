//! # chibio-control (WP 2.4, 3.1, 3.2)
//!
//! Library behind the `chibio-reactor` binary: the device variable store and
//! raw adapters (WP 2.4), the Rhai script runtime (WP 3.1, docs/SCRIPTING.md),
//! the experiment coordinator, checkpoints, data packets and the CSV exporter
//! (WP 3.2, docs/STATE.md), and the in-process `ReactorControl`
//! implementation. The exporter is a library module so `chibio-supervisor`
//! can call it for `ControlService::export_csv`.
//!
//! Suggested module split (each owned by its WP): `store`, `adapters`,
//! `measure` (WP 2.4); `script` (WP 3.1); `coordinator`, `persist`, `packets`,
//! `export`, `api` (WP 3.2).
//!
//! Implemented so far: [`store`] and [`adapters`] (WP 2.4); [`storage`] (WP 3.2a:
//! the on-disk layer of `persist` / `packets` / `export`).
//! [`runtime`] (WP 3.1).

pub mod adapters;
pub mod coordinator;
pub mod runtime;
pub mod store;
pub mod storage;
