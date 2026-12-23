//! Headless Vulkan GPU compute frost microbenchmark using `VK_QUERY_TYPE_TIMESTAMP`.
//!
//! Opens `/dev/dri/renderD128` (or the path passed via `--device`) directly via
//! `ash` without needing KMS master or a display server, so it can run on
//! `roadstr` standalone or alongside Denial.
//!
//! Benchmarks baseline pre-change frost SPIR-V against the optimized hoisted-clamp,
//! specialized-flags, parallel-weight, and subgroup-cooperative shaders at
//! `roadstr`'s exact `1220x2712` resolution (`h2`, `h3`, `h4`), verifying every
//! output pixel matches baseline within `<= 1` LSB out of 255.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::ffi::CString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use ash::vk;

const SRC_W: u32 = 1220;
const SRC_H: u32 = 2712;

const FROST_FLAG_CLAMP: u32 = 1;
const FROST_FLAG_FORCE_OPAQUE: u32 = 4;
const DIRECT_FLAGS: u32 = FROST_FLAG_CLAMP | FROST_FLAG_FORCE_OPAQUE;

const BASELINE_DOWNSAMPLE_SPV: &[u8] = include_bytes!("shaders/baseline_frost_downsample.comp.spv");
const BASELINE_FUSED_SPV: &[u8] = include_bytes!("shaders/baseline_frost_fused.comp.spv");
const NEW_DOWNSAMPLE_SPV: &[u8] = include_bytes!("../src/shaders/frost_downsample.comp.spv");
const NEW_DOWNSAMPLE_SUBGROUP_SPV: &[u8] =
    include_bytes!("../src/shaders/frost_downsample_subgroup.comp.spv");
const NEW_FUSED_SPV: &[u8] = include_bytes!("../src/shaders/frost_fused.comp.spv");

#[repr(C)]
#[derive(Clone, Copy)]
struct FrostDownsamplePass {
    origin: [f32; 2],
    pixel_step: [f32; 2],
    tap_step: [f32; 2],
    out_size: [u32; 2],
    taps: [u32; 2],
    inv_count: f32,
    flags: u32,
    uv_limits: [f32; 4],
    strip: [f32; 4],
    strip_texel: [f32; 2],
    _pad2: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FrostFusedPass {
    origin: [f32; 2],
    pixel_step: [f32; 2],
    tap_step: [f32; 2],
    out_size: [u32; 2],
    taps: [u32; 2],
    inv_count: f32,
    sigma_x: f32,
    sigma_y: f32,
    rx: u32,
    ry: u32,
    flags: u32,
    uv_limits: [f32; 4],
    strip: [f32; 4],
    strip_texel: [f32; 2],
    _pad2: [u32; 2],
}

fn spv_words(bytes: &[u8]) -> Vec<u32> {
    assert_eq!(bytes.len() % 4, 0, "SPIR-V byte length must be a multiple of 4");
    bytes
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .collect()
}

fn as_bytes<T: Copy>(value: &T) -> &[u8] {
    // SAFETY: `T` is `#[repr(C)]` POD push-constant struct with no padding holes.
    unsafe { std::slice::from_raw_parts(std::ptr::from_ref(value).cast::<u8>(), std::mem::size_of::<T>()) }
}

fn find_memory_type(
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> u32 {
    for i in 0..mem_props.memory_type_count {
        let mask = 1u32 << i;
        if (type_bits & mask) != 0
            && mem_props.memory_types[i as usize]
                .property_flags
                .contains(required)
        {
            return i;
        }
    }
    panic!("no matching Vulkan memory type for flags {required:?}");
}

struct ImageObj {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    width: u32,
    height: u32,
}

impl ImageObj {
    fn new(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        width: u32,
        height: u32,
        usage: vk::ImageUsageFlags,
    ) -> Self {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: `device` is live and `info` has valid parameters.
        let image = unsafe { device.create_image(&info, None) }.expect("create_image");
        // SAFETY: `image` belongs to `device`.
        let reqs = unsafe { device.get_image_memory_requirements(image) };
        let mem_type = find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        );
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        // SAFETY: valid memory allocation on `device`.
        let memory = unsafe { device.allocate_memory(&alloc, None) }.expect("allocate_memory");
        // SAFETY: `memory` satisfies `reqs` and is bound once.
        unsafe { device.bind_image_memory(image, memory, 0) }.expect("bind_image_memory");
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: `image` is bound and live.
        let view = unsafe { device.create_image_view(&view_info, None) }.expect("create_image_view");
        Self {
            image,
            memory,
            view,
            width,
            height,
        }
    }

    fn destroy(&self, device: &ash::Device) {
        // SAFETY: GPU is idle before teardown.
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
        }
    }
}

struct BufferObj {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ptr: *mut u8,
    size: u64,
}

impl BufferObj {
    fn new_host_visible(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> Self {
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `device` is live.
        let buffer = unsafe { device.create_buffer(&info, None) }.expect("create_buffer");
        // SAFETY: `buffer` belongs to `device`.
        let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
        let mem_type = find_memory_type(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        // SAFETY: valid host-visible allocation.
        let memory = unsafe { device.allocate_memory(&alloc, None) }.expect("allocate_memory");
        // SAFETY: `memory` satisfies `reqs`.
        unsafe { device.bind_buffer_memory(buffer, memory, 0) }.expect("bind_buffer_memory");
        // SAFETY: `memory` is HOST_VISIBLE and remains mapped until `destroy`.
        let ptr = unsafe { device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }
            .expect("map_memory")
            .cast::<u8>();
        Self {
            buffer,
            memory,
            ptr,
            size,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: exclusively owned mapped buffer of `self.size` bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size as usize) }
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: exclusively owned mapped buffer of `self.size` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size as usize) }
    }

    fn destroy(&self, device: &ash::Device) {
        // SAFETY: GPU is idle before teardown.
        unsafe {
            device.unmap_memory(self.memory);
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

fn create_compute_pipeline(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    spv: &[u8],
    spec_flags: Option<u32>,
) -> (vk::ShaderModule, vk::Pipeline) {
    let words = spv_words(spv);
    let mod_info = vk::ShaderModuleCreateInfo::default().code(&words);
    // SAFETY: valid SPIR-V words.
    let module = unsafe { device.create_shader_module(&mod_info, None) }.expect("shader module");
    let entries = [vk::SpecializationMapEntry::default()
        .constant_id(0)
        .offset(0)
        .size(std::mem::size_of::<u32>())];
    let data = spec_flags.unwrap_or(0).to_ne_bytes();
    let spec_info = vk::SpecializationInfo::default()
        .map_entries(&entries)
        .data(&data);
    let mut stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(module)
        .name(c"main");
    if spec_flags.is_some() {
        stage = stage.specialization_info(&spec_info);
    }
    let ci = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(layout);
    // SAFETY: valid compute pipeline creation on `device`.
    let pipeline = unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &[ci], None) }
        .expect("create_compute_pipelines")[0];
    (module, pipeline)
}

fn barrier(
    image: vk::Image,
    old_layout: vk::ImageLayout,
    src_stage: vk::PipelineStageFlags2,
    src_access: vk::AccessFlags2,
    new_layout: vk::ImageLayout,
    dst_stage: vk::PipelineStageFlags2,
    dst_access: vk::AccessFlags2,
) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .old_layout(old_layout)
        .new_layout(new_layout)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn compute_stats(samples_us: &mut [f64]) -> (f64, f64) {
    samples_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = samples_us.len();
    let median = if n % 2 == 1 {
        samples_us[n / 2]
    } else {
        0.5 * (samples_us[n / 2 - 1] + samples_us[n / 2])
    };
    let p90 = samples_us[((n * 9) / 10).min(n - 1)];
    (median, p90)
}

fn max_pixel_diff(a: &[u8], b: &[u8]) -> (u8, usize) {
    assert_eq!(a.len(), b.len());
    let mut max_d = 0u8;
    let mut worst_idx = 0usize;
    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
        let d = x.abs_diff(y);
        if d > max_d {
            max_d = d;
            worst_idx = i;
        }
    }
    (max_d, worst_idx)
}

fn direct_downsample_constants(sx: u32, flags: u32) -> FrostDownsamplePass {
    let out_w = SRC_W.div_ceil(sx);
    let out_h = SRC_H.div_ceil(sx);
    let taps = (sx / 2).max(1);
    let tw = SRC_W as f32;
    let th = SRC_H as f32;
    let off = if sx == 1 { 0.5 } else { 1.0 };
    FrostDownsamplePass {
        origin: [off / tw, off / th],
        pixel_step: [sx as f32 / tw, sx as f32 / th],
        tap_step: [2.0 / tw, 2.0 / th],
        out_size: [out_w, out_h],
        taps: [taps, taps],
        inv_count: 1.0 / (taps * taps) as f32,
        flags,
        uv_limits: [0.5 / tw, 0.5 / th, (tw - 0.5) / tw, (th - 0.5) / th],
        strip: [0.0; 4],
        strip_texel: [0.0; 2],
        _pad2: [0; 2],
    }
}

fn direct_fused_constants(sx: u32, sigma: f32, radius: u32, flags: u32) -> FrostFusedPass {
    let ds = direct_downsample_constants(sx, flags);
    FrostFusedPass {
        origin: ds.origin,
        pixel_step: ds.pixel_step,
        tap_step: ds.tap_step,
        out_size: ds.out_size,
        taps: ds.taps,
        inv_count: ds.inv_count,
        sigma_x: sigma,
        sigma_y: sigma,
        rx: radius,
        ry: radius,
        flags: ds.flags,
        uv_limits: ds.uv_limits,
        strip: ds.strip,
        strip_texel: ds.strip_texel,
        _pad2: [0; 2],
    }
}

fn staged_fused_constants(out_w: u32, out_h: u32, sigma: f32, radius: u32) -> FrostFusedPass {
    let sw = out_w as f32;
    let sh = out_h as f32;
    FrostFusedPass {
        origin: [0.5 / sw, 0.5 / sh],
        pixel_step: [1.0 / sw, 1.0 / sh],
        tap_step: [0.0, 0.0],
        out_size: [out_w, out_h],
        taps: [1, 1],
        inv_count: 1.0,
        sigma_x: sigma,
        sigma_y: sigma,
        rx: radius,
        ry: radius,
        flags: 0,
        uv_limits: [0.0; 4],
        strip: [0.0; 4],
        strip_texel: [0.0; 2],
        _pad2: [0; 2],
    }
}

fn main() {
    let mut device_path = String::from("/dev/dri/renderD128");
    let mut iters: usize = 80;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--device" => {
                if let Some(p) = args.next() {
                    device_path = p;
                }
            }
            "--iters" => {
                if let Some(n) = args.next() {
                    iters = n.parse().unwrap_or(iters);
                }
            }
            _ => {}
        }
    }

    let wanted_rdev = std::fs::metadata(Path::new(&device_path))
        .ok()
        .map(|m| m.rdev());

    // SAFETY: loads the system Vulkan loader library.
    let entry = unsafe { ash::Entry::load() }.expect("load libvulkan");
    let app_name = CString::new("bench_frost_gpu").unwrap();
    let app_info = vk::ApplicationInfo::default()
        .application_name(&app_name)
        .api_version(vk::API_VERSION_1_3);
    let inst_info = vk::InstanceCreateInfo::default().application_info(&app_info);
    // SAFETY: valid headless Vulkan 1.3 instance creation.
    let instance = unsafe { entry.create_instance(&inst_info, None) }.expect("create_instance");

    // SAFETY: `instance` is live.
    let physicals = unsafe { instance.enumerate_physical_devices() }.expect("enumerate_physical_devices");
    assert!(!physicals.is_empty(), "no Vulkan physical devices found");

    let mut chosen = None;
    for p in &physicals {
        // SAFETY: `p` belongs to `instance`.
        let exts = unsafe { instance.enumerate_device_extension_properties(*p) }.unwrap_or_default();
        let has_drm = exts.iter().any(|e| {
            // SAFETY: null-terminated ASCII extension name from Vulkan.
            let name = unsafe { std::ffi::CStr::from_ptr(e.extension_name.as_ptr()) };
            name == ash::ext::physical_device_drm::NAME
        });
        let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let p_props = {
            let mut props2 = vk::PhysicalDeviceProperties2::default();
            if has_drm {
                props2 = props2.push_next(&mut drm_props);
            }
            // SAFETY: query physical device properties.
            unsafe { instance.get_physical_device_properties2(*p, &mut props2) };
            props2.properties
        };
        if p_props.api_version < vk::API_VERSION_1_3 {
            continue;
        }
        if let Some(rdev) = wanted_rdev
            && has_drm
            && drm_props.has_render == vk::TRUE
        {
            let maj = libc::major(rdev) as i64;
            let min = libc::minor(rdev) as i64;
            if drm_props.render_major == maj && drm_props.render_minor == min {
                chosen = Some(*p);
                break;
            }
        }
        if chosen.is_none() && p_props.device_type != vk::PhysicalDeviceType::CPU {
            chosen = Some(*p);
        }
    }
    let physical = chosen.unwrap_or(physicals[0]);

    let mut subgroup_props = vk::PhysicalDeviceSubgroupProperties::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut subgroup_props);
    // SAFETY: query properties of selected Vulkan 1.3 physical device.
    unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
    let props = props2.properties;
    let dev_name = props
        .device_name_as_c_str()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let subgroup_quad = subgroup_props
        .supported_stages
        .contains(vk::ShaderStageFlags::COMPUTE)
        && subgroup_props
            .supported_operations
            .contains(vk::SubgroupFeatureFlags::QUAD)
        && subgroup_props.subgroup_size >= 4
        && subgroup_props.subgroup_size <= 256
        && subgroup_props.subgroup_size.is_power_of_two()
        && (256 % subgroup_props.subgroup_size == 0);
    let ts_period_ns = f64::from(props.limits.timestamp_period);
    assert!(
        props.limits.timestamp_compute_and_graphics == vk::TRUE && ts_period_ns > 0.0,
        "GPU does not support VK_QUERY_TYPE_TIMESTAMP on compute queue"
    );

    println!("=== Stagecraft Frost GPU Compute Benchmark ===");
    println!(
        "Device: {dev_name} (requested {device_path}), timestamp_period={ts_period_ns:.3} ns"
    );
    println!(
        "Subgroup: size={}, quad_compute={subgroup_quad}",
        subgroup_props.subgroup_size
    );
    println!("Source: {SRC_W}x{SRC_H} RGBA8_UNORM, iters={iters}");

    // SAFETY: query queue families on selected physical device.
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
    let family = families
        .iter()
        .position(|f| {
            f.queue_count > 0
                && f.queue_flags.contains(vk::QueueFlags::COMPUTE)
                && f.timestamp_valid_bits > 0
        })
        .expect("compute queue family with timestamp support") as u32;

    let priorities = [1.0f32];
    let queue_info = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&priorities)];
    let mut features13 = vk::PhysicalDeviceVulkan13Features::default().synchronization2(true);
    let dev_exts = [ash::khr::push_descriptor::NAME.as_ptr()];
    let dev_info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queue_info)
        .enabled_extension_names(&dev_exts)
        .push_next(&mut features13);
    // SAFETY: validated queue family and Vulkan 1.3 synchronization2 feature.
    let device = unsafe { instance.create_device(physical, &dev_info, None) }.expect("create_device");
    let push = ash::khr::push_descriptor::Device::new(&instance, &device);
    // SAFETY: queue index 0 was requested in `queue_info`.
    let queue = unsafe { device.get_device_queue(family, 0) };
    // SAFETY: query memory properties.
    let mem_props = unsafe { instance.get_physical_device_memory_properties(physical) };

    // Descriptor set layout + pipeline layout matching Stagecraft frost compute shaders.
    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(1)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];
    let set_layout_info = vk::DescriptorSetLayoutCreateInfo::default()
        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
        .bindings(&bindings);
    // SAFETY: valid push-descriptor set layout.
    let set_layout = unsafe { device.create_descriptor_set_layout(&set_layout_info, None) }
        .expect("descriptor set layout");
    let push_ranges = [vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::COMPUTE)
        .size(120)];
    let set_layouts = [set_layout];
    let pipe_layout_info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&set_layouts)
        .push_constant_ranges(&push_ranges);
    // SAFETY: valid pipeline layout.
    let pipe_layout = unsafe { device.create_pipeline_layout(&pipe_layout_info, None) }
        .expect("pipeline layout");

    let sampler_info = vk::SamplerCreateInfo::default()
        .mag_filter(vk::Filter::LINEAR)
        .min_filter(vk::Filter::LINEAR)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
    // SAFETY: valid linear sampler.
    let sampler = unsafe { device.create_sampler(&sampler_info, None) }.expect("sampler");

    let pool_info = vk::CommandPoolCreateInfo::default()
        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
        .queue_family_index(family);
    // SAFETY: valid command pool for `family`.
    let cmd_pool = unsafe { device.create_command_pool(&pool_info, None) }.expect("cmd pool");
    let alloc_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(cmd_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: allocate one primary command buffer.
    let cmd = unsafe { device.allocate_command_buffers(&alloc_info) }.expect("alloc cmd")[0];
    // SAFETY: create fence.
    let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }.expect("fence");

    // Timestamp query pool: 2 queries per iteration (start + end).
    let query_count = (iters * 2) as u32;
    let qp_info = vk::QueryPoolCreateInfo::default()
        .query_type(vk::QueryType::TIMESTAMP)
        .query_count(query_count);
    // SAFETY: valid timestamp query pool.
    let query_pool = unsafe { device.create_query_pool(&qp_info, None) }.expect("query pool");

    // Create source image (1220x2712) and upload deterministic high-frequency pattern.
    let src_img = ImageObj::new(
        &device,
        &mem_props,
        SRC_W,
        SRC_H,
        vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
    );
    let src_bytes = u64::from(SRC_W) * u64::from(SRC_H) * 4;
    let mut upload = BufferObj::new_host_visible(
        &device,
        &mem_props,
        src_bytes,
        vk::BufferUsageFlags::TRANSFER_SRC,
    );
    {
        let slice = upload.as_mut_slice();
        for y in 0..SRC_H as usize {
            for x in 0..SRC_W as usize {
                let idx = (y * SRC_W as usize + x) * 4;
                slice[idx] = ((x.wrapping_mul(37) ^ y.wrapping_mul(17)) & 0xff) as u8;
                slice[idx + 1] = ((x.wrapping_add(y.wrapping_mul(3))) & 0xff) as u8;
                slice[idx + 2] = if ((x / 13) + (y / 11)) % 2 == 0 { 235 } else { 30 };
                slice[idx + 3] = ((x ^ y) & 0xff) as u8; // non-opaque alpha to test FORCE_OPAQUE!
            }
        }
    }

    let submit_one_shot = |record: &dyn Fn(vk::CommandBuffer)| {
        // SAFETY: cmd is idle; fence is waited before returning.
        unsafe {
            device.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()).unwrap();
            device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
            record(cmd);
            device.end_command_buffer(cmd).unwrap();
            device.reset_fences(&[fence]).unwrap();
            let cmds = [cmd];
            let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
            device.queue_submit(queue, &submit, fence).unwrap();
            device.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        }
    };

    // Upload source texture -> SHADER_READ_ONLY_OPTIMAL.
    submit_one_shot(&|cb| {
        let to_dst = [barrier(
            src_img.image,
            vk::ImageLayout::UNDEFINED,
            vk::PipelineStageFlags2::TOP_OF_PIPE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::PipelineStageFlags2::COPY,
            vk::AccessFlags2::TRANSFER_WRITE,
        )];
        let dep1 = vk::DependencyInfo::default().image_memory_barriers(&to_dst);
        let region = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: SRC_W,
                height: SRC_H,
                depth: 1,
            })];
        let to_read = [barrier(
            src_img.image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::PipelineStageFlags2::COPY,
            vk::AccessFlags2::TRANSFER_WRITE,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
        )];
        let dep2 = vk::DependencyInfo::default().image_memory_barriers(&to_read);
        // SAFETY: `cb` is recording, `upload` and `src_img` are live.
        unsafe {
            device.cmd_pipeline_barrier2(cb, &dep1);
            device.cmd_copy_buffer_to_image(
                cb,
                upload.buffer,
                src_img.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &region,
            );
            device.cmd_pipeline_barrier2(cb, &dep2);
        }
    });

    // Compile all pipelines.
    let (m_base_ds, p_base_ds) =
        create_compute_pipeline(&device, pipe_layout, BASELINE_DOWNSAMPLE_SPV, None);
    let (m_new_ds_dyn, p_new_ds_dyn) =
        create_compute_pipeline(&device, pipe_layout, NEW_DOWNSAMPLE_SPV, None);
    let (m_new_ds_spec5, p_new_ds_spec5) =
        create_compute_pipeline(&device, pipe_layout, NEW_DOWNSAMPLE_SPV, Some(DIRECT_FLAGS));
    let (m_new_ds_spec0, p_new_ds_spec0) =
        create_compute_pipeline(&device, pipe_layout, NEW_DOWNSAMPLE_SPV, Some(0));
    let sub_pipes = subgroup_quad.then(|| {
        (
            create_compute_pipeline(&device, pipe_layout, NEW_DOWNSAMPLE_SUBGROUP_SPV, Some(DIRECT_FLAGS)),
            create_compute_pipeline(&device, pipe_layout, NEW_DOWNSAMPLE_SUBGROUP_SPV, Some(0)),
        )
    });
    let (m_base_fused, p_base_fused) =
        create_compute_pipeline(&device, pipe_layout, BASELINE_FUSED_SPV, None);
    let (m_new_fused_spec5, p_new_fused_spec5) =
        create_compute_pipeline(&device, pipe_layout, NEW_FUSED_SPV, Some(DIRECT_FLAGS));
    let (m_new_fused_spec0, p_new_fused_spec0) =
        create_compute_pipeline(&device, pipe_layout, NEW_FUSED_SPV, Some(0));

    let readback_image = |img: &ImageObj| -> Vec<u8> {
        let size = u64::from(img.width) * u64::from(img.height) * 4;
        let rb = BufferObj::new_host_visible(
            &device,
            &mem_props,
            size,
            vk::BufferUsageFlags::TRANSFER_DST,
        );
        submit_one_shot(&|cb| {
            let to_src = [barrier(
                img.image,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::PipelineStageFlags2::COPY,
                vk::AccessFlags2::TRANSFER_READ,
            )];
            let dep1 = vk::DependencyInfo::default().image_memory_barriers(&to_src);
            let region = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: img.width,
                    height: img.height,
                    depth: 1,
                })];
            let back = [barrier(
                img.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::PipelineStageFlags2::COPY,
                vk::AccessFlags2::TRANSFER_READ,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            )];
            let dep2 = vk::DependencyInfo::default().image_memory_barriers(&back);
            // SAFETY: `cb` is recording, `img` and `rb` are live.
            unsafe {
                device.cmd_pipeline_barrier2(cb, &dep1);
                device.cmd_copy_image_to_buffer(
                    cb,
                    img.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    rb.buffer,
                    &region,
                );
                device.cmd_pipeline_barrier2(cb, &dep2);
            }
        });
        let out = rb.as_slice().to_vec();
        rb.destroy(&device);
        out
    };

    let bench_single_pass = |pipeline: vk::Pipeline,
                             src: &ImageObj,
                             dst: &ImageObj,
                             push_bytes: &[u8],
                             groups: (u32, u32)|
     -> ((f64, f64), Vec<u8>) {
        let src_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(src.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let dst_info = [vk::DescriptorImageInfo::default()
            .image_view(dst.view)
            .image_layout(vk::ImageLayout::GENERAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&src_info),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&dst_info),
        ];

        // Warmup + clear dst to a sentinel + transition dst -> GENERAL so
        // unwritten texels can never inherit results from an earlier variant.
        submit_one_shot(&|cb| {
            let to_clear = [barrier(
                dst.image,
                vk::ImageLayout::UNDEFINED,
                vk::PipelineStageFlags2::TOP_OF_PIPE,
                vk::AccessFlags2::NONE,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags2::CLEAR,
                vk::AccessFlags2::TRANSFER_WRITE,
            )];
            let dep_clear = vk::DependencyInfo::default().image_memory_barriers(&to_clear);
            let clear_range = [vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            }];
            let sentinel = vk::ClearColorValue {
                float32: [1.0, 0.0, 1.0, 0.0],
            };
            let init = [barrier(
                dst.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags2::CLEAR,
                vk::AccessFlags2::TRANSFER_WRITE,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            )];
            let dep = vk::DependencyInfo::default().image_memory_barriers(&init);
            // SAFETY: `cb` is recording; handles are live.
            unsafe {
                device.cmd_pipeline_barrier2(cb, &dep_clear);
                device.cmd_clear_color_image(
                    cb,
                    dst.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &sentinel,
                    &clear_range,
                );
                device.cmd_pipeline_barrier2(cb, &dep);
                device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
                push.cmd_push_descriptor_set(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    pipe_layout,
                    0,
                    &writes,
                );
                device.cmd_push_constants(
                    cb,
                    pipe_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    push_bytes,
                );
                for _ in 0..16 {
                    device.cmd_dispatch(cb, groups.0, groups.1, 1);
                    let mem_b = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)];
                    let mdep = vk::DependencyInfo::default().memory_barriers(&mem_b);
                    device.cmd_pipeline_barrier2(cb, &mdep);
                }
            }
        });

        // Timed batch with per-iteration hardware timestamps.
        submit_one_shot(&|cb| {
            // SAFETY: `cb` is recording; query pool has `iters * 2` entries.
            unsafe {
                device.cmd_reset_query_pool(cb, query_pool, 0, query_count);
                device.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
                push.cmd_push_descriptor_set(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    pipe_layout,
                    0,
                    &writes,
                );
                device.cmd_push_constants(
                    cb,
                    pipe_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    push_bytes,
                );
                for i in 0..iters {
                    let q0 = (i * 2) as u32;
                    let q1 = q0 + 1;
                    device.cmd_write_timestamp(
                        cb,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        query_pool,
                        q0,
                    );
                    device.cmd_dispatch(cb, groups.0, groups.1, 1);
                    device.cmd_write_timestamp(
                        cb,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        query_pool,
                        q1,
                    );
                    let mem_b = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)];
                    let mdep = vk::DependencyInfo::default().memory_barriers(&mem_b);
                    device.cmd_pipeline_barrier2(cb, &mdep);
                }
            }
        });

        let mut timestamps = vec![0u64; iters * 2];
        // SAFETY: queue submission finished and waited on `fence`.
        unsafe {
            device
                .get_query_pool_results(
                    query_pool,
                    0,
                    &mut timestamps,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )
                .expect("get_query_pool_results");
        }
        let mut samples_us: Vec<f64> = (0..iters)
            .map(|i| timestamps[i * 2 + 1].saturating_sub(timestamps[i * 2]) as f64 * ts_period_ns / 1000.0)
            .collect();
        let stats = compute_stats(&mut samples_us);
        let pixels = readback_image(dst);
        (stats, pixels)
    };

    // -------------------------------------------------------------------------
    // 1. Direct-source h2 (4x4 box = 2x2 bilinear taps, fused single-dispatch)
    // -------------------------------------------------------------------------
    println!("\n--- h2 Direct-Source Fused (4x4 box = 2x2 taps, flags=CLAMP|OPAQUE, rx=ry=10) ---");
    {
        let c = direct_fused_constants(4, 4.0, 10, DIRECT_FLAGS);
        let dst = ImageObj::new(
            &device,
            &mem_props,
            c.out_size[0],
            c.out_size[1],
            vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        );
        let groups = (c.out_size[0].div_ceil(16), c.out_size[1].div_ceil(16));
        let ((b_med, b_p90), b_px) =
            bench_single_pass(p_base_fused, &src_img, &dst, as_bytes(&c), groups);
        let ((n_med, n_p90), n_px) =
            bench_single_pass(p_new_fused_spec5, &src_img, &dst, as_bytes(&c), groups);
        let (diff, worst) = max_pixel_diff(&b_px, &n_px);
        assert!(diff <= 1, "h2 fused pixel diff {diff} > 1 at byte {worst}");
        println!(
            "  baseline frost_fused (flags cliff):  median={b_med:7.2} us  p90={b_p90:7.2} us"
        );
        println!(
            "  new frost_fused (spec+par-weights):  median={n_med:7.2} us  p90={n_p90:7.2} us  speedup={:.2}x  max_diff={diff}/255",
            b_med / n_med.max(0.001)
        );
        dst.destroy(&device);
    }

    // -------------------------------------------------------------------------
    // 2. Direct-source h3 (8x8 box = 4x4 taps) & h4 (16x16 box = 8x8 taps)
    // -------------------------------------------------------------------------
    for (label, sx, flags, ds_spec, sub_pipe_idx) in [
        ("h3 Direct-Source (8x8 box = 4x4 taps, flags=CLAMP|OPAQUE)", 8u32, DIRECT_FLAGS, p_new_ds_spec5, 0usize),
        ("h4 Direct-Source (16x16 box = 8x8 taps, flags=CLAMP|OPAQUE)", 16u32, DIRECT_FLAGS, p_new_ds_spec5, 0usize),
        ("h4 Target-Source (16x16 box = 8x8 taps, flags=0)", 16u32, 0u32, p_new_ds_spec0, 1usize),
    ] {
        println!("\n--- {label} ---");
        let c = direct_downsample_constants(sx, flags);
        let dst = ImageObj::new(
            &device,
            &mem_props,
            c.out_size[0],
            c.out_size[1],
            vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        );
        let groups = (c.out_size[0].div_ceil(8), c.out_size[1].div_ceil(8));

        let ((b_med, b_p90), b_px) =
            bench_single_pass(p_base_ds, &src_img, &dst, as_bytes(&c), groups);
        let ((dyn_med, dyn_p90), dyn_px) =
            bench_single_pass(p_new_ds_dyn, &src_img, &dst, as_bytes(&c), groups);
        let (diff_dyn, w_dyn) = max_pixel_diff(&b_px, &dyn_px);
        assert!(diff_dyn <= 1, "{label} new_ds_dyn diff {diff_dyn} > 1 at byte {w_dyn}");

        let ((sp_med, sp_p90), sp_px) =
            bench_single_pass(ds_spec, &src_img, &dst, as_bytes(&c), groups);
        let (diff_sp, w_sp) = max_pixel_diff(&b_px, &sp_px);
        assert!(diff_sp <= 1, "{label} new_ds_spec diff {diff_sp} > 1 at byte {w_sp}");

        println!("  baseline frost_downsample:           median={b_med:7.2} us  p90={b_p90:7.2} us");
        println!(
            "  new frost_downsample (hoisted dyn):  median={dyn_med:7.2} us  p90={dyn_p90:7.2} us  speedup={:.2}x  max_diff={diff_dyn}/255",
            b_med / dyn_med.max(0.001)
        );
        println!(
            "  new frost_downsample (specialized):  median={sp_med:7.2} us  p90={sp_p90:7.2} us  speedup={:.2}x  max_diff={diff_sp}/255",
            b_med / sp_med.max(0.001)
        );

        if let Some(((_, sub5), (_, sub0))) = sub_pipes {
            let p_sub = if sub_pipe_idx == 0 { sub5 } else { sub0 };
            let ((sub_med, sub_p90), sub_px) =
                bench_single_pass(p_sub, &src_img, &dst, as_bytes(&c), groups);
            let (diff_sub, w_sub) = max_pixel_diff(&b_px, &sub_px);
            assert!(diff_sub <= 1, "{label} subgroup diff {diff_sub} > 1 at byte {w_sub}");
            println!(
                "  new frost_downsample_subgroup:       median={sub_med:7.2} us  p90={sub_p90:7.2} us  speedup={:.2}x  max_diff={diff_sub}/255",
                b_med / sub_med.max(0.001)
            );
        }

        // Also benchmark staged 1x1 blur (baseline vs parallel-weights specialized) on the downsampled tile.
        if flags == DIRECT_FLAGS {
            // Transition dst GENERAL -> SHADER_READ_ONLY_OPTIMAL to serve as scratch input.
            submit_one_shot(&|cb| {
                let b = [barrier(
                    dst.image,
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                    vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                    vk::AccessFlags2::SHADER_SAMPLED_READ,
                )];
                let dep = vk::DependencyInfo::default().image_memory_barriers(&b);
                // SAFETY: `cb` is recording.
                unsafe { device.cmd_pipeline_barrier2(cb, &dep) };
            });
            let tile = ImageObj::new(
                &device,
                &mem_props,
                c.out_size[0],
                c.out_size[1],
                vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
            );
            let fc = staged_fused_constants(c.out_size[0], c.out_size[1], 4.0, 12);
            let fgroups = (fc.out_size[0].div_ceil(16), fc.out_size[1].div_ceil(16));
            let ((fb_med, fb_p90), fb_px) =
                bench_single_pass(p_base_fused, &dst, &tile, as_bytes(&fc), fgroups);
            let ((fn_med, fn_p90), fn_px) =
                bench_single_pass(p_new_fused_spec0, &dst, &tile, as_bytes(&fc), fgroups);
            let (fdiff, fworst) = max_pixel_diff(&fb_px, &fn_px);
            assert!(fdiff <= 1, "{label} staged blur diff {fdiff} > 1 at byte {fworst}");
            println!(
                "  staged 1x1 blur (rx=ry=12):          base={fb_med:6.2} us (p90 {fb_p90:6.2}) -> new={fn_med:6.2} us (p90 {fn_p90:6.2})  speedup={:.2}x  max_diff={fdiff}/255",
                fb_med / fn_med.max(0.001)
            );
            tile.destroy(&device);
        }

        dst.destroy(&device);
    }

    println!("\nALL PIXEL EQUIVALENCE CHECKS PASSED (max_diff <= 1/255).");

    // Teardown.
    // SAFETY: GPU idle; all owned Vulkan handles destroyed in reverse order.
    unsafe {
        device.device_wait_idle().unwrap();
        for (m, p) in [
            (m_base_ds, p_base_ds),
            (m_new_ds_dyn, p_new_ds_dyn),
            (m_new_ds_spec5, p_new_ds_spec5),
            (m_new_ds_spec0, p_new_ds_spec0),
            (m_base_fused, p_base_fused),
            (m_new_fused_spec5, p_new_fused_spec5),
            (m_new_fused_spec0, p_new_fused_spec0),
        ] {
            device.destroy_pipeline(p, None);
            device.destroy_shader_module(m, None);
        }
        if let Some(((m5, p5), (m0, p0))) = sub_pipes {
            device.destroy_pipeline(p5, None);
            device.destroy_shader_module(m5, None);
            device.destroy_pipeline(p0, None);
            device.destroy_shader_module(m0, None);
        }
        upload.destroy(&device);
        src_img.destroy(&device);
        device.destroy_query_pool(query_pool, None);
        device.destroy_fence(fence, None);
        device.destroy_command_pool(cmd_pool, None);
        device.destroy_sampler(sampler, None);
        device.destroy_pipeline_layout(pipe_layout, None);
        device.destroy_descriptor_set_layout(set_layout, None);
        device.destroy_device(None);
        instance.destroy_instance(None);
    }
}
