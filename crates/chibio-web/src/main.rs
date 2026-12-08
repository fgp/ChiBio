//! `chibio-web` (WP 5.1). Placeholder: prints its version and exits.

fn main() {
    println!(
        "chibio-web {} ({}-{}): not implemented yet (WP 5.1)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS
    );
}
