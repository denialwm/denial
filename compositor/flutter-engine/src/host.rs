use std::cell::RefCell;
use std::error::Error;
use std::ffi::{CStr, CString, c_void};
use std::fmt;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, ThreadId};

use crate::{EngineError, EngineLibrary, LoadError, RunningEngine, sys};

// These values are deliberately far above Denial's normal traffic. They are
// boundary guards, not protocol limits: a corrupt/pathological engine message
// must not turn one callback into an effectively unbounded allocation or
// `from_raw_parts` length.
const MAX_FLUTTER_DAMAGE_RECTS: usize = 4_096;
const MAX_PLATFORM_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_IN_FLIGHT_PLATFORM_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IN_FLIGHT_PLATFORM_MESSAGES: usize = 256;
const MAX_PLATFORM_CHANNEL_BYTES: usize = 1_024;
const MAX_GL_PROC_NAME_BYTES: usize = 1_024;
const MAX_FLUTTER_LOG_TAG_BYTES: usize = 1_024;
const MAX_FLUTTER_LOG_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScheduledTask {
    pub runner: usize,
    pub task: u64,
    pub target_time_nanos: u64,
}

impl ScheduledTask {
    fn as_flutter_task(self) -> sys::FlutterTask {
        sys::FlutterTask {
            runner: self.runner as sys::FlutterTaskRunner,
            task: self.task,
        }
    }
}

#[derive(Debug)]
pub struct PlatformMessage {
    pub channel: String,
    pub data: Vec<u8>,
    response_handle: usize,
    _budget: PlatformMessageBudgetPermit,
}

impl Drop for PlatformMessage {
    fn drop(&mut self) {
        self._budget
            .budget
            .release_storage(mem::take(&mut self.channel), mem::take(&mut self.data));
    }
}

#[derive(Debug)]
pub enum EngineEvent {
    PlatformTask(ScheduledTask),
    Vsync(isize),
    PlatformMessage(PlatformMessage),
    /// The framework's answer to a key event sent with
    /// [`EngineHost::send_key_event`]: whether a widget handled it. Replies
    /// come in the order the events were sent.
    KeyEventReply {
        handled: bool,
    },
}

#[derive(Clone, Copy)]
pub struct PresentFrame<'a> {
    pub framebuffer: u32,
    pub frame_damage: &'a [sys::FlutterRect],
    pub buffer_damage: &'a [sys::FlutterRect],
}

/// A render target requested by Flutter's external-view compositor.
///
/// The handler owns the OpenGL object and any value encoded in `user_data`.
/// Flutter borrows both until the matching collect callback. The embedder host
/// deliberately exposes only framebuffer backing stores: Denial composites
/// Wayland clients as Flutter external textures and never publishes platform
/// view layers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompositorBackingStore {
    pub framebuffer: u32,
    pub format: u32,
    pub user_data: usize,
}

/// The Vulkan device the engine renders on instead of OpenGL: the
/// embedder's own, shared with the engine (`OpenGlHandler::vulkan_renderer`).
pub struct VulkanRenderer {
    /// VK_API_VERSION the instance was created with.
    pub version: u32,
    /// VkInstance, VkPhysicalDevice, VkDevice, VkQueue.
    pub instance: *mut c_void,
    pub physical_device: *mut c_void,
    pub device: *mut c_void,
    pub queue_family_index: u32,
    pub queue: *mut c_void,
    /// Exactly what the instance and device were created with.
    pub instance_extensions: Vec<&'static CStr>,
    pub device_extensions: Vec<&'static CStr>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackingStoreRequest {
    pub view_id: i64,
    pub width: usize,
    pub height: usize,
}

#[derive(Clone, Copy)]
pub struct PresentView<'a> {
    pub view_id: i64,
    pub backing_store: CompositorBackingStore,
    pub offset_x: f64,
    pub offset_y: f64,
    pub width: f64,
    pub height: f64,
    pub paint_region: &'a [sys::FlutterRect],
    pub presentation_time_nanos: u64,
}

pub trait OpenGlHandler: Send + Sync + 'static {
    fn make_current(&self) -> bool;
    fn clear_current(&self) -> bool;
    fn make_resource_current(&self) -> bool;
    fn framebuffer(&self, width: u32, height: u32) -> u32;
    fn present(&self, frame: PresentFrame<'_>) -> bool;

    /// Supplies one framebuffer to FlutterCompositor. Returning `None`
    /// applies ordinary producer backpressure and causes the raster pass to be
    /// skipped without inventing a default framebuffer target.
    fn create_backing_store(
        &self,
        _request: BackingStoreRequest,
    ) -> Option<CompositorBackingStore> {
        None
    }

    /// Releases Flutter's borrow of a backing-store description. The handler
    /// may keep the underlying allocation in its own output pool.
    fn collect_backing_store(&self, _backing_store: CompositorBackingStore) -> bool {
        true
    }

    /// Publishes the single Flutter backing-store layer for one render view.
    /// Denial has no embedder platform views, so the host rejects mixed or
    /// multi-layer compositions before this method is called.
    fn present_view(&self, _view: PresentView<'_>) -> bool {
        false
    }
    fn populate_existing_damage(&self, framebuffer: isize, damage: &mut Vec<sys::FlutterRect>);
    fn resolve_proc(&self, name: &CStr) -> *mut c_void;

    /// Renders the engine with Impeller Vulkan on this device instead of
    /// OpenGL. Requires the scene composer: output frames reach the screen
    /// only through it. `make_current` then opens each raster pass, and
    /// `present` closes it with framebuffer 0; backing stores keep their
    /// framebuffer as identity and are never drawn into by the engine.
    fn vulkan_renderer(&self) -> Option<VulkanRenderer> {
        None
    }

    /// `vkGetInstanceProcAddr` for the engine on `vulkan_renderer`'s device.
    fn resolve_vulkan_proc(&self, _instance: *mut c_void, _name: &CStr) -> *mut c_void {
        ptr::null_mut()
    }
    fn event(&self, event: EngineEvent);

    /// Runs on Flutter's render thread after every raster task which was
    /// queued before the sentinel. Embedders use this to close transactions
    /// that legitimately produced no present callback.
    fn raster_idle(&self) {}

    /// Prevents new render/resource callbacks from acquiring the embedder's
    /// contexts while shutdown drains work which was already queued.
    fn begin_shutdown(&self) {}

    /// Runs synchronously on Flutter's render thread after all render tasks
    /// queued before shutdown. The default only releases the render context;
    /// embedders with explicit GL allocations may destroy them here first.
    fn shutdown_on_render_thread(&self) -> bool {
        self.clear_current()
    }

    /// Asks for Denial's scene composer: output frames the engine can describe
    /// are composed by the `scene_*` methods instead of the engine.
    fn scene_composer_enabled(&self) -> bool {
        false
    }

    /// Raster thread, after each draw of an output view: whether the scene
    /// itself changed there, rather than only external texture content.
    fn scene_changed(&self, _view_id: i64, _changed: bool) {}

    /// Raster thread, before an output view's frame: a ticket, or zero for
    /// engine composition.
    fn scene_begin(&self, _view_id: i64) -> u64 {
        0
    }

    /// Raster thread, raster context current: fresh storage for one slice.
    fn scene_acquire_writer(
        &self,
        _ticket: u64,
        _width: u32,
        _height: u32,
    ) -> Option<crate::scene::SliceWriter> {
        None
    }

    /// Raster thread: fresh storage for one slice the engine renders with
    /// Impeller Vulkan (`vulkan_renderer`).
    fn scene_acquire_writer_vk(
        &self,
        _ticket: u64,
        _width: u32,
        _height: u32,
    ) -> Option<crate::scene::SliceWriterVk> {
        None
    }

    /// Raster thread: the frame's scene; copy it before returning. `false`
    /// has the engine compose the frame.
    fn scene_stage(&self, _scene: crate::scene::SceneSource<'_>) -> bool {
        false
    }

    /// Any thread, maybe under a GL reactor lock: record the key only.
    fn scene_drop_engine_ref(&self, _key: crate::scene::SliceKey) {}

    /// Raster thread: a begun frame that will not be staged.
    fn scene_cancel(&self, _ticket: u64) {}

    /// Raster thread, raster context current: the engine is about to compose
    /// `view_id` itself from composer slice storage. False skips the frame.
    fn scene_prepare_gles_read(&self, _view_id: i64) -> bool {
        true
    }

    /// Raster thread, while the engine plans the damage of frame `ticket`:
    /// whether the composer holds the backdrop made from `token`, so the
    /// engine need not repaint what that backdrop reads.
    fn scene_pin_backdrop(&self, _ticket: u64, _token: i64) -> bool {
        false
    }

    /// Raster thread, Vulkan renderer: the image showing client texture
    /// `texture_id` for the engine's own composition of frame `ticket`, valid
    /// until `scene_return_textures_vk(ticket)`.
    fn scene_resolve_texture_vk(
        &self,
        _ticket: u64,
        _texture_id: i64,
    ) -> Option<crate::scene::TextureImageVk> {
        None
    }

    /// Raster thread, before the engine submits that composition: every
    /// resolved image readable by later submissions on the queue. False
    /// skips the frame.
    fn scene_lend_textures_vk(&self, _ticket: u64) -> bool {
        false
    }

    /// Raster thread, after the engine submitted that composition or gave it
    /// up: take the images back.
    fn scene_return_textures_vk(&self, _ticket: u64) {}

    /// Whether the composer lends client images, so the engine composes frames
    /// it cannot stage (Vulkan renderer).
    fn scene_lends_textures(&self) -> bool {
        false
    }

    /// Optional virtual canvas, read with a resolved texture generation.
    fn external_texture_presentation(
        &self,
        _texture_id: i64,
    ) -> Option<crate::ExternalTexturePresentation> {
        None
    }

    fn populate_external_texture(
        &self,
        _texture_id: i64,
        _width: usize,
        _height: usize,
        _texture: &mut sys::FlutterOpenGLTexture,
    ) -> bool {
        false
    }

    /// Runs immediately before Flutter resolves an external texture. Return
    /// `false` only when the following `populate_external_texture` call is
    /// guaranteed not to issue any GL calls or destroy GL/EGL objects.
    fn external_texture_callback_may_modify_gl(&self, _texture_id: i64) -> bool {
        true
    }

    fn surface_transformation(&self) -> sys::FlutterTransformation {
        sys::FlutterTransformation {
            scaleX: 1.0,
            skewX: 0.0,
            transX: 0.0,
            skewY: 0.0,
            scaleY: 1.0,
            transY: 0.0,
            pers0: 0.0,
            pers1: 0.0,
            pers2: 1.0,
        }
    }

    fn log(&self, tag: &str, message: &str) {
        if tag.is_empty() {
            eprintln!("flutter: {message}");
        } else {
            eprintln!("flutter[{tag}]: {message}");
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DartRuntimeMode {
    Aot,
    AotProfile,
    Jit,
    JitRelease,
}

impl DartRuntimeMode {
    pub fn runs_aot(self) -> bool {
        matches!(self, Self::Aot | Self::AotProfile)
    }

    pub fn exposes_vm_service(self) -> bool {
        matches!(self, Self::AotProfile | Self::Jit)
    }
}

#[derive(Clone, Debug)]
pub struct EngineProject {
    pub engine_library: PathBuf,
    pub assets: PathBuf,
    pub icu_data: PathBuf,
    pub runtime: DartRuntimeMode,
    pub aot_library: Option<PathBuf>,
    /// Upper bound for Flutter's viewport-derived Ganesh resource cache.
    /// Zero leaves the engine's calculated limit unchanged.
    pub resource_cache_max_bytes_threshold: usize,
    /// Denial engines only: Impeller's offscreen targets are half float, so
    /// HDR content brighter than SDR white survives layers and filters.
    pub float_color: bool,
    /// Directory where the engine persists caches such as Impeller's Vulkan
    /// pipeline cache (`flutter.impeller.vkcache`).
    pub persistent_cache_path: Option<PathBuf>,
}

#[derive(Debug)]
pub enum HostError {
    Load(LoadError),
    Engine(EngineError),
    PathContainsNul {
        field: &'static str,
        path: PathBuf,
    },
    RuntimeModeMismatch {
        project: DartRuntimeMode,
        engine_runs_aot: bool,
    },
    MissingAotLibrary,
}

impl fmt::Display for HostError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(formatter),
            Self::Engine(error) => error.fmt(formatter),
            Self::PathContainsNul { field, path } => {
                write!(
                    formatter,
                    "Flutter {field} path contains a NUL: {}",
                    path.display()
                )
            }
            Self::RuntimeModeMismatch {
                project,
                engine_runs_aot,
            } => write!(
                formatter,
                "Flutter project requests {project:?}, but the engine reports {}",
                if *engine_runs_aot { "AOT" } else { "JIT" }
            ),
            Self::MissingAotLibrary => {
                write!(formatter, "AOT Flutter project has no application library")
            }
        }
    }
}

impl Error for HostError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Engine(error) => Some(error),
            Self::PathContainsNul { .. }
            | Self::RuntimeModeMismatch { .. }
            | Self::MissingAotLibrary => None,
        }
    }
}

impl From<LoadError> for HostError {
    fn from(error: LoadError) -> Self {
        Self::Load(error)
    }
}

impl From<EngineError> for HostError {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}

struct CallbackState {
    handler: Arc<dyn OpenGlHandler>,
    platform_thread: ThreadId,
    platform_message_budget: Arc<PlatformMessageBudget>,
    engine_handle: AtomicUsize,
    post_render_thread_task: unsafe extern "C" fn(
        sys::FlutterEngine,
        sys::VoidCallback,
        *mut c_void,
    ) -> sys::FlutterEngineResult,
    send_platform_message_response: unsafe extern "C" fn(
        sys::FlutterEngine,
        *const sys::FlutterPlatformMessageResponseHandle,
        *const u8,
        usize,
    ) -> sys::FlutterEngineResult,
    raster_sentinel_pending: AtomicBool,
    render_shutdown: RenderShutdownBarrier,
    /// The engine renders with Vulkan: backing stores are Vulkan stores.
    vulkan: bool,
}

#[derive(Default)]
struct RenderShutdownBarrier {
    completed: Mutex<Option<bool>>,
    ready: Condvar,
}

#[derive(Debug, Default)]
struct PlatformMessageStoragePoolState {
    entries: Vec<(String, Vec<u8>)>,
    retained_bytes: usize,
}

impl PlatformMessageBudget {
    fn acquire_storage(&self) -> (String, Vec<u8>) {
        let mut state = self
            .storage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some((channel, payload)) = state.entries.pop() else {
            return (String::new(), Vec::new());
        };
        state.retained_bytes = state
            .retained_bytes
            .saturating_sub(channel.capacity().saturating_add(payload.capacity()));
        (channel, payload)
    }

    fn release_storage(&self, mut channel: String, mut payload: Vec<u8>) {
        channel.clear();
        payload.clear();
        let retained = channel.capacity().saturating_add(payload.capacity());
        let mut state = self
            .storage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(next_retained) = state.retained_bytes.checked_add(retained) else {
            return;
        };
        if state.entries.len() >= MAX_IN_FLIGHT_PLATFORM_MESSAGES
            || next_retained > MAX_IN_FLIGHT_PLATFORM_MESSAGE_BYTES
        {
            return;
        }
        state.entries.push((channel, payload));
        state.retained_bytes = next_retained;
    }
}

#[derive(Debug, Default)]
struct PlatformMessageBudget {
    messages: AtomicUsize,
    bytes: AtomicUsize,
    storage: Mutex<PlatformMessageStoragePoolState>,
}

impl PlatformMessageBudget {
    fn try_acquire(self: &Arc<Self>, bytes: usize) -> Option<PlatformMessageBudgetPermit> {
        if bytes > MAX_IN_FLIGHT_PLATFORM_MESSAGE_BYTES {
            return None;
        }
        self.messages
            // These atomics enforce quotas only. The message owns its storage
            // through Arc and crosses threads through the embedder handler.
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |messages| {
                (messages < MAX_IN_FLIGHT_PLATFORM_MESSAGES).then_some(messages + 1)
            })
            .ok()?;
        if self
            .bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |in_flight| {
                in_flight
                    .checked_add(bytes)
                    .filter(|total| *total <= MAX_IN_FLIGHT_PLATFORM_MESSAGE_BYTES)
            })
            .is_err()
        {
            self.messages.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(PlatformMessageBudgetPermit {
            budget: Arc::clone(self),
            bytes,
        })
    }
}

#[derive(Debug)]
struct PlatformMessageBudgetPermit {
    budget: Arc<PlatformMessageBudget>,
    bytes: usize,
}

impl Drop for PlatformMessageBudgetPermit {
    fn drop(&mut self) {
        self.budget.bytes.fetch_sub(self.bytes, Ordering::Relaxed);
        self.budget.messages.fetch_sub(1, Ordering::Relaxed);
    }
}

thread_local! {
    static EXISTING_DAMAGE: RefCell<Vec<sys::FlutterRect>> = const { RefCell::new(Vec::new()) };
}

fn engine_command_line(project: &EngineProject) -> Vec<CString> {
    let mut arguments = vec![CString::new("deniald").expect("static argv has no NUL")];
    // Denial engines are Slimpeller builds. The handoff switch makes a frame
    // without a target a skipped frame instead of a failed one.
    for argument in [
        "--enable-impeller=true",
        "--denial-gl-fbo-zero-is-no-target",
    ] {
        arguments.push(CString::new(argument).expect("static argv has no NUL"));
    }
    if project.float_color {
        arguments.push(CString::new("--denial-float-color").expect("static argv has no NUL"));
    }
    if project.resource_cache_max_bytes_threshold != 0 {
        arguments.push(
            CString::new(format!(
                "--resource-cache-max-bytes-threshold={}",
                project.resource_cache_max_bytes_threshold
            ))
            .expect("numeric Flutter cache threshold has no NUL"),
        );
    }
    match project.runtime {
        DartRuntimeMode::Jit => {
            arguments.push(CString::new("--enable-checked-mode").expect("static argv has no NUL"));
        }
        DartRuntimeMode::JitRelease => {
            arguments.push(CString::new("--disable-dart-asserts").expect("static argv has no NUL"));
        }
        DartRuntimeMode::Aot | DartRuntimeMode::AotProfile => {}
    }
    if project.runtime.exposes_vm_service() {
        for argument in [
            "--enable-dart-profiling",
            "--vm-service-host=127.0.0.1",
            "--vm-service-port=0",
            "--disable-vm-service-publication",
        ] {
            arguments.push(CString::new(argument).expect("static argv has no NUL"));
        }
    }
    arguments
}

struct EngineHostState {
    engine: Option<RunningEngine>,
    _library: Arc<EngineLibrary>,
    _callback_state: Box<CallbackState>,
    _renderer: Box<sys::FlutterRendererConfig>,
    _platform_runner: Box<sys::FlutterTaskRunnerDescription>,
    _custom_runners: Box<sys::FlutterCustomTaskRunners>,
    _compositor: Box<sys::FlutterCompositor>,
    _project_args: Box<sys::FlutterProjectArgs>,
    _assets: CString,
    _icu_data: CString,
    _persistent_cache_path: Option<CString>,
    _argv: Vec<CString>,
    _argv_pointers: Vec<*const std::ffi::c_char>,
    _dart_argv: Vec<CString>,
    _dart_argv_pointers: Vec<*const std::ffi::c_char>,
    _vulkan_extensions: [Vec<*const std::ffi::c_char>; 2],
}

pub struct EngineHost {
    /// Everything reachable through pointers retained by Flutter lives in one
    /// allocation. A failed FlutterEngineShutdown does not prove that the
    /// engine stopped using any of it, so the whole allocation is leaked as a
    /// unit on that error path.
    state: Option<Box<EngineHostState>>,
}

impl EngineHost {
    /// Starts a standalone application with arguments passed to Dart's main().
    pub fn start_with_dart_arguments(
        project: &EngineProject,
        handler: Arc<dyn OpenGlHandler>,
        arguments: &[CString],
    ) -> Result<Self, HostError> {
        let library = Arc::new(EngineLibrary::load(&project.engine_library)?);
        Self::start_with_options(project, handler, library, None, arguments)
    }

    pub fn start(
        project: &EngineProject,
        handler: Arc<dyn OpenGlHandler>,
    ) -> Result<Self, HostError> {
        let library = Arc::new(EngineLibrary::load(&project.engine_library)?);
        Self::start_with_library(project, handler, library)
    }

    /// Starts an engine using a library whose lifetime is owned by the caller
    /// as well as the host. Keeping this `Arc` across sequential engine
    /// instances avoids unloading Flutter while its process-global workers are
    /// winding down during an embedder restart.
    pub fn start_with_library(
        project: &EngineProject,
        handler: Arc<dyn OpenGlHandler>,
        library: Arc<EngineLibrary>,
    ) -> Result<Self, HostError> {
        Self::start_with_library_and_priority_setter(project, handler, library, None)
    }

    /// Starts an engine with an embedder-owned callback that Flutter invokes
    /// on each engine-managed thread after assigning its latency role.
    pub fn start_with_library_and_priority_setter(
        project: &EngineProject,
        handler: Arc<dyn OpenGlHandler>,
        library: Arc<EngineLibrary>,
        thread_priority_setter: Option<unsafe extern "C" fn(sys::FlutterThreadPriority)>,
    ) -> Result<Self, HostError> {
        Self::start_with_options(project, handler, library, thread_priority_setter, &[])
    }

    fn start_with_options(
        project: &EngineProject,
        handler: Arc<dyn OpenGlHandler>,
        library: Arc<EngineLibrary>,
        thread_priority_setter: Option<unsafe extern "C" fn(sys::FlutterThreadPriority)>,
        dart_arguments: &[CString],
    ) -> Result<Self, HostError> {
        let engine_runs_aot = library.runs_aot_compiled_dart_code();
        if engine_runs_aot != project.runtime.runs_aot() {
            return Err(HostError::RuntimeModeMismatch {
                project: project.runtime,
                engine_runs_aot,
            });
        }
        let aot_data = match project.runtime {
            DartRuntimeMode::Aot | DartRuntimeMode::AotProfile => Some(
                library.create_aot_data(
                    project
                        .aot_library
                        .as_deref()
                        .ok_or(HostError::MissingAotLibrary)?,
                )?,
            ),
            DartRuntimeMode::Jit | DartRuntimeMode::JitRelease => None,
        };
        let assets = path_cstring("assets", &project.assets)?;
        let icu_data = path_cstring("ICU", &project.icu_data)?;
        let persistent_cache_path = project
            .persistent_cache_path
            .as_deref()
            .map(|path| path_cstring("persistent cache", path))
            .transpose()?;
        let argv = engine_command_line(project);
        let argv_pointers = argv
            .iter()
            .map(|argument| argument.as_ptr())
            .collect::<Vec<_>>();
        let dart_argv = dart_arguments.to_vec();
        let dart_argv_pointers = dart_argv.iter().map(|arg| arg.as_ptr()).collect::<Vec<_>>();

        let vulkan_renderer = handler
            .vulkan_renderer()
            .filter(|_| handler.scene_composer_enabled());
        let mut callback_state = Box::new(CallbackState {
            vulkan: vulkan_renderer.is_some(),
            handler,
            platform_thread: thread::current().id(),
            platform_message_budget: Arc::new(PlatformMessageBudget::default()),
            engine_handle: AtomicUsize::new(0),
            post_render_thread_task: library
                .proc_table()
                .PostRenderThreadTask
                .expect("validated Flutter proc table"),
            send_platform_message_response: library
                .proc_table()
                .SendPlatformMessageResponse
                .expect("validated Flutter proc table"),
            raster_sentinel_pending: AtomicBool::new(false),
            render_shutdown: RenderShutdownBarrier::default(),
        });
        let state = (&mut *callback_state as *mut CallbackState).cast::<c_void>();

        let open_gl = sys::FlutterOpenGLRendererConfig {
            struct_size: mem::size_of::<sys::FlutterOpenGLRendererConfig>(),
            make_current: Some(make_current),
            clear_current: Some(clear_current),
            present: None,
            fbo_callback: None,
            make_resource_current: Some(make_resource_current),
            fbo_reset_after_present: true,
            surface_transformation: Some(surface_transformation),
            gl_proc_resolver: Some(resolve_proc),
            gl_external_texture_frame_callback: Some(populate_external_texture),
            fbo_with_frame_info_callback: Some(framebuffer),
            present_with_info: Some(present),
            populate_existing_damage: Some(populate_existing_damage),
        };
        let mut vulkan_extensions: [Vec<*const std::ffi::c_char>; 2] = Default::default();
        let renderer = Box::new(match &vulkan_renderer {
            None => sys::FlutterRendererConfig {
                type_: sys::FlutterRendererType_kOpenGL,
                __bindgen_anon_1: sys::FlutterRendererConfig__bindgen_ty_1 { open_gl },
            },
            Some(device) => {
                vulkan_extensions = [
                    device
                        .instance_extensions
                        .iter()
                        .map(|name| name.as_ptr())
                        .collect(),
                    device
                        .device_extensions
                        .iter()
                        .map(|name| name.as_ptr())
                        .collect(),
                ];
                let vulkan = sys::FlutterVulkanRendererConfig {
                    struct_size: mem::size_of::<sys::FlutterVulkanRendererConfig>(),
                    version: device.version,
                    instance: device.instance,
                    physical_device: device.physical_device,
                    device: device.device,
                    queue_family_index: device.queue_family_index,
                    queue: device.queue,
                    enabled_instance_extension_count: vulkan_extensions[0].len(),
                    enabled_instance_extensions: vulkan_extensions[0].as_mut_ptr(),
                    enabled_device_extension_count: vulkan_extensions[1].len(),
                    enabled_device_extensions: vulkan_extensions[1].as_mut_ptr(),
                    get_instance_proc_address_callback: Some(resolve_vulkan_proc),
                    get_next_image_callback: Some(vulkan_next_image),
                    present_image_callback: Some(vulkan_present_image),
                    external_texture_frame_callback: None,
                    denial_begin_frame_callback: Some(make_current),
                    denial_present_callback: Some(present),
                    denial_populate_existing_damage: Some(populate_existing_damage),
                };
                sys::FlutterRendererConfig {
                    type_: sys::FlutterRendererType_kVulkan,
                    __bindgen_anon_1: sys::FlutterRendererConfig__bindgen_ty_1 { vulkan },
                }
            }
        });
        let platform_runner = Box::new(sys::FlutterTaskRunnerDescription {
            struct_size: mem::size_of::<sys::FlutterTaskRunnerDescription>(),
            user_data: state,
            runs_task_on_current_thread_callback: Some(runs_task_on_current_thread),
            post_task_callback: Some(post_task),
            identifier: state as usize,
            destruction_callback: None,
        });
        let custom_runners = Box::new(sys::FlutterCustomTaskRunners {
            struct_size: mem::size_of::<sys::FlutterCustomTaskRunners>(),
            platform_task_runner: &*platform_runner,
            render_task_runner: ptr::null(),
            thread_priority_setter,
            ui_task_runner: ptr::null(),
        });
        let compositor = Box::new(sys::FlutterCompositor {
            struct_size: mem::size_of::<sys::FlutterCompositor>(),
            user_data: state,
            create_backing_store_callback: Some(create_backing_store),
            collect_backing_store_callback: Some(collect_backing_store),
            present_layers_callback: None,
            // Denial owns rotating scanout pools and chooses a free target for
            // every raster pass. Engine-side caching would pin one FBO to a
            // render view and bypass that ownership decision on later frames.
            avoid_backing_store_cache: true,
            present_view_callback: Some(present_view),
        });
        let project_args = Box::new(sys::FlutterProjectArgs {
            struct_size: mem::size_of::<sys::FlutterProjectArgs>(),
            assets_path: assets.as_ptr(),
            icu_data_path: icu_data.as_ptr(),
            persistent_cache_path: persistent_cache_path
                .as_deref()
                .map_or(ptr::null(), CStr::as_ptr),
            is_persistent_cache_read_only: false,
            // AOT data is owned by this host and collected after shutdown.
            // A full Dart VM shutdown is also required before Denial swaps an
            // AOT engine library for a JIT one (or vice versa); process-global
            // VM workers must not outlive either library or AOT mapping.
            shutdown_dart_vm_when_done: true,
            command_line_argc: i32::try_from(argv_pointers.len())
                .expect("Flutter argv count fits i32"),
            command_line_argv: argv_pointers.as_ptr(),
            dart_entrypoint_argc: i32::try_from(dart_argv_pointers.len())
                .expect("Dart argument count fits i32"),
            dart_entrypoint_argv: dart_argv_pointers.as_ptr(),
            platform_message_callback: Some(platform_message),
            vsync_callback: Some(request_vsync),
            custom_task_runners: &*custom_runners,
            log_message_callback: Some(log_message),
            compositor: &*compositor,
            ..sys::FlutterProjectArgs::default()
        });

        // SAFETY: every callback pointer references `callback_state`, whose
        // allocation is retained by the returned host until after shutdown.
        let engine = unsafe { library.run(&renderer, &project_args, state, aot_data)? };
        // SAFETY: `state` is retained by EngineHost until after Flutter shuts
        // down, and the trampoline contains panics before returning to C++.
        unsafe {
            engine.set_texture_presentation_callback(Some(external_texture_presentation), state)?;
            engine.set_external_texture_gl_state_callback(
                Some(external_texture_callback_may_modify_gl),
                state,
            )?;
        }
        if callback_state.handler.scene_composer_enabled() {
            let composer = crate::scene::RawComposer {
                struct_size: mem::size_of::<crate::scene::RawComposer>(),
                user_data: state,
                begin: scene_begin,
                acquire_writer: scene_acquire_writer,
                stage: scene_stage,
                drop_engine_ref: scene_drop_engine_ref,
                cancel: scene_cancel,
                prepare_gles_read: scene_prepare_gles_read,
                pin_backdrop: scene_pin_backdrop,
                acquire_writer_vk: scene_acquire_writer_vk,
                resolve_texture_vk: None,
                lend_textures_vk: None,
                return_textures_vk: None,
            };
            let composer = if callback_state.handler.scene_lends_textures() {
                crate::scene::RawComposer {
                    resolve_texture_vk: Some(scene_resolve_texture_vk),
                    lend_textures_vk: Some(scene_lend_textures_vk),
                    return_textures_vk: Some(scene_return_textures_vk),
                    ..composer
                }
            } else {
                composer
            };
            // SAFETY: `state` outlives the engine (see above) and every
            // trampoline contains panics.
            if !unsafe { engine.set_scene_composer(&composer)? } {
                callback_state.handler.log(
                    "denial",
                    "engine has no scene composer; engine composition stays",
                );
            }
        }
        // SAFETY: `state` outlives the engine (see above) and the trampoline
        // contains panics.
        if !unsafe { engine.set_scene_change_callback(scene_changed, state)? } {
            callback_state.handler.log(
                "denial",
                "engine reports no per-output scene changes; the fastest output clocks the shell",
            );
        }
        publish_engine_handle(&callback_state, engine.raw_handle() as usize, state);
        Ok(Self {
            state: Some(Box::new(EngineHostState {
                engine: Some(engine),
                _library: library,
                _callback_state: callback_state,
                _renderer: renderer,
                _platform_runner: platform_runner,
                _custom_runners: custom_runners,
                _compositor: compositor,
                _project_args: project_args,
                _assets: assets,
                _icu_data: icu_data,
                _persistent_cache_path: persistent_cache_path,
                _argv: argv,
                _argv_pointers: argv_pointers,
                _dart_argv: dart_argv,
                _dart_argv_pointers: dart_argv_pointers,
                _vulkan_extensions: vulkan_extensions,
            })),
        })
    }

    pub fn engine(&self) -> &RunningEngine {
        self.state
            .as_deref()
            .and_then(|state| state.engine.as_ref())
            .expect("Flutter engine is shut down")
    }

    pub fn run_scheduled_task(&self, task: ScheduledTask) -> Result<(), EngineError> {
        self.engine().run_task(&task.as_flutter_task())
    }

    /// Sends a raw key event on `channel` (`flutter/keyevent`); the
    /// framework's answer arrives as [`EngineEvent::KeyEventReply`].
    pub fn send_key_event(&self, channel: &CStr, data: &[u8]) -> Result<(), EngineError> {
        let state = self.state.as_deref().expect("Flutter engine is shut down");
        let callback_state = (&*state._callback_state as *const CallbackState)
            .cast_mut()
            .cast::<c_void>();
        // SAFETY: the callback state lives until the engine is shut down, as
        // for every other trampoline.
        unsafe {
            self.engine().send_platform_message_with_reply(
                channel,
                data,
                key_event_reply,
                callback_state,
            )
        }
    }

    pub fn respond(&self, message: &mut PlatformMessage, data: &[u8]) -> Result<(), EngineError> {
        // Flutter response handles are one-shot opaque capabilities. Taking
        // the handle before entering C prevents accidental retries/double use
        // through the safe Rust API, including when Flutter returns an error.
        let response_handle = mem::take(&mut message.response_handle);
        self.engine()
            .send_platform_message_response(response_handle, data)
    }

    pub fn shutdown(mut self) -> Result<(), EngineError> {
        self.shutdown_state()
    }

    fn shutdown_state(&mut self) -> Result<(), EngineError> {
        let Some(mut state) = self.state.take() else {
            return Ok(());
        };
        let result = if let Some(engine) = state.engine.as_mut() {
            state._callback_state.handler.begin_shutdown();
            let render_shutdown = release_render_thread_resources_before_shutdown(
                &state._callback_state,
                engine.raw_handle(),
            );
            let engine_shutdown = engine.shutdown_in_place();
            engine_shutdown.and(render_shutdown)
        } else {
            Ok(())
        };
        if result.is_ok() {
            state
                ._callback_state
                .engine_handle
                .store(0, Ordering::Release);
        }
        release_or_leak(state, result)
    }
}

fn release_render_thread_resources_before_shutdown(
    state: &CallbackState,
    engine: sys::FlutterEngine,
) -> Result<(), EngineError> {
    {
        let mut completed = state
            .render_shutdown
            .completed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *completed = None;
    }
    let data = (state as *const CallbackState).cast_mut().cast::<c_void>();
    // SAFETY: the engine is live and retains `state`; this function waits for
    // the posted callback before allowing either lifetime to end.
    let result = unsafe {
        (state.post_render_thread_task)(engine, Some(release_render_thread_resources), data)
    };
    if result != sys::FlutterEngineResult_kSuccess {
        return Err(EngineError::Call {
            operation: "PostRenderThreadShutdownTask",
            result,
        });
    }
    let mut completed = state
        .render_shutdown
        .completed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while completed.is_none() {
        completed = state
            .render_shutdown
            .ready
            .wait(completed)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    if *completed == Some(true) {
        Ok(())
    } else {
        Err(EngineError::RenderThreadShutdown)
    }
}

impl Drop for EngineHost {
    fn drop(&mut self) {
        // `shutdown_state` removes ownership before calling Flutter. On
        // failure it leaks that ownership, so returning from Drop cannot issue
        // a second shutdown or free memory still reachable by engine workers.
        let _ = self.shutdown_state();
    }
}

fn release_or_leak<T, E>(owner: T, result: Result<(), E>) -> Result<(), E> {
    if result.is_err() {
        // FlutterEngineShutdown returning an error gives us no lifetime
        // guarantee whatsoever. Leaking is bounded by process lifetime and is
        // the only sound option: the compositor aborts its runtime loop after
        // propagating this error, and the OS reclaims the allocation.
        mem::forget(owner);
    }
    result
}

fn path_cstring(field: &'static str, path: &Path) -> Result<CString, HostError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes()).map_err(|_| HostError::PathContainsNul {
            field,
            path: path.to_owned(),
        })
    }
}

fn dispatch<R>(data: *mut c_void, fallback: R, callback: impl FnOnce(&CallbackState) -> R) -> R {
    if data.is_null() {
        return fallback;
    }
    catch_ffi_unwind(fallback, || {
        // SAFETY: every trampoline receives the stable CallbackState pointer
        // installed by EngineHost and EngineHost shuts the engine down before
        // dropping that allocation.
        let state = unsafe { &*data.cast::<CallbackState>() };
        callback(state)
    })
}

fn catch_ffi_unwind<R>(fallback: R, callback: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(callback)) {
        Ok(value) => value,
        Err(payload) => {
            // Dropping an arbitrary `panic_any` payload may itself panic. It
            // therefore cannot happen after the unwind was caught at an FFI
            // boundary. This leaks only the exceptional panic payload.
            mem::forget(payload);
            fallback
        }
    }
}

unsafe extern "C" fn make_current(data: *mut c_void) -> bool {
    dispatch(data, false, |state| {
        let current = state.handler.make_current();
        if current {
            queue_raster_sentinel(state, data);
        }
        current
    })
}

unsafe extern "C" fn clear_current(data: *mut c_void) -> bool {
    dispatch(data, false, |state| state.handler.clear_current())
}

unsafe extern "C" fn make_resource_current(data: *mut c_void) -> bool {
    dispatch(data, false, |state| state.handler.make_resource_current())
}

unsafe extern "C" fn framebuffer(data: *mut c_void, info: *const sys::FlutterFrameInfo) -> u32 {
    if info.is_null() {
        return 0;
    }
    dispatch(data, 0, |state| {
        // SAFETY: Flutter owns a readable frame-info struct for this call.
        let info = unsafe { &*info };
        if info.struct_size < mem::size_of::<sys::FlutterFrameInfo>() {
            return 0;
        }
        state.handler.framebuffer(info.size.width, info.size.height)
    })
}

unsafe extern "C" fn present(data: *mut c_void, info: *const sys::FlutterPresentInfo) -> bool {
    if info.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        // SAFETY: Flutter owns a readable present-info struct and damage
        // arrays for the duration of this callback.
        let info = unsafe { &*info };
        if info.struct_size < mem::size_of::<sys::FlutterPresentInfo>() {
            return false;
        }
        // SAFETY: `info` was validated above and Flutter keeps the referenced
        // damage array readable for the duration of present().
        let Some(frame_damage) = (unsafe { damage_slice(&info.frame_damage) }) else {
            return false;
        };
        // SAFETY: same callback-lifetime guarantee as `frame_damage`; the
        // helper additionally validates pointer, alignment and element count.
        let Some(buffer_damage) = (unsafe { damage_slice(&info.buffer_damage) }) else {
            return false;
        };
        state.handler.present(PresentFrame {
            framebuffer: info.fbo_id,
            frame_damage,
            buffer_damage,
        })
    })
}

unsafe extern "C" fn backing_store_released(_user_data: *mut c_void) {}

/// What every Vulkan output store describes: no image (the engine never
/// draws into one), R8G8B8A8_UNORM.
static DESCRIBED_VULKAN_IMAGE: sys::FlutterVulkanImage = sys::FlutterVulkanImage {
    struct_size: mem::size_of::<sys::FlutterVulkanImage>(),
    image: 0,
    format: 37,
};

unsafe extern "C" fn resolve_vulkan_proc(
    data: *mut c_void,
    instance: sys::FlutterVulkanInstanceHandle,
    name: *const std::ffi::c_char,
) -> *mut c_void {
    if name.is_null() {
        return ptr::null_mut();
    }
    dispatch(data, ptr::null_mut(), |state| {
        // SAFETY: the engine passes a NUL-terminated procedure name.
        let name = unsafe { CStr::from_ptr(name) };
        state.handler.resolve_vulkan_proc(instance, name)
    })
}

/// The implicit view's swapchain image. Denial has no implicit view under
/// Vulkan, so the engine never asks; a call is logged and gets no image.
unsafe extern "C" fn vulkan_next_image(
    data: *mut c_void,
    _info: *const sys::FlutterFrameInfo,
) -> sys::FlutterVulkanImage {
    dispatch(data, (), |state| {
        state
            .handler
            .log("denial", "engine asked for an implicit-view Vulkan image");
    });
    sys::FlutterVulkanImage {
        struct_size: mem::size_of::<sys::FlutterVulkanImage>(),
        image: 0,
        format: 37,
    }
}

unsafe extern "C" fn vulkan_present_image(
    data: *mut c_void,
    _image: *const sys::FlutterVulkanImage,
) -> bool {
    dispatch(data, false, |state| {
        state
            .handler
            .log("denial", "engine presented an implicit-view Vulkan image");
        false
    })
}

unsafe extern "C" fn create_backing_store(
    config: *const sys::FlutterBackingStoreConfig,
    backing_store_out: *mut sys::FlutterBackingStore,
    data: *mut c_void,
) -> bool {
    if config.is_null() || backing_store_out.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        // SAFETY: Flutter keeps both full-size structures readable/writable
        // for this synchronous compositor callback.
        let config = unsafe { &*config };
        if config.struct_size < mem::size_of::<sys::FlutterBackingStoreConfig>() {
            return false;
        }
        let Some(width) = compositor_dimension(config.size.width) else {
            return false;
        };
        let Some(height) = compositor_dimension(config.size.height) else {
            return false;
        };
        let request = BackingStoreRequest {
            view_id: config.view_id,
            width,
            height,
        };
        let Some(store) = state.handler.create_backing_store(request) else {
            return false;
        };
        if store.framebuffer == 0 {
            return false;
        }
        if state.vulkan {
            // The engine never draws into an output store under Vulkan (the
            // scene composer does): the store carries the framebuffer as
            // its identity and describes no image.
            let vulkan = sys::FlutterVulkanBackingStore {
                struct_size: mem::size_of::<sys::FlutterVulkanBackingStore>(),
                image: &DESCRIBED_VULKAN_IMAGE,
                user_data: store.framebuffer as usize as *mut c_void,
                destruction_callback: Some(backing_store_released),
            };
            // SAFETY: as for the OpenGL store below.
            unsafe {
                *backing_store_out = sys::FlutterBackingStore {
                    struct_size: mem::size_of::<sys::FlutterBackingStore>(),
                    user_data: store.user_data as *mut c_void,
                    type_: sys::FlutterBackingStoreType_kFlutterBackingStoreTypeVulkan,
                    did_update: true,
                    __bindgen_anon_1: sys::FlutterBackingStore__bindgen_ty_1 { vulkan },
                };
            }
            return true;
        }
        let framebuffer = sys::FlutterOpenGLFramebuffer {
            target: store.format,
            name: store.framebuffer,
            user_data: store.user_data as *mut c_void,
            // Both Skia and Impeller require a callable release hook. Native
            // allocation ownership stays with Denial and is returned through
            // collect_backing_store instead of this render-target borrow.
            destruction_callback: Some(backing_store_released),
        };
        let open_gl = sys::FlutterOpenGLBackingStore {
            type_: sys::FlutterOpenGLTargetType_kFlutterOpenGLTargetTypeFramebuffer,
            __bindgen_anon_1: sys::FlutterOpenGLBackingStore__bindgen_ty_1 { framebuffer },
        };
        // SAFETY: Flutter supplied this exclusive out-parameter and consumes
        // the complete value only after the callback returns true.
        unsafe {
            *backing_store_out = sys::FlutterBackingStore {
                struct_size: mem::size_of::<sys::FlutterBackingStore>(),
                user_data: store.user_data as *mut c_void,
                type_: sys::FlutterBackingStoreType_kFlutterBackingStoreTypeOpenGL,
                did_update: true,
                __bindgen_anon_1: sys::FlutterBackingStore__bindgen_ty_1 { open_gl },
            };
        }
        true
    })
}

fn compositor_dimension(value: f64) -> Option<usize> {
    if !value.is_finite() || value <= 0.0 || value.fract() != 0.0 || value > usize::MAX as f64 {
        return None;
    }
    Some(value as usize)
}

unsafe extern "C" fn collect_backing_store(
    backing_store: *const sys::FlutterBackingStore,
    data: *mut c_void,
) -> bool {
    // SAFETY: Flutter owns the backing-store structure for the duration of
    // this callback; the decoder validates its pointer, size, and union tags.
    let Some(store) = (unsafe { decode_backing_store(backing_store) }) else {
        return false;
    };
    dispatch(data, false, |state| {
        state.handler.collect_backing_store(store)
    })
}

unsafe extern "C" fn present_view(info: *const sys::FlutterPresentViewInfo) -> bool {
    if info.is_null() {
        return false;
    }
    // SAFETY: Flutter owns the info and layer-pointer array for this callback.
    let info = unsafe { &*info };
    if info.struct_size < mem::size_of::<sys::FlutterPresentViewInfo>()
        || info.layers_count != 1
        || info.layers.is_null()
        || !(info.layers as usize).is_multiple_of(mem::align_of::<*const sys::FlutterLayer>())
    {
        return false;
    }
    // SAFETY: the validated one-element pointer array is readable for the
    // callback, and Flutter guarantees that every published layer is non-null.
    let layer = unsafe { *info.layers };
    if layer.is_null() {
        return false;
    }
    // SAFETY: `layer` is owned by Flutter for this synchronous callback.
    let layer = unsafe { &*layer };
    if layer.struct_size < mem::size_of::<sys::FlutterLayer>()
        || layer.type_ != sys::FlutterLayerContentType_kFlutterLayerContentTypeBackingStore
        || layer.backing_store_present_info.is_null()
    {
        return false;
    }
    // SAFETY: the active union member follows from the validated layer type.
    let backing_store = unsafe { layer.__bindgen_anon_1.backing_store };
    // SAFETY: Flutter owns the referenced store for this callback; the
    // decoder validates its pointer, size, and union tags before reading it.
    let Some(backing_store) = (unsafe { decode_backing_store(backing_store) }) else {
        return false;
    };
    // SAFETY: Flutter owns this present-info structure and its region for the
    // duration of the callback.
    let present_info = unsafe { &*layer.backing_store_present_info };
    if present_info.struct_size < mem::size_of::<sys::FlutterBackingStorePresentInfo>() {
        return false;
    }
    // SAFETY: the validated present-info structure owns the region and its
    // rectangle array for the duration of this synchronous callback.
    let Some(paint_region) = (unsafe { region_slice(present_info.paint_region) }) else {
        return false;
    };
    dispatch(info.user_data, false, |state| {
        state.handler.present_view(PresentView {
            view_id: info.view_id,
            backing_store,
            offset_x: layer.offset.x,
            offset_y: layer.offset.y,
            width: layer.size.width,
            height: layer.size.height,
            paint_region,
            presentation_time_nanos: layer.presentation_time,
        })
    })
}

unsafe fn decode_backing_store(
    backing_store: *const sys::FlutterBackingStore,
) -> Option<CompositorBackingStore> {
    if backing_store.is_null() {
        return None;
    }
    // SAFETY: the caller establishes callback-scoped readability.
    let backing_store = unsafe { &*backing_store };
    if backing_store.struct_size < mem::size_of::<sys::FlutterBackingStore>() {
        return None;
    }
    if backing_store.type_ == sys::FlutterBackingStoreType_kFlutterBackingStoreTypeVulkan {
        // SAFETY: the active union member follows from the validated type.
        let vulkan = unsafe { backing_store.__bindgen_anon_1.vulkan };
        let framebuffer = u32::try_from(vulkan.user_data as usize).ok()?;
        return (framebuffer != 0).then_some(CompositorBackingStore {
            framebuffer,
            format: 0,
            user_data: backing_store.user_data as usize,
        });
    }
    if backing_store.type_ != sys::FlutterBackingStoreType_kFlutterBackingStoreTypeOpenGL {
        return None;
    }
    // SAFETY: the active union member follows from the validated store type.
    let open_gl = unsafe { backing_store.__bindgen_anon_1.open_gl };
    if open_gl.type_ != sys::FlutterOpenGLTargetType_kFlutterOpenGLTargetTypeFramebuffer {
        return None;
    }
    // SAFETY: the active union member follows from the validated GL target.
    let framebuffer = unsafe { open_gl.__bindgen_anon_1.framebuffer };
    (framebuffer.name != 0).then_some(CompositorBackingStore {
        framebuffer: framebuffer.name,
        format: framebuffer.target,
        user_data: framebuffer.user_data as usize,
    })
}

unsafe fn region_slice<'a>(region: *mut sys::FlutterRegion) -> Option<&'a [sys::FlutterRect]> {
    if region.is_null() {
        return Some(&[]);
    }
    // SAFETY: the caller establishes callback-scoped readability. The
    // returned lifetime is narrowed immediately when building PresentView.
    let region = unsafe { &*region };
    if region.struct_size < mem::size_of::<sys::FlutterRegion>() {
        return None;
    }
    if region.rects_count == 0 {
        return Some(&[]);
    }
    if region.rects.is_null()
        || region.rects_count > MAX_FLUTTER_DAMAGE_RECTS
        || !(region.rects as usize).is_multiple_of(mem::align_of::<sys::FlutterRect>())
    {
        return None;
    }
    // SAFETY: Flutter owns a readable bounded array for the callback.
    Some(unsafe { slice::from_raw_parts(region.rects, region.rects_count) })
}

unsafe fn damage_slice(damage: &sys::FlutterDamage) -> Option<&[sys::FlutterRect]> {
    if damage.struct_size < mem::size_of::<sys::FlutterDamage>() {
        return None;
    }
    if damage.num_rects == 0 {
        return Some(&[]);
    }
    if damage.damage.is_null()
        || damage.num_rects > MAX_FLUTTER_DAMAGE_RECTS
        || !(damage.damage as usize).is_multiple_of(mem::align_of::<sys::FlutterRect>())
    {
        return None;
    }
    // SAFETY: Flutter guarantees a readable array for present(); the checks
    // above additionally keep the Rust slice length bounded and well-formed.
    Some(unsafe { slice::from_raw_parts(damage.damage, damage.num_rects) })
}

unsafe extern "C" fn populate_existing_damage(
    data: *mut c_void,
    framebuffer: isize,
    damage: *mut sys::FlutterDamage,
) {
    if damage.is_null() {
        return;
    }
    // Leave a valid empty result even if the Rust handler panics.
    // SAFETY: Flutter supplied this full-size writable out-parameter for the
    // callback and retains exclusive access until this function returns.
    unsafe {
        (*damage).struct_size = mem::size_of::<sys::FlutterDamage>();
        (*damage).num_rects = 0;
        (*damage).damage = ptr::null_mut();
    }
    dispatch(data, (), |state| {
        EXISTING_DAMAGE.with(|storage| {
            let mut storage = storage.borrow_mut();
            storage.clear();
            state
                .handler
                .populate_existing_damage(framebuffer, &mut storage);
            // SAFETY: Flutter supplied a writable damage out-parameter. TLS
            // storage keeps the returned array alive beyond this callback.
            unsafe {
                (*damage).struct_size = mem::size_of::<sys::FlutterDamage>();
                (*damage).num_rects = storage.len();
                (*damage).damage = if storage.is_empty() {
                    ptr::null_mut()
                } else {
                    storage.as_mut_ptr()
                };
            }
        });
    });
}

unsafe extern "C" fn resolve_proc(data: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void {
    if name.is_null() {
        return ptr::null_mut();
    }
    dispatch(data, ptr::null_mut(), |state| {
        // SAFETY: Flutter supplies a readable NUL-terminated procedure name.
        let Some(name) = (unsafe { bounded_c_str(name, MAX_GL_PROC_NAME_BYTES) }) else {
            return ptr::null_mut();
        };
        state.handler.resolve_proc(name)
    })
}

unsafe extern "C" fn surface_transformation(data: *mut c_void) -> sys::FlutterTransformation {
    dispatch(data, identity_transformation(), |state| {
        state.handler.surface_transformation()
    })
}

fn identity_transformation() -> sys::FlutterTransformation {
    sys::FlutterTransformation {
        scaleX: 1.0,
        skewX: 0.0,
        transX: 0.0,
        skewY: 0.0,
        scaleY: 1.0,
        transY: 0.0,
        pers0: 0.0,
        pers1: 0.0,
        pers2: 1.0,
    }
}

unsafe extern "C" fn runs_task_on_current_thread(data: *mut c_void) -> bool {
    dispatch(data, false, |state| {
        thread::current().id() == state.platform_thread
    })
}

unsafe extern "C" fn post_task(task: sys::FlutterTask, target_time_nanos: u64, data: *mut c_void) {
    dispatch(data, (), |state| {
        state
            .handler
            .event(EngineEvent::PlatformTask(ScheduledTask {
                runner: task.runner as usize,
                task: task.task,
                target_time_nanos,
            }));
    });
}

unsafe extern "C" fn request_vsync(data: *mut c_void, baton: isize) {
    dispatch(data, (), |state| {
        // This callback requests future raster work. An idle marker posted
        // here can overtake that work and cancel its producer reservation.
        // `make_current` posts the marker from inside the actual raster task,
        // which orders it after that task without guessing about UI/raster
        // thread scheduling.
        state.handler.event(EngineEvent::Vsync(baton));
    });
}

fn publish_engine_handle(state: &CallbackState, handle: usize, data: *mut c_void) {
    state.engine_handle.store(handle, Ordering::Release);
    // Flutter may make the render context current while FlutterEngineRun is
    // still returning, before there is a handle with which to post the
    // matching idle sentinel. Retry after publishing the handle so that an
    // initialization task which produced no present() cannot leave the
    // producer permanently Rasterizing.
    queue_raster_sentinel(state, data);
}

fn queue_raster_sentinel(state: &CallbackState, data: *mut c_void) {
    if state
        .raster_sentinel_pending
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let handle = state.engine_handle.load(Ordering::Acquire);
    if handle == 0 {
        state
            .raster_sentinel_pending
            .store(false, Ordering::Release);
        return;
    }
    // SAFETY: the handle belongs to the live engine retaining `data`; the
    // callback state outlives every render-thread task until shutdown joins
    // that thread.
    let result = unsafe {
        (state.post_render_thread_task)(handle as sys::FlutterEngine, Some(raster_idle), data)
    };
    if result != sys::FlutterEngineResult_kSuccess {
        state
            .raster_sentinel_pending
            .store(false, Ordering::Release);
        state.handler.raster_idle();
    }
}

unsafe extern "C" fn raster_idle(data: *mut c_void) {
    dispatch(data, (), |state| {
        state
            .raster_sentinel_pending
            .store(false, Ordering::Release);
        state.handler.raster_idle();
    });
}

unsafe extern "C" fn release_render_thread_resources(data: *mut c_void) {
    dispatch(data, (), |state| {
        let released = state.handler.shutdown_on_render_thread();
        let mut completed = state
            .render_shutdown
            .completed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *completed = Some(released);
        state.render_shutdown.ready.notify_one();
    });
}

unsafe extern "C" fn populate_external_texture(
    data: *mut c_void,
    texture_id: i64,
    width: usize,
    height: usize,
    texture: *mut sys::FlutterOpenGLTexture,
) -> bool {
    if texture.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        // SAFETY: Flutter supplies a writable texture out-pointer for the
        // duration of this synchronous callback.
        let texture = unsafe { &mut *texture };
        state
            .handler
            .populate_external_texture(texture_id, width, height, texture)
    })
}

unsafe extern "C" fn external_texture_presentation(
    data: *mut c_void,
    texture_id: i64,
    result: *mut crate::ExternalTexturePresentation,
) -> bool {
    if result.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        // SAFETY: the engine provides a writable result for this synchronous callback.
        let result = unsafe { &mut *result };
        if result.struct_size != mem::size_of::<crate::ExternalTexturePresentation>() {
            return false;
        }
        let Some(presentation) = state.handler.external_texture_presentation(texture_id) else {
            return false;
        };
        *result = presentation;
        true
    })
}

unsafe extern "C" fn scene_begin(data: *mut c_void, view_id: i64) -> u64 {
    dispatch(data, 0, |state| state.handler.scene_begin(view_id))
}

unsafe extern "C" fn scene_acquire_writer(
    data: *mut c_void,
    ticket: u64,
    width: u32,
    height: u32,
    writer: *mut crate::scene::SliceWriter,
) -> bool {
    if writer.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        let Some(mut acquired) = state.handler.scene_acquire_writer(ticket, width, height) else {
            return false;
        };
        acquired.struct_size = mem::size_of::<crate::scene::SliceWriter>();
        // SAFETY: the engine passes a writable writer for this synchronous call.
        unsafe { writer.write(acquired) };
        true
    })
}

unsafe extern "C" fn scene_acquire_writer_vk(
    data: *mut c_void,
    ticket: u64,
    width: u32,
    height: u32,
    writer: *mut crate::scene::SliceWriterVk,
) -> bool {
    if writer.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        let Some(mut acquired) = state.handler.scene_acquire_writer_vk(ticket, width, height)
        else {
            return false;
        };
        acquired.struct_size = mem::size_of::<crate::scene::SliceWriterVk>();
        // SAFETY: the engine passes a writable writer for this synchronous call.
        unsafe { writer.write(acquired) };
        true
    })
}

unsafe extern "C" fn scene_stage(data: *mut c_void, scene: *const crate::scene::RawScene) -> bool {
    if scene.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        // SAFETY: the engine keeps the scene and its arrays valid for this call.
        let source = unsafe { crate::scene::SceneSource::new(&*scene) };
        state.handler.scene_stage(source)
    })
}

unsafe extern "C" fn scene_drop_engine_ref(data: *mut c_void, key: crate::scene::SliceKey) {
    dispatch(data, (), |state| state.handler.scene_drop_engine_ref(key))
}

unsafe extern "C" fn scene_cancel(data: *mut c_void, ticket: u64) {
    dispatch(data, (), |state| state.handler.scene_cancel(ticket))
}

unsafe extern "C" fn scene_prepare_gles_read(data: *mut c_void, view_id: i64) -> bool {
    dispatch(data, false, |state| {
        state.handler.scene_prepare_gles_read(view_id)
    })
}

unsafe extern "C" fn scene_resolve_texture_vk(
    data: *mut c_void,
    ticket: u64,
    texture_id: i64,
    image: *mut crate::scene::TextureImageVk,
) -> bool {
    if image.is_null() {
        return false;
    }
    dispatch(data, false, |state| {
        let Some(mut resolved) = state.handler.scene_resolve_texture_vk(ticket, texture_id) else {
            return false;
        };
        resolved.struct_size = mem::size_of::<crate::scene::TextureImageVk>();
        resolved.presentation.struct_size = mem::size_of::<crate::ExternalTexturePresentation>();
        // SAFETY: the engine passes a writable image for this synchronous call.
        unsafe { image.write(resolved) };
        true
    })
}

unsafe extern "C" fn scene_lend_textures_vk(data: *mut c_void, ticket: u64) -> bool {
    dispatch(data, false, |state| {
        state.handler.scene_lend_textures_vk(ticket)
    })
}

unsafe extern "C" fn scene_return_textures_vk(data: *mut c_void, ticket: u64) {
    dispatch(data, (), |state| {
        state.handler.scene_return_textures_vk(ticket)
    })
}

unsafe extern "C" fn scene_changed(view_id: i64, changed: bool, data: *mut c_void) {
    dispatch(data, (), |state| {
        state.handler.scene_changed(view_id, changed)
    })
}

unsafe extern "C" fn scene_pin_backdrop(data: *mut c_void, ticket: u64, token: i64) -> bool {
    dispatch(data, false, |state| {
        state.handler.scene_pin_backdrop(ticket, token)
    })
}

unsafe extern "C" fn external_texture_callback_may_modify_gl(
    data: *mut c_void,
    texture_id: i64,
) -> bool {
    dispatch(data, true, |state| {
        state
            .handler
            .external_texture_callback_may_modify_gl(texture_id)
    })
}

unsafe extern "C" fn platform_message(
    message: *const sys::FlutterPlatformMessage,
    data: *mut c_void,
) {
    if message.is_null() {
        return;
    }
    dispatch(data, (), |state| {
        // SAFETY: Flutter owns this message and all fields for the callback.
        let message = unsafe { &*message };
        if message.struct_size < mem::size_of::<sys::FlutterPlatformMessage>() {
            return;
        }
        let channel = if message.channel.is_null() {
            None
        } else {
            // SAFETY: Flutter owns a readable NUL-terminated channel name and
            // payload for this callback.
            unsafe { bounded_c_str(message.channel, MAX_PLATFORM_CHANNEL_BYTES) }
        };
        let decoded_size = channel.and_then(|channel| {
            valid_platform_payload_length(message.message, message.message_size)?;
            channel.to_bytes().len().checked_add(message.message_size)
        });
        // Count rejected messages too, so a Dart flood of invalid/oversized
        // packets cannot bypass the aggregate queue bound. Once saturated we
        // drop the pathological request rather than risk compositor-wide OOM.
        let Some(budget) = state
            .platform_message_budget
            .try_acquire(decoded_size.unwrap_or(0))
        else {
            if !message.response_handle.is_null() {
                let engine = state.engine_handle.load(Ordering::Acquire);
                if engine != 0 {
                    // SAFETY: Flutter owns this response handle until exactly
                    // one response is sent, and `engine` is the live engine
                    // retaining `state`. Sending an empty reply avoids leaking
                    // the C++ handle and hanging the Dart Future on saturation.
                    unsafe {
                        (state.send_platform_message_response)(
                            engine as sys::FlutterEngine,
                            message.response_handle,
                            ptr::null(),
                            0,
                        );
                    }
                }
            }
            return;
        };
        let (mut decoded_channel, mut payload) = state.platform_message_budget.acquire_storage();
        let decoded = decoded_size.and_then(|_| {
            let channel = channel?;
            decoded_channel.clear();
            match channel.to_str() {
                Ok(channel) => decoded_channel.push_str(channel),
                Err(_) => decoded_channel.push_str(&channel.to_string_lossy()),
            }
            // SAFETY: the null/length pair was validated above and Flutter
            // owns the payload for this callback.
            unsafe {
                copy_platform_payload_into(message.message, message.message_size, &mut payload)
            }?;
            Some(())
        });
        // Preserve the response handle when rejecting malformed/oversized
        // input. The runtime will consume it, while an empty channel routes
        // the rejected payload to no plugin.
        if decoded.is_none() {
            decoded_channel.clear();
            payload.clear();
        }
        state
            .handler
            .event(EngineEvent::PlatformMessage(PlatformMessage {
                channel: decoded_channel,
                data: payload,
                response_handle: message.response_handle as usize,
                _budget: budget,
            }));
    });
}

unsafe extern "C" fn key_event_reply(data: *const u8, size: usize, user_data: *mut c_void) {
    dispatch(user_data, (), |state| {
        let reply = if data.is_null() || size == 0 {
            &[][..]
        } else {
            // SAFETY: Flutter owns the reply bytes for this callback.
            unsafe { slice::from_raw_parts(data, size) }
        };
        state.handler.event(EngineEvent::KeyEventReply {
            handled: key_event_handled(reply),
        });
    });
}

/// The framework answers a raw key event with the JSON `{"handled":true}` or
/// `{"handled":false}`, and with nothing when no handler is set.
fn key_event_handled(reply: &[u8]) -> bool {
    const HANDLED: &[u8] = br#""handled":true"#;
    reply.windows(HANDLED.len()).any(|window| window == HANDLED)
}

unsafe extern "C" fn log_message(
    tag: *const std::ffi::c_char,
    message: *const std::ffi::c_char,
    data: *mut c_void,
) {
    dispatch(data, (), |state| {
        let tag = if tag.is_null() {
            String::new()
        } else {
            // SAFETY: Flutter log strings are readable and NUL-terminated for
            // this callback. Rejecting an oversized string bounds both scan
            // time and UTF-8 replacement allocation.
            unsafe { bounded_c_str(tag, MAX_FLUTTER_LOG_TAG_BYTES) }
                .map_or_else(String::new, |tag| tag.to_string_lossy().into_owned())
        };
        let message = if message.is_null() {
            String::new()
        } else {
            // SAFETY: Flutter log strings are readable and NUL-terminated for
            // this callback; the helper stops scanning at the explicit cap.
            unsafe { bounded_c_str(message, MAX_FLUTTER_LOG_MESSAGE_BYTES) }.map_or_else(
                || String::from("<oversized Flutter log message>"),
                |message| message.to_string_lossy().into_owned(),
            )
        };
        state.handler.log(&tag, &message);
    });
}

unsafe fn bounded_c_str<'a>(value: *const std::ffi::c_char, max_bytes: usize) -> Option<&'a CStr> {
    if value.is_null() {
        return None;
    }
    for length in 0..=max_bytes {
        // SAFETY: the Flutter C API guarantees that `value` is readable up to
        // its NUL terminator; reading stops at that terminator or our cap.
        if unsafe { value.add(length).read() } == 0 {
            // SAFETY: the loop just found the sole required trailing NUL and
            // every preceding byte belongs to the same C string.
            let bytes = unsafe { slice::from_raw_parts(value.cast::<u8>(), length + 1) };
            // SAFETY: `bytes` ends at the first NUL observed by the loop, so
            // it contains one trailing NUL and no interior NUL bytes.
            return Some(unsafe { CStr::from_bytes_with_nul_unchecked(bytes) });
        }
    }
    None
}

unsafe fn copy_platform_payload_into(
    value: *const u8,
    length: usize,
    output: &mut Vec<u8>,
) -> Option<()> {
    valid_platform_payload_length(value, length)?;
    output.clear();
    if length == 0 {
        return Some(());
    }
    output.try_reserve_exact(length).ok()?;
    // SAFETY: Flutter owns a readable `length`-byte payload for this callback;
    // the cap also makes the slice length valid for Rust.
    output.extend_from_slice(unsafe { slice::from_raw_parts(value, length) });
    Some(())
}

#[cfg(test)]
unsafe fn copy_platform_payload(value: *const u8, length: usize) -> Option<Vec<u8>> {
    let mut payload = Vec::new();
    // SAFETY: the caller upholds the same pointer contract forwarded to the
    // production helper.
    unsafe { copy_platform_payload_into(value, length, &mut payload) }?;
    Some(payload)
}

fn valid_platform_payload_length(value: *const u8, length: usize) -> Option<()> {
    if length > MAX_PLATFORM_MESSAGE_BYTES || (value.is_null() && length != 0) {
        None
    } else {
        Some(())
    }
}

#[cfg(test)]
#[path = "host/tests.rs"]
mod tests;
