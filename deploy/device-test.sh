#!/usr/bin/env bash
# Cross-builds test binaries, copies them to the device and runs them there.
#
#   deploy/device-test.sh [cargo args...] [-- test-binary args...]
#   e.g.  deploy/device-test.sh -p chibio-api
#         deploy/device-test.sh -p chibio-hal -- --test-threads=1 fake_bus
#
# Binaries go to $CHIBIO_DEVICE_DIR/tests/ (default
# /root/chibio/dev/<branch>/tests/). Tests that touch I2C/GPIO must take the
# hardware lock themselves or be run under `flock /tmp/chibio-hw.lock`
# (CLAUDE.md); set CHIBIO_TEST_WRAP="flock -w 600 /tmp/chibio-hw.lock" to wrap
# every binary. Exit status: non-zero if any test binary failed.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
cd "$CHIBIO_ROOT"

cargo_args=()
test_args=()
while [ $# -gt 0 ]; do
    if [ "$1" = "--" ]; then shift; test_args=("$@"); break; fi
    cargo_args+=("$1"); shift
done

json="$(cargo zigbuild --tests --target "$CHIBIO_TARGET" --message-format=json "${cargo_args[@]}")"
mapfile -t exes < <(printf '%s\n' "$json" | grep -o '"executable":"[^"]*"' | sed 's/"executable":"\(.*\)"/\1/' | sort -u)
[ ${#exes[@]} -gt 0 ] || { echo "no test binaries built" >&2; exit 1; }

dest="$CHIBIO_DEVICE_DIR/tests"
case "$dest" in /root/chibio/*) ;; *) echo "refusing to use $dest" >&2; exit 2 ;; esac
ssh "$CHIBIO_HOST" "mkdir -p '$dest'"
scp -q "${exes[@]}" "$CHIBIO_HOST:$dest/"

wrap="${CHIBIO_TEST_WRAP:-}"
status=0
for e in "${exes[@]}"; do
    name="$(basename "$e")"
    echo "=== $name (on $CHIBIO_HOST)"
    # shellcheck disable=SC2029  # expand locally on purpose
    ssh "$CHIBIO_HOST" "cd '$dest' && $wrap './$name' ${test_args[*]:-}" || status=1
done
exit $status
