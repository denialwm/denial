//! An interaction floor for a GPU whose kernel driver scales it by load.
//!
//! A devfreq governor such as simple_ondemand averages GPU utilization over a
//! polling window, typically 50 ms. Denial's frames are serialized: the GPU
//! waits while the CPU prepares each frame, and its work must finish before
//! the next vblank. A frame that misses its vblank halves the frame rate and
//! so lowers the measured load. The governor then sees headroom exactly when
//! frames are late, and an animation can run at the device's lowest useful
//! frequency from its first frame to its last.
//!
//! The semantic hint worker knows when the user interacts before any frame
//! work starts. For the same hold time as the CPU floors, the GPU's minimum
//! frequency becomes its highest operating point, and afterwards Denial
//! withdraws its minimum (writes 0, devfreq's "no minimum"). It restores no
//! value read back: `min_freq` reads the effective minimum, which includes
//! the GPU driver's own short boosts, so a minimum read before raising and
//! written back afterwards kept msm GPUs at twice an idle clock for good
//! (684 MHz on a Xiaomi 17, 922 MHz on a RedMagic 11 Pro). The system grants
//! the write to Denial alone, so no one else's minimum is lost; Denial also
//! withdraws any minimum when it starts, such as one an earlier Denial left
//! raised when it exited. Thermal limits still apply: devfreq never raises
//! the minimum above the current maximum.
//!
//! Only a GPU devfreq device whose `min_freq` Denial may write is used. The
//! system grants that permission with a udev rule (the phone image does for
//! Adreno and Mali GPUs), so a GPU without devfreq, or one whose system does
//! not opt in, is unchanged.
//! DENIAL_GPU_HINTS=0 disables the floor.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

const DEVFREQ: &str = "/sys/class/devfreq";
/// Kernel drivers whose devfreq device is a GPU. The msm driver binds its
/// Adreno GPU as "adreno"; ARM Mali GPUs bind as "panfrost" (Midgard, Bifrost
/// and Valhall JM) or "panthor" (Valhall and 5th-generation CSF).
const GPU_DRIVERS: &[&str] = &["adreno", "panfrost", "panthor"];

pub(super) struct GpuFloor {
    device: PathBuf,
    min_freq: File,
    boost: u64,
    raised: bool,
}

impl GpuFloor {
    /// Finds the first GPU devfreq device Denial may raise. Returns `None`
    /// without a log line when the system has no such GPU at all.
    pub(super) fn discover() -> Option<Self> {
        let mut entries = fs::read_dir(DEVFREQ)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        entries.sort();
        for device in entries {
            let driver = fs::read_link(device.join("device/driver")).ok();
            let Some(driver) = driver.as_deref().and_then(Path::file_name) else {
                continue;
            };
            if !GPU_DRIVERS.iter().any(|known| driver == *known) {
                continue;
            }
            let path = device.join("min_freq");
            let min_freq = match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(error) => {
                    tracing::info!(
                        %error,
                        device = %device.display(),
                        "GPU interaction floor unavailable: the platform does not let Denial raise this GPU"
                    );
                    continue;
                }
            };
            let Some(boost) = fs::read_to_string(device.join("available_frequencies"))
                .ok()
                .and_then(|list| highest_frequency(&list))
            else {
                continue;
            };
            let floor = Self {
                device,
                min_freq,
                boost,
                raised: false,
            };
            floor.withdraw();
            tracing::info!(
                device = %floor.device.display(),
                boost_hz = floor.boost,
                minimum_hz = floor.current(),
                "GPU interaction floor active"
            );
            return Some(floor);
        }
        None
    }

    /// Raises the minimum frequency for an interaction. A minimum that is
    /// already at least the boost is left alone.
    pub(super) fn raise(&mut self) {
        if self.raised {
            return;
        }
        let Some(current) = self.current() else {
            return;
        };
        if current >= self.boost {
            return;
        }
        match self.write(self.boost) {
            Ok(()) => self.raised = true,
            Err(error) => tracing::debug!(%error, "could not raise the GPU interaction floor"),
        }
    }

    /// Withdraws the minimum that [`Self::raise`] set.
    pub(super) fn lower(&mut self) {
        if std::mem::take(&mut self.raised) {
            self.withdraw();
        }
    }

    /// Leaves the GPU without a minimum from Denial: devfreq reads 0 as none.
    fn withdraw(&self) {
        if let Err(error) = self.write(0) {
            tracing::warn!(%error, "could not withdraw the GPU minimum frequency");
        }
    }

    fn current(&self) -> Option<u64> {
        let mut buffer = [0u8; 32];
        let length = self.min_freq.read_at(&mut buffer, 0).ok()?;
        std::str::from_utf8(&buffer[..length])
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn write(&self, hz: u64) -> io::Result<()> {
        let value = hz.to_string();
        let written = self.min_freq.write_at(value.as_bytes(), 0)?;
        if written == value.len() {
            Ok(())
        } else {
            Err(io::ErrorKind::WriteZero.into())
        }
    }
}

impl Drop for GpuFloor {
    fn drop(&mut self) {
        self.lower();
    }
}

fn highest_frequency(list: &str) -> Option<u64> {
    list.split_whitespace()
        .filter_map(|value| value.parse::<u64>().ok())
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_highest_operating_point() {
        let list = "259000000 355000000 600000000 900000000 1150000000 975000000\n";
        assert_eq!(highest_frequency(list), Some(1_150_000_000));
        assert_eq!(highest_frequency(" \n"), None);
    }
}
