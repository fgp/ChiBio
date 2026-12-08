//! `chibio-supervisor` (WP 4.2). Placeholder: prints its version and exits.

fn main() {
    println!(
        "chibio-supervisor {} ({}-{}): not implemented yet (WP 4.2)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS
    );
}
