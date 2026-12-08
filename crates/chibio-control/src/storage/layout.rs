//! Paths under the data root (docs/STATE.md §1).

use std::path::{Path, PathBuf};

use chibio_api::ids::DeviceId;

/// Path computation for the on-disk layout. No I/O.
#[derive(Clone, Debug)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Layout { root: root.into() }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// `<root>/state` (supervisor state: the current-experiment pointer).
    pub fn root_state_dir(&self) -> PathBuf {
        self.root.join("state")
    }
    pub fn current_pointer(&self) -> PathBuf {
        self.root_state_dir().join("current_experiment.json")
    }
    pub fn experiments_dir(&self) -> PathBuf {
        self.root.join("experiments")
    }
    pub fn experiment_dir(&self, folder: &str) -> PathBuf {
        self.experiments_dir().join(folder)
    }
    pub fn experiment_file(&self, folder: &str) -> PathBuf {
        self.experiment_dir(folder).join("experiment.json")
    }
    pub fn export_dir(&self, folder: &str) -> PathBuf {
        self.experiment_dir(folder).join("export")
    }
    pub fn device_dir(&self, folder: &str, device: &DeviceId) -> PathBuf {
        self.experiment_dir(folder).join(device.as_str())
    }
    pub fn reactor_file(&self, folder: &str, device: &DeviceId) -> PathBuf {
        self.device_dir(folder, device).join("reactor.json")
    }
    pub fn scripts_dir(&self, folder: &str, device: &DeviceId) -> PathBuf {
        self.device_dir(folder, device).join("scripts")
    }
    /// Checkpoint directory of a device (`<device>/state`).
    pub fn checkpoint_dir(&self, folder: &str, device: &DeviceId) -> PathBuf {
        self.device_dir(folder, device).join("state")
    }
    /// Packet directory of a device (`<device>/data`).
    pub fn data_dir(&self, folder: &str, device: &DeviceId) -> PathBuf {
        self.device_dir(folder, device).join("data")
    }
}
