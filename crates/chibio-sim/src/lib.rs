//! # chibio-sim (WP 2.3)
//!
//! The simulator: a `SimBackend` implementing
//! [`chibio_api::backend::Backend`] / `SlotBackend`, with physics running on a
//! `chibio_clock::Clock` (logistic growth, dilution from pump run time,
//! OD → transmission, first-order thermal model, fluorescence, LED-version
//! response) and fault injection (absent device, move to another slot,
//! duplicate or unreadable ID, fail the next N operations, hang an operation,
//! power-cycle). `SimController` = `chibio_hal_core::HalCore<SimBackend>`, so
//! leases, TTLs and the safety envelope are exactly those of the real HAL.
//!
//! Empty until WP 2.3.
