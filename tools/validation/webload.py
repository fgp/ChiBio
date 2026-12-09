#!/usr/bin/env python3
"""Parallel web API load generator (WP 6.1; runs on any machine that reaches the device).

<threads> client threads loop over read-only /api/v1 and legacy calls for both
reactors (plus a manual temperature measurement and, every ~30 s per thread,
an OD measurement), for <minutes>. Prints per-endpoint counts, errors and
latency percentiles at the end.

usage: webload.py <base-url> <minutes> <threads> <device-id>...
"""
import json, sys, threading, time, urllib.request
from collections import defaultdict

BASE, MINUTES, THREADS, DEVS = sys.argv[1].rstrip("/"), float(sys.argv[2]), int(sys.argv[3]), sys.argv[4:]
lat = defaultdict(list)
err = defaultdict(int)
errsample = {}
lock = threading.Lock()


def call(name, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=data, method="GET" if body is None else "POST",
                                 headers={"Content-Type": "application/json"})
    t = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            r.read()
            ok = 200 <= r.status < 300
    except Exception as e:
        ok = False
        with lock:
            errsample.setdefault(name, str(e)[:200])
    dt = (time.monotonic() - t) * 1000
    with lock:
        lat[name].append(dt)
        if not ok:
            err[name] += 1


def worker(i):
    end = time.monotonic() + MINUTES * 60
    last_od = time.monotonic() - 30 + i * 5
    while time.monotonic() < end:
        for d in DEVS:
            call("reactors", "/api/v1/reactors")
            call("reactor", "/api/v1/reactors/%s" % d)
            call("variables", "/api/v1/reactors/%s/variables" % d)
            call("records", "/api/v1/reactors/%s/records?limit=50" % d)
            call("history", "/api/v1/reactors/%s/history" % d)
            call("health", "/api/v1/health")
            call("time", "/api/v1/time")
            call("getSysdata", "/getSysdata/")
            call("measure_temps", "/api/v1/reactors/%s/measure" % d, {"kind": "temperatures"})
            if time.monotonic() - last_od > 30:
                call("measure_od", "/api/v1/reactors/%s/measure" % d, {"kind": "od", "n": 1})
                last_od = time.monotonic()


ts = [threading.Thread(target=worker, args=(i,)) for i in range(THREADS)]
t0 = time.time()
for t in ts:
    t.start()
for t in ts:
    t.join()
print("duration %.0f s, %d threads" % (time.time() - t0, THREADS))
for name in sorted(lat):
    xs = sorted(lat[name])
    p = lambda q: xs[min(len(xs) - 1, int(q * len(xs)))]
    print("%-14s n=%6d err=%4d p50=%7.1f p95=%7.1f p99=%7.1f max=%7.1f ms %s" % (
        name, len(xs), err[name], p(.5), p(.95), p(.99), xs[-1], errsample.get(name, "")))
