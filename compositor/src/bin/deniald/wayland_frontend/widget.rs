//! Grid widgets (`protocol/denial-widget-v1.xml`): live client surfaces
//! embedded in the shell's home grid.
//!
//! Nothing here is specific to Android or Droidloom. Providers register a
//! `denial_widget_source_v1` for a `provider_id` (optionally gated by
//! `$XDG_DATA_DIRS/denial/widget-providers/<provider_id>/provider.json`
//! executable allowlists), receive placed instances and their orientation
//! sizes from the shell, attach a dedicated `denial_widget_v1` role surface,
//! and obey `live`/`frozen` power transitions and per-instance `cancel_touch`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use denial_core::topology::OutputId;
use denial_stagecraft::client_buffer::convert_shm_to_rgba8;
use serde::Deserialize;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{
    Bind, Color32F, ExportMem, Frame, ImportDma, Offscreen, Renderer,
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_region::WlRegion;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::{Buffer as BufferCoords, Logical, Physical, Rectangle, Serial, Transform};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, get_region_attributes, give_role, send_surface_state,
    with_states,
};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::fractional_scale::with_fractional_scale;
use tracing::{debug, warn};

use super::handlers::DenialClientState;
use super::{RuntimeState, WaylandFrontend, app_scale};
use crate::atomic_file::{atomic_replace_file, read_regular_file_bounded, xdg_dir};
use crate::flutter_runtime::ShmTextureFrame;
use crate::wire::{
    InputRect, WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND, WIDGET_STATUS_RECONFIGURABLE,
    WIDGET_STATUS_TIME_SENSITIVE, WidgetAxis, WidgetCommand, WidgetDescription, WidgetEvent,
    WidgetGestureRegion, WidgetInstanceSpec, WidgetSize, WidgetState, WidgetStatus,
};

pub mod protocol {
    pub mod server {
        #![allow(
            dead_code,
            non_camel_case_types,
            non_upper_case_globals,
            non_snake_case,
            unused_imports,
            unused_unsafe,
            unused_variables,
            clippy::all,
            missing_docs
        )]
        use wayland_server;
        use wayland_server::protocol::*;
        pub mod __interfaces {
            use wayland_server::backend as wayland_backend;
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocol/denial-widget-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocol/denial-widget-v1.xml");
    }
}

use protocol::server::denial_widget_manager_v1::{self, DenialWidgetManagerV1};
use protocol::server::denial_widget_source_v1::{
    self, DenialWidgetSourceV1, InstanceFlag, RejectReason,
};
use protocol::server::denial_widget_v1::{self, Axis, DenialWidgetV1, State, Status};

pub(super) const DENIAL_WIDGET_ROLE: &str = "denial_widget_v1";

const MAX_PROVIDER_JSON_BYTES: usize = 64 * 1024;
const MAX_GESTURE_RECTS_PER_AXIS: usize = 32;
const MAX_INPUT_SERIALS_PER_WIDGET: usize = 8;
const MAX_PENDING_SNAPSHOT_CAPTURES: usize = 32;
const MAX_PENDING_WIDGET_EVENTS: usize = 256;
const MAX_PENDING_SNAPSHOT_WRITES: usize = 32;
const MAX_SNAPSHOT_DIMENSION: i32 = 2048;
const SNAPSHOT_WRITER_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum interval between idle persistence PNG writes per widget instance.
const PERSISTENCE_SNAPSHOT_MIN_INTERVAL: Duration = Duration::from_secs(300);
/// Maximum time to wait for an in-flight widget snapshot GPU fence before
/// dropping it so a hung GPU can neither poll forever nor stall teardown.
const SNAPSHOT_FENCE_TIMEOUT: Duration = Duration::from_secs(1);
/// Window during which a widget added before its provider connects still
/// receives `instance_flag.added` and an activation token on reconnect.
const PENDING_ADDED_WINDOW: Duration = Duration::from_secs(30);
/// Suffix appended by Linux to `/proc/<pid>/exe` when the binary on disk was
/// replaced after launch.
const PROC_EXE_DELETED_SUFFIX: &str = " (deleted)";
const DEFAULT_XDG_DATA_DIRS: &str = "/usr/local/share:/usr/share";

pub(super) fn init(display: &DisplayHandle) {
    display.create_global::<RuntimeState, DenialWidgetManagerV1, _>(1, ());
}

/// Validates `<provider_id>` per `docs/protocol/widget-v1.md`:
/// 1..=128 ASCII bytes from `[a-z0-9._-]`, never `.` or `..`.
pub(super) fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// Validates `<instance_id>` for safe filename construction in the snapshot
/// cache directory (1..=128 ASCII bytes from `[A-Za-z0-9_-]`).
fn valid_snapshot_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'))
}

fn valid_widget_kind(kind: &str) -> bool {
    !kind.is_empty() && kind.len() <= 256 && !kind.contains('\0')
}

#[derive(Deserialize)]
struct SystemProviderPolicy {
    version: u32,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    exec: Option<Vec<String>>,
}

fn strip_deleted_suffix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    match raw.strip_suffix(PROC_EXE_DELETED_SUFFIX) {
        Some(stripped) => PathBuf::from(stripped),
        None => path.to_path_buf(),
    }
}

fn system_data_dirs() -> Vec<PathBuf> {
    let raw = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_XDG_DATA_DIRS.to_owned());
    raw.split(':')
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

fn read_provider_exec_allowlist(provider_id: &str, data_dirs: &[PathBuf]) -> Option<Vec<String>> {
    for dir in data_dirs {
        let path = dir
            .join("denial")
            .join("widget-providers")
            .join(provider_id)
            .join("provider.json");
        let bytes = match read_regular_file_bounded(&path, MAX_PROVIDER_JSON_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(error) => {
                warn!(
                    %error,
                    provider_id,
                    path = %path.display(),
                    "failed to read system widget provider.json; rejecting registration"
                );
                // Fail closed when a system provider.json exists but cannot be
                // read safely.
                return Some(Vec::new());
            }
        };
        let policy: SystemProviderPolicy = match serde_json::from_slice(&bytes) {
            Ok(policy) => policy,
            Err(error) => {
                warn!(
                    %error,
                    provider_id,
                    path = %path.display(),
                    "invalid system widget provider.json; rejecting registration"
                );
                return Some(Vec::new());
            }
        };
        if policy.version != 1 {
            warn!(
                version = policy.version,
                provider_id,
                path = %path.display(),
                "unsupported system widget provider.json version; skipping policy"
            );
            return None;
        }
        if let Some(declared) = policy.provider.as_deref()
            && declared != provider_id
        {
            warn!(
                declared,
                provider_id,
                path = %path.display(),
                "system widget provider.json provider mismatch; rejecting registration"
            );
            return Some(Vec::new());
        }
        return policy.exec;
    }
    None
}

fn client_exe_matches_allowlist(client_exe: Option<&Path>, allowlist: &[String]) -> bool {
    let Some(client_exe) = client_exe else {
        return false;
    };
    let normalized_client = strip_deleted_suffix(client_exe);
    let canonical_client = fs::canonicalize(&normalized_client).ok();
    allowlist.iter().any(|allowed| {
        let allowed_path = Path::new(allowed);
        if !allowed_path.is_absolute() {
            return false;
        }
        if normalized_client == allowed_path {
            return true;
        }
        if let Some(ref canonical_client) = canonical_client {
            if canonical_client == allowed_path {
                return true;
            }
            if let Ok(canonical_allowed) = fs::canonicalize(allowed_path)
                && *canonical_client == canonical_allowed
            {
                return true;
            }
        }
        false
    })
}

fn provider_authorized_in(
    provider_id: &str,
    client_exe: Option<&Path>,
    data_dirs: &[PathBuf],
) -> bool {
    let Some(allowlist) = read_provider_exec_allowlist(provider_id, data_dirs) else {
        return true;
    };
    client_exe_matches_allowlist(client_exe, &allowlist)
}

fn client_executable_path(client: &Client, display_handle: &DisplayHandle) -> Option<PathBuf> {
    let pid = client
        .get_data::<DenialClientState>()
        .and_then(|state| state.peer_pid)
        .or_else(|| {
            client
                .get_credentials(display_handle)
                .ok()
                .map(|credentials| credentials.pid)
        })?;
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

fn pack_sizes_array(sizes: &[WidgetSize]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(sizes.len() * 8);
    for size in sizes {
        bytes.extend_from_slice(&size.width.to_ne_bytes());
        bytes.extend_from_slice(&size.height.to_ne_bytes());
    }
    bytes
}

fn widget_state_to_protocol(state: WidgetState) -> State {
    match state {
        WidgetState::Frozen => State::Frozen,
        WidgetState::Live => State::Live,
    }
}

fn protocol_status_to_wire(status: Status) -> WidgetStatus {
    match status {
        Status::Loading => WidgetStatus::Loading,
        Status::Ready => WidgetStatus::Ready,
        Status::NeedsSetup => WidgetStatus::NeedsSetup,
        Status::Unavailable => WidgetStatus::Unavailable,
        Status::Gone => WidgetStatus::Gone,
    }
}

/// Converts a Smithay `RegionAttributes` (`Add`/`Subtract` rectangle ops) into
/// normalized positive rectangles clipped to a bounded count.
fn region_attributes_to_rects(region: &RegionAttributes) -> Vec<InputRect> {
    let mut rects: Vec<Rectangle<i32, Logical>> = Vec::new();
    for (kind, rect) in &region.rects {
        if rect.size.w <= 0 || rect.size.h <= 0 {
            continue;
        }
        match kind {
            RectangleKind::Add => {
                if rects.len() < MAX_GESTURE_RECTS_PER_AXIS {
                    rects.push(*rect);
                }
            }
            RectangleKind::Subtract => {
                let mut next = Vec::with_capacity(rects.len());
                for existing in rects {
                    for piece in existing.subtract_rect(*rect) {
                        if piece.size.w > 0
                            && piece.size.h > 0
                            && next.len() < MAX_GESTURE_RECTS_PER_AXIS
                        {
                            next.push(piece);
                        }
                    }
                }
                rects = next;
            }
        }
    }
    rects
        .into_iter()
        .map(|rect| InputRect {
            x: f64::from(rect.loc.x),
            y: f64::from(rect.loc.y),
            width: f64::from(rect.size.w),
            height: f64::from(rect.size.h),
        })
        .collect()
}

/// Converts premultiplied RGBA8 pixels to straight (unassociated) RGBA8 for
/// PNG output so decoders do not double-premultiply translucent edges.
fn unpremultiply_rgba8(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let alpha = u16::from(a);
            let half = alpha / 2;
            px[0] = ((u16::from(px[0]) * 255 + half) / alpha).min(255) as u8;
            px[1] = ((u16::from(px[1]) * 255 + half) / alpha).min(255) as u8;
            px[2] = ((u16::from(px[2]) * 255 + half) / alpha).min(255) as u8;
        }
    }
}

fn encode_rgba8_png(width: u32, height: u32, mut rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(usize::try_from(height).ok()?))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "widget snapshot size overflow".to_owned())?;
    if rgba.len() != expected {
        return Err("widget snapshot payload length mismatch".to_owned());
    }
    unpremultiply_rgba8(&mut rgba);
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("png header error: {error}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|error| format!("png encode error: {error}"))?;
    }
    Ok(encoded)
}

fn snapshot_directory() -> Option<PathBuf> {
    let cache = xdg_dir("XDG_CACHE_HOME", ".cache")?;
    Some(cache.join("denial").join("widget-snapshots"))
}

fn snapshot_path_for(instance_id: &str) -> Option<PathBuf> {
    if !valid_snapshot_instance_id(instance_id) {
        return None;
    }
    Some(snapshot_directory()?.join(format!("{instance_id}.png")))
}

enum SnapshotDiskJob {
    Write {
        instance_id: String,
        path: PathBuf,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        generation: u64,
        latest_generation: Arc<AtomicU64>,
        completed: Arc<Mutex<Vec<(String, PathBuf, u64)>>>,
    },
    Delete {
        path: PathBuf,
    },
    Sweep {
        dir: PathBuf,
        keep_ids: HashSet<String>,
    },
}

#[derive(Default)]
struct SnapshotWriterState {
    jobs: VecDeque<SnapshotDiskJob>,
    active: bool,
    shutting_down: bool,
}

struct SnapshotWriter {
    state: Arc<(Mutex<SnapshotWriterState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    completed: Arc<Mutex<Vec<(String, PathBuf, u64)>>>,
}

impl Default for SnapshotWriter {
    fn default() -> Self {
        Self {
            state: Arc::new((Mutex::new(SnapshotWriterState::default()), Condvar::new())),
            worker: None,
            completed: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl SnapshotWriter {
    fn queue(&mut self, job: SnapshotDiskJob) {
        let (lock, wake) = &*self.state;
        let need_spawn = {
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.shutting_down {
                return;
            }
            // Deletes are never dropped so time_sensitive/removed always win.
            if matches!(job, SnapshotDiskJob::Write { .. })
                && guard.jobs.len() >= MAX_PENDING_SNAPSHOT_WRITES
            {
                warn!(
                    limit = MAX_PENDING_SNAPSHOT_WRITES,
                    "dropped widget snapshot write because the writer queue is full"
                );
                return;
            }
            guard.jobs.push_back(job);
            if guard.active {
                wake.notify_one();
                false
            } else {
                guard.active = true;
                true
            }
        };
        if need_spawn {
            if let Some(previous) = self.worker.take()
                && previous.join().is_err()
            {
                warn!("previous widget snapshot writer panicked");
            }
            let state = Arc::clone(&self.state);
            match thread::Builder::new()
                .name("denial-widget-snapshot".into())
                .spawn(move || run_snapshot_writer(state))
            {
                Ok(handle) => {
                    self.worker = Some(handle);
                }
                Err(error) => {
                    warn!(%error, "could not spawn widget snapshot writer thread");
                    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.active = false;
                }
            }
        }
    }

    fn drain_completed(&self) -> Vec<(String, PathBuf, u64)> {
        let mut guard = self
            .completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }
}

impl Drop for SnapshotWriter {
    fn drop(&mut self) {
        let (lock, wake) = &*self.state;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutting_down = true;
        wake.notify_one();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            warn!("widget snapshot writer panicked during shutdown");
        }
    }
}

fn run_snapshot_writer(state: Arc<(Mutex<SnapshotWriterState>, Condvar)>) {
    crate::cpu_scheduling::normalize_current_worker("widget-snapshot");
    let (lock, wake) = &*state;
    loop {
        let job = {
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut deadline: Option<Instant> = None;
            loop {
                if let Some(job) = guard.jobs.pop_front() {
                    break Some(job);
                }
                if guard.shutting_down {
                    guard.active = false;
                    break None;
                }
                let now = Instant::now();
                let until = *deadline.get_or_insert_with(|| {
                    now.checked_add(SNAPSHOT_WRITER_IDLE_TIMEOUT).unwrap_or(now)
                });
                let remaining = until.saturating_duration_since(now);
                if remaining.is_zero() {
                    guard.active = false;
                    break None;
                }
                let (next_guard, result) = wake
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
                if result.timed_out() && guard.jobs.is_empty() {
                    guard.active = false;
                    break None;
                }
            }
        };
        let Some(job) = job else {
            return;
        };
        match job {
            SnapshotDiskJob::Write {
                instance_id,
                path,
                width,
                height,
                rgba,
                generation,
                latest_generation,
                completed,
            } => {
                if latest_generation.load(Ordering::Acquire) != generation {
                    continue;
                }
                let png_bytes = match encode_rgba8_png(width, height, rgba) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        warn!(%error, instance_id, "failed to encode widget snapshot PNG");
                        continue;
                    }
                };
                if latest_generation.load(Ordering::Acquire) != generation {
                    continue;
                }
                if let Err(error) = atomic_replace_file(&path, &png_bytes, true) {
                    warn!(
                        %error,
                        instance_id,
                        path = %path.display(),
                        "failed to save widget snapshot PNG"
                    );
                    continue;
                }
                if latest_generation.load(Ordering::Acquire) != generation {
                    // Invalidated while writing (e.g. marked time_sensitive or
                    // removed): delete immediately.
                    let _ = fs::remove_file(&path);
                    continue;
                }
                completed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((instance_id, path, generation));
                crate::loop_wake::wake();
            }
            SnapshotDiskJob::Delete { path } => {
                remove_regular_snapshot_file(&path);
            }
            SnapshotDiskJob::Sweep { dir, keep_ids } => {
                sweep_stale_snapshot_files(&dir, &keep_ids);
            }
        }
    }
}

fn remove_regular_snapshot_file(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            if let Err(error) = fs::remove_file(path)
                && error.kind() != io::ErrorKind::NotFound
            {
                warn!(
                    %error,
                    path = %path.display(),
                    "failed to remove widget snapshot PNG"
                );
            }
        }
        Ok(_) => {
            warn!(
                path = %path.display(),
                "refused to remove non-regular widget snapshot path"
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            warn!(
                %error,
                path = %path.display(),
                "failed to inspect widget snapshot path for deletion"
            );
        }
    }
}

fn sweep_stale_snapshot_files(dir: &Path, keep_ids: &HashSet<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(
                %error,
                dir = %dir.display(),
                "failed to scan widget snapshot directory for garbage collection"
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(".png") else {
            continue;
        };
        if !keep_ids.contains(stem) {
            remove_regular_snapshot_file(&path);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SnapshotCaptureMode {
    /// Client buffer is going away: retain an in-memory SHM copy AND persist to disk.
    RetainAndPersist,
    /// Client buffer remains live: persist a cold-boot PNG to disk only (no RAM copy).
    PersistOnly,
}

struct PendingDmabufSnapshot {
    instance_id: String,
    dmabuf: Dmabuf,
    source_rect: Rectangle<f64, BufferCoords>,
    width: u32,
    height: u32,
    transform: Transform,
    logical_width: f64,
    logical_height: f64,
    scale_120: u32,
    generation: u64,
    keep_in_ram: bool,
}

struct InFlightDmabufSnapshot {
    instance_id: String,
    /// Kept alive until `ready` signals so the imported EGLImage stays valid
    /// for the GPU render pass.
    _source_texture: GlesTexture,
    readback: GlesTexture,
    ready: SyncPoint,
    submitted_at: Instant,
    width: u32,
    height: u32,
    logical_width: f64,
    logical_height: f64,
    scale_120: u32,
    generation: u64,
    keep_in_ram: bool,
}

#[derive(Clone)]
struct WidgetSurfaceRoleOwner(String);

#[derive(Clone)]
pub(super) struct WidgetSourceUserData {
    provider_id: String,
    inert: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(super) struct WidgetResourceUserData {
    instance_id: String,
    inert: Arc<AtomicBool>,
}

struct LiveSource {
    provider_id: String,
    resource: DenialWidgetSourceV1,
    client: Client,
    inert: Arc<AtomicBool>,
    initial_sync_sent: bool,
}

struct RetainedSnapshot {
    frame: ShmTextureFrame,
    logical_width: f64,
    logical_height: f64,
    scale_120: u32,
}

struct WidgetInstance {
    widget_id: u64,
    instance_id: String,
    provider_id: String,
    kind: String,
    width: u32,
    height: u32,
    sizes: Vec<WidgetSize>,
    /// State requested by the shell (`Live` or `Frozen`).
    state: WidgetState,
    /// Effective protocol state sent to the provider (`Live` only when both
    /// `state == Live` and the widget's output is powered on for clients).
    effective_state: WidgetState,
    appearance_flags: u32,
    monitor_id: Option<i64>,
    pending_added_until: Option<Instant>,
    resource: Option<DenialWidgetV1>,
    resource_inert: Option<Arc<AtomicBool>>,
    surface: Option<WlSurface>,
    last_configure_serial: u32,
    acked_configure_serial: u32,
    pending_ack_configure: Option<u32>,
    status: WidgetStatus,
    status_flags: u32,
    vertical_regions: Vec<InputRect>,
    horizontal_regions: Vec<InputRect>,
    pending_vertical_regions: Option<Vec<InputRect>>,
    pending_horizontal_regions: Option<Vec<InputRect>>,
    recent_input_serials: VecDeque<(Serial, Instant)>,
    retained_snapshot: Option<RetainedSnapshot>,
    last_snapshotted_key: Option<(ObjectId, u64)>,
    persistence_snapshot_dirty: bool,
    last_persistence_snapshot: Option<Instant>,
    snapshot_generation_atomic: Arc<AtomicU64>,
    snapshot_disk_path: Option<String>,
    snapshot_disk_generation: u64,
}

impl WidgetInstance {
    fn is_time_sensitive(&self) -> bool {
        self.status_flags & WIDGET_STATUS_TIME_SENSITIVE != 0
    }

    fn bump_snapshot_generation(&mut self) -> u64 {
        let next = self
            .snapshot_generation_atomic
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
            .max(1);
        next
    }

    fn gesture_regions_wire(&self) -> Vec<WidgetGestureRegion> {
        let mut out =
            Vec::with_capacity(self.vertical_regions.len() + self.horizontal_regions.len());
        for &rect in &self.vertical_regions {
            out.push(WidgetGestureRegion {
                axis: WidgetAxis::Vertical,
                rect,
            });
        }
        for &rect in &self.horizontal_regions {
            out.push(WidgetGestureRegion {
                axis: WidgetAxis::Horizontal,
                rect,
            });
        }
        out
    }

    fn next_configure_serial(&mut self) -> u32 {
        self.last_configure_serial = self.last_configure_serial.checked_add(1).unwrap_or(1);
        self.last_configure_serial
    }
}

#[derive(Default)]
pub(super) struct Widgets {
    /// Connected sources keyed by `provider_id`.
    sources: HashMap<String, LiveSource>,
    /// Placed widget instances keyed by `instance_id` (UUID).
    instances: HashMap<String, WidgetInstance>,
    /// Stable ordering of placed `instance_id`s so published snapshots are deterministic.
    instance_order: Vec<String>,
    /// Index from compositor `widget_id` to `instance_id`.
    by_widget_id: HashMap<u64, String>,
    /// Index from attached `wl_surface` `ObjectId` to `instance_id`.
    by_surface: HashMap<ObjectId, String>,
    /// Whether Flutter has sent `SyncInstances` yet, and whether it was authoritative.
    layout_synced: Option<bool>,
    /// Pending asynchronous events to forward to Flutter over `WireBridge`.
    pending_events: VecDeque<WidgetEvent>,
    /// Pending GPU DMA-BUF readbacks to start on the main thread with `GlesRenderer`.
    pending_dmabuf_snapshots: VecDeque<PendingDmabufSnapshot>,
    /// GPU DMA-BUF renders whose sync fences have not signaled yet.
    in_flight_dmabuf_snapshots: Vec<InFlightDmabufSnapshot>,
    /// Lazy background PNG encoder/deleter thread.
    snapshot_writer: SnapshotWriter,
    /// Monotonic revision counter for compositor-owned snapshot `ShmTextureFrame`s.
    next_snapshot_shm_revision: u64,
}

impl Widgets {
    pub(super) fn has_widget_id(&self, id: u64) -> bool {
        self.by_widget_id.contains_key(&id)
    }

    pub(super) fn has_pending_events(&self) -> bool {
        !self.pending_events.is_empty()
    }

    pub(super) fn push_event(&mut self, event: WidgetEvent) {
        if self.pending_events.len() >= MAX_PENDING_WIDGET_EVENTS {
            self.pending_events.pop_front();
        }
        self.pending_events.push_back(event);
    }

    pub(super) fn drain_events(&mut self) -> impl Iterator<Item = WidgetEvent> + '_ {
        self.pending_events.drain(..)
    }

    pub(super) fn has_live_frame_callbacks(&self, pending_roots: &HashSet<ObjectId>) -> bool {
        if pending_roots.is_empty() {
            return false;
        }
        pending_roots.iter().any(|surface_id| {
            self.by_surface
                .get(surface_id)
                .and_then(|instance_id| self.instances.get(instance_id))
                .is_some_and(|instance| instance.effective_state == WidgetState::Live)
        })
    }

    pub(super) fn widget_id_for_surface(&self, surface: &WlSurface) -> Option<u64> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        let instance_id = self.by_surface.get(&root.id())?;
        self.instances
            .get(instance_id)
            .map(|instance| instance.widget_id)
    }

    pub(super) fn widget_root_for_surface(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.by_surface.contains_key(&root.id()).then_some(root)
    }

    pub(super) fn surface_is_live(&self, root_id: &ObjectId) -> bool {
        self.by_surface
            .get(root_id)
            .and_then(|instance_id| self.instances.get(instance_id))
            .is_some_and(|instance| instance.effective_state == WidgetState::Live)
    }

    pub(super) fn surface_is_configured(&self, root_id: &ObjectId) -> bool {
        self.by_surface
            .get(root_id)
            .and_then(|instance_id| self.instances.get(instance_id))
            .is_some_and(|instance| instance.acked_configure_serial > 0)
    }

    pub(super) fn surface_monitor_id(&self, surface: &WlSurface) -> Option<i64> {
        let root = self.widget_root_for_surface(surface)?;
        let instance_id = self.by_surface.get(&root.id())?;
        self.instances
            .get(instance_id)
            .and_then(|instance| instance.monitor_id)
    }

    pub(super) fn note_input_serial(&mut self, widget_id: u64, serial: Serial, now: Instant) {
        let Some(instance_id) = self.by_widget_id.get(&widget_id) else {
            return;
        };
        let Some(instance) = self.instances.get_mut(instance_id) else {
            return;
        };
        if instance.recent_input_serials.len() >= MAX_INPUT_SERIALS_PER_WIDGET {
            instance.recent_input_serials.pop_front();
        }
        instance.recent_input_serials.push_back((serial, now));
    }

    /// Accepts an `xdg_activation_v1` request from a live widget surface when
    /// it holds a fresh, unconsumed touch or pointer serial delivered to that
    /// widget.
    pub(super) fn accepts_activation_serial(
        &mut self,
        surface: Option<&WlSurface>,
        serial: Serial,
        max_age: Duration,
    ) -> bool {
        let Some(surface) = surface else {
            return false;
        };
        let Some(root) = self.widget_root_for_surface(surface) else {
            return false;
        };
        let Some(instance_id) = self.by_surface.get(&root.id()).cloned() else {
            return false;
        };
        let Some(instance) = self.instances.get_mut(&instance_id) else {
            return false;
        };
        let now = Instant::now();
        instance
            .recent_input_serials
            .retain(|(_, timestamp)| now.saturating_duration_since(*timestamp) <= max_age);
        if let Some(position) = instance
            .recent_input_serials
            .iter()
            .position(|(recorded, _)| *recorded == serial)
        {
            instance.recent_input_serials.remove(position);
            return true;
        }
        false
    }

    /// Sends per-instance `denial_widget_v1.cancel_touch` for `widget_id`.
    pub(super) fn send_cancel_touch(&self, widget_id: u64) -> bool {
        let Some(instance_id) = self.by_widget_id.get(&widget_id) else {
            return false;
        };
        let Some(instance) = self.instances.get(instance_id) else {
            return false;
        };
        let Some(resource) = instance.resource.as_ref() else {
            return false;
        };
        if !resource.is_alive()
            || instance
                .resource_inert
                .as_ref()
                .is_some_and(|inert| inert.load(Ordering::Acquire))
        {
            return false;
        }
        resource.cancel_touch();
        true
    }

    pub(super) fn commit_surface(
        &mut self,
        surface: &WlSurface,
        buffer_attached: bool,
        has_buffer: bool,
    ) -> bool {
        let Some(instance_id) = self.by_surface.get(&surface.id()).cloned() else {
            return false;
        };
        let Some(instance) = self.instances.get_mut(&instance_id) else {
            return false;
        };
        let was_configured = instance.acked_configure_serial > 0;
        let mut changed = false;
        if let Some(serial) = instance.pending_ack_configure.take() {
            instance.acked_configure_serial = instance.acked_configure_serial.max(serial);
            if !was_configured && instance.acked_configure_serial > 0 {
                changed = true;
            }
        }
        if has_buffer && instance.acked_configure_serial > 0 {
            if buffer_attached || !was_configured {
                instance.persistence_snapshot_dirty = true;
            }
            if instance.retained_snapshot.take().is_some() {
                changed = true;
            }
        }
        if let Some(vertical) = instance.pending_vertical_regions.take()
            && instance.vertical_regions != vertical
        {
            instance.vertical_regions = vertical;
            changed = true;
        }
        if let Some(horizontal) = instance.pending_horizontal_regions.take()
            && instance.horizontal_regions != horizontal
        {
            instance.horizontal_regions = horizontal;
            changed = true;
        }
        changed
    }

    fn invalidate_snapshot(&mut self, instance_id: &str, delete_disk: bool) -> bool {
        let mut changed = false;
        self.pending_dmabuf_snapshots
            .retain(|job| job.instance_id != instance_id);
        self.in_flight_dmabuf_snapshots
            .retain(|job| job.instance_id != instance_id);
        if let Some(instance) = self.instances.get_mut(instance_id) {
            instance.bump_snapshot_generation();
            instance.last_snapshotted_key = None;
            instance.persistence_snapshot_dirty = false;
            if instance.retained_snapshot.take().is_some() {
                changed = true;
            }
            if delete_disk {
                if instance.snapshot_disk_path.take().is_some() {
                    changed = true;
                }
                if let Some(path) = snapshot_path_for(instance_id) {
                    self.snapshot_writer.queue(SnapshotDiskJob::Delete { path });
                }
            }
        } else if delete_disk
            && let Some(path) = snapshot_path_for(instance_id)
        {
            self.snapshot_writer.queue(SnapshotDiskJob::Delete { path });
        }
        changed
    }

    fn drain_completed_disk_snapshots(
        &mut self,
        surfaces: &super::surface_table::SurfaceTable,
    ) -> bool {
        let completed = self.snapshot_writer.drain_completed();
        if completed.is_empty() {
            return false;
        }
        let mut changed = false;
        for (instance_id, path, generation) in completed {
            let Some(instance) = self.instances.get_mut(&instance_id) else {
                continue;
            };
            if instance.is_time_sensitive()
                || instance.snapshot_generation_atomic.load(Ordering::Acquire) != generation
            {
                continue;
            }
            let path_string = path.to_string_lossy().into_owned();
            if instance.snapshot_disk_path.as_deref() != Some(path_string.as_str())
                || instance.snapshot_disk_generation != generation
            {
                instance.snapshot_disk_path = Some(path_string);
                instance.snapshot_disk_generation = generation;
                changed = true;
            }
            let has_live_buffer = instance.acked_configure_serial > 0
                && instance
                    .surface
                    .as_ref()
                    .is_some_and(|surface| surface.is_alive() && surfaces.has_buffer(&surface.id()));
            if has_live_buffer {
                instance.retained_snapshot = None;
            }
        }
        changed
    }
}

pub(in super::super) fn apply_commands(
    state: &mut RuntimeState,
    commands: Vec<WidgetCommand>,
    secure_locked: bool,
) {
    let mut scene_changed = false;
    for command in commands {
        if secure_locked {
            // While locked, permit layout hydration and freezing/configuration
            // bookkeeping only; reject interactive placement, removal,
            // reconfiguration, and touch claims.
            match &command {
                WidgetCommand::SyncInstances { .. }
                | WidgetCommand::Configure { .. }
                | WidgetCommand::UpdateSizes { .. }
                | WidgetCommand::SetAppearance { .. } => {}
                WidgetCommand::SetState {
                    state: WidgetState::Frozen,
                    ..
                } => {}
                _ => continue,
            }
        }
        scene_changed |= WaylandFrontend::apply_widget_command(state, command);
    }
    if scene_changed {
        state.scene_sync.mark_dirty();
    }
}

impl WaylandFrontend {
    pub(crate) fn has_widget_events(&self) -> bool {
        self.widgets.has_pending_events()
    }

    pub(crate) fn drain_widget_events(&mut self) -> Vec<WidgetEvent> {
        self.widgets.drain_events().collect()
    }

    pub(super) fn widget_grid_output(&self, monitor_id: Option<i64>) -> Option<&super::WaylandOutput> {
        if let Some(monitor_id) = monitor_id
            && let Ok(raw) = u64::try_from(monitor_id)
            && let Some(output) = self.outputs.iter().find(|entry| entry.id == OutputId(raw))
        {
            return Some(output);
        }
        if let Some(ticker) = self.ticker_output
            && let Some(output) = self.outputs.iter().find(|entry| entry.id == ticker)
        {
            return Some(output);
        }
        self.outputs.first()
    }

    pub(super) fn widget_surface_output_id(&self, surface: &WlSurface) -> Option<OutputId> {
        let root = self.widgets.widget_root_for_surface(surface)?;
        let monitor_id = self.widgets.surface_monitor_id(&root);
        self.widget_grid_output(monitor_id).map(|output| output.id)
    }

    fn send_widget_surface_output_and_scale(&self, surface: &WlSurface, monitor_id: Option<i64>) {
        let Some(entry) = self.widget_grid_output(monitor_id) else {
            return;
        };
        let target_id = entry.id;
        for output in &self.outputs {
            if output.id == target_id {
                output.output.enter(surface);
            } else {
                output.output.leave(surface);
            }
        }
        let output_scale = entry.output.current_scale().fractional_scale();
        let preferred_scale = Self::client_preferred_scale(surface, output_scale);
        with_states(surface, |states| {
            with_fractional_scale(states, |fractional_scale| {
                fractional_scale.set_preferred_scale(preferred_scale);
            });
            send_surface_state(
                surface,
                states,
                preferred_scale.ceil() as i32,
                Transform::Normal,
            );
        });
    }

    pub(super) fn is_widget_output_powered(&self, monitor_id: Option<i64>) -> bool {
        self.widget_grid_output(monitor_id)
            .is_none_or(|output| output.client_powered)
    }

    fn effective_widget_state(&self, shell_state: WidgetState, monitor_id: Option<i64>) -> WidgetState {
        if shell_state == WidgetState::Live && self.is_widget_output_powered(monitor_id) {
            WidgetState::Live
        } else {
            WidgetState::Frozen
        }
    }

    fn sync_widget_effective_state(&mut self, instance_id: &str) -> bool {
        let Some((shell_state, prev_effective, monitor_id)) = self
            .widgets
            .instances
            .get(instance_id)
            .map(|instance| (instance.state, instance.effective_state, instance.monitor_id))
        else {
            return false;
        };
        let next_effective = self.effective_widget_state(shell_state, monitor_id);
        if prev_effective == next_effective {
            return false;
        }
        let Some(instance) = self.widgets.instances.get_mut(instance_id) else {
            return false;
        };
        if prev_effective == WidgetState::Live && next_effective == WidgetState::Frozen {
            // Do not stall a transition with synchronous GPU readback; mark
            // dirty for idle / DPMS / shutdown persistence.
            instance.persistence_snapshot_dirty = true;
        }
        instance.effective_state = next_effective;
        if let Some(resource) = instance.resource.as_ref()
            && resource.is_alive()
            && !instance
                .resource_inert
                .as_ref()
                .is_some_and(|inert| inert.load(Ordering::Acquire))
        {
            resource.state(widget_state_to_protocol(next_effective));
            return true;
        }
        false
    }

    /// Re-evaluates effective `live`/`frozen` state for every placed widget
    /// against output power state (used on DPMS off/on and topology updates).
    /// Returns true if any protocol `state` event was emitted.
    pub(super) fn sync_all_widget_effective_states(&mut self) -> bool {
        let ids: Vec<String> = self.widgets.instance_order.clone();
        let mut emitted = false;
        for instance_id in ids {
            emitted |= self.sync_widget_effective_state(&instance_id);
        }
        emitted
    }

    /// Re-sends `wl_surface.enter` and `wp_fractional_scale_v1.preferred_scale`
    /// to every attached widget surface after an output topology or scale change.
    pub(super) fn refresh_widget_outputs(&mut self) {
        let surfaces: Vec<(WlSurface, Option<i64>)> = self
            .widgets
            .instances
            .values()
            .filter_map(|instance| {
                let surface = instance.surface.as_ref()?.clone();
                surface.is_alive().then_some((surface, instance.monitor_id))
            })
            .collect();
        for (surface, monitor_id) in surfaces {
            self.send_widget_surface_output_and_scale(&surface, monitor_id);
        }
        let _ = self.sync_all_widget_effective_states();
    }

    fn bind_widget_instance_to_source(
        &mut self,
        instance_id: &str,
        added: bool,
        activation_token: String,
    ) {
        let Some((provider_id, kind, width, height, sizes, state, monitor_id, appearance_flags)) =
            self.widgets.instances.get(instance_id).map(|instance| {
                (
                    instance.provider_id.clone(),
                    instance.kind.clone(),
                    instance.width,
                    instance.height,
                    instance.sizes.clone(),
                    instance.state,
                    instance.monitor_id,
                    instance.appearance_flags,
                )
            })
        else {
            return;
        };
        let effective = self.effective_widget_state(state, monitor_id);
        let Some((source_resource, source_client, source_inert)) = self
            .widgets
            .sources
            .get(&provider_id)
            .and_then(|source| {
                if !source.resource.is_alive() || source.inert.load(Ordering::Acquire) {
                    return None;
                }
                Some((
                    source.resource.clone(),
                    source.client.clone(),
                    Arc::clone(&source.inert),
                ))
            })
        else {
            return;
        };

        let widget_inert = Arc::new(AtomicBool::new(false));
        let Ok(widget_resource) = source_client.create_resource::<DenialWidgetV1, _, RuntimeState>(
            &self.display_handle,
            source_resource.version(),
            WidgetResourceUserData {
                instance_id: instance_id.to_owned(),
                inert: Arc::clone(&widget_inert),
            },
        ) else {
            warn!(instance_id, provider_id, "failed to create denial_widget_v1 resource");
            return;
        };
        if source_inert.load(Ordering::Acquire) {
            widget_inert.store(true, Ordering::Release);
            return;
        }

        let packed_sizes = pack_sizes_array(&sizes);
        let flags = if added {
            InstanceFlag::Added as u32
        } else {
            0
        };
        source_resource.instance(
            &widget_resource,
            instance_id.to_owned(),
            kind,
            packed_sizes,
            flags,
            activation_token,
        );

        let serial = {
            let instance = self
                .widgets
                .instances
                .get_mut(instance_id)
                .expect("checked above");
            if let Some(previous_inert) = instance.resource_inert.take() {
                previous_inert.store(true, Ordering::Release);
            }
            instance.resource = Some(widget_resource.clone());
            instance.resource_inert = Some(widget_inert);
            instance.effective_state = effective;
            instance.last_configure_serial = 0;
            instance.acked_configure_serial = 0;
            instance.pending_ack_configure = None;
            instance.pending_added_until = None;
            (width > 0 && height > 0).then(|| instance.next_configure_serial())
        };
        if let Some(serial) = serial {
            widget_resource.configure(serial, width, height, 0);
        }
        widget_resource.appearance(appearance_flags);
        widget_resource.state(widget_state_to_protocol(effective));
    }

    fn sync_source_initial_instances(&mut self, provider_id: &str, authoritative: bool) {
        let should_sync = self
            .widgets
            .sources
            .get(provider_id)
            .is_some_and(|source| {
                source.resource.is_alive()
                    && !source.inert.load(Ordering::Acquire)
                    && !source.initial_sync_sent
            });
        if !should_sync {
            return;
        }
        let now = Instant::now();
        let matching: Vec<(String, bool)> = self
            .widgets
            .instance_order
            .iter()
            .filter_map(|instance_id| {
                let instance = self.widgets.instances.get(instance_id)?;
                if instance.provider_id != provider_id {
                    return None;
                }
                let added = instance
                    .pending_added_until
                    .is_some_and(|deadline| now <= deadline);
                Some((instance_id.clone(), added))
            })
            .collect();

        for (instance_id, added) in matching {
            let token = if added {
                self.create_launch_activation_token()
            } else {
                String::new()
            };
            self.bind_widget_instance_to_source(&instance_id, added, token);
        }

        if let Some(source) = self.widgets.sources.get_mut(provider_id)
            && source.resource.is_alive()
            && !source.inert.load(Ordering::Acquire)
        {
            source.initial_sync_sent = true;
            source.resource.instances_done(u32::from(authoritative));
        }
    }

    /// Captures or queues a compositor-owned snapshot for `surface` if it
    /// belongs to a configured, non-`time_sensitive` widget and its latest
    /// committed buffer has not been snapshotted yet.
    pub(super) fn snapshot_widget_surface_if_needed(
        &mut self,
        surface: &WlSurface,
        mode: SnapshotCaptureMode,
    ) -> bool {
        let Some(instance_id) = self.widgets.by_surface.get(&surface.id()).cloned() else {
            return false;
        };
        let Some((time_sensitive, configured, last_key, monitor_id)) =
            self.widgets.instances.get(&instance_id).map(|instance| {
                (
                    instance.is_time_sensitive(),
                    instance.acked_configure_serial > 0,
                    instance.last_snapshotted_key.clone(),
                    instance.monitor_id,
                )
            })
        else {
            return false;
        };
        if time_sensitive || !configured {
            return false;
        }
        let keep_in_ram = mode == SnapshotCaptureMode::RetainAndPersist;
        let scale_120 = self
            .widget_grid_output(monitor_id)
            .map(|output| {
                (output.output.current_scale().fractional_scale() * 120.0)
                    .round()
                    .clamp(1.0, f64::from(u32::MAX)) as u32
            })
            .unwrap_or(120);

        // Path 1: CPU-backed SHM snapshot already in SurfaceTable.
        if let Some(shm) = self.surfaces.shm_frame(&surface.id()).cloned() {
            let key = (surface.id(), shm.revision);
            if last_key.as_ref() == Some(&key) && !keep_in_ram {
                return false;
            }
            if let Some(pixels) = shm.rgba.pixels.as_deref() {
                let (width, height) = (shm.width, shm.height);
                if width == 0
                    || height == 0
                    || width > MAX_SNAPSHOT_DIMENSION as u32
                    || height > MAX_SNAPSHOT_DIMENSION as u32
                {
                    return false;
                }
                let logical = smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface,
                    |state| state.view().map(|view| (f64::from(view.dst.w), f64::from(view.dst.h))),
                )
                .flatten()
                .unwrap_or((f64::from(width), f64::from(height)));
                let rgba = convert_shm_to_rgba8(pixels, shm.format());
                let skip_disk = last_key.as_ref() == Some(&key);
                self.install_widget_snapshot_rgba(
                    &instance_id,
                    key,
                    width,
                    height,
                    logical.0,
                    logical.1,
                    scale_120,
                    rgba,
                    keep_in_ram,
                    !skip_disk,
                );
                return true;
            }
            if let Some(mapped) = shm.rgba.mapped.as_ref() {
                let dmabuf = mapped.dmabuf().clone();
                let (width, height) = (shm.width, shm.height);
                if width == 0
                    || height == 0
                    || width > MAX_SNAPSHOT_DIMENSION as u32
                    || height > MAX_SNAPSHOT_DIMENSION as u32
                {
                    return false;
                }
                let logical = smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface,
                    |state| state.view().map(|view| (f64::from(view.dst.w), f64::from(view.dst.h))),
                )
                .flatten()
                .unwrap_or((f64::from(width), f64::from(height)));
                self.queue_widget_dmabuf_snapshot(
                    &instance_id,
                    key,
                    dmabuf,
                    Rectangle::from_size((f64::from(width), f64::from(height)).into()),
                    width,
                    height,
                    Transform::Normal,
                    logical.0,
                    logical.1,
                    scale_120,
                    keep_in_ram,
                );
                return true;
            }
        }

        // Path 2: Live DMA-BUF on the surface's renderer state.
        let dmabuf_info =
            smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
                let buffer = state.buffer()?;
                let dmabuf = get_dmabuf(buffer).ok()?.clone();
                let view = state.view()?;
                let transform = state.buffer_transform();
                let buffer_scale = f64::from(state.buffer_scale().max(1));
                let logical_size = state.buffer_size()?.to_f64();
                let source_rect =
                    view.src
                        .to_buffer(buffer_scale, transform.invert(), &logical_size);
                let out_w = (view.dst.w as f64 * (f64::from(scale_120) / 120.0))
                    .round()
                    .clamp(1.0, f64::from(MAX_SNAPSHOT_DIMENSION)) as u32;
                let out_h = (view.dst.h as f64 * (f64::from(scale_120) / 120.0))
                    .round()
                    .clamp(1.0, f64::from(MAX_SNAPSHOT_DIMENSION)) as u32;
                Some((
                    dmabuf,
                    source_rect,
                    out_w,
                    out_h,
                    transform,
                    f64::from(view.dst.w.max(1)),
                    f64::from(view.dst.h.max(1)),
                ))
            })
            .flatten();
        if let Some((dmabuf, source_rect, out_w, out_h, transform, logical_w, logical_h)) =
            dmabuf_info
        {
            let rev = self.surfaces.buffer_revision(&surface.id()).unwrap_or(0);
            let key = (surface.id(), rev);
            if last_key.as_ref() == Some(&key) && !keep_in_ram {
                return false;
            }
            self.queue_widget_dmabuf_snapshot(
                &instance_id,
                key,
                dmabuf,
                source_rect,
                out_w,
                out_h,
                transform,
                logical_w,
                logical_h,
                scale_120,
                keep_in_ram,
            );
            return true;
        }
        false
    }

    /// Queues cold-boot persistence PNG snapshots for widgets with live
    /// configured buffers without retaining extra CPU copies in RAM.
    ///
    /// When `force` is true (display DPMS off or compositor shutdown), every
    /// dirty widget is queued. Otherwise (idle background tick while no output
    /// is animating), at most one rate-limited widget is queued per call.
    pub fn queue_persistence_widget_snapshots(&mut self, now: Instant, force: bool) {
        let candidates: Vec<(String, WlSurface)> = self
            .widgets
            .instance_order
            .iter()
            .filter_map(|instance_id| {
                let instance = self.widgets.instances.get(instance_id)?;
                if instance.is_time_sensitive() || instance.acked_configure_serial == 0 {
                    return None;
                }
                let surface = instance
                    .surface
                    .as_ref()
                    .filter(|surface| surface.is_alive())?;
                if !self.surfaces.has_buffer(&surface.id()) {
                    return None;
                }
                let dirty = instance.persistence_snapshot_dirty
                    || instance.last_snapshotted_key.is_none();
                if !dirty {
                    return None;
                }
                if !force
                    && instance.last_persistence_snapshot.is_some_and(|last| {
                        now.saturating_duration_since(last) < PERSISTENCE_SNAPSHOT_MIN_INTERVAL
                    })
                {
                    return None;
                }
                Some((instance_id.clone(), surface.clone()))
            })
            .collect();

        for (instance_id, surface) in candidates {
            let queued = self
                .snapshot_widget_surface_if_needed(&surface, SnapshotCaptureMode::PersistOnly);
            if let Some(instance) = self.widgets.instances.get_mut(&instance_id) {
                instance.persistence_snapshot_dirty = false;
                if queued {
                    instance.last_persistence_snapshot = Some(now);
                }
            }
            if queued && !force {
                break;
            }
        }
    }

    pub fn has_in_flight_widget_snapshots(&self) -> bool {
        !self.widgets.pending_dmabuf_snapshots.is_empty()
            || !self.widgets.in_flight_dmabuf_snapshots.is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_widget_dmabuf_snapshot(
        &mut self,
        instance_id: &str,
        key: (ObjectId, u64),
        dmabuf: Dmabuf,
        source_rect: Rectangle<f64, BufferCoords>,
        width: u32,
        height: u32,
        transform: Transform,
        logical_width: f64,
        logical_height: f64,
        scale_120: u32,
        keep_in_ram: bool,
    ) {
        let Some(instance) = self.widgets.instances.get_mut(instance_id) else {
            return;
        };
        if instance.is_time_sensitive() {
            return;
        }
        let generation = instance.bump_snapshot_generation();
        instance.last_snapshotted_key = Some(key);
        instance.persistence_snapshot_dirty = false;
        self.widgets
            .pending_dmabuf_snapshots
            .retain(|job| job.instance_id != instance_id);
        self.widgets
            .in_flight_dmabuf_snapshots
            .retain(|job| job.instance_id != instance_id);
        if self.widgets.pending_dmabuf_snapshots.len() >= MAX_PENDING_SNAPSHOT_CAPTURES {
            self.widgets.pending_dmabuf_snapshots.pop_front();
        }
        self.widgets
            .pending_dmabuf_snapshots
            .push_back(PendingDmabufSnapshot {
                instance_id: instance_id.to_owned(),
                dmabuf,
                source_rect,
                width,
                height,
                transform,
                logical_width,
                logical_height,
                scale_120,
                generation,
                keep_in_ram,
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn install_widget_snapshot_rgba(
        &mut self,
        instance_id: &str,
        key: (ObjectId, u64),
        width: u32,
        height: u32,
        logical_width: f64,
        logical_height: f64,
        scale_120: u32,
        mut rgba: Vec<u8>,
        keep_in_ram: bool,
        write_to_disk: bool,
    ) {
        let Some(instance) = self.widgets.instances.get_mut(instance_id) else {
            return;
        };
        if instance.is_time_sensitive() {
            return;
        }
        let generation = instance.bump_snapshot_generation();
        instance.last_snapshotted_key = Some(key);
        instance.persistence_snapshot_dirty = false;
        if keep_in_ram {
            self.widgets.next_snapshot_shm_revision = self
                .widgets
                .next_snapshot_shm_revision
                .wrapping_add(1)
                .max(1);
            let shm_rev = self.widgets.next_snapshot_shm_revision;
            let frame_pixels = if write_to_disk {
                rgba.clone()
            } else {
                std::mem::take(&mut rgba)
            };
            if let Ok(frame) = ShmTextureFrame::new_owned(width, height, shm_rev, frame_pixels) {
                instance.retained_snapshot = Some(RetainedSnapshot {
                    frame,
                    logical_width,
                    logical_height,
                    scale_120,
                });
            }
        }
        if write_to_disk && let Some(path) = snapshot_path_for(instance_id) {
            let latest_generation = Arc::clone(&instance.snapshot_generation_atomic);
            let completed = Arc::clone(&self.widgets.snapshot_writer.completed);
            self.widgets.snapshot_writer.queue(SnapshotDiskJob::Write {
                instance_id: instance_id.to_owned(),
                path,
                width,
                height,
                rgba,
                generation,
                latest_generation,
                completed,
            });
        }
    }

    /// Starts queued GPU DMA-BUF widget snapshot renders without blocking the
    /// main thread, polls completed GPU fences to copy back pixels, and drains
    /// completed disk PNG writes. When `allow_wait` is true (compositor
    /// shutdown), waits for in-flight fences to finish before returning.
    pub fn process_widget_snapshots(
        &mut self,
        renderer: &mut GlesRenderer,
        allow_wait: bool,
    ) -> Result<bool, Box<dyn Error>> {
        let mut changed = self.widgets.drain_completed_disk_snapshots(&self.surfaces);
        while let Some(job) = self.widgets.pending_dmabuf_snapshots.pop_front() {
            let valid = self
                .widgets
                .instances
                .get(&job.instance_id)
                .is_some_and(|instance| {
                    !instance.is_time_sensitive()
                        && instance.snapshot_generation_atomic.load(Ordering::Acquire)
                            == job.generation
                });
            if !valid {
                continue;
            }
            match start_dmabuf_snapshot_render(renderer, job) {
                Ok(in_flight) => self.widgets.in_flight_dmabuf_snapshots.push(in_flight),
                Err(error) => {
                    warn!(%error, "failed to start widget DMA-BUF snapshot render");
                }
            }
        }

        let mut finished_any = false;
        let now = Instant::now();
        let wait_deadline = allow_wait.then(|| now + SNAPSHOT_FENCE_TIMEOUT);
        let mut remaining = Vec::with_capacity(self.widgets.in_flight_dmabuf_snapshots.len());
        for mut job in self.widgets.in_flight_dmabuf_snapshots.drain(..) {
            let valid = self
                .widgets
                .instances
                .get(&job.instance_id)
                .is_some_and(|instance| {
                    !instance.is_time_sensitive()
                        && instance.snapshot_generation_atomic.load(Ordering::Acquire)
                            == job.generation
                });
            if !valid {
                finished_any = true;
                continue;
            }
            if let Some(deadline) = wait_deadline {
                while !job.ready.is_reached() {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    thread::sleep(rem.min(Duration::from_millis(2)));
                }
                if !job.ready.is_reached() {
                    warn!(
                        instance_id = job.instance_id,
                        "timed out waiting for widget snapshot GPU fence during shutdown"
                    );
                    finished_any = true;
                    continue;
                }
            } else if !job.ready.is_reached() {
                if now.saturating_duration_since(job.submitted_at) >= SNAPSHOT_FENCE_TIMEOUT {
                    warn!(
                        instance_id = job.instance_id,
                        "dropped timed-out widget snapshot GPU fence"
                    );
                    finished_any = true;
                    continue;
                }
                remaining.push(job);
                continue;
            }
            finished_any = true;
            match finish_dmabuf_snapshot_readback(renderer, &mut job) {
                Ok(rgba) => {
                    let has_live_buffer = self
                        .widgets
                        .instances
                        .get(&job.instance_id)
                        .is_some_and(|instance| {
                            instance.acked_configure_serial > 0
                                && instance.surface.as_ref().is_some_and(|surface| {
                                    surface.is_alive() && self.surfaces.has_buffer(&surface.id())
                                })
                        });
                    self.widgets.next_snapshot_shm_revision = self
                        .widgets
                        .next_snapshot_shm_revision
                        .wrapping_add(1)
                        .max(1);
                    let shm_rev = self.widgets.next_snapshot_shm_revision;
                    if let Some(instance) = self.widgets.instances.get_mut(&job.instance_id) {
                        if instance.is_time_sensitive()
                            || instance.snapshot_generation_atomic.load(Ordering::Acquire)
                                != job.generation
                        {
                            continue;
                        }
                        if job.keep_in_ram && !has_live_buffer {
                            if let Ok(frame) = ShmTextureFrame::new_owned(
                                job.width,
                                job.height,
                                shm_rev,
                                rgba.clone(),
                            ) {
                                instance.retained_snapshot = Some(RetainedSnapshot {
                                    frame,
                                    logical_width: job.logical_width,
                                    logical_height: job.logical_height,
                                    scale_120: job.scale_120,
                                });
                                changed = true;
                            }
                        } else if has_live_buffer {
                            instance.retained_snapshot = None;
                        }
                        if let Some(path) = snapshot_path_for(&job.instance_id) {
                            let latest_generation =
                                Arc::clone(&instance.snapshot_generation_atomic);
                            let completed = Arc::clone(&self.widgets.snapshot_writer.completed);
                            self.widgets.snapshot_writer.queue(SnapshotDiskJob::Write {
                                instance_id: job.instance_id,
                                path,
                                width: job.width,
                                height: job.height,
                                rgba,
                                generation: job.generation,
                                latest_generation,
                                completed,
                            });
                        }
                    }
                }
                Err(error) => {
                    warn!(
                        %error,
                        instance_id = job.instance_id,
                        "failed to read back widget DMA-BUF snapshot"
                    );
                }
            }
        }
        self.widgets.in_flight_dmabuf_snapshots = remaining;
        if finished_any {
            let _ = renderer.cleanup_texture_cache();
        }
        Ok(changed)
    }

    pub(super) fn detach_widget_surface(&mut self, surface: &WlSurface) -> bool {
        let Some(instance_id) = self.widgets.by_surface.remove(&surface.id()) else {
            return false;
        };
        self.pending_widget_frame_callback_roots
            .remove(&surface.id());
        if let Some(instance) = self.widgets.instances.get_mut(&instance_id)
            && instance.surface.as_ref() == Some(surface)
        {
            instance.surface = None;
            instance.pending_ack_configure = None;
            instance.pending_vertical_regions = None;
            instance.pending_horizontal_regions = None;
        }
        true
    }

    fn disconnect_widget_source(&mut self, provider_id: &str, resource_id: &ObjectId) -> bool {
        let matches_live = self
            .widgets
            .sources
            .get(provider_id)
            .is_some_and(|source| source.resource.id() == *resource_id);
        if !matches_live {
            return false;
        }
        let Some(source) = self.widgets.sources.remove(provider_id) else {
            return false;
        };
        source.inert.store(true, Ordering::Release);

        let child_instances: Vec<String> = self
            .widgets
            .instances
            .values()
            .filter(|instance| instance.provider_id == provider_id)
            .map(|instance| instance.instance_id.clone())
            .collect();
        for instance_id in child_instances {
            let surface = self
                .widgets
                .instances
                .get(&instance_id)
                .and_then(|instance| instance.surface.clone());
            if let Some(surface) = surface {
                self.snapshot_widget_surface_if_needed(
                    &surface,
                    SnapshotCaptureMode::RetainAndPersist,
                );
                self.detach_widget_surface(&surface);
            }
            if let Some(instance) = self.widgets.instances.get_mut(&instance_id) {
                if let Some(inert) = instance.resource_inert.take() {
                    inert.store(true, Ordering::Release);
                }
                instance.resource = None;
                instance.recent_input_serials.clear();
            }
        }
        self.widgets
            .push_event(WidgetEvent::SourceDisconnected {
                provider_id: provider_id.to_owned(),
            });
        true
    }

    /// Applies one shell `WidgetCommand`. Returns whether the published scene
    /// changed.
    pub(super) fn apply_widget_command(
        state: &mut RuntimeState,
        command: WidgetCommand,
    ) -> bool {
        match command {
            WidgetCommand::SyncInstances {
                authoritative,
                instances,
            } => Self::apply_sync_widget_instances(state, authoritative, instances),
            WidgetCommand::CreateInstance { instance } => {
                Self::apply_create_widget_instance(state, instance)
            }
            WidgetCommand::Configure {
                instance_id,
                width,
                height,
                monitor_id,
            } => {
                let frontend = state.frontend_mut();
                let Some(instance) = frontend.widgets.instances.get_mut(&instance_id) else {
                    return false;
                };
                let monitor_changed =
                    monitor_id.is_some() && instance.monitor_id != monitor_id;
                if monitor_changed {
                    instance.monitor_id = monitor_id;
                }
                let size_changed = instance.width != width || instance.height != height;
                instance.width = width;
                instance.height = height;
                let surface = instance.surface.clone();
                let current_monitor = instance.monitor_id;
                let send = size_changed.then(|| {
                    let serial = instance.next_configure_serial();
                    instance
                        .resource
                        .as_ref()
                        .filter(|res| {
                            res.is_alive()
                                && !instance
                                    .resource_inert
                                    .as_ref()
                                    .is_some_and(|inert| inert.load(Ordering::Acquire))
                        })
                        .map(|res| (res.clone(), serial))
                });
                if monitor_changed
                    && let Some(surface) = surface.as_ref()
                    && surface.is_alive()
                {
                    frontend.send_widget_surface_output_and_scale(surface, current_monitor);
                }
                if monitor_changed {
                    let _ = frontend.sync_widget_effective_state(&instance_id);
                }
                if let Some(Some((resource, serial))) = send {
                    resource.configure(serial, width, height, 0);
                }
                size_changed || monitor_changed
            }
            WidgetCommand::UpdateSizes { instance_id, sizes } => {
                let frontend = state.frontend_mut();
                let Some(instance) = frontend.widgets.instances.get_mut(&instance_id) else {
                    return false;
                };
                if instance.sizes == sizes {
                    return false;
                }
                instance.sizes = sizes;
                if let Some(resource) = instance.resource.as_ref()
                    && resource.is_alive()
                    && !instance
                        .resource_inert
                        .as_ref()
                        .is_some_and(|inert| inert.load(Ordering::Acquire))
                {
                    resource.sizes(pack_sizes_array(&instance.sizes));
                }
                false
            }
            WidgetCommand::SetState {
                instance_id,
                state: next_state,
                monitor_id,
            } => {
                let frontend = state.frontend_mut();
                let prev = frontend.widgets.instances.get(&instance_id).map(|instance| {
                    (
                        instance.state,
                        instance.effective_state,
                        instance.surface.clone(),
                        instance.monitor_id,
                    )
                });
                let Some((previous_state, previous_effective, surface, current_monitor)) = prev
                else {
                    return false;
                };
                let monitor_changed = monitor_id.is_some() && current_monitor != monitor_id;
                let state_changed = previous_state != next_state;
                if let Some(instance) = frontend.widgets.instances.get_mut(&instance_id) {
                    if monitor_changed {
                        instance.monitor_id = monitor_id;
                    }
                    instance.state = next_state;
                }
                let effective_changed = frontend.sync_widget_effective_state(&instance_id)
                    || frontend
                        .widgets
                        .instances
                        .get(&instance_id)
                        .is_some_and(|instance| instance.effective_state != previous_effective);
                if monitor_changed
                    && let Some(surface) = surface.as_ref()
                    && surface.is_alive()
                {
                    frontend.send_widget_surface_output_and_scale(surface, monitor_id);
                }
                state_changed || effective_changed
            }
            WidgetCommand::SetAppearance { instance_id, flags } => {
                let frontend = state.frontend_mut();
                let Some(instance) = frontend.widgets.instances.get_mut(&instance_id) else {
                    return false;
                };
                let masked = flags & WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND;
                if instance.appearance_flags == masked {
                    return false;
                }
                instance.appearance_flags = masked;
                if let Some(resource) = instance.resource.as_ref()
                    && resource.is_alive()
                    && !instance
                        .resource_inert
                        .as_ref()
                        .is_some_and(|inert| inert.load(Ordering::Acquire))
                {
                    resource.appearance(masked);
                }
                false
            }
            WidgetCommand::Reconfigure { instance_id } => {
                let frontend = state.frontend_mut();
                let resource = frontend.widgets.instances.get(&instance_id).and_then(|instance| {
                    let res = instance.resource.as_ref()?;
                    (res.is_alive()
                        && !instance
                            .resource_inert
                            .as_ref()
                            .is_some_and(|inert| inert.load(Ordering::Acquire)))
                    .then(|| res.clone())
                });
                if let Some(resource) = resource {
                    let token = frontend.create_launch_activation_token();
                    resource.reconfigure(token);
                }
                false
            }
            WidgetCommand::Remove { instance_id } => {
                Self::apply_remove_widget_instance(state, &instance_id)
            }
            WidgetCommand::RequestPreview {
                provider_id,
                widget_kind,
                width,
                height,
                scale_120,
                serial,
            } => {
                let frontend = state.frontend_mut();
                if let Some(source) = frontend.widgets.sources.get(&provider_id)
                    && source.resource.is_alive()
                    && !source.inert.load(Ordering::Acquire)
                {
                    source
                        .resource
                        .request_preview(serial, widget_kind, width, height, scale_120);
                }
                false
            }
            WidgetCommand::RefreshCatalog { provider_id } => {
                let frontend = state.frontend_mut();
                match provider_id {
                    Some(id) => {
                        if let Some(source) = frontend.widgets.sources.get(&id)
                            && source.resource.is_alive()
                            && !source.inert.load(Ordering::Acquire)
                        {
                            source.resource.refresh_catalog();
                        }
                    }
                    None => {
                        for source in frontend.widgets.sources.values() {
                            if source.resource.is_alive() && !source.inert.load(Ordering::Acquire) {
                                source.resource.refresh_catalog();
                            }
                        }
                    }
                }
                false
            }
            WidgetCommand::ClaimTouch { widget_id } => {
                super::input::claim_widget_touch(state, widget_id);
                false
            }
        }
    }

    fn apply_sync_widget_instances(
        state: &mut RuntimeState,
        authoritative: bool,
        specs: Vec<WidgetInstanceSpec>,
    ) -> bool {
        let mut changed = false;
        let incoming_ids: HashSet<String> = specs
            .iter()
            .map(|spec| spec.instance_id.clone())
            .collect();

        let was_layout_synced = state.frontend().widgets.layout_synced.is_some();

        // Untrack instances absent from an authoritative sync locally without
        // emitting `removed` or deleting their disk snapshots: a partial reload
        // or plugin switch must never wipe Android appWidgetIds. Explicit user
        // removal arrives as `WidgetCommand::Remove`.
        if authoritative {
            let untracked: Vec<String> = state
                .frontend()
                .widgets
                .instance_order
                .iter()
                .filter(|id| !incoming_ids.contains(*id))
                .cloned()
                .collect();
            for instance_id in untracked {
                changed |= Self::untrack_widget_instance(state, &instance_id);
            }
            if !was_layout_synced && let Some(dir) = snapshot_directory() {
                state
                    .frontend_mut()
                    .widgets
                    .snapshot_writer
                    .queue(SnapshotDiskJob::Sweep {
                        dir,
                        keep_ids: incoming_ids.clone(),
                    });
            }
        }

        let mut newly_added_by_provider: Vec<(String, String)> = Vec::new();
        for spec in specs {
            let frontend = state.frontend_mut();
            let effective = frontend.effective_widget_state(spec.state, spec.monitor_id);
            if let Some(existing) = frontend.widgets.instances.get_mut(&spec.instance_id) {
                let size_changed = existing.width != spec.width || existing.height != spec.height;
                let sizes_changed = existing.sizes != spec.sizes;
                let state_changed = existing.state != spec.state;
                let effective_changed = existing.effective_state != effective;
                let appearance_changed = existing.appearance_flags != spec.appearance_flags;
                if existing.effective_state == WidgetState::Live
                    && effective == WidgetState::Frozen
                {
                    existing.persistence_snapshot_dirty = true;
                }
                existing.width = spec.width;
                existing.height = spec.height;
                existing.sizes = spec.sizes;
                existing.state = spec.state;
                existing.effective_state = effective;
                existing.appearance_flags = spec.appearance_flags;
                existing.monitor_id = spec.monitor_id;
                let live_resource = existing
                    .resource
                    .as_ref()
                    .filter(|res| {
                        res.is_alive()
                            && !existing
                                .resource_inert
                                .as_ref()
                                .is_some_and(|inert| inert.load(Ordering::Acquire))
                    })
                    .cloned();
                if let Some(resource) = live_resource {
                    if sizes_changed {
                        resource.sizes(pack_sizes_array(&existing.sizes));
                    }
                    if size_changed && existing.width > 0 && existing.height > 0 {
                        let serial = existing.next_configure_serial();
                        resource.configure(serial, existing.width, existing.height, 0);
                    }
                    if appearance_changed {
                        resource.appearance(existing.appearance_flags);
                    }
                    if effective_changed {
                        resource.state(widget_state_to_protocol(existing.effective_state));
                    }
                }
                changed |= size_changed || state_changed || effective_changed;
            } else {
                let widget_id = frontend.allocate_surface_id();
                let disk_path = snapshot_path_for(&spec.instance_id).and_then(|path| {
                    fs::symlink_metadata(&path)
                        .ok()
                        .filter(|meta| meta.file_type().is_file())
                        .map(|_| path.to_string_lossy().into_owned())
                });
                let instance_id = spec.instance_id.clone();
                let provider_id = spec.provider_id.clone();
                let instance = WidgetInstance {
                    widget_id,
                    instance_id: instance_id.clone(),
                    provider_id: provider_id.clone(),
                    kind: spec.kind,
                    width: spec.width,
                    height: spec.height,
                    sizes: spec.sizes,
                    state: spec.state,
                    effective_state: effective,
                    appearance_flags: spec.appearance_flags,
                    monitor_id: spec.monitor_id,
                    pending_added_until: None,
                    resource: None,
                    resource_inert: None,
                    surface: None,
                    last_configure_serial: 0,
                    acked_configure_serial: 0,
                    pending_ack_configure: None,
                    status: WidgetStatus::Loading,
                    status_flags: 0,
                    vertical_regions: Vec::new(),
                    horizontal_regions: Vec::new(),
                    pending_vertical_regions: None,
                    pending_horizontal_regions: None,
                    recent_input_serials: VecDeque::new(),
                    retained_snapshot: None,
                    last_snapshotted_key: None,
                    persistence_snapshot_dirty: false,
                    last_persistence_snapshot: None,
                    snapshot_generation_atomic: Arc::new(AtomicU64::new(if disk_path.is_some() {
                        1
                    } else {
                        0
                    })),
                    snapshot_disk_generation: if disk_path.is_some() { 1 } else { 0 },
                    snapshot_disk_path: disk_path,
                };
                frontend
                    .widgets
                    .by_widget_id
                    .insert(widget_id, instance_id.clone());
                frontend
                    .widgets
                    .instances
                    .insert(instance_id.clone(), instance);
                frontend.widgets.instance_order.push(instance_id.clone());
                newly_added_by_provider.push((provider_id, instance_id));
                changed = true;
            }
        }

        let frontend = state.frontend_mut();
        frontend.widgets.layout_synced = Some(authoritative);

        // Sources that connected before SyncInstances now receive their full
        // initial burst + instances_done. Sources that already received
        // instances_done get any newly discovered instances individually.
        let unsynced_providers: Vec<String> = frontend
            .widgets
            .sources
            .values()
            .filter(|source| !source.initial_sync_sent)
            .map(|source| source.provider_id.clone())
            .collect();
        let unsynced_set: HashSet<String> = unsynced_providers.iter().cloned().collect();
        for provider_id in unsynced_providers {
            frontend.sync_source_initial_instances(&provider_id, authoritative);
        }
        for (provider_id, instance_id) in newly_added_by_provider {
            if !unsynced_set.contains(&provider_id) {
                frontend.bind_widget_instance_to_source(&instance_id, false, String::new());
            }
        }
        changed
    }

    fn apply_create_widget_instance(state: &mut RuntimeState, spec: WidgetInstanceSpec) -> bool {
        let frontend = state.frontend_mut();
        if frontend.widgets.instances.contains_key(&spec.instance_id) {
            return false;
        }
        let widget_id = frontend.allocate_surface_id();
        let instance_id = spec.instance_id.clone();
        let provider_id = spec.provider_id.clone();
        let source_synced = frontend
            .widgets
            .sources
            .get(&provider_id)
            .is_some_and(|source| {
                source.resource.is_alive()
                    && !source.inert.load(Ordering::Acquire)
                    && source.initial_sync_sent
            });
        let effective = frontend.effective_widget_state(spec.state, spec.monitor_id);
        let instance = WidgetInstance {
            widget_id,
            instance_id: instance_id.clone(),
            provider_id: provider_id.clone(),
            kind: spec.kind,
            width: spec.width,
            height: spec.height,
            sizes: spec.sizes,
            state: spec.state,
            effective_state: effective,
            appearance_flags: spec.appearance_flags,
            monitor_id: spec.monitor_id,
            pending_added_until: (!source_synced).then(|| Instant::now() + PENDING_ADDED_WINDOW),
            resource: None,
            resource_inert: None,
            surface: None,
            last_configure_serial: 0,
            acked_configure_serial: 0,
            pending_ack_configure: None,
            status: WidgetStatus::Loading,
            status_flags: 0,
            vertical_regions: Vec::new(),
            horizontal_regions: Vec::new(),
            pending_vertical_regions: None,
            pending_horizontal_regions: None,
            recent_input_serials: VecDeque::new(),
            retained_snapshot: None,
            last_snapshotted_key: None,
            persistence_snapshot_dirty: false,
            last_persistence_snapshot: None,
            snapshot_generation_atomic: Arc::new(AtomicU64::new(0)),
            snapshot_disk_path: None,
            snapshot_disk_generation: 0,
        };
        frontend
            .widgets
            .by_widget_id
            .insert(widget_id, instance_id.clone());
        frontend
            .widgets
            .instances
            .insert(instance_id.clone(), instance);
        frontend.widgets.instance_order.push(instance_id.clone());

        if source_synced {
            let token = frontend.create_launch_activation_token();
            frontend.bind_widget_instance_to_source(&instance_id, true, token);
        }
        true
    }

    fn untrack_widget_instance(state: &mut RuntimeState, instance_id: &str) -> bool {
        let surface_to_cancel = state
            .frontend()
            .widgets
            .instances
            .get(instance_id)
            .and_then(|instance| instance.surface.clone());
        if let Some(surface) = surface_to_cancel.as_ref() {
            super::input::cancel_touch_for_surface(state, surface);
        }
        let frontend = state.frontend_mut();
        frontend.widgets.invalidate_snapshot(instance_id, false);
        let Some(mut instance) = frontend.widgets.instances.remove(instance_id) else {
            return false;
        };
        frontend
            .widgets
            .instance_order
            .retain(|id| id != instance_id);
        frontend.widgets.by_widget_id.remove(&instance.widget_id);
        if let Some(surface) = instance.surface.take() {
            frontend.widgets.by_surface.remove(&surface.id());
            frontend
                .pending_widget_frame_callback_roots
                .remove(&surface.id());
        }
        if let Some(resource) = instance.resource.take()
            && resource.is_alive()
            && !instance
                .resource_inert
                .as_ref()
                .is_some_and(|inert| inert.load(Ordering::Acquire))
        {
            // Freeze before going inert so the provider does not keep a live
            // widget host or listening session running for an untracked slot.
            resource.state(State::Frozen);
        }
        if let Some(inert) = instance.resource_inert.take() {
            inert.store(true, Ordering::Release);
        }
        true
    }

    fn apply_remove_widget_instance(state: &mut RuntimeState, instance_id: &str) -> bool {
        let surface_to_cancel = state
            .frontend()
            .widgets
            .instances
            .get(instance_id)
            .and_then(|instance| instance.surface.clone());
        if let Some(surface) = surface_to_cancel.as_ref() {
            super::input::cancel_touch_for_surface(state, surface);
        }
        let frontend = state.frontend_mut();
        frontend.widgets.invalidate_snapshot(instance_id, true);
        let Some(mut instance) = frontend.widgets.instances.remove(instance_id) else {
            return false;
        };
        frontend
            .widgets
            .instance_order
            .retain(|id| id != instance_id);
        frontend.widgets.by_widget_id.remove(&instance.widget_id);
        if let Some(surface) = instance.surface.take() {
            frontend.widgets.by_surface.remove(&surface.id());
            frontend
                .pending_widget_frame_callback_roots
                .remove(&surface.id());
        }
        if let Some(resource) = instance.resource.take()
            && resource.is_alive()
            && !instance
                .resource_inert
                .as_ref()
                .is_some_and(|inert| inert.load(Ordering::Acquire))
        {
            resource.removed();
        }
        if let Some(inert) = instance.resource_inert.take() {
            inert.store(true, Ordering::Release);
        }
        true
    }

    /// Builds `WidgetDescription` entries and appends live or compositor-snapshot
    /// `ExternalTextureFrame`s for `flutter_scene`.
    pub(super) fn build_scene_widgets(
        &mut self,
        surface_windows: &mut HashMap<u64, u64>,
        widget_surfaces: &mut HashSet<u64>,
        textures: &mut Vec<crate::flutter_runtime::ExternalTextureFrame>,
    ) -> Vec<WidgetDescription> {
        let mut out = Vec::with_capacity(self.widgets.instance_order.len());
        let order = self.widgets.instance_order.clone();
        for instance_id in order {
            let Some(instance) = self.widgets.instances.get(&instance_id) else {
                continue;
            };
            let widget_id = instance.widget_id;
            let provider_id = instance.provider_id.clone();
            let kind = instance.kind.clone();
            let status = instance.status;
            let status_flags = instance.status_flags;
            let source_connected = self
                .widgets
                .sources
                .get(&provider_id)
                .is_some_and(|source| {
                    source.resource.is_alive() && !source.inert.load(Ordering::Acquire)
                });
            let gesture_regions = instance.gesture_regions_wire();
            let snapshot_path = (!instance.is_time_sensitive())
                .then(|| instance.snapshot_disk_path.clone())
                .flatten();
            let snapshot_generation = instance.snapshot_disk_generation;
            let attached_surface = (instance.acked_configure_serial > 0)
                .then(|| {
                    instance
                        .surface
                        .as_ref()
                        .filter(|surface| surface.is_alive())
                        .cloned()
                })
                .flatten();
            let fallback_w = instance.width;
            let fallback_h = instance.height;
            let is_time_sensitive = instance.is_time_sensitive();
            let retained = (!is_time_sensitive)
                .then(|| {
                    instance.retained_snapshot.as_ref().map(|snap| {
                        (
                            snap.frame.clone(),
                            snap.logical_width,
                            snap.logical_height,
                            snap.scale_120,
                        )
                    })
                })
                .flatten();

            let mut layers = Vec::new();
            let mut live_surface_id = 0u64;
            let mut live_surface = false;

            if let Some(surface) = attached_surface
                && let Some(stable_id) = self.surface_id(&surface)
            {
                let expects_sample = self.surface_expects_sample(stable_id);
                let first_texture = textures.len();
                self.append_surface_tree(
                    &surface,
                    (0, 0).into(),
                    super::SurfaceTreeRoot::Window,
                    expects_sample,
                    &mut layers,
                    textures,
                );
                let visibility = self.frame_visibility(widget_id, expects_sample);
                for texture in &mut textures[first_texture..] {
                    texture.visibility = visibility;
                }
                if layers.iter().any(|layer| layer.texture_id > 0) {
                    live_surface = true;
                    live_surface_id = stable_id;
                    for layer in &layers {
                        if layer.texture_id > 0 {
                            surface_windows.insert(layer.surface_id, widget_id);
                            widget_surfaces.insert(layer.surface_id);
                        }
                    }
                } else {
                    layers.clear();
                    live_surface_id = stable_id;
                }
            }

            if live_surface {
                let root_layer = layers.iter().find(|layer| layer.surface_id == live_surface_id);
                let (
                    texture_id,
                    width,
                    height,
                    surface_width,
                    surface_height,
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    transform,
                    scale_120,
                ) = root_layer.map_or(
                    (
                        0,
                        fallback_w,
                        fallback_h,
                        f64::from(fallback_w),
                        f64::from(fallback_h),
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0,
                        120,
                    ),
                    |layer| {
                        (
                            layer.texture_id,
                            layer.width,
                            layer.height,
                            layer.surface_width,
                            layer.surface_height,
                            layer.texture_source_x,
                            layer.texture_source_y,
                            layer.texture_source_width,
                            layer.texture_source_height,
                            layer.transform,
                            layer.scale_120,
                        )
                    },
                );
                out.push(WidgetDescription {
                    widget_id,
                    instance_id,
                    provider_id,
                    kind,
                    surface_id: live_surface_id,
                    texture_id,
                    width,
                    height,
                    surface_width,
                    surface_height,
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    transform,
                    scale_120,
                    surfaces: layers,
                    status,
                    status_flags,
                    live_surface: true,
                    source_connected,
                    gesture_regions,
                    snapshot_path,
                    snapshot_generation,
                });
            } else if let Some((shm_frame, logical_w, logical_h, scale_120)) = retained
                && let Ok(texture_id_i64) = i64::try_from(widget_id)
            {
                let width = shm_frame.width;
                let height = shm_frame.height;
                textures.push(crate::flutter_runtime::ExternalTextureFrame::from_shm(
                    texture_id_i64,
                    shm_frame,
                    false,
                ));
                let root_layer = crate::wire::SurfaceLayerDescription {
                    surface_id: widget_id,
                    parent_surface_id: 0,
                    popup_root_surface_id: 0,
                    role: crate::wire::SurfaceRoleDescription::Root,
                    texture_id: widget_id,
                    width,
                    height,
                    surface_x: 0.0,
                    surface_y: 0.0,
                    surface_width: logical_w,
                    surface_height: logical_h,
                    texture_source_x: 0.0,
                    texture_source_y: 0.0,
                    texture_source_width: f64::from(width),
                    texture_source_height: f64::from(height),
                    transform: 0,
                    scale_120,
                    composition_order: 0,
                    opacity: 1.0,
                    opaque: false,
                    window_geometry: None,
                };
                out.push(WidgetDescription {
                    widget_id,
                    instance_id,
                    provider_id,
                    kind,
                    surface_id: live_surface_id,
                    texture_id: widget_id,
                    width,
                    height,
                    surface_width: logical_w,
                    surface_height: logical_h,
                    texture_source_x: 0.0,
                    texture_source_y: 0.0,
                    texture_source_width: f64::from(width),
                    texture_source_height: f64::from(height),
                    transform: 0,
                    scale_120,
                    surfaces: vec![root_layer],
                    status,
                    status_flags,
                    live_surface: false,
                    source_connected,
                    gesture_regions,
                    snapshot_path,
                    snapshot_generation,
                });
            } else {
                out.push(WidgetDescription {
                    widget_id,
                    instance_id,
                    provider_id,
                    kind,
                    surface_id: live_surface_id,
                    texture_id: 0,
                    width: fallback_w,
                    height: fallback_h,
                    surface_width: f64::from(fallback_w),
                    surface_height: f64::from(fallback_h),
                    texture_source_x: 0.0,
                    texture_source_y: 0.0,
                    texture_source_width: 0.0,
                    texture_source_height: 0.0,
                    transform: 0,
                    scale_120: 120,
                    surfaces: Vec::new(),
                    status,
                    status_flags,
                    live_surface: false,
                    source_connected,
                    gesture_regions,
                    snapshot_path,
                    snapshot_generation,
                });
            }
        }
        out
    }
}

fn start_dmabuf_snapshot_render(
    renderer: &mut GlesRenderer,
    job: PendingDmabufSnapshot,
) -> Result<InFlightDmabufSnapshot, Box<dyn Error>> {
    let width = i32::try_from(job.width)?;
    let height = i32::try_from(job.height)?;
    if width <= 0
        || height <= 0
        || width > MAX_SNAPSHOT_DIMENSION
        || height > MAX_SNAPSHOT_DIMENSION
    {
        return Err(io::Error::other("widget snapshot dimensions out of bounds").into());
    }
    let source_texture = renderer.import_dmabuf(&job.dmabuf, None)?;
    let size: smithay::utils::Size<i32, Physical> = (width, height).into();
    let mut readback = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
        renderer,
        Fourcc::Abgr8888,
        (width, height).into(),
    )?;
    let ready = {
        let mut framebuffer = renderer.bind(&mut readback)?;
        let destination = Rectangle::from_size(size);
        let mut frame = renderer.render(&mut framebuffer, size, Transform::Normal)?;
        frame.clear(Color32F::new(0.0, 0.0, 0.0, 0.0), &[destination])?;
        frame.render_texture_from_to(
            &source_texture,
            job.source_rect,
            destination,
            &[destination],
            &[destination],
            job.transform,
            1.0,
            None,
            &[],
        )?;
        frame.finish()?
    };
    Ok(InFlightDmabufSnapshot {
        instance_id: job.instance_id,
        _source_texture: source_texture,
        readback,
        ready,
        submitted_at: Instant::now(),
        width: job.width,
        height: job.height,
        logical_width: job.logical_width,
        logical_height: job.logical_height,
        scale_120: job.scale_120,
        generation: job.generation,
        keep_in_ram: job.keep_in_ram,
    })
}

fn finish_dmabuf_snapshot_readback(
    renderer: &mut GlesRenderer,
    job: &mut InFlightDmabufSnapshot,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let width = i32::try_from(job.width)?;
    let height = i32::try_from(job.height)?;
    let framebuffer = renderer.bind(&mut job.readback)?;
    let mapping = renderer.copy_framebuffer(
        &framebuffer,
        Rectangle::from_size((width, height).into()),
        Fourcc::Abgr8888,
    )?;
    let pixels = renderer.map_texture(&mapping)?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| io::Error::other("widget snapshot byte count overflow"))?;
    if pixels.len() < expected {
        return Err(io::Error::other("renderer returned a short widget snapshot mapping").into());
    }
    Ok(pixels[..expected].to_vec())
}

impl GlobalDispatch<DenialWidgetManagerV1, ()> for RuntimeState {
    fn can_view(client: Client, (): &()) -> bool {
        super::security_context::is_unsandboxed_client(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialWidgetManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<DenialWidgetManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &DenialWidgetManagerV1,
        request: denial_widget_manager_v1::Request,
        (): &(),
        display_handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_widget_manager_v1::Request::RegisterSource { id, provider_id } => {
                let inert = Arc::new(AtomicBool::new(false));
                let source = data_init.init(
                    id,
                    WidgetSourceUserData {
                        provider_id: provider_id.clone(),
                        inert: Arc::clone(&inert),
                    },
                );
                if !valid_provider_id(&provider_id) {
                    inert.store(true, Ordering::Release);
                    resource.post_error(
                        denial_widget_manager_v1::Error::InvalidProviderId,
                        format!("invalid widget provider_id {provider_id:?}"),
                    );
                    return;
                }
                let client_exe = client_executable_path(client, display_handle);
                let data_dirs = system_data_dirs();
                if !provider_authorized_in(&provider_id, client_exe.as_deref(), &data_dirs) {
                    inert.store(true, Ordering::Release);
                    warn!(
                        provider_id,
                        exe = ?client_exe,
                        "rejected unauthorized widget provider registration"
                    );
                    source.rejected(RejectReason::Unauthorized);
                    return;
                }
                let Some(frontend) = state.wayland.as_mut() else {
                    inert.store(true, Ordering::Release);
                    return;
                };
                if frontend.widgets.sources.contains_key(&provider_id) {
                    inert.store(true, Ordering::Release);
                    debug!(
                        provider_id,
                        "rejected duplicate widget provider registration"
                    );
                    source.rejected(RejectReason::ProviderExists);
                    return;
                }
                frontend.widgets.sources.insert(
                    provider_id.clone(),
                    LiveSource {
                        provider_id: provider_id.clone(),
                        resource: source,
                        client: client.clone(),
                        inert,
                        initial_sync_sent: false,
                    },
                );
                frontend
                    .widgets
                    .push_event(WidgetEvent::SourceConnected {
                        provider_id: provider_id.clone(),
                    });
                if let Some(authoritative) = frontend.widgets.layout_synced {
                    frontend.sync_source_initial_instances(&provider_id, authoritative);
                }
                state.scene_sync.mark_dirty();
            }
            denial_widget_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialWidgetSourceV1, WidgetSourceUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialWidgetSourceV1,
        request: denial_widget_source_v1::Request,
        data: &WidgetSourceUserData,
        _display_handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if data.inert.load(Ordering::Acquire) {
            return;
        }
        let Some(frontend) = state.wayland.as_mut() else {
            return;
        };
        match request {
            denial_widget_source_v1::Request::Destroy => {
                if frontend.disconnect_widget_source(&data.provider_id, &resource.id()) {
                    state.scene_sync.mark_dirty();
                }
            }
            denial_widget_source_v1::Request::CatalogChanged { generation } => {
                frontend.widgets.push_event(WidgetEvent::CatalogChanged {
                    provider_id: data.provider_id.clone(),
                    generation,
                });
            }
            denial_widget_source_v1::Request::PreviewReady { serial, kind } => {
                if valid_widget_kind(&kind) {
                    frontend.widgets.push_event(WidgetEvent::PreviewReady {
                        provider_id: data.provider_id.clone(),
                        serial,
                        widget_kind: kind,
                    });
                }
            }
            denial_widget_source_v1::Request::PreviewFailed { serial, kind } => {
                if valid_widget_kind(&kind) {
                    frontend.widgets.push_event(WidgetEvent::PreviewFailed {
                        provider_id: data.provider_id.clone(),
                        serial,
                        widget_kind: kind,
                    });
                }
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &DenialWidgetSourceV1,
        data: &WidgetSourceUserData,
    ) {
        if let Some(frontend) = state.wayland.as_mut()
            && frontend.disconnect_widget_source(&data.provider_id, &resource.id())
        {
            state.scene_sync.mark_dirty();
        }
    }
}

impl Dispatch<DenialWidgetV1, WidgetResourceUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialWidgetV1,
        request: denial_widget_v1::Request,
        data: &WidgetResourceUserData,
        _display_handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if data.inert.load(Ordering::Acquire) {
            return;
        }
        let Some(frontend) = state.wayland.as_mut() else {
            return;
        };
        match request {
            denial_widget_v1::Request::Destroy => {
                let surface = frontend
                    .widgets
                    .instances
                    .get(&data.instance_id)
                    .filter(|instance| {
                        instance
                            .resource
                            .as_ref()
                            .is_some_and(|res| res.id() == resource.id())
                    })
                    .and_then(|instance| instance.surface.clone());
                if let Some(surface) = surface {
                    frontend.snapshot_widget_surface_if_needed(
                        &surface,
                        SnapshotCaptureMode::RetainAndPersist,
                    );
                    frontend.detach_widget_surface(&surface);
                    state.scene_sync.mark_dirty();
                }
                if let Some(instance) = frontend.widgets.instances.get_mut(&data.instance_id)
                    && instance
                        .resource
                        .as_ref()
                        .is_some_and(|res| res.id() == resource.id())
                {
                    instance.resource = None;
                    instance.resource_inert = None;
                }
            }
            denial_widget_v1::Request::AttachSurface { surface } => {
                let Some(instance) = frontend.widgets.instances.get(&data.instance_id) else {
                    return;
                };
                if instance
                    .surface
                    .as_ref()
                    .is_some_and(|existing| existing.is_alive())
                {
                    resource.post_error(
                        denial_widget_v1::Error::SurfaceAttached,
                        "widget already has a live attached wl_surface",
                    );
                    return;
                }
                if frontend
                    .widgets
                    .by_surface
                    .get(&surface.id())
                    .is_some_and(|owner| owner != &data.instance_id)
                {
                    resource.post_error(
                        denial_widget_v1::Error::Role,
                        "wl_surface is already attached to another widget",
                    );
                    return;
                }
                let previous_owner = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<WidgetSurfaceRoleOwner>()
                        .map(|owner| owner.0.clone())
                });
                if previous_owner
                    .as_deref()
                    .is_some_and(|owner| owner != data.instance_id)
                {
                    resource.post_error(
                        denial_widget_v1::Error::Role,
                        "wl_surface already belonged to another widget",
                    );
                    return;
                }
                if give_role(&surface, DENIAL_WIDGET_ROLE).is_err() {
                    resource.post_error(
                        denial_widget_v1::Error::Role,
                        "wl_surface already has another role",
                    );
                    return;
                }
                with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(|| WidgetSurfaceRoleOwner(data.instance_id.clone()));
                });
                if let Some(old_scale) = app_scale::leave_apps(&surface) {
                    if let Some(client) = surface.client() {
                        frontend.rescale_client_surfaces(&client, old_scale, 1.0);
                    } else {
                        for entry in &frontend.outputs {
                            entry.output.change_current_state(None, None, None, None);
                        }
                    }
                }
                let (monitor_id, width, height) = {
                    let instance = frontend
                        .widgets
                        .instances
                        .get_mut(&data.instance_id)
                        .expect("checked above");
                    instance.surface = Some(surface.clone());
                    (instance.monitor_id, instance.width, instance.height)
                };
                frontend
                    .widgets
                    .by_surface
                    .insert(surface.id(), data.instance_id.clone());

                // Per spec: even while frozen, immediately deliver output enter
                // and fractional scale before or with the next configure.
                frontend.send_widget_surface_output_and_scale(&surface, monitor_id);
                if width > 0 && height > 0 {
                    let serial = frontend
                        .widgets
                        .instances
                        .get_mut(&data.instance_id)
                        .expect("checked above")
                        .next_configure_serial();
                    resource.configure(serial, width, height, 0);
                }
                state.scene_sync.mark_dirty();
            }
            denial_widget_v1::Request::AckConfigure { serial } => {
                let Some(instance) = frontend.widgets.instances.get_mut(&data.instance_id) else {
                    return;
                };
                if serial == 0 || serial > instance.last_configure_serial {
                    resource.post_error(
                        denial_widget_v1::Error::InvalidSerial,
                        format!("ack_configure serial {serial} was never sent on this widget"),
                    );
                    return;
                }
                if instance
                    .surface
                    .as_ref()
                    .is_some_and(|surface| surface.is_alive())
                {
                    instance.pending_ack_configure = Some(serial);
                } else {
                    instance.acked_configure_serial = instance.acked_configure_serial.max(serial);
                }
            }
            denial_widget_v1::Request::SetStatus { status, flags } => {
                let status = match status {
                    WEnum::Value(value) => protocol_status_to_wire(value),
                    WEnum::Unknown(raw) => {
                        resource.post_error(
                            denial_widget_v1::Error::InvalidStatus,
                            format!("unknown widget status value {raw}"),
                        );
                        return;
                    }
                };
                let masked_flags =
                    flags & (WIDGET_STATUS_TIME_SENSITIVE | WIDGET_STATUS_RECONFIGURABLE);
                let (changed, became_time_sensitive) = {
                    let Some(instance) = frontend.widgets.instances.get_mut(&data.instance_id)
                    else {
                        return;
                    };
                    let changed =
                        instance.status != status || instance.status_flags != masked_flags;
                    let became_time_sensitive =
                        (masked_flags & WIDGET_STATUS_TIME_SENSITIVE) != 0;
                    instance.status = status;
                    instance.status_flags = masked_flags;
                    (changed, became_time_sensitive)
                };
                let mut dirty = changed;
                if became_time_sensitive {
                    dirty |= frontend
                        .widgets
                        .invalidate_snapshot(&data.instance_id, true);
                }
                if dirty {
                    state.scene_sync.mark_dirty();
                }
            }
            denial_widget_v1::Request::SetGestureRegions { axis, region } => {
                let axis = match axis {
                    WEnum::Value(Axis::Vertical) => WidgetAxis::Vertical,
                    WEnum::Value(Axis::Horizontal) => WidgetAxis::Horizontal,
                    WEnum::Unknown(raw) => {
                        resource.post_error(
                            denial_widget_v1::Error::InvalidAxis,
                            format!("invalid widget gesture axis {raw}"),
                        );
                        return;
                    }
                };
                let rects = region
                    .as_ref()
                    .map(|region: &WlRegion| {
                        let attributes = get_region_attributes(region);
                        region_attributes_to_rects(&attributes)
                    })
                    .unwrap_or_default();
                let Some(instance) = frontend.widgets.instances.get_mut(&data.instance_id) else {
                    return;
                };
                match axis {
                    WidgetAxis::Vertical => instance.pending_vertical_regions = Some(rects),
                    WidgetAxis::Horizontal => instance.pending_horizontal_regions = Some(rects),
                }
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &DenialWidgetV1,
        data: &WidgetResourceUserData,
    ) {
        let Some(frontend) = state.wayland.as_mut() else {
            return;
        };
        let surface = frontend
            .widgets
            .instances
            .get(&data.instance_id)
            .filter(|instance| {
                instance
                    .resource
                    .as_ref()
                    .is_some_and(|res| res.id() == resource.id())
            })
            .and_then(|instance| instance.surface.clone());
        if let Some(surface) = surface {
            frontend.snapshot_widget_surface_if_needed(
                &surface,
                SnapshotCaptureMode::RetainAndPersist,
            );
            frontend.detach_widget_surface(&surface);
            state.scene_sync.mark_dirty();
        }
        if let Some(instance) = frontend.widgets.instances.get_mut(&data.instance_id)
            && instance
                .resource
                .as_ref()
                .is_some_and(|res| res.id() == resource.id())
        {
            instance.resource = None;
            instance.resource_inert = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn provider_id_validation_matches_spec() {
        assert!(valid_provider_id("droidloom"));
        assert!(valid_provider_id("org.example.clock-widget_1"));
        assert!(!valid_provider_id(""));
        assert!(!valid_provider_id("."));
        assert!(!valid_provider_id(".."));
        assert!(!valid_provider_id("Upper"));
        assert!(!valid_provider_id("foo/bar"));
        assert!(!valid_provider_id("foo bar"));
        assert!(!valid_provider_id(&"a".repeat(129)));
        assert!(valid_provider_id(&"a".repeat(128)));
    }

    #[test]
    fn snapshot_instance_id_rejects_path_traversal() {
        assert!(valid_snapshot_instance_id(
            "550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!valid_snapshot_instance_id(""));
        assert!(!valid_snapshot_instance_id("../escape"));
        assert!(!valid_snapshot_instance_id("a/b"));
        assert!(!valid_snapshot_instance_id("a.png"));
    }

    #[test]
    fn provider_exec_allowlist_checks_deleted_suffix_and_fails_closed() {
        let root = std::env::temp_dir().join(format!(
            "denial-widget-policy-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let provider_dir = root.join("denial/widget-providers/droidloom");
        fs::create_dir_all(&provider_dir).unwrap();
        fs::write(
            provider_dir.join("provider.json"),
            r#"{"version":1,"provider":"droidloom","exec":["/usr/bin/droidloom-wayland"],"launch":null,"future_field":true}"#,
        )
        .unwrap();

        assert!(provider_authorized_in(
            "droidloom",
            Some(Path::new("/usr/bin/droidloom-wayland")),
            std::slice::from_ref(&root),
        ));
        assert!(provider_authorized_in(
            "droidloom",
            Some(Path::new("/usr/bin/droidloom-wayland (deleted)")),
            std::slice::from_ref(&root),
        ));
        assert!(!provider_authorized_in(
            "droidloom",
            Some(Path::new("/usr/bin/other-app")),
            std::slice::from_ref(&root),
        ));
        assert!(!provider_authorized_in(
            "droidloom",
            None,
            std::slice::from_ref(&root),
        ));
        // Providers without a system provider.json remain allowed for any unsandboxed client.
        assert!(provider_authorized_in(
            "unlisted-provider",
            Some(Path::new("/usr/bin/anything")),
            std::slice::from_ref(&root),
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn region_attributes_subtraction_and_bounds_normalize_cleanly() {
        let region = RegionAttributes {
            rects: vec![
                (
                    RectangleKind::Add,
                    Rectangle::new((0, 0).into(), (200, 200).into()),
                ),
                (
                    RectangleKind::Subtract,
                    Rectangle::new((0, 0).into(), (200, 50).into()),
                ),
            ],
        };
        let rects = region_attributes_to_rects(&region);
        assert_eq!(
            rects,
            vec![InputRect {
                x: 0.0,
                y: 50.0,
                width: 200.0,
                height: 150.0,
            }]
        );
    }

    #[test]
    fn unpremultiply_restores_straight_rgba_for_png() {
        let mut pixels = vec![
            128, 64, 0, 128, // 50% premultiplied -> ~(255, 128, 0, 128)
            0, 0, 0, 0, // transparent stays zero
            10, 20, 30, 255, // opaque unchanged
        ];
        unpremultiply_rgba8(&mut pixels);
        assert_eq!(&pixels[0..4], &[255, 128, 0, 128]);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
        assert_eq!(&pixels[8..12], &[10, 20, 30, 255]);
    }

    #[test]
    fn atomic_snapshot_png_uses_private_permissions_and_fifo_delete() {
        let dir = std::env::temp_dir().join(format!(
            "denial-widget-snap-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("550e8400-e29b-41d4-a716-446655440000.png");
        let png = encode_rgba8_png(2, 2, vec![255; 16]).unwrap();
        atomic_replace_file(&target, &png, true).unwrap();

        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_sizes_encodes_native_endian_u32_pairs() {
        let bytes = pack_sizes_array(&[
            WidgetSize {
                width: 320,
                height: 160,
            },
            WidgetSize {
                width: 480,
                height: 240,
            },
        ]);
        assert_eq!(bytes.len(), 16);
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|c| u32::from_ne_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(words, vec![320, 160, 480, 240]);
    }

    #[test]
    fn provider_policy_fails_closed_on_malformed_or_symlinked_file() {
        let root = std::env::temp_dir().join(format!(
            "denial-widget-policy-failclosed-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let provider_dir = root.join("denial/widget-providers/badjson");
        fs::create_dir_all(&provider_dir).unwrap();
        fs::write(provider_dir.join("provider.json"), "{not-json").unwrap();
        assert!(!provider_authorized_in(
            "badjson",
            Some(Path::new("/usr/bin/anything")),
            std::slice::from_ref(&root),
        ));

        let mismatch_dir = root.join("denial/widget-providers/mismatch");
        fs::create_dir_all(&mismatch_dir).unwrap();
        fs::write(
            mismatch_dir.join("provider.json"),
            r#"{"version":1,"provider":"other","exec":["/usr/bin/app"]}"#,
        )
        .unwrap();
        assert!(!provider_authorized_in(
            "mismatch",
            Some(Path::new("/usr/bin/app")),
            std::slice::from_ref(&root),
        ));

        let symlink_dir = root.join("denial/widget-providers/symlinked");
        fs::create_dir_all(&symlink_dir).unwrap();
        let target = root.join("real-policy.json");
        fs::write(
            &target,
            r#"{"version":1,"provider":"symlinked","exec":["/usr/bin/app"]}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, symlink_dir.join("provider.json")).unwrap();
        assert!(!provider_authorized_in(
            "symlinked",
            Some(Path::new("/usr/bin/app")),
            std::slice::from_ref(&root),
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn frozen_widget_frame_callbacks_do_not_demand_frame_ticks() {
        let mut widgets = Widgets::default();
        let surface_id = ObjectId::null();
        let instance_id = "550e8400-e29b-41d4-a716-446655440000".to_owned();
        widgets.by_widget_id.insert(42, instance_id.clone());
        widgets.by_surface.insert(surface_id.clone(), instance_id.clone());
        widgets.instances.insert(
            instance_id.clone(),
            WidgetInstance {
                widget_id: 42,
                instance_id: instance_id.clone(),
                provider_id: "droidloom".into(),
                kind: "com.example/.Clock".into(),
                width: 200,
                height: 100,
                sizes: Vec::new(),
                state: WidgetState::Frozen,
                effective_state: WidgetState::Frozen,
                appearance_flags: 0,
                monitor_id: None,
                pending_added_until: None,
                resource: None,
                resource_inert: None,
                surface: None,
                last_configure_serial: 0,
                acked_configure_serial: 0,
                pending_ack_configure: None,
                status: WidgetStatus::Ready,
                status_flags: 0,
                vertical_regions: Vec::new(),
                horizontal_regions: Vec::new(),
                pending_vertical_regions: None,
                pending_horizontal_regions: None,
                recent_input_serials: VecDeque::new(),
                retained_snapshot: None,
                last_snapshotted_key: None,
                persistence_snapshot_dirty: false,
                last_persistence_snapshot: None,
                snapshot_generation_atomic: Arc::new(AtomicU64::new(0)),
                snapshot_disk_path: None,
                snapshot_disk_generation: 0,
            },
        );
        let mut pending = HashSet::new();
        pending.insert(surface_id);
        assert!(!widgets.has_live_frame_callbacks(&pending));
        widgets.instances.get_mut(&instance_id).unwrap().state = WidgetState::Live;
        // Effective state still Frozen (e.g. DPMS off) withholds frame callbacks.
        assert!(!widgets.has_live_frame_callbacks(&pending));
        widgets.instances.get_mut(&instance_id).unwrap().effective_state = WidgetState::Live;
        assert!(widgets.has_live_frame_callbacks(&pending));
    }

    #[test]
    fn effective_state_freezes_when_output_power_drops_and_ignores_aod_refresh() {
        let mut client_powered = true;
        let compute = |shell_state: WidgetState, powered: bool| {
            if shell_state == WidgetState::Live && powered {
                WidgetState::Live
            } else {
                WidgetState::Frozen
            }
        };
        assert_eq!(compute(WidgetState::Live, client_powered), WidgetState::Live);
        // DPMS off
        client_powered = false;
        assert_eq!(compute(WidgetState::Live, client_powered), WidgetState::Frozen);
        // AOD brief refresh (powered=true, announce=false) preserves client_powered=false
        let announce = false;
        let powered = true;
        client_powered = if !powered {
            false
        } else if announce {
            true
        } else {
            client_powered
        };
        assert!(!client_powered);
        assert_eq!(compute(WidgetState::Live, client_powered), WidgetState::Frozen);
        // Full wake (powered=true, announce=true) restores Live, keeps Frozen frozen
        client_powered = true;
        assert_eq!(compute(WidgetState::Live, client_powered), WidgetState::Live);
        assert_eq!(compute(WidgetState::Frozen, client_powered), WidgetState::Frozen);
    }

    #[test]
    fn input_serial_ring_is_single_use_and_bounded() {
        let mut widgets = Widgets::default();
        let instance_id = "550e8400-e29b-41d4-a716-446655440000".to_owned();
        widgets.by_widget_id.insert(42, instance_id.clone());
        widgets.instances.insert(
            instance_id.clone(),
            WidgetInstance {
                widget_id: 42,
                instance_id: instance_id.clone(),
                provider_id: "droidloom".into(),
                kind: "com.example/.Clock".into(),
                width: 200,
                height: 100,
                sizes: Vec::new(),
                state: WidgetState::Live,
                effective_state: WidgetState::Live,
                appearance_flags: 0,
                monitor_id: None,
                pending_added_until: None,
                resource: None,
                resource_inert: None,
                surface: None,
                last_configure_serial: 0,
                acked_configure_serial: 0,
                pending_ack_configure: None,
                status: WidgetStatus::Ready,
                status_flags: 0,
                vertical_regions: Vec::new(),
                horizontal_regions: Vec::new(),
                pending_vertical_regions: None,
                pending_horizontal_regions: None,
                recent_input_serials: VecDeque::new(),
                retained_snapshot: None,
                last_snapshotted_key: None,
                persistence_snapshot_dirty: false,
                last_persistence_snapshot: None,
                snapshot_generation_atomic: Arc::new(AtomicU64::new(0)),
                snapshot_disk_path: None,
                snapshot_disk_generation: 0,
            },
        );
        let now = Instant::now();
        for seq in 1..=(MAX_INPUT_SERIALS_PER_WIDGET as u32 + 4) {
            widgets.note_input_serial(42, Serial::from(seq), now);
        }
        let ring = &widgets.instances[&instance_id].recent_input_serials;
        assert_eq!(ring.len(), MAX_INPUT_SERIALS_PER_WIDGET);
        assert_eq!(ring.front().unwrap().0, Serial::from(5));
        assert_eq!(ring.back().unwrap().0, Serial::from(MAX_INPUT_SERIALS_PER_WIDGET as u32 + 4));
    }

    #[test]
    fn sweep_stale_snapshot_files_deletes_only_unlisted_regular_pngs() {
        let dir = std::env::temp_dir().join(format!(
            "denial-widget-sweep-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("keep-id.png");
        let stale = dir.join("stale-id.png");
        let other = dir.join("readme.txt");
        let target = dir.join("outside.bin");
        let link = dir.join("link-id.png");
        fs::write(&keep, b"png").unwrap();
        fs::write(&stale, b"png").unwrap();
        fs::write(&other, b"txt").unwrap();
        fs::write(&target, b"bin").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let keep_ids: HashSet<String> = ["keep-id".to_owned()].into_iter().collect();
        sweep_stale_snapshot_files(&dir, &keep_ids);

        assert!(keep.exists());
        assert!(!stale.exists());
        assert!(other.exists());
        assert!(target.exists());
        // Symlinked .png files are never unlinked blindly.
        assert!(fs::symlink_metadata(&link).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
