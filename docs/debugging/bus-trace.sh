#!/usr/bin/env bash
# Traces the reactors' I2C bus on the device with the kernel's own
# instrumentation (ftrace) and streams the trace to this computer.
#
#   docs/debugging/bus-trace.sh FILE.gz      # until Ctrl-C (or SIGTERM)
#
# Nothing is written to the device's disk, and nothing stays after it ends:
# it uses a trace instance and kernel probes of its own and removes both.
#
# What is recorded, with the monotonic clock in seconds:
#   smbus_* / i2c_*   every transfer of bus 2: address, register, data, result
#   gpio_value        writes to the watchdog (45), multiplexer RESET (47) and
#                     D-latch (27) pins, and any change of pin direction
#   cb_*              the I2C driver's internals: failed transfers, failed waits
#                     for a free bus (ret -110 = busy), controller reset and
#                     re-initialisation, bus recovery, SCL/SDA as read by it
#   console           the kernel's messages (e.g. "controller timed out")
#   signal_generate   STOP/CONT/KILL/TERM sent to chibio processes
#   tracing_mark_write  the wall clock (UTC), every 10 s, to match the logs
#
# Read it with: zcat FILE.gz
set -euo pipefail
OUT="${1:?usage: docs/debugging/bus-trace.sh FILE.gz}"
HOST="${CHIBIO_HOST:-chibio}"

# The writer outlives an interrupt, so that the end of the trace is kept.
mkdir -p "$(dirname "$OUT")"
exec > >(trap '' INT TERM HUP; exec gzip -c > "$OUT")
ssh -o BatchMode=yes -o ServerAliveInterval=15 "$HOST" bash -s <<'EOF' &
set -u
T=/sys/kernel/debug/tracing; I=$T/instances/chibio
P="cb_xfer_ret cb_wait_ret cb_reset cb_init cb_recover cb_recover_ret cb_scl cb_sda"
MARK=""
clean() {
    trap - EXIT HUP INT TERM PIPE
    [ -n "$MARK" ] && kill "$MARK" 2>/dev/null
    if [ -d "$I" ]; then echo 0 > $I/tracing_on; echo 0 > $I/events/enable; fi
    for p in $P; do [ -d $T/events/chibio/$p ] && echo "-:chibio/$p" >> $T/kprobe_events; done
    # The reader must be gone before the instance can be removed.
    [ -n "${CAT:-}" ] && kill "$CAT" 2>/dev/null; sleep 0.5
    [ -d "$I" ] && rmdir "$I"
}
[ -d "$I" ] && { echo "a bus trace is already running (or left over: $I)" >&2; exit 1; }
trap 'clean; exit 0' EXIT HUP INT TERM PIPE
mkdir "$I"
echo 4096 > $I/buffer_size_kb
echo mono > $I/trace_clock
probe() { echo "$1" >> $T/kprobe_events || echo "cannot set the probe: $1" >&2; }
probe 'r:chibio/cb_xfer_ret omap_i2c_xfer_common ret=$retval:s32'
probe 'r:chibio/cb_wait_ret omap_i2c_wait_for_bb ret=$retval:s32'
probe 'p:chibio/cb_reset omap_i2c_reset.part.0'
probe 'p:chibio/cb_init __omap_i2c_init'
probe 'p:chibio/cb_recover omap_i2c_recover_bus'
probe 'r:chibio/cb_recover_ret omap_i2c_recover_bus ret=$retval:s32'
probe 'r:chibio/cb_scl omap_i2c_get_scl ret=$retval:s32'
probe 'r:chibio/cb_sda omap_i2c_get_sda ret=$retval:s32'
for p in $P; do [ -d $I/events/chibio/$p ] && echo 1 > $I/events/chibio/$p/enable; done
# Successes say nothing (the transfer events show them).
echo 'ret != 0' > $I/events/chibio/cb_wait_ret/filter
echo 'ret < 0' > $I/events/chibio/cb_xfer_ret/filter
for g in i2c smbus; do
    for e in $I/events/$g/*/; do echo 'adapter_nr == 2' > $e/filter; echo 1 > $e/enable; done
done
for e in gpio_value gpio_direction; do
    f='gpio == 45 || gpio == 47 || gpio == 27'
    [ $e = gpio_value ] && f="($f) && get == 0"   # writes only
    echo "$f" > $I/events/gpio/$e/filter; echo 1 > $I/events/gpio/$e/enable
done
echo 1 > $I/events/printk/console/enable
echo 'comm ~ "chibio*" && (sig == 9 || sig == 15 || sig == 18 || sig == 19)' > $I/events/signal/signal_generate/filter
echo 1 > $I/events/signal/signal_generate/enable
( while echo "wall $(date -u +%FT%T.%NZ)" > $I/trace_marker; do sleep 10; done ) 2>/dev/null &
MARK=$!
cat $I/trace_pipe &
CAT=$!
wait $CAT
EOF
SSH=$!
trap 'kill $SSH 2>/dev/null || true' INT TERM HUP
wait $SSH || true
