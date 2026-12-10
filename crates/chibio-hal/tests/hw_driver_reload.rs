//! Reloads the I2C driver on the device (docs/hal.md, "Global bus fault").
//! Run these after every upgrade of the device's OS, which may change how
//! that works. They need the HAL stopped and actuate nothing:
//!
//!   deploy/device-test.sh -p chibio-hal --test hw_driver_reload -- --ignored
//!
//! **`hw_crashed_driver_reload` crashes the driver in the kernel.** If the
//! reload then fails, the device needs a reboot. To leave it out, add
//! `--exact hw_driver_reload`.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

use chibio_hal::gpio::{OutputPin, SysfsPin};
use chibio_hal::hwlock::HwLock;
use chibio_hal::i2c::{I2cBus, I2cError, I2cOp, LinuxI2c};

const BUS: &str = "/dev/i2c-2";
const MUX: u8 = 0x74;
/// The bus controller, and how the name of its interrupt thread ends.
const CONTROLLER: &str = "4819c000";
const POWER: &str = "/sys/class/i2c-dev/i2c-2/device/../power/control";

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The bus, powered, and the hardware lock.
struct Rig {
    i2c: LinuxI2c,
    stop: Arc<AtomicBool>,
    toggler: Option<JoinHandle<()>>,
    // Last, so that it is released last.
    _lock: HwLock,
}

impl Rig {
    fn start() -> Rig {
        let lock = HwLock::acquire_wait(Path::new("/tmp/chibio-hw.lock"), Duration::from_secs(60)).expect("hardware lock");
        // Power: toggle the watchdog (gpio45). The multiplexer is out of
        // reset (gpio47) and the power latch's input (gpio27) high.
        let mut watchdog = SysfsPin::setup(45).unwrap();
        for n in [47, 27] {
            SysfsPin::setup(n).unwrap().set(true).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let toggler = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                watchdog.set(true).unwrap();
                sleep(ms(50));
                watchdog.set(false).unwrap();
                sleep(ms(150));
            }
        });
        sleep(ms(3000));
        let i2c = LinuxI2c::open(BUS).unwrap();
        let mut rig = Rig { i2c, stop, toggler: Some(toggler), _lock: lock };
        // The first transfer after a power cut always fails.
        let _ = rig.transfer();
        rig.transfer().expect("the bus works before the reload");
        rig
    }

    fn transfer(&mut self) -> Result<u16, I2cError> {
        self.i2c.exec(MUX, I2cOp::ReadByte)
    }

    /// Reloads the driver while another program has the bus open.
    fn reload(&mut self) {
        use std::os::unix::process::ExitStatusExt;

        let bus = std::fs::File::options().read(true).write(true).open(BUS).unwrap();
        let mut other = Command::new("sleep").arg("120").stdin(Stdio::from(bus)).spawn().unwrap();
        let t0 = Instant::now();
        self.i2c.reload_driver().expect("reload");
        println!("reloaded in {:?}", t0.elapsed());
        assert!(t0.elapsed() < Duration::from_secs(10), "took {:?}", t0.elapsed());
        assert_eq!(other.wait().unwrap().signal(), Some(9), "the other user of the bus was not killed");
        for _ in 0..10 {
            self.transfer().expect("the bus works after the reload");
        }
        assert_eq!(std::fs::read_to_string(POWER).unwrap().trim(), "on", "the controller is not kept awake");
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.toggler.take() {
            let _ = t.join();
        }
    }
}

/// The threads whose name `f` accepts.
fn threads(f: impl Fn(&str) -> bool) -> Vec<i32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| f(c.trim())))
        .collect()
}

fn irq_thread() -> Option<i32> {
    threads(|c| c.starts_with("irq/") && c.ends_with(CONTROLLER)).first().copied()
}

/// Makes the thread `pid` (0: the calling one) real-time with priority
/// `prio`, or an ordinary one (0).
fn set_priority(pid: i32, prio: i32) {
    let policy = if prio > 0 { libc::SCHED_FIFO } else { libc::SCHED_OTHER };
    // SAFETY: the kernel reads a `struct sched_param`, one int. (The libc
    // function is a stub in musl.)
    let r = unsafe { libc::syscall(libc::SYS_sched_setscheduler, pid, policy, &prio as *const i32) };
    // A kernel worker may be gone by now.
    assert!(r == 0 || pid != 0, "sched_setscheduler: {}", std::io::Error::last_os_error());
}

/// Restores the priorities and the controller's power management.
struct Restore {
    workers: Vec<i32>,
    irq: i32,
}

impl Drop for Restore {
    fn drop(&mut self) {
        for w in &self.workers {
            set_priority(*w, 0);
        }
        // Gone if the driver crashed.
        set_priority(self.irq, 50);
        set_priority(0, 0);
        let _ = std::fs::write(POWER, "on");
    }
}

/// Crashes the I2C driver: its interrupt thread is kept from running until
/// the idle controller has been put to sleep, and then accesses it.
fn crash_driver(rig: &mut Rig) {
    const BUSY: Duration = ms(300);
    let irq = irq_thread().expect("the interrupt thread of the I2C driver");
    // Occupies the CPU for `BUSY` when told to.
    let (go, wait) = mpsc::channel::<()>();
    let hog = std::thread::spawn(move || {
        set_priority(0, 40);
        while wait.recv().is_ok() {
            let t0 = Instant::now();
            while t0.elapsed() < BUSY {}
        }
    });
    // These put the controller to sleep.
    let restore = Restore { workers: threads(|c| c.starts_with("kworker/")), irq };
    std::fs::write(POWER, "auto").unwrap();
    for w in &restore.workers {
        set_priority(*w, 50);
    }
    set_priority(irq, 0);
    set_priority(0, 60);
    let mut crashed = false;
    for _ in 0..10 {
        sleep(ms(500));
        go.send(()).unwrap();
        let r = rig.transfer();
        sleep(BUSY + ms(300));
        crashed = irq_thread() != Some(irq);
        println!("transfer: {r:?}, crashed: {crashed}");
        if crashed {
            break;
        }
    }
    drop(restore);
    drop(go);
    hog.join().unwrap();
    assert!(crashed, "the driver does not crash any more: nothing to test");
    assert!(rig.transfer().is_err(), "the bus works although the driver crashed");
}

#[test]
#[ignore = "hardware: run it on the device (see the top of this file)"]
fn hw_driver_reload() {
    Rig::start().reload();
}

#[test]
#[ignore = "hardware: CRASHES THE I2C DRIVER of the device (see the top of this file)"]
fn hw_crashed_driver_reload() {
    let mut rig = Rig::start();
    crash_driver(&mut rig);
    rig.reload();
    assert!(irq_thread().is_some(), "no interrupt thread after the reload");
}
