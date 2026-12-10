//! Reloads the I2C driver on the device (docs/hal.md, "Global bus fault").
//! Run it after every upgrade of the device's OS, which may change how that
//! works. Needs the HAL stopped; actuates nothing:
//!
//!   deploy/device-test.sh -p chibio-hal --test hw_driver_reload -- --ignored

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chibio_hal::gpio::{OutputPin, SysfsPin};
use chibio_hal::hwlock::HwLock;
use chibio_hal::i2c::{I2cBus, I2cOp, LinuxI2c};

const BUS: &str = "/dev/i2c-2";
const MUX: u8 = 0x74;

#[test]
#[ignore = "hardware: run it on the device (see the top of this file)"]
fn hw_driver_reload() {
    use std::os::unix::process::ExitStatusExt;

    let _lock = HwLock::acquire_wait(Path::new("/tmp/chibio-hw.lock"), Duration::from_secs(60)).expect("hardware lock");

    // Power: toggle the watchdog (gpio45). The multiplexer is out of reset
    // (gpio47) and the power latch's input (gpio27) high.
    let mut watchdog = SysfsPin::setup(45).unwrap();
    for n in [47, 27] {
        SysfsPin::setup(n).unwrap().set(true).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let toggler = std::thread::spawn(move || {
        while !stop2.load(Ordering::Relaxed) {
            watchdog.set(true).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            watchdog.set(false).unwrap();
            std::thread::sleep(Duration::from_millis(150));
        }
    });
    std::thread::sleep(Duration::from_secs(3));

    let mut i2c = LinuxI2c::open(BUS).unwrap();
    // The first transfer after a power cut always fails.
    let _ = i2c.exec(MUX, I2cOp::ReadByte);
    i2c.exec(MUX, I2cOp::ReadByte).expect("the bus works before the reload");

    // Another program that has the bus open: the reload must kill it.
    let bus = std::fs::File::options().read(true).write(true).open(BUS).unwrap();
    let mut other = Command::new("sleep").arg("120").stdin(Stdio::from(bus)).spawn().unwrap();

    let t0 = Instant::now();
    i2c.reload_driver().expect("reload");
    println!("reloaded in {:?}", t0.elapsed());
    assert!(t0.elapsed() < Duration::from_secs(10), "took {:?}", t0.elapsed());

    assert_eq!(other.wait().unwrap().signal(), Some(9), "the other user of the bus was not killed");
    i2c.exec(MUX, I2cOp::ReadByte).expect("the bus works after the reload");
    let control = std::fs::read_to_string("/sys/class/i2c-dev/i2c-2/device/../power/control").unwrap();
    assert_eq!(control.trim(), "on", "the controller is not kept awake");

    stop.store(true, Ordering::Relaxed);
    toggler.join().unwrap();
}
