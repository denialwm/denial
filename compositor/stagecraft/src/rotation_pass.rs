//! The Vulkan side of an output rotation: copies of the frame shown before
//! it (the snapshot) and of the frame just composed (the live layer), and
//! one draw that turns and fades both over black into the output buffer.
//!
//! It runs only while an output turns, after the frame's own submission on
//! the same queue. Its objects are made on the first rotation and kept.

use super::*;

/// Submissions that may be in flight at once: a frame per output buffer.
const SLOTS: usize = 3;

const VERT_SPV: &[u8] = include_bytes!("shaders/rotation_layers.vert.spv");
const FRAG_SPV: &[u8] = include_bytes!("shaders/rotation_layers.frag.spv");

/// One layer's map from a buffer position (`gl_FragCoord`) to its texture
/// coordinate, `[u row, v row]` each `[x, y, 1]`, and its opacity.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayerMap {
    pub uv: [[f32; 3]; 2],
    pub opacity: f32,
}

/// What one rotation frame copies and draws.
pub(crate) struct RotationDraw<'a> {
    pub(crate) target: &'a Arc<Image>,
    /// The buffer the output showed when the rotation began and the image
    /// it is copied into, on the rotation's first frame.
    pub(crate) snapshot_copy: Option<(&'a Arc<Image>, &'a Arc<Image>)>,
    pub(crate) snapshot: &'a Arc<Image>,
    /// The image the frame just composed is copied into; `None` while the
    /// live layer is not shown.
    pub(crate) live: Option<&'a Arc<Image>>,
    pub(crate) live_map: LayerMap,
    pub(crate) snapshot_map: LayerMap,
    /// What drew the frame when the composer did not (a GLES fence).
    pub(crate) wait: Option<OwnedFd>,
}

struct Slot {
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    /// Takes `RotationDraw::wait` for the submission.
    wait: vk::Semaphore,
    signal: vk::Semaphore,
    in_flight: bool,
    /// The images its submission reads or writes, until its fence signals.
    keep: Vec<Arc<Image>>,
}

pub(crate) struct RotationPass {
    gpu: Arc<GpuInner>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    vertex: vk::ShaderModule,
    fragment: vk::ShaderModule,
    pipelines: FastHashMap<vk::Format, vk::Pipeline>,
    slots: Vec<Slot>,
    next: usize,
}

fn spirv(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

impl RotationPass {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self> {
        let gpu = Arc::clone(&gpu.0);
        let mut pass = Self {
            gpu,
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            vertex: vk::ShaderModule::null(),
            fragment: vk::ShaderModule::null(),
            pipelines: FastHashMap::default(),
            slots: Vec::with_capacity(SLOTS),
            next: 0,
        };
        // On failure, Drop destroys whatever was made.
        pass.create_objects()?;
        Ok(pass)
    }

    fn create_objects(&mut self) -> Result<()> {
        let d = &self.gpu.device;
        let bindings = [0, 1].map(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        });
        // SAFETY: valid create infos on the live device; Drop destroys them.
        unsafe {
            self.set_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                        .bindings(&bindings),
                    None,
                )
                .map_err(|e| vk_error("rotation set layout", e))?;
            let sets = [self.set_layout];
            let constants = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                .size(std::mem::size_of::<[[f32; 4]; 4]>() as u32)];
            self.layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&sets)
                        .push_constant_ranges(&constants),
                    None,
                )
                .map_err(|e| vk_error("rotation pipeline layout", e))?;
            self.vertex = d
                .create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&spirv(VERT_SPV)),
                    None,
                )
                .map_err(|e| vk_error("rotation vertex shader", e))?;
            self.fragment = d
                .create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&spirv(FRAG_SPV)),
                    None,
                )
                .map_err(|e| vk_error("rotation fragment shader", e))?;
        }
        Ok(())
    }

    fn pipeline(&mut self, format: vk::Format) -> Result<vk::Pipeline> {
        if let Some(&pipeline) = self.pipelines.get(&format) {
            return Ok(pipeline);
        }
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(self.vertex)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(self.fragment)
                .name(c"main"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        // The draw covers every pixel and writes it whole.
        let blend = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(false)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let formats = [format];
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
            .layout(self.layout)
            .push_next(&mut rendering);
        // SAFETY: valid create info; the pipeline is destroyed in Drop.
        let pipeline = unsafe {
            self.gpu
                .device
                .create_graphics_pipelines(self.gpu.pipeline_cache, &[create], None)
        }
        .map_err(|(_, e)| vk_error("rotation pipeline", e))?[0];
        self.pipelines.insert(format, pipeline);
        Ok(pipeline)
    }

    /// An idle slot: the next one, once its last submission completed.
    fn slot(&mut self) -> Result<usize> {
        if self.slots.len() < SLOTS {
            let d = &self.gpu.device;
            let mut slot = Slot {
                pool: vk::CommandPool::null(),
                command: vk::CommandBuffer::null(),
                fence: vk::Fence::null(),
                wait: vk::Semaphore::null(),
                signal: vk::Semaphore::null(),
                in_flight: false,
                keep: Vec::new(),
            };
            // SAFETY: allocations on the live device, destroyed with the
            // slot (Drop) or right here on failure.
            let made = unsafe {
                (|| -> Result<()> {
                    slot.pool = d
                        .create_command_pool(
                            &vk::CommandPoolCreateInfo::default()
                                .flags(vk::CommandPoolCreateFlags::TRANSIENT)
                                .queue_family_index(self.gpu.family),
                            None,
                        )
                        .map_err(|e| vk_error("rotation command pool", e))?;
                    slot.command = d
                        .allocate_command_buffers(
                            &vk::CommandBufferAllocateInfo::default()
                                .command_pool(slot.pool)
                                .level(vk::CommandBufferLevel::PRIMARY)
                                .command_buffer_count(1),
                        )
                        .map_err(|e| vk_error("rotation command buffer", e))?[0];
                    slot.fence = d
                        .create_fence(&vk::FenceCreateInfo::default(), None)
                        .map_err(|e| vk_error("rotation fence", e))?;
                    slot.wait = d
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                        .map_err(|e| vk_error("rotation wait semaphore", e))?;
                    slot.signal = export_semaphore(d)?;
                    Ok(())
                })()
            };
            if let Err(error) = made {
                // SAFETY: nothing uses them; Vulkan ignores null handles.
                unsafe { destroy_slot(d, &slot) };
                return Err(error);
            }
            self.slots.push(slot);
            return Ok(self.slots.len() - 1);
        }
        let index = self.next;
        self.next = (self.next + 1) % SLOTS;
        let d = &self.gpu.device;
        let slot = &mut self.slots[index];
        if slot.in_flight {
            // SAFETY: the fence belongs to a submission of this slot.
            unsafe { d.wait_for_fences(&[slot.fence], true, u64::MAX) }
                .map_err(|e| vk_error("rotation fence wait", e))?;
            slot.in_flight = false;
        }
        slot.keep.clear();
        // SAFETY: the slot's submission completed.
        unsafe {
            d.reset_fences(&[slot.fence])
                .map_err(|e| vk_error("reset rotation fence", e))?;
            d.reset_command_pool(slot.pool, vk::CommandPoolResetFlags::empty())
                .map_err(|e| vk_error("reset rotation command pool", e))?;
            if slot.signal == vk::Semaphore::null() {
                slot.signal = export_semaphore(d)?;
            }
        }
        Ok(index)
    }

    /// Records and submits `draw` after everything submitted on the queue
    /// before. The completion of its submission, when it exports one.
    pub(crate) fn draw(&mut self, draw: RotationDraw<'_>) -> Result<Option<OwnedFd>> {
        let target = draw.target;
        let pipeline = self.pipeline(target.format)?;
        let index = self.slot()?;
        let gpu = Arc::clone(&self.gpu);
        let d = &gpu.device;
        let family = gpu.family;
        let foreign = vk::QUEUE_FAMILY_FOREIGN_EXT;
        let slot = &mut self.slots[index];
        let command = slot.command;
        let (width, height) = target.size;
        // A buffer of the output's swapchain, as the composer leaves them:
        // GENERAL, owned by FOREIGN. Intra-queue ordering after earlier writes
        // is carried by `prior_target_work_barrier` alongside `before`, since
        // `FOREIGN -> family` acquires ignore `src_stage_mask`.
        let take_for_copy = |image: vk::Image| {
            image_barrier(image, vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL)
                .src_queue_family_index(foreign)
                .dst_queue_family_index(family)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
        };
        // A layer image is written whole by its copy; its last reads were
        // an earlier rotation draw's.
        let to_copy_into = |image: vk::Image| {
            image_barrier(
                image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            )
            .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        };
        let to_sampled = |image: vk::Image| {
            image_barrier(
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            )
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
        };
        let whole = vk::ImageCopy::default()
            .src_subresource(color_layers())
            .dst_subresource(color_layers())
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            });
        let mut before = Vec::with_capacity(4);
        let mut after = Vec::with_capacity(4);
        if let Some((shown, snapshot)) = draw.snapshot_copy {
            before.push(take_for_copy(shown.image));
            before.push(to_copy_into(snapshot.image));
            after.push(
                image_barrier(
                    shown.image,
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::GENERAL,
                )
                .src_queue_family_index(family)
                .dst_queue_family_index(foreign)
                .src_stage_mask(vk::PipelineStageFlags2::COPY),
            );
            after.push(to_sampled(snapshot.image));
        }
        if let Some(live) = draw.live {
            before.push(take_for_copy(target.image));
            before.push(to_copy_into(live.image));
            after.push(to_sampled(live.image));
        }
        // The draw writes every pixel of the target: what it held is not
        // kept, only ordered after the copy that read it or, without one,
        // after every earlier write on the queue.
        let target_to_draw = image_barrier(
            target.image,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        )
        .src_stage_mask(
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                | vk::PipelineStageFlags2::COPY
                | vk::PipelineStageFlags2::FRAGMENT_SHADER
                | vk::PipelineStageFlags2::COMPUTE_SHADER,
        )
        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE);
        after.push(target_to_draw);
        let release_target = [image_barrier(
            target.image,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::GENERAL,
        )
        .src_queue_family_index(family)
        .dst_queue_family_index(foreign)
        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)];
        let live_image = draw.live.unwrap_or(draw.snapshot);
        let sampled = |image: &Image| {
            [vk::DescriptorImageInfo::default()
                .sampler(gpu.samplers[1])
                .image_view(image.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
        };
        let live_info = sampled(live_image);
        let snapshot_info = sampled(draw.snapshot);
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&live_info),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&snapshot_info),
        ];
        let constants = pack(
            if draw.live.is_some() {
                draw.live_map
            } else {
                LayerMap::default()
            },
            draw.snapshot_map,
            (width, height),
        );
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width, height },
        };
        // SAFETY: the slot's command buffer is idle and reset; every image
        // is retained in `keep` until the slot's fence signals.
        unsafe {
            d.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_error("begin rotation", e))?;
            if !before.is_empty() {
                let prior_work = [prior_target_work_barrier(
                    vk::PipelineStageFlags2::COPY,
                    vk::AccessFlags2::TRANSFER_READ,
                )];
                d.cmd_pipeline_barrier2(
                    command,
                    &vk::DependencyInfo::default()
                        .memory_barriers(&prior_work)
                        .image_memory_barriers(&before),
                );
            }
            if let Some((shown, snapshot)) = draw.snapshot_copy {
                d.cmd_copy_image(
                    command,
                    shown.image,
                    vk::ImageLayout::GENERAL,
                    snapshot.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[whole],
                );
            }
            if let Some(live) = draw.live {
                d.cmd_copy_image(
                    command,
                    target.image,
                    vk::ImageLayout::GENERAL,
                    live.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[whole],
                );
            }
            image_barriers(d, command, &after);
            begin_color_pass(
                d,
                command,
                target.view,
                (width, height),
                area,
                vk::AttachmentLoadOp::DONT_CARE,
                [0.0; 4],
            );
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, pipeline);
            gpu.push.cmd_push_descriptor_set(
                command,
                vk::PipelineBindPoint::GRAPHICS,
                self.layout,
                0,
                &writes,
            );
            d.cmd_push_constants(
                command,
                self.layout,
                vk::ShaderStageFlags::FRAGMENT,
                0,
                bytes_of(&constants),
            );
            d.cmd_draw(command, 3, 1, 0, 0);
            d.cmd_end_rendering(command);
            image_barriers(d, command, &release_target);
            d.end_command_buffer(command)
                .map_err(|e| vk_error("end rotation", e))?;
        }
        slot.keep.push(Arc::clone(target));
        slot.keep.push(Arc::clone(draw.snapshot));
        if let Some((shown, _)) = draw.snapshot_copy {
            slot.keep.push(Arc::clone(shown));
        }
        if let Some(live) = draw.live {
            slot.keep.push(Arc::clone(live));
        }
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let waits = match draw.wait {
            // SAFETY: the slot's wait semaphore is idle: its last submission
            // completed (`slot`).
            Some(fence) => vec![unsafe {
                gpu.import_wait_semaphore(slot.wait, fence, "import rotation wait")?
            }],
            None => Vec::new(),
        };
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(slot.signal)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = vk::SubmitInfo2::default()
            .command_buffer_infos(&commands)
            .wait_semaphore_infos(&waits)
            .signal_semaphore_infos(&signals);
        // SAFETY: recorded above; the queue is used behind the shared lock.
        unsafe {
            let _queue = shell_queue::lock();
            d.queue_submit2(gpu.queue, &[submit], slot.fence)
        }
        .map_err(|e| vk_error("submit rotation", e))?;
        slot.in_flight = true;
        // SAFETY: the signal operation was just submitted.
        let exported = unsafe {
            gpu.semaphore_fd.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.signal)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
            )
        };
        match exported {
            Ok(fd) if fd >= 0 => {
                // SAFETY: the export returned a new descriptor this call owns.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
            }
            // An already signalled payload.
            Ok(_) => Ok(None),
            Err(error) => {
                // Nothing downstream can wait for the draw: it finishes
                // here. The semaphore stays signalled, so the slot takes a
                // fresh one.
                let error = vk_error("export rotation completion", error);
                // SAFETY: the fence belongs to the submission just made; the
                // semaphore is no longer used once it signals.
                unsafe {
                    let _ = d.wait_for_fences(&[slot.fence], true, u64::MAX);
                    slot.in_flight = false;
                    d.destroy_semaphore(
                        std::mem::replace(&mut slot.signal, vk::Semaphore::null()),
                        None,
                    );
                }
                if device_lost() { Err(error) } else { Ok(None) }
            }
        }
    }
}

/// The push constants `rotation_layers.frag` reads.
fn pack(live: LayerMap, snapshot: LayerMap, (width, height): (u32, u32)) -> [[f32; 4]; 4] {
    let [live_u, live_v] = live.uv;
    let [snapshot_u, snapshot_v] = snapshot.uv;
    [
        [live_u[0], live_u[1], live_u[2], live.opacity],
        [live_v[0], live_v[1], live_v[2], width as f32],
        [
            snapshot_u[0],
            snapshot_u[1],
            snapshot_u[2],
            snapshot.opacity,
        ],
        [snapshot_v[0], snapshot_v[1], snapshot_v[2], height as f32],
    ]
}

fn bytes_of(constants: &[[f32; 4]; 4]) -> &[u8] {
    // SAFETY: plain f32 data without padding, borrowed for its lifetime.
    unsafe {
        std::slice::from_raw_parts(
            constants.as_ptr().cast::<u8>(),
            std::mem::size_of::<[[f32; 4]; 4]>(),
        )
    }
}

/// # Safety
/// No submission uses the slot's objects.
unsafe fn destroy_slot(d: &ash::Device, slot: &Slot) {
    // SAFETY: upheld by the caller; Vulkan ignores null handles.
    unsafe {
        d.destroy_semaphore(slot.signal, None);
        d.destroy_semaphore(slot.wait, None);
        d.destroy_fence(slot.fence, None);
        d.destroy_command_pool(slot.pool, None);
    }
}

impl Drop for RotationPass {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        // SAFETY: after the fences, nothing uses these objects.
        unsafe {
            for slot in &self.slots {
                if slot.in_flight {
                    let _ = d.wait_for_fences(&[slot.fence], true, u64::MAX);
                }
                destroy_slot(d, slot);
            }
            for (_, pipeline) in self.pipelines.drain() {
                d.destroy_pipeline(pipeline, None);
            }
            d.destroy_shader_module(self.fragment, None);
            d.destroy_shader_module(self.vertex, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

impl Gpu {
    /// An image a rotation layer is copied into: `target`'s size and format.
    pub(crate) fn rotation_layer_image(&self, target: &Image) -> Result<Arc<Image>> {
        self.allocate_private_with_format(
            "rotation layer",
            target.size,
            1,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            true,
            target.format,
            target.opaque,
        )
        .map(Arc::new)
    }
}

/// The pass on a real GPU: `cargo test -p denial-stagecraft rotation_pass
/// -- --ignored` (render node as in gpu_test.rs).
#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, OwnedFd};

    use smithay::backend::allocator::dmabuf::AsDmabuf;
    use smithay::backend::allocator::gbm::{GbmBuffer, GbmDevice};
    use smithay::backend::allocator::{Fourcc, Modifier};
    use smithay::backend::drm::DrmDeviceFd;

    use super::*;

    const W: u32 = 256;
    const H: u32 = 128;

    fn node() -> OwnedFd {
        let path = std::env::var("DENIAL_COMPOSER_TEST_NODE")
            .unwrap_or_else(|_| "/dev/dri/renderD128".into());
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("{path}: {error}"))
            .into()
    }

    fn buffer(gbm: &GbmDevice<DrmDeviceFd>, color: impl Fn(u32, u32) -> [u8; 4]) -> GbmBuffer {
        let bo = gbm
            .create_buffer_object_with_modifiers::<()>(
                W,
                H,
                Fourcc::Abgr8888,
                [Modifier::Linear].into_iter(),
            )
            .expect("linear ABGR8888 buffer");
        let mut buffer = GbmBuffer::from_bo(bo, false);
        buffer
            .map_mut(0, 0, W, H, |mapping| {
                let stride = mapping.stride() as usize;
                let bytes = mapping.buffer_mut();
                for y in 0..H {
                    for x in 0..W {
                        let at = y as usize * stride + x as usize * 4;
                        bytes[at..at + 4].copy_from_slice(&color(x, y));
                    }
                }
            })
            .expect("map buffer");
        buffer
    }

    fn pixel(buffer: &GbmBuffer, x: u32, row: u32) -> [u8; 4] {
        buffer
            .map(0, 0, W, H, |mapping| {
                let at = row as usize * mapping.stride() as usize + x as usize * 4;
                mapping.buffer()[at..at + 4].try_into().unwrap()
            })
            .expect("map buffer")
    }

    /// Opaque and distinct per pixel, by memory row.
    fn pattern(x: u32, row: u32) -> [u8; 4] {
        [x as u8, row as u8, (x ^ row) as u8, 0xff]
    }

    fn close(a: [u8; 4], b: [u8; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1)
    }

    #[test]
    #[ignore = "needs a Vulkan render node"]
    fn layers_turn_in_memory_rows() {
        let fd = node();
        let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
        let gbm =
            GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
        let shown_buffer = buffer(&gbm, pattern);
        let target_buffer = buffer(&gbm, |_, _| [0, 200, 0, 0xff]);
        let import = |buffer: &GbmBuffer| {
            gpu.import(&buffer.export().unwrap(), Usage::Target, None)
                .expect("target import")
        };
        let shown = import(&shown_buffer);
        let target = import(&target_buffer);
        assert!(shown.copyable && target.copyable);
        let snapshot = gpu.rotation_layer_image(&target).unwrap();
        let live = gpu.rotation_layer_image(&target).unwrap();
        let mut pass = RotationPass::new(&gpu).unwrap();
        let (w, h) = (W as f32, H as f32);
        let identity = [[1.0 / w, 0.0, 0.0], [0.0, 1.0 / h, 0.0]];
        let half_turn = [[-1.0 / w, 0.0, 1.0], [0.0, -1.0 / h, 1.0]];
        let mut draw = |snapshot_copy: bool, live_map: Option<LayerMap>, snapshot_map: LayerMap| {
            let completion = pass
                .draw(RotationDraw {
                    target: &target,
                    snapshot_copy: snapshot_copy.then_some((&shown, &snapshot)),
                    snapshot: &snapshot,
                    live: live_map.map(|_| &live),
                    live_map: live_map.unwrap_or_default(),
                    snapshot_map,
                    wait: None,
                })
                .expect("rotation draw");
            if let Some(completion) = completion {
                assert!(wait_fd(completion.as_fd(), 5000), "rotation draw timed out");
            }
        };

        // Held: the snapshot alone, where it was.
        draw(
            true,
            None,
            LayerMap {
                uv: identity,
                opacity: 1.0,
            },
        );
        for (x, row) in [(0, 0), (17, 3), (W - 1, H - 1), (100, 64)] {
            let got = pixel(&target_buffer, x, row);
            assert!(close(got, pattern(x, row)), "held {x},{row}: {got:?}");
        }

        // The live layer (the held frame, now the target) turned a half
        // turn under a faded-out snapshot.
        draw(
            false,
            Some(LayerMap {
                uv: half_turn,
                opacity: 1.0,
            }),
            LayerMap {
                uv: identity,
                opacity: 0.0,
            },
        );
        for (x, row) in [(0, 0), (17, 3), (W - 1, H - 1), (100, 64)] {
            let got = pixel(&target_buffer, x, row);
            let expected = pattern(W - 1 - x, H - 1 - row);
            assert!(
                close(got, expected),
                "turned {x},{row}: {got:?} not {expected:?}"
            );
        }

        // Neither layer shows: black.
        draw(
            false,
            Some(LayerMap {
                uv: identity,
                opacity: 0.0,
            }),
            LayerMap {
                uv: identity,
                opacity: 0.0,
            },
        );
        assert_eq!(pixel(&target_buffer, 40, 40), [0, 0, 0, 0xff]);
    }
}
