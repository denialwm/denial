//! Whether this machine has the memory for translucent windows.
//!
//! A translucent window is drawn into a layer of its own, and everything
//! beneath it is drawn too. A graphics card keeps the layers in its own memory.
//! A GPU without any takes them from the memory the applications need.

use std::{fs, path::Path};

/// Tells the shell and Settings to keep every window opaque until the user
/// accepts what translucent ones cost.
pub(super) const OPAQUE_WINDOWS_ENV: &str = "DENIAL_OPAQUE_WINDOWS";

/// What a machine needs when its GPU shares the memory. The kernel keeps part
/// of it, so an 8 GB machine has less than this.
const SHARED: u64 = 8 << 30;

/// What makes a GPU a card with memory of its own: 4 GB, which reads as a
/// little less.
const CARD: u64 = 7 << 29;

/// `device` is the sysfs folder of the GPU Denial draws with.
pub(super) fn windows_stay_opaque(device: &Path) -> bool {
    let Some(memory) = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|meminfo| total_memory(&meminfo))
    else {
        return false;
    };
    let name = |link: &str| {
        let target = fs::canonicalize(device.join(link)).ok()?;
        Some(target.file_name()?.to_str()?.to_owned())
    };
    let vram = fs::read_to_string(device.join("mem_info_vram_total"))
        .ok()
        .and_then(|bytes| bytes.trim().parse().ok());
    let pci_address = (name("subsystem").as_deref() == Some("pci"))
        .then(|| device.file_name()?.to_str())
        .flatten();
    let own = own_memory(&name("driver").unwrap_or_default(), pci_address, vram);
    too_little(memory, own)
}

fn too_little(memory: u64, own: u64) -> bool {
    own < CARD && memory + own < SHARED
}

fn total_memory(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}

/// What the GPU has besides the machine's memory. Only amdgpu says how much;
/// the other cards count as having enough. Below `CARD` it is what an AMD
/// processor's GPU took out of the machine's memory, or a very small card.
fn own_memory(driver: &str, pci_address: Option<&str>, vram: Option<u64>) -> u64 {
    match (driver, pci_address) {
        ("amdgpu", _) => vram.unwrap_or(0),
        ("nvidia" | "nouveau", Some(_)) => CARD,
        // Intel's built-in GPU is on the root bus, its cards are not.
        ("i915" | "xe", Some(address)) if !address.starts_with("0000:00:") => CARD,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn reads_the_total_memory() {
        let meminfo = "MemTotal:        7549747 kB\nMemFree:          123 kB\n";
        assert_eq!(total_memory(meminfo), Some(7_549_747 * 1024));
        assert_eq!(total_memory("MemFree: 1 kB\n"), None);
    }

    #[test]
    fn only_a_gpu_that_shares_the_memory_is_limited() {
        let reads_as = |gib: u64| gib * GIB - GIB / 2;
        assert!(too_little(reads_as(8), 0));
        assert!(too_little(reads_as(8) - GIB, GIB));
        assert!(!too_little(reads_as(16), 0));
        // A 4 GB card reads as 4080 MiB.
        assert!(!too_little(reads_as(4), 4080 << 20));
        assert!(!too_little(reads_as(8), 8 * GIB));
    }

    #[test]
    fn only_a_card_adds_memory() {
        assert_eq!(own_memory("msm_dpu", None, None), 0);
        assert_eq!(own_memory("i915", Some("0000:00:02.0"), None), 0);
        assert_eq!(
            own_memory("amdgpu", Some("0000:05:00.0"), Some(GIB / 2)),
            GIB / 2
        );
        assert_eq!(
            own_memory("amdgpu", Some("0000:03:00.0"), Some(8 * GIB)),
            8 * GIB
        );
        assert_eq!(own_memory("nvidia", Some("0000:01:00.0"), None), CARD);
        assert_eq!(own_memory("xe", Some("0000:03:00.0"), None), CARD);
    }
}
