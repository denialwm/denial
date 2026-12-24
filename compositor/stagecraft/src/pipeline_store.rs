//! The composer's graphics pipelines: one per program, target format,
//! pipeline layout and feature set, made once and kept for the device's life.
//!
//! The compose and glass programs are specialized per batch
//! (`shaders/features.glsl`): a pipeline built for the cases a batch draws
//! takes far fewer registers than the program that draws every case. A new
//! feature set costs 20 to 80 ms to compile on an Adreno 722, so the render
//! thread never compiles one: a batch whose specialized pipeline is not ready
//! draws with the unspecialized one, which draws every case the same, while
//! the compile thread builds it; later frames find it ready. Found by polhdez
//! in #422.
//!
//! The unspecialized pipelines are still built where they are first needed,
//! as before: there is nothing to draw with in their place. When the compile
//! thread is already building one, the render thread waits for it rather than
//! building it twice.
//!
//! At start the compile thread builds every pipeline this GPU drew with
//! before, unspecialized ones first, from a list kept beside the pipeline
//! cache (`stagecraft-pipelines-VENDOR-DEVICE.txt`). The list outlives a
//! driver or shader update, which starts a new pipeline cache: the sets a
//! device uses are rebuilt before its first frames need them, not on them.
//!
//! Every pipeline is created against the device's one `VkPipelineCache`,
//! which Vulkan synchronizes internally (it is not created
//! `EXTERNALLY_SYNCHRONIZED`), so both threads use it without a merge.

use std::collections::VecDeque;

use super::fast_map::{FastHashMap as HashMap, FastHashSet as HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use ash::vk;

use super::device::{Program, YcbcrKey};
use super::record::FEATURES_ALL;

type Result<T> = std::result::Result<T, String>;

/// A pipeline: its program, target format, layout (the shared one, the
/// bindless one or a YCbCr conversion's) and feature set (`FEATURES_ALL`
/// unspecialized, else within `Program::feature_mask`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PipelineKey {
    pub(super) program: Program,
    pub(super) format: vk::Format,
    pub(super) layout: vk::PipelineLayout,
    pub(super) features: u32,
}

/// The device handles a compile reads, copied so the compile thread needs
/// no reference to the device's owner. The owner joins the thread before it
/// destroys them.
#[derive(Clone)]
pub(super) struct Builder {
    pub(super) device: ash::Device,
    pub(super) cache: vk::PipelineCache,
    /// Vertex and fragment module per program, by `Program as usize`.
    pub(super) modules: [(vk::ShaderModule, vk::ShaderModule); Program::ALL.len()],
}

impl Builder {
    /// Compiles `key`'s pipeline.
    fn build(&self, key: PipelineKey) -> Result<vk::Pipeline> {
        let (vertex, fragment) = self.modules[key.program as usize];
        // Constant 0 of the fragment program, `kFeatures`. Left out, it keeps
        // its default, every feature: the program as built.
        let entries = [vk::SpecializationMapEntry::default()
            .constant_id(0)
            .offset(0)
            .size(std::mem::size_of::<u32>())];
        let data = key.features.to_ne_bytes();
        let specialization = vk::SpecializationInfo::default()
            .map_entries(&entries)
            .data(&data);
        let mut fragment_stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment)
            .name(c"main");
        if key.features != FEATURES_ALL {
            fragment_stage = fragment_stage.specialization_info(&specialization);
        }
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex)
                .name(c"main"),
            fragment_stage,
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        // Quads are 4-vertex strips; the frost passes draw one fullscreen triangle.
        let assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(key.program.topology());
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        // Premultiplied source over; frost passes and opaque glass paths replace.
        let blend = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(key.program.blends())
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let formats = [key.format];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let create = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(key.layout)
            .push_next(&mut rendering);
        // SAFETY: valid create info on the live device; modules, layout and
        // cache outlive every compile (the owner joins the compile thread
        // first). The pipeline is stored and destroyed with the device.
        unsafe {
            self.device
                .create_graphics_pipelines(self.cache, &[create], None)
        }
        .map(|pipelines| pipelines[0])
        .map_err(|(_, error)| super::device::vk_error("pipeline", error))
    }
}

#[derive(Clone, Copy)]
enum State {
    Ready(vk::Pipeline),
    Compiling,
    /// The compile thread could not build it. A specialized set stays on
    /// the unspecialized pipeline; an unspecialized one is tried again
    /// where it is needed.
    Failed,
}

struct Slot {
    state: State,
    /// In `Slots::listed`: drawn with, or asked for, in this session.
    listed: bool,
}

#[derive(Default)]
struct Slots {
    map: HashMap<PipelineKey, Slot>,
    /// What this session drew with or asked for, first use first: the head
    /// of the list saved for the next start.
    listed: Vec<PipelineKey>,
    /// How many of `listed` the saved list holds.
    saved: usize,
}

impl Slots {
    /// `key`'s pipeline when it is built, listed as used.
    fn ready(&mut self, key: PipelineKey) -> Option<vk::Pipeline> {
        let slot = self.map.get_mut(&key)?;
        let State::Ready(pipeline) = slot.state else {
            return None;
        };
        if !slot.listed {
            slot.listed = true;
            self.listed.push(key);
        }
        Some(pipeline)
    }

    fn list(&mut self, key: PipelineKey) {
        if let Some(slot) = self.map.get_mut(&key)
            && !slot.listed
        {
            slot.listed = true;
            self.listed.push(key);
        }
    }
}

/// One compute pipeline built ahead of need on `stagecraft-pso`.
/// Shared with `GpuInner` through `slot` so whichever thread reaches it
/// first compiles it once and the other reuses the handle.
pub(super) struct ComputeWarmup {
    pub(super) slot: Arc<Mutex<vk::Pipeline>>,
    pub(super) layout: vk::PipelineLayout,
    pub(super) module: vk::ShaderModule,
    pub(super) specialization_flags: Option<u32>,
    pub(super) label: &'static str,
}

/// Tracks whether `VkPipelineCache` has newly compiled pipelines that have not
/// yet been persisted to disk.
pub(super) struct CacheFlushState {
    /// Incremented whenever a graphics or compute pipeline is compiled.
    compiled_generation: AtomicU64,
    /// Generation of the last idle flush attempt (whether the write succeeded
    /// or failed, so an unwritable cache directory never spins the worker).
    attempted_generation: AtomicU64,
    /// Generation last successfully written to disk.
    written_generation: AtomicU64,
    /// Serializes cache snapshot reads and atomic file replacement.
    write_lock: Mutex<()>,
}

impl CacheFlushState {
    pub(super) fn new() -> Self {
        Self {
            compiled_generation: AtomicU64::new(0),
            attempted_generation: AtomicU64::new(0),
            written_generation: AtomicU64::new(0),
            write_lock: Mutex::new(()),
        }
    }

    pub(super) fn mark_compiled(&self) {
        self.compiled_generation.fetch_add(1, Ordering::Release);
    }

    pub(super) fn has_unattempted_changes(&self) -> bool {
        self.compiled_generation.load(Ordering::Acquire)
            > self.attempted_generation.load(Ordering::Acquire)
    }

    /// Flushes the pipeline cache when dirty.
    ///
    /// When `retry_failed` is false (idle flush), skips if no new pipelines
    /// were compiled since the last attempt so an unwritable path never spins
    /// the compile thread. When `retry_failed` is true (shutdown flush),
    /// retries if any compiled generation has not been written yet.
    pub(super) fn flush_with(
        &self,
        retry_failed: bool,
        read_data: impl FnOnce() -> Option<Vec<u8>>,
        write_data: impl FnOnce(&[u8]) -> bool,
    ) -> bool {
        let baseline = if retry_failed {
            &self.written_generation
        } else {
            &self.attempted_generation
        };
        if self.compiled_generation.load(Ordering::Acquire) <= baseline.load(Ordering::Acquire) {
            return false;
        }
        let _guard = lock(&self.write_lock);
        let captured = self.compiled_generation.load(Ordering::Acquire);
        if captured <= baseline.load(Ordering::Acquire) {
            return false;
        }
        let wrote = match read_data() {
            Some(data) if !data.is_empty() => write_data(&data),
            _ => false,
        };
        self.attempted_generation
            .fetch_max(captured, Ordering::Release);
        if wrote {
            self.written_generation
                .fetch_max(captured, Ordering::Release);
        }
        wrote
    }
}

enum BacklogItem {
    Graphics(PipelineKey),
    Compute(ComputeWarmup),
}

#[derive(Default)]
struct Queue {
    /// Feature sets a frame asked for, drawn unspecialized until built.
    urgent: VecDeque<PipelineKey>,
    /// What earlier sessions used, plus the compute shaders, built ahead of need.
    backlog: VecDeque<BacklogItem>,
    /// True while `stagecraft-pso` is compiling a compute pipeline.
    compiling_compute: bool,
    stop: bool,
}

/// One saved pipeline: the layout follows from the program and the
/// conversion it samples a YCbCr client through, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Entry {
    pub(super) program: Program,
    pub(super) format: vk::Format,
    pub(super) features: u32,
    pub(super) conversion: Option<YcbcrKey>,
}

/// The list of pipelines this GPU drew with, beside the pipeline cache.
struct UsedList {
    path: PathBuf,
    /// The shared and bindless layouts. With `Shared::conversions`, those
    /// whose pipelines are saved; a layout made for one mix of video layers
    /// is not.
    layouts: [vk::PipelineLayout; 2],
    /// The list as the last session left it.
    previous: Vec<Entry>,
}

/// Bumped whenever a feature bit changes its meaning.
const LIST_HEADER: &str = "stagecraft-pipelines 1";
/// The most pipelines kept: some 6 s of compiling on an Adreno 722 after a
/// driver or shader update, on the compile thread.
const LIST_MAX: usize = 256;

struct Shared {
    slots: Mutex<Slots>,
    /// Signalled whenever a slot leaves `Compiling`.
    settled: Condvar,
    queue: Mutex<Queue>,
    /// Signalled when the queue gains work, cache becomes dirty, or stops.
    wake: Condvar,
    /// Tracks dirty generations of `VkPipelineCache` for idle and drop flushes.
    cache: CacheFlushState,
    /// On-disk location for persisting `VkPipelineCache`.
    cache_path: Option<PathBuf>,
    /// The layout of each YCbCr conversion made on this device.
    conversions: Mutex<Vec<(vk::PipelineLayout, YcbcrKey)>>,
    list: Option<UsedList>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) struct PipelineStore {
    shared: Arc<Shared>,
    /// The render threads' own; None until `start`.
    builder: Option<Builder>,
    worker: Option<JoinHandle<()>>,
    /// Specialized pipelines are made and used (a compile thread runs and
    /// `DENIAL_COMPOSER_UNSPECIALIZED` is not set).
    specialize: AtomicBool,
}

impl PipelineStore {
    /// A store that builds nothing until `start`.
    pub(super) fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                slots: Mutex::default(),
                settled: Condvar::new(),
                queue: Mutex::default(),
                wake: Condvar::new(),
                cache: CacheFlushState::new(),
                cache_path: None,
                conversions: Mutex::default(),
                list: None,
            }),
            builder: None,
            worker: None,
            specialize: AtomicBool::new(false),
        }
    }

    /// `layout` samples through the YCbCr conversion `key`: the list names
    /// its pipelines by it.
    pub(super) fn note_conversion(&self, layout: vk::PipelineLayout, key: YcbcrKey) {
        lock(&self.shared.conversions).push((layout, key));
    }

    /// Starts the compile thread with what the list at `list_path` names
    /// that `usable` accepts (its target format can be drawn to), plus the
    /// compute pipelines to precompile ahead of first glass/sample frames.
    /// The conversions noted before this are those its pipelines may use.
    pub(super) fn start(
        &mut self,
        builder: Builder,
        layouts: [vk::PipelineLayout; 2],
        list_path: Option<PathBuf>,
        cache_path: Option<PathBuf>,
        compute_warmups: Vec<ComputeWarmup>,
        usable: impl Fn(Entry) -> bool,
    ) {
        let list = list_path.map(|path| {
            let previous = read_list(&path)
                .into_iter()
                .filter(|&entry| usable(entry))
                .collect();
            UsedList {
                path,
                layouts,
                previous,
            }
        });
        let compute_count = compute_warmups.len();
        let mut queue = Queue::default();
        let previous = list
            .as_ref()
            .map_or(&[][..], |list| list.previous.as_slice());
        let conversions = std::mem::take(&mut *lock(&self.shared.conversions));
        queue.backlog = build_backlog(previous, layouts, &conversions, compute_warmups);
        let backlog = queue.backlog.len();
        let shared = Arc::new(Shared {
            slots: Mutex::default(),
            settled: Condvar::new(),
            queue: Mutex::new(queue),
            wake: Condvar::new(),
            cache: CacheFlushState::new(),
            cache_path,
            conversions: Mutex::new(conversions),
            list,
        });
        let worker = {
            let shared = Arc::clone(&shared);
            let builder = builder.clone();
            std::thread::Builder::new()
                .name("stagecraft-pso".into())
                .spawn(move || compile_thread(&shared, &builder))
        };
        let worker = match worker {
            Ok(worker) => Some(worker),
            Err(error) => {
                tracing::warn!(%error, "Stagecraft pipeline compile thread did not start; the compose and glass programs stay unspecialized");
                None
            }
        };
        let unspecialized = std::env::var_os("DENIAL_COMPOSER_UNSPECIALIZED")
            .is_some_and(|value| !value.is_empty() && value != "0");
        tracing::debug!(
            backlog,
            compute_warmups = compute_count,
            unspecialized,
            "Stagecraft pipeline compile thread started"
        );
        self.specialize = AtomicBool::new(worker.is_some() && !unspecialized);
        self.worker = worker;
        self.shared = shared;
        self.builder = Some(builder);
    }

    /// `key`'s pipeline, built here when no one has built it yet. When the
    /// compile thread is building it, waits for that instead.
    pub(super) fn get(&self, key: PipelineKey) -> Result<vk::Pipeline> {
        let shared = &*self.shared;
        let mut slots = lock(&shared.slots);
        loop {
            if let Some(pipeline) = slots.ready(key) {
                return Ok(pipeline);
            }
            let compiling = slots
                .map
                .get(&key)
                .is_some_and(|slot| matches!(slot.state, State::Compiling));
            if !compiling {
                break;
            }
            slots = shared
                .settled
                .wait(slots)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let listed = slots.map.get(&key).is_some_and(|slot| slot.listed);
        slots.map.insert(
            key,
            Slot {
                state: State::Compiling,
                listed,
            },
        );
        drop(slots);
        let built = match &self.builder {
            Some(builder) => builder.build(key),
            None => Err("Stagecraft pipeline before the device was made".into()),
        };
        let mut slots = lock(&shared.slots);
        let compiled = match built {
            Ok(pipeline) => {
                shared.cache.mark_compiled();
                if let Some(slot) = slots.map.get_mut(&key) {
                    slot.state = State::Ready(pipeline);
                }
                slots.list(key);
                true
            }
            Err(_) => {
                slots.map.remove(&key);
                false
            }
        };
        drop(slots);
        shared.settled.notify_all();
        if compiled {
            // Wake `stagecraft-pso` so the new pipeline list entry and cache
            // contents are persisted once idle.
            let _queue = lock(&shared.queue);
            drop(_queue);
            shared.wake.notify_one();
        }
        built
    }

    /// Enqueues unspecialized (`FEATURES_ALL`) core desktop pipelines for
    /// `format` onto `stagecraft-pso` ahead of first app windows or glass
    /// surfaces, skipping any already built, compiling, or queued.
    pub(super) fn warm_keys(&self, keys: impl IntoIterator<Item = PipelineKey>) {
        if self.worker.is_none() {
            return;
        }
        let shared = &*self.shared;
        let slots = lock(&shared.slots);
        let mut queue = lock(&shared.queue);
        let mut added = false;
        for key in keys {
            if slots.map.contains_key(&key) {
                continue;
            }
            let queued = queue.urgent.contains(&key)
                || queue
                    .backlog
                    .iter()
                    .any(|item| matches!(item, BacklogItem::Graphics(existing) if *existing == key));
            if !queued {
                queue.backlog.push_back(BacklogItem::Graphics(key));
                added = true;
            }
        }
        drop(queue);
        drop(slots);
        if added {
            shared.wake.notify_one();
        }
    }

    /// `key`'s specialized pipeline when it is built. Otherwise None, and
    /// the compile thread builds it unless it is already on it: draw with
    /// the unspecialized pipeline meanwhile.
    pub(super) fn ready(&self, key: PipelineKey) -> Option<vk::Pipeline> {
        if !self.specialize.load(Ordering::Relaxed) {
            return None;
        }
        let shared = &*self.shared;
        let mut slots = lock(&shared.slots);
        if let Some(pipeline) = slots.ready(key) {
            return Some(pipeline);
        }
        if slots.map.contains_key(&key) {
            // Compiling, or could not be built.
            return None;
        }
        slots.map.insert(
            key,
            Slot {
                state: State::Compiling,
                listed: false,
            },
        );
        slots.list(key);
        drop(slots);
        lock(&shared.queue).urgent.push_back(key);
        shared.wake.notify_one();
        None
    }

    /// Records that a compute pipeline was compiled on the render thread and
    /// wakes `stagecraft-pso` to persist the updated pipeline cache when idle.
    pub(super) fn note_cache_compiled(&self) {
        self.shared.cache.mark_compiled();
        let _queue = lock(&self.shared.queue);
        drop(_queue);
        self.shared.wake.notify_one();
    }

    /// Persists `VkPipelineCache` if any compiled pipelines have not yet been
    /// written to disk; called during shutdown after `stop`.
    pub(super) fn flush_cache_on_drop(&self) {
        let Some(builder) = &self.builder else {
            return;
        };
        flush_pipeline_cache(&self.shared, &builder.device, builder.cache, true);
    }

    /// Stops the compile thread and waits for it: it finishes the pipeline
    /// it is building, if any, and builds nothing more.
    pub(super) fn stop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        lock(&self.shared.queue).stop = true;
        self.shared.wake.notify_all();
        if worker.join().is_err() {
            tracing::warn!("Stagecraft pipeline compile thread panicked");
        }
    }

    /// Saves the list of pipelines drawn with for the next start.
    pub(super) fn save_list(&self) {
        save_list(&self.shared);
    }

    /// Every built pipeline, for its destruction with the device; after
    /// `stop`.
    pub(super) fn drain(&mut self) -> Vec<vk::Pipeline> {
        debug_assert!(self.worker.is_none());
        lock(&self.shared.slots)
            .map
            .drain()
            .filter_map(|(_, slot)| match slot.state {
                State::Ready(pipeline) => Some(pipeline),
                State::Compiling | State::Failed => None,
            })
            .collect()
    }

    /// Turns specialization off or back on. Tests only.
    #[cfg(test)]
    pub(super) fn set_specialize(&self, on: bool) {
        self.specialize
            .store(on && self.worker.is_some(), Ordering::Relaxed);
    }

    /// How many specialized pipelines are built. Tests only.
    #[cfg(test)]
    pub(super) fn specialized_count(&self) -> usize {
        lock(&self.shared.slots)
            .map
            .iter()
            .filter(|(key, slot)| {
                key.features != FEATURES_ALL && matches!(slot.state, State::Ready(_))
            })
            .count()
    }

    /// Waits until the compile thread has nothing left to build. Tests only.
    #[cfg(test)]
    pub(super) fn wait_idle(&self) {
        loop {
            {
                let queue = lock(&self.shared.queue);
                let slots = lock(&self.shared.slots);
                let compiling = queue.compiling_compute
                    || slots
                        .map
                        .values()
                        .any(|slot| matches!(slot.state, State::Compiling));
                if queue.urgent.is_empty() && queue.backlog.is_empty() && !compiling {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// Orders startup precompilation: unspecialized graphics pipelines first
/// (fallback targets), then the compute pipelines (frost blur and backdrop
/// sampling), then specialized graphics pipelines from earlier sessions.
/// Leaves out what samples through a conversion not among `conversions`.
fn build_backlog(
    previous: &[Entry],
    layouts: [vk::PipelineLayout; 2],
    conversions: &[(vk::PipelineLayout, YcbcrKey)],
    compute_warmups: Vec<ComputeWarmup>,
) -> VecDeque<BacklogItem> {
    let key = |entry: &Entry| {
        let layout = match entry.conversion {
            None => layouts[usize::from(entry.program.is_bindless())],
            Some(key) => conversions.iter().find(|(_, own)| *own == key)?.0,
        };
        Some(PipelineKey {
            program: entry.program,
            format: entry.format,
            layout,
            features: entry.features,
        })
    };
    let mut backlog = VecDeque::with_capacity(previous.len() + compute_warmups.len());
    backlog.extend(
        previous
            .iter()
            .filter(|entry| entry.features == FEATURES_ALL)
            .filter_map(key)
            .map(BacklogItem::Graphics),
    );
    backlog.extend(compute_warmups.into_iter().map(BacklogItem::Compute));
    backlog.extend(
        previous
            .iter()
            .filter(|entry| entry.features != FEATURES_ALL)
            .filter_map(key)
            .map(BacklogItem::Graphics),
    );
    backlog
}

enum WorkItem {
    Graphics { key: PipelineKey, urgent: bool },
    Compute(ComputeWarmup),
}

fn flush_pipeline_cache(
    shared: &Shared,
    device: &ash::Device,
    cache: vk::PipelineCache,
    retry_failed: bool,
) -> bool {
    if cache == vk::PipelineCache::null() {
        return false;
    }
    let Some(path) = shared.cache_path.as_deref() else {
        return false;
    };
    let flushed = shared.cache.flush_with(
        retry_failed,
        || {
            // SAFETY: `device` and `cache` are live; `GpuInner::drop` joins
            // `stagecraft-pso` before destroying either.
            unsafe { device.get_pipeline_cache_data(cache) }.ok()
        },
        |data| super::device::write_cache_file(path, data),
    );
    if flushed {
        tracing::debug!(
            path = %path.display(),
            "Stagecraft persisted Vulkan pipeline cache"
        );
    }
    flushed
}

fn compile_thread(shared: &Shared, builder: &Builder) {
    let started = std::time::Instant::now();
    // Pipelines built ahead of need, until the backlog first runs out.
    let mut ahead = Some(0u32);
    loop {
        let mut queue = lock(&shared.queue);
        let work = loop {
            if queue.stop {
                return;
            }
            if let Some(key) = queue.urgent.pop_front() {
                break WorkItem::Graphics { key, urgent: true };
            }
            if let Some(item) = queue.backlog.pop_front() {
                match item {
                    BacklogItem::Graphics(key) => {
                        break WorkItem::Graphics { key, urgent: false };
                    }
                    BacklogItem::Compute(task) => {
                        queue.compiling_compute = true;
                        break WorkItem::Compute(task);
                    }
                }
            }
            if let Some(built) = ahead.take()
                && built > 0
            {
                tracing::info!(
                    built,
                    ms = started.elapsed().as_millis() as u64,
                    "Stagecraft built startup pipelines"
                );
            }
            // Idle: what this session added to the list survives a crash.
            let unsaved = shared.list.is_some() && {
                let slots = lock(&shared.slots);
                slots.listed.len() > slots.saved
            };
            if unsaved {
                drop(queue);
                save_list(shared);
                queue = lock(&shared.queue);
                continue;
            }
            // Idle: persist the Vulkan pipeline cache so a crash or hard reboot
            // keeps everything compiled so far.
            let flush_cache = shared.cache_path.is_some()
                && builder.cache != vk::PipelineCache::null()
                && shared.cache.has_unattempted_changes();
            if flush_cache {
                drop(queue);
                flush_pipeline_cache(shared, &builder.device, builder.cache, false);
                queue = lock(&shared.queue);
                continue;
            }
            queue = shared
                .wake
                .wait(queue)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        };
        drop(queue);
        match work {
            WorkItem::Compute(task) => {
                let start = std::time::Instant::now();
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::device::get_or_build_compute_pipeline(
                        &builder.device,
                        builder.cache,
                        &task.slot,
                        task.layout,
                        task.module,
                        task.specialization_flags,
                        task.label,
                    )
                }))
                .unwrap_or_else(|_| Err("Stagecraft compute pipeline compile panicked".into()));
                match built {
                    Ok((_, true)) => {
                        shared.cache.mark_compiled();
                        tracing::debug!(
                            pipeline = task.label,
                            ms = start.elapsed().as_secs_f64() * 1e3,
                            "Stagecraft precompiled a compute pipeline"
                        );
                        if let Some(built) = &mut ahead {
                            *built += 1;
                        }
                    }
                    Ok((_, false)) => {}
                    Err(error) => {
                        tracing::warn!(
                            pipeline = task.label,
                            %error,
                            "Stagecraft could not precompile a compute pipeline"
                        );
                    }
                }
                lock(&shared.queue).compiling_compute = false;
            }
            WorkItem::Graphics { key, urgent } => {
                // A frame's request is claimed already; a backlog entry is claimed
                // here unless a frame got to it first.
                if !urgent {
                    let mut slots = lock(&shared.slots);
                    if slots.map.contains_key(&key) {
                        continue;
                    }
                    slots.map.insert(
                        key,
                        Slot {
                            state: State::Compiling,
                            listed: false,
                        },
                    );
                }
                let start = std::time::Instant::now();
                let built =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| builder.build(key)))
                        .unwrap_or_else(|_| Err("Stagecraft pipeline compile panicked".into()));
                let state = match built {
                    Ok(pipeline) => {
                        shared.cache.mark_compiled();
                        tracing::debug!(
                            program = key.program.name(),
                            features = format_args!("{:#x}", key.features),
                            urgent,
                            ms = start.elapsed().as_secs_f64() * 1e3,
                            "Stagecraft built a pipeline"
                        );
                        if !urgent && let Some(built) = &mut ahead {
                            *built += 1;
                        }
                        State::Ready(pipeline)
                    }
                    Err(error) => {
                        tracing::warn!(?key, %error, "Stagecraft could not build a pipeline");
                        State::Failed
                    }
                };
                if let Some(slot) = lock(&shared.slots).map.get_mut(&key) {
                    slot.state = state;
                }
                shared.settled.notify_all();
            }
        }
    }
}

/// Writes this session's pipelines, first use first, then the last saved
/// list's others, up to `LIST_MAX`.
fn save_list(shared: &Shared) {
    let Some(list) = &shared.list else {
        return;
    };
    let mut entries = Vec::new();
    {
        let conversions = lock(&shared.conversions);
        let mut slots = lock(&shared.slots);
        for key in &slots.listed {
            let failed = slots
                .map
                .get(key)
                .is_none_or(|slot| matches!(slot.state, State::Failed));
            let conversion = conversions
                .iter()
                .find(|(layout, _)| *layout == key.layout)
                .map(|&(_, conversion)| conversion);
            if !failed && (conversion.is_some() || list.layouts.contains(&key.layout)) {
                entries.push(Entry {
                    program: key.program,
                    format: key.format,
                    features: key.features,
                    conversion,
                });
            }
        }
        slots.saved = slots.listed.len();
    }
    let mut seen: HashSet<Entry> = entries.iter().copied().collect();
    if list.previous.is_empty() {
        // If reading the list failed at startup (for example, an encrypted
        // home was still locked with ENOKEY), re-read whatever is on disk now
        // so this session appends instead of clobbering earlier sessions.
        match read_list_checked(&list.path) {
            ReadListOutcome::Loaded(on_disk) => {
                entries.extend(on_disk.into_iter().filter(|entry| seen.insert(*entry)));
            }
            ReadListOutcome::Missing => {}
            ReadListOutcome::Unreadable => return,
        }
    } else {
        entries.extend(
            list.previous
                .iter()
                .filter(|entry| seen.insert(**entry))
                .copied(),
        );
    }
    if entries.is_empty() {
        return;
    }
    entries.truncate(LIST_MAX);
    let mut text = String::with_capacity(32 * (entries.len() + 1));
    text.push_str(LIST_HEADER);
    text.push('\n');
    for entry in &entries {
        text.push_str(&format!(
            "{} {} {:#x}",
            entry.program.name(),
            entry.format.as_raw(),
            entry.features
        ));
        if let Some(conversion) = &entry.conversion {
            text.push(' ');
            text.push_str(&conversion_name(conversion));
        }
        text.push('\n');
    }
    super::device::write_cache_file(&list.path, text.as_bytes());
}

/// A conversion as the list writes it: format, matrix, range, swapped
/// chroma, chroma sites and filter, by their Vulkan values.
fn conversion_name(key: &YcbcrKey) -> String {
    format!(
        "{}.{}.{}.{}.{}.{}.{}",
        key.format.as_raw(),
        key.model.as_raw(),
        key.range.as_raw(),
        u8::from(key.swapped),
        key.x_offset.as_raw(),
        key.y_offset.as_raw(),
        key.filter.as_raw(),
    )
}

/// The conversion `conversion_name` wrote; None when a value is not one
/// Stagecraft makes.
fn parse_conversion(text: &str) -> Option<YcbcrKey> {
    let mut values = text.split('.').map(|value| value.parse::<i32>().ok());
    let mut next = |known: &[i32]| values.next()?.filter(|value| known.contains(value));
    let key = YcbcrKey {
        format: vk::Format::from_raw(next(&[
            vk::Format::G8_B8R8_2PLANE_420_UNORM.as_raw(),
            vk::Format::G8_B8R8_2PLANE_422_UNORM.as_raw(),
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16.as_raw(),
            vk::Format::G8_B8_R8_3PLANE_420_UNORM.as_raw(),
        ])?),
        model: vk::SamplerYcbcrModelConversion::from_raw(next(&[
            vk::SamplerYcbcrModelConversion::YCBCR_601.as_raw(),
            vk::SamplerYcbcrModelConversion::YCBCR_709.as_raw(),
            vk::SamplerYcbcrModelConversion::YCBCR_2020.as_raw(),
        ])?),
        range: vk::SamplerYcbcrRange::from_raw(next(&[0, 1])?),
        swapped: next(&[0, 1])? == 1,
        x_offset: vk::ChromaLocation::from_raw(next(&[0, 1])?),
        y_offset: vk::ChromaLocation::from_raw(next(&[0, 1])?),
        filter: vk::Filter::from_raw(next(&[0, 1])?),
    };
    values.next().is_none().then_some(key)
}

/// The conversions the list at `path` samples through, first use first.
pub(super) fn listed_conversions(path: &std::path::Path) -> Vec<YcbcrKey> {
    let mut keys = Vec::new();
    for key in read_list(path).iter().filter_map(|entry| entry.conversion) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

enum ReadListOutcome {
    Loaded(Vec<Entry>),
    Missing,
    Unreadable,
}

fn read_list_checked(path: &std::path::Path) -> ReadListOutcome {
    match std::fs::read_to_string(path) {
        Ok(text) => ReadListOutcome::Loaded(parse_list(&text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ReadListOutcome::Missing,
        Err(_) => ReadListOutcome::Unreadable,
    }
}

/// The list at `path`; empty when it is missing, from another version or
/// unreadable. Lines it does not understand are left out.
fn read_list(path: &std::path::Path) -> Vec<Entry> {
    match read_list_checked(path) {
        ReadListOutcome::Loaded(entries) => entries,
        ReadListOutcome::Missing | ReadListOutcome::Unreadable => Vec::new(),
    }
}

fn parse_list(text: &str) -> Vec<Entry> {
    let mut lines = text.lines();
    if lines.next() != Some(LIST_HEADER) {
        return Vec::new();
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in lines {
        let mut fields = line.split_ascii_whitespace();
        let (Some(name), Some(format), Some(features), conversion, None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let conversion = match conversion.map(parse_conversion) {
            None => None,
            Some(Some(conversion)) => Some(conversion),
            Some(None) => continue,
        };
        let Some(program) = Program::ALL.into_iter().find(|p| p.name() == name) else {
            continue;
        };
        // Core formats only: none other is a target.
        let Ok(format @ 1..=184) = format.parse::<i32>() else {
            continue;
        };
        let Some(features) = features
            .strip_prefix("0x")
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        else {
            continue;
        };
        let mask = program.feature_mask();
        if features != FEATURES_ALL && (mask == 0 || features & !mask != 0 || features == mask) {
            continue;
        }
        let entry = Entry {
            program,
            format: vk::Format::from_raw(format),
            features,
            conversion,
        };
        if !entries.contains(&entry) && entries.len() < LIST_MAX {
            entries.push(entry);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video_conversion() -> YcbcrKey {
        YcbcrKey {
            format: vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
            model: vk::SamplerYcbcrModelConversion::YCBCR_2020,
            range: vk::SamplerYcbcrRange::ITU_NARROW,
            swapped: false,
            x_offset: vk::ChromaLocation::COSITED_EVEN,
            y_offset: vk::ChromaLocation::MIDPOINT,
            filter: vk::Filter::LINEAR,
        }
    }

    #[test]
    fn a_listed_conversion_reads_as_it_was_written() {
        let key = video_conversion();
        assert_eq!(parse_conversion(&conversion_name(&key)), Some(key));
        // An RGB format, an unknown matrix, a value too few and one too many.
        for text in [
            "44.4.1.0.0.1.1",
            "1000156003.9.1.0.0.1.1",
            "1000156003.4.1.0.0.1",
            "1000156003.4.1.0.0.1.1.0",
        ] {
            assert_eq!(parse_conversion(text), None, "{text}");
        }
    }

    #[test]
    fn the_list_reads_what_it_wrote_and_skips_the_rest() {
        let compose = Program::Compose.feature_mask();
        assert_ne!(compose, 0);
        let text = format!(
            "{LIST_HEADER}\n\
             Compose 44 0xffffffff\n\
             Compose 44 {:#x}\n\
             Compose 44 0x5\n\
             Glass 37 0x200\n\
             Glass 37 0x200\n\
             Shape 44 0x5\n\
             Compose 44 {:#x}\n\
             Compose 44 0x80000000\n\
             Nothing 44 0xffffffff\n\
             Compose 1000156000 0xffffffff\n\
             Compose 44\n\
             Compose 44 5\n",
            compose & !super::super::record::FEATURE_STRIP,
            compose,
        );
        let entries = parse_list(&text);
        let entry = |program, format, features| Entry {
            program,
            format: vk::Format::from_raw(format),
            features,
            conversion: None,
        };
        assert_eq!(
            entries,
            [
                entry(Program::Compose, 44, FEATURES_ALL),
                entry(
                    Program::Compose,
                    44,
                    compose & !super::super::record::FEATURE_STRIP
                ),
                entry(Program::Compose, 44, 0x5),
                entry(Program::Glass, 37, 0x200),
            ]
        );
        assert!(parse_list("stagecraft-pipelines 0\nCompose 44 0xffffffff\n").is_empty());
    }

    /// This session's pipelines come first, in the order they were first
    /// drawn with, then the last list's others, with the YCbCr conversion
    /// they sample through; one that could not be built and one on a layout
    /// the list has no name for are left out.
    #[test]
    fn the_list_saves_this_session_first() {
        use ash::vk::Handle;
        let path = std::env::temp_dir().join(format!(
            "stagecraft-pipelines-test-{}.txt",
            std::process::id()
        ));
        let shared = vk::PipelineLayout::from_raw(1);
        let conversion = vk::PipelineLayout::from_raw(2);
        let mixed = vk::PipelineLayout::from_raw(3);
        let video = video_conversion();
        let format = vk::Format::B8G8R8A8_UNORM;
        let entry = |program, features| Entry {
            program,
            format,
            features,
            conversion: None,
        };
        let key = |program, features, layout| PipelineKey {
            program,
            format,
            layout,
            features,
        };
        let state = Shared {
            slots: Mutex::default(),
            settled: Condvar::new(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            cache: CacheFlushState::new(),
            cache_path: None,
            conversions: Mutex::new(vec![(conversion, video)]),
            list: Some(UsedList {
                path: path.clone(),
                layouts: [shared, vk::PipelineLayout::null()],
                previous: vec![
                    entry(Program::Shape, FEATURES_ALL),
                    entry(Program::Compose, 0x5),
                ],
            }),
        };
        {
            let mut slots = lock(&state.slots);
            let ready = State::Ready(vk::Pipeline::from_raw(9));
            for (key, state) in [
                (key(Program::Compose, 0x5, shared), ready),
                (key(Program::Glass, FEATURES_ALL, shared), ready),
                (key(Program::Compose, FEATURES_ALL, conversion), ready),
                (key(Program::Compose, FEATURES_ALL, mixed), ready),
                (key(Program::Glass, 0x200, shared), State::Failed),
            ] {
                slots.map.insert(
                    key,
                    Slot {
                        state,
                        listed: false,
                    },
                );
                slots.list(key);
            }
        }
        save_list(&state);
        let saved = read_list(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            saved,
            [
                entry(Program::Compose, 0x5),
                entry(Program::Glass, FEATURES_ALL),
                Entry {
                    conversion: Some(video),
                    ..entry(Program::Compose, FEATURES_ALL)
                },
                entry(Program::Shape, FEATURES_ALL),
            ]
        );
        let slots = lock(&state.slots);
        assert_eq!(slots.saved, slots.listed.len());
    }

    #[test]
    fn save_list_merges_existing_on_disk_entries_when_startup_previous_was_empty() {
        use ash::vk::Handle;
        let path = std::env::temp_dir().join(format!(
            "stagecraft-pipelines-merge-test-{}.txt",
            std::process::id()
        ));
        let shared = vk::PipelineLayout::from_raw(1);
        let format = vk::Format::B8G8R8A8_UNORM;
        let entry = |program, features| Entry {
            program,
            format,
            features,
            conversion: None,
        };
        let key = |program, features| PipelineKey {
            program,
            format,
            layout: shared,
            features,
        };

        // Pre-populate disk as an earlier session would have left it.
        let earlier = format!(
            "{LIST_HEADER}\n\
             Shape {} {:#x}\n\
             Compose {} 0x5\n",
            format.as_raw(),
            FEATURES_ALL,
            format.as_raw(),
        );
        std::fs::write(&path, earlier).unwrap();

        // Simulate a session whose startup read failed (empty `previous`).
        let state = Shared {
            slots: Mutex::default(),
            settled: Condvar::new(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            cache: CacheFlushState::new(),
            cache_path: None,
            conversions: Mutex::default(),
            list: Some(UsedList {
                path: path.clone(),
                layouts: [shared, vk::PipelineLayout::null()],
                previous: Vec::new(),
            }),
        };
        {
            let mut slots = lock(&state.slots);
            let ready = State::Ready(vk::Pipeline::from_raw(9));
            for k in [key(Program::Glass, FEATURES_ALL), key(Program::Compose, 0x5)] {
                slots.map.insert(
                    k,
                    Slot {
                        state: ready,
                        listed: false,
                    },
                );
                slots.list(k);
            }
        }
        save_list(&state);
        let saved = read_list(&path);
        assert_eq!(
            saved,
            [
                entry(Program::Glass, FEATURES_ALL),
                entry(Program::Compose, 0x5),
                entry(Program::Shape, FEATURES_ALL),
            ]
        );

        // Saving with no session entries must also keep existing on-disk entries intact.
        let empty_session = Shared {
            slots: Mutex::default(),
            settled: Condvar::new(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            cache: CacheFlushState::new(),
            cache_path: None,
            conversions: Mutex::default(),
            list: Some(UsedList {
                path: path.clone(),
                layouts: [shared, vk::PipelineLayout::null()],
                previous: Vec::new(),
            }),
        };
        save_list(&empty_session);
        assert_eq!(read_list(&path), saved);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn cache_flush_state_flushes_only_when_dirty_and_retries_failures_on_drop() {
        let state = CacheFlushState::new();
        let mut reads = 0usize;
        let mut writes = 0usize;

        assert!(!state.has_unattempted_changes());
        assert!(!state.flush_with(
            false,
            || {
                reads += 1;
                Some(vec![1, 2, 3])
            },
            |_| {
                writes += 1;
                true
            }
        ));
        assert_eq!((reads, writes), (0, 0));

        // Compiling marks dirty; idle flush writes once and clears dirty state.
        state.mark_compiled();
        assert!(state.has_unattempted_changes());
        assert!(state.flush_with(
            false,
            || {
                reads += 1;
                Some(vec![1, 2, 3])
            },
            |_| {
                writes += 1;
                true
            }
        ));
        assert_eq!((reads, writes), (1, 1));
        assert!(!state.has_unattempted_changes());

        // Neither idle nor drop rewrites when nothing new was compiled.
        assert!(!state.flush_with(false, || Some(vec![1]), |_| true));
        assert!(!state.flush_with(true, || Some(vec![1]), |_| true));

        // Failed idle write stops idle spinning, but drop flush retries and succeeds.
        state.mark_compiled();
        assert!(!state.flush_with(
            false,
            || {
                reads += 1;
                Some(vec![4, 5])
            },
            |_| {
                writes += 1;
                false
            }
        ));
        assert_eq!((reads, writes), (2, 2));
        assert!(!state.has_unattempted_changes());
        assert!(state.flush_with(
            true,
            || {
                reads += 1;
                Some(vec![4, 5])
            },
            |_| {
                writes += 1;
                true
            }
        ));
        assert_eq!((reads, writes), (3, 3));
        assert!(!state.flush_with(true, || Some(vec![4, 5]), |_| true));

        // A compile racing with an active flush keeps dirty state set for another flush.
        state.mark_compiled();
        assert!(state.flush_with(
            false,
            || Some(vec![6]),
            |_| {
                state.mark_compiled();
                true
            }
        ));
        assert!(state.has_unattempted_changes());
    }

    #[test]
    fn backlog_places_compute_warmups_after_unspecialized_and_before_specialized() {
        use ash::vk::Handle;
        let shared = vk::PipelineLayout::from_raw(1);
        let bindless = vk::PipelineLayout::from_raw(2);
        let format = vk::Format::B8G8R8A8_UNORM;
        let previous = [
            Entry {
                program: Program::Compose,
                format,
                features: 0x5,
                conversion: None,
            },
            Entry {
                program: Program::Glass,
                format,
                features: FEATURES_ALL,
                conversion: None,
            },
            Entry {
                program: Program::Glass,
                format,
                features: 0x200,
                conversion: None,
            },
            // Its conversion was not made on this device.
            Entry {
                program: Program::Glass,
                format,
                features: FEATURES_ALL,
                conversion: Some(video_conversion()),
            },
        ];
        let warmups = vec![
            ComputeWarmup {
                slot: Arc::new(Mutex::new(vk::Pipeline::null())),
                layout: vk::PipelineLayout::from_raw(10),
                module: vk::ShaderModule::from_raw(11),
                specialization_flags: Some(0),
                label: "frost compute pipeline",
            },
            ComputeWarmup {
                slot: Arc::new(Mutex::new(vk::Pipeline::null())),
                layout: vk::PipelineLayout::from_raw(12),
                module: vk::ShaderModule::from_raw(13),
                specialization_flags: None,
                label: "backdrop sample pipeline",
            },
        ];
        let backlog = build_backlog(&previous, [shared, bindless], &[], warmups);
        let labels: Vec<&str> = backlog
            .iter()
            .map(|item| match item {
                BacklogItem::Graphics(key) if key.features == FEATURES_ALL => "unspecialized",
                BacklogItem::Graphics(_) => "specialized",
                BacklogItem::Compute(task) => task.label,
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                "unspecialized",
                "frost compute pipeline",
                "backdrop sample pipeline",
                "specialized",
                "specialized",
            ]
        );
    }

    /// Each specialized program's `feature_mask` holds every bit its
    /// fragment shader reads: a bit it reads but the mask lacks would be
    /// specialized away under draws that need it. Freezes `kFeatures` with
    /// each bit cleared in turn and compares the optimized programs. Needs
    /// `spirv-opt` (SPIRV-Tools); after a shader edit run
    /// `cargo test -p denial-stagecraft feature_masks -- --ignored`.
    #[test]
    #[ignore = "needs spirv-opt"]
    fn feature_masks_match_the_shaders() {
        let dir = std::env::temp_dir().join(format!("stagecraft-masks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch folder");
        let optimized = |source: &std::path::Path, features: u32| {
            let out = dir.join(format!("{features:x}.spv"));
            let status = std::process::Command::new("spirv-opt")
                .arg("--set-spec-const-default-value")
                .arg(format!("0:{features}"))
                .args([
                    "--freeze-spec-const",
                    "--fold-spec-const-op-composite",
                    "-O",
                ])
                .arg("--strip-debug")
                .arg(source)
                .arg("-o")
                .arg(&out)
                .status()
                .expect("spirv-opt");
            assert!(status.success(), "spirv-opt failed");
            std::fs::read(out).expect("optimized program")
        };
        for program in Program::ALL {
            let mask = program.feature_mask();
            if mask == 0 {
                continue;
            }
            let source = dir.join("program.spv");
            std::fs::write(&source, program.fragment_spirv()).expect("program");
            let all = optimized(&source, FEATURES_ALL);
            let read = (0..32)
                .map(|bit| 1u32 << bit)
                .filter(|&bit| optimized(&source, FEATURES_ALL & !bit) != all)
                .fold(0, |read, bit| read | bit);
            assert_eq!(
                read, mask,
                "{program:?} reads {read:#x}, its mask is {mask:#x}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
