#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

#[path = "deniald/ambient_display.rs"]
mod ambient_display;
#[path = "deniald/application_theming.rs"]
mod application_theming;
#[path = "deniald/backdrop_sample.rs"]
mod backdrop_sample;
#[path = "deniald/atomic_file.rs"]
mod atomic_file;
use denial_authentication as authentication;
use denial_platform::bus;
use denial_kms::client_release;
use denial_stagecraft::client_visibility;
use denial_clipboard as clipboard;
use denial_color::color_grade;
use denial_color::icc;
use denial_color::color_space;
use denial_platform::cpu_scheduling;
#[path = "deniald/memory_protection.rs"]
mod memory_protection;
#[path = "deniald/open_file_limit.rs"]
mod open_file_limit;
#[path = "deniald/dpms.rs"]
mod dpms;
use denial_kms::egl_context;
#[path = "deniald/fingerprint_presentation.rs"]
mod fingerprint_presentation;
#[path = "deniald/fingerprint_verify.rs"]
mod fingerprint_verify;
#[path = "deniald/user_verify.rs"]
mod user_verify;
#[path = "deniald/flutter_event_loop.rs"]
mod flutter_event_loop;
#[path = "deniald/fcitx_keyboard.rs"]
mod fcitx_keyboard;
#[path = "deniald/flutter_launcher.rs"]
mod flutter_launcher;
#[path = "deniald/flutter_runtime.rs"]
mod flutter_runtime;
#[path = "deniald/flutter_scene_sync.rs"]
mod flutter_scene_sync;
#[path = "deniald/flutter_service_sync.rs"]
mod flutter_service_sync;
#[path = "deniald/flutter_session.rs"]
mod flutter_session;
#[path = "deniald/flutter_settings_sync.rs"]
mod flutter_settings_sync;
#[path = "deniald/frame_scheduler.rs"]
mod frame_scheduler;
#[path = "deniald/gamma_control.rs"]
mod gamma_control;
#[path = "deniald/graphics_memory.rs"]
mod graphics_memory;
use denial_kms::gpu_transfer;
use denial_kms::hotplug_transaction;
use denial_system_controls::idle_policy;
#[path = "deniald/input_deck.rs"]
mod input_deck;
use denial_window_layout::keyboard_resize;
#[path = "deniald/kms_pipeline.rs"]
mod kms_pipeline;
use denial_kms::kms_render;
#[path = "deniald/kms_session.rs"]
mod kms_session;
use denial_kms::kms_state;
#[path = "deniald/lid_switch.rs"]
mod lid_switch;
#[path = "deniald/lifecycle.rs"]
mod lifecycle;
#[path = "deniald/local_windows.rs"]
mod local_windows;
use denial_platform::loop_wake;
#[path = "deniald/native_shortcut.rs"]
mod native_shortcut;
#[path = "deniald/night_light.rs"]
mod night_light;
#[path = "deniald/notification_server.rs"]
mod notification_server;
#[path = "deniald/options.rs"]
mod options;
#[path = "deniald/orientation_sensor.rs"]
mod orientation_sensor;
#[path = "deniald/system_sensor.rs"]
mod system_sensor;
#[path = "deniald/automatic_brightness.rs"]
mod automatic_brightness;
#[path = "deniald/call_proximity.rs"]
mod call_proximity;
use denial_color::output_color;
use denial_color::plane_color;
#[path = "deniald/output_control.rs"]
mod output_control;
#[path = "deniald/output_policy.rs"]
mod output_policy;
#[path = "deniald/output_scheduler.rs"]
mod output_scheduler;
#[path = "deniald/output_topology.rs"]
mod output_topology;
#[path = "deniald/plugin_actions.rs"]
mod plugin_actions;
#[path = "deniald/plugin_bundle.rs"]
mod plugin_bundle;
#[path = "deniald/portal_ipc.rs"]
mod portal_ipc;
#[path = "deniald/presentation_clock.rs"]
mod presentation_clock;
#[path = "deniald/runtime_state.rs"]
mod runtime_state;
#[path = "deniald/scene_sync.rs"]
mod scene_sync;
#[path = "deniald/screen_off_touch.rs"]
mod screen_off_touch;
#[path = "deniald/screenshot.rs"]
mod screenshot;
#[path = "deniald/session_activation.rs"]
mod session_activation;
#[path = "deniald/session_end.rs"]
mod session_end;
#[path = "deniald/settings.rs"]
mod settings;
#[path = "deniald/settings_watch.rs"]
mod settings_watch;
#[path = "deniald/sleep_transition.rs"]
mod sleep_transition;
#[path = "deniald/startup.rs"]
mod startup;
#[path = "deniald/sync_file_deadline.rs"]
mod sync_file_deadline;
use denial_stagecraft::surface_feedback;
use denial_system_controls as system_controls;
#[path = "deniald/text_prediction.rs"]
mod text_prediction;
#[path = "deniald/touchpad_gestures.rs"]
mod touchpad_gestures;
#[path = "deniald/ui_development.rs"]
mod ui_development;
use denial_platform::wakeup;
#[path = "deniald/wayland_frontend.rs"]
mod wayland_frontend;
#[path = "deniald/weather.rs"]
mod weather;
#[path = "deniald/welcome.rs"]
mod welcome;
#[path = "deniald/wifi_power_save.rs"]
mod wifi_power_save;
#[path = "deniald/charge_hold.rs"]
mod charge_hold;
#[path = "deniald/lights.rs"]
mod lights;
#[path = "deniald/window_events.rs"]
mod window_events;
#[path = "deniald/window_grab.rs"]
mod window_grab;
use denial_window_layout as window_layout;
#[path = "deniald/window_placement_store.rs"]
mod window_placement_store;
#[path = "deniald/wire.rs"]
mod wire;
#[path = "deniald/x11_input_method.rs"]
mod x11_input_method;
#[path = "deniald/xcursor_sentinel.rs"]
mod xcursor_sentinel;
#[cfg(feature = "xwayland")]
#[path = "deniald/xembed_tray.rs"]
mod xembed_tray;
#[path = "deniald/xembed_tray_protocol.rs"]
mod xembed_tray_protocol;
#[cfg(feature = "xwayland")]
#[path = "deniald/xwayland_exec.rs"]
mod xwayland_exec;

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::error::Error;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

use calloop::signals::{Signal, Signals};
use denial_core::portal_protocol::{DesktopAccentColor, DesktopThemeSnapshot};
use denial_core::topology::{
    AtlasPlan, LogicalPoint, OutputId, OutputSpec, OutputTransform, PixelSize, SCALE_BASE,
    TopologyChange, TopologyManager, TopologySnapshot,
};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Fourcc, Modifier};
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime, DrmSurface, VrrSupport};
use smithay::backend::egl::EGLDisplay;
use smithay::backend::input::AxisSource;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::session::libseat::{LibSeatSession, LibSeatSessionNotifier};
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent};
use smithay::reexports::calloop::channel::Sender;
use smithay::reexports::calloop::{Dispatcher, EventLoop, RegistrationToken};
use smithay::reexports::calloop::{Interest, Mode as PollMode, PostAction, generic::Generic};
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, Mode, ModeTypeFlags, RawResourceHandle, connector,
    crtc, framebuffer, property,
};
use smithay::reexports::rustix::fs::OFlags;
use smithay::utils::DeviceFd;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner, SimpleCrtcMapper};
use tracing::{debug, error, info, warn};

const DEFAULT_QT_QPA_PLATFORMTHEME: &str = "xdgdesktopportal";

use dpms::{
    apply_output_power_requests, collect_output_power_requests, synchronize_idle_dpms,
    synchronize_idle_dpms_configuration, synchronize_power_button,
    synchronize_requested_display_power,
};
use flutter_event_loop::{FlutterEventLoopContext, run_flutter_event_loop};
use flutter_scene_sync::{
    collect_flutter_output_damage, synchronize_flutter_input_layout, synchronize_flutter_scene,
    synchronize_wayland_cursor, try_synchronize_flutter_buffers,
};
use flutter_service_sync::{
    publish_software_keyboard_state, read_unlocked_home, synchronize_activation_tokens,
    synchronize_authentication_boundary,
    synchronize_clipboard, synchronize_fingerprint_display_wake, synchronize_notification_events,
    synchronize_shell_keyboard, synchronize_system_control_events, synchronize_xembed_tray,
};
use flutter_session::{
    ActiveOutputConfirmation, FlutterReloadOutcome, begin_output_confirmation,
    cancel_active_screenshot, install_ready_fence_watch, install_sampled_buffer_releases,
    screenshot_buffer_modifier, screenshot_composite_sources, submit_ready_frames,
};
use flutter_settings_sync::{
    ResidentGeometry, apply_automatic_orientation, apply_resident_output_geometry,
    send_flutter_window_event, synchronize_fingerprint_unlock, synchronize_flutter_window_commands,
    synchronize_flutter_window_management, synchronize_settings, synchronize_system_bar_configuration,
};
use hotplug_transaction::{
    HotplugProgress, ScanoutKey, ScanoutOrigin, plan_reconcile,
};
use kms_render::current_scanout_state;
use kms_state::{
    AtlasPlaneProperties, ConnectedOutput, KmsContext, PreviousScanoutState,
    ReconciledScanoutOrigin, RenderSwapchains, RestoreState, Scanout, ScanoutAllocator,
    ScanoutReconciliation, ScanoutRollbackFramebuffers, scanout_gbm_flags,
};
use flutter_launcher::{FlutterLaunchConfiguration, FlutterLauncher};
use kms_state::OutputSwapchains;
use lifecycle::{InactiveDispatch, LifecycleState, ShutdownReason, inactive_dispatch};
use native_shortcut::{NativeEscapeShortcut, ShortcutManager};
use notification_server::NotificationServer;
use options::{Options, RuntimeLimit};
use output_control::{
    ControlEvent, OutputConfirmationAction, OutputControlFailure, OutputControlServer,
    PendingOutputApply, PendingOutputConfirmation, PendingSettingsControl, PendingSoftwareDimming,
    PendingSystemControl, PendingSystemControlWait, PendingUiDevelopment, SettingsControlCommand,
    ShellControlCommand, SystemControlCommand, SystemControlWaitKind,
};
use output_topology::{
    ConfiguredOutputs, ConnectedConnector, ConnectorScanner, RuntimeOutputConfiguration,
    configured_outputs, connected_outputs, scan_connected_connectors, stage_output_vrr,
    topology_for_outputs, update_topology_for_outputs,
};
use output_topology::{
    configuration_from_output_request, output_control_state, output_request_changes_only_transforms,
};
use portal_ipc::PortalIpcServer;
use presentation_clock::PresentedOutput;
use presentation_clock::{PageFlipCompletion, monotonic_now, presentation_instant};
use runtime_state::RuntimeState;
use scene_sync::SceneSyncState;
use scene_sync::{WindowEventDisposition, window_event_disposition};
use session_activation::{
    finish_previous_graphical_session, preserves_predecessor_kms_state,
    publish_session_activation_environment, stop_systemd_graphical_session,
};
use sleep_transition::{release_sleep_delay_if_ready, synchronize_sleep_transition};
use startup::run;
use system_controls::SystemControls;
use window_events::{PendingWindowEvent, PendingWindowEventQueue};

const WHEEL_ANGLE_PER_STEP: f64 = 15.0;
const V120_UNITS_PER_WHEEL_STEP: f64 = 120.0;

/// Returns the logical axis distance delivered to a Wayland application.
///
/// Libinput normally supplies both a physical wheel angle and a normalized
/// v120 value. Prefer the native amount, using v120 only for backends which do
/// not provide one, and apply Denial's touchpad speed setting only to finger
/// scrolling.
fn logical_axis_scroll_delta(
    source: AxisSource,
    amount: Option<f64>,
    v120: Option<f64>,
    scroll_speed_factor: f64,
) -> f64 {
    let amount = amount
        .unwrap_or_else(|| v120.unwrap_or(0.0) * WHEEL_ANGLE_PER_STEP / V120_UNITS_PER_WHEEL_STEP);
    if source == AxisSource::Finger {
        amount * scroll_speed_factor
    } else {
        amount
    }
}

const NOTIFICATION_EVENT_QUEUE_CAPACITY: usize = 512;
const DPMS_WAKE_TOPOLOGY_GRACE: Duration = Duration::from_secs(5);
const KMS_PRESENTATION_RECOVERY_RETRY: Duration = Duration::from_millis(250);
const COMPOSITOR_BACKGROUND_SLICE: Duration = Duration::from_millis(2);
const MAX_FLUTTER_EVENTS_PER_ITERATION: usize = 128;

use denial_core::environment::render_audit_enabled;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn mimalloc_version() -> Option<i32> {
    use std::sync::OnceLock;

    static VERSION: OnceLock<Option<i32>> = OnceLock::new();
    *VERSION.get_or_init(|| {
        // SAFETY: `dlsym(RTLD_DEFAULT, "mi_version")` queries the process's
        // dynamic symbol table for a null-terminated symbol name; it is
        // thread-safe and returns null when libmimalloc is not preloaded.
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mi_version".as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: libmimalloc exports `int mi_version(void)` returning its
        // integer version (e.g. 217 for 2.1.7) with no side effects.
        let mi_version: unsafe extern "C" fn() -> libc::c_int =
            unsafe { std::mem::transmute(sym) };
        // SAFETY: `mi_version` takes no arguments and is thread-safe.
        Some(unsafe { mi_version() })
    })
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configure_allocator() {
    use std::ffi::c_int;

    if mimalloc_version().is_some() {
        return;
    }

    const M_TRIM_THRESHOLD: c_int = -1;
    const M_MMAP_THRESHOLD: c_int = -3;
    const M_ARENA_MAX: c_int = -8;
    const ALLOCATOR_ARENA_MAX: c_int = 2;
    const ALLOCATOR_MMAP_THRESHOLD: c_int = 128 * 1024;
    const ALLOCATOR_TRIM_THRESHOLD: c_int = 256 * 1024;

    // SAFETY: glibc on Linux exports `mallopt(int, int) -> int` from libc.
    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }

    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // limiting glibc per-thread arenas prevents unbounded 64 MiB arena
        // proliferation across graphics, Flutter, and compositor threads.
        unsafe {
            let _ = mallopt(M_ARENA_MAX, ALLOCATOR_ARENA_MAX);
        }
    }
    if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // routing >128 KiB transient allocations through mmap/munmap returns
        // pages to the kernel immediately on drop instead of pinning [heap].
        unsafe {
            let _ = mallopt(M_MMAP_THRESHOLD, ALLOCATOR_MMAP_THRESHOLD);
        }
    }
    if std::env::var_os("MALLOC_TRIM_THRESHOLD_").is_none() {
        // SAFETY: Called on the sole startup thread before spawning workers;
        // lowering M_TRIM_THRESHOLD returns freed heap pages promptly.
        unsafe {
            let _ = mallopt(M_TRIM_THRESHOLD, ALLOCATOR_TRIM_THRESHOLD);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn configure_allocator() {}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn trim_allocator_heap() {
    use std::ffi::c_int;

    if mimalloc_version().is_some() {
        return;
    }

    // SAFETY: glibc on Linux exports `malloc_trim(size_t) -> int` from libc.
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> c_int;
    }

    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases unused
    // arena pages back to the kernel without invalidating live allocations.
    unsafe {
        let _ = malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_allocator_heap() {}

#[cfg(target_os = "linux")]
fn executable_hugepage_ranges(maps: &str, exe_path: &str) -> Vec<(usize, usize)> {
    const HUGE_PAGE_SIZE: usize = 2 * 1024 * 1024;
    let exe_clean = exe_path.strip_suffix(" (deleted)").unwrap_or(exe_path);
    let mut ranges = Vec::new();
    for line in maps.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(range) = fields.next() else {
            continue;
        };
        let Some(perms) = fields.next() else {
            continue;
        };
        if perms != "r-xp" {
            continue;
        }
        // Skip offset, dev, and inode fields.
        let _ = (fields.next(), fields.next(), fields.next());
        let Some(path_first) = fields.next() else {
            continue;
        };
        let path_offset = path_first.as_ptr() as usize - line.as_ptr() as usize;
        let raw_path = line[path_offset..].trim();
        let path = raw_path.strip_suffix(" (deleted)").unwrap_or(raw_path);
        if path != exe_clean {
            continue;
        }
        let Some((start_hex, end_hex)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start_hex, 16),
            usize::from_str_radix(end_hex, 16),
        ) else {
            continue;
        };
        let Some(aligned_start) = start
            .checked_add(HUGE_PAGE_SIZE - 1)
            .map(|v| v & !(HUGE_PAGE_SIZE - 1))
        else {
            continue;
        };
        let aligned_end = end & !(HUGE_PAGE_SIZE - 1);
        if aligned_end > aligned_start {
            ranges.push((aligned_start, aligned_end - aligned_start));
        }
    }
    ranges
}

/// Advises Linux to back `deniald`'s own 2 MiB-aligned executable `.text`
/// mappings with transparent huge pages to cut iTLB misses. Disabled only when
/// `DENIAL_NO_TEXT_HUGEPAGE=1` is set.
#[cfg(target_os = "linux")]
fn advise_hot_text_hugepages() {
    if std::env::var_os("DENIAL_NO_TEXT_HUGEPAGE").as_deref() == Some(OsStr::new("1")) {
        debug!("skipping MADV_HUGEPAGE for executable text (DENIAL_NO_TEXT_HUGEPAGE=1)");
        return;
    }
    let Ok(exe) = std::fs::read_link("/proc/self/exe") else {
        return;
    };
    let Some(exe_str) = exe.to_str() else {
        return;
    };
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return;
    };
    let ranges = executable_hugepage_ranges(&maps, exe_str);
    let mut advised_regions = 0usize;
    let mut advised_bytes = 0usize;
    for (addr, len) in ranges {
        // SAFETY: `[addr, addr + len)` is a 2 MiB-aligned sub-range of this
        // process's own read-only `r-xp` mapping from `/proc/self/maps`.
        // `MADV_HUGEPAGE` is purely advisory and never unmaps or alters pages.
        let rc = unsafe { libc::madvise(addr as *mut libc::c_void, len, libc::MADV_HUGEPAGE) };
        if rc == 0 {
            advised_regions += 1;
            advised_bytes += len;
        } else {
            debug!(
                addr,
                len,
                error = %std::io::Error::last_os_error(),
                "MADV_HUGEPAGE on executable text mapping failed"
            );
        }
    }
    if advised_regions > 0 {
        debug!(
            regions = advised_regions,
            bytes = advised_bytes,
            "advised executable text mappings for 2 MiB huge pages"
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn advise_hot_text_hugepages() {}

fn main() {
    configure_allocator();
    #[cfg(feature = "xwayland")]
    xwayland_exec::run_if_requested();
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--fingerprint-settings")])
    {
        if let Err(error) = authentication::fingerprint_settings::run() {
            println!("{}", serde_json::json!({"event":"unavailable"}));
            eprintln!("deniald fingerprint settings: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--lock-pin")])
    {
        if let Err(error) = authentication::pin::run_settings() {
            println!("{}", serde_json::json!({"event":"unavailable"}));
            eprintln!("deniald lock PIN: {error}");
            std::process::exit(1);
        }
        return;
    }

    let result = denial_main();
    let teardown = gpu_transfer::finish_process_workers();
    if let Err(error) = teardown {
        if let Err(main_error) = result {
            eprintln!("deniald: fatal error: {main_error}");
        }
        // A detached GPU transfer worker is still alive or panicked; aborting
        // avoids running Mesa/LLVM C atexit destructors under it and keeps a
        // core dump of the hung worker.
        eprintln!("deniald: fatal error: {error}");
        std::process::abort();
    }
    if let Err(error) = result {
        // Exit cleanly instead of aborting: handled errors have already
        // unwound and logged their reason, so a core dump adds nothing.
        // `denial-session` maps status 1 to 2 for SDDM.
        eprintln!("deniald: fatal error: {error}");
        std::process::exit(1);
    }
    if lifecycle::restart_requested() {
        std::process::exit(lifecycle::RESTART_EXIT_STATUS);
    }
}

fn denial_main() -> Result<(), Box<dyn Error>> {
    install_legacy_denial_environment_aliases();
    let options = Options::parse()?;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if let Some(version) = mimalloc_version() {
        info!(
            version,
            "using preloaded mimalloc allocator; glibc heap tuning disabled"
        );
    }
    advise_hot_text_hugepages();

    if options.software_rendering {
        // SAFETY: option parsing happens on the process's only thread, before
        // libseat, Mesa, Flutter, or any Denial worker is initialized. Mesa
        // reads these overrides while constructing the first GBM/EGL display.
        // The driver override is required on GBM backends such as vmwgfx,
        // where LIBGL_ALWAYS_SOFTWARE alone can retain the hardware DRI driver.
        unsafe {
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
            std::env::set_var("MESA_LOADER_DRIVER_OVERRIDE", "kms_swrast");
        }
    }
    if options.wayland && options.flutter_bundle.is_some() {
        xcursor_sentinel::install()?;
    }
    // SAFETY: option parsing happens on the process's only thread, before
    // libseat, authentication, Flutter, or any other worker is started.
    // Dart reads this once to make its very first visual state match the
    // already-locked native security gate; clear any inherited value when
    // starting unlocked so it cannot contradict the native gate.
    unsafe {
        if options.start_locked {
            std::env::set_var("DENIAL_START_LOCKED", "1");
            std::env::set_var("DENIA_START_LOCKED", "1");
        } else {
            std::env::remove_var("DENIAL_START_LOCKED");
            std::env::remove_var("DENIA_START_LOCKED");
        }
    }

    // Colors only on a terminal: in the journal or a file they are escape
    // bytes that make journald store each record as binary. The journal also
    // stamps each record itself.
    {
        use tracing_subscriber::prelude::*;

        let filter =
            denial_core::log_filter::LogFilter::from_default_env_or("denial=info,smithay=info");
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()));
        if std::env::var_os("JOURNAL_STREAM").is_some() {
            tracing_subscriber::registry()
                .with(fmt_layer.without_time().with_filter(filter))
                .init();
        } else {
            tracing_subscriber::registry()
                .with(fmt_layer.with_filter(filter))
                .init();
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if let Some(version) = mimalloc_version() {
        info!(
            version,
            "using preloaded mimalloc allocator; glibc heap tuning disabled"
        );
    }
    advise_hot_text_hugepages();

    if options.software_rendering {
        info!(driver = "kms_swrast", "using Mesa software rendering");
    }

    if options.max_outputs == 0 {
        return Ok(());
    }
    // Before any thread or spawn: Xwayland and every worker inherit it.
    open_file_limit::raise();
    let application_cpus = cpu_scheduling::initialize_placement();
    // SAFETY: still the sole startup thread, before run() creates any native,
    // driver or engine workers. Dart's direct tool-spawn path inherits this
    // original domain; native application launches remove the metadata.
    unsafe {
        match application_cpus {
            Some(cpus) => std::env::set_var(denial_core::cpu_affinity::APPLICATION_CPUS_ENV, cpus),
            None => std::env::remove_var(denial_core::cpu_affinity::APPLICATION_CPUS_ENV),
        }
    }
    let render_device = options.render_device.as_deref().unwrap_or(&options.device);
    let opaque_windows = startup::physical_drm_identity(render_device)
        .is_ok_and(|device| graphics_memory::windows_stay_opaque(&device));
    if opaque_windows {
        info!("windows stay opaque: too little memory for translucent ones");
    }
    // SAFETY: as above. The shell reads it, and Settings inherits it.
    unsafe {
        if opaque_windows {
            std::env::set_var(graphics_memory::OPAQUE_WINDOWS_ENV, "1");
        } else {
            std::env::remove_var(graphics_memory::OPAQUE_WINDOWS_ENV);
        }
        if options.no_sim_pin {
            std::env::set_var("DENIAL_NO_SIM_PIN", "1");
        }
    }
    run(options)
}

fn install_legacy_denial_environment_aliases() {
    let aliases = std::env::vars_os()
        .filter_map(|(name, value)| {
            let suffix = name.to_str()?.strip_prefix("DENIAL_")?;
            Some((format!("DENIA_{suffix}"), value))
        })
        .collect::<Vec<_>>();
    // SAFETY: denial_main calls this before option parsing starts libseat,
    // Flutter, graphics drivers, or any worker thread. Canonical values win
    // so the pinned engine's legacy getenv calls observe the same setting.
    unsafe {
        for (legacy, value) in aliases {
            std::env::set_var(legacy, value);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::executable_hugepage_ranges;

    #[test]
    fn parses_and_aligns_executable_text_hugepage_ranges() {
        let maps = "\
555555400000-555555600000 r--p 00000000 08:02 1234 /usr/bin/deniald
555555650000-555556a20000 r-xp 00250000 08:02 1234 /usr/bin/deniald
555556a20000-555556b00000 r--p 01620000 08:02 1234 /usr/bin/deniald
7f0000000000-7f0000800000 r-xp 00000000 08:02 9999 /usr/lib/libc.so.6
555557000000-555557100000 r-xp 00000000 08:02 1234 /usr/bin/deniald (deleted)
";
        let ranges = executable_hugepage_ranges(maps, "/usr/bin/deniald");
        // 0x555555650000 aligned up to 2 MiB -> 0x555555800000
        // 0x555556a20000 aligned down to 2 MiB -> 0x555556a00000
        // Length = 0x1200000 = 18 MiB; second r-xp is only 1 MiB so skipped.
        assert_eq!(ranges, vec![(0x5555_5580_0000, 0x0120_0000)]);
    }
}
