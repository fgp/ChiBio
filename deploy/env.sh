# Common environment for the deploy scripts (sourced, not executed).
#
# * cargo-zigbuild lives in ~/.cargo/bin, which may not be on PATH.
# * zig is a snap whose lib directory is read-only; cargo-zigbuild needs a
#   writable copy (shared by all worktrees) in ~/.cargo/../.cache/chibio/zig-lib.

export PATH="$HOME/.cargo/bin:$PATH"
export CHIBIO_TARGET="${CHIBIO_TARGET:-armv7-unknown-linux-musleabihf}"
export ZIG_LIB_DIR="${ZIG_LIB_DIR:-$HOME/.cache/chibio/zig-lib}"

if [ ! -d "$ZIG_LIB_DIR" ]; then
    echo "creating writable zig lib copy in $ZIG_LIB_DIR (~185 MB)" >&2
    mkdir -p "$(dirname "$ZIG_LIB_DIR")"
    cp -r /snap/zig/current/lib "$ZIG_LIB_DIR.partial"
    mv "$ZIG_LIB_DIR.partial" "$ZIG_LIB_DIR"
fi

# Repository root (the directory containing this script's parent).
CHIBIO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export CHIBIO_ROOT

# Device defaults: host alias and the per-branch directory under /root/chibio/dev.
export CHIBIO_HOST="${CHIBIO_HOST:-chibio}"
chibio_branch() {
    git -C "$CHIBIO_ROOT" rev-parse --abbrev-ref HEAD
}
export CHIBIO_DEVICE_DIR="${CHIBIO_DEVICE_DIR:-/root/chibio/dev/$(chibio_branch)}"
