//! GLES atlas rendering and DRM plane-state construction primitives.

use std::error::Error;
use std::time::Duration;

use denial_core::topology::{OutputTransform, PixelRect, PixelSize};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::drm::{PlaneConfig, PlaneState};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Bind, Color32F, Frame, Renderer};
use smithay::reexports::drm::control::{Mode, framebuffer};
use smithay::utils::{Buffer, Physical, Rectangle, Transform};

use super::kms_state::{OutputSwapchains, RenderSwapchains, Scanout, ScanoutBuffer};

pub fn render_blank_target(
    renderer: &mut GlesRenderer,
    dmabuf: &mut Dmabuf,
    target_size: PixelSize,
) -> Result<(), Box<dyn Error>> {
    let render_size = (
        i32::try_from(target_size.width)?,
        i32::try_from(target_size.height)?,
    )
        .into();
    let mut framebuffer = renderer.bind(dmabuf)?;
    let mut frame = renderer.render(&mut framebuffer, render_size, Transform::Normal)?;
    frame.clear(
        Color32F::new(0.0, 0.0, 0.0, 1.0),
        &[Rectangle::from_size(render_size)],
    )?;
    frame.finish()?.wait()?;
    Ok(())
}

pub fn render_blank_output_swapchains(
    renderer: &mut GlesRenderer,
    swapchains: &mut OutputSwapchains,
) -> Result<(), Box<dyn Error>> {
    for pool in &mut swapchains.outputs {
        let buffer = pool
            .buffers
            .get_mut(pool.current)
            .ok_or("physical output's initial scanout index exceeds its pool")?;
        render_blank_output_buffer(renderer, buffer, pool.size)?;
    }
    Ok(())
}

pub fn render_blank_output_buffer(
    renderer: &mut GlesRenderer,
    buffer: &mut ScanoutBuffer,
    size: PixelSize,
) -> Result<(), Box<dyn Error>> {
    let mut source = buffer.flutter_target_dmabufs().0.clone();
    render_blank_target(renderer, &mut source, size)?;
    if let Some(target) = buffer.transfer_target() {
        let fence =
            smithay::backend::egl::fence::EGLFence::create(renderer.egl_context().display())?;
        // SAFETY: render_blank_target left this renderer's GLES context current;
        // the core GLES glFlush signature is fixed and the symbol is checked.
        unsafe {
            let address = smithay::backend::egl::get_proc_address("glFlush");
            if address.is_null() {
                return Err("glFlush unavailable for initial transfer".into());
            }
            let flush = std::mem::transmute::<*const std::ffi::c_void, unsafe extern "system" fn()>(
                address,
            );
            flush();
        }
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        target.submit(
            fence.export()?,
            None,
            Box::new(move |result| {
                let _ = send.send(result);
            }),
        )?;
        // Initial/hotplug preparation is outside steady-state raster/KMS jobs.
        receive.recv_timeout(Duration::from_secs(3))??;
    }
    Ok(())
}

pub fn current_scanout_state(
    scanout: &Scanout,
    swapchain: &RenderSwapchains,
) -> Result<(framebuffer::Handle, PlaneState<'static>), Box<dyn Error>> {
    let pool = swapchain
        .outputs()
        .for_output(scanout.output.id)
        .ok_or("scanout has no physical Flutter buffer pool")?;
    let framebuffer = pool
        .buffers
        .get(pool.current)
        .ok_or("physical Flutter scanout index exceeds its pool")?
        .framebuffer();
    Ok((
        framebuffer,
        output_plane_state(scanout, framebuffer, pool.size),
    ))
}

pub fn output_plane_state(
    scanout: &Scanout,
    framebuffer: framebuffer::Handle,
    size: PixelSize,
) -> PlaneState<'static> {
    plane_state_for_mode_and_source(
        scanout,
        framebuffer,
        scanout.output.mode,
        PixelRect {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        },
        Transform::Normal,
    )
}

pub fn plane_state_for_mode(
    scanout: &Scanout,
    framebuffer: framebuffer::Handle,
    mode: Mode,
) -> PlaneState<'static> {
    plane_state_for_mode_and_source(
        scanout,
        framebuffer,
        mode,
        scanout.source_rect,
        smithay_output_transform(scanout.output.transform),
    )
}

pub fn plane_state_for_mode_and_source(
    scanout: &Scanout,
    framebuffer: framebuffer::Handle,
    mode: Mode,
    source: PixelRect,
    transform: Transform,
) -> PlaneState<'static> {
    let (width, height) = mode.size();
    PlaneState {
        handle: scanout.surface.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::<f64, Buffer>::new(
                (source.x as f64, source.y as f64).into(),
                (source.width as f64, source.height as f64).into(),
            ),
            dst: Rectangle::<i32, Physical>::from_size(
                (i32::from(width), i32::from(height)).into(),
            ),
            transform,
            alpha: scanout.plane_properties.smithay_opaque_alpha,
            damage_clips: None,
            fb: framebuffer,
            fence: None,
        }),
    }
}

pub fn physical_rect(rect: PixelRect) -> Result<Rectangle<i32, Physical>, Box<dyn Error>> {
    Ok(Rectangle::new(
        (i32::try_from(rect.x)?, i32::try_from(rect.y)?).into(),
        (i32::try_from(rect.width)?, i32::try_from(rect.height)?).into(),
    ))
}

pub fn smithay_output_transform(transform: OutputTransform) -> Transform {
    match transform {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}
