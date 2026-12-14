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
//! Every pipeline is created against the device's one `VkPipelineCache`,
//! which Vulkan synchronizes internally (it is not created
//! `EXTERNALLY_SYNCHRONIZED`), so both threads use it without a merge.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use ash::vk;

use super::device::Program;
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

enum State {
    Ready(vk::Pipeline),
    Compiling,
    /// The compile thread could not build it. A specialized set stays on
    /// the unspecialized pipeline; an unspecialized one is tried again
    /// where it is needed.
    Failed,
}

#[derive(Default)]
struct Slots {
    map: HashMap<PipelineKey, State>,
}

impl Slots {
    /// `key`'s pipeline when it is built.
    fn ready(&self, key: PipelineKey) -> Option<vk::Pipeline> {
        match self.map.get(&key)? {
            State::Ready(pipeline) => Some(*pipeline),
            State::Compiling | State::Failed => None,
        }
    }
}

#[derive(Default)]
struct Queue {
    /// Feature sets frames asked for, drawn unspecialized until built.
    urgent: VecDeque<PipelineKey>,
    stop: bool,
}

struct Shared {
    slots: Mutex<Slots>,
    /// Signalled whenever a slot leaves `Compiling`.
    settled: Condvar,
    queue: Mutex<Queue>,
    /// Signalled when the queue gains work or stops.
    wake: Condvar,
    /// Some pipeline was compiled, so the pipeline cache changed.
    compiled: AtomicBool,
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
                compiled: AtomicBool::new(false),
            }),
            builder: None,
            worker: None,
            specialize: AtomicBool::new(false),
        }
    }

    /// Starts the compile thread.
    pub(super) fn start(&mut self, builder: Builder) {
        let shared = Arc::new(Shared {
            slots: Mutex::default(),
            settled: Condvar::new(),
            queue: Mutex::default(),
            wake: Condvar::new(),
            compiled: AtomicBool::new(false),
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
        tracing::debug!(unspecialized, "Stagecraft pipeline compile thread started");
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
            if !matches!(slots.map.get(&key), Some(State::Compiling)) {
                break;
            }
            slots = shared
                .settled
                .wait(slots)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        slots.map.insert(key, State::Compiling);
        drop(slots);
        let built = match &self.builder {
            Some(builder) => builder.build(key),
            None => Err("Stagecraft pipeline before the device was made".into()),
        };
        let mut slots = lock(&shared.slots);
        match built {
            Ok(pipeline) => {
                shared.compiled.store(true, Ordering::Release);
                slots.map.insert(key, State::Ready(pipeline));
            }
            Err(_) => {
                slots.map.remove(&key);
            }
        }
        drop(slots);
        shared.settled.notify_all();
        built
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
        slots.map.insert(key, State::Compiling);
        drop(slots);
        lock(&shared.queue).urgent.push_back(key);
        shared.wake.notify_one();
        None
    }

    /// Whether any pipeline was compiled, so the pipeline cache changed.
    pub(super) fn compiled(&self) -> bool {
        self.shared.compiled.load(Ordering::Acquire)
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

    /// Every built pipeline, for its destruction with the device; after
    /// `stop`.
    pub(super) fn drain(&mut self) -> Vec<vk::Pipeline> {
        debug_assert!(self.worker.is_none());
        lock(&self.shared.slots)
            .map
            .drain()
            .filter_map(|(_, state)| match state {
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
            .filter(|(key, state)| key.features != FEATURES_ALL && matches!(state, State::Ready(_)))
            .count()
    }

    /// Waits until the compile thread has nothing left to build. Tests only.
    #[cfg(test)]
    pub(super) fn wait_idle(&self) {
        loop {
            {
                let queue = lock(&self.shared.queue);
                let slots = lock(&self.shared.slots);
                let compiling = slots
                    .map
                    .values()
                    .any(|state| matches!(state, State::Compiling));
                if queue.urgent.is_empty() && !compiling {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn compile_thread(shared: &Shared, builder: &Builder) {
    loop {
        let mut queue = lock(&shared.queue);
        let key = loop {
            if queue.stop {
                return;
            }
            if let Some(key) = queue.urgent.pop_front() {
                break key;
            }
            queue = shared
                .wake
                .wait(queue)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        };
        drop(queue);
        // The frame that asked for it claimed it.
        let start = std::time::Instant::now();
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| builder.build(key)))
            .unwrap_or_else(|_| Err("Stagecraft pipeline compile panicked".into()));
        let state = match built {
            Ok(pipeline) => {
                shared.compiled.store(true, Ordering::Release);
                tracing::debug!(
                    program = ?key.program,
                    features = format_args!("{:#x}", key.features),
                    ms = start.elapsed().as_secs_f64() * 1e3,
                    "Stagecraft built a pipeline"
                );
                State::Ready(pipeline)
            }
            Err(error) => {
                tracing::warn!(?key, %error, "Stagecraft could not build a pipeline");
                State::Failed
            }
        };
        lock(&shared.slots).map.insert(key, state);
        shared.settled.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
