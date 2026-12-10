//! `chibio-hal-diag`: on-device diagnostics of the real backend, see `linux`.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("chibio-hal-diag needs the device")
}
