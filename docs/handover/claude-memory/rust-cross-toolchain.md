---
name: rust-cross-toolchain
description: "How cross-compiling Rust for the Chi.Bio BeagleBone works on the dev machine (zigbuild, snap zig read-only lib workaround, PATH)"
metadata:
  type: reference
---

Dev machine (Ubuntu 24.04): rustup from the Ubuntu package (/usr/bin/cargo -> rustup), Rust 1.100.1, targets armv7-unknown-linux-musleabihf + armv7-unknown-linux-gnueabihf installed, zig 0.17.1 from snap, cargo-zigbuild 0.24.1 in ~/.cargo/bin.

Gotchas (found 2026-12-08):
- `~/.cargo/bin` is NOT on PATH in the agent shell → prefix commands with `PATH=$HOME/.cargo/bin:$PATH`.
- Snap zig's lib dir is read-only; cargo-zigbuild needs to write `lib/libc/glibc/sysdeps/arm/arm-features.h` there → fails with "Read-only file system". Workaround: copy `/snap/zig/<rev>/lib` (~185 MB) to a writable dir and set `ZIG_LIB_DIR` to it.

Verified: `cargo zigbuild --release --target armv7-unknown-linux-musleabihf` produces a static ARM binary (~4 MB with tarpc+tokio+rhai) that runs on the device; tarpc over Unix socket ≈0.5 ms/call on the BeagleBone (0.02 ms on x86). Related: [[chibio-device-access]].
