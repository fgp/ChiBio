"""Characterisation vectors for the legacy control algorithms.

The control functions are executed from the unmodified ``app.py`` with their
I/O intercepted:

  * ``SetOutput``   -> recorded as ``{"item", "ON", "target"}`` (no hardware)
  * ``MeasureTemp`` -> sets ThermometerIR.current from the vector's input
  * ``addTerminal`` -> recorded as text
  * ``Thread``      -> stub (the Thermostat respawn is only noted)
  * ``time.sleep``  -> virtual (sleep durations >= 10 ms are recorded)

Every step is *self-contained*: ``input`` holds all state the function reads,
``output`` all it writes, so a port can be tested one step at a time (stateless)
or by chaining steps (``output`` fed forward is exactly what the next ``input``
contains for the carried fields).
"""
import copy
import math
import random

from harness import Harness, git_revision

SCHEMA = "chibio-legacy-vectors/1"
M = "M0"


class Env:
    """One harness reused for all steps of a vector file; state is reset per step."""

    def __init__(self):
        self.h = Harness({"M0": __import__("fakes").ReactorConfig()}).__enter__()
        a = self.h.app
        self.a = a
        self.sd = a.sysData[M]
        self.calls, self.terminal = [], []
        self.ir_next = 0.0

        def set_output(m, item):
            self.calls.append({"item": item, "ON": self.sd[item]["ON"], "target": self.sd[item]["target"]})
        a.SetOutput = set_output
        a.addTerminal = lambda m, s: self.terminal.append(str(s))

        def measure_temp(m, which):
            self.sd["Thermometer" + which]["current"] = self.ir_next
        a.MeasureTemp = measure_temp

    def close(self):
        self.h.__exit__(None, None, None)

    def apply(self, inp):
        for key, val in inp.items():
            if "." not in key:
                continue
            sec, field = key.split(".", 1)
            self.sd[sec][field] = copy.deepcopy(val)

    def reset_io(self):
        self.calls.clear()
        self.terminal.clear()
        self.h.threads.clear()
        self.h.rec.clear()
        self.h.thread_budget = 0
        self.h.clock.on_sleep = None

    def get(self, keys):
        out = {}
        for k in keys:
            sec, field = k.split(".", 1)
            out[k] = copy.deepcopy(self.sd[sec][field])
        return out

    def run(self, fn, inp, out_keys, before=None):
        self.reset_io()
        for sec in ("Pump1", "Pump2"):
            self.sd[sec]["ON"] = 0
        self.sd["Heat"]["ON"] = 0
        for sec in ("ThermometerIR", "ThermometerExternal", "ThermometerInternal"):
            self.sd[sec]["current"] = 0.0
        self.apply(inp)
        if "ir_measurement" in inp:
            self.ir_next = inp["ir_measurement"]
        if before:
            before(self)
        exc = None
        try:
            fn(M) if fn.__name__ != "Thermostat" else fn(M, "Thermostat")
        except Exception as e:  # characterise exceptions too
            exc = {"type": type(e).__name__, "message": str(e)}
        out = self.get(out_keys)
        out["set_output_calls"] = copy.deepcopy(self.calls)
        out["terminal"] = [t for t in self.terminal]
        out["exception"] = exc
        return out


def _tail(lst, n):
    return list(lst[-n:]) if n else []


def vdoc(function, description, input_doc, output_doc, cases):
    return {"schema": SCHEMA, "function": function, "description": description,
            "legacy_source": {"file": "app.py", "last_commit": git_revision()},
            "input_fields": input_doc, "output_fields": output_doc, "cases": cases}


def case(name, description, steps, carried=False):
    return {"name": name, "description": description, "carried": carried, "steps": steps}


# ==========================================================================
# RegulateOD
# ==========================================================================

REG_DEFAULT = {
    "Experiment.cycles": 10,
    "Volume.target": 20.0,
    "OD.current": 0.5, "OD.target": 0.5, "OD.Integral": 0.0, "OD.Integral2": 0.0,
    "OD.record": [0.5],                       # tail: only [-1] is read
    "time.record": [540.0, 600.0],           # tail: [-1] and [-2] and len() are read
    "Pump1.record": [0.0] * 10,              # tail: [-10..-2] read when cycles>15, len must be >= 10 then
    "Pump1.target": 0.0, "Pump1.direction": 1.0,
    "Pump2.target": 0.0, "Pump2.direction": 1.0,
    "Chemostat.ON": 0, "Chemostat.p1": 0.0,
    "Zigzag.ON": 0, "Zigzag.Zig": 0.04, "Zigzag.target": 0.0, "Zigzag.SwitchPoint": 0,
    "GrowthRate.current": 2.0,
}
REG_OUT = ["Pump1.target", "Pump1.ON", "Pump2.target", "Pump2.ON", "OD.Integral", "OD.Integral2", "OD.target",
           "Zigzag.target", "Zigzag.SwitchPoint", "GrowthRate.current"]


def reg_inp(**over):
    inp = copy.deepcopy(REG_DEFAULT)
    for k, v in over.items():
        inp[k.replace("__", ".")] = v
    return inp


def reg_step(env, inp):
    return {"input": copy.deepcopy(inp), "output": env.run(env.a.RegulateOD, inp, REG_OUT)}


def reg_carry(inp, out, od_new, dt=60.0, p1_record_value=None):
    """Build the next step's input the way runExperiment does (records appended AFTER RegulateOD)."""
    n = copy.deepcopy(inp)
    n["Experiment.cycles"] = inp["Experiment.cycles"] + 1
    n["OD.Integral"], n["OD.Integral2"] = out["OD.Integral"], out["OD.Integral2"]
    n["OD.target"] = out["OD.target"]
    n["Pump1.target"], n["Pump2.target"] = out["Pump1.target"], out["Pump2.target"]
    n["Zigzag.target"], n["Zigzag.SwitchPoint"] = out["Zigzag.target"], out["Zigzag.SwitchPoint"]
    n["GrowthRate.current"] = out["GrowthRate.current"]
    n["OD.record"] = _tail(inp["OD.record"] + [inp["OD.current"]], 1)
    n["time.record"] = _tail(inp["time.record"] + [round(inp["time.record"][-1] + dt, 2)], 2) \
        if inp["time.record"] else [dt]
    p1 = out["Pump1.target"] * float(out["Pump1.ON"]) if p1_record_value is None else p1_record_value
    n["Pump1.record"] = _tail(inp["Pump1.record"] + [p1], 10)
    n["OD.current"] = od_new
    return n


def build_regulate_od():
    env = Env()
    try:
        C = []

        def single(name, desc, **over):
            C.append(case(name, desc, [reg_step(env, reg_inp(**over))]))

        # --- start-up behaviour ------------------------------------------------
        for cyc in (0, 1, 2, 3):
            single("early_cycle_%d" % cyc,
                   "cycles=%d: %s" % (cyc, "no pumping for cycles<3 (Pump1=0); cycles==1 also triggers the "
                                      "%%5==1 output flush" if cyc < 3 else "first cycle with the controller active"),
                   Experiment__cycles=cyc, OD__current=0.8, OD__target=0.5)
        single("fewer_than_two_timepoints", "cycles>=3 but time.record has 1 entry: Pump1=0 and a terminal warning.",
               Experiment__cycles=5, time__record=[60.0], OD__current=0.8)
        single("no_timepoints", "time.record empty.", Experiment__cycles=5, time__record=[], OD__current=0.8)

        # --- proportional term ---------------------------------------------------
        single("above_target_p_term_clamped_02", "OD 0.6 vs target 0.5: NewGrowth<0 -> Pump1>0.02 -> clamped to 0.02.",
               OD__current=0.6, OD__record=[0.59])
        single("slightly_above_target_unclamped", "OD just above target, small rate: Pump1 below the clamp.",
               OD__current=0.505, OD__record=[0.5045], Volume__target=20.0)
        single("below_target_pump1_zero", "OD below target: Pump1 negative -> clamped to 0.",
               OD__current=0.4, OD__record=[0.4])
        single("od_zero", "OD current 0: NewGrowth forced to 0.0.", OD__current=0.0, OD__record=[0.0])
        single("od_target_zero", "OD target 0 is replaced by 1e-6 inside the function.",
               OD__current=0.3, OD__target=0.0, OD__record=[0.3])
        single("od_target_negative", "Negative target also -> 1e-6.", OD__current=0.3, OD__target=-1.0,
               OD__record=[0.3])
        single("zero_elapsed_time", "Equal timestamps: ZeroDivisionError inside try -> NewGrowth=0.",
               time__record=[600.0, 600.0], OD__current=0.6, OD__record=[0.6])
        single("negative_elapsed_time", "Decreasing timestamps: log/negative dt flips the sign of Pump1.",
               time__record=[660.0, 600.0], OD__current=0.6, OD__record=[0.6])
        single("volume_10", "Volume 10 mL -> PercentPerMin=24.", Volume__target=10.0, OD__current=0.51,
               OD__record=[0.508])
        single("volume_50", "Volume 50 mL -> PercentPerMin=4.8.", Volume__target=50.0, OD__current=0.51,
               OD__record=[0.508])
        single("volume_zero", "Volume 0: ZeroDivisionError (not caught) at PercentPerMin.", Volume__target=0.0)
        single("noisy_jump_pump_zero", "OD - ODPast > 0.04: Pump1 forced to 0 (anti-noise), integrators still "
               "updated first.", OD__current=0.65, OD__record=[0.60], OD__Integral=0.01)
        single("negative_delta_not_noisy", "OD falling quickly (delta -0.05) does not trigger the noise guard.",
               OD__current=0.56, OD__record=[0.61])

        # --- integrators -----------------------------------------------------
        single("int1_reset_small_error", "ODerror < 0.01: Integral (1) reset to 0.", OD__current=0.505,
               OD__record=[0.5], OD__Integral=0.03)
        single("int1_accumulates", "ODerror>0.025 and |dOD|<0.05: Integral += 0.1*error.", OD__current=0.54,
               OD__record=[0.53], OD__Integral=0.001)
        single("int1_error_between_01_and_025", "0.01<=ODerror<=0.025: Integral (1) unchanged.", OD__current=0.52,
               OD__record=[0.515], OD__Integral=0.004)
        single("int1_big_delta_no_accumulate", "|dOD| >= 0.05: Integral (1) frozen.", OD__current=0.58,
               OD__record=[0.5], OD__Integral=0.004)
        single("int2_reset_large_error", "|error|>0.1 and |dOD|<0.05: Integral2 reset.", OD__current=0.7,
               OD__record=[0.68], OD__Integral2=0.02)
        single("int2_accumulates_and_scales_p", "|dOD|<0.1 (not reset): Integral2 += 0.01*error and Pump1*0.7.",
               OD__current=0.53, OD__record=[0.525], OD__Integral2=0.001)
        single("int2_negative_error", "Below target: Integral2 decreases (can go negative; no clamp).",
               OD__current=0.45, OD__record=[0.452], OD__Integral2=0.0)
        single("int2_not_updated_big_delta", "0.1 <= |dOD| (and |error| small): Integral2 untouched, no 0.7 scaling.",
               OD__current=0.45, OD__record=[0.6], OD__Integral2=0.003)
        single("integrals_sum_into_pump1", "Both integrators positive and sum into Pump1 before the clamp.",
               OD__current=0.512, OD__record=[0.5115], OD__Integral=0.004, OD__Integral2=0.006)
        single("integral_overflow_clamped", "Large integrators: Pump1 clamped to 0.02.", OD__current=0.54,
               OD__record=[0.535], OD__Integral=0.1, OD__Integral2=0.1)

        # --- chemostat, directions, flush ----------------------------------------
        single("chemostat_on", "Chemostat ON: Pump1 = p1 regardless of OD; Pump2 = 4*p1+0.07.",
               Chemostat__ON=1, Chemostat__p1=0.005, OD__current=0.9, OD__record=[0.9])
        single("chemostat_on_p1_large", "Chemostat p1 above the clamp is NOT clamped.", Chemostat__ON=1,
               Chemostat__p1=0.5)
        single("chemostat_on_early_cycle", "Chemostat overrides even the first cycles.", Chemostat__ON=1,
               Chemostat__p1=0.01, Experiment__cycles=1)
        single("directions_reversed", "Pump directions -1: both targets multiplied by direction.",
               Pump1__direction=-1.0, Pump2__direction=-1.0, OD__current=0.6, OD__record=[0.59])
        single("direction_mixed_flush", "cycles%5==1 flush uses Pump2.direction (-1): target = -0.25.",
               Experiment__cycles=6, Pump2__direction=-1.0, OD__current=0.6, OD__record=[0.59])
        for cyc in (6, 11, 15, 16, 21):
            single("flush_cycles_%d" % cyc, "cycles=%d (%%5==%d): flush %s." % (cyc, cyc % 5,
                   "applies (Pump2.target=0.25)" if cyc % 5 == 1 else "does not apply"),
                   Experiment__cycles=cyc, OD__current=0.6, OD__record=[0.59])

        # --- pastpumping check (cycles>15) ---------------------------------------
        single("pastpumping_zero_both_off", "cycles=17, no pumping in the last records and Pump1=0: Pump1 and "
               "Pump2 both forced to 0.", Experiment__cycles=17, OD__current=0.4, OD__record=[0.4])
        single("pastpumping_zero_overrides_flush", "cycles=16 (flush cycle): pastpumping==0 overrides the flush.",
               Experiment__cycles=16, OD__current=0.4, OD__record=[0.4])
        single("pastpumping_recent_pumping", "A non-zero record in [-10..-2]: Pump2 stays on.",
               Experiment__cycles=17, OD__current=0.4, OD__record=[0.4],
               Pump1__record=[0, 0, 0, 0, 0, 0, 0, 0.01, 0, 0])
        single("pastpumping_ignores_last_record", "range(-10,-1) skips record[-1]: a pump event only in the most "
               "recent record does NOT count, so pumps are switched off.", Experiment__cycles=17,
               OD__current=0.4, OD__record=[0.4], Pump1__record=[0, 0, 0, 0, 0, 0, 0, 0, 0, 0.01])
        single("pastpumping_current_pump1_counts", "New Pump1 target >0 counts as pumping.", Experiment__cycles=17,
               OD__current=0.6, OD__record=[0.59])
        single("pastpumping_short_record", "cycles>15 with fewer than 10 Pump1 records: IndexError.",
               Experiment__cycles=17, OD__current=0.4, OD__record=[0.4], Pump1__record=[0.0] * 5)
        single("pastpumping_negative_records", "Negative (reversed pump) records count via abs().",
               Experiment__cycles=17, OD__current=0.4, OD__record=[0.4],
               Pump1__record=[0, 0, -0.01, 0, 0, 0, 0, 0, 0, 0])
        single("cycles_15_no_pastpumping_check", "cycles==15: the check needs cycles>15, so it is skipped.",
               Experiment__cycles=15, OD__current=0.4, OD__record=[0.4])
        single("pastpumping_chemostat", "Chemostat with p1=0 and no past pumping: pumps off for cycles>15.",
               Experiment__cycles=20, Chemostat__ON=1, Chemostat__p1=0.0)

        # --- Zigzag through RegulateOD ---------------------------------------------
        single("zigzag_on_switch_to_growth", "Zigzag ON, OD below centre-zig: Zigzag.target=5.0 (huge) so Pump1=0; "
               "OD.target is restored to the user value afterwards.", Zigzag__ON=1, OD__current=0.4,
               OD__record=[0.41], Zigzag__target=0.46)
        single("zigzag_on_dilute", "Zigzag ON, OD above centre+zig twice: target drops to centre-1.5*zig.",
               Zigzag__ON=1, OD__current=0.6, OD__record=[0.6], Zigzag__target=5.0, Experiment__cycles=12)

        # --- carried sequences: integrators over time ------------------------------
        def carried(name, desc, inp, ods, dt=60.0):
            steps = []
            cur = inp
            for i, od in enumerate(ods):
                cur = copy.deepcopy(cur)
                if i > 0:
                    cur = reg_carry(prev_in, prev_out, od, dt)
                else:
                    cur["OD.current"] = od
                s = reg_step(env, cur)
                steps.append(s)
                prev_in, prev_out = cur, s["output"]
            C.append(case(name, desc, steps, carried=True))

        carried("int1_wind_up_then_reset", "OD stuck 0.04 above target for 8 cycles (integrator 1 winds up), then "
                "drops below (reset).", reg_inp(**{"Experiment__cycles": 4, "OD__record": [0.54, 0.54],
                                                   "time__record": [120.0, 180.0], "OD__current": 0.54}),
                [0.54] * 8 + [0.50, 0.49])
        carried("approach_target_from_above", "Typical approach to the set point (0.8 -> 0.5).",
                reg_inp(**{"Experiment__cycles": 4, "OD__record": [0.8, 0.8], "time__record": [120.0, 180.0]}),
                [0.8, 0.76, 0.72, 0.68, 0.64, 0.6, 0.57, 0.55, 0.53, 0.52, 0.515, 0.51, 0.505, 0.5, 0.498, 0.5])
        carried("pastpumping_transition", "OD held below target through cycle 16: once 10 records are all zero, "
                "pumps switch off.", reg_inp(**{"Experiment__cycles": 3, "OD__record": [0.3, 0.3],
                                                "time__record": [60.0, 120.0], "Pump1__record": [0.0, 0.0]}),
                [0.3] * 18)
        return vdoc(
            "RegulateOD(M)",
            "Turbidostat control step. SetOutput is intercepted (set_output_calls lists the SetOutputOn->SetOutput "
            "calls in order); pump ON flags are 1 after the call.",
            {"keys": "dotted sysData['M0'] paths", "defaults": REG_DEFAULT,
             "note": "record lists are tails only: OD.record last 1, time.record last 2, Pump1.record last 10. "
                     "Zigzag.ON=1 makes RegulateOD call Zigzag(M) internally."},
            REG_OUT + ["set_output_calls", "terminal", "exception"], C)
    finally:
        env.close()


# --------------------------------------------------------------------------
# Randomised-but-seeded plants
# --------------------------------------------------------------------------

def _r5(x):
    return round(x, 5)


def regulate_random(env, seed, steps, flavour):
    rng = random.Random(seed)
    volume = rng.choice([10.0, 20.0, 30.0])
    target = rng.choice([0.3, 0.5, 0.8])
    mu = rng.uniform(0.008, 0.03)            # growth rate per minute
    noise = rng.choice([0.0005, 0.002, 0.01])
    od = target * rng.uniform(0.6, 1.5)
    if flavour == "idle":
        od, mu = 0.05, 0.004
    percent = 4 * 60 / volume
    inp = reg_inp(**{"Volume__target": volume, "OD__target": target, "Experiment__cycles": 0})
    inp["OD.record"], inp["time.record"], inp["Pump1.record"] = [], [], []
    out = None
    t = 0.0
    sd = []
    for k in range(steps):
        cycles = k + 1
        elapsed = _r5(t)
        t += 60.0 + round(rng.uniform(-0.5, 1.5), 2)
        meas = od + rng.uniform(-1, 1) * noise
        if flavour == "outliers" and rng.random() < 0.05:
            meas += rng.choice([0.06, 0.12, -0.1])
        if flavour == "outliers" and rng.random() < 0.02:
            meas = 0.0
        meas = max(0.0, _r5(meas))
        if k == 0:
            cur = copy.deepcopy(inp)
        else:
            cur = reg_carry(prev_in, out, meas, dt=0)
            cur["time.record"] = _tail(prev_in["time.record"] + [prev_elapsed], 2)
        cur["OD.current"] = meas
        cur["Experiment.cycles"] = cycles
        # scenario toggles
        if flavour == "chemostat":
            cur["Chemostat.ON"], cur["Chemostat.p1"] = (1, 0.004) if 25 <= k < 40 else (0, 0.0)
        if flavour == "zigzag":
            cur["Zigzag.ON"] = 1
            cur["Zigzag.Zig"] = 0.04
            if k == 0:
                cur["Zigzag.target"], cur["Zigzag.SwitchPoint"] = 0.0, 0
        if flavour == "directions":
            cur["Pump1.direction"] = cur["Pump2.direction"] = -1.0 if 20 <= k < 35 else 1.0
        if flavour == "directions" and k == 40:
            cur["Volume.target"] = volume = 20.0
            percent = 4 * 60 / volume
        s = reg_step(env, cur)
        sd.append(s)
        out = s["output"]
        prev_in, prev_elapsed = cur, elapsed
        # plant update; directions only change sign of the pump, dilution uses |pump|
        p1 = abs(out["Pump1.target"])
        od = max(1e-4, od * math.exp((mu - p1 * percent) * 1.0))
    return sd


def build_regulate_od_random():
    env = Env()
    try:
        C = []
        plan = [("plain", 101, 50), ("outliers", 102, 50), ("chemostat", 103, 50), ("zigzag", 104, 60),
                ("directions", 105, 50), ("idle", 106, 40)]
        for flavour, seed, n in plan:
            C.append(case("seeded_%s_seed%d" % (flavour, seed),
                          "Simulated plant (exponential growth, dilution by Pump1, measurement noise), flavour "
                          "'%s', %d cycles, python random.Random(%d). Inputs reproduce runExperiment's record "
                          "bookkeeping (records appended after RegulateOD)." % (flavour, n, seed),
                          regulate_random(env, seed, n, flavour), carried=True))
        return vdoc("RegulateOD(M)", "Randomised-but-seeded closed-loop sequences.",
                    {"keys": "same as regulate_od.json"}, REG_OUT + ["set_output_calls", "terminal", "exception"], C)
    finally:
        env.close()


# ==========================================================================
# Zigzag
# ==========================================================================

ZIG_DEFAULT = {
    "Experiment.cycles": 10, "OD.current": 0.5, "OD.target": 0.5, "OD.record": [0.5],
    "Zigzag.Zig": 0.04, "Zigzag.target": 0.0, "Zigzag.SwitchPoint": 0, "GrowthRate.current": 2.0,
}
ZIG_OUT = ["OD.target", "Zigzag.target", "Zigzag.SwitchPoint", "GrowthRate.current"]


def zig_inp(**over):
    inp = copy.deepcopy(ZIG_DEFAULT)
    for k, v in over.items():
        inp[k.replace("__", ".")] = v
    return inp


def zig_step(env, inp):
    return {"input": copy.deepcopy(inp), "output": env.run(env.a.Zigzag, inp, ZIG_OUT)}


def build_zigzag():
    env = Env()
    try:
        C = []

        def single(name, desc, **over):
            C.append(case(name, desc, [zig_step(env, zig_inp(**over))]))

        single("empty_record_uses_current", "OD.record empty (zigzag enabled in the first iteration): last=current.",
               OD__record=[], OD__current=0.3, Experiment__cycles=1)
        single("below_band_switch_to_growth", "current<centre-zig and last<centre: Zigzag.target=5.0 and, since it "
               "was not 5.0, SwitchPoint=iteration.", OD__current=0.45, OD__record=[0.46], Zigzag__target=0.44)
        single("below_band_already_growing", "Already at 5.0: SwitchPoint unchanged.", OD__current=0.45,
               OD__record=[0.46], Zigzag__target=5.0, Zigzag__SwitchPoint=3)
        single("below_band_but_last_above_centre", "current below band but last>=centre: no switch.",
               OD__current=0.45, OD__record=[0.51], Zigzag__target=0.44)
        single("above_band_switch_to_dilute", "current>centre+zig and last>centre+zig: target=centre-1.5*zig, "
               "SwitchPoint=iteration.", OD__current=0.55, OD__record=[0.56], Zigzag__target=5.0)
        single("above_band_last_inside", "current above band but last inside: no switch.", OD__current=0.55,
               OD__record=[0.53], Zigzag__target=5.0)
        single("inside_band_hysteresis_keeps_target", "Inside the band the previous target is kept (5.0).",
               OD__current=0.5, OD__record=[0.5], Zigzag__target=5.0)
        single("inside_band_hysteresis_keeps_low_target", "Inside the band the previous (low) target is kept.",
               OD__current=0.5, OD__record=[0.5], Zigzag__target=0.44)
        single("initial_target_zero_inside_band", "Zigzag.target still 0.0 (never switched): OD.target becomes 0.0.",
               OD__current=0.5, OD__record=[0.5], Zigzag__target=0.0)
        # growth-rate estimator
        base = dict(OD__current=0.45, OD__record=[0.44], Zigzag__target=5.0, Zigzag__SwitchPoint=2,
                    Experiment__cycles=10, GrowthRate__current=2.0)
        single("growth_update", "iteration>6, TimeSinceSwitch>5, target==5.0: online estimate "
               "0.95*old+0.05*(ln(cur)-ln(last))*60.", **base)
        single("growth_no_update_iteration_6", "iteration==6: no update.", **{**base, "Experiment__cycles": 6,
                                                                              "Zigzag__SwitchPoint": 0})
        single("growth_no_update_timesince_5", "TimeSinceSwitch==5: no update.", **{**base, "Experiment__cycles": 10,
                                                                                   "Zigzag__SwitchPoint": 5})
        single("growth_no_update_not_growing", "target != 5.0 after the logic (dilution phase): no update.",
               **{**base, "OD__current": 0.56, "OD__record": [0.56]})
        single("growth_no_update_last_zero", "last==0: no update (log guard).", **{**base, "OD__record": [0.0]})
        single("growth_no_update_current_zero", "current==0: no update.", **{**base, "OD__current": 0.0,
                                                                            "OD__record": [0.46]})
        single("growth_negative_rate", "OD falling during growth phase: negative dGrowthRate blended in.",
               **{**base, "OD__current": 0.44, "OD__record": [0.45]})
        single("growth_switch_this_step_blocks_update", "A switch to growth at this very iteration sets "
               "SwitchPoint=iteration so TimeSinceSwitch=0: no update.",
               OD__current=0.4, OD__record=[0.41], Zigzag__target=0.44, Experiment__cycles=20,
               Zigzag__SwitchPoint=0)
        single("custom_zig_width", "Zig=0.1.", Zigzag__Zig=0.1, OD__current=0.39, OD__record=[0.4],
               Zigzag__target=0.35)
        single("centre_modified_by_previous_target", "OD.target holds the previous zigzag target; the function "
               "treats it as the centre (legacy RegulateOD restores the user value after each call).",
               OD__target=5.0, OD__current=0.5, OD__record=[0.5])
        return vdoc("Zigzag(M)", "Zigzag OD dithering and growth-rate estimation.",
                    {"defaults": ZIG_DEFAULT, "note": "OD.record: tail (last 1 entry, or empty)"},
                    ZIG_OUT + ["set_output_calls", "terminal", "exception"],
                    C + _zigzag_random(env))
    finally:
        env.close()


def _zigzag_random(env):
    C = []
    for seed, n in ((201, 100), (202, 100)):
        rng = random.Random(seed)
        centre = rng.choice([0.4, 0.5, 0.7])
        zig = rng.choice([0.03, 0.04, 0.06])
        mu = rng.uniform(0.01, 0.03)
        od = centre * rng.uniform(0.9, 1.1)
        inp = zig_inp(OD__target=centre, Zigzag__Zig=zig, Experiment__cycles=0, OD__record=[],
                      Zigzag__target=0.0, Zigzag__SwitchPoint=0, GrowthRate__current=2.0)
        steps = []
        last_od = None
        out = None
        for k in range(n):
            cur = copy.deepcopy(inp)
            cur["Experiment.cycles"] = k + 1
            meas = _r5(od + rng.uniform(-1, 1) * 0.002)
            cur["OD.current"] = meas
            cur["OD.record"] = [] if last_od is None else [last_od]
            if out is not None:
                cur["Zigzag.target"], cur["Zigzag.SwitchPoint"] = out["Zigzag.target"], out["Zigzag.SwitchPoint"]
                cur["GrowthRate.current"] = out["GrowthRate.current"]
            s = zig_step(env, cur)
            out = s["output"]
            steps.append(s)
            last_od = meas
            # the legacy RegulateOD restores OD.target to the centre after each Zigzag call
            growing = out["Zigzag.target"] == 5.0
            od = od * math.exp(mu if growing else mu - 0.05)
        C.append(case("seeded_plant_seed%d" % seed,
                      "Zigzag alone against a plant that grows freely when Zigzag.target==5.0 and is diluted "
                      "otherwise (centre %.2f, zig %.2f); OD.target reset to the centre each step as RegulateOD "
                      "does." % (centre, zig), steps, carried=True))
    return C


# ==========================================================================
# Thermostat
# ==========================================================================

TH_DEFAULT = {
    "Thermostat.ON": 1, "Thermostat.target": 37.0, "Thermostat.last": -1, "Thermostat.Integral": 0.0,
    "Thermostat.cycleTime": 30.0,
    "ir_measurement": 25.0,           # value MeasureTemp(M,'IR') will store in ThermometerIR.current
    "ThermometerExternal.current": 0.0,
    "Pump1.target": 0.0, "Pump1.ON": 0, "OD.ON": 0,
    "Heat.target": 0.0, "Heat.ON": 0,
}
TH_OUT = ["Heat.target", "Heat.ON", "Thermostat.Integral", "Thermostat.last", "ThermometerIR.current"]


def th_inp(**over):
    inp = copy.deepcopy(TH_DEFAULT)
    for k, v in over.items():
        inp[k.replace("__", ".")] = v
    return inp


def th_step(env, inp, before=None):
    out = env.run(env.a.Thermostat, inp, TH_OUT, before=before)
    out["respawned"] = any(t == "Thermostat" for t in env.h.threads)
    out["sleeps_s"] = [r["value"] for r in env.h.rec.records if r["op"] == "sleep"]
    return {"input": copy.deepcopy(inp), "output": out}


def th_carry(inp, out, ir, **over):
    n = copy.deepcopy(inp)
    n["Thermostat.Integral"] = out["Thermostat.Integral"]
    n["Thermostat.last"] = out["Thermostat.last"]
    n["Heat.target"], n["Heat.ON"] = out["Heat.target"], out["Heat.ON"]
    n["ir_measurement"] = ir
    for k, v in over.items():
        n[k.replace("__", ".")] = v
    return n


def build_thermostat():
    env = Env()
    try:
        C = []

        def single(name, desc, **over):
            C.append(case(name, desc, [th_step(env, th_inp(**over))]))

        single("first_iteration_integrator_reset", "last=-1 (sentinel) with target 37: |target-last|>2 -> I reset "
               "to 0 on the very first iteration. e=12>=2 -> P=0.5*e=6 -> U clamped 1.0.", ir_measurement=25.0)
        single("near_target_pi", "|e|<2: P=0.25*e and I += 0.0005*dt*e.", ir_measurement=36.0,
               Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("far_from_target_p_only", "|e|>=2: P=0.5*e, integrator not updated (but still clamped).",
               ir_measurement=33.0, Thermostat__last=37.0, Thermostat__Integral=0.2)
        single("exactly_two_degrees", "|e|==2 is the 'far' branch (strict <).", ir_measurement=35.0,
               Thermostat__last=37.0, Thermostat__Integral=0.2)
        single("integrator_clamp_high", "I would exceed 1.0 -> clamped to 1.0.", ir_measurement=35.1,
               Thermostat__last=37.0, Thermostat__Integral=0.999)
        single("integrator_clamp_low", "Negative integrator (e<0) clamped to 0.", ir_measurement=38.0,
               Thermostat__last=37.0, Thermostat__Integral=0.0)
        single("integrator_negative_input", "Stored negative integrator is clamped to 0.", ir_measurement=37.0,
               Thermostat__last=37.0, Thermostat__Integral=-0.3)
        single("setpoint_jump_resets_integrator", "Target moved by >2 since last iteration: I reset to 0.",
               ir_measurement=36.5, Thermostat__target=37.0, Thermostat__last=30.0, Thermostat__Integral=0.5)
        single("setpoint_jump_exactly_two", "|target-last|==2 is not a jump; integrator kept.", ir_measurement=36.5,
               Thermostat__target=37.0, Thermostat__last=35.0, Thermostat__Integral=0.5)
        single("u_clamp_high", "U>1 -> Heat.target=1.0, Heat.ON=1.", ir_measurement=20.0, Thermostat__last=37.0,
               Thermostat__Integral=0.5)
        single("u_negative_heater_off", "U<0 -> Heat.target=0, Heat.ON=0.", ir_measurement=40.0,
               Thermostat__last=37.0, Thermostat__Integral=0.0)
        single("u_exactly_zero", "U==0.0 exactly: neither clamp; Heat.ON=1 with target 0.", ir_measurement=37.0,
               Thermostat__last=37.0, Thermostat__Integral=0.0)
        single("u_exactly_one", "U==1.0 exactly: unclamped branch, Heat.ON=1.", ir_measurement=35.0,
               Thermostat__target=37.0, Thermostat__last=37.0, Thermostat__Integral=0.0, Thermostat__cycleTime=30.0)
        single("mid_range_u", "P+I mid-range.", ir_measurement=36.5, Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("mpc_term_positive", "MediaTemp>0 and pumping: MPC=2.5*(IR-Media)*Pump1*Pump1.ON*OD.ON.",
               ir_measurement=36.8, ThermometerExternal__current=22.0, Pump1__target=0.01, Pump1__ON=1, OD__ON=1,
               Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("mpc_od_off", "OD.ON=0: Pumping=0, MPC=0.", ir_measurement=36.8, ThermometerExternal__current=22.0,
               Pump1__target=0.01, Pump1__ON=1, OD__ON=0, Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("mpc_pump_off", "Pump1.ON=0: MPC=0.", ir_measurement=36.8, ThermometerExternal__current=22.0,
               Pump1__target=0.01, Pump1__ON=0, OD__ON=1, Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("mpc_media_zero", "External temp 0 (never measured): MPC skipped.", ir_measurement=36.8,
               ThermometerExternal__current=0.0, Pump1__target=0.01, Pump1__ON=1, OD__ON=1, Thermostat__last=37.0,
               Thermostat__Integral=0.1)
        single("mpc_negative_pump", "Reversed Pump1 (target<0): MPC changes sign.", ir_measurement=36.8,
               ThermometerExternal__current=22.0, Pump1__target=-0.01, Pump1__ON=1, OD__ON=1, Thermostat__last=37.0,
               Thermostat__Integral=0.1)
        single("mpc_ir_below_media", "IR below media temperature: negative Tdiff.", ir_measurement=20.0,
               ThermometerExternal__current=25.0, Pump1__target=0.02, Pump1__ON=1, OD__ON=1, Thermostat__last=37.0,
               Thermostat__Integral=0.1, Thermostat__target=30.0)
        single("mpc_pulls_u_negative", "Large MPC term drives U below 0.", ir_measurement=37.0,
               ThermometerExternal__current=10.0, Pump1__target=-0.5, Pump1__ON=1, OD__ON=1,
               Thermostat__last=37.0, Thermostat__Integral=0.0)
        for dt in (10.0, 60.0):
            single("cycle_time_%d" % int(dt), "cycleTime=%s changes the integrator gain and the sleep." % dt,
                   Thermostat__cycleTime=dt, ir_measurement=36.0, Thermostat__last=37.0, Thermostat__Integral=0.1)
        single("negative_target", "Target 25, IR 28: P=0.5*(-3).", Thermostat__target=25.0, ir_measurement=28.0,
               Thermostat__last=25.0)
        single("thermostat_off_at_entry", "Thermostat.ON==0: SetOutputOn('Heat',0) and return; no measurement, "
               "no sleep, no respawn.", Thermostat__ON=0, Heat__target=0.4, Heat__ON=1, ir_measurement=30.0)

        # state changes during the sleep (other threads)
        def stop_during_sleep(e):
            e.h.clock.on_sleep = lambda s: e.sd["Thermostat"].__setitem__("ON", 0)
        C.append(case("switched_off_during_sleep", "Thermostat.ON cleared by another thread during sleep(dt): "
                      "the final 'else' sets Heat target 0 / ON 0 and calls SetOutput again; no respawn.",
                      [th_step(env, th_inp(ir_measurement=30.0, Thermostat__last=37.0), before=stop_during_sleep)]))

        def superseded_during_sleep(e):
            def hook(s):
                e.a.sysDevices[M]["Thermostat"]["threadCount"] += 1
            e.h.clock.on_sleep = hook
        C.append(case("superseded_during_sleep", "A newer Thermostat thread started (threadCount changed): this "
                      "thread also takes the 'else' branch and shuts the heater off.",
                      [th_step(env, th_inp(ir_measurement=30.0, Thermostat__last=37.0),
                               before=superseded_during_sleep)]))

        # carried deterministic ramp
        steps = []
        cur = th_inp(ir_measurement=25.0)
        T = 25.0
        for k in range(40):
            if k > 0:
                cur = th_carry(prev_in, prev_out, _r5(T))
            s = th_step(env, cur)
            steps.append(s)
            prev_in, prev_out = cur, s["output"]
            heat = prev_out["Heat.target"] * prev_out["Heat.ON"]
            T = T + 0.9 * heat - 0.02 * (T - 22.0)
        C.append(case("carried_heat_up_to_37", "Deterministic first-order plant, 40 cycles from 25 degC to the 37 degC "
                      "set point (simulation only).", steps, carried=True))
        C.extend(_thermostat_random(env))
        return vdoc("Thermostat(M, 'Thermostat')",
                    "Thermostat control math: PI + MPC term, clamps, integrator reset.  MeasureTemp is replaced by "
                    "ir_measurement; Heat is not driven (SetOutput intercepted, see set_output_calls).",
                    {"defaults": TH_DEFAULT},
                    TH_OUT + ["respawned", "sleeps_s", "set_output_calls", "terminal", "exception"], C)
    finally:
        env.close()


def _thermostat_random(env):
    C = []
    for seed, n in ((301, 80), (302, 80), (303, 80)):
        rng = random.Random(seed)
        T = rng.uniform(20.0, 26.0)
        amb = rng.uniform(18.0, 24.0)
        gain = rng.uniform(0.6, 1.2)
        loss = rng.uniform(0.01, 0.04)
        dt = rng.choice([10.0, 30.0, 30.0, 60.0])
        setpoints = [rng.choice([30.0, 33.0, 35.0, 37.0, 25.0]) for _ in range(4)]
        steps = []
        cur = th_inp(Thermostat__cycleTime=dt, Thermostat__target=setpoints[0], ir_measurement=_r5(T))
        prev_in = prev_out = None
        for k in range(n):
            if k > 0:
                cur = th_carry(prev_in, prev_out, _r5(T + rng.uniform(-0.05, 0.05)))
                cur["Thermostat.target"] = setpoints[min(3, k * 4 // n)]
                phase = (k // 17) % 2 == 1                  # pumping on/off phases exercise the MPC term
                cur["Pump1.target"] = rng.choice([0.002, 0.008, 0.015]) if phase else 0.0
                cur["Pump1.ON"] = 1 if phase else 0
                cur["OD.ON"] = 1 if (k // 17) % 3 != 2 else 0
                cur["ThermometerExternal.current"] = _r5(amb + rng.uniform(-0.2, 0.2)) if k % 23 else 0.0
            s = th_step(env, cur)
            steps.append(s)
            prev_in, prev_out = cur, s["output"]
            heat = prev_out["Heat.target"] * prev_out["Heat.ON"]
            pumping = cur["Pump1.target"] * cur["Pump1.ON"] * cur["OD.ON"]
            T = T + (gain * heat - loss * (T - amb) - 4.0 * abs(pumping) * (T - amb)) * (dt / 30.0)
        C.append(case("seeded_plant_seed%d" % seed,
                      "Thermostat against a first-order thermal plant with set-point steps, pumping phases and "
                      "occasional missing external readings (simulation only; set points <= 37 degC); "
                      "cycleTime=%s s, python random.Random(%d)." % (dt, seed), steps, carried=True))
    return C


BUILDERS = {
    "regulate_od": build_regulate_od,
    "regulate_od_random": build_regulate_od_random,
    "zigzag": build_zigzag,
    "thermostat": build_thermostat,
}
