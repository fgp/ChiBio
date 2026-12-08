"""Load the unmodified legacy ``app.py`` against fake hardware.

Usage::

    with Harness({"M0": ReactorConfig()}) as h:
        h.app.SetOutput("M0", "UV")
        trace = h.rec.since(0)

Note: importing ``app`` runs ``initialiseAll()`` (module-level ``else:``
branch), so reactors given to the constructor are already initialised when
``__enter__`` returns; ``import_trace`` holds that start-up trace.

A new ``Harness`` imports a *fresh* copy of ``app.py`` every time, so
scenarios never share state.  Entering the context patches ``time.sleep``
and ``os._exit`` globally; leaving it restores them.
"""
import contextlib
import datetime as _dt
import importlib.util
import io
import os
import sys
import threading
import time
from pathlib import Path

import fakes

REPO = Path(__file__).resolve().parents[2]
APP_PATH = REPO / "app.py"
ALL_SLOTS = ["M0", "M1", "M2", "M3", "M4", "M5", "M6", "M7"]
EPOCH = _dt.datetime(2024, 1, 1, 12, 0, 0)


class StubThread:
    """Replaces ``threading.Thread`` inside the legacy module.

    ``start()`` never starts a real thread.  By default the target is NOT run
    (it is only recorded in ``Harness.threads``); when
    ``Harness.thread_budget`` is > 0 the target is run synchronously and the
    budget decremented.  This allows executing exactly one pass of a
    self-respawning loop such as ``PumpModulation``.
    """

    harness = None

    def __init__(self, group=None, target=None, name=None, args=(), kwargs=None, daemon=None):
        self.target, self.args, self.kwargs = target, args, kwargs or {}
        self.daemon = daemon

    def setDaemon(self, flag):
        self.daemon = flag

    def start(self):
        h = StubThread.harness
        h.threads.append(getattr(self.target, "__name__", repr(self.target)))
        if h.thread_budget > 0:
            h.thread_budget -= 1
            self.target(*self.args, **self.kwargs)


class Harness:
    def __init__(self, reactors=None, echo_legacy_output=False):
        self.rec = fakes.Recorder()
        self.clock = fakes.VirtualClock(self.rec)
        cfgs = {"M0": fakes.ReactorConfig()} if reactors is None else reactors
        self.bus = fakes.Bus(self.rec, cfgs)
        self.threads = []
        self.thread_budget = 0
        self.stdout = io.StringIO()
        self.echo = echo_legacy_output
        self.app = None
        self._saved = {}

    # ---- context handling ---------------------------------------------
    def __enter__(self):
        self._saved = {
            "sleep": time.sleep, "exit": os._exit, "Thread": threading.Thread,
            "modules": {k: sys.modules.get(k) for k in
                        ("Adafruit_GPIO", "Adafruit_GPIO.I2C", "Adafruit_BBIO", "Adafruit_BBIO.GPIO",
                         "smbus2", "serial", "legacy_app")},
        }
        i2c, gpio, _ = fakes.install_fakes(self.bus, self.rec)
        self.I2C, self.GPIO = i2c, gpio
        time.sleep = self.clock.sleep

        def fake_exit(code):
            raise fakes.LegacyExit(code)
        os._exit = fake_exit
        StubThread.harness = self
        threading.Thread = StubThread  # so "from threading import Thread" binds the stub
        try:
            spec = importlib.util.spec_from_file_location("legacy_app", APP_PATH)
            mod = importlib.util.module_from_spec(spec)
            sys.modules["legacy_app"] = mod
            with self._legacy_stdout():
                spec.loader.exec_module(mod)
        finally:
            threading.Thread = self._saved["Thread"]
        self.app = mod
        # NB: app.py runs initialiseAll() at import time, so this trace is the full
        # start-up sequence (GPIO setup, 2 s wait, probing all 8 slots, init of present reactors).
        self.import_trace = self.rec.since(0)
        self.clock.t = 0.0
        self.rec.clear()
        self.threads.clear()
        mod.sysItems["Watchdog"]["ON"] = 0     # belt and braces: the stub never starts it anyway
        mod.datetime = self._fake_datetime()   # virtual time for datetime.now()
        return self

    def __exit__(self, *exc):
        time.sleep = self._saved["sleep"]
        os._exit = self._saved["exit"]
        threading.Thread = self._saved["Thread"]
        for k, v in self._saved["modules"].items():
            if v is None:
                sys.modules.pop(k, None)
            else:
                sys.modules[k] = v
        return False

    def _fake_datetime(self):
        clock = self.clock

        class FakeDatetime(_dt.datetime):
            @classmethod
            def now(cls, tz=None):
                return EPOCH + _dt.timedelta(seconds=clock.t)
        return FakeDatetime

    @contextlib.contextmanager
    def _legacy_stdout(self):
        if self.echo:
            yield
        else:
            with contextlib.redirect_stdout(self.stdout):
                yield

    # ---- helpers ------------------------------------------------------
    def call(self, fn, *args, **kwargs):
        """Call a legacy function with its prints captured."""
        with self._legacy_stdout():
            return fn(*args, **kwargs)

    def add_reactor(self, slot, cfg=None):
        """Plug a reactor into the bus *after* import (the import itself runs
        ``initialiseAll()``, like the real service start-up does)."""
        self.bus.reactors[int(slot[1:])] = fakes.ReactorModel(cfg)
        return self.bus.reactors[int(slot[1:])]

    def init_one(self, slot):
        """``initialise(slot)`` preceded by the multiplexer device creation that
        ``initialiseAll`` performs."""
        a = self.app
        a.sysItems["Multiplexer"]["device"] = self.I2C.get_i2c_device(0x74, 2)
        a.sysItems["FailCount"] = 0
        a.initialise(slot)

    def sysdata(self, slot="M0"):
        return self.app.sysData[slot]

    def reactor(self, slot="M0"):
        return self.bus.reactors[int(slot[1:])]

    def legacy_output(self):
        return self.stdout.getvalue()


def git_revision():
    """Commit hash of app.py (last commit touching it)."""
    import subprocess
    try:
        return subprocess.check_output(["git", "-C", str(REPO), "log", "-1", "--format=%H", "--", "app.py"],
                                       text=True).strip()
    except Exception:
        return "unknown"
