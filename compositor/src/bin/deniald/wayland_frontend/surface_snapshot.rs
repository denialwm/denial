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

/// Subtract `occ` from `r` and append the 0..=4 disjoint remaining strips to `out`.
fn subtract_rect(r: [u32; 4], occ: [u32; 4], out: &mut Vec<[u32; 4]>) {
    let [rx, ry, rw, rh] = r;
    let [ox, oy, ow, oh] = occ;
    let rx1 = rx.saturating_add(rw);
    let ry1 = ry.saturating_add(rh);
    let ox1 = ox.saturating_add(ow);
    let oy1 = oy.saturating_add(oh);
    let ix0 = rx.max(ox);
    let iy0 = ry.max(oy);
    let ix1 = rx1.min(ox1);
    let iy1 = ry1.min(oy1);
    if ix0 >= ix1 || iy0 >= iy1 {
        out.push(r);
        return;
    }
    if iy0 > ry {
        out.push([rx, ry, rw, iy0 - ry]);
    }
    if iy1 < ry1 {
        out.push([rx, iy1, rw, ry1 - iy1]);
    }
    if ix0 > rx {
        out.push([rx, iy0, ix0 - rx, iy1 - iy0]);
    }
    if ix1 < rx1 {
        out.push([ix1, iy0, rx1 - ix1, iy1 - iy0]);
    }
}

/// Clip buffer-coordinate rects `[x, y, w, h]` to `[0, width) x [0, height)`.
fn clip_rects_to_bounds(rects: &[[i32; 4]], width: u32, height: u32) -> Vec<[u32; 4]> {
    let max_x = i64::from(width);
    let max_y = i64::from(height);
    let mut clipped = Vec::with_capacity(rects.len());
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
        if cw > 0 && ch > 0 {
            clipped.push([x0 as u32, y0 as u32, cw, ch]);
        }
    }
    clipped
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

/// What a partial SHM snapshot copies, and what it leaves out of date.
#[derive(Debug, Default, Eq, PartialEq)]
struct ShmCopyPlan {
    /// Clipped rects to copy from the client's buffer.
    copy: Vec<[u32; 4]>,
    /// Rects the client drew that an opaque child covers. Skipping them is
    /// only safe while they are covered, so the caller must remember them.
    uncopied: Vec<[u32; 4]>,
}

/// Plan a partial copy: the new damage plus whatever earlier snapshots left in
/// `uncopied`, minus the opaque child subsurface `occluded_rects` (all in
/// parent buffer coordinates).
///
/// When `damage_rects` is missing, fragmented beyond `MAX_SHM_DAMAGE_RECTS`, or
/// covers >= 75% of the buffer (e.g. a GTK3 toplevel carrier under Firefox's
/// opaque WebRender subsurface sending full-window damage every frame),
/// occlusion is subtracted from the full buffer rect so only the visible border
/// is copied.
///
/// Returns `None` when the whole buffer has to be copied, which leaves nothing
/// out of date.
fn plan_shm_copy(
    damage_rects: Option<&[[i32; 4]]>,
    uncopied: &[[u32; 4]],
    occluded_rects: &[[i32; 4]],
    width: u32,
    height: u32,
) -> Option<ShmCopyPlan> {
    let total_pixels = u64::from(width).checked_mul(u64::from(height))?;
    if total_pixels == 0 {
        return None;
    }
    let occluders = clip_rects_to_bounds(occluded_rects, width, height);
    if occluders.is_empty() && uncopied.is_empty() {
        return clip_damage_rects(damage_rects?, width, height).map(|copy| ShmCopyPlan {
            copy,
            uncopied: Vec::new(),
        });
    }

    let full = [0, 0, width, height];
    let wanted = match damage_rects {
        Some(raw) => {
            let mut clipped = clip_rects_to_bounds(raw, width, height);
            let raw_area: u64 = clipped
                .iter()
                .map(|r| u64::from(r[2]) * u64::from(r[3]))
                .fold(0u64, u64::saturating_add);
            if clipped.len() > MAX_SHM_DAMAGE_RECTS
                || raw_area.saturating_mul(4) >= total_pixels.saturating_mul(3)
            {
                vec![full]
            } else {
                clipped.extend_from_slice(uncopied);
                clipped
            }
        }
        None => vec![full],
    };

    let mut still_uncopied = Vec::new();
    for rect in &wanted {
        for occluder in &occluders {
            if let Some(covered) = intersect_rects(*rect, *occluder) {
                add_uncopied_rect(&mut still_uncopied, covered);
            }
        }
    }

    let mut copy = wanted;
    let mut next = Vec::with_capacity(copy.len().min(MAX_SHM_DAMAGE_RECTS));
    for occluder in occluders {
        next.clear();
        for rect in &copy {
            subtract_rect(*rect, occluder, &mut next);
            if next.len() > MAX_SHM_DAMAGE_RECTS {
                return None;
            }
        }
        std::mem::swap(&mut copy, &mut next);
    }

    let mut copied_pixels = 0u64;
    for rect in &copy {
        copied_pixels = copied_pixels.saturating_add(u64::from(rect[2]) * u64::from(rect[3]));
        if copied_pixels.saturating_mul(4) >= total_pixels.saturating_mul(3) {
            return None;
        }
    }
    Some(ShmCopyPlan {
        copy,
        uncopied: still_uncopied,
    })
}

fn intersect_rects(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[0].saturating_add(a[2]).min(b[0].saturating_add(b[2]));
    let y1 = a[1].saturating_add(a[3]).min(b[1].saturating_add(b[3]));
    (x0 < x1 && y0 < y1).then(|| [x0, y0, x1 - x0, y1 - y0])
}

/// Adds `rect` unless the list already covers it. A list that grows past
/// `MAX_SHM_DAMAGE_RECTS` becomes its bounding box: copying more of the client's
/// current buffer than needed is always correct.
fn add_uncopied_rect(rects: &mut Vec<[u32; 4]>, rect: [u32; 4]) {
    if rects
        .iter()
        .any(|&known| intersect_rects(known, rect) == Some(rect))
    {
        return;
    }
    rects.retain(|&known| intersect_rects(known, rect) != Some(known));
    rects.push(rect);
    if rects.len() > MAX_SHM_DAMAGE_RECTS {
        let x0 = rects.iter().map(|r| r[0]).min().unwrap_or(0);
        let y0 = rects.iter().map(|r| r[1]).min().unwrap_or(0);
        let x1 = rects.iter().map(|r| r[0] + r[2]).max().unwrap_or(0);
        let y1 = rects.iter().map(|r| r[1] + r[3]).max().unwrap_or(0);
        rects.clear();
        rects.push([x0, y0, x1 - x0, y1 - y0]);
    }
}

/// Combine two already-clipped damage rect lists for double-buffer spare catch-up.
/// Deduplicates identical rects and returns `None` if the combined damage
/// exceeds `MAX_SHM_DAMAGE_RECTS` or 75% of the buffer area.
fn merge_clipped_damage(
    older: &[[u32; 4]],
    newer: &[[u32; 4]],
    width: u32,
    height: u32,
) -> Option<Vec<[u32; 4]>> {
    let total_pixels = u64::from(width).checked_mul(u64::from(height))?;
    if total_pixels == 0 {
        return None;
    }
    let mut merged = Vec::with_capacity(older.len().saturating_add(newer.len()).min(MAX_SHM_DAMAGE_RECTS));
    let mut damaged_pixels = 0u64;
    for &rect in older.iter().chain(newer.iter()) {
        if merged.contains(&rect) {
            continue;
        }
        if merged.len() >= MAX_SHM_DAMAGE_RECTS {
            return None;
        }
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
    occluded_rects: &[[i32; 4]],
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
                uncopied: Vec::new(),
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

    let plan = previous
        .as_ref()
        .filter(|_| previous_matches)
        .and_then(|prev| {
            plan_shm_copy(
                damage_rects,
                &prev.uncopied,
                occluded_rects,
                width_u32,
                height_u32,
            )
        });
    if let Some(ShmCopyPlan {
        copy: clipped,
        uncopied,
    }) = plan
    {
        let mut prev_state = previous.take().expect("checked above");
        if clipped.is_empty() {
            // No visible damage: keep the existing immutable frame unchanged.
            prev_state.snapshot_commit = snapshot_commit;
            prev_state.uncopied = uncopied;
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
                        uncopied,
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
                            uncopied,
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
                        uncopied,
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
            uncopied: Vec::new(),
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
    occluded_rects: &[[i32; 4]],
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
                uncopied: Vec::new(),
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
                    occluded_rects,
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
                &[],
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
                &[],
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
                &[],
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
                &[],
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
                &[],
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
                &[],
                None,
                &mut prev,
            )
        }
        .unwrap();
        assert_eq!((out3.state.frame.width(), out3.state.frame.height()), (10, 6));
        assert_eq!(out3.state.frame.dirty_rects(), None);
        assert_eq!(out3.state.frame.raw_pixels(), shm3.as_slice());
    }

    #[test]
    fn occlusion_subtraction_handles_firefox_93_percent_carrier_and_zero_copy_occluded_damage() {
        // Firefox GTK3 toplevel carrier at roadstr 1220x2712 with an opaque
        // WebRender child covering [0, 190, 1220, 2522] (~93% occluded).
        let (w, h) = (1220u32, 2712u32);
        let webrender = [[0i32, 190, 1220, 2522]];

        // Full-window damage (100% >= 75%) shrinks to ONLY the 7% top chrome bar.
        let visible = plan_shm_copy(Some(&[[0, 0, w as i32, h as i32]]), &[], &webrender, w, h)
            .expect("93%-occluded full damage must stay on partial path");
        assert_eq!(visible.copy, vec![[0, 0, 1220, 190]]);
        assert_eq!(visible.uncopied, vec![[0, 190, 1220, 2522]]);

        // Missing damage (`None`) also subtracts occlusion from [0, 0, w, h].
        let visible_none = plan_shm_copy(None, &[], &webrender, w, h)
            .expect("missing damage with 93% occlusion must stay on partial path");
        assert_eq!(visible_none, visible);

        // Damage strictly inside the opaque WebRender child produces zero copy
        // work, and is remembered.
        let hidden = plan_shm_copy(Some(&[[40, 220, 900, 1800]]), &[], &webrender, w, h)
            .expect("occluded damage returns empty list");
        assert!(hidden.copy.is_empty());
        assert_eq!(hidden.uncopied, vec![[40, 220, 900, 1800]]);

        // Centered opaque child splits full buffer into 4 exact disjoint border strips.
        let strips = plan_shm_copy(Some(&[[0, 0, 100, 100]]), &[], &[[10, 20, 80, 70]], 100, 100)
            .expect("centered 56%-occluded rect stays partial (44% < 75%)")
            .copy;
        assert_eq!(
            strips,
            vec![
                [0, 0, 100, 20],  // top
                [0, 90, 100, 10], // bottom
                [0, 20, 10, 70],  // left
                [90, 20, 10, 70], // right
            ]
        );
        let area: u32 = strips.iter().map(|r| r[2] * r[3]).sum();
        assert_eq!(area, 100 * 100 - 80 * 70);

        // Deduplication in merge_clipped_damage avoids doubling identical border spans.
        let merged = merge_clipped_damage(&visible.copy, &visible.copy, w, h).expect("deduplicated merge");
        assert_eq!(merged, vec![[0, 0, 1220, 190]]);
    }

    #[test]
    fn snapshot_subtracts_opaque_child_from_full_damage_and_skips_occluded_pixels() {
        let pool = Arc::new(ShmSnapshotPool::new());
        let width = 40;
        let height = 100;
        let stride = width * 4;
        let data = BufferData {
            offset: 0,
            width: width as i32,
            height: height as i32,
            stride: stride as i32,
            format: wl_shm::Format::Argb8888,
        };
        // Opaque child covers rows 7..100 (93% of carrier surface).
        let occluders = [[0i32, 7, width as i32, (height - 7) as i32]];

        // Frame 1: initial snapshot initializes the whole buffer cleanly.
        let mut shm = make_pattern(width, height, stride, 1);
        let mut prev = None;
        // SAFETY: `shm` covers `data` cleanly.
        let out1 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                1,
                4 * 1024 * 1024,
                &pool,
                false,
                None,
                &occluders,
                Some(CommitCounter::from(1usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert!(out1.revision_advanced);
        assert_eq!(out1.state.frame.dirty_rects(), None);
        let frame1_snapshot = out1.state.frame.raw_pixels().to_vec();
        prev = Some(out1.state);

        // Frame 2: client mutates EVERYTHING and sends full-buffer damage,
        // but 93% is occluded by the opaque child. Only rows 0..7 must be copied!
        for y in 0..height {
            for x in 0..width {
                let base = y * stride + x * 4;
                shm[base..base + 4].copy_from_slice(&[0xfe, 0xed, 0xfa, 0xce]);
            }
        }
        // SAFETY: `shm` covers `data` cleanly.
        let out2 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                2,
                4 * 1024 * 1024,
                &pool,
                false,
                Some(&[[0, 0, width as i32, height as i32]]),
                &occluders,
                Some(CommitCounter::from(2usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert!(out2.revision_advanced);
        assert_eq!(out2.state.frame.previous_revision(), Some(1));
        assert_eq!(out2.state.frame.dirty_rects(), Some(&[[0, 0, width as u32, 7]][..]));
        // Top 7 visible rows match the new SHM bytes.
        assert_eq!(
            &out2.state.frame.raw_pixels()[..7 * stride],
            &shm[..7 * stride]
        );
        // Occluded 93 rows were skipped and retain Frame 1's untouched bytes.
        assert_eq!(
            &out2.state.frame.raw_pixels()[7 * stride..],
            &frame1_snapshot[7 * stride..]
        );
        prev = Some(out2.state);

        // Frame 3: client sends damage strictly inside the occluded child ->
        // zero copy and revision does NOT advance.
        // SAFETY: `shm` covers `data` cleanly.
        let out3 = unsafe {
            snapshot_raw_shm_buffer(
                shm.as_ptr(),
                shm.len(),
                data,
                3,
                4 * 1024 * 1024,
                &pool,
                false,
                Some(&[[5, 10, 30, 80]]),
                &occluders,
                Some(CommitCounter::from(3usize)),
                &mut prev,
            )
        }
        .unwrap();
        assert!(!out3.revision_advanced);
        assert_eq!(out3.state.frame.revision, 2);
    }

    #[test]
    fn uncopied_rects_stay_until_uncovered_and_collapse_to_their_bounds() {
        // Nothing new drawn, still covered: nothing to copy, nothing forgotten.
        let covered = plan_shm_copy(Some(&[]), &[[0, 20, 100, 80]], &[[0, 20, 100, 80]], 100, 100)
            .expect("partial");
        assert!(covered.copy.is_empty());
        assert_eq!(covered.uncopied, vec![[0, 20, 100, 80]]);

        // The child shrinks: the uncovered part is copied, the rest waits.
        let shrunk = plan_shm_copy(Some(&[]), &covered.uncopied, &[[0, 60, 100, 40]], 100, 100)
            .expect("partial");
        assert_eq!(shrunk.copy, vec![[0, 20, 100, 40]]);
        assert_eq!(shrunk.uncopied, vec![[0, 60, 100, 40]]);

        // The child goes: the rest is copied.
        let gone = plan_shm_copy(Some(&[]), &shrunk.uncopied, &[], 100, 100).expect("partial");
        assert_eq!(gone.copy, vec![[0, 60, 100, 40]]);
        assert!(gone.uncopied.is_empty());

        // Uncovering most of the buffer copies all of it.
        assert!(plan_shm_copy(Some(&[]), &covered.uncopied, &[], 100, 100).is_none());

        let mut rects = Vec::new();
        for index in 0..=MAX_SHM_DAMAGE_RECTS as u32 {
            add_uncopied_rect(&mut rects, [index * 4, index * 2, 2, 2]);
        }
        assert_eq!(rects, vec![[0, 0, 66, 34]]);
        // Already covered by the list.
        add_uncopied_rect(&mut rects, [5, 5, 10, 10]);
        assert_eq!(rects.len(), 1);
    }

    /// Whatever the client draws, wherever opaque children sit and however
    /// long the renderer holds frames, every pixel a snapshot does not list as
    /// uncopied matches the client's buffer.
    #[test]
    fn snapshots_match_the_buffer_everywhere_no_opaque_child_covers() {
        let pool = Arc::new(ShmSnapshotPool::new());
        let (width, height) = (32usize, 32usize);
        let stride = width * 4;
        let data = BufferData {
            offset: 0,
            width: width as i32,
            height: height as i32,
            stride: stride as i32,
            format: wl_shm::Format::Argb8888,
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = |bound: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as i32
        };
        let mut shm = make_pattern(width, height, stride, 1);
        let mut previous = None;
        let mut held = std::collections::VecDeque::new();
        let mut child: Option<[i32; 4]> = None;
        let (mut skipped, mut uncovered) = (0, 0);
        for step in 1..=4000u64 {
            // The child moves, resizes or goes, in half of the steps without
            // any commit of the parent.
            if random(4) == 0 {
                child = (random(4) != 0)
                    .then(|| [random(24), random(24), 1 + random(32), 1 + random(32)]);
            }
            let mut damage = Vec::new();
            if random(2) == 0 {
                for _ in 0..1 + random(3) {
                    let (x, y) = (random(32), random(32));
                    let rect = [x, y, 1 + random(32 - x), 1 + random(32 - y)];
                    for row in rect[1]..rect[1] + rect[3] {
                        for column in rect[0]..rect[0] + rect[2] {
                            let at = row as usize * stride + column as usize * 4;
                            shm[at..at + 4].copy_from_slice(&(step as u32).to_ne_bytes());
                        }
                    }
                    damage.push(rect);
                }
            }
            let had_uncopied = previous
                .as_ref()
                .is_some_and(|state: &SurfaceShmState| !state.uncopied.is_empty());
            // SAFETY: `shm` covers `data`.
            let outcome = unsafe {
                snapshot_raw_shm_buffer(
                    shm.as_ptr(),
                    shm.len(),
                    data,
                    step,
                    4 * 1024 * 1024,
                    &pool,
                    false,
                    Some(&damage),
                    child.as_slice(),
                    Some(CommitCounter::from(step as usize)),
                    &mut previous,
                )
            }
            .unwrap();
            let state = outcome.state;
            skipped += usize::from(!state.uncopied.is_empty());
            uncovered += usize::from(had_uncopied && state.uncopied.is_empty());
            let within = |rect: &[i32; 4], x: i32, y: i32| {
                (rect[0]..rect[0] + rect[2]).contains(&x)
                    && (rect[1]..rect[1] + rect[3]).contains(&y)
            };
            for (at, (shown, drawn)) in state
                .frame
                .raw_pixels()
                .chunks_exact(4)
                .zip(shm.chunks_exact(4))
                .enumerate()
            {
                let (x, y) = ((at % width) as i32, (at / width) as i32);
                assert!(
                    shown == drawn || child.as_ref().is_some_and(|child| within(child, x, y)),
                    "step {step}: stale pixel at {x},{y} with child {child:?}"
                );
            }
            // The renderer holds the last frame or two, as it does on screen.
            held.push_back(state.frame.clone());
            while held.len() > random(3) as usize {
                held.pop_front();
            }
            previous = Some(state);
        }
        assert!(skipped > 500 && uncovered > 100, "{skipped} {uncovered}");
    }
}
