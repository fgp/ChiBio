//! Raw I2C access: the [`I2cBus`] trait, its error classes, and the Linux
//! implementation over `/dev/i2c-N` (SMBus ioctls, like the legacy
//! `Adafruit_GPIO.I2C` / `smbus2` libraries).
//!
//! Every transfer the legacy code made is one of the SMBus primitives in
//! [`I2cOp`], so the drivers keep the legacy wire format exactly.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One SMBus transfer to a 7-bit address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum I2cOp {
    /// `read_byte` (no register; the multiplexer read-back).
    ReadByte,
    /// `write_byte_data(reg, value)` (legacy `write8`).
    WriteByteData(u8, u8),
    /// `read_byte_data(reg)` (legacy `readU8`).
    ReadByteData(u8),
    /// `read_word_data(reg)`: the first byte on the wire is the **low** byte
    /// of the result (SMBus order). Big-endian chips (MCP9808) need a swap.
    ReadWordData(u8),
}

/// How a transfer failed. The classification drives the bus fault model
/// (docs/hal.md, "Faults and recovery").
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum I2cError {
    /// The address (or a data byte) was not acknowledged (`ENXIO`,
    /// `EREMOTEIO`): nothing there, or a transient glitch. Retryable.
    #[error("NACK: {0}")]
    Nack(String),
    /// The bus did not complete the transfer (`ETIMEDOUT`, `EBUSY`,
    /// `EAGAIN`): SDA/SCL held low, i.e. a jam if it happens while a slot is
    /// selected.
    #[error("bus timeout: {0}")]
    Timeout(String),
    /// Any other I/O error.
    #[error("I/O error: {0}")]
    Other(String),
}

impl I2cError {
    /// Classifies an errno from the Linux I2C ioctls.
    pub fn from_errno(errno: i32, context: &str) -> I2cError {
        let msg = format!("{context}: {}", std::io::Error::from_raw_os_error(errno));
        match errno {
            libc::ENXIO | libc::EREMOTEIO => I2cError::Nack(msg),
            libc::ETIMEDOUT | libc::EBUSY | libc::EAGAIN => I2cError::Timeout(msg),
            _ => I2cError::Other(msg),
        }
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, I2cError::Timeout(_))
    }
}

/// A raw I2C bus (no multiplexer logic). Implemented by [`LinuxI2c`] and
/// [`crate::fake::FakeBus`].
pub trait I2cBus: Send {
    /// Performs one transfer. Returns the byte/word read (0 for writes).
    fn exec(&mut self, addr: u8, op: I2cOp) -> Result<u16, I2cError>;

    /// Reloads the driver of the bus controller, if there is one: the last
    /// resort when nothing else frees the bus. May take seconds.
    fn reload_driver(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Linux /dev/i2c-N
// ---------------------------------------------------------------------------

const I2C_SLAVE: libc::c_ulong = 0x0703;
const I2C_SMBUS: libc::c_ulong = 0x0720;
const I2C_SMBUS_READ: u8 = 1;
const I2C_SMBUS_WRITE: u8 = 0;
const I2C_SMBUS_BYTE: u32 = 1;
const I2C_SMBUS_BYTE_DATA: u32 = 2;
const I2C_SMBUS_WORD_DATA: u32 = 3;

#[repr(C)]
struct SmbusIoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut SmbusData,
}

/// `union i2c_smbus_data` (34 bytes: block[I2C_SMBUS_BLOCK_MAX + 2]).
#[repr(C)]
struct SmbusData {
    block: [u8; 34],
}

/// `/dev/i2c-N` through the SMBus ioctls.
pub struct LinuxI2c {
    path: PathBuf,
    /// The device number: how other users of the bus are recognised.
    rdev: u64,
    /// `None` if the bus did not come back after a driver reload.
    file: Option<File>,
    current_addr: Option<u8>,
    controller: Option<Controller>,
}

/// The platform device (in sysfs) that drives an I2C bus.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Controller {
    device: PathBuf,
    driver: PathBuf,
}

impl Controller {
    /// The controller of the bus `name` (e.g. `i2c-2`).
    fn find(sys: &Path, name: &str) -> std::io::Result<Controller> {
        let bus = sys.join("class/i2c-dev").join(name).join("device").canonicalize()?;
        let device = bus.parent().ok_or(std::io::ErrorKind::NotFound)?.to_path_buf();
        let driver = device.join("driver").canonicalize()?;
        Ok(Controller { device, driver })
    }

    /// Keeps the controller powered while the bus is idle. Otherwise the
    /// kernel switches its clock off between transfers, and a late interrupt
    /// of a transfer that timed out then crashes the driver: no transfer
    /// works any more.
    fn keep_awake(&self) {
        let p = self.device.join("power/control");
        if let Err(e) = std::fs::write(&p, "on") {
            tracing::warn!(path = %p.display(), error = %e, "cannot keep the I2C controller awake");
        }
    }

    /// Unbinds the driver from the controller and binds it again. The unbind
    /// lasts until no program has the bus open any more; `free_bus` is called
    /// every 100 ms until then, to make them close it. Unbinding first means
    /// that (almost) nobody can open the bus anew meanwhile.
    fn rebind(&self, mut free_bus: impl FnMut()) -> std::io::Result<()> {
        let id = self.device.file_name().ok_or(std::io::ErrorKind::NotFound)?.to_string_lossy().into_owned();
        let (path, id2) = (self.driver.join("unbind"), id.clone());
        let unbind = std::thread::Builder::new().name("i2c-unbind".into()).spawn(move || std::fs::write(path, id2))?;
        loop {
            free_bus();
            std::thread::sleep(Duration::from_millis(100));
            if unbind.is_finished() {
                break;
            }
        }
        // Fails if it is unbound already (an earlier bind failed).
        if let Ok(Err(e)) = unbind.join() {
            tracing::warn!(error = %e, "unbinding the I2C driver");
        }
        std::fs::write(self.driver.join("bind"), &id)
    }
}

/// The other processes that have the character device `rdev` open. Goes by
/// the device number, as the device file may be gone already.
fn users_of(rdev: u64) -> Vec<libc::pid_t> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(procs) = std::fs::read_dir("/proc") else { return Vec::new() };
    procs
        .flatten()
        .filter_map(|p| p.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| *pid != std::process::id())
        .filter(|pid| {
            std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                fds.flatten()
                    .filter_map(|fd| std::fs::metadata(fd.path()).ok())
                    .any(|m| m.file_type().is_char_device() && m.rdev() == rdev)
            })
        })
        .map(|pid| pid as libc::pid_t)
        .collect()
}

/// How long a reloaded driver may take to bring the bus device back.
const REOPEN_WAIT: Duration = Duration::from_secs(1);

impl LinuxI2c {
    /// Opens the bus device, e.g. `/dev/i2c-2`, and keeps its controller
    /// awake.
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<LinuxI2c> {
        let path = path.as_ref().to_path_buf();
        let file = Self::open_dev(&path)?;
        let rdev = std::os::unix::fs::MetadataExt::rdev(&file.metadata()?);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let controller = Controller::find(Path::new("/sys"), &name)
            .inspect_err(|e| tracing::warn!(bus = name, error = %e, "cannot find the I2C controller in sysfs"))
            .ok();
        if let Some(c) = &controller {
            c.keep_awake();
        }
        Ok(LinuxI2c { path, rdev, file: Some(file), current_addr: None, controller })
    }

    fn open_dev(path: &Path) -> std::io::Result<File> {
        OpenOptions::new().read(true).write(true).open(path)
    }

    /// The open bus; a missing one counts as a bus that does not work.
    fn fd(&self) -> Result<std::os::fd::RawFd, I2cError> {
        self.file.as_ref().map(|f| f.as_raw_fd()).ok_or_else(|| I2cError::Timeout("the I2C driver is not loaded".into()))
    }

    fn set_addr(&mut self, addr: u8) -> Result<(), I2cError> {
        if self.current_addr == Some(addr) {
            return Ok(());
        }
        // SAFETY: I2C_SLAVE takes the address as an integer argument.
        let r = unsafe { libc::ioctl(self.fd()?, I2C_SLAVE as _, libc::c_ulong::from(addr)) };
        if r < 0 {
            self.current_addr = None;
            return Err(I2cError::from_errno(errno(), &format!("I2C_SLAVE 0x{addr:02x}")));
        }
        self.current_addr = Some(addr);
        Ok(())
    }

    fn smbus(&mut self, read_write: u8, command: u8, size: u32, data: &mut SmbusData) -> Result<(), I2cError> {
        let mut args = SmbusIoctlData { read_write, command, size, data };
        // SAFETY: `args` and `data` outlive the call; the kernel reads/writes
        // at most 34 bytes of `data`.
        let r = unsafe { libc::ioctl(self.fd()?, I2C_SMBUS as _, &mut args as *mut SmbusIoctlData) };
        if r < 0 { Err(I2cError::from_errno(errno(), "I2C_SMBUS")) } else { Ok(()) }
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

impl I2cBus for LinuxI2c {
    fn reload_driver(&mut self) -> std::io::Result<()> {
        let Some(c) = self.controller.clone() else {
            return Err(std::io::Error::other("the I2C controller was not found in sysfs"));
        };
        self.current_addr = None;
        let (file, rdev) = (&mut self.file, self.rdev);
        let mut killed = std::collections::BTreeSet::new();
        c.rebind(|| {
            *file = None;
            for pid in users_of(rdev) {
                if killed.insert(pid) {
                    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
                    tracing::error!(pid, name = name.trim(), "killing a process that keeps the I2C bus open: the driver must be reloaded");
                }
                // SAFETY: plain syscall.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        })?;
        c.keep_awake();
        let t0 = std::time::Instant::now();
        self.file = loop {
            match Self::open_dev(&self.path) {
                Ok(f) => break Some(f),
                Err(e) if t0.elapsed() > REOPEN_WAIT => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        Ok(())
    }

    fn exec(&mut self, addr: u8, op: I2cOp) -> Result<u16, I2cError> {
        self.set_addr(addr)?;
        let mut data = SmbusData { block: [0; 34] };
        let ctx = |e: I2cError| match e {
            I2cError::Nack(m) => I2cError::Nack(format!("0x{addr:02x} {op:?}: {m}")),
            I2cError::Timeout(m) => I2cError::Timeout(format!("0x{addr:02x} {op:?}: {m}")),
            I2cError::Other(m) => I2cError::Other(format!("0x{addr:02x} {op:?}: {m}")),
        };
        match op {
            I2cOp::ReadByte => {
                self.smbus(I2C_SMBUS_READ, 0, I2C_SMBUS_BYTE, &mut data).map_err(ctx)?;
                Ok(u16::from(data.block[0]))
            }
            I2cOp::WriteByteData(reg, v) => {
                data.block[0] = v;
                self.smbus(I2C_SMBUS_WRITE, reg, I2C_SMBUS_BYTE_DATA, &mut data).map_err(ctx)?;
                Ok(0)
            }
            I2cOp::ReadByteData(reg) => {
                self.smbus(I2C_SMBUS_READ, reg, I2C_SMBUS_BYTE_DATA, &mut data).map_err(ctx)?;
                Ok(u16::from(data.block[0]))
            }
            I2cOp::ReadWordData(reg) => {
                self.smbus(I2C_SMBUS_READ, reg, I2C_SMBUS_WORD_DATA, &mut data).map_err(ctx)?;
                // The kernel stores the word in host order: byte 0 = first on the wire = low.
                Ok(u16::from_ne_bytes([data.block[0], data.block[1]]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sysfs layout of the device: the bus is a child of its controller.
    #[test]
    fn finds_the_controller_keeps_it_awake_and_rebinds_it() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path().canonicalize().unwrap();
        let dev = sys.join("devices/platform/ocp/4819c000.i2c");
        let drv = sys.join("bus/platform/drivers/omap_i2c");
        std::fs::create_dir_all(dev.join("i2c-2")).unwrap();
        std::fs::create_dir_all(dev.join("power")).unwrap();
        std::fs::create_dir_all(sys.join("class/i2c-dev/i2c-2")).unwrap();
        std::fs::create_dir_all(&drv).unwrap();
        std::os::unix::fs::symlink(&drv, dev.join("driver")).unwrap();
        std::os::unix::fs::symlink(dev.join("i2c-2"), sys.join("class/i2c-dev/i2c-2/device")).unwrap();
        let c = Controller::find(&sys, "i2c-2").unwrap();
        assert_eq!(c, Controller { device: dev.clone(), driver: drv.clone() });
        c.keep_awake();
        assert_eq!(std::fs::read_to_string(dev.join("power/control")).unwrap(), "on");
        let mut calls = 0;
        c.rebind(|| calls += 1).unwrap();
        assert!(calls >= 1);
        assert_eq!(std::fs::read_to_string(drv.join("unbind")).unwrap(), "4819c000.i2c");
        assert_eq!(std::fs::read_to_string(drv.join("bind")).unwrap(), "4819c000.i2c");
        assert!(Controller::find(&sys, "i2c-9").is_err());
    }

    #[test]
    fn finds_the_users_of_a_device() {
        use std::os::unix::fs::MetadataExt;
        let full = File::open("/dev/full").unwrap();
        let rdev = full.metadata().unwrap().rdev();
        assert!(!users_of(rdev).contains(&(std::process::id() as i32)));
        let mut child = std::process::Command::new("sleep").arg("30").stdin(full).spawn().unwrap();
        let found = users_of(rdev).contains(&(child.id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found);
    }

    #[test]
    fn errno_classification() {
        assert!(matches!(I2cError::from_errno(libc::ENXIO, "x"), I2cError::Nack(_)));
        assert!(matches!(I2cError::from_errno(libc::EREMOTEIO, "x"), I2cError::Nack(_)));
        assert!(I2cError::from_errno(libc::ETIMEDOUT, "x").is_timeout());
        assert!(I2cError::from_errno(libc::EBUSY, "x").is_timeout());
        assert!(matches!(I2cError::from_errno(libc::EIO, "x"), I2cError::Other(_)));
    }
}
