//! Embeds the frontend (`web/` at the repository root) into the binary:
//! generates `$OUT_DIR/web_assets.rs` with one `include_bytes!` per file.
//! No external crate, no build step for the frontend itself.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).expect("read web dir").map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            println!("cargo:rerun-if-changed={}", p.display());
            walk(&p, base, out);
        } else {
            println!("cargo:rerun-if-changed={}", p.display());
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            out.push((rel, p));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let web = manifest.join("../../web").canonicalize().expect("web/ at the repository root");
    println!("cargo:rerun-if-changed={}", web.display());
    let mut files = vec![];
    walk(&web, &web, &mut files);
    let mut src = String::from("/// Embedded frontend files: (path relative to `web/`, contents).\npub static ASSETS: &[(&str, &[u8])] = &[\n");
    for (rel, p) in files {
        writeln!(src, "    ({rel:?}, include_bytes!({:?})),", p.display().to_string()).unwrap();
    }
    src.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("web_assets.rs");
    std::fs::write(out, src).unwrap();
}
