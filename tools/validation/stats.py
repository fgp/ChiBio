#!/usr/bin/env python3
"""Resource / growth sampler for device validation runs (WP 6.1; runs ON the device).

Every <interval> s, one JSON line on stdout: per chibio process RSS (kB), CPU
ticks, threads and fds; MemAvailable; load; eMMC sectors written
(/sys/block/mmcblk1/stat field 7); HAL bus/watchdog counters; the current
experiment's packet/checkpoint counts and bytes; and the sizes of the given
log files (to subtract them from the flash write volume).
Stops after <hours> or when /tmp/chibio-monitor.stop exists.

usage: stats.py <chibioctl> <socket-dir> <data-dir> <interval-s> <hours> [logfile...]
"""
import json, os, subprocess, sys, time

CTL, SOCK, DATA = sys.argv[1], sys.argv[2], sys.argv[3]
INTERVAL, HOURS = float(sys.argv[4]), float(sys.argv[5])
LOGS = sys.argv[6:]
NAMES = ("chibio-supervis", "chibio-hal", "chibio-reactor", "chibio-web")


def procs():
    out = []
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            with open("/proc/%s/stat" % pid) as f:
                st = f.read()
            comm = st[st.index("(") + 1:st.rindex(")")]
            if comm not in NAMES:
                continue
            fields = st[st.rindex(")") + 2:].split()
            ticks = int(fields[11]) + int(fields[12])
            rss = threads = 0
            with open("/proc/%s/status" % pid) as f:
                for line in f:
                    if line.startswith("VmRSS:"):
                        rss = int(line.split()[1])
                    elif line.startswith("Threads:"):
                        threads = int(line.split()[1])
            fds = len(os.listdir("/proc/%s/fd" % pid))
            args = open("/proc/%s/cmdline" % pid).read().split("\0")
            dev = args[args.index("--device") + 1] if "--device" in args else None
            out.append(dict(pid=int(pid), comm=comm, dev=dev, rss_kb=rss, ticks=ticks, threads=threads, fds=fds))
        except Exception:
            pass
    return out


def meminfo():
    m = {}
    for line in open("/proc/meminfo"):
        k, v = line.split(":")
        m[k] = int(v.split()[0])
    return dict(avail_kb=m["MemAvailable"], free_kb=m["MemFree"])


def experiment():
    try:
        folder = json.load(open(os.path.join(DATA, "state/current_experiment.json")))["folder"]
    except Exception:
        return None
    root = os.path.join(DATA, "experiments", folder)
    res = dict(folder=folder)
    try:
        for dev in os.listdir(root):
            d = os.path.join(root, dev)
            if not os.path.isdir(os.path.join(d, "data")):
                continue
            pk = os.listdir(os.path.join(d, "data"))
            sd = os.path.join(d, "state")
            ck = [c for c in (os.listdir(sd) if os.path.isdir(sd) else []) if c.startswith("ckpt-")]
            size = 0
            for base, _, files in os.walk(d):
                for fn in files:
                    try:
                        size += os.path.getsize(os.path.join(base, fn))
                    except OSError:
                        pass
            res[dev] = dict(packets_final=len([p for p in pk if p.count(".") == 1]), packet_files=len(pk),
                            ckpt_dirs=len(ck), ckpt_latest=max([c for c in ck if "." not in c] or [""]),
                            bytes=size)
    except Exception as e:
        res["error"] = str(e)
    return res


def hal():
    try:
        h = json.loads(subprocess.check_output([CTL, "--socket-dir", SOCK, "--json", "hal", "health"],
                                               timeout=20, stderr=subprocess.DEVNULL))
        return dict(uptime=h["uptime"], started_at=h["started_at"], healthy=h["healthy"], bus=h["bus"],
                    kicks=h["watchdog"]["kicks"], kicking=h["watchdog"]["kicking"])
    except Exception as e:
        return dict(error=str(e)[:200])


end = time.time() + HOURS * 3600
while time.time() < end and not os.path.exists("/tmp/chibio-monitor.stop"):
    disk = open("/sys/block/mmcblk1/stat").read().split()
    rec = dict(t=time.time(), procs=procs(), mem=meminfo(), load=open("/proc/loadavg").read().split()[:3],
               emmc_sectors_written=int(disk[6]), emmc_writes=int(disk[4]), hal=hal(), exp=experiment(),
               logs=dict((p, os.path.getsize(p) if os.path.exists(p) else 0) for p in LOGS))
    print(json.dumps(rec), flush=True)
    time.sleep(INTERVAL)
