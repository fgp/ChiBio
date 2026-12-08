"""Golden I2C trace scenarios.  Each ``build_*`` returns one fixture document."""
import copy

import fakes
from fakes import LegacyExit, ReactorConfig
from harness import Harness, git_revision

SCHEMA = "chibio-legacy-golden/1"
ALL = ["M0", "M1", "M2", "M3", "M4", "M5", "M6", "M7"]


def doc(name, description, cases):
    return {"schema": SCHEMA, "fixture": name, "description": description,
            "legacy_source": {"file": "app.py", "last_commit": git_revision()}, "cases": cases}


def run_case(name, description, call, reactors=None, setup=None, setup_desc=None, action=None,
             max_trace=None, expect_exit=False):
    """Create a fresh harness (fully initialised, trace cleared), apply ``setup``
    (unrecorded), run ``action(h)`` recording the trace."""
    reactors = {"M0": ReactorConfig()} if reactors is None else reactors
    with Harness(reactors) as h:
        if setup:
            setup(h)
        h.rec.clear()
        h.threads.clear()
        h.clock.t = 0.0
        try:
            returns = h.call(action, h)
        except LegacyExit as e:
            returns = {"exit_code": e.code}
        trace = h.rec.since(0)
        case = {"name": name, "description": description, "setup": setup_desc or {}, "call": call,
                "returns": returns, "trace": trace}
        if max_trace is not None and len(trace) > max_trace:
            case["trace"] = trace[:max_trace]
            case["trace_truncated"] = {"recorded_length": len(trace), "kept": max_trace}
        slot = "M0" if 0 in h.bus.reactors else None
        if slot:
            case["registers_after"] = h.bus.register_dump(slot)
        if h.threads:
            case["threads_started"] = list(h.threads)
        return case


def state(h, slot, *paths):
    out = {}
    for p in paths:
        v = h.app.sysData[slot]
        for k in p.split("."):
            v = v[k]
        out[p] = v
    return out


# --------------------------------------------------------------------------
# init.json
# --------------------------------------------------------------------------

def _init_case(name, description, reactors, populated_desc):
    with Harness(reactors) as h:
        a = h.app
        ret = {"present": {m: a.sysData[m]["present"] for m in ALL},
               "DeviceID": {m: a.sysData[m]["DeviceID"] for m in ALL if a.sysData[m]["present"]},
               "LED_version": {m: a.sysData[m]["Version"]["LED"] for m in ALL if a.sysData[m]["present"]},
               "pwm_prescale": {m: [a.sysDevices[m]["PWM"]["frequency"], a.sysDevices[m]["Pumps"]["frequency"]]
                                for m in ALL if a.sysData[m]["present"]},
               "FailCount": a.sysItems["FailCount"]}
        return {"name": name, "description": description, "setup": populated_desc,
                "call": "import app  (module level runs initialiseAll())", "returns": ret,
                "trace": h.import_trace,
                "registers_after": {m: h.bus.register_dump(m) for m in ("M%d" % i for i in h.bus.reactors)}}



def _detect_case(name, description, cfg, setup_desc):
    """LED-version detection variants. The register sequence is identical to the
    one in initialise_single_present (LEDH test then LEDG test), so only the
    readings and the outcome are stored."""
    with Harness({}) as h:
        h.add_reactor("M0", cfg)
        a = h.app
        readings = []
        orig = a.GetLight

        def spy(M, wl, gain, isteps):
            out = orig(M, wl, gain, isteps)
            readings.append(out[0])
            return out
        a.GetLight = spy
        h.call(a.initialise, "M0")
        return {"name": name, "description": description + " Trace omitted (same register sequence as "
                "initialise_single_present; only the readings differ).",
                "setup": setup_desc, "call": "initialise('M0')",
                "returns": {"detect_readings_nm583": readings, "LED_version": a.sysData["M0"]["Version"]["LED"]},
                "trace": None}


def build_init():
    cases = []
    cases.append(_init_case(
        "initialise_all_one_reactor_v1",
        "Service start-up (initialiseAll) with one V1-LED reactor in slot M0, all other slots empty: "
        "GPIO setup, 2 s watchdog wait, presence probe + GetID, turnEverythingOff, LED-version detection "
        "(LEDH then LEDG test) for M0; presence probe of M1..M7 (3 failed reads each); final scanDevices('all').",
        {"M0": ReactorConfig(led_version=1)}, {"populated": ["M0"], "led_version": 1}))
    for name, desc, cfg, sd in (
        ("led_version_2", "V2-LED reactor (LEDH responds): detection yields LED version 2.",
         ReactorConfig(led_version=2), {"led_version": 2}),
        ("led_version_unknown", "Neither LEDG nor LEDH responds: legacy prints an error and defaults to LED "
         "version 1.", ReactorConfig(led_version=1, led_response={0x12: {}}), {"no_led_response": True}),
        ("led_version_both", "Both LEDG and LEDH respond: ambiguous, legacy defaults to LED version 1.",
         ReactorConfig(led_version=1, led_response={0x26: {"nm583": 20000}}), {"both_led_response": True}),
    ):
        cases.append(_detect_case(name, desc, cfg, sd))
    cases.append(run_case(
        "initialise_single_present", "initialise('M0') for a reactor that was plugged in after start-up "
        "(cold PWM chips: shows the 0x00=0x10 / 0x04=0xE6 / 0xFE prescale start-up sequence).",
        "initialise('M0')", reactors={}, setup=lambda h: h.add_reactor("M0", ReactorConfig()),
        setup_desc={"bus": "empty at import, M0 reactor plugged in afterwards"},
        action=lambda h: (h.app.initialise("M0"),
                          {"present": h.app.sysData["M0"]["present"],
                           "DeviceID": h.app.sysData["M0"]["DeviceID"],
                           "LED_version": h.app.sysData["M0"]["Version"]["LED"]})[1]))
    cases.append(run_case(
        "initialise_absent_slot", "initialise('M1') for an empty slot: ThermometerInternal read fails 3 times "
        "-> present=0, GetID returns '', nothing else is touched.", "initialise('M1')",
        action=lambda h: (h.app.initialise("M1"),
                          {"present": h.app.sysData["M1"]["present"], "DeviceID": h.app.sysData["M1"]["DeviceID"]})[1]))
    return doc("init", "Start-up sequences: presence probe, GetID, turnEverythingOff, LED-version detection.", cases)


# --------------------------------------------------------------------------
# turn_off.json, scan.json
# --------------------------------------------------------------------------

def build_turn_off():
    cases = [run_case(
        "turn_everything_off", "turnEverythingOff('M0') on an initialised reactor: DAC zero, PWM all-channel zero "
        "on 0x60 and 0x61, then SetOutputOn(..., 0) for Stir, Thermostat, Heat, UV, Pump1-4 "
        "(Thermostat start = Thread stub, not run; Pump threads run one pass with ON=0).",
        "turnEverythingOff('M0')", action=lambda h: (h.app.turnEverythingOff("M0"), {})[1])]
    return doc("turn_off", "turnEverythingOff trace.", cases)


def build_scan():
    two = {"M0": ReactorConfig(), "M3": ReactorConfig(id_words=(10, 20, 30, 40))}

    def scan_all(h):
        h.app.scanDevices("all")
        return {"present": {m: h.app.sysData[m]["present"] for m in ALL},
                "DeviceID": {m: h.app.sysData[m]["DeviceID"] for m in ALL}}

    def getid(words):
        def f(h):
            return {"DeviceID": h.app.GetID("M0")}
        return f

    cases = [
        run_case("scan_all", "scanDevices('all') with M0 and M3 populated: unpopulated channels raise IOError "
                 "(3 attempts on the internal thermometer); present devices get GetID (4 SMBus word reads).",
                 "scanDevices('all')", reactors=two, action=scan_all),
        run_case("scan_one", "scanDevices('M3').", "scanDevices('M3')", reactors=two,
                 action=lambda h: (h.app.scanDevices("M3"), {"DeviceID": h.app.sysData["M3"]["DeviceID"]})[1]),
        run_case("get_id", "GetID('M0'): SMBus word reads of MLX90614 registers 0x3C-0x3F, each decimal word "
                 "concatenated (no padding).", "GetID('M0')", action=getid(None),
                 setup_desc={"id_words": [4660, 22136, 39030, 52651]}),
        run_case("get_id_short_words", "Words with differing digit counts: the legacy ID is ambiguous "
                 "(5,65535,0,1234 -> '5655350' + '1234').", "GetID('M0')",
                 reactors={"M0": ReactorConfig(id_words=(5, 65535, 0, 1234))}, action=getid(None),
                 setup_desc={"id_words": [5, 65535, 0, 1234]}),
    ]
    return doc("scan", "Presence detection and GetID.", cases)


# --------------------------------------------------------------------------
# set_pwm.json
# --------------------------------------------------------------------------

def _set_output(item, target, on=1, extra=None, budget=0):
    """Case function: put sysData in a given state then call SetOutput(M0,item)."""
    def setup(h):
        sd = h.app.sysData["M0"]
        for k, v in (extra or {}).items():
            sd[k].update(v)
        sd[item]["target"] = target
        sd[item]["ON"] = on

    def action(h):
        h.thread_budget = budget
        h.app.SetOutput("M0", item)
        return {"sysData.%s" % item: {"target": target, "ON": on}}
    return setup, action


def _out_case(name, desc, item, target, on=1, extra=None, budget=0, setup_desc=None):
    setup, action = _set_output(item, target, on, extra, budget)
    sd = {"sysData.M0.%s" % item: {"target": target, "ON": on}}
    sd.update({"sysData.M0.%s" % k: v for k, v in (extra or {}).items()})
    return run_case(name, desc, "SetOutput('M0','%s')" % item, setup=setup, action=action, setup_desc=setup_desc or sd)


def build_set_pwm():
    C = []
    for led in "ACDEFGH":
        C.append(_out_case("led%s_0.5" % led, "LED%s at 0.5: one setPWM on the reactor PCA9685 (0x60)." % led,
                           "LED" + led, 0.5))
    C.append(_out_case("ledA_1.0", "Full scale: timeOn=int(1.0*4095.99)=4095.", "LEDA", 1.0))
    C.append(_out_case("ledA_off", "ON=0 with target 0.5: duty 0.", "LEDA", 0.5, on=0))
    C.append(_out_case("ledA_0.1234", "Truncation: int(0.1234*4095.99)=505.", "LEDA", 0.1234))
    C.append(_out_case("ledB_0.5", "LEDB alone at 0.5.", "LEDB", 0.5))
    C.append(_out_case("ledB_with_ledV", "LEDV on (0.6): LEDB gets 0.5 + 0.6*0.4 (ScaleFactor).", "LEDB", 0.5,
                       extra={"LEDV": {"target": 0.6, "ON": 1}}))
    C.append(_out_case("ledB_with_ledV_clamped", "LEDB 0.9 + LEDV 1.0*0.4 saturates at 1.0.", "LEDB", 0.9,
                       extra={"LEDV": {"target": 1.0, "ON": 1}}))
    C.append(_out_case("ledI_0.5", "LEDI alone at 0.5.", "LEDI", 0.5))
    C.append(_out_case("ledI_with_ledV", "LEDV on (0.6): LEDI gets 0.5 + 0.6.", "LEDI", 0.5,
                       extra={"LEDV": {"target": 0.6, "ON": 1}}))
    C.append(_out_case("ledV_0.6", "Virtual white LED: two setPWM calls, LEDB=0.24 and LEDI=0.6.", "LEDV", 0.6))
    C.append(_out_case("ledV_mixed", "LEDV 0.8 plus LEDB 0.9 and LEDI 0.5 on: both saturate / add.", "LEDV", 0.8,
                       extra={"LEDB": {"target": 0.9, "ON": 1}, "LEDI": {"target": 0.5, "ON": 1}}))
    C.append(_out_case("uv_0.5", "UV LED at 0.5.", "UV", 0.5))
    C.append(_out_case("heat_0.3", "Heater PWM at 0.3 (channel 0x3E..0x41).", "Heat", 0.3))
    C.append(_out_case("heat_off", "Heater off (ON=0).", "Heat", 0.3, on=0))
    C.append(_out_case("stir_0.3", "Stir 0.3: spin-up 1.0 for 1.5 s, then the target (no 0.5 / 0.7 steps since <=0.4).",
                       "Stir", 0.3))
    C.append(_out_case("stir_0.5", "Stir 0.5: 1.0 (1.5 s), 0.5 (0.75 s), then target 0.5.", "Stir", 0.5))
    C.append(_out_case("stir_0.9", "Stir 0.9: 1.0 (1.5 s), 0.5 (0.75 s), 0.7 (0.75 s), then target 0.9.", "Stir", 0.9))
    C.append(_out_case("stir_1.0", "Stir 1.0 (maximum).", "Stir", 1.0))
    C.append(_out_case("stir_off", "Stir off (ON=0, target 0.5): no spin-up, duty 0.", "Stir", 0.5, on=0))

    # setPWM called directly (pump board 0x61)
    def pump_direct(channel, frac):
        def action(h):
            h.app.setPWM("M0", "Pumps", h.app.sysItems[channel[0]][channel[1]], frac, 0)
            return {}
        return action
    for ch, frac in ((("Pump1", "In1"), 1.0), (("Pump1", "In2"), 0.0), (("Pump3", "In1"), 0.5)):
        C.append(run_case("setpwm_pumps_%s_%s_%s" % (ch[0], ch[1], frac),
                          "setPWM on the pump board (0x61): the four ON/OFF registers are written twice and not "
                          "read back.", "setPWM('M0','Pumps',sysItems['%s']['%s'],%s,0)" % (ch[0], ch[1], frac),
                          action=pump_direct(ch, frac), setup_desc={"channel": list(ch), "fraction": frac}))

    # pumps via SetOutput: one pass of PumpModulation
    def pump_case(name, desc, item, target, on=1):
        def setup(h):
            h.app.sysData["M0"][item]["target"] = target
            h.app.sysData["M0"][item]["ON"] = on

        def action(h):
            h.thread_budget = 1
            h.app.SetOutput("M0", item)
            return {}
        return run_case(name, desc, "SetOutput('M0','%s')" % item, setup=setup, action=action,
                        setup_desc={"sysData.M0.%s" % item: {"target": target, "ON": on},
                                    "sysData.M0.Experiment.cycleTime": 60.0,
                                    "threads": "Thread.start runs the target once; the respawn is recorded, not run"})
    C.append(pump_case("pump1_forward_0.5", "Pump1 at +0.5: off, on (In1=1, In2=0), sleep 31.5 s, off, "
                       "sleep rest of the 63 s cycle.", "Pump1", 0.5))
    C.append(pump_case("pump2_backward_0.25", "Pump2 at -0.25: In2 driven.", "Pump2", -0.25))
    C.append(pump_case("pump4_full_1.0", "Pump4 at 1.0: abs==1 so the off-writes are skipped.", "Pump4", 1.0))
    C.append(pump_case("pump1_zero", "Pump1 target 0: SetOutput forces ON=0, pump driven off.", "Pump1", 0.0))

    # setPWM details
    def setpwm_frac(frac):
        def action(h):
            h.app.setPWM("M0", "PWM", h.app.sysItems["Heat"], frac, 0)
            return {}
        return action
    for frac in (0.0, 0.25, 0.999, 1.0):
        C.append(run_case("setpwm_fraction_%s" % frac, "setPWM on Heat channel, fraction %s." % frac,
                          "setPWM('M0','PWM',sysItems['Heat'],%s,0)" % frac, action=setpwm_frac(frac),
                          setup_desc={"fraction": frac}))

    def cold(h):
        h.app.sysDevices["M0"]["PWM"]["startup"] = 0

    C.append(run_case("setpwm_first_use", "First setPWM after start-up flag reset: 0x00=0x10, 0x04=0xE6, "
                      "0xFE=prescale 0x03, then 0x00=0x00 before the channel writes.",
                      "setPWM('M0','PWM',sysItems['UV'],0.5,0)", setup=cold,
                      action=lambda h: (h.app.setPWM("M0", "PWM", h.app.sysItems["UV"], 0.5, 0), {})[1],
                      setup_desc={"sysDevices.M0.PWM.startup": 0}))

    def retry_setup(h):
        h.reactor("M0").pwm.drop_writes[0x40] = 1  # Heat OFFL write ignored once

    C.append(run_case("setpwm_readback_retry", "The chip ignores one OFF_L write: read-back mismatch, "
                      "FailCount+1, sleep(0.1), setPWM recurses with ConsecutiveFails=1.",
                      "setPWM('M0','PWM',sysItems['Heat'],0.5,0)", setup=retry_setup,
                      setup_desc={"fault": "PCA9685 0x60 register 0x40 write dropped once"},
                      action=lambda h: (h.app.setPWM("M0", "PWM", h.app.sysItems["Heat"], 0.5, 0),
                                        {"FailCount": h.app.sysItems["FailCount"]})[1]))

    def dead_setup(h):
        h.reactor("M0").pwm.drop_writes[0x40] = 10_000

    C.append(run_case("setpwm_readback_fatal", "The write never sticks: after the 11th consecutive failure the "
                      "legacy code sets Watchdog.ON=0 and os._exit(4). Trace truncated to the first 150 records.",
                      "setPWM('M0','PWM',sysItems['Heat'],0.5,0)", setup=dead_setup, max_trace=150,
                      setup_desc={"fault": "PCA9685 0x60 register 0x40 writes always dropped"},
                      action=lambda h: (h.app.setPWM("M0", "PWM", h.app.sysItems["Heat"], 0.5, 0), {})[1]))
    return doc("set_pwm", "setPWM / SetOutput traces for every PWM output type.", C)


# --------------------------------------------------------------------------
# laser.json
# --------------------------------------------------------------------------

def build_laser():
    C = []
    for target, on in ((0.0, 1), (0.1, 1), (0.5, 1), (1.0, 1), (0.5, 0)):
        def action(h):
            h.app.SetOutput("M0", "LASER650")
            r = h.reactor("M0")
            return {"dac_word_last": r.dac.last_word}

        def setup(h, t=target, o=on):
            h.app.sysData["M0"]["LASER650"].update(target=t, ON=o)
        C.append(run_case("laser_%s_on%d" % (target, on),
                          "LASER650 via DAC 0x48: value*0.303*4095.9 truncated to 12 bits, written as a "
                          "(reg=high byte, value=low byte) write8 pair.", "SetOutput('M0','LASER650')",
                          setup=setup, action=action,
                          setup_desc={"sysData.M0.LASER650": {"target": target, "ON": on}}))
    return doc("laser", "Laser DAC writes.", C)


# --------------------------------------------------------------------------
# as7341.json
# --------------------------------------------------------------------------

def build_as7341():
    C = []

    def getlight(wl, gain, isteps):
        def action(h):
            out = h.app.GetLight("M0", wl, gain, isteps)
            return {"output": out, "ADC": dict(h.app.sysData["M0"]["AS7341"]["current"])}
        return action

    sets = [
        ("single_nm583_g10_i10", ["nm583"], 10, 10, "Single channel, max gain, 10 steps (as used for LED detection)."),
        ("six_channels_g4_i100", ["nm410", "nm440", "nm470", "nm510", "nm550", "nm583"], 4, 100,
         "Six channels (all ADCs used), gain 4."),
        ("five_channels_g8_i255", ["nm620", "nm670", "CLEAR", "NIR", "DARK"], 8, 255,
         "Second half of the spectrum, 255 integration steps."),
        ("with_OFF_g3_i1", ["nm470", "OFF", "nm510"], 3, 1, "'OFF' skips an ADC slot but advances the index."),
        ("clamp_high", ["nm583"], 12, 300, "Gain 12 -> 10, ISteps 300 -> 255."),
        ("clamp_low", ["nm583"], -2, -5, "Gain -2 -> 0, ISteps -5 -> 0."),
    ]
    for name, wl, g, i, d in sets:
        C.append(run_case("getlight_" + name, d, "GetLight('M0',%r,%d,%d)" % (wl, g, i),
                          action=getlight(wl, g, i), setup_desc={"wavelengths": wl, "gain": g, "isteps": i}))

    def read_direct(h):
        r = h.app.AS7341Read("M0", 5, 20, 1)
        return {"return": r, "ADC": dict(h.app.sysData["M0"]["AS7341"]["current"])}
    C.append(run_case("as7341read_reset", "AS7341Read with reset=1 (power cycle: 0x80=0, sleep 0.01, 0x80=1). "
                      "No channels assigned, so the SMUX is all zero.", "AS7341Read('M0',5,20,1)", action=read_direct))

    def spectrum(h):
        h.app.GetSpectrum("M0", "x10")
        return {"spectrum": dict(h.app.sysData["M0"]["AS7341"]["spectrum"])}
    C.append(run_case("getspectrum_x10", "GetSpectrum: two GetLight calls with 255 steps.", "GetSpectrum('M0','x10')",
                      action=spectrum))

    def trans(h):
        out = h.app.GetTransmission("M0", "LEDD", ["nm510"], 4, 20)
        return {"output": out}
    C.append(run_case("gettransmission_ledD", "GetTransmission: LEDD on (default 0.1), GetLight, LEDD off.",
                      "GetTransmission('M0','LEDD',['nm510'],4,20)", action=trans))

    def fail_once(h):
        h.bus.inject("raise", count=1, op="read8", addr=0x39, reg=0x95)

    def fail_twice(h):
        h.bus.inject("raise", count=100, op="read8", addr=0x39, reg=0x95)
    C.append(run_case("getlight_read_fail_once", "ADC read of reg 0x95 raises once: I2CCom returns -1 (no retry for "
                      "AS7341), decoding raises ValueError (bin(-1)), GetLight retries AS7341Read with reset=1.",
                      "GetLight('M0',['nm583'],4,10)", setup=fail_once, action=getlight(["nm583"], 4, 10),
                      setup_desc={"fault": "read8 0x39 reg 0x95 fails once"}))
    C.append(run_case("getlight_read_fail_twice", "Both attempts fail: legacy sets ADC0=1, ADC1-5=0 ('unity values').",
                      "GetLight('M0',['nm583'],4,10)", setup=fail_twice, action=getlight(["nm583"], 4, 10),
                      setup_desc={"fault": "read8 0x39 reg 0x95 always fails"}))
    return doc("as7341", "AS7341 spectrometer reads (model counts: see tools/legacy_harness/README.md).", C)


# --------------------------------------------------------------------------
# temperature.json
# --------------------------------------------------------------------------

def build_temperature():
    C = []

    def meas(which):
        def action(h):
            before = h.app.sysData["M0"]["Thermometer" + which]["current"]
            h.app.MeasureTemp("M0", which)
            return {"decoded_c": h.app.sysData["M0"]["Thermometer" + which]["current"], "previous_c": before}
        return action

    for which, temps in (("Internal", (25.0, 37.5, 0.0625, -5.25, 100.0)), ("External", (21.25, 40.0))):
        for t in temps:
            cfg = ReactorConfig(internal_c=t if which == "Internal" else 25.0,
                                external_c=t if which == "External" else 22.0)
            r = run_case("%s_%sC" % (which.lower(), t),
                         "MeasureTemp('%s'): readU16(0x05, little_endian=0) on the MCP9808 then the legacy decode "
                         "float(int(bin(raw)[6:],2))/16. The *modelled register* is the physical value for "
                         "%s degC; compare decoded_c to see what the legacy decode actually returns." % (which, t),
                         "MeasureTemp('M0','%s')" % which, reactors={"M0": cfg}, action=meas(which),
                         setup_desc={"true_temperature_c": t})
            C.append(r)

    for t in (30.0, 37.0, 4.0):
        C.append(run_case("ir_%sC" % t, "MeasureTemp('IR'): SMBus word read at 0x5A reg 0x07, "
                          "decoded as raw*0.02-273.15.", "MeasureTemp('M0','IR')",
                          reactors={"M0": ReactorConfig(ir_c=t)}, action=meas("IR"),
                          setup_desc={"true_temperature_c": t}))

    def glitch_setup(h):
        h.reactor("M0").mlx.raw_override = 63657   # 1000 degC
        h.app.sysData["M0"]["ThermometerIR"]["current"] = 29.0
    C.append(run_case("ir_glitch_1000C", "IR sensor returns an implausible 1000 degC: legacy keeps the previous "
                      "value (29.0).", "MeasureTemp('M0','IR')", setup=glitch_setup, action=meas("IR"),
                      setup_desc={"raw_word": 63657, "sysData.M0.ThermometerIR.current": 29.0}))
    return doc("temperature", "MeasureTemp traces for the three thermometers.", C)


# --------------------------------------------------------------------------
# bus_faults.json
# --------------------------------------------------------------------------

def build_bus_faults():
    C = []

    def read_int(h):
        h.app.MeasureTemp("M0", "External")
        return {"decoded_c": h.app.sysData["M0"]["ThermometerExternal"]["current"]}

    C.append(run_case("mux_readback_mismatch_once", "The multiplexer reads back the wrong mask once: "
                      "sleep(0.02), rewrite mask, read again.", "MeasureTemp('M0','External')",
                      setup=lambda h: h.bus.inject("override", count=1, value=0x02, op="mux_read"),
                      setup_desc={"fault": "first mux readRaw8 returns 0x02"}, action=read_int))
    C.append(run_case("mux_write_fails_6_times", "Multiplexer write raises 6 times: after 3 failures legacy tries "
                      "to disconnect the mux (write 0), at 5 it toggles the watchdog pin and pulses P8_15 (mux reset).",
                      "MeasureTemp('M0','External')",
                      setup=lambda h: h.bus.inject("raise", count=6, op="mux_write"),
                      setup_desc={"fault": "mux_write raises 6 times"}, action=read_int))
    C.append(run_case("device_read_fails_twice", "ThermometerExternal read raises twice (IOError), succeeds on "
                      "the third try; sleep(0.02) after each failure.", "MeasureTemp('M0','External')",
                      setup=lambda h: h.bus.inject("raise", count=2, op="read16", addr=0x1B, reg=5),
                      setup_desc={"fault": "read16 0x1B reg 5 raises twice"}, action=read_int))
    return doc("bus_faults", "Retry behaviour of I2CCom on bus errors.", C)


BUILDERS = {
    "init": build_init, "turn_off": build_turn_off, "scan": build_scan, "set_pwm": build_set_pwm,
    "laser": build_laser, "as7341": build_as7341, "temperature": build_temperature,
    "bus_faults": build_bus_faults,
}
