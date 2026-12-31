//! Flutter's OpenGL embedder wired directly to native per-output scanout pools.
//!
//! All ABI-facing code lives in `denial-flutter-engine`.  This module owns the
//! compositor side of the contract: shared EGL contexts, imported output FBOs,
//! atomic raster batches, and the buffer-state machine that prevents Flutter
//! from rendering into a buffer still being scanned out.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};

use denial_stagecraft::fast_map::{
    FastHashMap as HashMap, FastHashSet as HashSet, map_with_capacity, set_with_capacity,
};
use std::error::Error;
use std::ffi::{CStr, OsString, c_char, c_void};
use std::hash::Hash;
use std::io::{Read, Write};
use std::mem;
use std::os::fd::{AsFd, OwnedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use denial_core::topology::{
    AtlasPlan, OutputId, OutputTransform, PixelSize, RenderViewId, SCALE_BASE, TopologySnapshot,
};
use denial_flutter_engine::{
    BackingStoreRequest, CompositorBackingStore, DartRuntimeMode, EngineError, EngineEvent,
    EngineHost, EngineLibrary, EngineLocale, EngineProject, OpenGlHandler, PlatformMessage,
    PresentFrame, PresentView, RenderOutput, RenderOutputFfiScratch, RenderOutputTransform,
    ScheduledTask, sys,
};
use sha2::{Digest, Sha256};
use smithay::backend::allocator::dmabuf::{Dmabuf, WeakDmabuf};
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Format, Fourcc, Modifier};
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::egl::fence::EGLFence;
use smithay::backend::egl::{EGLContext, ffi as egl_ffi, get_proc_address};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, InputBackend,
    InputEvent as SmithayInputEvent, KeyState, PointerAxisEvent, PointerButtonEvent, TouchEvent,
};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::backend::renderer::gles::ffi as gl;
use smithay::backend::renderer::utils::Buffer as RendererBufferGuard;
use smithay::input::keyboard::ModifiersState;
use smithay::reexports::calloop::channel::Sender;
use smithay::utils::{Logical, Size};
use tracing::{debug, error, info, warn};

use super::ambient_display;
use super::egl_context;
use super::frame_scheduler::{FrameAction, OutputFrameRequest, PendingFrame};
use super::idle_policy;
use super::render_audit_enabled;
use super::wire::{self, WireBridge};

#[path = "flutter_runtime/fingerprint_scene.rs"]
mod fingerprint_scene;
pub(crate) use fingerprint_scene::FingerprintLayout;
#[path = "flutter_runtime/lock_frame.rs"]
mod lock_frame;
#[path = "flutter_runtime/mouse_cursor.rs"]
mod mouse_cursor;
#[path = "flutter_runtime/platform.rs"]
mod platform;
#[path = "flutter_runtime/system_command.rs"]
pub(super) mod system_command;
#[path = "flutter_runtime/text_input.rs"]
mod text_input;
pub(super) use super::wayland_frontend::input_method::InputMethodTransaction;
pub(super) use text_input::TextInputSnapshot;

#[path = "flutter_runtime/cursor_bridge.rs"]
mod cursor_bridge;
#[path = "flutter_runtime/cursor_scene.rs"]
mod cursor_scene;
#[path = "flutter_runtime/damage.rs"]
mod damage;
#[path = "flutter_runtime/engine_session.rs"]
mod engine_session;
pub(crate) use engine_session::{FlutterLaunch, PreparedFlutterRenderer};
pub(crate) use renderer::client_formats;
#[path = "flutter_runtime/event_pipeline.rs"]
mod event_pipeline;
#[path = "flutter_runtime/input.rs"]
mod input;
#[path = "flutter_runtime/output_pipeline.rs"]
mod output_pipeline;
#[path = "flutter_runtime/output_runtime.rs"]
mod output_runtime;
#[path = "flutter_runtime/platform_dispatch.rs"]
mod platform_dispatch;
#[path = "flutter_runtime/render_audit.rs"]
mod render_audit;
#[path = "flutter_runtime/renderer.rs"]
mod renderer;
#[path = "flutter_runtime/scene_bridge.rs"]
mod scene_bridge;
#[path = "flutter_runtime/service_bridge.rs"]
mod service_bridge;

use damage::{DamageRegion, MAX_DAMAGE_RECTS};
pub use event_pipeline::RuntimeEvent;
use event_pipeline::{
    CoalescedInbox, CoalescedWakeup, PendingPlatformTask, PlatformTaskBudget, PlatformTaskPermit,
};
pub use input::InputQueue;
use input::{InputRecord, KeyboardRecord, flutter_physical_scroll_delta, glfw_keycode};
pub use output_pipeline::ReadyOutputFrame;
use output_pipeline::{
    FrameCompletion, OutputBufferBroker, OutputPoolDescriptor, PendingVsyncBatons,
    RenderTargetBlocked, VsyncRegistration,
};
use render_audit::{RenderAuditStage, RenderDamageAudit};
pub use renderer::SampledBufferHoldBatch;
pub(super) use renderer::{
    BufferDamage, ExternalTextureFrame, FrameVisibility, OutputGeometryTransition,
    OutputRotationAdvance, ShmSnapshotPool, ShmTextureFrame, SyncedWaylandScene,
};
use renderer::{
    FlutterGlHandler, ROTATION_HOLD_LIMIT, ROTATION_LIMIT, RuntimeRenderOutput,
    shortest_rotation_delta,
};

const FLUTTER_KEY_EVENT_CHANNEL: &CStr = c"flutter/keyevent";
const FLUTTER_LIFECYCLE_CHANNEL: &CStr = c"flutter/lifecycle";
const FLUTTER_SETTINGS_CHANNEL: &CStr = c"flutter/settings";
const FLUTTER_LIFECYCLE_RESUMED: &[u8] = b"AppLifecycleState.resumed";
const FLUTTER_LIFECYCLE_HIDDEN: &[u8] = b"AppLifecycleState.hidden";
const AUDIO_CHANNEL: &CStr = c"denial/audio";
const AUDIO_STATE_CHANNEL: &CStr = c"denial/audio_state";
const AUDIO_STREAMS_STATE_CHANNEL: &CStr = c"denial/audio_streams_state";
const AUDIO_DEVICES_STATE_CHANNEL: &CStr = c"denial/audio_devices_state";
const BRIGHTNESS_CHANNEL: &CStr = c"denial/brightness";
const BRIGHTNESS_STATE_CHANNEL: &CStr = c"denial/brightness_state";
const FLASHLIGHT_CHANNEL: &CStr = c"denial/flashlight";
const FLASHLIGHT_STATE_CHANNEL: &CStr = c"denial/flashlight_state";
/// The shell asks for an XDG activation token (a request id, u64 LE) before
/// it asks an app to show itself, as a tray click does; deniald answers on
/// [`ACTIVATION_TOKEN_STATE_CHANNEL`] with the id and the token.
const ACTIVATION_TOKEN_CHANNEL: &CStr = c"denial/activation_token";
const ACTIVATION_TOKEN_STATE_CHANNEL: &CStr = c"denial/activation_token_state";
const MAX_PENDING_ACTIVATION_TOKENS: usize = 8;
const SOFTWARE_DIMMING_CHANNEL: &CStr = c"denial/software_dimming";
const SOFTWARE_DIMMING_STATE_CHANNEL: &CStr = c"denial/software_dimming_state";
const WINDOW_CLOSE_COMPLETE_CHANNEL: &CStr = c"denial/window_close_complete";
const CURSOR_PRESENTED_CHANNEL: &CStr = c"denial/cursor_presented";
const GLFW_MOD_CONTROL: u32 = 0x0002;
const GLFW_MOD_ALT: u32 = 0x0004;
// A client's live swapchain. Bindings of buffers the client destroyed are
// dropped as their buffer goes, not by this bound.
const MAX_CACHED_DMABUF_BINDINGS_PER_TEXTURE: usize = 8;
const MAX_CACHED_SHM_BINDINGS: usize = 32;
/// Bounds the set of textures whose import failure was already logged.
const MAX_LOGGED_IMPORT_FAILURES: usize = 256;
// SHM revisions own distinct GPU uploads. Unlike rotating dma-bufs, old
// revisions are not reusable client storage. Keep a small recent ring per
// surface while retaining the existing compositor-wide cache bound.
const MAX_CACHED_SHM_REVISIONS_PER_TEXTURE: usize = 3;
const MAX_CACHED_EXTERNAL_TEXTURE_LEASES: usize = 256;
const MAX_RECYCLED_SAMPLED_BUFFER_BATCHES: usize = 8;
const MAX_INPUT_EVENTS_PER_COMPOSITOR_ITERATION: usize = 64;
const MAX_PENDING_VSYNC_BATONS: usize = 256;
const MAX_PENDING_PLATFORM_TASKS: usize = 4096;
const MAX_RETAINED_WINDOW_CLOSE_LEASES: usize = 4096;
const MAX_PLATFORM_TASKS_PER_DISPATCH: usize = 256;
const INITIAL_PLATFORM_TASK_BATCH_CAPACITY: usize = 64;
const MAX_LIVE_EXTERNAL_TEXTURE_RESOURCES: usize = 1024;
const MAX_PENDING_AUDIO_REQUESTS: usize = 128;
const MAX_PENDING_USER_VERIFICATION: usize = 16;
const MAX_PENDING_BRIGHTNESS_REQUESTS: usize = 128;
const MAX_PENDING_FLASHLIGHT_REQUESTS: usize = 64;
const MAX_PENDING_SOFTWARE_DIMMING_REQUESTS: usize = 128;
const MAX_PENDING_UI_DEVELOPMENT_COMMANDS: usize = 64;
const WINDOW_CLOSE_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a merged native window image stays registered after its window
/// stops publishing it. Flutter's previous scene names it until Dart has
/// built a frame from the new window list, and every raster of that scene
/// before then would draw the window without content. Chromium does this
/// whenever a tooltip subsurface unmaps.
const NATIVE_TEXTURE_RETIREMENT_GRACE: Duration = Duration::from_millis(500);
const RENDER_AUDIT_INTERVAL: Duration = Duration::from_secs(1);
const TEXTURE_REPORT_INTERVAL: Duration = Duration::from_secs(5);
const FLUTTER_RESOURCE_CACHE_MAX_BYTES_THRESHOLD: usize = 256 * 1024 * 1024;

/// Borrowed native storage used only while constructing the Flutter EGL
/// target table. KMS keeps ownership of every DMA-BUF and framebuffer.
pub(super) struct OutputRenderTargetPool<'a> {
    pub output_id: OutputId,
    pub render_view_id: RenderViewId,
    pub configuration_generation: u64,
    pub size: PixelSize,
    pub initial_scanout: usize,
    /// Gamut correction for the copy from an off-screen target to scanout.
    pub color: Option<crate::output_color::OutputColor>,
    pub dmabufs: Vec<(&'a Dmabuf, Option<&'a Dmabuf>)>,
    /// Each buffer's transparent overlay buffer, which direct frames draw.
    pub overlays: Vec<Option<&'a Dmabuf>>,
    /// None preserves direct same-device rendering. Source slots and final
    /// scanout slots share an index, but have distinct storage and completion.
    pub transfers: Vec<Option<Arc<crate::gpu_transfer::TransferTarget>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct FlutterRuntimeFactory {
    bundle: PathBuf,
    project: EngineProject,
    library: Arc<EngineLibrary>,
}

impl FlutterRuntimeFactory {
    pub(super) fn bundle(&self) -> &Path {
        &self.bundle
    }

    pub(super) fn with_engine(
        bundle: &Path,
        engine_bundle: &Path,
        runtime: DartRuntimeMode,
    ) -> Result<Self, Box<dyn Error>> {
        // A plugin composition is compiled Dart and its assets. The engine
        // and its ICU data are the session's own.
        let official = project_from_bundle(engine_bundle, DartRuntimeMode::Aot)?;
        let assets = bundle.join("data/flutter_assets");
        if !assets.exists() {
            return Err(format!("Flutter assets are missing at {}", assets.display()).into());
        }
        let aot_library = first_file(&[bundle.join("lib/libapp.so"), bundle.join("libapp.so")])
            .ok_or_else(|| format!("{} has no libapp.so", bundle.display()))?;
        let project = EngineProject {
            assets,
            aot_library: Some(aot_library),
            runtime,
            ..official
        };
        let library = Arc::new(EngineLibrary::load(&project.engine_library)?);
        Ok(Self {
            bundle: bundle.to_owned(),
            project,
            library,
        })
    }

    pub(super) fn with_jit_release_engine(
        bundle: &Path,
        engine_bundle: &Path,
        engine_library: &Path,
    ) -> Result<Self, Box<dyn Error>> {
        // A jit_release plugin bundle carries kernel_blob.bin and its assets;
        // ICU data comes from the session's official bundle and the runtime
        // engine is the installed jit_release shared library.
        let official = project_from_bundle(engine_bundle, DartRuntimeMode::Aot)?;
        let assets = bundle.join("data/flutter_assets");
        let kernel = assets.join("kernel_blob.bin");
        let kernel_list = assets.join("kernel_blob.list");
        if !kernel.is_file() && !kernel_list.is_file() {
            return Err(format!(
                "JIT release kernel is missing at {} (or {})",
                kernel.display(),
                kernel_list.display()
            )
            .into());
        }
        let project = EngineProject {
            engine_library: engine_library.to_owned(),
            assets,
            aot_library: None,
            runtime: DartRuntimeMode::JitRelease,
            ..official
        };
        let library = Arc::new(EngineLibrary::load(&project.engine_library)?);
        Ok(Self {
            bundle: bundle.to_owned(),
            project,
            library,
        })
    }

    pub fn new(bundle: &Path, runtime: DartRuntimeMode) -> Result<Self, Box<dyn Error>> {
        let project = project_from_bundle(bundle, runtime)?;
        let library = Arc::new(EngineLibrary::load(&project.engine_library)?);
        Ok(Self {
            bundle: bundle.to_owned(),
            project,
            library,
        })
    }
}

#[derive(Debug)]
struct QueuedPlatformTask {
    task: ScheduledTask,
    permit: PlatformTaskPermit,
    order: u64,
}

impl PartialEq for QueuedPlatformTask {
    fn eq(&self, other: &Self) -> bool {
        self.task.target_time_nanos == other.task.target_time_nanos && self.order == other.order
    }
}

pub(super) fn engine_file_fingerprint(engine: &Path) -> Result<[u8; 32], Box<dyn Error>> {
    let mut file = std::fs::File::open(engine).map_err(|error| {
        format!(
            "could not open Flutter engine {}: {error}",
            engine.display()
        )
    })?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let bytes = file.read(&mut buffer).map_err(|error| {
            format!(
                "could not read Flutter engine {}: {error}",
                engine.display()
            )
        })?;
        if bytes == 0 {
            break;
        }
        digest.update(&buffer[..bytes]);
    }
    Ok(digest.finalize().into())
}

pub(super) fn bundle_engine_fingerprint(bundle: &Path) -> Result<[u8; 32], Box<dyn Error>> {
    let engine = first_file(&[
        bundle.join("lib/libflutter_engine.so"),
        bundle.join("libflutter_engine.so"),
    ])
    .ok_or_else(|| format!("{} has no libflutter_engine.so", bundle.display()))?;
    engine_file_fingerprint(&engine)
}

impl Eq for QueuedPlatformTask {}

impl PartialOrd for QueuedPlatformTask {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueuedPlatformTask {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // BinaryHeap is a max-heap. Reverse both stable scheduling keys so
        // the earliest deadline and then the oldest arrival stay at the top.
        other
            .task
            .target_time_nanos
            .cmp(&self.task.target_time_nanos)
            .then_with(|| other.order.cmp(&self.order))
    }
}

fn platform_task_dispatch_timeout(
    tasks: &BinaryHeap<QueuedPlatformTask>,
    now: u64,
) -> Option<Duration> {
    tasks
        .peek()
        .map(|queued| Duration::from_nanos(queued.task.target_time_nanos.saturating_sub(now)))
}

fn take_next_due_platform_task(
    tasks: &mut BinaryHeap<QueuedPlatformTask>,
    now: u64,
) -> Option<QueuedPlatformTask> {
    if tasks.peek()?.task.target_time_nanos > now {
        return None;
    }
    tasks.pop()
}

fn timeline_vsync_timestamps(
    engine_now_nanos: u64,
    observation_delay: Duration,
    target_after_deadline: Duration,
) -> (u64, u64) {
    let observation_delay = u64::try_from(observation_delay.as_nanos()).unwrap_or(u64::MAX);
    let target_after_deadline = u64::try_from(target_after_deadline.as_nanos()).unwrap_or(u64::MAX);
    let frame_start = engine_now_nanos.saturating_sub(observation_delay);
    (
        frame_start,
        frame_start.saturating_add(target_after_deadline),
    )
}

struct WindowCloseTextureLease {
    texture_ids: Vec<i64>,
    expires_at: Instant,
}

#[derive(Default)]
struct RetiredWindowCloseLeases {
    lease_count: usize,
    texture_ids: Vec<i64>,
    first_window_id: Option<u64>,
    first_window_republished: bool,
}

#[derive(Default)]
struct WindowCloseTextureLeases {
    published_windows: HashMap<u64, Vec<i64>>,
    closing_windows: HashMap<u64, WindowCloseTextureLease>,
    retained_texture_references: HashMap<i64, usize>,
}

impl WindowCloseTextureLeases {
    fn is_empty(&self) -> bool {
        self.closing_windows.is_empty()
    }

    fn next_expiry(&self) -> Option<Instant> {
        self.closing_windows
            .values()
            .map(|lease| lease.expires_at)
            .min()
    }

    fn publish(
        &mut self,
        next_windows: HashMap<u64, Vec<i64>>,
        now: Instant,
    ) -> RetiredWindowCloseLeases {
        let previous_windows = mem::replace(&mut self.published_windows, next_windows);
        let removed_windows = previous_windows
            .into_iter()
            .filter(|(window_id, _)| !self.published_windows.contains_key(window_id))
            .collect::<Vec<_>>();
        let mut retired = RetiredWindowCloseLeases::default();

        for (window_id, texture_ids) in removed_windows {
            if texture_ids.is_empty() {
                continue;
            }
            if self.closing_windows.contains_key(&window_id) {
                self.remove(window_id, &mut retired);
                retired.lease_count = retired.lease_count.saturating_add(1);
            }
            while self.closing_windows.len() >= MAX_RETAINED_WINDOW_CLOSE_LEASES {
                let Some(oldest_window_id) = self
                    .closing_windows
                    .iter()
                    .min_by_key(|(_, lease)| lease.expires_at)
                    .map(|(window_id, _)| *window_id)
                else {
                    break;
                };
                self.remove(oldest_window_id, &mut retired);
                retired.lease_count = retired.lease_count.saturating_add(1);
            }
            for texture_id in &texture_ids {
                let references = self
                    .retained_texture_references
                    .entry(*texture_id)
                    .or_default();
                *references = references.saturating_add(1);
            }
            self.closing_windows.insert(
                window_id,
                WindowCloseTextureLease {
                    texture_ids,
                    expires_at: now.checked_add(WINDOW_CLOSE_LEASE_TIMEOUT).unwrap_or(now),
                },
            );
        }
        retired
    }

    fn complete(&mut self, window_id: u64) -> RetiredWindowCloseLeases {
        let mut retired = RetiredWindowCloseLeases::default();
        if self.remove(window_id, &mut retired) {
            retired.lease_count = 1;
        }
        retired
    }

    fn expire(&mut self, now: Instant) -> RetiredWindowCloseLeases {
        let expired_window_ids = self
            .closing_windows
            .iter()
            .filter_map(|(window_id, lease)| (lease.expires_at <= now).then_some(*window_id))
            .collect::<Vec<_>>();
        let mut retired = RetiredWindowCloseLeases::default();
        for window_id in expired_window_ids {
            if self.remove(window_id, &mut retired) {
                retired.lease_count = retired.lease_count.saturating_add(1);
            }
        }
        retired
    }

    fn retains_texture(&self, texture_id: i64) -> bool {
        self.retained_texture_references.contains_key(&texture_id)
    }

    fn remove(&mut self, window_id: u64, retired: &mut RetiredWindowCloseLeases) -> bool {
        let Some(lease) = self.closing_windows.remove(&window_id) else {
            return false;
        };
        if retired.first_window_id.is_none() {
            retired.first_window_id = Some(window_id);
            retired.first_window_republished = self.published_windows.contains_key(&window_id);
        }
        for texture_id in lease.texture_ids {
            let remove_reference = self
                .retained_texture_references
                .get_mut(&texture_id)
                .is_some_and(|references| {
                    *references = references.saturating_sub(1);
                    *references == 0
                });
            if remove_reference {
                self.retained_texture_references.remove(&texture_id);
            }
            retired.texture_ids.push(texture_id);
        }
        true
    }
}

fn window_texture_map(windows: &[wire::WindowDescription]) -> HashMap<u64, Vec<i64>> {
    let mut textures = map_with_capacity(windows.len());
    for window in windows
        .iter()
        .filter(|window| !window.content_kind.is_layer_shell())
    {
        let mut texture_ids: Vec<i64> = if window.surfaces.is_empty() {
            i64::try_from(window.texture_id)
                .ok()
                .filter(|texture_id| *texture_id > 0)
                .into_iter()
                .collect()
        } else {
            window
                .surfaces
                .iter()
                .filter_map(|surface| i64::try_from(surface.texture_id).ok())
                .filter(|texture_id| *texture_id > 0)
                .collect()
        };
        if let Some(client) = window.client_texture {
            texture_ids.push(client.texture_id as i64);
        }
        textures.insert(window.window_id, texture_ids);
    }
    textures
}

fn decode_window_close_complete(data: &[u8]) -> Option<u64> {
    let window_id = u64::from_le_bytes(data.try_into().ok()?);
    (window_id > 0).then_some(window_id)
}

fn decode_cursor_presented(data: &[u8]) -> Option<u64> {
    let epoch = u64::from_le_bytes(data.try_into().ok()?);
    (epoch > 0).then_some(epoch)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TextureOutputMembership {
    One(OutputId),
    Two([OutputId; 2]),
    Many(Arc<[OutputId]>),
}

impl TextureOutputMembership {
    fn from_outputs(mut outputs: impl Iterator<Item = OutputId>) -> Option<Self> {
        let first = outputs.next()?;
        let Some(second) = outputs.next() else {
            return Some(Self::One(first));
        };
        let Some(third) = outputs.next() else {
            return Some(Self::Two([first, second]));
        };

        let mut many = Vec::with_capacity(outputs.size_hint().0.saturating_add(3));
        many.extend([first, second, third]);
        many.extend(outputs);
        Some(Self::Many(many.into()))
    }

    fn outputs(&self) -> &[OutputId] {
        match self {
            Self::One(output) => std::slice::from_ref(output),
            Self::Two(outputs) => outputs,
            Self::Many(outputs) => outputs,
        }
    }
}

pub struct FlutterRuntime {
    host: Option<EngineHost>,
    handler: Arc<FlutterGlHandler>,
    wire: WireBridge,
    text_input: text_input::TextInputPlugin,
    /// Key events sent to the framework whose reply has not come yet, oldest
    /// first. A key no widget handled goes to the text input afterwards.
    unanswered_key_events: VecDeque<KeyboardRecord>,
    platform: platform::PlatformPlugin,
    mouse_cursor: mouse_cursor::MouseCursorPlugin,
    clipboard: super::clipboard::ClipboardManager,
    published_clipboard_revision: u64,
    published_weather_revision: u64,
    published_rotation_offer: u8,
    accepted_rotation_offer: Option<u8>,
    lock_camera_request: Option<super::lock_camera::Request>,
    published_lock_camera: [u8; 10],
    pending_stay_awake: Option<bool>,
    published_stay_awake: bool,
    system_commands: system_command::SystemCommandHandler,
    authentication: Arc<super::authentication::AuthenticationController>,
    pending_audio_requests: VecDeque<super::system_controls::AudioRequest>,
    pending_brightness_requests: VecDeque<super::system_controls::BrightnessRequest>,
    pending_flashlight_requests: VecDeque<super::system_controls::FlashlightRequest>,
    pending_activation_tokens: VecDeque<u64>,
    pending_software_dimming_requests: VecDeque<super::gamma_control::SoftwareDimmingRequest>,
    pending_ui_development_commands: VecDeque<super::ui_development::UiDevelopmentCommand>,
    pub(super) input_deck_commands: VecDeque<super::input_deck::Command>,
    pub(super) input_deck_snapshot: Option<super::input_deck::Snapshot>,
    pub(super) shell_drop_reply: Option<crate::wayland_frontend::ShellDropReply>,
    pending_idle_policy: Option<idle_policy::IdlePolicyConfiguration>,
    pending_display_power: Option<idle_policy::DisplayPowerRequest>,
    pending_ambient_display_ready: bool,
    pending_ambient_display_redraw: bool,
    /// The shell asks for backdrop samples (`backdrop_sample.rs`).
    backdrop_sampling: bool,
    /// Its requests changed: a still screen needs a frame to sample them.
    pending_backdrop_redraw: bool,
    pending_user_verification: VecDeque<Vec<u8>>,
    pending_vm_service_uri: Option<String>,
    generation: u64,
    scheduled_tasks: BinaryHeap<QueuedPlatformTask>,
    platform_task_scratch: Vec<PendingPlatformTask>,
    next_platform_task_order: u64,
    registered_external_textures: HashSet<i64>,
    scene_texture_ids: HashSet<i64>,
    cursor_texture_ids: HashSet<i64>,
    retired_cursor_texture_ids: BTreeMap<u64, HashSet<i64>>,
    cursor_epoch: u64,
    cursor_scene: cursor_scene::CursorScene,
    cursor_output: Option<OutputId>,
    render_outputs: Vec<RuntimeRenderOutput>,
    render_output_configuration: Vec<RenderOutput>,
    /// When the outputs began to turn, while they do.
    output_rotation: Option<Instant>,
    render_output_ffi_scratch: RenderOutputFfiScratch,
    texture_output_membership: HashMap<i64, TextureOutputMembership>,
    pending_output_updates: BTreeMap<OutputId, BTreeSet<i64>>,
    changed_texture_scratch: Vec<i64>,
    render_view_scratch: Vec<i64>,
    render_texture_scratch: Vec<i64>,
    scene_change_scratch: Vec<(i64, bool, Instant)>,
    pending_shell_hint: Option<(OutputId, Instant)>,
    screenshot_texture_id: Option<i64>,
    scene_texture_id_scratch: Vec<i64>,
    window_close_texture_leases: WindowCloseTextureLeases,
    /// Merged native window images no longer published, by unregistration
    /// deadline. See `NATIVE_TEXTURE_RETIREMENT_GRACE`.
    retiring_native_textures: HashMap<i64, Instant>,
    pending_frame_texture_ids: Vec<i64>,
    pointer_event_scratch: Vec<sys::FlutterPointerEvent>,
    key_event_scratch: Vec<u8>,
    device_pixel_ratio: f64,
    frame_interval: Duration,
    kms_frame_clock_enabled: bool,
    outputs_visible: Option<bool>,
    lock_frame_gate: lock_frame::LockFrameGate,
    fingerprint_scene: fingerprint_scene::FingerprintScene,
    published_text_input_state: Option<crate::wayland_frontend::SoftwareKeyboardState>,
    frame_ready_observed: bool,
    first_frame_received: bool,
    last_vsync_target_nanos: u64,
    last_pointer_timestamp_micros: usize,
    touch_timing: input::TouchTimingAudit,
}

/// Keeps one published physical-output target unavailable to Flutter while an
/// asynchronous compositor consumer still reads it. The lease owns the exact
/// renderer generation which published the slot, so a topology-driven Flutter
/// restart cannot redirect its eventual release into a replacement pool.
pub(super) struct OutputBufferLease {
    handler: Arc<FlutterGlHandler>,
    output: OutputId,
    index: usize,
}

impl Drop for OutputBufferLease {
    fn drop(&mut self) {
        let released = self.handler.release_output(self.output, self.index);
        debug_assert!(released.is_ok(), "asynchronous output lease lost its owner");
    }
}

fn encode_key_event(event: KeyboardRecord, output: &mut Vec<u8>) {
    let keycode = glfw_keycode(event.keycode);
    let event_type = if event.pressed { "keydown" } else { "keyup" };
    output.clear();
    if event.unicode == 0 {
        write!(
            output,
            r#"{{"keyCode":{keycode},"keymap":"linux","toolkit":"glfw","scanCode":{keycode},"modifiers":{},"type":"{event_type}"}}"#,
            event.modifiers,
        )
        .expect("writing JSON into a Vec cannot fail");
    } else {
        write!(
            output,
            r#"{{"keyCode":{keycode},"keymap":"linux","toolkit":"glfw","scanCode":{keycode},"modifiers":{},"type":"{event_type}","unicodeScalarValues":{}}}"#,
            event.modifiers, event.unicode,
        )
        .expect("writing JSON into a Vec cannot fail");
    }
}

/// Snapshot of the exact plane and source contract established when Flutter
/// and Stagecraft last produced a `Direct` frame for an output.
///
/// Holds no `Dmabuf` or `ExternalBufferGuard`, so retaining it never pins a
/// client's swapchain buffer.
#[derive(Clone, Debug)]
pub(crate) struct DirectBypassBaseline {
    pub(crate) texture_id: i64,
    pub(crate) merged_texture_id: Option<i64>,
    pub(crate) metadata_revision: u64,
    pub(in crate::flutter_runtime) format: Format,
    pub(in crate::flutter_runtime) size: (u32, u32),
    pub(in crate::flutter_runtime) presentation: denial_flutter_engine::ExternalTexturePresentation,
    pub(in crate::flutter_runtime) layer: Option<renderer::native_window::LayerPlacement>,
    pub(in crate::flutter_runtime) color: Option<Arc<crate::color_space::SurfaceColor>>,
    pub(in crate::flutter_runtime) opaque: bool,
    pub(in crate::flutter_runtime) desktop_lut_generation: u64,
    pub(in crate::flutter_runtime) desktop_look_present: bool,
    pub(in crate::flutter_runtime) correction_enabled: bool,
    pub(in crate::flutter_runtime) hdr_generation: u64,
    pub(in crate::flutter_runtime) scene_encoding: crate::color_space::SceneEncoding,
}

impl DirectBypassBaseline {
    pub(crate) fn allows_dirty_texture(&self, texture_id: i64) -> bool {
        texture_id == self.texture_id || self.merged_texture_id == Some(texture_id)
    }

    pub(in crate::flutter_runtime) fn color_state_unchanged(&self) -> bool {
        crate::output_color::desktop_lut_generation() == self.desktop_lut_generation
            && crate::output_color::desktop_look_present() == self.desktop_look_present
            && crate::output_color::correction_enabled() == self.correction_enabled
            && crate::output_color::hdr_generation() == self.hdr_generation
            && crate::output_color::scene_encoding() == self.scene_encoding
    }

    #[cfg(test)]
    pub(crate) fn for_test(texture_id: i64, merged_texture_id: Option<i64>) -> Self {
        Self {
            texture_id,
            merged_texture_id,
            metadata_revision: 5,
            format: Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
            size: (1920, 1080),
            presentation: denial_flutter_engine::ExternalTexturePresentation::default(),
            layer: None,
            color: None,
            opaque: true,
            desktop_lut_generation: crate::output_color::desktop_lut_generation(),
            desktop_look_present: crate::output_color::desktop_look_present(),
            correction_enabled: crate::output_color::correction_enabled(),
            hdr_generation: crate::output_color::hdr_generation(),
            scene_encoding: crate::output_color::scene_encoding(),
        }
    }
}

/// A client DMA-BUF consumed directly from `ExternalTextureSlot` for a
/// zero-engine direct-scanout page flip.
pub(crate) struct DirectBypassCandidate {
    pub(crate) dmabuf: Dmabuf,
    pub(crate) guard: denial_stagecraft::client_buffer::ExternalBufferGuard,
    pub(crate) feedback: Option<crate::surface_feedback::SurfaceFeedback>,
}

/// Outcome of a zero-Flutter Stagecraft retained scene replay attempt.
pub(super) enum RetainedReplayResult {
    /// A new output frame was composed natively in Vulkan and is ready for KMS.
    Ready(ReadyOutputFrame),
    /// All tracked client buffers were unchanged and no KMS flip was required.
    Unchanged,
}

impl FlutterRuntime {
    pub(super) fn has_produced_frame(&self) -> bool {
        self.first_frame_received
    }

    pub(super) fn register_output_overlays(
        &self,
        output_id: OutputId,
        render_view_id: RenderViewId,
        overlays: &[&Dmabuf],
    ) -> bool {
        self.handler
            .register_output_overlays(output_id, render_view_id, overlays)
    }

    pub(super) fn register_output_underlay(
        &self,
        render_view_id: RenderViewId,
        underlay: &Dmabuf,
    ) -> bool {
        self.handler
            .register_output_underlay(render_view_id, underlay)
    }

    pub(super) fn screens_off(&self) -> bool {
        self.outputs_visible == Some(false)
    }

    pub(super) fn has_pending_vsync(&self) -> bool {
        self.handler.has_pending_vsync()
    }

    pub(super) fn is_texture_registered(&self, texture_id: i64) -> bool {
        self.registered_external_textures.contains(&texture_id)
    }

    fn texture_exclusive_to_output(&self, texture_id: i64, output: OutputId) -> bool {
        self.texture_output_membership
            .get(&texture_id)
            .is_some_and(|membership| membership.outputs() == [output])
    }

    /// Inspects pending per-output texture updates (after staging any
    /// sampled-queued textures) before `collect_flutter_output_damage` drains
    /// them into `FrameScheduler`.
    pub(super) fn for_each_output_update(
        &mut self,
        mut visit: impl FnMut(OutputId, &BTreeSet<i64>),
    ) {
        self.changed_texture_scratch.clear();
        self.handler
            .take_sampled_queued_textures(&mut self.changed_texture_scratch);
        if !self.changed_texture_scratch.is_empty() {
            self.stage_changed_textures();
        }
        for (output, textures) in &self.pending_output_updates {
            visit(*output, textures);
        }
    }

    /// Captures the zero-engine direct-scanout baseline for a newly published
    /// `Direct` frame when its source texture is uniquely owned by `output`.
    pub(super) fn capture_direct_bypass_baseline(
        &self,
        output: OutputId,
        direct: &denial_stagecraft::plane_candidates::Direct,
        metadata_revision: u64,
    ) -> Option<DirectBypassBaseline> {
        let baseline = self
            .handler
            .capture_direct_bypass_baseline(direct, metadata_revision)?;
        if !self
            .registered_external_textures
            .contains(&baseline.texture_id)
            || !self.texture_exclusive_to_output(baseline.texture_id, output)
        {
            return None;
        }
        if let Some(merged_id) = baseline.merged_texture_id
            && (!self.registered_external_textures.contains(&merged_id)
                || !self.texture_exclusive_to_output(merged_id, output))
        {
            return None;
        }
        Some(baseline)
    }

    /// Attempts to consume a fresh compatible DMA-BUF from `baseline`'s texture
    /// slot for a zero-engine direct-scanout flip on `output`. Returns `None`
    /// without mutating the slot if any safety invariant fails.
    pub(super) fn try_consume_direct_bypass(
        &self,
        output: OutputId,
        baseline: &DirectBypassBaseline,
        output_interval: Duration,
    ) -> Option<DirectBypassCandidate> {
        if self.output_rotation_animation_active()
            || self.handler.has_pending_vsync()
            || self
                .lock_frame_gate
                .render_token(self.authentication.locked_epoch())
                != 0
            || self.fingerprint_scene.render_epoch(output) != 0
            || !self.handler.output_target_available(output)
            || self.handler.has_ready_frame_for(output)
            || !self
                .registered_external_textures
                .contains(&baseline.texture_id)
            || !self.texture_exclusive_to_output(baseline.texture_id, output)
        {
            return None;
        }
        if let Some(merged_id) = baseline.merged_texture_id
            && (!self.registered_external_textures.contains(&merged_id)
                || !self.texture_exclusive_to_output(merged_id, output))
        {
            return None;
        }
        self.handler
            .try_consume_direct_bypass(baseline, output_interval)
    }

    /// Drops retained Stagecraft composed scenes so idle/asleep/reconfigured
    /// outputs immediately return slice storage to `SlicePool`.
    pub(super) fn invalidate_retained_scenes(&self) {
        self.handler.invalidate_retained_scenes(None);
    }

    /// Attempts to replay `output`'s retained Stagecraft composed scene
    /// directly in Vulkan when only client textures updated and the shell UI
    /// is clean. Returns `None` on any decline so the caller falls back to
    /// normal Flutter rendering on the same tick.
    pub(super) fn try_replay_retained_scene(
        &mut self,
        output: OutputId,
        request: OutputFrameRequest,
        dirty_textures: &[i64],
    ) -> Option<RetainedReplayResult> {
        if dirty_textures.is_empty()
            || !self.kms_frame_clock_enabled
            || self.output_rotation_animation_active()
            || self.handler.has_pending_vsync()
            || self
                .lock_frame_gate
                .render_token(self.authentication.locked_epoch())
                != 0
            || self.fingerprint_scene.render_epoch(output) != 0
            || !self.handler.output_target_available(output)
            || self.handler.has_ready_frame_for(output)
        {
            return None;
        }
        let view_id = self
            .render_outputs
            .iter()
            .find(|candidate| candidate.output_id == output)?
            .render_view_id
            .get();
        // Every dirty texture must belong exclusively to `output` (and must
        // not be a cursor scene texture) so advancing slots on this output
        // never steals an unsampled frame from another output.
        for &texture_id in dirty_textures {
            if texture_id == cursor_scene::TEXTURE
                || texture_id == cursor_scene::ARTWORK
                || self.cursor_texture_ids.contains(&texture_id)
                || !self.registered_external_textures.contains(&texture_id)
                || !self.texture_exclusive_to_output(texture_id, output)
            {
                return None;
            }
        }
        if !self
            .handler
            .can_replay_retained(output, view_id, dirty_textures)
        {
            return None;
        }
        // Advance dirty texture slots to their newest queued buffer (same as
        // `render_authorized_outputs`). If replay declines below, `current`
        // remains unsampled so the immediate Flutter fallback samples it.
        self.changed_texture_scratch.clear();
        self.handler.advance_external_texture_sources(
            dirty_textures,
            request.tick.nominal_interval,
            &mut self.changed_texture_scratch,
        );
        self.stage_changed_textures();
        self.handler
            .try_replay_retained(output, request, dirty_textures)
    }

    /// Audit-only diagnostic explaining why `try_replay_retained_scene` declined.
    pub(super) fn diagnose_retained_replay_decline(
        &self,
        output: OutputId,
        dirty_textures: &[i64],
    ) -> &'static str {
        if dirty_textures.is_empty() {
            return "empty_dirty";
        }
        if !self.kms_frame_clock_enabled {
            return "no_kms_clock";
        }
        if self.output_rotation_animation_active() {
            return "rotation";
        }
        if self.handler.has_pending_vsync() {
            return "pending_vsync";
        }
        if self
            .lock_frame_gate
            .render_token(self.authentication.locked_epoch())
            != 0
        {
            return "lock_gate";
        }
        if self.fingerprint_scene.render_epoch(output) != 0 {
            return "fp_epoch";
        }
        if !self.handler.output_target_available(output) {
            return "target_unavail";
        }
        if self.handler.has_ready_frame_for(output) {
            return "has_ready_frame";
        }
        let Some(view_id) = self
            .render_outputs
            .iter()
            .find(|candidate| candidate.output_id == output)
            .map(|candidate| candidate.render_view_id.get())
        else {
            return "no_view";
        };
        for &texture_id in dirty_textures {
            if texture_id == cursor_scene::TEXTURE
                || texture_id == cursor_scene::ARTWORK
                || self.cursor_texture_ids.contains(&texture_id)
            {
                return "cursor_tex";
            }
            if !self.registered_external_textures.contains(&texture_id) {
                return "unregistered_tex";
            }
            if !self.texture_exclusive_to_output(texture_id, output) {
                return "not_exclusive_tex";
            }
        }
        self.handler
            .diagnose_can_replay_retained(output, view_id, dirty_textures)
    }
}

impl Drop for FlutterRuntime {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown_engine() {
            error!(%error, "Flutter engine shutdown failed");
        }
    }
}

fn project_from_bundle(
    bundle: &Path,
    runtime: DartRuntimeMode,
) -> Result<EngineProject, Box<dyn Error>> {
    let engine_library = first_file(&[
        bundle.join("lib/libflutter_engine.so"),
        bundle.join("libflutter_engine.so"),
    ])
    .ok_or_else(|| format!("{} has no libflutter_engine.so", bundle.display()))?;
    let assets = bundle.join("data/flutter_assets");
    let icu_data = bundle.join("data/icudtl.dat");
    let aot_library = match runtime {
        DartRuntimeMode::Aot | DartRuntimeMode::AotProfile => Some(
            first_file(&[bundle.join("lib/libapp.so"), bundle.join("libapp.so")])
                .ok_or_else(|| format!("{} has no libapp.so", bundle.display()))?,
        ),
        DartRuntimeMode::Jit | DartRuntimeMode::JitRelease => {
            let kernel = assets.join("kernel_blob.bin");
            let kernel_list = assets.join("kernel_blob.list");
            if !kernel.is_file() && !kernel_list.is_file() {
                return Err(
                    format!("JIT Flutter kernel is missing at {}", kernel.display()).into(),
                );
            }
            None
        }
    };
    for (name, path) in [("Flutter assets", &assets), ("ICU data", &icu_data)] {
        if !path.exists() {
            return Err(format!("{name} is missing at {}", path.display()).into());
        }
    }
    Ok(EngineProject {
        engine_library,
        assets,
        icu_data,
        runtime,
        aot_library,
        // Flutter derives 48 bytes per physical viewport pixel, which gives a
        // 5120x1440 virtual desktop a 337.5 MiB cache. Keep the official
        // adaptive behavior below the cap while preventing large multi-output
        // scenes from retaining more than a conservative desktop-sized budget.
        resource_cache_max_bytes_threshold: FLUTTER_RESOURCE_CACHE_MAX_BYTES_THRESHOLD,
        float_color: false,
        persistent_cache_path: None,
    })
}

fn locale_from_environment(read: impl FnMut(&str) -> Option<String>) -> Option<EngineLocale> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(read)
        .find_map(|value| parse_posix_locale(&value))
}

fn parse_posix_locale(value: &str) -> Option<EngineLocale> {
    let value = value.trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("C")
        || value.eq_ignore_ascii_case("POSIX")
        || value.to_ascii_uppercase().starts_with("C.")
    {
        return None;
    }
    let base = value.split_once('@').map_or(value, |(base, _)| base);
    let base = base.split_once('.').map_or(base, |(base, _)| base);
    let mut parts = base.split(['_', '-']);
    let language = parts.next()?.to_ascii_lowercase();
    if !(2..=3).contains(&language.len())
        || !language.bytes().all(|byte| byte.is_ascii_alphabetic())
    {
        return None;
    }

    let mut script = None;
    let mut country = None;
    let mut variants = Vec::new();
    for part in parts.filter(|part| !part.is_empty()) {
        if script.is_none()
            && part.len() == 4
            && part.bytes().all(|byte| byte.is_ascii_alphabetic())
        {
            let mut characters = part.chars();
            script = characters.next().map(|first| {
                format!(
                    "{}{}",
                    first.to_ascii_uppercase(),
                    characters.as_str().to_ascii_lowercase()
                )
            });
        } else if country.is_none()
            && ((part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_alphabetic()))
                || (part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit())))
        {
            country = Some(part.to_ascii_uppercase());
        } else {
            variants.push(part.to_owned());
        }
    }

    if language == "zh" && script.is_none() {
        script = match country.as_deref() {
            Some("CN" | "SG") => Some("Hans".to_owned()),
            Some("TW" | "HK" | "MO") => Some("Hant".to_owned()),
            _ => None,
        };
    }
    let variant = (!variants.is_empty()).then(|| variants.join("_"));
    EngineLocale::new(
        &language,
        country.as_deref(),
        script.as_deref(),
        variant.as_deref(),
    )
    .ok()
}

fn first_file(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|path| path.is_file()).cloned()
}
