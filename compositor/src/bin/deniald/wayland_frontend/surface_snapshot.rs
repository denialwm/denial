use std::error::Error;
use std::sync::Arc;

use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_shm};
use smithay::wayland::shm::{BufferAccessError, BufferData, with_buffer_contents};
use smithay::wayland::single_pixel_buffer::{SinglePixelBufferUserData, get_single_pixel_buffer};

use super::super::flutter_runtime::{ShmSnapshotPool, ShmTextureFrame};

#[path = "shm_pixel_copy.rs"]
mod shm_pixel_copy;

const SHM_BYTES_PER_PIXEL: usize = 4;
const MAX_SHM_TEXTURE_DIMENSION: usize = 16_384;
const MAX_SHM_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
const MIN_SHM_CACHE_BUDGET_BYTES: usize = 256 * 1024 * 1024;
const MAX_SHM_CACHE_BUDGET_BYTES: usize = 512 * 1024 * 1024;
const SHM_CACHE_ATLAS_MULTIPLIER: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ShmLayout {
    width: usize,
    height: usize,
    offset: usize,
    stride: usize,
    row_bytes: usize,
    payload_len: usize,
}

pub(super) fn rgba_payload_len(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(SHM_BYTES_PER_PIXEL)
}

/// Keep enough CPU-backed SHM for at least two 8K frames, then scale with the
/// Flutter atlas. The upper bound avoids allowing a large or malicious output
/// layout to turn the snapshot cache into an unbounded memory reservation.
pub(super) fn shm_cache_budget_for_atlas(width: u32, height: u32) -> usize {
    rgba_payload_len(width, height)
        .unwrap_or(MAX_SHM_CACHE_BUDGET_BYTES)
        .saturating_mul(SHM_CACHE_ATLAS_MULTIPLIER)
        .clamp(MIN_SHM_CACHE_BUDGET_BYTES, MAX_SHM_CACHE_BUDGET_BYTES)
}

fn validate_shm_layout(
    width: i32,
    height: i32,
    offset: i32,
    stride: i32,
    pool_len: usize,
    available_cache_bytes: usize,
) -> Result<ShmLayout, &'static str> {
    let width = usize::try_from(width).map_err(|_| "SHM buffer has a negative width")?;
    let height = usize::try_from(height).map_err(|_| "SHM buffer has a negative height")?;
    if width == 0 || height == 0 {
        return Err("SHM buffer has an empty extent");
    }
    if width > MAX_SHM_TEXTURE_DIMENSION || height > MAX_SHM_TEXTURE_DIMENSION {
        return Err("SHM buffer exceeds the maximum texture dimension");
    }
    let offset = usize::try_from(offset).map_err(|_| "SHM buffer has a negative pool offset")?;
    let stride = usize::try_from(stride).map_err(|_| "SHM buffer has a negative stride")?;
    let row_bytes = width
        .checked_mul(SHM_BYTES_PER_PIXEL)
        .ok_or("SHM row byte count overflows usize")?;
    if stride < row_bytes {
        return Err("SHM buffer stride is smaller than one pixel row");
    }
    let last_row = (height - 1)
        .checked_mul(stride)
        .ok_or("SHM buffer row offset overflows usize")?;
    let required = offset
        .checked_add(last_row)
        .and_then(|end| end.checked_add(row_bytes))
        .ok_or("SHM buffer range overflows usize")?;
    if required > pool_len {
        return Err("SHM buffer range exceeds its pool");
    }
    let payload_len = row_bytes
        .checked_mul(height)
        .ok_or("SHM texture payload overflows usize")?;
    let allocation_limit = available_cache_bytes.min(MAX_SHM_SNAPSHOT_BYTES);
    if payload_len > allocation_limit {
        return Err("SHM texture payload exceeds the snapshot memory budget");
    }
    Ok(ShmLayout {
        width,
        height,
        offset,
        stride,
        row_bytes,
        payload_len,
    })
}

/// A `wp_single_pixel_buffer_manager_v1` buffer as the RGBA frame Flutter
/// composes for SHM clients: one premultiplied pixel, which the client
/// stretches over its surface with `wp_viewport`.
fn single_pixel_frame(
    pixel: &SinglePixelBufferUserData,
    revision: u64,
) -> Result<ShmTextureFrame, &'static str> {
    ShmTextureFrame::new_owned(1, 1, revision, pixel.rgba8888().to_vec())
}

pub(super) fn snapshot_shm_buffer(
    buffer: &wl_buffer::WlBuffer,
    revision: u64,
    available_cache_bytes: usize,
    snapshot_pool: &Arc<ShmSnapshotPool>,
    track_transparency: bool,
) -> Result<Option<ShmTextureFrame>, Box<dyn Error>> {
    if let Ok(pixel) = get_single_pixel_buffer(buffer) {
        return single_pixel_frame(pixel, revision)
            .map(Some)
            .map_err(Into::into);
    }
    let snapshot = with_buffer_contents(
        buffer,
        |source, pool_len, data: BufferData| -> Result<ShmTextureFrame, Box<dyn Error>> {
            let (is_rgba_order, force_opaque) = match data.format {
                wl_shm::Format::Argb8888 => (false, false),
                wl_shm::Format::Xrgb8888 => (false, true),
                wl_shm::Format::Abgr8888 => (true, false),
                wl_shm::Format::Xbgr8888 => (true, true),
                format => {
                    return Err(format!("unsupported advertised SHM format {format:?}").into());
                }
            };
            let layout = validate_shm_layout(
                data.width,
                data.height,
                data.offset,
                data.stride,
                pool_len,
                available_cache_bytes,
            )?;
            let copy_row = |src: *const u8, dst: *mut u8, track_row_transparency: bool| -> bool {
                // SAFETY: callers validate that src and dst cover one row of
                // `layout.width` pixels without overlap.
                unsafe {
                    if is_rgba_order {
                        shm_pixel_copy::copy_shm_rgba8888(
                            src,
                            dst,
                            layout.width,
                            force_opaque,
                            track_row_transparency,
                        )
                    } else {
                        shm_pixel_copy::copy_shm_8888(
                            src,
                            dst,
                            layout.width,
                            force_opaque,
                            track_row_transparency,
                        )
                    }
                }
            };
            if let Some(mut pending) = snapshot_pool
                .acquire_mapped(u32::try_from(layout.width)?, u32::try_from(layout.height)?)
            {
                let copied = pending.write(|destination, stride| {
                    let mut transparent = track_transparency;
                    for row in 0..layout.height {
                        // SAFETY: the validated SHM range is guarded by
                        // with_buffer_contents; pending.write checks destination
                        // stride/extent and owns an unpublished exclusive BO.
                        let src = unsafe { source.add(layout.offset + row * layout.stride) };
                        let dst = unsafe { destination.add(row * stride) };
                        if transparent {
                            transparent = copy_row(src, dst, true);
                        } else {
                            copy_row(src, dst, false);
                        }
                    }
                    transparent
                });
                match copied {
                    Ok(transparent) => {
                        return Ok(ShmTextureFrame::new_mapped(
                            u32::try_from(layout.width)?,
                            u32::try_from(layout.height)?,
                            revision,
                            pending.publish(),
                            transparent,
                        ));
                    }
                    Err(error) => snapshot_pool.disable_mapped(&error),
                }
            }
            let mut rgba = snapshot_pool.acquire(layout.payload_len);
            rgba.try_reserve_exact(layout.payload_len)
                .map_err(|error| format!("could not reserve SHM snapshot memory: {error}"))?;
            let mut transparent = track_transparency;
            for row in 0..layout.height {
                let source_offset = layout.offset + row * layout.stride;
                let destination_offset = row * layout.row_bytes;
                // SAFETY: `with_buffer_contents` guarantees that `source` is
                // live for this closure. The checked range above covers the
                // complete source row and `rgba` owns sufficient capacity for
                // its destination range, which may still be uninitialized.
                // Copying raw bytes avoids creating a Rust reference to SHM
                // that is writable from another process.
                let src = unsafe { source.add(source_offset) };
                let dst = unsafe { rgba.as_mut_ptr().add(destination_offset) };
                if transparent {
                    transparent = copy_row(src, dst, true);
                } else {
                    copy_row(src, dst, false);
                }
            }
            // SAFETY: capacity was reserved above and every byte in every
            // packed row was initialized by copy_row. Set length only after all
            // SHM accesses succeed; no zero-fill or second pass.
            unsafe { rgba.set_len(layout.payload_len) };
            ShmTextureFrame::new_pooled(
                u32::try_from(layout.width)?,
                u32::try_from(layout.height)?,
                revision,
                rgba,
                snapshot_pool,
                transparent,
            )
            .map_err(Into::into)
        },
    );
    match snapshot {
        Ok(snapshot) => snapshot.map(Some),
        Err(BufferAccessError::NotManaged) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod single_pixel_tests {
    use super::*;

    #[test]
    fn a_single_pixel_buffer_keeps_its_premultiplied_color() {
        let frame = single_pixel_frame(
            &SinglePixelBufferUserData {
                r: u32::MAX,
                g: u32::MAX / 2,
                b: 0,
                a: u32::MAX / 2,
            },
            7,
        )
        .unwrap();
        assert_eq!((frame.width(), frame.height()), (1, 1));
        assert_eq!(frame.pixels_if_single(), Some([255, 127, 0, 127]));
    }
}
