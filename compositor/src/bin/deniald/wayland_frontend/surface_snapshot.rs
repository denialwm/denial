use std::error::Error;
use std::sync::Arc;

use denial_stagecraft::client_buffer::ShmPixelFormat;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_shm};
use smithay::wayland::shm::{BufferAccessError, BufferData, with_buffer_contents};
use smithay::wayland::single_pixel_buffer::{SinglePixelBufferUserData, get_single_pixel_buffer};

use super::super::flutter_runtime::{ShmSnapshotPool, ShmTextureFrame};
use super::surface_table::{SurfaceShmSpare, SurfaceShmState};

#[path = "shm_pixel_copy.rs"]
mod shm_pixel_copy;

const SHM_BYTES_PER_PIXEL: usize = 4;
const MAX_SHM_TEXTURE_DIMENSION: usize = 16_384;
const MAX_SHM_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
const MIN_SHM_CACHE_BUDGET_BYTES: usize = 256 * 1024 * 1024;
const MAX_SHM_CACHE_BUDGET_BYTES: usize = 512 * 1024 * 1024;
const SHM_CACHE_ATLAS_MULTIPLIER: usize = 4;
const MAX_SHM_DAMAGE_RECTS: usize = 16;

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

/// Clip buffer-coordinate damage rects `[x, y, w, h]` to `[0, width) x [0, height)`.
///
/// Returns `None` when the damage list is too fragmented (`> MAX_SHM_DAMAGE_RECTS`)
/// or covers at least 75% of the buffer area, signalling that a full copy is
/// cheaper and cleaner.
pub(super) fn clip_damage_rects(
    rects: &[[i32; 4]],
    width: u32,
    height: u32,
) -> Option<Vec<[u32; 4]>> {
    let total_pixels = u64::from(width).checked_mul(u64::from(height))?;
    if total_pixels == 0 {
        return None;
    }
    let max_x = i64::from(width);
    let max_y = i64::from(height);
    let mut clipped = Vec::with_capacity(rects.len().min(MAX_SHM_DAMAGE_RECTS));
    let mut damaged_pixels = 0u64;
    for &[x, y, w, h] in rects {
        if w <= 0 || h <= 0 {
            continue;
        }
        let x0 = i64::from(x).clamp(0, max_x);
        let y0 = i64::from(y).clamp(0, max_y);
        let x1 = (i64::from(x) + i64::from(w)).clamp(0, max_x);
        let y1 = (i64::from(y) + i64::from(h)).clamp(0, max_y);
        let cw = (x1 - x0) as u32;
        let ch = (y1 - y0) as u32;
        if cw == 0 || ch == 0 {
            continue;
        }
        if clipped.len() >= MAX_SHM_DAMAGE_RECTS {
            return None;
        }
        damaged_pixels = damaged_pixels.saturating_add(u64::from(cw) * u64::from(ch));
        if damaged_pixels.saturating_mul(4) >= total_pixels.saturating_mul(3) {
            return None;
        }
        clipped.push([x0 as u32, y0 as u32, cw, ch]);
    }
    Some(clipped)
}

/// Combine two already-clipped damage rect lists for double-buffer spare catch-up.
/// Returns `None` if the combined damage exceeds `MAX_SHM_DAMAGE_RECTS` or 75%
/// of the buffer area.
fn merge_clipped_damage(
    older: &[[u32; 4]],
    newer: &[[u32; 4]],
    width: u32,
    height: u32,
) -> Option<Vec<[u32; 4]>> {
    let total_pixels = u64::from(width).checked_mul(u64::from(height))?;
    if total_pixels == 0 || older.len().saturating_add(newer.len()) > MAX_SHM_DAMAGE_RECTS {
        return None;
    }
    let mut merged = Vec::with_capacity(older.len() + newer.len());
    let mut damaged_pixels = 0u64;
    for &rect in older.iter().chain(newer.iter()) {
        damaged_pixels = damaged_pixels.saturating_add(u64::from(rect[2]) * u64::from(rect[3]));
        if damaged_pixels.saturating_mul(4) >= total_pixels.saturating_mul(3) {
            return None;
        }
        merged.push(rect);
    }
    Some(merged)
}

fn native_format_for_wl_shm(format: wl_shm::Format) -> Result<ShmPixelFormat, String> {
    match format {
        wl_shm::Format::Argb8888 => Ok(ShmPixelFormat::Bgra8),
        wl_shm::Format::Xrgb8888 => Ok(ShmPixelFormat::Bgrx8),
        wl_shm::Format::Abgr8888 => Ok(ShmPixelFormat::Rgba8),
        wl_shm::Format::Xbgr8888 => Ok(ShmPixelFormat::Rgbx8),
        other => Err(format!("unsupported advertised SHM format {other:?}")),
    }
}

/// Copy only the damaged rectangles in native 4-byte format from `source` into
/// a tightly packed destination buffer (`layout.width * layout.height * 4` bytes).
///
/// # Safety
/// `source` must cover the validated `layout` inside a live `wl_shm` mapping,
/// and `dst` must point to `layout.payload_len` writable, non-overlapping bytes.
unsafe fn copy_native_rects(
    source: *const u8,
    layout: &ShmLayout,
    dst: *mut u8,
    rects: &[[u32; 4]],
) {
    for &[rx, ry, rw, rh] in rects {
        let rx = rx as usize;
        let ry = ry as usize;
        let rw = rw as usize;
        let rh = rh as usize;
        if rx == 0 && rw == layout.width && layout.stride == layout.row_bytes {
            // Contiguous full-width band: one single raw copy for all rows.
            let offset = ry * layout.row_bytes;
            // SAFETY: rect is clipped to `[0, width) x [0, height)` and stride == row_bytes.
            unsafe {
                shm_pixel_copy::copy_shm_native_8888(
                    source.add(layout.offset + offset),
                    dst.add(offset),
                    rw * rh,
                );
            }
        } else {
            for row in ry..(ry + rh) {
                let src_offset = layout.offset + row * layout.stride + rx * SHM_BYTES_PER_PIXEL;
                let dst_offset = row * layout.row_bytes + rx * SHM_BYTES_PER_PIXEL;
                // SAFETY: rect is clipped within validated source and packed destination bounds.
                unsafe {
                    shm_pixel_copy::copy_shm_native_8888(
                        source.add(src_offset),
                        dst.add(dst_offset),
                        rw,
                    );
                }
            }
        }
    }
}

/// Copy the entire buffer in native 4-byte format without swizzling or alpha rewrite.
///
/// # Safety
/// `source` must cover the validated `layout` inside a live `wl_shm` mapping,
/// and `dst` must point to `layout.payload_len` writable, non-overlapping bytes.
unsafe fn copy_native_full(source: *const u8, layout: &ShmLayout, dst: *mut u8) {
    if layout.stride == layout.row_bytes {
        // SAFETY: tightly packed source matches destination byte-for-byte.
        unsafe {
            shm_pixel_copy::copy_shm_native_8888(
                source.add(layout.offset),
                dst,
                layout.width * layout.height,
            );
        }
    } else {
        for row in 0..layout.height {
            // SAFETY: each row fits inside validated `layout` and `dst`.
            unsafe {
                shm_pixel_copy::copy_shm_native_8888(
                    source.add(layout.offset + row * layout.stride),
                    dst.add(row * layout.row_bytes),
                    layout.width,
                );
            }
        }
    }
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

/// Result of snapshotting a client SHM buffer.
pub(super) struct ShmSnapshotOutcome {
    pub(super) state: SurfaceShmState,
    /// True when a new revision was produced (false when damage was empty and
    /// the existing snapshot frame was kept unchanged).
    pub(super) revision_advanced: bool,
}

/// Snapshot raw `wl_shm` buffer memory into a pooled CPU `ShmTextureFrame`.
///
/// For non-cursor surfaces (`!track_transparency`):
/// - Preserves native `Bgra8` / `Bgrx8` / `Rgba8` / `Rgbx8` byte order with
///   zero CPU BGRA->RGBA swizzle and zero XRGB/XBGR alpha-fill loop.
/// - Applies damage-only partial updates whenever `previous` matches dimensions
///   and format and clipped damage covers less than 75% of the buffer, reusing
///   either the unique current buffer or the double-buffer spare with zero
///   full-frame copies.
/// - Avoids per-frame `gbm_bo_map`/`gbm_bo_unmap`.
///
/// For cursor surfaces (`track_transparency == true`):
/// - Keeps RGBA8 output with single-pass transparency tracking so software
///   hardware-cursor sampling continues to read RGBA8 directly.
///
/// # Safety
/// `source` must point to `pool_len` live bytes inside a SIGBUS-guarded SHM
/// mapping (e.g., inside `smithay::wayland::shm::with_buffer_contents`).
#[allow(clippy::too_many_arguments)]
unsafe fn snapshot_raw_shm_buffer(
    source: *const u8,
    pool_len: usize,
    data: BufferData,
    revision: u64,
    available_cache_bytes: usize,
    snapshot_pool: &Arc<ShmSnapshotPool>,
    track_transparency: bool,
    damage_rects: Option<&[[i32; 4]]>,
    snapshot_commit: Option<CommitCounter>,
    previous: &mut Option<SurfaceShmState>,
) -> Result<ShmSnapshotOutcome, Box<dyn Error>> {
    let native_format = native_format_for_wl_shm(data.format)?;
    let layout = validate_shm_layout(
        data.width,
        data.height,
        data.offset,
        data.stride,
        pool_len,
        available_cache_bytes,
    )?;
    let width_u32 = u32::try_from(layout.width)?;
    let height_u32 = u32::try_from(layout.height)?;

    if track_transparency {
        let (is_rgba_order, force_opaque) = match data.format {
            wl_shm::Format::Argb8888 => (false, false),
            wl_shm::Format::Xrgb8888 => (false, true),
            wl_shm::Format::Abgr8888 => (true, false),
            wl_shm::Format::Xbgr8888 => (true, true),
            format => return Err(format!("unsupported advertised SHM format {format:?}").into()),
        };
        let mut rgba = snapshot_pool.acquire(layout.payload_len);
        rgba.try_reserve_exact(layout.payload_len)
            .map_err(|error| format!("could not reserve SHM snapshot memory: {error}"))?;
        let mut transparent = true;
        for row in 0..layout.height {
            let src = unsafe { source.add(layout.offset + row * layout.stride) };
            let dst = unsafe { rgba.as_mut_ptr().add(row * layout.row_bytes) };
            // SAFETY: validated `layout` covers `src` and `rgba` has reserved capacity.
            let row_transparent = unsafe {
                if is_rgba_order {
                    shm_pixel_copy::copy_shm_rgba8888(src, dst, layout.width, force_opaque, transparent)
                } else {
                    shm_pixel_copy::copy_shm_8888(src, dst, layout.width, force_opaque, transparent)
                }
            };
            if transparent {
                transparent = row_transparent;
            }
        }
        // SAFETY: every byte in `0..layout.payload_len` was written above.
        unsafe { rgba.set_len(layout.payload_len) };
        let frame = ShmTextureFrame::new_pooled(
            width_u32,
            height_u32,
            revision,
            rgba,
            snapshot_pool,
            transparent,
        )?;
        *previous = None;
        return Ok(ShmSnapshotOutcome {
            state: SurfaceShmState {
                frame,
                snapshot_commit,
                spare: None,
            },
            revision_advanced: true,
        });
    }

    // Native zero-swizzle path with damage-only partial updates.
    let can_keep_spare = layout
        .payload_len
        .checked_mul(2)
        .is_some_and(|two_frames| two_frames <= available_cache_bytes);

    let previous_matches = previous.as_ref().is_some_and(|prev| {
        prev.frame.width() == width_u32
            && prev.frame.height() == height_u32
            && prev.frame.format() == native_format
            && prev.frame.rgba.pixels.is_some()
    });

    if previous_matches
        && let Some(raw_damage) = damage_rects
        && let Some(clipped) = clip_damage_rects(raw_damage, width_u32, height_u32)
    {
        let mut prev_state = previous.take().expect("checked above");
        if clipped.is_empty() {
            // Zero damaged pixels: keep the existing immutable frame unchanged.
            prev_state.snapshot_commit = snapshot_commit;
            if !can_keep_spare {
                prev_state.spare = None;
            }
            return Ok(ShmSnapshotOutcome {
                state: prev_state,
                revision_advanced: false,
            });
        }

        let prev_revision = prev_state.frame.revision;
        let SurfaceShmState {
            frame: prev_frame,
            spare: prev_spare,
            ..
        } = prev_state;

        // 1. If nobody else still holds `prev_frame`, reclaim its Vec directly
        //    and patch only the dirty spans (zero allocation, zero full copy).
        match prev_frame.try_take_pixels() {
            Ok((mut pixels, _)) => {
                debug_assert_eq!(pixels.len(), layout.payload_len);
                // SAFETY: `source` is validated and `pixels` has exact `layout.payload_len`.
                unsafe {
                    copy_native_rects(source, &layout, pixels.as_mut_ptr(), &clipped);
                }
                let updated_spare = prev_spare.and_then(|mut spare| {
                    if !can_keep_spare {
                        return None;
                    }
                    spare.accumulated_damage = spare.accumulated_damage.as_deref().and_then(|acc| {
                        merge_clipped_damage(acc, &clipped, width_u32, height_u32)
                    });
                    Some(spare)
                });
                let frame = ShmTextureFrame::new_pooled_with_format(
                    width_u32,
                    height_u32,
                    revision,
                    pixels,
                    native_format,
                    snapshot_pool,
                    false,
                    Some(prev_revision),
                    Some(clipped),
                )?;
                return Ok(ShmSnapshotOutcome {
                    state: SurfaceShmState {
                        frame,
                        snapshot_commit,
                        spare: updated_spare,
                    },
                    revision_advanced: true,
                });
            }
            Err(prev_frame) => {
                // 2. Steady-state double-buffer path: `prev_frame` is still
                //    held by the renderer, while `prev_spare` (N-2) has been
                //    released (`strong_count == 1`). Reclaim `prev_spare` and
                //    patch `accumulated_damage ∪ clipped` directly from SHM.
                if let Some(spare) = prev_spare
                    && spare.frame.width() == width_u32
                    && spare.frame.height() == height_u32
                    && spare.frame.format() == native_format
                    && let Some(acc) = spare.accumulated_damage.as_deref()
                    && let Some(combined) = merge_clipped_damage(acc, &clipped, width_u32, height_u32)
                    && let Ok((mut spare_pixels, _)) = spare.frame.try_take_pixels()
                {
                    debug_assert_eq!(spare_pixels.len(), layout.payload_len);
                    // SAFETY: `source` is validated and `spare_pixels` has exact `layout.payload_len`.
                    unsafe {
                        copy_native_rects(source, &layout, spare_pixels.as_mut_ptr(), &combined);
                    }
                    let next_spare = can_keep_spare.then(|| SurfaceShmSpare {
                        frame: prev_frame,
                        accumulated_damage: Some(clipped.clone()),
                    });
                    let frame = ShmTextureFrame::new_pooled_with_format(
                        width_u32,
                        height_u32,
                        revision,
                        spare_pixels,
                        native_format,
                        snapshot_pool,
                        false,
                        Some(prev_revision),
                        Some(clipped),
                    )?;
                    return Ok(ShmSnapshotOutcome {
                        state: SurfaceShmState {
                            frame,
                            snapshot_commit,
                            spare: next_spare,
                        },
                        revision_advanced: true,
                    });
                }

                // 3. First partial frame before a spare is available (or while
                //    both frames remain in flight): initialize a pooled buffer
                //    from `prev_frame`, patch only `clipped` from SHM, and save
                //    `prev_frame` as the double-buffer spare for subsequent commits.
                let mut pixels = snapshot_pool.acquire(layout.payload_len);
                pixels
                    .try_reserve_exact(layout.payload_len)
                    .map_err(|error| format!("could not reserve SHM snapshot memory: {error}"))?;
                pixels.extend_from_slice(prev_frame.raw_pixels());
                // SAFETY: `source` is validated and `pixels` is fully initialized with `layout.payload_len`.
                unsafe {
                    copy_native_rects(source, &layout, pixels.as_mut_ptr(), &clipped);
                }
                let next_spare = can_keep_spare.then(|| SurfaceShmSpare {
                    frame: prev_frame,
                    accumulated_damage: Some(clipped.clone()),
                });
                let frame = ShmTextureFrame::new_pooled_with_format(
                    width_u32,
                    height_u32,
                    revision,
                    pixels,
                    native_format,
                    snapshot_pool,
                    false,
                    Some(prev_revision),
                    Some(clipped),
                )?;
                return Ok(ShmSnapshotOutcome {
                    state: SurfaceShmState {
                        frame,
                        snapshot_commit,
                        spare: next_spare,
                    },
                    revision_advanced: true,
                });
            }
        }
    }

    // Full-copy path: first frame, size/format change, missing damage, or >= 75% damage.
    let mut pixels = previous
        .take()
        .and_then(|prev| {
            prev.frame
                .try_take_pixels()
                .ok()
                .map(|(mut buf, _)| {
                    buf.clear();
                    buf
                })
                .filter(|buf| buf.capacity() >= layout.payload_len)
                .or_else(|| {
                    prev.spare
                        .and_then(|spare| spare.frame.try_take_pixels().ok())
                        .map(|(mut buf, _)| {
                            buf.clear();
                            buf
                        })
                        .filter(|buf| buf.capacity() >= layout.payload_len)
                })
        })
        .unwrap_or_else(|| snapshot_pool.acquire(layout.payload_len));
    pixels
        .try_reserve_exact(layout.payload_len)
        .map_err(|error| format!("could not reserve SHM snapshot memory: {error}"))?;
    // SAFETY: `source` covers the validated `layout` and `pixels` has reserved
    // capacity for `layout.payload_len` bytes, all initialized by `copy_native_full`.
    unsafe {
        copy_native_full(source, &layout, pixels.as_mut_ptr());
        pixels.set_len(layout.payload_len);
    }
    let frame = ShmTextureFrame::new_pooled_with_format(
        width_u32,
        height_u32,
        revision,
        pixels,
        native_format,
        snapshot_pool,
        false,
        None,
        None,
    )?;
    Ok(ShmSnapshotOutcome {
        state: SurfaceShmState {
            frame,
            snapshot_commit,
            spare: None,
        },
        revision_advanced: true,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn snapshot_shm_buffer(
    buffer: &wl_buffer::WlBuffer,
    revision: u64,
    available_cache_bytes: usize,
    snapshot_pool: &Arc<ShmSnapshotPool>,
    track_transparency: bool,
    damage_rects: Option<&[[i32; 4]]>,
    snapshot_commit: Option<CommitCounter>,
    previous: &mut Option<SurfaceShmState>,
) -> Result<Option<ShmSnapshotOutcome>, Box<dyn Error>> {
    if let Ok(pixel) = get_single_pixel_buffer(buffer) {
        let frame = single_pixel_frame(pixel, revision)?;
        *previous = None;
        return Ok(Some(ShmSnapshotOutcome {
            state: SurfaceShmState {
                frame,
                snapshot_commit,
                spare: None,
            },
            revision_advanced: true,
        }));
    }
    let snapshot = with_buffer_contents(
        buffer,
        |source, pool_len, data: BufferData| -> Result<ShmSnapshotOutcome, Box<dyn Error>> {
            // SAFETY: `with_buffer_contents` holds the SIGBUS guard and live
            // pool mapping for the duration of this closure.
            unsafe {
                snapshot_raw_shm_buffer(
                    source,
                    pool_len,
                    data,
                    revision,
                    available_cache_bytes,
                    snapshot_pool,
                    track_transparency,
                    damage_rects,
                    snapshot_commit,
                    previous,
                )
            }
        },
    );
    match snapshot {
        Ok(snapshot) => snapshot.map(Some),
        Err(BufferAccessError::NotManaged) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pattern(width: usize, height: usize, stride: usize, seed: u8) -> Vec<u8> {
        let mut buf = vec![0xee; height * stride];
        for y in 0..height {
            for x in 0..width {
                let base = y * stride + x * 4;
                buf[base] = (x as u8).wrapping_add(seed);
                buf[base + 1] = (y as u8).wrapping_mul(3).wrapping_add(seed);
                buf[base + 2] = ((x + y) as u8).wrapping_add(seed);
                buf[base + 3] = 0x80u8.wrapping_add(seed);
            }
        }
        buf
    }

    fn packed_from_strided(src: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            out.extend_from_slice(&src[y * stride..y * stride + width * 4]);
        }
        out
    }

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

    #[test]
    fn clip_damage_rects_clips_bounds_and_falls_back_at_75_percent() {
        // Negative / out-of-bounds rects clip cleanly.
        let clipped = clip_damage_rects(&[[-5, -2, 10, 8], [95, 45, 20, 20], [10, 10, 0, 5]], 100, 50)
            .expect("small clipped damage stays partial");
        assert_eq!(clipped, vec![[0, 0, 5, 6], [95, 45, 5, 5]]);

        // 74% damage stays partial (74 * 100 = 7400 < 7500).
        assert!(clip_damage_rects(&[[0, 0, 74, 100]], 100, 100).is_some());
        // 75% damage falls back to full copy.
        assert!(clip_damage_rects(&[[0, 0, 75, 100]], 100, 100).is_none());
        // Too many fragments falls back to full copy.
        let many: Vec<[i32; 4]> = (0..17).map(|i| [i, 0, 1, 1]).collect();
        assert!(clip_damage_rects(&many, 100, 100).is_none());
    }

    #[test]
    fn partial_damage_matches_full_copy_and_preserves_native_bgra8_and_double_buffer_spare() {
        let pool = Arc::new(ShmSnapshotPool::new());
        let width = 16;
        let height = 12;
        let stride = width * 4 + 12; // padded stride
        let data = BufferData {
            offset: 0,
            width: width as i32,
            height: height as i32,
            stride: stride as i32,
            format: wl_shm::Format::Argb8888,
        };

        // Frame 1: initial full copy preserves native Bgra8 without swizzling.
        let mut shm = make_pattern(width, height, stride, 1);
        let mut prev = None;
        let out1 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                1,
                1024 * 1024,
                &pool,
                false,
                None,
                Some(CommitCounter::from(1usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert!(out1.revision_advanced);
        assert_eq!(out1.state.frame.format(), ShmPixelFormat::Bgra8);
        assert_eq!(
            out1.state.frame.raw_pixels(),
            packed_from_strided(&shm, width, height, stride)
        );
        assert_eq!(out1.state.frame.dirty_rects(), None);

        // Hold a renderer clone of frame 1 to exercise the steady-state
        // double-buffer spare path.
        let renderer_hold_1 = out1.state.frame.clone();
        prev = Some(out1.state);

        // Frame 2: damage [2, 3, 5, 4] (20 / 192 pixels = ~10%).
        for y in 3..7 {
            for x in 2..7 {
                let base = y * stride + x * 4;
                shm[base..base + 4].copy_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd]);
            }
        }
        let out2 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                2,
                1024 * 1024,
                &pool,
                false,
                Some(&[[2, 3, 5, 4]]),
                Some(CommitCounter::from(2usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert!(out2.revision_advanced);
        assert_eq!(out2.state.frame.previous_revision(), Some(1));
        assert_eq!(out2.state.frame.dirty_rects(), Some(&[[2, 3, 5, 4]][..]));
        assert_eq!(
            out2.state.frame.raw_pixels(),
            packed_from_strided(&shm, width, height, stride)
        );
        assert!(out2.state.spare.is_some());

        // Renderer moves to frame 2 and drops frame 1 -> spare now has strong_count == 1.
        let spare_ptr = out2.state.spare.as_ref().unwrap().frame.raw_pixels().as_ptr();
        let renderer_hold_2 = out2.state.frame.clone();
        drop(renderer_hold_1);
        prev = Some(out2.state);

        // Frame 3: damage [10, 1, 4, 3]; should reclaim frame 1's Vec directly!
        for y in 1..4 {
            for x in 10..14 {
                let base = y * stride + x * 4;
                shm[base..base + 4].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            }
        }
        let out3 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                3,
                1024 * 1024,
                &pool,
                false,
                Some(&[[10, 1, 4, 3]]),
                Some(CommitCounter::from(3usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert_eq!(out3.state.frame.raw_pixels().as_ptr(), spare_ptr);
        assert_eq!(out3.state.frame.previous_revision(), Some(2));
        assert_eq!(out3.state.frame.dirty_rects(), Some(&[[10, 1, 4, 3]][..]));
        // Must match full buffer byte-for-byte, including Frame 2's patch AND Frame 3's patch!
        assert_eq!(
            out3.state.frame.raw_pixels(),
            packed_from_strided(&shm, width, height, stride)
        );
        drop(renderer_hold_2);
    }

    #[test]
    fn size_or_format_change_falls_back_to_full_copy_and_preserves_bgrx8_without_alpha_rewrite() {
        let pool = Arc::new(ShmSnapshotPool::new());
        let shm1 = make_pattern(8, 8, 32, 2);
        let data1 = BufferData {
            offset: 0,
            width: 8,
            height: 8,
            stride: 32,
            format: wl_shm::Format::Argb8888,
        };
        let mut prev = None;
        let out1 = unsafe {
            snapshot_raw_shm_buffer(
                shm1.as_ptr(),
                shm1.len(),
                data1,
                1,
                1024 * 1024,
                &pool,
                false,
                None,
                None,
                &mut prev,
            )
        }
        .unwrap();
        prev = Some(out1.state);

        // Format changes to Xrgb8888 (Bgrx8): even with small damage rect, must do full copy
        // and preserve raw undefined alpha bytes (no CPU alpha overwrite loop).
        let mut shm2 = make_pattern(8, 8, 32, 9);
        shm2[3] = 0x00; // undefined X byte stays 0x00 in raw_pixels()
        let data2 = BufferData {
            format: wl_shm::Format::Xrgb8888,
            ..data1
        };
        let out2 = unsafe {
            snapshot_raw_shm_buffer(
                shm2.as_ptr(),
                shm2.len(),
                data2,
                2,
                1024 * 1024,
                &pool,
                false,
                Some(&[[0, 0, 1, 1]]),
                None,
                &mut prev,
            )
        }
        .unwrap();
        assert_eq!(out2.state.frame.format(), ShmPixelFormat::Bgrx8);
        assert_eq!(out2.state.frame.dirty_rects(), None);
        assert_eq!(out2.state.frame.raw_pixels(), shm2.as_slice());
        // Legacy RGBA8 fallback swizzles and forces alpha = 255.
        assert_eq!(
            &out2.state.frame.pixels()[0..4],
            &[shm2[2], shm2[1], shm2[0], 255]
        );

        // Size change also forces full copy.
        prev = Some(out2.state);
        let shm3 = make_pattern(10, 6, 40, 5);
        let data3 = BufferData {
            offset: 0,
            width: 10,
            height: 6,
            stride: 40,
            format: wl_shm::Format::Xrgb8888,
        };
        let out3 = unsafe {
            snapshot_raw_shm_buffer(
                shm3.as_ptr(),
                shm3.len(),
                data3,
                3,
                1024 * 1024,
                &pool,
                false,
                Some(&[[0, 0, 2, 2]]),
                None,
                &mut prev,
            )
        }
        .unwrap();
        assert_eq!((out3.state.frame.width(), out3.state.frame.height()), (10, 6));
        assert_eq!(out3.state.frame.dirty_rects(), None);
        assert_eq!(out3.state.frame.raw_pixels(), shm3.as_slice());
    }
}
