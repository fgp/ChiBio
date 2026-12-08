"""Fake hardware for running the legacy Chi.Bio ``app.py`` off-target.

Contents
  * ``Recorder``        - ordered log of every bus / GPIO / sleep operation.
  * ``Bus``             - the I2C bus: TCA9548 multiplexer at 0x74 + one
                          ``ReactorModel`` per populated multiplexer channel.
  * chip models         - MCP9808, MLX90614, AS7341, PCA9685, DAC.
  * ``install_fakes``   - builds the fake ``Adafruit_GPIO.I2C``,
                          ``Adafruit_BBIO.GPIO``, ``smbus2`` and ``serial``
                          modules and injects them into ``sys.modules``.

Everything is deterministic: there is no randomness and no wall-clock time.
"""
import sys
import types

# --------------------------------------------------------------------------
# Recorder
# --------------------------------------------------------------------------


class Recorder:
    """Ordered list of operations.  See README.md for the record schema."""

    SLEEP_MIN = 0.01  # sleeps shorter than this (bus settle times) are not recorded

    def __init__(self):
        self.records = []

    def clear(self):
        self.records = []

    def mark(self):
        return len(self.records)

    def since(self, mark):
        return [dict(r) for r in self.records[mark:]]

    def add(self, op, addr=None, reg=None, value=None, slot=None, **extra):
        rec = {"op": op, "addr": addr, "reg": reg, "value": value, "slot": slot}
        rec.update(extra)
        self.records.append(rec)
        return rec


class VirtualClock:
    """Virtual time: ``time.sleep`` advances it, nothing really sleeps."""

    def __init__(self, recorder):
        self.t = 0.0
        self.rec = recorder
        self.on_sleep = None  # optional hook(seconds); may mutate legacy state

    def sleep(self, seconds):
        seconds = float(seconds)
        self.t += seconds
        if seconds >= Recorder.SLEEP_MIN:
            self.rec.add("sleep", value=round(seconds, 6))
        if self.on_sleep is not None:
            self.on_sleep(seconds)


class LegacyExit(Exception):
    """Raised instead of ``os._exit`` (which would kill the harness)."""

    def __init__(self, code):
        super().__init__("os._exit(%r)" % (code,))
        self.code = code


# --------------------------------------------------------------------------
# Chip models.  Each chip implements byte-level register access; word reads
# return the two bytes in the order the chip puts them on the wire.
# --------------------------------------------------------------------------


class Chip:
    def read_byte(self, reg):
        raise IOError("register 0x%02X not readable" % reg)

    def write_byte(self, reg, val):
        pass

    def read_word_bytes(self, reg):
        """Two bytes in wire order (first byte received, second byte)."""
        return self.read_byte(reg), self.read_byte(reg + 1)

    def write_word_bytes(self, reg, b0, b1):
        self.write_byte(reg, b0)
        self.write_byte(reg + 1, b1)


class Mcp9808(Chip):
    """Ambient thermometer. Register 0x05 is sent MSB first.

    Temperature register: bits 15-13 are the alert flags (TA>=TCRIT, TA>TUPPER,
    TA<TLOWER), bit 12 the sign, bits 11-0 the magnitude in 1/16 degC
    (13-bit two's complement for negatives).  The limit registers are at their
    power-up value 0 degC, so for any temperature >0 degC flags 15 and 14 are
    set (e.g. 25 degC reads 0xC190).  The legacy ``bin(x)[6:]`` decode relies
    on exactly this.
    """

    def __init__(self, temp_c):
        self.temp_c = temp_c

    def temp_register(self):
        t = self.temp_c
        raw = int(round(abs(t) * 16)) & 0x0FFF
        word = ((~raw + 1) & 0x1FFF) if t < 0 else raw
        flags = (int(t >= 0) << 15) | (int(t > 0) << 14) | (int(t < 0) << 13)
        return flags | word

    def regs16(self, reg):
        return {0x01: 0x0000, 0x05: self.temp_register(), 0x06: 0x0054, 0x07: 0x0400}[reg]

    def read_word_bytes(self, reg):
        w = self.regs16(reg)
        return (w >> 8) & 0xFF, w & 0xFF

    def read_byte(self, reg):
        return self.read_word_bytes(reg)[0]


class Mlx90614(Chip):
    """IR thermometer, SMBus word reads, LSB first."""

    def __init__(self, temp_c, id_words):
        self.temp_c = temp_c
        self.id_words = list(id_words)
        self.raw_override = None  # force a raw TOBJ1 word (e.g. the 1000 degC glitch)

    def word(self, reg):
        if reg == 0x07:  # TOBJ1
            if self.raw_override is not None:
                return self.raw_override & 0xFFFF
            return int(round((self.temp_c + 273.15) / 0.02)) & 0xFFFF
        if 0x3C <= reg <= 0x3F:
            return self.id_words[reg - 0x3C] & 0xFFFF
        raise IOError("MLX90614 register 0x%02X not modelled" % reg)

    def read_word_bytes(self, reg):
        w = self.word(reg)
        return w & 0xFF, (w >> 8) & 0xFF

    def read_byte(self, reg):
        return self.read_word_bytes(reg)[0]


class Pca9685(Chip):
    """16 channel PWM chip.  Stores written registers, returns them on read.

    Modelled quirks: PRESCALE (0xFE) can only be written while MODE1.SLEEP is
    set; writes to the ALL_LED_* registers (0xFA-0xFD) are broadcast to every
    channel's registers (and also stored, so they read back).
    """

    def __init__(self):
        self.regs = [0] * 256
        self.reset()
        self.drop_writes = {}  # reg -> number of upcoming writes to silently ignore

    def reset(self):
        self.regs = [0] * 256
        self.regs[0x00] = 0x11
        self.regs[0x01] = 0x04
        self.regs[0x02], self.regs[0x03], self.regs[0x04], self.regs[0x05] = 0xE2, 0xE4, 0xE8, 0xE0
        self.regs[0xFD] = 0x10
        self.regs[0xFE] = 0x1E

    @property
    def pwm_frequency_hz(self):
        return 25_000_000 / (4096 * (self.regs[0xFE] + 1))

    def duty(self, off_l_reg):
        """Duty fraction of a channel given its LEDn_OFF_L register (ON time assumed 0)."""
        lo, hi = self.regs[off_l_reg], self.regs[off_l_reg + 1]
        return (((hi & 0x0F) << 8) | lo) / 4096.0

    def read_byte(self, reg):
        return self.regs[reg]

    def write_byte(self, reg, val):
        val &= 0xFF
        if self.drop_writes.get(reg, 0) > 0:
            self.drop_writes[reg] -= 1
            return
        if reg == 0xFE and not (self.regs[0x00] & 0x10):
            return  # prescale is write-protected unless sleeping
        self.regs[reg] = val
        if 0xFA <= reg <= 0xFD:
            for ch in range(16):
                self.regs[0x06 + 4 * ch + (reg - 0xFA)] = val


class Dac(Chip):
    """Laser DAC at 0x48.  Legacy writes (first byte, second byte) as a (reg, value) pair."""

    def __init__(self):
        self.words = []  # every (hi, lo) written, in order

    @property
    def last_word(self):
        return ((self.words[-1][0] << 8) | self.words[-1][1]) if self.words else 0

    def write_byte(self, reg, val):
        self.words.append((reg & 0xFF, val & 0xFF))

    def read_byte(self, reg):
        return self.words[-1][1] if self.words else 0


AS7341_PIXELS = {  # SMUX RAM address -> (channel on nibble A (high), channel on nibble B (low))
    0x00: ("nm470", None), 0x01: (None, "nm410"), 0x02: (None, None), 0x03: ("nm670", None),
    0x04: (None, "nm583"), 0x05: ("nm510", "nm440"), 0x06: ("nm550", None), 0x07: (None, "nm620"),
    0x08: ("CLEAR", None), 0x09: ("nm550", None), 0x0A: (None, "nm620"), 0x0B: (None, None),
    0x0C: ("nm440", None), 0x0D: (None, "nm510"), 0x0E: ("nm583", "nm670"), 0x0F: ("nm470", None),
    0x10: ("ExtGPIO", "nm410"), 0x11: ("CLEAR", "ExtINT"), 0x12: ("DARK", None),
    0x13: ("FLICKER", "NIR"),
}


class As7341(Chip):
    """Spectrometer: answers STATUS / ADC reads with counts derived from the
    SMUX RAM written by the legacy code, the gain / integration registers and
    the reactor's LED state (``ReactorModel.channel_signal``).

    Simplified on purpose: counts are computed from the *current* state at
    the time of the read; every photodiode channel routed to an ADC
    contributes its signal once.  Registers 0x00-0x13 are the SMUX RAM.
    """

    def __init__(self, reactor):
        self.reactor = reactor
        self.regs = [0] * 256
        self.smux = [0] * 0x14
        self.fixed_counts = None  # optional list of 6 ints overriding the model

    def adc_counts(self):
        if self.fixed_counts is not None:
            return list(self.fixed_counts)
        g = self.regs[0xAA] & 0x1F
        gain_mult = 0.5 if g == 0 else float(2 ** (g - 1))
        factor = (self.regs[0x81] + 1) / 256.0 * gain_mult
        per_adc = [set() for _ in range(6)]
        for addr, chans in AS7341_PIXELS.items():
            byte = self.smux[addr]
            for chan, nib in ((chans[0], byte >> 4), (chans[1], byte & 0x0F)):
                if chan is not None and 1 <= nib <= 6:
                    per_adc[nib - 1].add(chan)
        return [int(min(65535, round(sum(self.reactor.channel_signal(c) for c in s) * factor)))
                for s in per_adc]

    def read_byte(self, reg):
        if reg == 0x94:
            return 0x01  # ASTATUS: AVALID, no saturation
        if 0x95 <= reg <= 0xA0:
            adc, hl = divmod(reg - 0x95, 2)
            c = self.adc_counts()[adc]
            return (c >> 8) & 0xFF if hl else c & 0xFF
        if reg < 0x14:
            return self.smux[reg]
        return self.regs[reg]

    def write_byte(self, reg, val):
        val &= 0xFF
        if reg < 0x14:
            self.smux[reg] = val
        else:
            self.regs[reg] = val


# --------------------------------------------------------------------------
# One reactor and the whole bus
# --------------------------------------------------------------------------

# PWM channel ONL register -> {photodiode channel: counts per unit duty at factor 1}
DEFAULT_LED_RESPONSE = {
    0x0E: {"nm410": 6000},                  # LEDA 395 nm
    0x16: {"nm440": 6000, "nm470": 6000},   # LEDB 457 nm
    0x0A: {"nm510": 6000},                  # LEDC 500 nm
    0x1A: {"nm510": 3000, "nm550": 6000},   # LEDD 523 nm
    0x22: {"nm583": 4000, "nm620": 2000},   # LEDE 595 nm
    0x1E: {"nm620": 6000},                  # LEDF 623 nm
    0x2E: {"nm550": 4000, "nm583": 2000},   # LEDI 550 nm
}
V1_ONLY = {0x12: {"nm583": 20000, "CLEAR": 20000, "nm470": 8000}}   # LEDG (white), V1 hardware
V2_ONLY = {0x26: {"nm583": 20000, "nm620": 8000}}                   # LEDH (600 nm), V2 hardware
DAC_RESPONSE = {"nm670": 12000, "nm620": 3000}                      # 650 nm laser


class ReactorConfig:
    def __init__(self, internal_c=25.0, external_c=22.0, ir_c=24.5, id_words=(4660, 22136, 39030, 52651),
                 led_version=1, ambient=50, clear_ambient=120, led_response=None):
        self.internal_c = internal_c
        self.external_c = external_c
        self.ir_c = ir_c
        self.id_words = tuple(id_words)
        self.led_version = led_version
        self.ambient = ambient
        self.clear_ambient = clear_ambient
        self.led_response = led_response


class ReactorModel:
    def __init__(self, cfg=None):
        cfg = cfg or ReactorConfig()
        self.cfg = cfg
        self.mcp_int = Mcp9808(cfg.internal_c)
        self.mcp_ext = Mcp9808(cfg.external_c)
        self.mlx = Mlx90614(cfg.ir_c, cfg.id_words)
        self.pwm = Pca9685()      # 0x60 reactor board
        self.pumps = Pca9685()    # 0x61 pump board
        self.dac = Dac()
        self.as7341 = As7341(self)
        self.chips = {0x18: self.mcp_int, 0x1B: self.mcp_ext, 0x5A: self.mlx, 0x60: self.pwm,
                      0x61: self.pumps, 0x48: self.dac, 0x39: self.as7341}
        resp = {k: dict(v) for k, v in DEFAULT_LED_RESPONSE.items()}
        resp.update(V1_ONLY if cfg.led_version == 1 else V2_ONLY)
        if cfg.led_response:
            resp.update(cfg.led_response)
        self.led_response = resp

    def channel_signal(self, channel):
        if channel == "CLEAR":
            sig = self.cfg.clear_ambient
        elif channel == "DARK":
            sig = 0
        else:
            sig = self.cfg.ambient
        for onl, chans in self.led_response.items():
            if channel in chans:
                sig += self.pwm.duty(onl + 2) * chans[channel]
        if channel in DAC_RESPONSE:
            sig += min(1.0, self.dac.last_word / 4095.0) * DAC_RESPONSE[channel]
        return sig


class Bus:
    """The I2C bus with the multiplexer at 0x74 and up to 8 reactors."""

    MUX_ADDR = 0x74

    def __init__(self, recorder, reactors):
        self.rec = recorder
        self.reactors = {}  # slot index -> ReactorModel
        for slot, cfg in reactors.items():
            idx = int(slot[1:]) if isinstance(slot, str) else int(slot)
            self.reactors[idx] = cfg if isinstance(cfg, ReactorModel) else ReactorModel(cfg)
        self.mask = 0
        self.faults = []

    # ---- fault injection ------------------------------------------------
    def inject(self, action, count=1, value=None, **match):
        """Make the next ``count`` matching operations misbehave.

        ``action``: "raise" (IOError), "override" (reads return ``value``),
        "drop" (write has no effect).  ``match`` keys: op, addr, reg, slot.
        """
        self.faults.append({"match": match, "action": action, "value": value, "count": count})

    def _fault(self, op, addr, reg, slot):
        key = {"op": op, "addr": addr, "reg": reg, "slot": slot}
        for f in self.faults:
            if f["count"] > 0 and all(key[k] == v for k, v in f["match"].items()):
                f["count"] -= 1
                return f
        return None

    # ---- routing --------------------------------------------------------
    def slot(self):
        m = self.mask
        if m and (m & (m - 1)) == 0:
            return "M%d" % (m.bit_length() - 1)
        return None

    def _chip(self, addr):
        slot = self.slot()
        if slot is None:
            raise IOError("no mux channel selected / ambiguous (mask=0x%02X)" % self.mask)
        reactor = self.reactors.get(int(slot[1:]))
        if reactor is None or addr not in reactor.chips:
            raise IOError("no device 0x%02X on %s" % (addr, slot))
        return reactor.chips[addr]

    # ---- multiplexer ----------------------------------------------------
    def mux_write(self, reg, value):
        value &= 0xFF
        f = self._fault("mux_write", self.MUX_ADDR, reg, None)
        if f and f["action"] == "raise":
            self.rec.add("mux_write", self.MUX_ADDR, reg, value, None, err=True)
            raise IOError("injected mux write failure")
        if not (f and f["action"] == "drop"):
            self.mask = value  # TCA9548: the control register is the last byte written
        self.rec.add("mux_write", self.MUX_ADDR, reg, value, None)

    def mux_read(self):
        f = self._fault("mux_read", self.MUX_ADDR, None, None)
        if f and f["action"] == "raise":
            self.rec.add("mux_read", self.MUX_ADDR, None, None, None, err=True)
            raise IOError("injected mux read failure")
        v = f["value"] if f and f["action"] == "override" else self.mask
        self.rec.add("mux_read", self.MUX_ADDR, None, v, None)
        return v

    # ---- device operations ---------------------------------------------
    def _dev_op(self, op, addr, reg, wvalue, fn, **extra):
        slot = self.slot()
        f = self._fault(op, addr, reg, slot)
        is_read = wvalue is None
        try:
            if f and f["action"] == "raise":
                raise IOError("injected failure")
            chip = self._chip(addr)
            if f and f["action"] == "drop":
                result = wvalue
            else:
                result = fn(chip)
            if f and f["action"] == "override":
                result = f["value"]
        except IOError:
            self.rec.add(op, addr, reg, wvalue, slot, err=True, **extra)
            raise
        self.rec.add(op, addr, reg, result if is_read else wvalue, slot, **extra)
        return result

    def write8(self, addr, reg, value):
        value &= 0xFF
        if addr == self.MUX_ADDR:
            return self.mux_write(reg, value)
        return self._dev_op("write8", addr, reg, value, lambda c: c.write_byte(reg, value))

    def read8(self, addr, reg):
        return self._dev_op("read8", addr, reg, None, lambda c: c.read_byte(reg) & 0xFF)

    def write16(self, addr, reg, value):
        value &= 0xFFFF
        return self._dev_op("write16", addr, reg, value,
                            lambda c: c.write_word_bytes(reg, value & 0xFF, value >> 8))

    def read16(self, addr, reg, little_endian=True):
        def fn(c):
            b0, b1 = c.read_word_bytes(reg)
            word = (b0 | (b1 << 8)) & 0xFFFF       # what the kernel SMBus read returns
            if not little_endian:                  # Adafruit_GPIO.I2C.Device.readU16
                word = ((word << 8) & 0xFF00) + (word >> 8)
            return word
        return self._dev_op("read16", addr, reg, None, fn, le=bool(little_endian))

    def smbus_read_word(self, addr, reg):
        def fn(c):
            b0, b1 = c.read_word_bytes(reg)
            return (b0 | (b1 << 8)) & 0xFFFF
        return self._dev_op("smbus_read_word", addr, reg, None, fn)

    # ---- state dumps for fixtures --------------------------------------
    def register_dump(self, slot):
        """PCA9685 registers that differ from power-on defaults, plus all DAC writes."""
        r = self.reactors[int(slot[1:])]
        ref = Pca9685()
        out = {}
        for name, chip in (("pca9685_0x60", r.pwm), ("pca9685_0x61", r.pumps)):
            out[name] = {"0x%02X" % i: v for i, v in enumerate(chip.regs) if v != ref.regs[i]}
        out["dac_0x48_writes"] = [list(w) for w in r.dac.words]
        return out


# --------------------------------------------------------------------------
# Module injection
# --------------------------------------------------------------------------


def install_fakes(bus, recorder):
    """Create the fake modules and register them in ``sys.modules``."""

    class Device:
        def __init__(self, address, busnum=None, i2c_interface=None, **kw):
            self._address = address
            self._busnum = busnum

        def write8(self, register, value):
            bus.write8(self._address, register, value)

        def write16(self, register, value):
            bus.write16(self._address, register, value)

        def readRaw8(self):
            if self._address != Bus.MUX_ADDR:
                raise IOError("readRaw8 only modelled for the multiplexer")
            return bus.mux_read() & 0xFF

        def readU8(self, register):
            return bus.read8(self._address, register) & 0xFF

        def readU16(self, register, little_endian=True):
            return bus.read16(self._address, register, little_endian) & 0xFFFF

    i2c = types.ModuleType("Adafruit_GPIO.I2C")
    i2c.Device = Device
    i2c.get_i2c_device = lambda address, busnum=None, i2c_interface=None, **kw: Device(address, busnum)
    pkg = types.ModuleType("Adafruit_GPIO")
    pkg.I2C = i2c
    pkg.__path__ = []

    gpio = types.ModuleType("Adafruit_BBIO.GPIO")
    gpio.OUT, gpio.IN, gpio.HIGH, gpio.LOW = "OUT", "IN", 1, 0
    gpio.setup = lambda pin, direction, **kw: recorder.add("gpio", kind="setup", pin=pin, value=direction)
    gpio.output = lambda pin, value: recorder.add("gpio", kind="output", pin=pin, value=int(value))
    bbio = types.ModuleType("Adafruit_BBIO")
    bbio.GPIO = gpio
    bbio.__path__ = []

    class SMBus:
        def __init__(self, bus_no=None, bus=None, **kw):
            self.bus = bus if bus is not None else bus_no

        def read_word_data(self, i2c_addr, register, force=None):
            return bus.smbus_read_word(i2c_addr, register)

    sm = types.ModuleType("smbus2")
    sm.SMBus = SMBus

    ser = types.ModuleType("serial")  # imported but unused by app.py

    sys.modules.update({
        "Adafruit_GPIO": pkg, "Adafruit_GPIO.I2C": i2c,
        "Adafruit_BBIO": bbio, "Adafruit_BBIO.GPIO": gpio,
        "smbus2": sm, "serial": ser,
    })
    return i2c, gpio, sm
