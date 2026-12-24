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
//! The semantic hint worker knows when the user interacts or the shell moves
//! before any frame work starts. For the same hold time as the CPU floors
//! (and while the shell animates or is dragged, plus a short hold after), the
//! GPU holds a minimum frequency, and afterwards Denial withdraws it (writes
//! 0, devfreq's "no minimum"):
//!
//! - On drivers that honor frame fence deadlines (Adreno, panfrost), the floor
//!   is the lowest operating point of at least half the highest. The deadlines
//!   Denial sets on frame fences raise the clock from there for any frame that
//!   needs more.
//! - On drivers that ignore fence deadlines (panthor), nothing would raise the
//!   clock from the lower level, so the floor stays at the highest operating
//!   point.
//!
//! Identical swipes on a Motorola Edge 70 at 120 Hz (Adreno, 259 to 1150 MHz,
//! 2026-12-24), as frames dropped and battery power:
//!
//! | minimum | scrolling an app | the shade (before) | the shade (after) |
//! |---|---|---|---|
//! | none | 2.2 %, 1.53 W | 2.7 %, 1.58 W | |
//! | 645 MHz | 1.6 %, 1.57 W | 1.8 %, 1.62 W | 0.0-0.3 % |
//! | 1150 MHz | 1.5 %, 2.02 W | 0.2 %, 1.86 W | 0.0-0.2 % |
//!
//! Withdrawing restores no value read back: `min_freq` reads the effective
//! minimum, which includes the GPU driver's own short boosts, so a minimum
//! read before raising and written back afterwards kept msm GPUs at twice an
//! idle clock for good (684 MHz on a Xiaomi 17, 922 MHz on a RedMagic 11
//! Pro). The system grants the write to Denial alone, so no one else's
//! minimum is lost; Denial also withdraws any minimum when it starts, such as
//! one an earlier Denial left raised when it exited.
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
/// Those among them that ignore fence deadlines.
const WITHOUT_DEADLINES: &[&str] = &["panthor"];

pub(super) struct GpuFloor {
    device: PathBuf,
    min_freq: File,
    /// `None` when it cannot be read; the floor then ignores caps.
    max_freq: Option<File>,
    /// The minimum frequency held during an interaction or shell motion.
    floor: u64,
    /// The highest operating point, used to detect external frequency caps.
    top: u64,
    state: State,
    /// Whether the last interaction found the GPU capped, to log changes only.
    capped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// No minimum from Denial.
    Withdrawn,
    /// The minimum is raised until the interaction ends.
    Raised,
    /// This interaction raises nothing: the GPU is capped.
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
            let Some((half, top)) = fs::read_to_string(device.join("available_frequencies"))
                .ok()
                .and_then(|list| half_and_highest(&list))
            else {
                continue;
            };
            let deadlines = !WITHOUT_DEADLINES.iter().any(|known| driver == *known);
            let max_freq = File::open(device.join("max_freq")).ok();
            let floor = Self {
                device,
                min_freq,
                max_freq,
                floor: if deadlines { half } else { top },
                top,
                state: State::Withdrawn,
                capped: false,
            };
            floor.withdraw();
            tracing::info!(
                device = %floor.device.display(),
                floor_hz = floor.floor,
                highest_hz = floor.top,
                minimum_hz = floor.current(),
                "GPU interaction floor active"
            );
            return Some(floor);
        }
        None
    }

    /// Holds the minimum frequency. A GPU capped below its highest operating
    /// point is left alone until the interaction ends.
    pub(super) fn raise(&mut self) {
        if self.state != State::Withdrawn {
            return;
        }
        let cap = self.max_freq.as_ref().and_then(read_hz);
        let capped = cap.is_some_and(|cap| cap < self.top);
        if capped != self.capped {
            self.capped = capped;
            if capped {
                tracing::info!(
                    maximum_hz = cap,
                    highest_hz = self.top,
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
        match self.write(self.floor) {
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

/// The lowest operating point of at least half the highest, and the highest.
fn half_and_highest(list: &str) -> Option<(u64, u64)> {
    let rates = || {
        list.split_whitespace()
            .filter_map(|value| value.parse::<u64>().ok())
    };
    let top = rates().max()?;
    let half = rates().filter(|rate| *rate >= top.div_ceil(2)).min()?;
    Some((half, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_half_and_the_highest_operating_point() {
        let list = "259000000 645000000 515000000 900000000 1150000000 975000000\n";
        assert_eq!(half_and_highest(list), Some((645_000_000, 1_150_000_000)));
        assert_eq!(half_and_highest("400\n"), Some((400, 400)));
        assert_eq!(half_and_highest(" \n"), None);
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
            floor: 646_000_000,
            top: 1_200_000_000,
            state: State::Withdrawn,
            capped: false,
        };
        (floor, device)
    }

    #[test]
    fn raises_to_the_floor_and_withdraws_it() {
        let (mut floor, device) = floor("uncapped", 160_000_000, 1_200_000_000);
        // Files keep the tail of a longer value that sysfs replaces whole.
        let minimum = |floor: &GpuFloor| floor.current().unwrap() / 1_000_000;
        floor.raise();
        assert_eq!(minimum(&floor), 646);
        assert!(floor.state == State::Raised);
        floor.lower();
        assert!(floor.state == State::Withdrawn);
        fs::write(device.join("min_freq"), "160000000\n").unwrap();
        floor.raise();
        assert_eq!(minimum(&floor), 646);
        drop(floor);
        fs::remove_dir_all(device).unwrap();
    }

    #[test]
    fn leaves_a_capped_gpu_alone_until_the_interaction_ends() {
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
        assert_eq!(floor.current(), Some(646_000_000));
        drop(floor);
        fs::remove_dir_all(device).unwrap();
    }
}
