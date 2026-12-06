//! Optional per-thread CPU capacity request for latency-sensitive UI work.
//!
//! DENIAL_UI_CPU_MIN is a Linux utilization value in 0..=1024. Unset, the
//! mobile shell asks for MOBILE_UI_CPU_MIN and any other preserves the host
//! policy. This is a runnable-task hint, not a clock floor.
use std::{io, sync::OnceLock};

#[cfg(test)]
use super::scheduler_parameters;

// Linux sched_attr version 1; libc currently exposes only the shorter v0 ABI.
#[repr(C)]
#[derive(Default)]
pub(super) struct SchedAttr {
    pub(super) size: u32,
    pub(super) sched_policy: u32,
    pub(super) sched_flags: u64,
    pub(super) sched_nice: i32,
    pub(super) sched_priority: u32,
    pub(super) sched_runtime: u64,
    pub(super) sched_deadline: u64,
    pub(super) sched_period: u64,
    pub(super) sched_util_min: u32,
    pub(super) sched_util_max: u32,
}

static MINIMUM: OnceLock<Option<u32>> = OnceLock::new();

/// Full capacity of the biggest core while frames are actively produced
/// (`UiFloor` lowers it back to 0 when idle): a lower floor caps RT frame
/// threads to mid-table clocks on mid-range SoCs when the kernel's RT
/// uclamp default is 0.
const MOBILE_UI_CPU_MIN: u32 = 1024;

fn parse_minimum(value: &str) -> Option<u32> {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|value| *value <= 1024)
}

/// Applies the configured floor to the current thread, or clears it when the
/// floor is lowered. Returns the applied value.
pub(super) fn apply_configured(raised: bool) -> io::Result<Option<u32>> {
    match configured() {
        Some(minimum) => {
            let minimum = if raised { minimum } else { 0 };
            request_minimum(0, minimum)?;
            Ok(Some(minimum))
        }
        None => Ok(None),
    }
}

/// The configured UI floor, which semantic hints never go below.
pub(super) fn configured() -> Option<u32> {
    *MINIMUM.get_or_init(|| {
        let value = match std::env::var("DENIAL_UI_CPU_MIN") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => {
                return denial_core::environment::mobile_shell_profile().then_some(MOBILE_UI_CPU_MIN);
            }
            Err(error) => {
                tracing::warn!(%error, "invalid DENIAL_UI_CPU_MIN; preserving host CPU policy");
                return None;
            }
        };
        let parsed = parse_minimum(&value);
        if parsed.is_none() {
            tracing::warn!(%value, "DENIAL_UI_CPU_MIN must be 0..=1024; preserving host CPU policy");
        }
        parsed
    })
}

/// Sets the minimum of thread `tid` of this process, or of the current thread
/// for 0.
pub(super) fn request_minimum(tid: libc::pid_t, minimum: u32) -> io::Result<()> {
    if minimum > 1024 {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    // KEEP_POLICY preserves reset-on-fork as well as the scheduling class.
    // Require the guard already installed by Denial's RT promotion; otherwise
    // an ordinary fallback thread could leak its explicit hint into workers.
    let policy = unsafe { libc::syscall(libc::SYS_sched_getscheduler, tid) };
    if policy < 0 {
        return Err(io::Error::last_os_error());
    }
    if policy as libc::c_int & libc::SCHED_RESET_ON_FORK == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "CPU hint requires reset-on-fork",
        ));
    }
    // sched_attr contains only integer fields; zero is valid for
    // ignored fields. KEEP_POLICY/PARAMS update the clamp atomically without
    // restoring stale RT priority if the overrun guard concurrently demotes us.
    let mut attr: SchedAttr = SchedAttr::default();
    attr.size = std::mem::size_of::<SchedAttr>() as u32;
    attr.sched_flags = (libc::SCHED_FLAG_KEEP_POLICY
        | libc::SCHED_FLAG_KEEP_PARAMS
        | libc::SCHED_FLAG_UTIL_CLAMP_MIN) as u64;
    attr.sched_util_min = minimum;
    // RESET_ON_FORK also resets utilization clamps in new workers and apps.
    // SAFETY: tid names one thread (0 for this one); attr is initialized and
    // lives through the syscall. No process-global setting is modified.
    let result = unsafe { libc::syscall(libc::SYS_sched_setattr, tid, &attr, 0) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_capacity_configuration() {
        for invalid in ["", "-1", "1025", "512.0", "max", "4294967296"] {
            assert_eq!(parse_minimum(invalid), None);
        }
        assert_eq!(parse_minimum(" 512 "), Some(512));
        assert_eq!(parse_minimum("0"), Some(0));
        assert_eq!(parse_minimum("1024"), Some(1024));
    }

    fn attributes() -> SchedAttr {
        let mut attr: SchedAttr = SchedAttr::default();
        let size = std::mem::size_of::<SchedAttr>() as u32;
        assert_eq!(
            unsafe { libc::syscall(libc::SYS_sched_getattr, 0, &mut attr, size, 0) },
            0
        );
        attr
    }

    #[test]
    fn hint_preserves_priority_and_does_not_leak_to_new_threads() {
        // This is an actual kernel API check on an isolated ordinary worker.
        // Its reset-on-fork flag and hint disappear when the worker exits.
        std::thread::spawn(|| {
            let parameters = scheduler_parameters(0);
            let result = unsafe {
                libc::syscall(
                    libc::SYS_sched_setscheduler,
                    0,
                    libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK,
                    &parameters,
                )
            };
            if result != 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::PermissionDenied {
                    // Nix's build sandbox blocks scheduling-policy syscalls.
                    return;
                }
                panic!("could not install the test scheduling policy: {error}");
            }
            let before = attributes();
            request_minimum(0, 512).expect("kernel must support the tested utilization-clamp API");
            let after = attributes();
            assert_eq!(after.sched_util_min, 512);
            assert_eq!(after.sched_util_max, before.sched_util_max);
            assert_eq!(after.sched_policy, before.sched_policy);
            assert_eq!(after.sched_priority, before.sched_priority);
            assert_eq!(after.sched_nice, before.sched_nice);
            assert_ne!(after.sched_flags & libc::SCHED_FLAG_RESET_ON_FORK as u64, 0);
            std::thread::spawn(|| {
                assert_eq!(attributes().sched_util_min, 0);
                // An ordinary worker must not acquire a hint without its guard.
                assert!(request_minimum(0, 512).is_err());
                let parameters = scheduler_parameters(0);
                assert_eq!(
                    unsafe {
                        libc::syscall(
                            libc::SYS_sched_setscheduler,
                            0,
                            libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK,
                            &parameters,
                        )
                    },
                    0
                );
                // A replacement UI thread promotes independently, then hints.
                request_minimum(0, 512).unwrap();
                assert_eq!(attributes().sched_util_min, 512);
                // An idle compositor lowers the floor by thread ID.
                let tid = unsafe { libc::syscall(libc::SYS_gettid) as libc::pid_t };
                request_minimum(tid, 0).unwrap();
                assert_eq!(attributes().sched_util_min, 0);
            })
            .join()
            .unwrap();
            assert_eq!(attributes().sched_util_min, 512);
        })
        .join()
        .unwrap();
    }
}
