#!/usr/bin/env python3
"""Passive watchdog-pin timing sampler (WP 6.1; runs ON the device).

Polls /sys/class/gpio/gpio45/value (read only; the HAL owns the pin) every
~1 ms for <seconds> and reports the high/low pulse widths and the period
distribution (legacy timing: high 50 ms, low 150 ms). The resolution is the
polling interval plus scheduling latency of this script itself, so the numbers
are an upper bound of the HAL's jitter.

usage: wdjitter.py <seconds>
"""
import sys, time

SECS = float(sys.argv[1])
f = open("/sys/class/gpio/gpio45/value", "rb", buffering=0)


def read():
    f.seek(0)
    return f.read(1) == b"1"


edges = []
last = read()
end = time.monotonic() + SECS
maxgap = 0.0
prev = time.monotonic()
while True:
    now = time.monotonic()
    if now > end:
        break
    maxgap = max(maxgap, now - prev)
    prev = now
    v = read()
    if v != last:
        edges.append((now, v))
        last = v
    time.sleep(0.001)

highs, lows, periods = [], [], []
for (t0, v0), (t1, v1) in zip(edges, edges[1:]):
    (highs if v0 else lows).append((t1 - t0) * 1000)
rises = [t for t, v in edges if v]
periods = [(b - a) * 1000 for a, b in zip(rises, rises[1:])]


def summ(name, xs):
    if not xs:
        print("%s: none" % name)
        return
    xs = sorted(xs)
    p = lambda q: xs[min(len(xs) - 1, int(q * len(xs)))]
    print("%s: n=%d min=%.1f p50=%.1f p99=%.1f max=%.1f ms" % (name, len(xs), xs[0], p(0.5), p(0.99), xs[-1]))


summ("high", highs)
summ("low", lows)
summ("period", periods)
print("sampler max loop gap: %.1f ms" % (maxgap * 1000))
