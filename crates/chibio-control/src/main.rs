//! `chibio-reactor --device <id>` — one process per present reactor
//! (WP 4.1). Placeholder until then: prints its version and exits.

fn main() {
    println!(
        "chibio-reactor {} ({}-{}): not implemented yet (WP 4.1)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS
    );
}
