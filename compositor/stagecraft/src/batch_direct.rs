//! Overlap-preserving 2D UI draw batcher for contiguous runs of direct
//! `Step::Shapes` and `Step::TexQuads` between `Step::Draws` / `Step::Material`
//! barriers.
//!
//! Performance architecture:
//! - Zero per-frame heap allocations in steady state via `BatchDirectScratch`
//!   (reusable item arrays, per-layer SoA slabs, flat `reordered_refs` arena,
//!   and ping-pong `old_steps`/`old_shapes`/`old_tex_quads` backing storage).
//! - Contiguous 32-byte-aligned SoA rect blocks (`SoaBlock`) padded with
//!   non-overlapping `[+inf, +inf, -inf, -inf]` sentinels.
//! - Hand-rolled AArch64 NEON inline `asm!` (2x-unrolled 8 rects/iter using
//!   `ldp q` + `fcmgt.4s` + `and.16b` + `orr` + `umaxv`), x86-64 runtime-
//!   detected AVX2 (8 rects/iter via `_mm256_cmp_ps::<_CMP_LT_OQ>` +
//!   `_mm256_movemask_ps`) and SSE2 baseline (4+4 rects/iter), plus scalar
//!   fallback for other targets.
//! - Homogeneous-layer fast path and `len == 1` union-hit shortcut: if a layer
//!   has a single member and its union AABB overlaps the query rect, the single
//!   member is guaranteed to overlap without scanning its SoA block.
//! - Complete elimination of `slice::sort_unstable_by_key` (quicksort):
//!   items are emitted layer-by-layer in original ascending `orig` order using:
//!   - Tier 1 (homogeneous layer): direct sequential copy, O(N).
//!   - Tier 2 (bindless / shape-only layer, `bucket.1 == 0 && bucket.0 < 12`):
//!     12-slot stack intrusive lists + `u16` bitmask `trailing_zeros()`, O(N),
//!     zero comparisons.
//!   - Tier 3 (non-bindless multi-texture layer): O(N) generation-stamped
//!     intrusive grouping + insertion/heapsort on distinct buckets K only.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

#[cfg(test)]
use std::cell::RefCell;
use std::sync::Arc;

use super::{
    Staged, Step, clone_step, device, pad_direct_quad, record, rects_overlap_f32,
    shape_batch_bucket, tex_batch_bucket,
};

const MAX_CHUNK: usize = 512;
const NONE_U16: u16 = u16::MAX;
const SHAPE_STEP: u32 = u32::MAX;
const SMALL_PROG_COUNT: usize = 12;
const BUCKET_HT_LEN: usize = 1024;
const BUCKET_HT_MASK: usize = BUCKET_HT_LEN - 1;

#[cfg(target_arch = "x86_64")]
const BLOCK_WIDTH: usize = 8;
#[cfg(not(target_arch = "x86_64"))]
const BLOCK_WIDTH: usize = 4;

/// Number of leaf `SoaBlock`s summarized by one coarse bounding box in
/// `LayerSlab::group_unions` (32 rects/group on x86-64, 16 rects/group on AArch64).
const GROUP_BLOCKS: usize = 4;

/// 32-byte-aligned SoA rectangle block (`[min_x, min_y, max_x, max_y]`).
///
/// Unused tail lanes are filled with `[+inf, +inf, -inf, -inf]`, which can
/// never satisfy `qx0 < max_x && min_x < qx1 && qy0 < max_y && min_y < qy1`
/// for any IEEE-754 `f32` query (including infinities and NaNs).
#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct SoaBlock {
    min_x: [f32; BLOCK_WIDTH],
    min_y: [f32; BLOCK_WIDTH],
    max_x: [f32; BLOCK_WIDTH],
    max_y: [f32; BLOCK_WIDTH],
}

const _: () = {
    #[cfg(not(target_arch = "x86_64"))]
    {
        assert!(core::mem::size_of::<SoaBlock>() == 64);
        assert!(core::mem::offset_of!(SoaBlock, min_x) == 0);
        assert!(core::mem::offset_of!(SoaBlock, min_y) == 16);
        assert!(core::mem::offset_of!(SoaBlock, max_x) == 32);
        assert!(core::mem::offset_of!(SoaBlock, max_y) == 48);
    }
    #[cfg(target_arch = "x86_64")]
    {
        assert!(core::mem::size_of::<SoaBlock>() == 128);
        assert!(core::mem::offset_of!(SoaBlock, min_x) == 0);
        assert!(core::mem::offset_of!(SoaBlock, min_y) == 32);
        assert!(core::mem::offset_of!(SoaBlock, max_x) == 64);
        assert!(core::mem::offset_of!(SoaBlock, max_y) == 96);
    }
    assert!(core::mem::align_of::<SoaBlock>() == 32);
};

impl SoaBlock {
    const SENTINEL: Self = Self {
        min_x: [f32::INFINITY; BLOCK_WIDTH],
        min_y: [f32::INFINITY; BLOCK_WIDTH],
        max_x: [f32::NEG_INFINITY; BLOCK_WIDTH],
        max_y: [f32::NEG_INFINITY; BLOCK_WIDTH],
    };

    #[inline(always)]
    fn set(&mut self, lane: usize, rect: [f32; 4]) {
        self.min_x[lane] = rect[0];
        self.min_y[lane] = rect[1];
        self.max_x[lane] = rect[2];
        self.max_y[lane] = rect[3];
    }

    #[inline(always)]
    fn union_lane(&mut self, lane: usize, rect: [f32; 4]) {
        self.min_x[lane] = self.min_x[lane].min(rect[0]);
        self.min_y[lane] = self.min_y[lane].min(rect[1]);
        self.max_x[lane] = self.max_x[lane].max(rect[2]);
        self.max_y[lane] = self.max_y[lane].max(rect[3]);
    }
}

/// Compact 8-byte reference to either a `Shape` or a `TexQuad` item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ItemRef {
    idx: u32,
    /// `SHAPE_STEP` (`u32::MAX`) for `Shape`, otherwise source step index.
    step_idx: u32,
}

impl ItemRef {
    #[inline(always)]
    const fn shape(idx: u32) -> Self {
        Self {
            idx,
            step_idx: SHAPE_STEP,
        }
    }

    #[inline(always)]
    const fn tex_quad(idx: u32, step_idx: usize) -> Self {
        debug_assert!(step_idx < SHAPE_STEP as usize);
        Self {
            idx,
            step_idx: step_idx as u32,
        }
    }
}

#[derive(Clone, Copy)]
enum RunPlan {
    Passthrough(usize, usize),
    /// Slice `[start..end]` inside `BatchDirectScratch::reordered_refs`.
    Reordered(usize, usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitKind {
    None,
    Same,
    Diff,
}

#[derive(Clone, Copy)]
struct LayerBucket {
    key: (u8, u64),
    head: u16,
    tail: u16,
}

struct LayerSlab {
    first_bucket: (u8, u64),
    len: u16,
    homogeneous: bool,
    all_small_prog: bool,
    inline_members: [u16; BLOCK_WIDTH],
    inline_block: SoaBlock,
    extra_blocks: Vec<SoaBlock>,
    /// Coarse SIMD bounding boxes summarizing each `GROUP_BLOCKS` slice of
    /// `extra_blocks` (16-32 rects per lane, <= 8 blocks even at `MAX_CHUNK`).
    group_unions: Vec<SoaBlock>,
    extra_members: Vec<u16>,
}

impl LayerSlab {
    #[inline]
    fn new() -> Self {
        Self {
            first_bucket: (0, 0),
            len: 0,
            homogeneous: true,
            all_small_prog: true,
            inline_members: [0; BLOCK_WIDTH],
            inline_block: SoaBlock::SENTINEL,
            extra_blocks: Vec::new(),
            group_unions: Vec::new(),
            extra_members: Vec::new(),
        }
    }

    #[inline(always)]
    fn reset_with_first(&mut self, rect: [f32; 4], bucket: (u8, u64), local_idx: u16) {
        self.first_bucket = bucket;
        self.len = 1;
        self.homogeneous = true;
        self.all_small_prog = bucket.1 == 0 && (bucket.0 as usize) < SMALL_PROG_COUNT;
        self.inline_block = SoaBlock::SENTINEL;
        self.inline_block.set(0, rect);
        self.inline_members[0] = local_idx;
        self.extra_blocks.clear();
        self.group_unions.clear();
        self.extra_members.clear();
    }

    #[inline(always)]
    fn push(&mut self, rect: [f32; 4], bucket: (u8, u64), local_idx: u16) {
        if bucket != self.first_bucket {
            self.homogeneous = false;
        }
        if bucket.1 != 0 || (bucket.0 as usize) >= SMALL_PROG_COUNT {
            self.all_small_prog = false;
        }
        let pos = self.len as usize;
        if pos < BLOCK_WIDTH {
            self.inline_block.set(pos, rect);
            self.inline_members[pos] = local_idx;
        } else {
            let extra_pos = pos - BLOCK_WIDTH;
            let block_idx = extra_pos / BLOCK_WIDTH;
            let lane = extra_pos % BLOCK_WIDTH;
            if lane == 0 {
                self.extra_blocks.push(SoaBlock::SENTINEL);
            }
            self.extra_blocks[block_idx].set(lane, rect);
            self.extra_members.push(local_idx);

            let g_idx = block_idx / GROUP_BLOCKS;
            let g_block = g_idx / BLOCK_WIDTH;
            let g_lane = g_idx % BLOCK_WIDTH;
            if lane == 0 && block_idx.is_multiple_of(GROUP_BLOCKS) {
                if g_lane == 0 {
                    self.group_unions.push(SoaBlock::SENTINEL);
                }
                self.group_unions[g_block].set(g_lane, rect);
            } else {
                self.group_unions[g_block].union_lane(g_lane, rect);
            }
        }
        self.len += 1;
    }
}

/// Reusable scratch storage for `batch_direct_steps_with_scratch`.
///
/// Kept on `StageScratch` so steady-state frames incur zero heap allocations.
#[derive(Default)]
pub(super) struct BatchDirectScratch {
    run_plans: Vec<RunPlan>,
    items_rect: Vec<[f32; 4]>,
    items_bucket: Vec<(u8, u64)>,
    items_ref: Vec<ItemRef>,
    reordered_refs: Vec<ItemRef>,
    /// Compact 16-byte-stride AABB unions per active layer (separate from
    /// `LayerSlab` so the top-down union scan touches 4 unions per cache line).
    layer_unions: Vec<[f32; 4]>,
    layers: Vec<LayerSlab>,
    /// Intrusive next-pointer array (`len == MAX_CHUNK`, lazily initialized once).
    next_in_bucket: Vec<u16>,
    /// Distinct buckets for Tier-3 (non-bindless multi-texture) layer emission.
    layer_buckets: Vec<LayerBucket>,
    /// Generation-stamped open-addressed table for Tier-3 bucket deduplication.
    bucket_ht_gen: u32,
    bucket_ht_stamp: Vec<u32>,
    bucket_ht_slot: Vec<u16>,
    /// Ping-pong backing buffers swapped with `staged.{steps,shapes,tex_quads}`.
    old_steps: Vec<Step>,
    old_shapes: Vec<record::Shape>,
    old_tex_quads: Vec<record::TexQuad>,
}

impl BatchDirectScratch {
    /// Drops any GPU resource references while preserving heap capacities.
    pub(super) fn clear_handles(&mut self) {
        self.old_steps.clear();
    }

    #[inline]
    fn ensure_next_in_bucket(&mut self) {
        if self.next_in_bucket.len() < MAX_CHUNK {
            self.next_in_bucket.resize(MAX_CHUNK, NONE_U16);
        }
    }

    #[inline]
    fn begin_bucket_ht(&mut self) -> u32 {
        if self.bucket_ht_stamp.len() < BUCKET_HT_LEN {
            self.bucket_ht_stamp.resize(BUCKET_HT_LEN, 0);
            self.bucket_ht_slot.resize(BUCKET_HT_LEN, 0);
            self.bucket_ht_gen = 0;
        }
        self.bucket_ht_gen = self.bucket_ht_gen.wrapping_add(1);
        if self.bucket_ht_gen == 0 {
            self.bucket_ht_stamp.fill(0);
            self.bucket_ht_gen = 1;
        }
        self.bucket_ht_gen
    }
}

#[cfg(test)]
thread_local! {
    static FALLBACK_SCRATCH: RefCell<BatchDirectScratch> = RefCell::new(BatchDirectScratch::default());
}

// ---------------------------------------------------------------------------
// Architecture-specific SIMD SoA overlap scanners
// ---------------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
mod simd_neon {
    use core::arch::aarch64::{float32x4_t, vdupq_n_f32};

    use super::{BLOCK_WIDTH, GROUP_BLOCKS, HitKind, LayerSlab, SoaBlock};

    #[derive(Clone, Copy)]
    pub(super) struct SimdQuery {
        qx0: float32x4_t,
        qy0: float32x4_t,
        qx1: float32x4_t,
        qy1: float32x4_t,
    }

    impl SimdQuery {
        #[inline(always)]
        pub(super) fn new(rect: [f32; 4]) -> Self {
            // SAFETY: Baseline AArch64 NEON intrinsics with no memory access.
            unsafe {
                Self {
                    qx0: vdupq_n_f32(rect[0]),
                    qy0: vdupq_n_f32(rect[1]),
                    qx1: vdupq_n_f32(rect[2]),
                    qy1: vdupq_n_f32(rect[3]),
                }
            }
        }
    }

    /// Scans one 4-rect `SoaBlock` using AArch64 NEON inline assembly.
    ///
    /// Returns a 4-bit mask where bit `i` is 1 iff lane `i` strictly overlaps `q`.
    #[inline(always)]
    pub(super) fn scan_one_block(q: SimdQuery, block: &SoaBlock) -> u32 {
        let ptr = core::ptr::from_ref(block);
        let mut mask: u32 = 0;
        // SAFETY: `block` is a valid, 32-byte-aligned 64-byte `SoaBlock`
        // (layout verified by compile-time assertions). The asm reads only
        // `[ptr..ptr+64]`, touches no stack, and modifies no condition flags.
        unsafe {
            core::arch::asm!(
                "ldp {a_x0:q}, {a_y0:q}, [{ptr}]",
                "ldp {a_x1:q}, {a_y1:q}, [{ptr}, #32]",
                "fcmgt {m0:v}.4s, {a_x1:v}.4s, {qx0:v}.4s",
                "fcmgt {t0:v}.4s, {qx1:v}.4s, {a_x0:v}.4s",
                "fcmgt {t1:v}.4s, {a_y1:v}.4s, {qy0:v}.4s",
                "fcmgt {t2:v}.4s, {qy1:v}.4s, {a_y0:v}.4s",
                "and {m0:v}.16b, {m0:v}.16b, {t0:v}.16b",
                "and {t1:v}.16b, {t1:v}.16b, {t2:v}.16b",
                "and {m0:v}.16b, {m0:v}.16b, {t1:v}.16b",
                "umaxv {t0:s}, {m0:v}.4s",
                "fmov {tx:w}, {t0:s}",
                "cbz {tx:w}, 2f",
                "umov {tx}, {m0:v}.d[0]",
                "umov {ty}, {m0:v}.d[1]",
                "and {mask:w}, {tx:w}, #1",
                "lsr {tx}, {tx}, #31",
                "and {tx:w}, {tx:w}, #2",
                "orr {mask:w}, {mask:w}, {tx:w}",
                "and {tx:w}, {ty:w}, #1",
                "orr {mask:w}, {mask:w}, {tx:w}, lsl #2",
                "lsr {ty}, {ty}, #29",
                "and {ty:w}, {ty:w}, #8",
                "orr {mask:w}, {mask:w}, {ty:w}",
                "2:",
                ptr = in(reg) ptr,
                qx0 = in(vreg) q.qx0,
                qy0 = in(vreg) q.qy0,
                qx1 = in(vreg) q.qx1,
                qy1 = in(vreg) q.qy1,
                mask = inout(reg) mask,
                tx = out(reg) _,
                ty = out(reg) _,
                a_x0 = out(vreg) _,
                a_y0 = out(vreg) _,
                a_x1 = out(vreg) _,
                a_y1 = out(vreg) _,
                m0 = out(vreg) _,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                options(readonly, nostack, preserves_flags),
            );
        }
        mask
    }

    /// Scans `blocks` in reverse (newest block first) using a 2x-unrolled
    /// (8 rects/iter) AArch64 NEON inline assembly loop with a single-block tail.
    ///
    /// Returns `(hit_block_idx, mask_4bit)` for the highest-index overlapping
    /// block, or `(0, 0)` when no rectangle in `blocks` overlaps `q`.
    #[inline]
    pub(super) fn scan_blocks_rev(q: SimdQuery, blocks: &[SoaBlock]) -> (usize, u32) {
        let len = blocks.len();
        if len == 0 {
            return (0, 0);
        }
        let base_ptr = blocks.as_ptr();
        // SAFETY: `len > 0`; `stop2` is `base_ptr` or `base_ptr + 1`, and `cur`
        // is one-past-the-end of `blocks`, all valid pointer offsets on `blocks`.
        let (mut cur, stop2) = unsafe { (base_ptr.add(len), base_ptr.add(len & 1)) };
        let mut mask: u32 = 0;

        // SAFETY: `base_ptr <= stop2 <= cur` bound readable 64-byte `SoaBlock`
        // elements (`blocks[0..len]`). The 2-block loop only runs when
        // `cur > stop2` (at least 2 blocks = 128 bytes precede `cur`); the
        // tail only runs when `cur > base_ptr` (at least 1 block = 64 bytes
        // precedes `cur`). Uses only caller-saved registers, touches no stack,
        // and only reads memory.
        unsafe {
            core::arch::asm!(
                "cmp {ptr}, {stop2}",
                "b.ls 3f",
                "2:",
                "sub {ptr}, {ptr}, #128",
                "ldp {a_x0:q}, {a_y0:q}, [{ptr}, #64]",
                "ldp {a_x1:q}, {a_y1:q}, [{ptr}, #96]",
                "ldp {b_x0:q}, {b_y0:q}, [{ptr}]",
                "ldp {b_x1:q}, {b_y1:q}, [{ptr}, #32]",
                "fcmgt {m0:v}.4s, {a_x1:v}.4s, {qx0:v}.4s",
                "fcmgt {t0:v}.4s, {qx1:v}.4s, {a_x0:v}.4s",
                "fcmgt {t1:v}.4s, {a_y1:v}.4s, {qy0:v}.4s",
                "fcmgt {t2:v}.4s, {qy1:v}.4s, {a_y0:v}.4s",
                "and {m0:v}.16b, {m0:v}.16b, {t0:v}.16b",
                "and {t1:v}.16b, {t1:v}.16b, {t2:v}.16b",
                "and {m0:v}.16b, {m0:v}.16b, {t1:v}.16b",
                "fcmgt {m1:v}.4s, {b_x1:v}.4s, {qx0:v}.4s",
                "fcmgt {t0:v}.4s, {qx1:v}.4s, {b_x0:v}.4s",
                "fcmgt {t1:v}.4s, {b_y1:v}.4s, {qy0:v}.4s",
                "fcmgt {t2:v}.4s, {qy1:v}.4s, {b_y0:v}.4s",
                "and {m1:v}.16b, {m1:v}.16b, {t0:v}.16b",
                "and {t1:v}.16b, {t1:v}.16b, {t2:v}.16b",
                "and {m1:v}.16b, {m1:v}.16b, {t1:v}.16b",
                "orr {t0:v}.16b, {m0:v}.16b, {m1:v}.16b",
                "umaxv {t0:s}, {t0:v}.4s",
                "fmov {tx:w}, {t0:s}",
                "cbnz {tx:w}, 4f",
                "cmp {ptr}, {stop2}",
                "b.hi 2b",
                "3:",
                "cmp {ptr}, {base}",
                "b.ls 6f",
                "sub {ptr}, {ptr}, #64",
                "ldp {a_x0:q}, {a_y0:q}, [{ptr}]",
                "ldp {a_x1:q}, {a_y1:q}, [{ptr}, #32]",
                "fcmgt {m0:v}.4s, {a_x1:v}.4s, {qx0:v}.4s",
                "fcmgt {t0:v}.4s, {qx1:v}.4s, {a_x0:v}.4s",
                "fcmgt {t1:v}.4s, {a_y1:v}.4s, {qy0:v}.4s",
                "fcmgt {t2:v}.4s, {qy1:v}.4s, {a_y0:v}.4s",
                "and {m0:v}.16b, {m0:v}.16b, {t0:v}.16b",
                "and {t1:v}.16b, {t1:v}.16b, {t2:v}.16b",
                "and {m0:v}.16b, {m0:v}.16b, {t1:v}.16b",
                "umaxv {t0:s}, {m0:v}.4s",
                "fmov {tx:w}, {t0:s}",
                "cbnz {tx:w}, 5f",
                "b 6f",
                "4:",
                "umaxv {t0:s}, {m0:v}.4s",
                "fmov {tx:w}, {t0:s}",
                "cbz {tx:w}, 7f",
                "add {ptr}, {ptr}, #64",
                "b 5f",
                "7:",
                "mov {m0:v}.16b, {m1:v}.16b",
                "5:",
                "umov {tx}, {m0:v}.d[0]",
                "umov {ty}, {m0:v}.d[1]",
                "and {mask:w}, {tx:w}, #1",
                "lsr {tx}, {tx}, #31",
                "and {tx:w}, {tx:w}, #2",
                "orr {mask:w}, {mask:w}, {tx:w}",
                "and {tx:w}, {ty:w}, #1",
                "orr {mask:w}, {mask:w}, {tx:w}, lsl #2",
                "lsr {ty}, {ty}, #29",
                "and {ty:w}, {ty:w}, #8",
                "orr {mask:w}, {mask:w}, {ty:w}",
                "6:",
                ptr = inout(reg) cur,
                stop2 = in(reg) stop2,
                base = in(reg) base_ptr,
                qx0 = in(vreg) q.qx0,
                qy0 = in(vreg) q.qy0,
                qx1 = in(vreg) q.qx1,
                qy1 = in(vreg) q.qy1,
                mask = inout(reg) mask,
                tx = out(reg) _,
                ty = out(reg) _,
                a_x0 = out(vreg) _,
                a_y0 = out(vreg) _,
                a_x1 = out(vreg) _,
                a_y1 = out(vreg) _,
                b_x0 = out(vreg) _,
                b_y0 = out(vreg) _,
                b_x1 = out(vreg) _,
                b_y1 = out(vreg) _,
                m0 = out(vreg) _,
                m1 = out(vreg) _,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                options(readonly, nostack),
            );
        }

        if mask == 0 {
            (0, 0)
        } else {
            let hit_idx = ((cur as usize) - (base_ptr as usize)) / core::mem::size_of::<SoaBlock>();
            (hit_idx, mask)
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn scan_extra_range(
        slab: &LayerSlab,
        q: SimdQuery,
        b_start: usize,
        b_end: usize,
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
        same_hit: &mut bool,
    ) -> bool {
        if slab.homogeneous {
            let (_, mask) = scan_blocks_rev(q, &slab.extra_blocks[b_start..b_end]);
            if mask != 0 {
                if slab.first_bucket != bucket {
                    return true;
                }
                *same_hit = true;
            }
            return false;
        }

        let mut end = b_end;
        while end > b_start {
            let (rel_b, mask) = scan_blocks_rev(q, &slab.extra_blocks[b_start..end]);
            if mask == 0 {
                break;
            }
            let hit_b = b_start + rel_b;
            let base = hit_b * BLOCK_WIDTH;
            let mut m = mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.extra_members[base + lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return true;
                }
                *same_hit = true;
            }
            end = hit_b;
        }
        false
    }

    #[inline(always)]
    pub(super) fn scan_layer(
        slab: &LayerSlab,
        q: SimdQuery,
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
    ) -> HitKind {
        let mut same_hit = false;

        // Scan newest blocks first: in Flutter's depth-first widget traversal,
        // a child primitive immediately follows its parent card at the tail of
        // the parent layer, turning parent-overlap queries into O(1) hits.
        let extra_len = slab.extra_blocks.len();
        if extra_len >= GROUP_BLOCKS * 2 {
            let mut g_end = slab.group_unions.len();
            while g_end > 0 {
                let (gb, mut gmask) = scan_blocks_rev(q, &slab.group_unions[..g_end]);
                if gmask == 0 {
                    break;
                }
                while gmask != 0 {
                    let glane = 31 - gmask.leading_zeros() as usize;
                    gmask &= !(1u32 << glane);
                    let g = gb * BLOCK_WIDTH + glane;
                    let b_start = g * GROUP_BLOCKS;
                    let b_end = (b_start + GROUP_BLOCKS).min(extra_len);
                    if scan_extra_range(
                        slab,
                        q,
                        b_start,
                        b_end,
                        bucket,
                        chunk_start,
                        items_bucket,
                        &mut same_hit,
                    ) {
                        return HitKind::Diff;
                    }
                    if same_hit && slab.homogeneous {
                        return HitKind::Same;
                    }
                }
                g_end = gb;
            }
        } else if extra_len > 0 {
            if scan_extra_range(
                slab,
                q,
                0,
                extra_len,
                bucket,
                chunk_start,
                items_bucket,
                &mut same_hit,
            ) {
                return HitKind::Diff;
            }
            if same_hit && slab.homogeneous {
                return HitKind::Same;
            }
        }

        let inline_mask = scan_one_block(q, &slab.inline_block);
        if inline_mask != 0 {
            if slab.homogeneous {
                return if slab.first_bucket != bucket {
                    HitKind::Diff
                } else {
                    HitKind::Same
                };
            }
            let mut m = inline_mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.inline_members[lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return HitKind::Diff;
                }
                same_hit = true;
            }
        }

        if same_hit {
            HitKind::Same
        } else {
            HitKind::None
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod simd_x86 {
    use core::arch::x86_64::{
        __m128, __m256, _CMP_LT_OQ, _mm_and_ps, _mm_cmplt_ps, _mm_load_ps, _mm_movemask_ps,
        _mm_set1_ps, _mm256_and_ps, _mm256_cmp_ps, _mm256_load_ps, _mm256_movemask_ps,
        _mm256_or_ps, _mm256_set1_ps,
    };
    #[cfg(not(target_feature = "avx2"))]
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::{BLOCK_WIDTH, GROUP_BLOCKS, HitKind, LayerSlab, SoaBlock};

    #[cfg(not(target_feature = "avx2"))]
    static HW_AVX2_CACHE: AtomicU8 = AtomicU8::new(0);

    #[cfg(not(target_feature = "avx2"))]
    #[cold]
    #[inline(never)]
    fn detect_avx2_slow() -> bool {
        let supported = std::arch::is_x86_feature_detected!("avx2");
        HW_AVX2_CACHE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
        supported
    }

    #[inline(always)]
    pub(super) fn has_avx2() -> bool {
        #[cfg(target_feature = "avx2")]
        {
            true
        }
        #[cfg(not(target_feature = "avx2"))]
        {
            match HW_AVX2_CACHE.load(Ordering::Relaxed) {
                2 => true,
                1 => false,
                _ => detect_avx2_slow(),
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(super) struct SimdQueryAvx2 {
        qx0: __m256,
        qy0: __m256,
        qx1: __m256,
        qy1: __m256,
    }

    impl SimdQueryAvx2 {
        /// Broadcasts `rect` into four 8-lane AVX2 vectors.
        ///
        /// # Safety
        /// Caller must ensure the CPU supports AVX2.
        #[target_feature(enable = "avx2")]
        #[inline]
        pub(super) unsafe fn new(rect: [f32; 4]) -> Self {
            Self {
                qx0: _mm256_set1_ps(rect[0]),
                qy0: _mm256_set1_ps(rect[1]),
                qx1: _mm256_set1_ps(rect[2]),
                qy1: _mm256_set1_ps(rect[3]),
            }
        }
    }

    /// Computes the raw 8-lane AVX2 overlap mask vector for one `SoaBlock`.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn overlap_vec_avx2(q: SimdQueryAvx2, block: &SoaBlock) -> __m256 {
        // SAFETY: `SoaBlock` is 32-byte aligned and each field holds 8 `f32`s.
        unsafe {
            let bx0 = _mm256_load_ps(block.min_x.as_ptr());
            let by0 = _mm256_load_ps(block.min_y.as_ptr());
            let bx1 = _mm256_load_ps(block.max_x.as_ptr());
            let by1 = _mm256_load_ps(block.max_y.as_ptr());
            let c0 = _mm256_cmp_ps::<_CMP_LT_OQ>(q.qx0, bx1);
            let c1 = _mm256_cmp_ps::<_CMP_LT_OQ>(bx0, q.qx1);
            let c2 = _mm256_cmp_ps::<_CMP_LT_OQ>(q.qy0, by1);
            let c3 = _mm256_cmp_ps::<_CMP_LT_OQ>(by0, q.qy1);
            _mm256_and_ps(_mm256_and_ps(c0, c1), _mm256_and_ps(c2, c3))
        }
    }

    /// Scans one 8-rect `SoaBlock` using AVX2.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(super) unsafe fn scan_one_block_avx2(q: SimdQueryAvx2, block: &SoaBlock) -> u32 {
        // SAFETY: Caller guarantees AVX2.
        let hit = unsafe { overlap_vec_avx2(q, block) };
        _mm256_movemask_ps(hit) as u32
    }

    /// Scans `blocks` in reverse using 2x-unrolled AVX2 (16 rects/iter).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(super) unsafe fn scan_blocks_rev_avx2(
        q: SimdQueryAvx2,
        blocks: &[SoaBlock],
    ) -> (usize, u32) {
        let mut b = blocks.len();
        while b >= 2 {
            // SAFETY: Caller guarantees AVX2 and `b - 2 < b - 1 < blocks.len()`.
            let (h_hi, h_lo) = unsafe {
                (
                    overlap_vec_avx2(q, &blocks[b - 1]),
                    overlap_vec_avx2(q, &blocks[b - 2]),
                )
            };
            if _mm256_movemask_ps(_mm256_or_ps(h_hi, h_lo)) != 0 {
                let m_hi = _mm256_movemask_ps(h_hi) as u32;
                if m_hi != 0 {
                    return (b - 1, m_hi);
                }
                return (b - 2, _mm256_movemask_ps(h_lo) as u32);
            }
            b -= 2;
        }
        if b == 1 {
            // SAFETY: Caller guarantees AVX2 and `0 < blocks.len()`.
            let m = unsafe { scan_one_block_avx2(q, &blocks[0]) };
            if m != 0 {
                return (0, m);
            }
        }
        (0, 0)
    }

    /// Scans a full `LayerSlab` using two-level reverse AVX2.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(super) unsafe fn scan_layer_avx2(
        slab: &LayerSlab,
        q: SimdQueryAvx2,
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
    ) -> HitKind {
        let mut same_hit = false;

        let extra_len = slab.extra_blocks.len();
        if extra_len > 0 {
            if extra_len >= GROUP_BLOCKS * 2 {
                let mut g_end = slab.group_unions.len();
                while g_end > 0 {
                    // SAFETY: Caller guarantees AVX2.
                    let (gb, mut gmask) =
                        unsafe { scan_blocks_rev_avx2(q, &slab.group_unions[..g_end]) };
                    if gmask == 0 {
                        break;
                    }
                    while gmask != 0 {
                        let glane = 31 - gmask.leading_zeros() as usize;
                        gmask &= !(1u32 << glane);
                        let g = gb * BLOCK_WIDTH + glane;
                        let b_start = g * GROUP_BLOCKS;
                        let mut end = (b_start + GROUP_BLOCKS).min(extra_len);
                        if slab.homogeneous {
                            // SAFETY: Caller guarantees AVX2.
                            let (_, mask) =
                                unsafe { scan_blocks_rev_avx2(q, &slab.extra_blocks[b_start..end]) };
                            if mask != 0 {
                                return if slab.first_bucket != bucket {
                                    HitKind::Diff
                                } else {
                                    HitKind::Same
                                };
                            }
                        } else {
                            while end > b_start {
                                // SAFETY: Caller guarantees AVX2.
                                let (rel_b, mask) = unsafe {
                                    scan_blocks_rev_avx2(q, &slab.extra_blocks[b_start..end])
                                };
                                if mask == 0 {
                                    break;
                                }
                                let hit_b = b_start + rel_b;
                                let base = hit_b * BLOCK_WIDTH;
                                let mut m = mask;
                                while m != 0 {
                                    let lane = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let item_idx =
                                        chunk_start + slab.extra_members[base + lane] as usize;
                                    if items_bucket[item_idx] != bucket {
                                        return HitKind::Diff;
                                    }
                                    same_hit = true;
                                }
                                end = hit_b;
                            }
                        }
                    }
                    g_end = gb;
                }
            } else if slab.homogeneous {
                // SAFETY: Caller guarantees AVX2.
                let (_, mask) = unsafe { scan_blocks_rev_avx2(q, &slab.extra_blocks) };
                if mask != 0 {
                    return if slab.first_bucket != bucket {
                        HitKind::Diff
                    } else {
                        HitKind::Same
                    };
                }
            } else {
                let mut end = extra_len;
                while end > 0 {
                    // SAFETY: Caller guarantees AVX2.
                    let (hit_b, mask) =
                        unsafe { scan_blocks_rev_avx2(q, &slab.extra_blocks[..end]) };
                    if mask == 0 {
                        break;
                    }
                    let base = hit_b * BLOCK_WIDTH;
                    let mut m = mask;
                    while m != 0 {
                        let lane = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let item_idx = chunk_start + slab.extra_members[base + lane] as usize;
                        if items_bucket[item_idx] != bucket {
                            return HitKind::Diff;
                        }
                        same_hit = true;
                    }
                    end = hit_b;
                }
            }
        }

        // SAFETY: Caller guarantees AVX2.
        let inline_mask = unsafe { scan_one_block_avx2(q, &slab.inline_block) };
        if inline_mask != 0 {
            if slab.homogeneous {
                return if slab.first_bucket != bucket {
                    HitKind::Diff
                } else {
                    HitKind::Same
                };
            }
            let mut m = inline_mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.inline_members[lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return HitKind::Diff;
                }
                same_hit = true;
            }
        }

        if same_hit {
            HitKind::Same
        } else {
            HitKind::None
        }
    }

    #[derive(Clone, Copy)]
    pub(super) struct SimdQuerySse2 {
        qx0: __m128,
        qy0: __m128,
        qx1: __m128,
        qy1: __m128,
    }

    impl SimdQuerySse2 {
        #[inline(always)]
        pub(super) fn new(rect: [f32; 4]) -> Self {
            // SAFETY: SSE2 is mandatory baseline on all x86-64 targets.
            unsafe {
                Self {
                    qx0: _mm_set1_ps(rect[0]),
                    qy0: _mm_set1_ps(rect[1]),
                    qx1: _mm_set1_ps(rect[2]),
                    qy1: _mm_set1_ps(rect[3]),
                }
            }
        }
    }

    #[inline(always)]
    pub(super) fn scan_one_block_sse2(q: SimdQuerySse2, block: &SoaBlock) -> u32 {
        // SAFETY: SSE2 is baseline on x86-64; `SoaBlock` is 32-byte aligned,
        // so offsets 0 and 4 floats (16 bytes) in each field are 16-byte aligned.
        unsafe {
            let bx0_lo = _mm_load_ps(block.min_x.as_ptr());
            let by0_lo = _mm_load_ps(block.min_y.as_ptr());
            let bx1_lo = _mm_load_ps(block.max_x.as_ptr());
            let by1_lo = _mm_load_ps(block.max_y.as_ptr());
            let h_lo = _mm_and_ps(
                _mm_and_ps(_mm_cmplt_ps(q.qx0, bx1_lo), _mm_cmplt_ps(bx0_lo, q.qx1)),
                _mm_and_ps(_mm_cmplt_ps(q.qy0, by1_lo), _mm_cmplt_ps(by0_lo, q.qy1)),
            );
            let m_lo = _mm_movemask_ps(h_lo) as u32;

            let bx0_hi = _mm_load_ps(block.min_x.as_ptr().add(4));
            let by0_hi = _mm_load_ps(block.min_y.as_ptr().add(4));
            let bx1_hi = _mm_load_ps(block.max_x.as_ptr().add(4));
            let by1_hi = _mm_load_ps(block.max_y.as_ptr().add(4));
            let h_hi = _mm_and_ps(
                _mm_and_ps(_mm_cmplt_ps(q.qx0, bx1_hi), _mm_cmplt_ps(bx0_hi, q.qx1)),
                _mm_and_ps(_mm_cmplt_ps(q.qy0, by1_hi), _mm_cmplt_ps(by0_hi, q.qy1)),
            );
            let m_hi = _mm_movemask_ps(h_hi) as u32;
            m_lo | (m_hi << 4)
        }
    }

    #[inline]
    pub(super) fn scan_blocks_rev_sse2(q: SimdQuerySse2, blocks: &[SoaBlock]) -> (usize, u32) {
        let mut b = blocks.len();
        while b > 0 {
            b -= 1;
            let mask = scan_one_block_sse2(q, &blocks[b]);
            if mask != 0 {
                return (b, mask);
            }
        }
        (0, 0)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn scan_extra_range_sse2(
        slab: &LayerSlab,
        q: SimdQuerySse2,
        b_start: usize,
        b_end: usize,
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
        same_hit: &mut bool,
    ) -> bool {
        if slab.homogeneous {
            let (_, mask) = scan_blocks_rev_sse2(q, &slab.extra_blocks[b_start..b_end]);
            if mask != 0 {
                if slab.first_bucket != bucket {
                    return true;
                }
                *same_hit = true;
            }
            return false;
        }

        let mut end = b_end;
        while end > b_start {
            let (rel_b, mask) = scan_blocks_rev_sse2(q, &slab.extra_blocks[b_start..end]);
            if mask == 0 {
                break;
            }
            let hit_b = b_start + rel_b;
            let base = hit_b * BLOCK_WIDTH;
            let mut m = mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.extra_members[base + lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return true;
                }
                *same_hit = true;
            }
            end = hit_b;
        }
        false
    }

    #[inline]
    pub(super) fn scan_layer_sse2(
        slab: &LayerSlab,
        q: SimdQuerySse2,
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
    ) -> HitKind {
        let mut same_hit = false;

        let extra_len = slab.extra_blocks.len();
        if extra_len >= GROUP_BLOCKS * 2 {
            let mut g_end = slab.group_unions.len();
            while g_end > 0 {
                let (gb, mut gmask) = scan_blocks_rev_sse2(q, &slab.group_unions[..g_end]);
                if gmask == 0 {
                    break;
                }
                while gmask != 0 {
                    let glane = 31 - gmask.leading_zeros() as usize;
                    gmask &= !(1u32 << glane);
                    let g = gb * BLOCK_WIDTH + glane;
                    let b_start = g * GROUP_BLOCKS;
                    let b_end = (b_start + GROUP_BLOCKS).min(extra_len);
                    if scan_extra_range_sse2(
                        slab,
                        q,
                        b_start,
                        b_end,
                        bucket,
                        chunk_start,
                        items_bucket,
                        &mut same_hit,
                    ) {
                        return HitKind::Diff;
                    }
                    if same_hit && slab.homogeneous {
                        return HitKind::Same;
                    }
                }
                g_end = gb;
            }
        } else if extra_len > 0 {
            if scan_extra_range_sse2(
                slab,
                q,
                0,
                extra_len,
                bucket,
                chunk_start,
                items_bucket,
                &mut same_hit,
            ) {
                return HitKind::Diff;
            }
            if same_hit && slab.homogeneous {
                return HitKind::Same;
            }
        }

        let inline_mask = scan_one_block_sse2(q, &slab.inline_block);
        if inline_mask != 0 {
            if slab.homogeneous {
                return if slab.first_bucket != bucket {
                    HitKind::Diff
                } else {
                    HitKind::Same
                };
            }
            let mut m = inline_mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.inline_members[lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return HitKind::Diff;
                }
                same_hit = true;
            }
        }

        if same_hit {
            HitKind::Same
        } else {
            HitKind::None
        }
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
mod simd_scalar {
    use super::{BLOCK_WIDTH, GROUP_BLOCKS, HitKind, LayerSlab, SoaBlock, rects_overlap_f32};

    #[inline]
    pub(super) fn scan_one_block(rect: [f32; 4], block: &SoaBlock) -> u32 {
        let mut mask = 0u32;
        for lane in 0..BLOCK_WIDTH {
            let b = [
                block.min_x[lane],
                block.min_y[lane],
                block.max_x[lane],
                block.max_y[lane],
            ];
            if rects_overlap_f32(rect, b) {
                mask |= 1u32 << lane;
            }
        }
        mask
    }

    #[inline]
    pub(super) fn scan_layer(
        slab: &LayerSlab,
        rect: [f32; 4],
        bucket: (u8, u64),
        chunk_start: usize,
        items_bucket: &[(u8, u64)],
    ) -> HitKind {
        let mut same_hit = false;
        let extra_len = slab.extra_blocks.len();

        let check_range = |b_start: usize, b_end: usize, same_hit: &mut bool| -> bool {
            for b_idx in (b_start..b_end).rev() {
                let mask = scan_one_block(rect, &slab.extra_blocks[b_idx]);
                if mask == 0 {
                    continue;
                }
                if slab.homogeneous {
                    if slab.first_bucket != bucket {
                        return true;
                    }
                    *same_hit = true;
                    return false;
                }
                let base = b_idx * BLOCK_WIDTH;
                let mut m = mask;
                while m != 0 {
                    let lane = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let item_idx = chunk_start + slab.extra_members[base + lane] as usize;
                    if items_bucket[item_idx] != bucket {
                        return true;
                    }
                    *same_hit = true;
                }
            }
            false
        };

        if extra_len >= GROUP_BLOCKS * 2 {
            for gb in (0..slab.group_unions.len()).rev() {
                let mut gmask = scan_one_block(rect, &slab.group_unions[gb]);
                while gmask != 0 {
                    let glane = 31 - gmask.leading_zeros() as usize;
                    gmask &= !(1u32 << glane);
                    let g = gb * BLOCK_WIDTH + glane;
                    let b_start = g * GROUP_BLOCKS;
                    let b_end = (b_start + GROUP_BLOCKS).min(extra_len);
                    if check_range(b_start, b_end, &mut same_hit) {
                        return HitKind::Diff;
                    }
                    if same_hit && slab.homogeneous {
                        return HitKind::Same;
                    }
                }
            }
        } else if extra_len > 0 {
            if check_range(0, extra_len, &mut same_hit) {
                return HitKind::Diff;
            }
            if same_hit && slab.homogeneous {
                return HitKind::Same;
            }
        }

        let inline_mask = scan_one_block(rect, &slab.inline_block);
        if inline_mask != 0 {
            if slab.homogeneous {
                return if slab.first_bucket != bucket {
                    HitKind::Diff
                } else {
                    HitKind::Same
                };
            }
            let mut m = inline_mask;
            while m != 0 {
                let lane = m.trailing_zeros() as usize;
                m &= m - 1;
                let item_idx = chunk_start + slab.inline_members[lane] as usize;
                if items_bucket[item_idx] != bucket {
                    return HitKind::Diff;
                }
                same_hit = true;
            }
        }

        if same_hit {
            HitKind::Same
        } else {
            HitKind::None
        }
    }
}

// ---------------------------------------------------------------------------
// Core chunk placement + O(N) zero-quicksort emission
// ---------------------------------------------------------------------------

#[inline(always)]
fn insert_into_layer(
    scratch: &mut BatchDirectScratch,
    active_layers: &mut usize,
    target_layer: usize,
    rect: [f32; 4],
    bucket: (u8, u64),
    local_idx: u16,
) {
    if target_layer == *active_layers {
        if *active_layers == scratch.layers.len() {
            scratch.layers.push(LayerSlab::new());
            scratch.layer_unions.push([0.0; 4]);
        }
        scratch.layer_unions[*active_layers] = rect;
        scratch.layers[*active_layers].reset_with_first(rect, bucket, local_idx);
        *active_layers += 1;
    } else {
        let u = &mut scratch.layer_unions[target_layer];
        u[0] = u[0].min(rect[0]);
        u[1] = u[1].min(rect[1]);
        u[2] = u[2].max(rect[2]);
        u[3] = u[3].max(rect[3]);
        scratch.layers[target_layer].push(rect, bucket, local_idx);
    }
}

#[cfg(target_arch = "aarch64")]
fn place_chunk_neon(
    scratch: &mut BatchDirectScratch,
    chunk_start: usize,
    chunk_end: usize,
) -> usize {
    let mut active_layers = 0usize;
    for idx in chunk_start..chunk_end {
        let rect = scratch.items_rect[idx];
        let bucket = scratch.items_bucket[idx];
        let mut target_layer = 0usize;
        for l_idx in (0..active_layers).rev() {
            if !rects_overlap_f32(rect, scratch.layer_unions[l_idx]) {
                continue;
            }
            let slab = &scratch.layers[l_idx];
            if slab.len == 1 {
                target_layer = if slab.first_bucket != bucket {
                    l_idx + 1
                } else {
                    l_idx
                };
                break;
            }
            let q = simd_neon::SimdQuery::new(rect);
            match simd_neon::scan_layer(slab, q, bucket, chunk_start, &scratch.items_bucket) {
                HitKind::None => {}
                HitKind::Same => {
                    target_layer = l_idx;
                    break;
                }
                HitKind::Diff => {
                    target_layer = l_idx + 1;
                    break;
                }
            }
        }
        let local_idx = (idx - chunk_start) as u16;
        insert_into_layer(
            scratch,
            &mut active_layers,
            target_layer,
            rect,
            bucket,
            local_idx,
        );
    }
    active_layers
}

#[cfg(target_arch = "x86_64")]
/// Places one chunk of up to `MAX_CHUNK` items into layers using AVX2.
///
/// # Safety
/// Caller must ensure the CPU supports AVX2.
#[target_feature(enable = "avx2")]
unsafe fn place_chunk_avx2(
    scratch: &mut BatchDirectScratch,
    chunk_start: usize,
    chunk_end: usize,
) -> usize {
    let mut active_layers = 0usize;
    for idx in chunk_start..chunk_end {
        let rect = scratch.items_rect[idx];
        let bucket = scratch.items_bucket[idx];
        let mut target_layer = 0usize;
        for l_idx in (0..active_layers).rev() {
            if !rects_overlap_f32(rect, scratch.layer_unions[l_idx]) {
                continue;
            }
            let slab = &scratch.layers[l_idx];
            if slab.len == 1 {
                target_layer = if slab.first_bucket != bucket {
                    l_idx + 1
                } else {
                    l_idx
                };
                break;
            }
            // SAFETY: Caller guarantees AVX2 support.
            let q = unsafe { simd_x86::SimdQueryAvx2::new(rect) };
            // SAFETY: Caller guarantees AVX2 support.
            match unsafe {
                simd_x86::scan_layer_avx2(slab, q, bucket, chunk_start, &scratch.items_bucket)
            } {
                HitKind::None => {}
                HitKind::Same => {
                    target_layer = l_idx;
                    break;
                }
                HitKind::Diff => {
                    target_layer = l_idx + 1;
                    break;
                }
            }
        }
        let local_idx = (idx - chunk_start) as u16;
        insert_into_layer(
            scratch,
            &mut active_layers,
            target_layer,
            rect,
            bucket,
            local_idx,
        );
    }
    active_layers
}

#[cfg(target_arch = "x86_64")]
fn place_chunk_sse2(
    scratch: &mut BatchDirectScratch,
    chunk_start: usize,
    chunk_end: usize,
) -> usize {
    let mut active_layers = 0usize;
    for idx in chunk_start..chunk_end {
        let rect = scratch.items_rect[idx];
        let bucket = scratch.items_bucket[idx];
        let mut target_layer = 0usize;
        for l_idx in (0..active_layers).rev() {
            if !rects_overlap_f32(rect, scratch.layer_unions[l_idx]) {
                continue;
            }
            let slab = &scratch.layers[l_idx];
            if slab.len == 1 {
                target_layer = if slab.first_bucket != bucket {
                    l_idx + 1
                } else {
                    l_idx
                };
                break;
            }
            let q = simd_x86::SimdQuerySse2::new(rect);
            match simd_x86::scan_layer_sse2(slab, q, bucket, chunk_start, &scratch.items_bucket) {
                HitKind::None => {}
                HitKind::Same => {
                    target_layer = l_idx;
                    break;
                }
                HitKind::Diff => {
                    target_layer = l_idx + 1;
                    break;
                }
            }
        }
        let local_idx = (idx - chunk_start) as u16;
        insert_into_layer(
            scratch,
            &mut active_layers,
            target_layer,
            rect,
            bucket,
            local_idx,
        );
    }
    active_layers
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn place_chunk_scalar(
    scratch: &mut BatchDirectScratch,
    chunk_start: usize,
    chunk_end: usize,
) -> usize {
    let mut active_layers = 0usize;
    for idx in chunk_start..chunk_end {
        let rect = scratch.items_rect[idx];
        let bucket = scratch.items_bucket[idx];
        let mut target_layer = 0usize;
        for l_idx in (0..active_layers).rev() {
            if !rects_overlap_f32(rect, scratch.layer_unions[l_idx]) {
                continue;
            }
            let slab = &scratch.layers[l_idx];
            if slab.len == 1 {
                target_layer = if slab.first_bucket != bucket {
                    l_idx + 1
                } else {
                    l_idx
                };
                break;
            }
            match simd_scalar::scan_layer(slab, rect, bucket, chunk_start, &scratch.items_bucket) {
                HitKind::None => {}
                HitKind::Same => {
                    target_layer = l_idx;
                    break;
                }
                HitKind::Diff => {
                    target_layer = l_idx + 1;
                    break;
                }
            }
        }
        let local_idx = (idx - chunk_start) as u16;
        insert_into_layer(
            scratch,
            &mut active_layers,
            target_layer,
            rect,
            bucket,
            local_idx,
        );
    }
    active_layers
}

#[inline(always)]
fn hash_bucket_key(key: (u8, u64)) -> usize {
    let mut x = key.1 ^ ((key.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    (x as usize) & BUCKET_HT_MASK
}

/// Orders distinct `LayerBucket` entries in ascending `key` order without
/// invoking `core::slice::sort` (quicksort).
#[inline]
fn order_distinct_buckets(buckets: &mut [LayerBucket]) {
    let n = buckets.len();
    if n <= 1 {
        return;
    }
    if n <= 24 {
        for i in 1..n {
            let cur = buckets[i];
            let mut j = i;
            while j > 0 && buckets[j - 1].key > cur.key {
                buckets[j] = buckets[j - 1];
                j -= 1;
            }
            buckets[j] = cur;
        }
        return;
    }
    // Iterative heapsort for large distinct bucket counts (25..=512).
    let sift_down = |arr: &mut [LayerBucket], mut root: usize, end: usize| loop {
        let left = root * 2 + 1;
        if left >= end {
            break;
        }
        let right = left + 1;
        let mut largest = root;
        if arr[left].key > arr[largest].key {
            largest = left;
        }
        if right < end && arr[right].key > arr[largest].key {
            largest = right;
        }
        if largest == root {
            break;
        }
        arr.swap(root, largest);
        root = largest;
    };
    for start in (0..n / 2).rev() {
        sift_down(buckets, start, n);
    }
    for end in (1..n).rev() {
        buckets.swap(0, end);
        sift_down(buckets, 0, end);
    }
}

/// Emits all placed layers of a chunk into `scratch.reordered_refs` in exact
/// `(layer, bucket, orig)` ascending order without comparison sorting of items.
fn emit_chunk_layers(
    scratch: &mut BatchDirectScratch,
    active_layers: usize,
    chunk_start: usize,
    new_runs: &mut usize,
    last_bucket: &mut Option<(u8, u64)>,
) {
    for l_idx in 0..active_layers {
        let len = scratch.layers[l_idx].len as usize;
        let inline_len = len.min(BLOCK_WIDTH);

        if scratch.layers[l_idx].homogeneous {
            // Tier 1: single bucket across the entire layer -> sequential emit.
            let b = scratch.layers[l_idx].first_bucket;
            if *last_bucket != Some(b) {
                *new_runs += 1;
                *last_bucket = Some(b);
            }
            let slab = &scratch.layers[l_idx];
            for &local_idx in &slab.inline_members[..inline_len] {
                scratch
                    .reordered_refs
                    .push(scratch.items_ref[chunk_start + local_idx as usize]);
            }
            for &local_idx in &slab.extra_members {
                scratch
                    .reordered_refs
                    .push(scratch.items_ref[chunk_start + local_idx as usize]);
            }
            continue;
        }

        scratch.ensure_next_in_bucket();

        if scratch.layers[l_idx].all_small_prog {
            // Tier 2: all items have `bucket.1 == 0 && bucket.0 < 12` (100% of
            // bindless frames and all shape-only layers). Group into 12 stack
            // intrusive lists and emit via `u16::trailing_zeros()`.
            let mut heads = [NONE_U16; SMALL_PROG_COUNT];
            let mut tails = [NONE_U16; SMALL_PROG_COUNT];
            let mut mask = 0u16;

            {
                let slab = &scratch.layers[l_idx];
                let items_bucket = &scratch.items_bucket;
                let next = &mut scratch.next_in_bucket;

                let mut append = |local_idx: u16| {
                    let prog = items_bucket[chunk_start + local_idx as usize].0 as usize;
                    next[local_idx as usize] = NONE_U16;
                    if heads[prog] == NONE_U16 {
                        heads[prog] = local_idx;
                        mask |= 1u16 << prog;
                    } else {
                        next[tails[prog] as usize] = local_idx;
                    }
                    tails[prog] = local_idx;
                };
                for &local_idx in &slab.inline_members[..inline_len] {
                    append(local_idx);
                }
                for &local_idx in &slab.extra_members {
                    append(local_idx);
                }
            }

            while mask != 0 {
                let prog = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let b = (prog as u8, 0u64);
                if *last_bucket != Some(b) {
                    *new_runs += 1;
                    *last_bucket = Some(b);
                }
                let mut cur = heads[prog];
                while cur != NONE_U16 {
                    scratch
                        .reordered_refs
                        .push(scratch.items_ref[chunk_start + cur as usize]);
                    cur = scratch.next_in_bucket[cur as usize];
                }
            }
            continue;
        }

        // Tier 3: non-bindless mixed-texture layer. Group members into
        // generation-stamped `layer_buckets` in O(len), then order only the K
        // distinct buckets (typically K = 2..12) by `(u8, u64)`.
        let gen_stamp = scratch.begin_bucket_ht();
        scratch.layer_buckets.clear();
        {
            #[inline(always)]
            #[allow(clippy::too_many_arguments)]
            fn append_tier3(
                local_idx: u16,
                chunk_start: usize,
                gen_stamp: u32,
                items_bucket: &[(u8, u64)],
                next: &mut [u16],
                ht_stamp: &mut [u32],
                ht_slot: &mut [u16],
                layer_buckets: &mut Vec<LayerBucket>,
            ) {
                let key = items_bucket[chunk_start + local_idx as usize];
                next[local_idx as usize] = NONE_U16;
                let mut h = hash_bucket_key(key);
                loop {
                    if ht_stamp[h] != gen_stamp {
                        ht_stamp[h] = gen_stamp;
                        let bi = layer_buckets.len() as u16;
                        ht_slot[h] = bi;
                        layer_buckets.push(LayerBucket {
                            key,
                            head: local_idx,
                            tail: local_idx,
                        });
                        break;
                    }
                    let bi = ht_slot[h] as usize;
                    if layer_buckets[bi].key == key {
                        next[layer_buckets[bi].tail as usize] = local_idx;
                        layer_buckets[bi].tail = local_idx;
                        break;
                    }
                    h = (h + 1) & BUCKET_HT_MASK;
                }
            }

            let slab = &scratch.layers[l_idx];
            let items_bucket = &scratch.items_bucket;
            let next = &mut scratch.next_in_bucket;
            let ht_stamp = &mut scratch.bucket_ht_stamp;
            let ht_slot = &mut scratch.bucket_ht_slot;
            let layer_buckets = &mut scratch.layer_buckets;

            for &local_idx in &slab.inline_members[..inline_len] {
                append_tier3(
                    local_idx,
                    chunk_start,
                    gen_stamp,
                    items_bucket,
                    next,
                    ht_stamp,
                    ht_slot,
                    layer_buckets,
                );
            }
            for &local_idx in &slab.extra_members {
                append_tier3(
                    local_idx,
                    chunk_start,
                    gen_stamp,
                    items_bucket,
                    next,
                    ht_stamp,
                    ht_slot,
                    layer_buckets,
                );
            }
        }

        order_distinct_buckets(&mut scratch.layer_buckets);

        for bi in 0..scratch.layer_buckets.len() {
            let lb = scratch.layer_buckets[bi];
            if *last_bucket != Some(lb.key) {
                *new_runs += 1;
                *last_bucket = Some(lb.key);
            }
            let mut cur = lb.head;
            while cur != NONE_U16 {
                scratch
                    .reordered_refs
                    .push(scratch.items_ref[chunk_start + cur as usize]);
                cur = scratch.next_in_bucket[cur as usize];
            }
        }
    }
}

/// Evaluates and (if profitable) reorders the items currently populated in
/// `scratch.items_{rect,bucket,ref}` for direct-step run `run_start..run_end`.
fn plan_and_reorder_run(
    scratch: &mut BatchDirectScratch,
    run_start: usize,
    run_end: usize,
) -> RunPlan {
    let n = scratch.items_rect.len();
    if n < 2 {
        return RunPlan::Passthrough(run_start, run_end);
    }

    let mut orig_runs = 1usize;
    let buckets = &scratch.items_bucket;
    let mut prev = buckets[0];
    for &b in &buckets[1..] {
        if b != prev {
            orig_runs += 1;
            prev = b;
        }
    }
    if orig_runs <= 2 && run_end - run_start <= 2 {
        return RunPlan::Passthrough(run_start, run_end);
    }

    let refs_start = scratch.reordered_refs.len();
    scratch.reordered_refs.reserve(n);
    let mut new_runs = 0usize;
    let mut last_bucket: Option<(u8, u64)> = None;

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = simd_x86::has_avx2();

    for chunk_start in (0..n).step_by(MAX_CHUNK) {
        let chunk_end = (chunk_start + MAX_CHUNK).min(n);

        #[cfg(target_arch = "aarch64")]
        let active_layers = place_chunk_neon(scratch, chunk_start, chunk_end);

        #[cfg(target_arch = "x86_64")]
        let active_layers = if use_avx2 {
            // SAFETY: `use_avx2` verified AVX2 support via `has_avx2()`.
            unsafe { place_chunk_avx2(scratch, chunk_start, chunk_end) }
        } else {
            place_chunk_sse2(scratch, chunk_start, chunk_end)
        };

        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let active_layers = place_chunk_scalar(scratch, chunk_start, chunk_end);

        emit_chunk_layers(
            scratch,
            active_layers,
            chunk_start,
            &mut new_runs,
            &mut last_bucket,
        );
    }

    if new_runs < orig_runs {
        RunPlan::Reordered(refs_start, scratch.reordered_refs.len())
    } else {
        scratch.reordered_refs.truncate(refs_start);
        RunPlan::Passthrough(run_start, run_end)
    }
}

// ---------------------------------------------------------------------------
// Production entry points on `Staged`
// ---------------------------------------------------------------------------

/// Convenience entry point using a thread-local `BatchDirectScratch` (clears
/// any `Step` handles before returning).
#[cfg(test)]
pub(super) fn batch_direct_steps(staged: &mut Staged, has_bindless: bool) {
    FALLBACK_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        batch_direct_steps_with_scratch(staged, has_bindless, &mut scratch);
    });
}

/// Overlap-preserving 2D UI draw batcher using caller-owned reusable scratch.
pub(super) fn batch_direct_steps_with_scratch(
    staged: &mut Staged,
    has_bindless: bool,
    scratch: &mut BatchDirectScratch,
) {
    if staged.steps.len() < 2 && staged.shapes.len() < 2 && staged.tex_quads.len() < 2 {
        return;
    }
    let has_direct = staged
        .steps
        .iter()
        .any(|s| matches!(s, Step::Shapes { .. } | Step::TexQuads { .. }));
    if !has_direct {
        return;
    }

    scratch.run_plans.clear();
    scratch.reordered_refs.clear();
    let mut any_reordered = false;

    let mut cursor = 0usize;
    while cursor < staged.steps.len() {
        if !matches!(
            staged.steps[cursor],
            Step::Shapes { .. } | Step::TexQuads { .. }
        ) {
            let start = cursor;
            cursor += 1;
            while cursor < staged.steps.len()
                && !matches!(
                    staged.steps[cursor],
                    Step::Shapes { .. } | Step::TexQuads { .. }
                )
            {
                cursor += 1;
            }
            scratch.run_plans.push(RunPlan::Passthrough(start, cursor));
            continue;
        }

        let run_start = cursor;
        while cursor < staged.steps.len()
            && matches!(
                staged.steps[cursor],
                Step::Shapes { .. } | Step::TexQuads { .. }
            )
        {
            cursor += 1;
        }
        let run_end = cursor;

        scratch.items_rect.clear();
        scratch.items_bucket.clear();
        scratch.items_ref.clear();

        for (offset, step) in staged.steps[run_start..run_end].iter().enumerate() {
            let step_idx = run_start + offset;
            match step {
                Step::Shapes { first, count } => {
                    for idx in *first..*first + *count {
                        let s = &staged.shapes[idx as usize];
                        if s.quad == [0.0; 4] {
                            continue;
                        }
                        scratch.items_rect.push(pad_direct_quad(s.quad));
                        scratch
                            .items_bucket
                            .push(shape_batch_bucket(s, &staged.clips));
                        scratch.items_ref.push(ItemRef::shape(idx));
                    }
                }
                Step::TexQuads {
                    image,
                    nearest,
                    first,
                    count,
                    ..
                } => {
                    for idx in *first..*first + *count {
                        let tq = &staged.tex_quads[idx as usize];
                        if tq.quad == [0.0; 4] {
                            continue;
                        }
                        scratch.items_rect.push(pad_direct_quad(tq.quad));
                        scratch.items_bucket.push(tex_batch_bucket(
                            tq,
                            image.view,
                            *nearest,
                            has_bindless,
                        ));
                        scratch.items_ref.push(ItemRef::tex_quad(idx, step_idx));
                    }
                }
                _ => unreachable!(),
            }
        }

        let plan = plan_and_reorder_run(scratch, run_start, run_end);
        if matches!(plan, RunPlan::Reordered(..)) {
            any_reordered = true;
        }
        scratch.run_plans.push(plan);
    }

    if !any_reordered {
        return;
    }

    // Ping-pong backing buffers with `staged` to avoid per-frame allocations.
    scratch.old_steps.clear();
    scratch.old_shapes.clear();
    scratch.old_tex_quads.clear();
    std::mem::swap(&mut staged.steps, &mut scratch.old_steps);
    std::mem::swap(&mut staged.shapes, &mut scratch.old_shapes);
    std::mem::swap(&mut staged.tex_quads, &mut scratch.old_tex_quads);

    staged.shapes.reserve(scratch.old_shapes.len());
    staged.tex_quads.reserve(scratch.old_tex_quads.len());
    staged.steps.reserve(scratch.old_steps.len());

    let push_shape = |steps: &mut Vec<Step>, shapes: &mut Vec<record::Shape>, sh: record::Shape| {
        let idx = shapes.len() as u32;
        shapes.push(sh);
        if let Some(Step::Shapes { first, count }) = steps.last_mut()
            && *first + *count == idx
        {
            *count += 1;
        } else {
            steps.push(Step::Shapes {
                first: idx,
                count: 1,
            });
        }
    };
    let push_tex = |steps: &mut Vec<Step>,
                    tex_quads: &mut Vec<record::TexQuad>,
                    tq: record::TexQuad,
                    image: &Arc<device::Image>,
                    nearest: bool,
                    content: u64| {
        let idx = tex_quads.len() as u32;
        tex_quads.push(tq);
        if let Some(Step::TexQuads {
            image: prev_img,
            nearest: prev_nearest,
            first,
            count,
            ..
        }) = steps.last_mut()
            && prev_img.view == image.view
            && *prev_nearest == nearest
            && *first + *count == idx
        {
            *count += 1;
        } else {
            steps.push(Step::TexQuads {
                image: Arc::clone(image),
                nearest,
                first: idx,
                count: 1,
                content,
            });
        }
    };

    for &plan in &scratch.run_plans {
        match plan {
            RunPlan::Passthrough(start, end) => {
                for step in &scratch.old_steps[start..end] {
                    match step {
                        Step::Shapes { first, count } => {
                            let new_first = staged.shapes.len() as u32;
                            let end_i = (*first + *count) as usize;
                            staged
                                .shapes
                                .extend_from_slice(&scratch.old_shapes[*first as usize..end_i]);
                            if *count > 0 {
                                if let Some(Step::Shapes {
                                    first: pf,
                                    count: pc,
                                }) = staged.steps.last_mut()
                                    && *pf + *pc == new_first
                                {
                                    *pc += *count;
                                } else {
                                    staged.steps.push(Step::Shapes {
                                        first: new_first,
                                        count: *count,
                                    });
                                }
                            }
                        }
                        Step::TexQuads {
                            image,
                            nearest,
                            first,
                            count,
                            content,
                        } => {
                            let new_first = staged.tex_quads.len() as u32;
                            let end_i = (*first + *count) as usize;
                            staged
                                .tex_quads
                                .extend_from_slice(&scratch.old_tex_quads[*first as usize..end_i]);
                            if *count > 0 {
                                if let Some(Step::TexQuads {
                                    image: pi,
                                    nearest: pn,
                                    first: pf,
                                    count: pc,
                                    ..
                                }) = staged.steps.last_mut()
                                    && pi.view == image.view
                                    && *pn == *nearest
                                    && *pf + *pc == new_first
                                {
                                    *pc += *count;
                                } else {
                                    staged.steps.push(Step::TexQuads {
                                        image: Arc::clone(image),
                                        nearest: *nearest,
                                        first: new_first,
                                        count: *count,
                                        content: *content,
                                    });
                                }
                            }
                        }
                        other => staged.steps.push(clone_step(other)),
                    }
                }
            }
            RunPlan::Reordered(refs_start, refs_end) => {
                for &item in &scratch.reordered_refs[refs_start..refs_end] {
                    if item.step_idx == SHAPE_STEP {
                        push_shape(
                            &mut staged.steps,
                            &mut staged.shapes,
                            scratch.old_shapes[item.idx as usize],
                        );
                    } else {
                        let Step::TexQuads {
                            image,
                            nearest,
                            content,
                            ..
                        } = &scratch.old_steps[item.step_idx as usize]
                        else {
                            unreachable!("tex quad item references Step::TexQuads");
                        };
                        push_tex(
                            &mut staged.steps,
                            &mut staged.tex_quads,
                            scratch.old_tex_quads[item.idx as usize],
                            image,
                            *nearest,
                            *content,
                        );
                    }
                }
            }
        }
    }

    // Drop any `Arc<device::Image>` / `Arc<Lut>` held in `old_steps` immediately
    // while retaining the vector capacity for the next frame.
    scratch.old_steps.clear();
}

// ---------------------------------------------------------------------------
// Public benchmark & differential-testing harness (no Vulkan device required)
// ---------------------------------------------------------------------------

pub mod bench_support {
    //! Lightweight Vulkan-free fixture mirroring `Staged`'s direct-step batcher
    //! end-to-end (mixed `Shape` + `TexQuad` extraction, `pad_direct_quad`,
    //! `shape_batch_bucket`, `tex_batch_bucket`, core layering/emission, and
    //! step coalescing) for standalone benchmarks and differential verification.

    use ash::vk::Handle as _;

    use super::{
        BatchDirectScratch, ItemRef, MAX_CHUNK, RunPlan, SHAPE_STEP, pad_direct_quad,
        plan_and_reorder_run, record, rects_overlap_f32, shape_batch_bucket, tex_batch_bucket,
    };

    /// Lightweight mirror of `Step` for headless benchmarking and fuzzing.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BenchStep {
        Shapes {
            first: u32,
            count: u32,
        },
        TexQuads {
            view_raw: u64,
            nearest: bool,
            first: u32,
            count: u32,
            content: u64,
        },
        Barrier(u32),
    }

    /// Headless direct-step scene with real `record::Shape` and `record::TexQuad` records.
    #[derive(Clone, Default)]
    pub struct BenchScene {
        pub steps: Vec<BenchStep>,
        pub(crate) shapes: Vec<record::Shape>,
        pub(crate) tex_quads: Vec<record::TexQuad>,
        pub(crate) clips: Vec<record::ClipRecord>,
    }

    /// Reusable scratch for benchmarking steady-state zero-alloc execution.
    #[derive(Default)]
    pub struct BenchScratch {
        pub(super) inner: BatchDirectScratch,
        old_steps: Vec<BenchStep>,
        old_shapes: Vec<record::Shape>,
        old_tex_quads: Vec<record::TexQuad>,
    }

    /// Returns a short description of the active SIMD backend on this CPU.
    pub fn active_simd_backend() -> &'static str {
        #[cfg(target_arch = "aarch64")]
        {
            "aarch64-neon-asm"
        }
        #[cfg(target_arch = "x86_64")]
        {
            if super::simd_x86::has_avx2() {
                "x86_64-avx2"
            } else {
                "x86_64-sse2"
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            "scalar"
        }
    }

    impl BenchScene {
        /// Resets `self` to a copy of `src` while reusing existing capacities.
        pub fn copy_from(&mut self, src: &Self) {
            self.steps.clear();
            self.steps.extend_from_slice(&src.steps);
            self.shapes.clear();
            self.shapes.extend_from_slice(&src.shapes);
            self.tex_quads.clear();
            self.tex_quads.extend_from_slice(&src.tex_quads);
            self.clips.clear();
            self.clips.extend_from_slice(&src.clips);
        }

        /// Adds a rounded-rectangle shape step.
        pub fn push_rrect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, opaque: bool) {
            let mut s = record::Shape::default();
            s.flags = [record::SHAPE_KIND_RRECT, 0, 0, 0];
            s.quad = [x, y, x + w, y + h];
            s.rect = s.quad;
            s.radii_top = [radius; 4];
            s.radii_bottom = [radius; 4];
            s.color = [1.0, 1.0, 1.0, if opaque { 1.0 } else { 0.5 }];
            s.params0[3] = 1.0;
            let idx = self.shapes.len() as u32;
            self.shapes.push(s);
            self.steps.push(BenchStep::Shapes {
                first: idx,
                count: 1,
            });
        }

        /// Adds a path shape step.
        pub fn push_path(&mut self, x: f32, y: f32, w: f32, h: f32) {
            let mut s = record::Shape::default();
            s.flags = [record::SHAPE_KIND_PATH, 0, 0, 0];
            s.quad = [x, y, x + w, y + h];
            s.rect = s.quad;
            s.color = [0.9, 0.9, 0.9, 1.0];
            s.params0[3] = 1.0;
            let idx = self.shapes.len() as u32;
            self.shapes.push(s);
            self.steps.push(BenchStep::Shapes {
                first: idx,
                count: 1,
            });
        }

        /// Adds a textured quad step (`kind`: 0=image, 1/2=glyph, 3=shadow).
        pub fn push_tex_quad(
            &mut self,
            rect: [f32; 4],
            kind: u32,
            clipped: bool,
            view_raw: u64,
            nearest: bool,
        ) {
            let tq = record::TexQuad {
                quad: [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]],
                flags: [kind, u32::from(clipped), 0, 0],
                color: [1.0, 1.0, 1.0, 1.0],
                ..Default::default()
            };
            let idx = self.tex_quads.len() as u32;
            self.tex_quads.push(tq);
            self.steps.push(BenchStep::TexQuads {
                view_raw,
                nearest,
                first: idx,
                count: 1,
                content: view_raw ^ 0x55aa,
            });
        }

        /// Builds a realistic Denial mobile home/drawer icon grid with `total_prims`
        /// primitives (each icon emits: rounded bg -> icon image quad -> text glyph
        /// quad, cycling across `num_textures` distinct texture views).
        pub fn mobile_icon_grid(total_prims: usize, num_textures: usize, cols: usize) -> Self {
            let mut scene = Self::default();
            let icons = total_prims / 3;
            let num_tex = num_textures.max(1) as u64;
            for i in 0..icons {
                let col = i % cols;
                let row = i / cols;
                let x = (col as f32) * 140.0 + 24.0;
                let y = (row as f32) * 160.0 + 40.0;
                let tex_id = 0x1000 + ((i as u64) % num_tex);
                // 1. Rounded card background (rrect)
                scene.push_rrect(x, y, 112.0, 112.0, 22.0, true);
                // 2. App icon bitmap overlapping the card
                scene.push_tex_quad([x + 16.0, y + 12.0, 80.0, 80.0], 0, false, tex_id, false);
                // 3. Label glyph run below icon (touching/overlapping bottom of card)
                scene.push_tex_quad(
                    [x + 12.0, y + 94.0, 88.0, 24.0],
                    1,
                    false,
                    0x2000 + ((i as u64) % num_tex),
                    true,
                );
            }
            // Add remainder primitives if `total_prims` is not divisible by 3.
            for rem in 0..(total_prims % 3) {
                let x = (rem as f32) * 140.0 + 24.0;
                let y = ((icons / cols + 1) as f32) * 160.0 + 40.0;
                if rem == 0 {
                    scene.push_rrect(x, y, 112.0, 112.0, 0.0, true);
                } else {
                    scene.push_path(x + 10.0, y + 10.0, 64.0, 64.0);
                }
            }
            scene
        }

        /// Builds a dense overlapping stack of `count` widgets alternating
        /// across multiple shape and texture pipelines.
        pub fn dense_overlapping_stack(count: usize) -> Self {
            let mut scene = Self::default();
            for i in 0..count {
                let off = (i as f32) * 1.5;
                match i % 4 {
                    0 => scene.push_rrect(100.0 + off, 100.0 + off, 400.0, 300.0, 16.0, false),
                    1 => scene.push_tex_quad(
                        [110.0 + off, 110.0 + off, 380.0, 280.0],
                        0,
                        false,
                        0x3000 + (i as u64 % 3),
                        false,
                    ),
                    2 => scene.push_path(120.0 + off, 120.0 + off, 360.0, 260.0),
                    _ => scene.push_tex_quad(
                        [115.0 + off, 115.0 + off, 370.0, 270.0],
                        1,
                        false,
                        0x4000,
                        true,
                    ),
                }
            }
            scene
        }

        /// Computes a deterministic 64-bit digest of steps, shapes, and tex_quads
        /// for equivalence verification and dead-code elimination prevention.
        pub fn digest(&self) -> u64 {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            let mix = |acc: &mut u64, v: u64| {
                *acc ^= v;
                *acc = acc.wrapping_mul(0x0000_0100_0000_01b3);
            };
            mix(&mut h, self.steps.len() as u64);
            for s in &self.steps {
                match *s {
                    BenchStep::Shapes { first, count } => {
                        mix(&mut h, 1);
                        mix(&mut h, (u64::from(first) << 32) | u64::from(count));
                    }
                    BenchStep::TexQuads {
                        view_raw,
                        nearest,
                        first,
                        count,
                        content,
                    } => {
                        mix(&mut h, 2);
                        mix(&mut h, view_raw);
                        mix(&mut h, u64::from(nearest));
                        mix(&mut h, (u64::from(first) << 32) | u64::from(count));
                        mix(&mut h, content);
                    }
                    BenchStep::Barrier(id) => {
                        mix(&mut h, 3);
                        mix(&mut h, u64::from(id));
                    }
                }
            }
            mix(&mut h, self.shapes.len() as u64);
            for sh in &self.shapes {
                for f in sh.quad {
                    mix(&mut h, u64::from(f.to_bits()));
                }
                mix(&mut h, u64::from(sh.flags[0]));
            }
            mix(&mut h, self.tex_quads.len() as u64);
            for tq in &self.tex_quads {
                for f in tq.quad {
                    mix(&mut h, u64::from(f.to_bits()));
                }
                mix(&mut h, u64::from(tq.flags[0]));
            }
            h
        }

        /// Exact bit-for-bit equality check (treating NaN bit patterns identically).
        pub fn eq_exact(&self, other: &Self) -> bool {
            if self.steps != other.steps
                || self.shapes.len() != other.shapes.len()
                || self.tex_quads.len() != other.tex_quads.len()
            {
                return false;
            }
            for (a, b) in self.shapes.iter().zip(&other.shapes) {
                if a.flags != b.flags
                    || a.aux != b.aux
                    || a.quad.map(f32::to_bits) != b.quad.map(f32::to_bits)
                    || a.color.map(f32::to_bits) != b.color.map(f32::to_bits)
                {
                    return false;
                }
            }
            for (a, b) in self.tex_quads.iter().zip(&other.tex_quads) {
                if a.flags != b.flags
                    || a.quad.map(f32::to_bits) != b.quad.map(f32::to_bits)
                    || a.color.map(f32::to_bits) != b.color.map(f32::to_bits)
                {
                    return false;
                }
            }
            true
        }

        /// Runs the exact legacy scalar algorithm (per-frame `Vec`s, scalar
        /// `rects_overlap_f32`, and `order.sort_unstable_by_key`).
        pub fn batch_scalar_legacy(&mut self, has_bindless: bool) {
            if self.steps.len() < 2 && self.shapes.len() < 2 && self.tex_quads.len() < 2 {
                return;
            }
            let has_direct = self
                .steps
                .iter()
                .any(|s| matches!(s, BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }));
            if !has_direct {
                return;
            }

            #[derive(Clone, Copy)]
            enum LegacyItemRef {
                Shape(u32),
                TexQuad { idx: u32, step_idx: usize },
            }
            struct DirectItem {
                item: LegacyItemRef,
                rect: [f32; 4],
                bucket: (u8, u64),
                orig: u32,
                layer: u32,
            }
            struct BatchLayer {
                union: [f32; 4],
                members: Vec<usize>,
            }
            enum LegacyRunPlan {
                Passthrough(usize, usize),
                Reordered(Vec<LegacyItemRef>),
            }

            let mut run_plans: Vec<LegacyRunPlan> = Vec::new();
            let mut any_reordered = false;
            let mut items: Vec<DirectItem> = Vec::new();
            let mut layers: Vec<BatchLayer> = Vec::new();
            let mut order: Vec<usize> = Vec::new();

            let mut cursor = 0usize;
            while cursor < self.steps.len() {
                if !matches!(
                    self.steps[cursor],
                    BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                ) {
                    let start = cursor;
                    cursor += 1;
                    while cursor < self.steps.len()
                        && !matches!(
                            self.steps[cursor],
                            BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                        )
                    {
                        cursor += 1;
                    }
                    run_plans.push(LegacyRunPlan::Passthrough(start, cursor));
                    continue;
                }
                let run_start = cursor;
                while cursor < self.steps.len()
                    && matches!(
                        self.steps[cursor],
                        BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                    )
                {
                    cursor += 1;
                }
                let run_end = cursor;

                items.clear();
                for (offset, step) in self.steps[run_start..run_end].iter().enumerate() {
                    let step_idx = run_start + offset;
                    match *step {
                        BenchStep::Shapes { first, count } => {
                            for idx in first..first + count {
                                let s = &self.shapes[idx as usize];
                                if s.quad == [0.0; 4] {
                                    continue;
                                }
                                let orig = items.len() as u32;
                                items.push(DirectItem {
                                    item: LegacyItemRef::Shape(idx),
                                    rect: pad_direct_quad(s.quad),
                                    bucket: shape_batch_bucket(s, &self.clips),
                                    orig,
                                    layer: 0,
                                });
                            }
                        }
                        BenchStep::TexQuads {
                            view_raw,
                            nearest,
                            first,
                            count,
                            ..
                        } => {
                            let view = ash::vk::ImageView::from_raw(view_raw);
                            for idx in first..first + count {
                                let tq = &self.tex_quads[idx as usize];
                                if tq.quad == [0.0; 4] {
                                    continue;
                                }
                                let orig = items.len() as u32;
                                items.push(DirectItem {
                                    item: LegacyItemRef::TexQuad { idx, step_idx },
                                    rect: pad_direct_quad(tq.quad),
                                    bucket: tex_batch_bucket(tq, view, nearest, has_bindless),
                                    orig,
                                    layer: 0,
                                });
                            }
                        }
                        BenchStep::Barrier(_) => unreachable!(),
                    }
                }

                if items.len() < 2 {
                    run_plans.push(LegacyRunPlan::Passthrough(run_start, run_end));
                    continue;
                }

                let mut orig_runs = 1usize;
                for w in items.windows(2) {
                    if w[0].bucket != w[1].bucket {
                        orig_runs += 1;
                    }
                }
                if orig_runs <= 2 && run_end - run_start <= 2 {
                    run_plans.push(LegacyRunPlan::Passthrough(run_start, run_end));
                    continue;
                }

                let mut reordered_refs: Vec<LegacyItemRef> = Vec::with_capacity(items.len());
                let mut new_runs = 0usize;
                let mut last_bucket: Option<(u8, u64)> = None;

                for chunk_start in (0..items.len()).step_by(MAX_CHUNK) {
                    let chunk_end = (chunk_start + MAX_CHUNK).min(items.len());
                    layers.clear();
                    for idx in chunk_start..chunk_end {
                        let rect = items[idx].rect;
                        let bucket = items[idx].bucket;
                        let mut target_layer = 0usize;
                        for l_idx in (0..layers.len()).rev() {
                            if l_idx < target_layer {
                                break;
                            }
                            if !rects_overlap_f32(rect, layers[l_idx].union) {
                                continue;
                            }
                            let mut diff_hit = false;
                            let mut same_hit = false;
                            for &member in &layers[l_idx].members {
                                if rects_overlap_f32(rect, items[member].rect) {
                                    if items[member].bucket != bucket {
                                        diff_hit = true;
                                        break;
                                    }
                                    same_hit = true;
                                }
                            }
                            if diff_hit {
                                target_layer = l_idx + 1;
                                break;
                            }
                            if same_hit {
                                target_layer = target_layer.max(l_idx);
                            }
                        }
                        items[idx].layer = target_layer as u32;
                        if target_layer == layers.len() {
                            layers.push(BatchLayer {
                                union: rect,
                                members: vec![idx],
                            });
                        } else {
                            let u = &mut layers[target_layer].union;
                            u[0] = u[0].min(rect[0]);
                            u[1] = u[1].min(rect[1]);
                            u[2] = u[2].max(rect[2]);
                            u[3] = u[3].max(rect[3]);
                            layers[target_layer].members.push(idx);
                        }
                    }

                    order.clear();
                    order.extend(chunk_start..chunk_end);
                    order.sort_unstable_by_key(|&i| {
                        (items[i].layer, items[i].bucket, items[i].orig)
                    });
                    for &i in &order {
                        let b = items[i].bucket;
                        if last_bucket != Some(b) {
                            new_runs += 1;
                            last_bucket = Some(b);
                        }
                        reordered_refs.push(items[i].item);
                    }
                }

                if new_runs < orig_runs {
                    any_reordered = true;
                    run_plans.push(LegacyRunPlan::Reordered(reordered_refs));
                } else {
                    run_plans.push(LegacyRunPlan::Passthrough(run_start, run_end));
                }
            }

            if !any_reordered {
                return;
            }

            let old_steps = std::mem::take(&mut self.steps);
            let old_shapes = std::mem::take(&mut self.shapes);
            let old_tex_quads = std::mem::take(&mut self.tex_quads);
            self.shapes.reserve(old_shapes.len());
            self.tex_quads.reserve(old_tex_quads.len());
            self.steps.reserve(old_steps.len());

            let push_shape =
                |steps: &mut Vec<BenchStep>, shapes: &mut Vec<record::Shape>, sh: record::Shape| {
                    let idx = shapes.len() as u32;
                    shapes.push(sh);
                    if let Some(BenchStep::Shapes { first, count }) = steps.last_mut()
                        && *first + *count == idx
                    {
                        *count += 1;
                    } else {
                        steps.push(BenchStep::Shapes {
                            first: idx,
                            count: 1,
                        });
                    }
                };
            let push_tex = |steps: &mut Vec<BenchStep>,
                            tex_quads: &mut Vec<record::TexQuad>,
                            tq: record::TexQuad,
                            view_raw: u64,
                            nearest: bool,
                            content: u64| {
                let idx = tex_quads.len() as u32;
                tex_quads.push(tq);
                if let Some(BenchStep::TexQuads {
                    view_raw: prev_view,
                    nearest: prev_nearest,
                    first,
                    count,
                    ..
                }) = steps.last_mut()
                    && *prev_view == view_raw
                    && *prev_nearest == nearest
                    && *first + *count == idx
                {
                    *count += 1;
                } else {
                    steps.push(BenchStep::TexQuads {
                        view_raw,
                        nearest,
                        first: idx,
                        count: 1,
                        content,
                    });
                }
            };

            for plan in run_plans {
                match plan {
                    LegacyRunPlan::Passthrough(start, end) => {
                        for &step in &old_steps[start..end] {
                            match step {
                                BenchStep::Shapes { first, count } => {
                                    let new_first = self.shapes.len() as u32;
                                    let end_i = (first + count) as usize;
                                    self.shapes
                                        .extend_from_slice(&old_shapes[first as usize..end_i]);
                                    if count > 0 {
                                        if let Some(BenchStep::Shapes {
                                            first: pf,
                                            count: pc,
                                        }) = self.steps.last_mut()
                                            && *pf + *pc == new_first
                                        {
                                            *pc += count;
                                        } else {
                                            self.steps.push(BenchStep::Shapes {
                                                first: new_first,
                                                count,
                                            });
                                        }
                                    }
                                }
                                BenchStep::TexQuads {
                                    view_raw,
                                    nearest,
                                    first,
                                    count,
                                    content,
                                } => {
                                    let new_first = self.tex_quads.len() as u32;
                                    let end_i = (first + count) as usize;
                                    self.tex_quads
                                        .extend_from_slice(&old_tex_quads[first as usize..end_i]);
                                    if count > 0 {
                                        if let Some(BenchStep::TexQuads {
                                            view_raw: pv,
                                            nearest: pn,
                                            first: pf,
                                            count: pc,
                                            ..
                                        }) = self.steps.last_mut()
                                            && *pv == view_raw
                                            && *pn == nearest
                                            && *pf + *pc == new_first
                                        {
                                            *pc += count;
                                        } else {
                                            self.steps.push(BenchStep::TexQuads {
                                                view_raw,
                                                nearest,
                                                first: new_first,
                                                count,
                                                content,
                                            });
                                        }
                                    }
                                }
                                BenchStep::Barrier(id) => self.steps.push(BenchStep::Barrier(id)),
                            }
                        }
                    }
                    LegacyRunPlan::Reordered(refs) => {
                        for item in refs {
                            match item {
                                LegacyItemRef::Shape(idx) => {
                                    push_shape(
                                        &mut self.steps,
                                        &mut self.shapes,
                                        old_shapes[idx as usize],
                                    );
                                }
                                LegacyItemRef::TexQuad { idx, step_idx } => {
                                    let BenchStep::TexQuads {
                                        view_raw,
                                        nearest,
                                        content,
                                        ..
                                    } = old_steps[step_idx]
                                    else {
                                        unreachable!();
                                    };
                                    push_tex(
                                        &mut self.steps,
                                        &mut self.tex_quads,
                                        old_tex_quads[idx as usize],
                                        view_raw,
                                        nearest,
                                        content,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        /// Runs the new SIMD SoA + zero-alloc + zero-sort batcher using the
        /// exact production `plan_and_reorder_run` kernel.
        pub fn batch_simd_soa(&mut self, has_bindless: bool, scratch: &mut BenchScratch) {
            if self.steps.len() < 2 && self.shapes.len() < 2 && self.tex_quads.len() < 2 {
                return;
            }
            let has_direct = self
                .steps
                .iter()
                .any(|s| matches!(s, BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }));
            if !has_direct {
                return;
            }

            let inner = &mut scratch.inner;
            inner.run_plans.clear();
            inner.reordered_refs.clear();
            let mut any_reordered = false;

            let mut cursor = 0usize;
            while cursor < self.steps.len() {
                if !matches!(
                    self.steps[cursor],
                    BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                ) {
                    let start = cursor;
                    cursor += 1;
                    while cursor < self.steps.len()
                        && !matches!(
                            self.steps[cursor],
                            BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                        )
                    {
                        cursor += 1;
                    }
                    inner.run_plans.push(RunPlan::Passthrough(start, cursor));
                    continue;
                }

                let run_start = cursor;
                while cursor < self.steps.len()
                    && matches!(
                        self.steps[cursor],
                        BenchStep::Shapes { .. } | BenchStep::TexQuads { .. }
                    )
                {
                    cursor += 1;
                }
                let run_end = cursor;

                inner.items_rect.clear();
                inner.items_bucket.clear();
                inner.items_ref.clear();

                for (offset, step) in self.steps[run_start..run_end].iter().enumerate() {
                    let step_idx = run_start + offset;
                    match *step {
                        BenchStep::Shapes { first, count } => {
                            for idx in first..first + count {
                                let s = &self.shapes[idx as usize];
                                if s.quad == [0.0; 4] {
                                    continue;
                                }
                                inner.items_rect.push(pad_direct_quad(s.quad));
                                inner
                                    .items_bucket
                                    .push(shape_batch_bucket(s, &self.clips));
                                inner.items_ref.push(ItemRef::shape(idx));
                            }
                        }
                        BenchStep::TexQuads {
                            view_raw,
                            nearest,
                            first,
                            count,
                            ..
                        } => {
                            let view = ash::vk::ImageView::from_raw(view_raw);
                            for idx in first..first + count {
                                let tq = &self.tex_quads[idx as usize];
                                if tq.quad == [0.0; 4] {
                                    continue;
                                }
                                inner.items_rect.push(pad_direct_quad(tq.quad));
                                inner.items_bucket.push(tex_batch_bucket(
                                    tq,
                                    view,
                                    nearest,
                                    has_bindless,
                                ));
                                inner.items_ref.push(ItemRef::tex_quad(idx, step_idx));
                            }
                        }
                        BenchStep::Barrier(_) => unreachable!(),
                    }
                }

                let plan = plan_and_reorder_run(inner, run_start, run_end);
                if matches!(plan, RunPlan::Reordered(..)) {
                    any_reordered = true;
                }
                inner.run_plans.push(plan);
            }

            if !any_reordered {
                return;
            }

            scratch.old_steps.clear();
            scratch.old_shapes.clear();
            scratch.old_tex_quads.clear();
            std::mem::swap(&mut self.steps, &mut scratch.old_steps);
            std::mem::swap(&mut self.shapes, &mut scratch.old_shapes);
            std::mem::swap(&mut self.tex_quads, &mut scratch.old_tex_quads);

            self.shapes.reserve(scratch.old_shapes.len());
            self.tex_quads.reserve(scratch.old_tex_quads.len());
            self.steps.reserve(scratch.old_steps.len());

            let push_shape =
                |steps: &mut Vec<BenchStep>, shapes: &mut Vec<record::Shape>, sh: record::Shape| {
                    let idx = shapes.len() as u32;
                    shapes.push(sh);
                    if let Some(BenchStep::Shapes { first, count }) = steps.last_mut()
                        && *first + *count == idx
                    {
                        *count += 1;
                    } else {
                        steps.push(BenchStep::Shapes {
                            first: idx,
                            count: 1,
                        });
                    }
                };
            let push_tex = |steps: &mut Vec<BenchStep>,
                            tex_quads: &mut Vec<record::TexQuad>,
                            tq: record::TexQuad,
                            view_raw: u64,
                            nearest: bool,
                            content: u64| {
                let idx = tex_quads.len() as u32;
                tex_quads.push(tq);
                if let Some(BenchStep::TexQuads {
                    view_raw: prev_view,
                    nearest: prev_nearest,
                    first,
                    count,
                    ..
                }) = steps.last_mut()
                    && *prev_view == view_raw
                    && *prev_nearest == nearest
                    && *first + *count == idx
                {
                    *count += 1;
                } else {
                    steps.push(BenchStep::TexQuads {
                        view_raw,
                        nearest,
                        first: idx,
                        count: 1,
                        content,
                    });
                }
            };

            for &plan in &scratch.inner.run_plans {
                match plan {
                    RunPlan::Passthrough(start, end) => {
                        for &step in &scratch.old_steps[start..end] {
                            match step {
                                BenchStep::Shapes { first, count } => {
                                    let new_first = self.shapes.len() as u32;
                                    let end_i = (first + count) as usize;
                                    self.shapes.extend_from_slice(
                                        &scratch.old_shapes[first as usize..end_i],
                                    );
                                    if count > 0 {
                                        if let Some(BenchStep::Shapes {
                                            first: pf,
                                            count: pc,
                                        }) = self.steps.last_mut()
                                            && *pf + *pc == new_first
                                        {
                                            *pc += count;
                                        } else {
                                            self.steps.push(BenchStep::Shapes {
                                                first: new_first,
                                                count,
                                            });
                                        }
                                    }
                                }
                                BenchStep::TexQuads {
                                    view_raw,
                                    nearest,
                                    first,
                                    count,
                                    content,
                                } => {
                                    let new_first = self.tex_quads.len() as u32;
                                    let end_i = (first + count) as usize;
                                    self.tex_quads.extend_from_slice(
                                        &scratch.old_tex_quads[first as usize..end_i],
                                    );
                                    if count > 0 {
                                        if let Some(BenchStep::TexQuads {
                                            view_raw: pv,
                                            nearest: pn,
                                            first: pf,
                                            count: pc,
                                            ..
                                        }) = self.steps.last_mut()
                                            && *pv == view_raw
                                            && *pn == nearest
                                            && *pf + *pc == new_first
                                        {
                                            *pc += count;
                                        } else {
                                            self.steps.push(BenchStep::TexQuads {
                                                view_raw,
                                                nearest,
                                                first: new_first,
                                                count,
                                                content,
                                            });
                                        }
                                    }
                                }
                                BenchStep::Barrier(id) => self.steps.push(BenchStep::Barrier(id)),
                            }
                        }
                    }
                    RunPlan::Reordered(refs_start, refs_end) => {
                        for &item in &scratch.inner.reordered_refs[refs_start..refs_end] {
                            if item.step_idx == SHAPE_STEP {
                                push_shape(
                                    &mut self.steps,
                                    &mut self.shapes,
                                    scratch.old_shapes[item.idx as usize],
                                );
                            } else {
                                let BenchStep::TexQuads {
                                    view_raw,
                                    nearest,
                                    content,
                                    ..
                                } = scratch.old_steps[item.step_idx as usize]
                                else {
                                    unreachable!();
                                };
                                push_tex(
                                    &mut self.steps,
                                    &mut self.tex_quads,
                                    scratch.old_tex_quads[item.idx as usize],
                                    view_raw,
                                    nearest,
                                    content,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit & differential fuzz tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::bench_support::{BenchScene, BenchScratch, BenchStep};
    use super::*;
    use crate::MaterialStep;

    /// Deterministic PRNG (xoshiro/splitmix64) for reproducible fuzz tests.
    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn next_usize(&mut self, bound: usize) -> usize {
            (self.next_u64() as usize) % bound
        }

        fn next_f32(&mut self, lo: f32, hi: f32) -> f32 {
            let u = ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32);
            lo + u * (hi - lo)
        }
    }

    /// Exact legacy scalar `batch_direct_steps` on `Staged` kept as reference oracle.
    fn batch_direct_steps_scalar_ref(staged: &mut Staged, has_bindless: bool) {
        if staged.steps.len() < 2 && staged.shapes.len() < 2 && staged.tex_quads.len() < 2 {
            return;
        }
        let has_direct = staged
            .steps
            .iter()
            .any(|s| matches!(s, Step::Shapes { .. } | Step::TexQuads { .. }));
        if !has_direct {
            return;
        }

        #[derive(Clone, Copy)]
        enum RefItem {
            Shape(u32),
            TexQuad { idx: u32, step_idx: usize },
        }
        struct DirectItem {
            item: RefItem,
            rect: [f32; 4],
            bucket: (u8, u64),
            orig: u32,
            layer: u32,
        }
        struct BatchLayer {
            union: [f32; 4],
            members: Vec<usize>,
        }
        enum RefPlan {
            Passthrough(usize, usize),
            Reordered(Vec<RefItem>),
        }

        let mut run_plans: Vec<RefPlan> = Vec::new();
        let mut any_reordered = false;
        let mut items: Vec<DirectItem> = Vec::new();
        let mut layers: Vec<BatchLayer> = Vec::new();
        let mut order: Vec<usize> = Vec::new();

        let mut cursor = 0usize;
        while cursor < staged.steps.len() {
            if !matches!(
                staged.steps[cursor],
                Step::Shapes { .. } | Step::TexQuads { .. }
            ) {
                let start = cursor;
                cursor += 1;
                while cursor < staged.steps.len()
                    && !matches!(
                        staged.steps[cursor],
                        Step::Shapes { .. } | Step::TexQuads { .. }
                    )
                {
                    cursor += 1;
                }
                run_plans.push(RefPlan::Passthrough(start, cursor));
                continue;
            }
            let run_start = cursor;
            while cursor < staged.steps.len()
                && matches!(
                    staged.steps[cursor],
                    Step::Shapes { .. } | Step::TexQuads { .. }
                )
            {
                cursor += 1;
            }
            let run_end = cursor;

            items.clear();
            for (offset, step) in staged.steps[run_start..run_end].iter().enumerate() {
                let step_idx = run_start + offset;
                match step {
                    Step::Shapes { first, count } => {
                        for idx in *first..*first + *count {
                            let s = &staged.shapes[idx as usize];
                            if s.quad == [0.0; 4] {
                                continue;
                            }
                            let orig = items.len() as u32;
                            items.push(DirectItem {
                                item: RefItem::Shape(idx),
                                rect: pad_direct_quad(s.quad),
                                bucket: shape_batch_bucket(s, &staged.clips),
                                orig,
                                layer: 0,
                            });
                        }
                    }
                    Step::TexQuads {
                        image,
                        nearest,
                        first,
                        count,
                        ..
                    } => {
                        for idx in *first..*first + *count {
                            let tq = &staged.tex_quads[idx as usize];
                            if tq.quad == [0.0; 4] {
                                continue;
                            }
                            let orig = items.len() as u32;
                            items.push(DirectItem {
                                item: RefItem::TexQuad { idx, step_idx },
                                rect: pad_direct_quad(tq.quad),
                                bucket: tex_batch_bucket(tq, image.view, *nearest, has_bindless),
                                orig,
                                layer: 0,
                            });
                        }
                    }
                    _ => unreachable!(),
                }
            }

            if items.len() < 2 {
                run_plans.push(RefPlan::Passthrough(run_start, run_end));
                continue;
            }

            let mut orig_runs = 1usize;
            for w in items.windows(2) {
                if w[0].bucket != w[1].bucket {
                    orig_runs += 1;
                }
            }
            if orig_runs <= 2 && run_end - run_start <= 2 {
                run_plans.push(RefPlan::Passthrough(run_start, run_end));
                continue;
            }

            let mut reordered_refs: Vec<RefItem> = Vec::with_capacity(items.len());
            let mut new_runs = 0usize;
            let mut last_bucket: Option<(u8, u64)> = None;

            for chunk_start in (0..items.len()).step_by(MAX_CHUNK) {
                let chunk_end = (chunk_start + MAX_CHUNK).min(items.len());
                layers.clear();
                for idx in chunk_start..chunk_end {
                    let rect = items[idx].rect;
                    let bucket = items[idx].bucket;
                    let mut target_layer = 0usize;
                    for l_idx in (0..layers.len()).rev() {
                        if l_idx < target_layer {
                            break;
                        }
                        if !rects_overlap_f32(rect, layers[l_idx].union) {
                            continue;
                        }
                        let mut diff_hit = false;
                        let mut same_hit = false;
                        for &member in &layers[l_idx].members {
                            if rects_overlap_f32(rect, items[member].rect) {
                                if items[member].bucket != bucket {
                                    diff_hit = true;
                                    break;
                                }
                                same_hit = true;
                            }
                        }
                        if diff_hit {
                            target_layer = l_idx + 1;
                            break;
                        }
                        if same_hit {
                            target_layer = target_layer.max(l_idx);
                        }
                    }
                    items[idx].layer = target_layer as u32;
                    if target_layer == layers.len() {
                        layers.push(BatchLayer {
                            union: rect,
                            members: vec![idx],
                        });
                    } else {
                        let u = &mut layers[target_layer].union;
                        u[0] = u[0].min(rect[0]);
                        u[1] = u[1].min(rect[1]);
                        u[2] = u[2].max(rect[2]);
                        u[3] = u[3].max(rect[3]);
                        layers[target_layer].members.push(idx);
                    }
                }

                order.clear();
                order.extend(chunk_start..chunk_end);
                order.sort_unstable_by_key(|&i| (items[i].layer, items[i].bucket, items[i].orig));
                for &i in &order {
                    let b = items[i].bucket;
                    if last_bucket != Some(b) {
                        new_runs += 1;
                        last_bucket = Some(b);
                    }
                    reordered_refs.push(items[i].item);
                }
            }

            if new_runs < orig_runs {
                any_reordered = true;
                run_plans.push(RefPlan::Reordered(reordered_refs));
            } else {
                run_plans.push(RefPlan::Passthrough(run_start, run_end));
            }
        }

        if !any_reordered {
            return;
        }

        let old_steps = std::mem::take(&mut staged.steps);
        let old_shapes = std::mem::take(&mut staged.shapes);
        let old_tex_quads = std::mem::take(&mut staged.tex_quads);
        staged.shapes.reserve(old_shapes.len());
        staged.tex_quads.reserve(old_tex_quads.len());
        staged.steps.reserve(old_steps.len());

        let push_shape =
            |steps: &mut Vec<Step>, shapes: &mut Vec<record::Shape>, sh: record::Shape| {
                let idx = shapes.len() as u32;
                shapes.push(sh);
                if let Some(Step::Shapes { first, count }) = steps.last_mut()
                    && *first + *count == idx
                {
                    *count += 1;
                } else {
                    steps.push(Step::Shapes {
                        first: idx,
                        count: 1,
                    });
                }
            };
        let push_tex = |steps: &mut Vec<Step>,
                        tex_quads: &mut Vec<record::TexQuad>,
                        tq: record::TexQuad,
                        image: &Arc<device::Image>,
                        nearest: bool,
                        content: u64| {
            let idx = tex_quads.len() as u32;
            tex_quads.push(tq);
            if let Some(Step::TexQuads {
                image: prev_img,
                nearest: prev_nearest,
                first,
                count,
                ..
            }) = steps.last_mut()
                && prev_img.view == image.view
                && *prev_nearest == nearest
                && *first + *count == idx
            {
                *count += 1;
            } else {
                steps.push(Step::TexQuads {
                    image: Arc::clone(image),
                    nearest,
                    first: idx,
                    count: 1,
                    content,
                });
            }
        };

        for plan in run_plans {
            match plan {
                RefPlan::Passthrough(start, end) => {
                    for step in &old_steps[start..end] {
                        match step {
                            Step::Shapes { first, count } => {
                                let new_first = staged.shapes.len() as u32;
                                let end_i = (*first + *count) as usize;
                                staged
                                    .shapes
                                    .extend_from_slice(&old_shapes[*first as usize..end_i]);
                                if *count > 0 {
                                    if let Some(Step::Shapes {
                                        first: pf,
                                        count: pc,
                                    }) = staged.steps.last_mut()
                                        && *pf + *pc == new_first
                                    {
                                        *pc += *count;
                                    } else {
                                        staged.steps.push(Step::Shapes {
                                            first: new_first,
                                            count: *count,
                                        });
                                    }
                                }
                            }
                            Step::TexQuads {
                                image,
                                nearest,
                                first,
                                count,
                                content,
                            } => {
                                let new_first = staged.tex_quads.len() as u32;
                                let end_i = (*first + *count) as usize;
                                staged
                                    .tex_quads
                                    .extend_from_slice(&old_tex_quads[*first as usize..end_i]);
                                if *count > 0 {
                                    if let Some(Step::TexQuads {
                                        image: pi,
                                        nearest: pn,
                                        first: pf,
                                        count: pc,
                                        ..
                                    }) = staged.steps.last_mut()
                                        && pi.view == image.view
                                        && *pn == *nearest
                                        && *pf + *pc == new_first
                                    {
                                        *pc += *count;
                                    } else {
                                        staged.steps.push(Step::TexQuads {
                                            image: Arc::clone(image),
                                            nearest: *nearest,
                                            first: new_first,
                                            count: *count,
                                            content: *content,
                                        });
                                    }
                                }
                            }
                            other => staged.steps.push(clone_step(other)),
                        }
                    }
                }
                RefPlan::Reordered(refs) => {
                    for item in refs {
                        match item {
                            RefItem::Shape(idx) => {
                                push_shape(
                                    &mut staged.steps,
                                    &mut staged.shapes,
                                    old_shapes[idx as usize],
                                );
                            }
                            RefItem::TexQuad { idx, step_idx } => {
                                let Step::TexQuads {
                                    image,
                                    nearest,
                                    content,
                                    ..
                                } = &old_steps[step_idx]
                                else {
                                    unreachable!();
                                };
                                push_tex(
                                    &mut staged.steps,
                                    &mut staged.tex_quads,
                                    old_tex_quads[idx as usize],
                                    image,
                                    *nearest,
                                    *content,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Asserts that every overlapping pair of direct primitives within each
    /// contiguous run between barriers preserves exact original paint order.
    fn assert_overlap_order_preserved(orig: &BenchScene, batched: &BenchScene) {
        // Assign each non-zero primitive in `orig` a unique id (stored in `color[0]`
        // by test generators) or match by exact padded quad + run segment.
        let extract_runs = |scene: &BenchScene| -> Vec<Vec<([f32; 4], u32)>> {
            let mut runs = Vec::new();
            let mut cur = Vec::new();
            for step in &scene.steps {
                match *step {
                    BenchStep::Shapes { first, count } => {
                        for idx in first..first + count {
                            let s = &scene.shapes[idx as usize];
                            if s.quad == [0.0; 4] {
                                continue;
                            }
                            cur.push((pad_direct_quad(s.quad), s.aux[3]));
                        }
                    }
                    BenchStep::TexQuads { first, count, .. } => {
                        for idx in first..first + count {
                            let tq = &scene.tex_quads[idx as usize];
                            if tq.quad == [0.0; 4] {
                                continue;
                            }
                            cur.push((pad_direct_quad(tq.quad), tq.flags[3]));
                        }
                    }
                    BenchStep::Barrier(_) => {
                        if !cur.is_empty() {
                            runs.push(std::mem::take(&mut cur));
                        }
                    }
                }
            }
            if !cur.is_empty() {
                runs.push(cur);
            }
            runs
        };

        let orig_runs = extract_runs(orig);
        let new_runs = extract_runs(batched);
        assert_eq!(orig_runs.len(), new_runs.len(), "barrier run count mismatch");
        for (o_run, n_run) in orig_runs.iter().zip(&new_runs) {
            assert_eq!(o_run.len(), n_run.len(), "non-zero item count mismatch");
            // Map unique tag -> position in `n_run`.
            let max_id = o_run.iter().map(|&(_, id)| id).max().unwrap_or(0) as usize;
            let mut pos = vec![usize::MAX; max_id + 1];
            for (p, &(_, id)) in n_run.iter().enumerate() {
                pos[id as usize] = p;
            }
            // Check pairwise overlap order within each MAX_CHUNK window (and across chunks).
            for i in 0..o_run.len() {
                let (ri, idi) = o_run[i];
                let pi = pos[idi as usize];
                assert_ne!(pi, usize::MAX);
                for &(rj, idj) in &o_run[i + 1..] {
                    if rects_overlap_f32(ri, rj) {
                        let pj = pos[idj as usize];
                        assert!(
                            pi < pj,
                            "overlap order violated: item {idi} (pos {pi}) vs item {idj} (pos {pj})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn simd_block_scanner_matches_scalar_on_random_and_edge_rects() {
        let mut rng = Rng::new(0x1234_5678_9abc_def0);
        let edge_vals = [
            f32::NEG_INFINITY,
            -1000.0,
            -0.5,
            -0.0,
            0.0,
            0.5,
            10.0,
            100.0,
            f32::INFINITY,
            f32::NAN,
        ];

        for trial in 0..400 {
            let n_blocks = 1 + rng.next_usize(12);
            let mut blocks = vec![SoaBlock::SENTINEL; n_blocks];
            let mut rects = Vec::with_capacity(n_blocks * BLOCK_WIDTH);
            for block in &mut blocks {
                let filled = 1 + rng.next_usize(BLOCK_WIDTH);
                for lane in 0..BLOCK_WIDTH {
                    let r = if lane < filled {
                        if trial % 4 == 0 {
                            [
                                edge_vals[rng.next_usize(edge_vals.len())],
                                edge_vals[rng.next_usize(edge_vals.len())],
                                edge_vals[rng.next_usize(edge_vals.len())],
                                edge_vals[rng.next_usize(edge_vals.len())],
                            ]
                        } else {
                            let x0 = rng.next_f32(-50.0, 200.0);
                            let y0 = rng.next_f32(-50.0, 200.0);
                            let w = rng.next_f32(-5.0, 40.0);
                            let h = rng.next_f32(-5.0, 40.0);
                            [x0, y0, x0 + w, y0 + h]
                        }
                    } else {
                        [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY]
                    };
                    block.set(lane, r);
                    rects.push(r);
                }
            }

            for q_idx in 0..25 {
                let query = if q_idx < 5 {
                    [
                        edge_vals[rng.next_usize(edge_vals.len())],
                        edge_vals[rng.next_usize(edge_vals.len())],
                        edge_vals[rng.next_usize(edge_vals.len())],
                        edge_vals[rng.next_usize(edge_vals.len())],
                    ]
                } else {
                    let x0 = rng.next_f32(-50.0, 200.0);
                    let y0 = rng.next_f32(-50.0, 200.0);
                    let w = rng.next_f32(-2.0, 50.0);
                    let h = rng.next_f32(-2.0, 50.0);
                    [x0, y0, x0 + w, y0 + h]
                };

                let end_block = rng.next_usize(n_blocks + 1);
                let mut expected = (0usize, 0u32);
                for b in (0..end_block).rev() {
                    let mut m = 0u32;
                    for lane in 0..BLOCK_WIDTH {
                        if rects_overlap_f32(query, rects[b * BLOCK_WIDTH + lane]) {
                            m |= 1u32 << lane;
                        }
                    }
                    if m != 0 {
                        expected = (b, m);
                        break;
                    }
                }

                #[cfg(target_arch = "aarch64")]
                {
                    let q = simd_neon::SimdQuery::new(query);
                    let got = simd_neon::scan_blocks_rev(q, &blocks[..end_block]);
                    assert_eq!(got, expected, "NEON scan_blocks_rev mismatch at trial {trial}");
                    if end_block > 0 {
                        let mut exp_one = 0u32;
                        let b = end_block - 1;
                        for lane in 0..BLOCK_WIDTH {
                            if rects_overlap_f32(query, rects[b * BLOCK_WIDTH + lane]) {
                                exp_one |= 1u32 << lane;
                            }
                        }
                        assert_eq!(
                            simd_neon::scan_one_block(q, &blocks[b]),
                            exp_one,
                            "NEON scan_one_block mismatch"
                        );
                    }
                }

                #[cfg(target_arch = "x86_64")]
                {
                    let q_sse = simd_x86::SimdQuerySse2::new(query);
                    assert_eq!(
                        simd_x86::scan_blocks_rev_sse2(q_sse, &blocks[..end_block]),
                        expected,
                        "SSE2 scan_blocks_rev mismatch at trial {trial}"
                    );
                    if simd_x86::has_avx2() {
                        // SAFETY: `has_avx2()` checked above.
                        let got_avx2 = unsafe {
                            let q_avx = simd_x86::SimdQueryAvx2::new(query);
                            simd_x86::scan_blocks_rev_avx2(q_avx, &blocks[..end_block])
                        };
                        assert_eq!(
                            got_avx2, expected,
                            "AVX2 scan_blocks_rev mismatch at trial {trial}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn order_distinct_buckets_matches_std_sort_for_all_sizes() {
        let mut rng = Rng::new(0xfeed_face_cafe_babe);
        for &n in &[0usize, 1, 2, 3, 7, 16, 24, 25, 40, 128, 512] {
            let mut a: Vec<LayerBucket> = (0..n)
                .map(|i| LayerBucket {
                    key: ((rng.next_u64() % 12) as u8, rng.next_u64()),
                    head: i as u16,
                    tail: i as u16,
                })
                .collect();
            let mut b = a.clone();
            order_distinct_buckets(&mut a);
            b.sort_unstable_by_key(|x| x.key);
            let a_keys: Vec<_> = a.iter().map(|x| x.key).collect();
            let b_keys: Vec<_> = b.iter().map(|x| x.key).collect();
            assert_eq!(a_keys, b_keys, "bucket ordering mismatch for n={n}");
        }
    }

    #[test]
    fn differential_fuzz_240_mixed_scenes_exact_equivalence() {
        let mut rng = Rng::new(0x0123_4567_89ab_cdef);
        let mut scratch = BenchScratch::default();

        // First test canonical structured grids + dense stacks.
        for &(prims, textures, cols) in &[
            (64, 1, 4),
            (64, 4, 4),
            (180, 4, 6),
            (480, 4, 8),
            (768, 6, 16), // > MAX_CHUNK (512)
        ] {
            for has_bindless in [true, false] {
                let base = BenchScene::mobile_icon_grid(prims, textures, cols);
                let mut ref_scene = base.clone();
                let mut opt_scene = base;
                ref_scene.batch_scalar_legacy(has_bindless);
                opt_scene.batch_simd_soa(has_bindless, &mut scratch);
                assert!(
                    ref_scene.eq_exact(&opt_scene),
                    "grid mismatch prims={prims} tex={textures} bindless={has_bindless}"
                );
            }
        }

        for has_bindless in [true, false] {
            let base = BenchScene::dense_overlapping_stack(128);
            let mut ref_scene = base.clone();
            let mut opt_scene = base;
            ref_scene.batch_scalar_legacy(has_bindless);
            opt_scene.batch_simd_soa(has_bindless, &mut scratch);
            assert!(ref_scene.eq_exact(&opt_scene), "dense stack mismatch");
        }

        // 240 randomized fuzz scenes covering alternating grids, overlapping
        // cards, barriers, zero-area/touching/negative/NaN rects, > MAX_CHUNK,
        // high distinct texture counts (Tier 3 heapsort), and bindless on/off.
        for seed in 0..240u32 {
            let has_bindless = (seed & 1) == 0;
            let mut scene = BenchScene::default();

            let item_count = match seed % 6 {
                0 => 1 + rng.next_usize(16),
                1 => 30 + rng.next_usize(120),
                2 => 200 + rng.next_usize(350),
                3 => 520 + rng.next_usize(420), // Forces multi-chunk (> 512)
                4 => 80 + rng.next_usize(100),  // High texture diversity (Tier 3)
                _ => 40 + rng.next_usize(80),   // Degenerate / NaN / touching stress
            };

            let num_textures = if seed % 6 == 4 { 48u64 } else { 5u64 };

            for i in 0..item_count {
                // Insert occasional barrier steps between runs.
                if i > 0 && rng.next_usize(90) == 0 {
                    scene.steps.push(BenchStep::Barrier(i as u32));
                }

                let quad = if seed % 6 == 5 && rng.next_usize(5) == 0 {
                    match rng.next_usize(6) {
                        0 => [0.0, 0.0, 0.0, 0.0], // Skipped zero quad
                        1 => [10.0, 10.0, 10.0, 10.0], // Zero-area degenerate
                        2 => [50.0, 50.0, 20.0, 20.0], // Inverted bounds
                        3 => [-100.0, -50.0, -10.0, -5.0], // Negative coordinates
                        4 => [10.0, f32::NAN, 40.0, 50.0], // NaN coordinate
                        _ => {
                            // Touching edges on a 20px grid (tests strict `<` after +0.5 pad).
                            let gx = (rng.next_usize(4) as f32) * 20.0;
                            let gy = (rng.next_usize(4) as f32) * 20.0;
                            [gx, gy, gx + 19.0, gy + 19.0]
                        }
                    }
                } else if seed % 3 == 0 {
                    // Clustered cards (overlapping widgets within disjoint cells).
                    let cell = rng.next_usize(16);
                    let cx = ((cell % 4) as f32) * 120.0;
                    let cy = ((cell / 4) as f32) * 120.0;
                    let x = cx + rng.next_f32(0.0, 40.0);
                    let y = cy + rng.next_f32(0.0, 40.0);
                    [x, y, x + rng.next_f32(10.0, 70.0), y + rng.next_f32(10.0, 70.0)]
                } else {
                    let x = rng.next_f32(-20.0, 400.0);
                    let y = rng.next_f32(-20.0, 400.0);
                    [x, y, x + rng.next_f32(5.0, 90.0), y + rng.next_f32(5.0, 90.0)]
                };

                let tag = i as u32;

                if rng.next_usize(2) == 0 {
                    let mut s = record::Shape::default();
                    let kind = match rng.next_usize(4) {
                        0 => record::SHAPE_KIND_RRECT,
                        1 => record::SHAPE_KIND_RRECT,
                        2 => record::SHAPE_KIND_PATH,
                        _ => 99,
                    };
                    s.flags = [kind, (rng.next_usize(2)) as u32, 0, 0];
                    s.quad = quad;
                    s.rect = quad;
                    if rng.next_usize(2) == 0 {
                        s.radii_top = [8.0; 4];
                        s.radii_bottom = [8.0; 4];
                    }
                    s.color = [1.0, 0.5, 0.25, if rng.next_usize(2) == 0 { 1.0 } else { 0.4 }];
                    s.params0[3] = 1.0;
                    s.aux[3] = tag;
                    let idx = scene.shapes.len() as u32;
                    scene.shapes.push(s);
                    // Sometimes merge consecutive items into one multi-count step.
                    if rng.next_usize(3) == 0
                        && let Some(BenchStep::Shapes { first, count }) = scene.steps.last_mut()
                        && *first + *count == idx
                    {
                        *count += 1;
                    } else {
                        scene.steps.push(BenchStep::Shapes {
                            first: idx,
                            count: 1,
                        });
                    }
                } else {
                    let tq = record::TexQuad {
                        quad,
                        flags: [
                            rng.next_usize(5) as u32,
                            rng.next_usize(2) as u32,
                            0,
                            tag,
                        ],
                        color: [1.0; 4],
                        ..Default::default()
                    };
                    let view_raw = 0x1000 + (rng.next_u64() % num_textures);
                    let nearest = rng.next_usize(2) == 0;
                    let idx = scene.tex_quads.len() as u32;
                    scene.tex_quads.push(tq);
                    if rng.next_usize(3) == 0
                        && let Some(BenchStep::TexQuads {
                            view_raw: pv,
                            nearest: pn,
                            first,
                            count,
                            ..
                        }) = scene.steps.last_mut()
                        && *pv == view_raw
                        && *pn == nearest
                        && *first + *count == idx
                    {
                        *count += 1;
                    } else {
                        scene.steps.push(BenchStep::TexQuads {
                            view_raw,
                            nearest,
                            first: idx,
                            count: 1,
                            content: view_raw ^ 0xaa55,
                        });
                    }
                }
            }

            let mut ref_scene = scene.clone();
            let mut opt_scene = scene.clone();
            ref_scene.batch_scalar_legacy(has_bindless);
            opt_scene.batch_simd_soa(has_bindless, &mut scratch);

            assert!(
                ref_scene.eq_exact(&opt_scene),
                "fuzz seed={seed} bindless={has_bindless} items={item_count} diverged from legacy"
            );
            // Skip NaN scene for transitive pairwise check (NaN rects never overlap).
            if seed % 6 != 5 {
                assert_overlap_order_preserved(&scene, &opt_scene);
            }
        }
    }

    #[test]
    fn staged_shapes_and_material_barriers_match_scalar_reference() {
        let mut rng = Rng::new(0xdead_beef_0001_0002);
        let mut scratch = BatchDirectScratch::default();

        for trial in 0..40 {
            let mut staged_ref = Staged::default();
            let mut staged_opt = Staged::default();
            let count = 32 + rng.next_usize(180);

            for i in 0..count {
                if i > 0 && i % 47 == 0 {
                    let mat = Step::Material(MaterialStep {
                        record: i as u32,
                        plan: record::FrostPlan::NONE,
                        frost: None,
                        fresh: false,
                        below: 0,
                        made: 0,
                        window: None,
                        frozen: None,
                        shared_with_leader: None,
                        chain_from: None,
                        direct_source: None,
                        visible: Vec::new(),
                    });
                    staged_ref.steps.push(clone_step(&mat));
                    staged_opt.steps.push(mat);
                }

                let col = i % 6;
                let row = i / 6;
                let x = (col as f32) * 100.0 + rng.next_f32(0.0, 20.0);
                let y = (row as f32) * 100.0 + rng.next_f32(0.0, 20.0);
                let mut sh = record::Shape::default();
                sh.flags = [
                    if i % 3 == 2 {
                        record::SHAPE_KIND_PATH
                    } else {
                        record::SHAPE_KIND_RRECT
                    },
                    0,
                    0,
                    0,
                ];
                sh.quad = [x, y, x + 60.0, y + 60.0];
                sh.rect = sh.quad;
                if i % 3 == 0 {
                    sh.radii_top = [12.0; 4];
                    sh.radii_bottom = [12.0; 4];
                }
                sh.color = [1.0, 1.0, 1.0, if i % 2 == 0 { 1.0 } else { 0.5 }];
                sh.params0[3] = 1.0;

                let idx = staged_ref.shapes.len() as u32;
                staged_ref.shapes.push(sh);
                staged_opt.shapes.push(sh);
                staged_ref.steps.push(Step::Shapes {
                    first: idx,
                    count: 1,
                });
                staged_opt.steps.push(Step::Shapes {
                    first: idx,
                    count: 1,
                });
            }

            let has_bindless = (trial & 1) == 0;
            batch_direct_steps_scalar_ref(&mut staged_ref, has_bindless);
            batch_direct_steps_with_scratch(&mut staged_opt, has_bindless, &mut scratch);

            assert_eq!(staged_ref.steps.len(), staged_opt.steps.len());
            assert_eq!(staged_ref.shapes.len(), staged_opt.shapes.len());
            for (a, b) in staged_ref.steps.iter().zip(&staged_opt.steps) {
                match (a, b) {
                    (
                        Step::Shapes {
                            first: fa,
                            count: ca,
                        },
                        Step::Shapes {
                            first: fb,
                            count: cb,
                        },
                    ) => assert_eq!((fa, ca), (fb, cb)),
                    (Step::Material(ma), Step::Material(mb)) => assert_eq!(ma.record, mb.record),
                    _ => panic!("step variant mismatch on trial {trial}"),
                }
            }
            for (a, b) in staged_ref.shapes.iter().zip(&staged_opt.shapes) {
                assert_eq!(a.flags, b.flags);
                assert_eq!(a.quad.map(f32::to_bits), b.quad.map(f32::to_bits));
                assert_eq!(a.color.map(f32::to_bits), b.color.map(f32::to_bits));
            }
        }
    }

    #[test]
    fn steady_state_scratch_reuses_all_allocations() {
        let base = BenchScene::mobile_icon_grid(180, 4, 6);
        let mut scratch = BenchScratch::default();
        let mut work = base.clone();

        // Warm up ping-pong buffers (2 frames so both `work` and `scratch.old_*`
        // have reached steady-state capacity).
        for _ in 0..2 {
            work.copy_from(&base);
            work.batch_simd_soa(false, &mut scratch);
        }

        let caps_before = [
            work.steps.capacity(),
            work.shapes.capacity(),
            work.tex_quads.capacity(),
            scratch.inner.run_plans.capacity(),
            scratch.inner.items_rect.capacity(),
            scratch.inner.items_bucket.capacity(),
            scratch.inner.items_ref.capacity(),
            scratch.inner.reordered_refs.capacity(),
            scratch.inner.layers.len(),
            scratch.inner.layers.capacity(),
            scratch.inner.layer_unions.capacity(),
            scratch.inner.next_in_bucket.capacity(),
            scratch.inner.layer_buckets.capacity(),
        ];
        let ptrs_before = (
            scratch.inner.items_rect.as_ptr(),
            scratch.inner.reordered_refs.as_ptr(),
            scratch.inner.layers.as_ptr(),
        );

        for _ in 0..10 {
            work.copy_from(&base);
            work.batch_simd_soa(false, &mut scratch);
        }

        let caps_after = [
            work.steps.capacity(),
            work.shapes.capacity(),
            work.tex_quads.capacity(),
            scratch.inner.run_plans.capacity(),
            scratch.inner.items_rect.capacity(),
            scratch.inner.items_bucket.capacity(),
            scratch.inner.items_ref.capacity(),
            scratch.inner.reordered_refs.capacity(),
            scratch.inner.layers.len(),
            scratch.inner.layers.capacity(),
            scratch.inner.layer_unions.capacity(),
            scratch.inner.next_in_bucket.capacity(),
            scratch.inner.layer_buckets.capacity(),
        ];
        let ptrs_after = (
            scratch.inner.items_rect.as_ptr(),
            scratch.inner.reordered_refs.as_ptr(),
            scratch.inner.layers.as_ptr(),
        );
        assert_eq!(caps_before, caps_after, "steady-state capacities grew");
        assert_eq!(ptrs_before, ptrs_after, "steady-state buffers reallocated");
    }
}
