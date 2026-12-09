#!/bin/bash
# chibioctl load generator (WP 6.1; runs ON the device). <loops> parallel shell
# loops call chibioctl status / reactor vars / records / history / measure temps
# for both slots for <minutes>; every call's exit status and duration (ms) is
# appended to <out> as "<loop> <command> <rc> <ms>".
#
# usage: ctlload.sh <chibioctl> <socket-dir> <minutes> <loops> <out>
CTL="$1"; SOCK="$2"; MIN="$3"; LOOPS="$4"; OUT="$5"
: > "$OUT"
end=$(( $(date +%s) + MIN * 60 ))
run() {
    local l="$1"; shift
    local t0 rc t1
    t0=$(date +%s%N)
    "$CTL" --socket-dir "$SOCK" "$@" > /dev/null 2>> "$OUT.err"; rc=$?
    t1=$(date +%s%N)
    local IFS=_; echo "$l $* $rc $(( (t1 - t0) / 1000000 ))" >> "$OUT"
}
for l in $(seq 1 "$LOOPS"); do
    (
        while [ "$(date +%s)" -lt "$end" ]; do
            for d in M0 M2; do
                run "$l" status
                run "$l" reactor "$d" status
                run "$l" reactor "$d" vars
                run "$l" reactor "$d" records --limit 20
                run "$l" reactor "$d" history
                run "$l" reactor "$d" measure temps
            done
        done
    ) &
done
wait
