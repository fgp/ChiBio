//! `chibio-hal` — owns `/dev/i2c-2` and the GPIOs (WP 2.2 drivers, WP 4.1
//! wiring). Placeholder until then: prints its version and exits.

fn main() {
    println!(
        "chibio-hal {} ({}-{}): not implemented yet (WP 2.2 / 4.1)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS
    );
}
