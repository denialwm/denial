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
//! raised when it exited.
//!
//! Denial raises no floor while something caps the GPU below its highest
//! operating point: a power-saver profile, a thermal limit. devfreq clamps a
//! minimum to the current maximum, so the floor would pin the GPU at its cap
//! for the whole interaction, the opposite of what the cap is for. The cap
//! is read when an interaction starts: devfreq announces no change to
//! `max_freq`, and one read per interaction is cheaper than watching it.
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
    /// `None` when it cannot be read; the floor then ignores caps.
    max_freq: Option<File>,
    boost: u64,
    state: State,
    /// Whether the last interaction found the GPU capped, to log changes only.
    capped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// No minimum from Denial.
    Withdrawn,
    /// The minimum is the boost until the interaction ends.
    Raised,
    /// This interaction raises nothing: the minimum already was at least the
    /// boost, or the GPU is capped.
    Declined,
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
            let max_freq = File::open(device.join("max_freq")).ok();
            let floor = Self {
                device,
                min_freq,
                max_freq,
                boost,
                state: State::Withdrawn,
                capped: false,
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
    /// already at least the boost, or a GPU capped below the boost, is left
    /// alone until [`Self::lower`] ends the interaction.
    pub(super) fn raise(&mut self) {
        if self.state != State::Withdrawn {
            return;
        }
        let Some(current) = self.current() else {
            return;
        };
        if current >= self.boost {
            self.state = State::Declined;
            return;
        }
        let cap = self.max_freq.as_ref().and_then(read_hz);
        let capped = cap.is_some_and(|cap| cap < self.boost);
        if capped != self.capped {
            self.capped = capped;
            if capped {
                tracing::info!(
                    maximum_hz = cap,
                    boost_hz = self.boost,
                    "GPU interaction floor paused: the GPU is capped below its highest operating point"
                );
            } else {
                tracing::info!("GPU interaction floor resumed: the GPU cap is lifted");
            }
        }
        if capped {
            self.state = State::Declined;
            return;
        }
        match self.write(self.boost) {
            Ok(()) => self.state = State::Raised,
            Err(error) => tracing::debug!(%error, "could not raise the GPU interaction floor"),
        }
    }

    /// Ends the interaction, withdrawing the minimum that [`Self::raise`]
    /// set.
    pub(super) fn lower(&mut self) {
        if std::mem::replace(&mut self.state, State::Withdrawn) == State::Raised {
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
        read_hz(&self.min_freq)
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

/// Reads a devfreq frequency attribute from the start, without reopening it.
fn read_hz(file: &File) -> Option<u64> {
    let mut buffer = [0u8; 32];
    let length = file.read_at(&mut buffer, 0).ok()?;
    std::str::from_utf8(&buffer[..length])
        .ok()?
        .trim()
        .parse()
        .ok()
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

    /// A floor over plain files standing in for devfreq's `min_freq` and
    /// `max_freq`.
    fn floor(name: &str, min_hz: u64, max_hz: u64) -> (GpuFloor, PathBuf) {
        let device =
            std::env::temp_dir().join(format!("denial-gpu-floor-{name}-{}", std::process::id()));
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("min_freq"), format!("{min_hz:<10}\n")).unwrap();
        fs::write(device.join("max_freq"), format!("{max_hz}\n")).unwrap();
        let min_freq = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device.join("min_freq"))
            .unwrap();
        let max_freq = File::open(device.join("max_freq")).ok();
        let floor = GpuFloor {
            device: device.clone(),
            min_freq,
            max_freq,
            boost: 1_200_000_000,
            state: State::Withdrawn,
            capped: false,
        };
        (floor, device)
    }

    #[test]
    fn raises_an_uncapped_gpu_to_its_highest_operating_point() {
        let (mut floor, device) = floor("uncapped", 160_000_000, 1_200_000_000);
        floor.raise();
        assert!(floor.state == State::Raised);
        assert_eq!(floor.current(), Some(1_200_000_000));
        floor.lower();
        assert!(floor.state == State::Withdrawn);
        drop(floor);
        fs::remove_dir_all(device).unwrap();
    }

    #[test]
    fn leaves_a_capped_gpu_alone_for_the_whole_interaction() {
        let (mut floor, device) = floor("capped", 160_000_000, 646_000_000);
        floor.raise();
        assert!(floor.state == State::Declined);
        assert_eq!(floor.current(), Some(160_000_000));
        // The cap lifts mid-interaction: the next interaction raises.
        fs::write(device.join("max_freq"), "1200000000\n").unwrap();
        floor.raise();
        assert_eq!(floor.current(), Some(160_000_000));
        floor.lower();
        floor.raise();
        assert!(floor.state == State::Raised);
        assert_eq!(floor.current(), Some(1_200_000_000));
        drop(floor);
        fs::remove_dir_all(device).unwrap();
    }
}
