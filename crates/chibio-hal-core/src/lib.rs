//! # chibio-hal-core (WP 2.2)
//!
//! The one implementation of the HAL logic, generic over
//! [`chibio_api::backend::Backend`], shared by the real hardware
//! (`chibio-hal`) and the simulator (`chibio-sim`). It will provide
//! `HalCore<B: Backend>` implementing `Controller`, `Reactor` (via handles)
//! and `HalAdmin` from `chibio_api::hal`, constructed from a backend, an
//! `Arc<dyn chibio_clock::Clock>` and a `chibio_api::hal::HalConfig`.
//!
//! Responsibilities (see the table in `chibio_api::backend` and
//! docs/SAFETY.md): routing by device ID and scanning; one executor thread
//! per slot; the safety thread (lease expiry, TTLs, stirrer spin-up steps,
//! pump stop timers, thermal-interlock reads); the envelope checks; spectrum
//! illumination and restore; the IR glitch filter; the fault state machine and
//! `boot_epoch`; watchdog timing and gating.
//!
//! On a virtual clock every thread this crate starts registers with
//! `Clock::participant` and blocks only through `Clock::wait_until`.
//!
//! Empty until WP 2.2.
