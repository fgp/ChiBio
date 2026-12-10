// thermostat.rhai: keeps the culture warm; coordinates with nobody.

describe(#{ title: "Thermostat", description: "Keeps the culture at the target temperature." });
own(["heater"]);
export("target", #{ default: 37.0, unit: "°C", min: 0.0, max: 50.0, writable: true, record: true,
                    role: "temperature_setpoint", label: "Target temperature", step: 0.5, precision: 1 });

const PERIOD = 30.0;

on(every(PERIOD), "handle_tick");

persist.integral = 0.0;

fn handle_tick(info) { measure(#{ temperatures: true }, "handle_temperatures"); }

fn handle_temperatures(info, result) {
    let e = thermostat.target - result.temperatures.ir;
    let p = 0.5 * e;
    if e.abs() < 2.0 {
        p = 0.25 * e;
        persist.integral = clamp(persist.integral + 0.0005 * PERIOD * e, 0.0, 1.0);
    }
    hw.heater.duty = clamp(p + persist.integral, 0.0, 1.0);
}
