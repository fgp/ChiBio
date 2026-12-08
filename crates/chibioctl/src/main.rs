//! `chibioctl` (WP 4.2). Placeholder: `chibioctl version` prints the version,
//! the target and the default safety profile (a smoke test that the
//! contracts crate links and runs on the device).

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "version".into());
    match cmd.as_str() {
        "version" | "--version" => {
            let safety = chibio_api::safety::SafetyConfig::default();
            println!(
                "chibioctl {} ({}-{}); default safety profile: {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::ARCH,
                std::env::consts::OS,
                serde_json::to_string(&safety.profile).unwrap_or_default()
            );
        }
        other => {
            eprintln!("chibioctl: unknown command {other:?} (only `version` exists until WP 4.2)");
            std::process::exit(2);
        }
    }
}
