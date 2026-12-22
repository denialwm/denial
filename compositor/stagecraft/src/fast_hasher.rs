//! Hardware-accelerated 4-lane AES `FastHasher` (GXHash-style) with a clean
//! `wymix` fallback for Stagecraft frost and overlay fingerprinting.
//!
//! - On AArch64 (`std::arch::is_aarch64_feature_detected!("aes")`): processes
//!   64 bytes/iteration across 4 independent 128-bit NEON lanes using back-to-back
//!   `aese` + `aesmc` pairs (preserving macro-op fusion on Cortex-A720/A520),
//!   with zero-branch overlapping 64-byte tails for `65..=128` and `> 128` bytes.
//! - On x86-64 (`aes` + `sse4.1`): processes 64 bytes/iteration across 4
//!   independent XMM lanes using unaligned loads + `aesenc`, with 1-round
//!   parallel lanes for `32..=64` bytes, branchless 2-round overlapping lanes
//!   for `65..=128` bytes, and 4-lane asm loop + overlapping 64-byte tail for
//!   `> 128` bytes.
//! - Small inputs (`< 32` bytes) and scalar integer writes (`write_u8`,
//!   `write_u16`, `write_u32`, `write_u64`) execute inline in GPRs without
//!   cross-target-feature call or SIMD domain-crossing overhead.
//! - Finalization folds `(s0, s1, len)` through a single `wymix` after
//!   high-to-low 32-bit mixing, delivering full 64-bit avalanche in ~4 cycles.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::hash::Hasher;
use std::sync::atomic::{AtomicU8, Ordering};

const WY0: u64 = 0xa076_1d64_78bd_642f;
const WY1: u64 = 0xe703_7ed1_a0b4_28db;
const WY2: u64 = 0x8ebc_6af0_9c88_c6e3;
const WY3: u64 = 0x5899_65cc_7537_4cc3;

// Odd 64-bit multipliers (invertible mod 2^64) for bijective scalar steps.
const M_U8: u64 = 0x9e37_79b9_7f4a_7c15;
const M_U16: u64 = 0xbf58_476d_1ce4_e5b9;
const M_U32: u64 = 0x94d0_49bb_1331_11eb;
const M_U64: u64 = 0xd6e8_feb8_6659_fd93;

// High-entropy domain separation keys (derived from fractional bits of pi).
const K_U8: u64 = 0x243f_6a88_85a3_08d3;
const K_U16: u64 = 0x1319_8a2e_0370_7344;
const K_U32: u64 = 0xa409_3822_299f_31d0;
const K_U64: u64 = 0x082e_fa98_ec4e_6c89;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[repr(C, align(16))]
struct Key128([u64; 2]);

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static AES_K0: Key128 = Key128([0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344]);
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static AES_K1: Key128 = Key128([0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89]);
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static AES_K2: Key128 = Key128([0x4528_21e6_38d0_1377, 0xbe54_66cf_34e9_0c6c]);
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static AES_K3: Key128 = Key128([0xc0ac_29b7_c97c_50dd, 0x3f84_d5b5_b547_0917]);

/// Cached runtime CPU feature probe: 0 = uninitialized, 1 = no AES, 2 = AES active.
#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "aes"),
    all(
        target_arch = "x86_64",
        target_feature = "aes",
        target_feature = "sse4.1"
    )
)))]
static HW_AES_CACHE: AtomicU8 = AtomicU8::new(0);

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "aes"),
    all(
        target_arch = "x86_64",
        target_feature = "aes",
        target_feature = "sse4.1"
    )
)))]
#[cold]
#[inline(never)]
fn detect_hw_aes_slow() -> bool {
    let supported = {
        #[cfg(target_arch = "aarch64")]
        {
            std::arch::is_aarch64_feature_detected!("aes")
        }
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("aes")
                && std::arch::is_x86_feature_detected!("sse4.1")
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            false
        }
    };
    HW_AES_CACHE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
    supported
}

/// Returns `true` when the hardware 4-lane AES path is enabled on this CPU.
#[inline(always)]
pub fn hw_aes_enabled() -> bool {
    #[cfg(all(target_arch = "aarch64", target_feature = "aes"))]
    {
        true
    }
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "aes",
        target_feature = "sse4.1"
    ))]
    {
        true
    }
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "aes"),
        all(
            target_arch = "x86_64",
            target_feature = "aes",
            target_feature = "sse4.1"
        )
    )))]
    {
        match HW_AES_CACHE.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => detect_hw_aes_slow(),
        }
    }
}

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let r = u128::from(a).wrapping_mul(u128::from(b));
    (r as u64) ^ ((r >> 64) as u64)
}

/// Strictly in-bounds partial read for `1 <= len <= 15` bytes into `(lo, hi)`.
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes, and `1 <= len <= 15`.
#[inline(always)]
unsafe fn load_partial_1_15(ptr: *const u8, len: usize) -> (u64, u64) {
    // SAFETY: Caller guarantees `ptr` is valid for `len` bytes and `1 <= len <= 15`.
    // Every branch reads strictly within `0..len`:
    // - `len >= 8`: `[0..8)` and `[len-8..len)`
    // - `4 <= len < 8`: `[0..4)` and `[len-4..len)`
    // - `1 <= len < 4`: indices `0`, `len >> 1`, and `len - 1`
    unsafe {
        if len >= 8 {
            let lo = ptr.cast::<u64>().read_unaligned();
            let hi = ptr.add(len - 8).cast::<u64>().read_unaligned();
            (lo, hi)
        } else if len >= 4 {
            let lo = u64::from(ptr.cast::<u32>().read_unaligned());
            let hi = u64::from(ptr.add(len - 4).cast::<u32>().read_unaligned());
            (lo, hi)
        } else {
            let b0 = u64::from(*ptr);
            let b1 = u64::from(*ptr.add(len >> 1));
            let b2 = u64::from(*ptr.add(len - 1));
            (b0 | (b1 << 8) | (b2 << 16), 0)
        }
    }
}

/// Fast, zero-dependency 64-bit non-cryptographic hasher for internal frost and
/// overlay fingerprinting.
#[derive(Clone, Copy, Debug)]
pub struct FastHasher {
    s0: u64,
    s1: u64,
    len: u64,
}

impl FastHasher {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            s0: WY0,
            s1: WY1,
            len: 0,
        }
    }

    /// Returns `true` when the runtime-detected hardware AES path is active.
    #[inline(always)]
    pub fn hw_aes_active() -> bool {
        hw_aes_enabled()
    }

    /// Inline GPR fast path for `1 <= bytes.len() <= 31` bytes (avoids
    /// cross-target-feature call and GPR<->SIMD transfer overhead on tiny
    /// payloads like 16-byte rects/colors and 20-byte push blocks).
    #[inline(always)]
    fn write_under_32_inline(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        let ptr = bytes.as_ptr();
        if len >= 16 {
            // SAFETY: `16 <= len <= 31`, so `[0..16)` is strictly in-bounds.
            let (a0, b0) = unsafe {
                (
                    ptr.cast::<u64>().read_unaligned(),
                    ptr.add(8).cast::<u64>().read_unaligned(),
                )
            };
            if len == 16 {
                let mixed = wymix(a0 ^ WY1, b0 ^ self.s0);
                self.s0 = mixed;
                self.s1 = self.s1.wrapping_add(a0 ^ b0.rotate_left(29));
            } else {
                // SAFETY: `17 <= len <= 31`, so `[len-16..len)` is strictly in-bounds.
                let (a1, b1) = unsafe {
                    (
                        ptr.add(len - 16).cast::<u64>().read_unaligned(),
                        ptr.add(len - 8).cast::<u64>().read_unaligned(),
                    )
                };
                let tag = (len as u64).wrapping_mul(M_U8);
                let s0 = wymix(a0 ^ WY1, b0 ^ self.s0);
                let s1 = wymix(a1 ^ WY2 ^ tag, b1 ^ self.s1);
                self.s0 = s0;
                self.s1 = s1;
            }
            return;
        }
        // SAFETY: `1 <= len <= 15`, and `bytes` is valid for `len` bytes.
        let (lo, hi) = unsafe { load_partial_1_15(ptr, len) };
        let tag = (len as u64).wrapping_mul(M_U8);
        let t0 = (self.s0 ^ lo ^ tag).wrapping_mul(M_U64);
        let s0 = self.s1 ^ t0.rotate_left(29);
        let t1 = (s0 ^ hi ^ K_U32 ^ tag).wrapping_mul(M_U32);
        self.s0 = t0 ^ t1.rotate_left(29);
        self.s1 = t1;
    }

    /// Software 2-lane `wymix` byte compression for `bytes.len() >= 32`.
    /// Used automatically when hardware AES instructions are unavailable.
    #[cfg_attr(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        cold,
        inline(never)
    )]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        inline
    )]
    pub(crate) fn write_wymix_32plus(&mut self, bytes: &[u8]) {
        let mut s0 = self.s0;
        let mut s1 = self.s1;
        let len = bytes.len();
        let ptr = bytes.as_ptr();
        let mut off = 0usize;
        while off + 32 <= len {
            // SAFETY: `off + 32 <= len`, so all four unaligned 8-byte reads are
            // strictly within `bytes`.
            let (a0, b0, a1, b1) = unsafe {
                (
                    ptr.add(off).cast::<u64>().read_unaligned(),
                    ptr.add(off + 8).cast::<u64>().read_unaligned(),
                    ptr.add(off + 16).cast::<u64>().read_unaligned(),
                    ptr.add(off + 24).cast::<u64>().read_unaligned(),
                )
            };
            s0 = wymix(a0 ^ WY1, b0 ^ s0);
            s1 = wymix(a1 ^ WY2, b1 ^ s1);
            off += 32;
        }
        if off + 16 <= len {
            // SAFETY: `off + 16 <= len`, so both unaligned 8-byte reads are
            // strictly within `bytes`.
            let (a, b) = unsafe {
                (
                    ptr.add(off).cast::<u64>().read_unaligned(),
                    ptr.add(off + 8).cast::<u64>().read_unaligned(),
                )
            };
            s0 = wymix(a ^ WY1, b ^ s0);
            off += 16;
        }
        if off < len {
            // SAFETY: Caller guarantees `len >= 32`, so reading 16 bytes at
            // `len - 16` is strictly within `bytes`.
            let (a, b) = unsafe {
                (
                    ptr.add(len - 16).cast::<u64>().read_unaligned(),
                    ptr.add(len - 8).cast::<u64>().read_unaligned(),
                )
            };
            s1 = wymix(a ^ WY2 ^ (len as u64), b ^ s1 ^ WY3);
        } else {
            s1 = wymix(s1 ^ WY3, (len as u64) ^ WY0);
        }
        self.s0 = s0;
        self.s1 = s1;
    }

    /// Writes `bytes` explicitly through the `wymix` software fallback path
    /// (for testing and benchmarking the fallback on AES-capable CPUs).
    #[inline]
    pub fn write_fallback(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        if len == 0 {
            return;
        }
        self.len = self.len.wrapping_add(len as u64);
        if len < 32 {
            self.write_under_32_inline(bytes);
        } else {
            self.write_wymix_32plus(bytes);
        }
    }
}

impl Default for FastHasher {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for FastHasher {
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        if len == 0 {
            return;
        }
        self.len = self.len.wrapping_add(len as u64);
        if len < 32 {
            self.write_under_32_inline(bytes);
            return;
        }
        if hw_aes_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_aes_enabled()` verified `is_aarch64_feature_detected!("aes")`,
                // and `len >= 32` guarantees `bytes.as_ptr()` is valid for `len` bytes.
                let (s0, s1) = unsafe { write_aes_aarch64(self.s0, self.s1, bytes.as_ptr(), len) };
                self.s0 = s0;
                self.s1 = s1;
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_aes_enabled()` verified `aes` and `sse4.1`,
                // and `len >= 32` guarantees `bytes.as_ptr()` is valid for `len` bytes.
                let (s0, s1) = unsafe { write_aes_x86_64(self.s0, self.s1, bytes.as_ptr(), len) };
                self.s0 = s0;
                self.s1 = s1;
                return;
            }
        }
        self.write_wymix_32plus(bytes);
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.len = self.len.wrapping_add(1);
        let t = (self.s0 ^ u64::from(i) ^ K_U8).wrapping_mul(M_U8);
        self.s0 = self.s1 ^ t.rotate_left(29);
        self.s1 = t;
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.len = self.len.wrapping_add(2);
        let t = (self.s0 ^ u64::from(i) ^ K_U16).wrapping_mul(M_U16);
        self.s0 = self.s1 ^ t.rotate_left(29);
        self.s1 = t;
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.len = self.len.wrapping_add(4);
        let t = (self.s0 ^ u64::from(i) ^ K_U32).wrapping_mul(M_U32);
        self.s0 = self.s1 ^ t.rotate_left(29);
        self.s1 = t;
    }

    #[inline(always)]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.len = self.len.wrapping_add(8);
        let t = (self.s0 ^ i ^ K_U64).wrapping_mul(M_U64);
        self.s0 = self.s1 ^ t.rotate_left(29);
        self.s1 = t;
    }

    #[inline(always)]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline(always)]
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        let a = self.s0 ^ self.len ^ WY1;
        let b = self.s1 ^ WY2;
        wymix(a ^ (a >> 32), b ^ (b >> 32))
    }
}

/// Legacy serial 128-bit `wymix` hasher preserved for A/B benchmarking against
/// the 4-lane AES `FastHasher`.
#[derive(Clone, Copy, Debug)]
pub struct LegacyWymixHasher {
    seed: u64,
    len: u64,
}

impl LegacyWymixHasher {
    #[inline(always)]
    pub const fn new() -> Self {
        Self { seed: WY0, len: 0 }
    }
}

impl Default for LegacyWymixHasher {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for LegacyWymixHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.len = self.len.wrapping_add(bytes.len() as u64);
        let mut seed = self.seed;
        let mut chunks = bytes.chunks_exact(16);
        for chunk in &mut chunks {
            let a = u64::from_ne_bytes(chunk[0..8].try_into().unwrap());
            let b = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
            seed = wymix(a ^ WY1, b ^ seed);
        }
        let rem = chunks.remainder();
        if rem.len() >= 8 {
            let a = u64::from_ne_bytes(rem[0..8].try_into().unwrap());
            let mut tail = [0u8; 8];
            tail[..rem.len() - 8].copy_from_slice(&rem[8..]);
            let b = u64::from_ne_bytes(tail);
            seed = wymix(a ^ WY1, b ^ seed ^ (rem.len() as u64));
        } else if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            let a = u64::from_ne_bytes(tail);
            seed = wymix(a ^ WY2, seed ^ (rem.len() as u64));
        }
        self.seed = seed;
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.len = self.len.wrapping_add(1);
        self.seed = wymix(u64::from(i) ^ WY2, self.seed ^ WY1);
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.len = self.len.wrapping_add(4);
        self.seed = wymix(u64::from(i) ^ WY2, self.seed ^ WY1);
    }

    #[inline(always)]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.len = self.len.wrapping_add(8);
        self.seed = wymix(i ^ WY1, self.seed ^ WY2);
    }

    #[inline(always)]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        wymix(self.seed ^ WY3, self.len ^ WY1)
    }
}

// ---------------------------------------------------------------------------
// AArch64 4-lane hardware AES engine (Cortex-A720 / A520 fused aese + aesmc)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
mod aarch64_aes {
    use core::arch::aarch64::{
        uint8x16_t, vcombine_u64, vcreate_u64, veorq_u8, vgetq_lane_u64, vld1q_u8,
        vreinterpretq_u8_u64, vreinterpretq_u64_u8,
    };

    use super::{AES_K0, AES_K1, AES_K2, AES_K3, Key128, WY1};

    /// Single macro-op fused AES round (`aese` immediately followed by `aesmc`
    /// on the same destination register).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `aes`.
    #[target_feature(enable = "aes")]
    #[inline]
    unsafe fn aes_round(mut state: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
        // SAFETY: `#[target_feature(enable = "aes")]` guarantees `aese`/`aesmc`
        // availability; the instructions touch only NEON vector registers.
        unsafe {
            core::arch::asm!(
                "aese {s:v}.16b, {k:v}.16b",
                "aesmc {s:v}.16b, {s:v}.16b",
                s = inout(vreg) state,
                k = in(vreg) key,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        state
    }

    /// Loads a 16-byte aligned static key into a NEON register.
    ///
    /// # Safety
    /// Caller must ensure NEON is available (always true on AArch64).
    #[inline(always)]
    unsafe fn load_key(k: &'static Key128) -> uint8x16_t {
        // SAFETY: `Key128` is 16 bytes with static lifetime and 16-byte alignment.
        unsafe { vld1q_u8(core::ptr::from_ref(k).cast::<u8>()) }
    }

    /// Loads 16 bytes from an arbitrary (possibly unaligned) pointer.
    ///
    /// # Safety
    /// `ptr` must be valid for a 16-byte read.
    #[inline(always)]
    unsafe fn load16(ptr: *const u8) -> uint8x16_t {
        // SAFETY: Caller guarantees `ptr` is valid for a 16-byte read.
        unsafe { vld1q_u8(ptr) }
    }

    #[inline(always)]
    fn pack_u64x2(lo: u64, hi: u64) -> uint8x16_t {
        // SAFETY: Baseline AArch64 NEON intrinsics with no memory access.
        unsafe { vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(lo), vcreate_u64(hi))) }
    }

    #[inline(always)]
    fn unpack_u64x2(v: uint8x16_t) -> (u64, u64) {
        // SAFETY: Baseline AArch64 NEON intrinsics with no memory access.
        unsafe {
            let u = vreinterpretq_u64_u8(v);
            (vgetq_lane_u64::<0>(u), vgetq_lane_u64::<1>(u))
        }
    }

    /// 4-lane fused AES loop + overlapping 64-byte tail for `len > 128`.
    ///
    /// # Safety
    /// CPU must support AArch64 `aes`, `ptr` valid for `len` bytes, `len > 128`.
    #[target_feature(enable = "aes")]
    #[inline]
    unsafe fn write_aes_aarch64_gt128(
        v0: uint8x16_t,
        vlen: uint8x16_t,
        ptr: *const u8,
        len: usize,
    ) -> uint8x16_t {
        // SAFETY: Caller guarantees `aes` support, `len > 128`, and valid reads.
        unsafe {
            let k1 = load_key(&AES_K1);
            let k2 = load_key(&AES_K2);
            let k3 = load_key(&AES_K3);

            let mut l0 = v0;
            let mut l1 = veorq_u8(v0, k1);
            let mut l2 = veorq_u8(v0, k2);
            let mut l3 = veorq_u8(v0, k3);

            let cur = ptr;
            let end64 = ptr.add(len & !63);
            // SAFETY: `len > 128` guarantees `end64 - cur >= 128` (a positive
            // multiple of 64 within the readable slice). Each iteration loads
            // 64 bytes with two `ldp q` instructions and executes four
            // back-to-back fused `aese` + `aesmc` pairs across `l0..l3`.
            core::arch::asm!(
                "2:",
                "ldp {t0:q}, {t1:q}, [{ptr}]",
                "ldp {t2:q}, {t3:q}, [{ptr}, #32]",
                "add {ptr}, {ptr}, #64",
                "aese {l0:v}.16b, {t0:v}.16b",
                "aesmc {l0:v}.16b, {l0:v}.16b",
                "aese {l1:v}.16b, {t1:v}.16b",
                "aesmc {l1:v}.16b, {l1:v}.16b",
                "aese {l2:v}.16b, {t2:v}.16b",
                "aesmc {l2:v}.16b, {l2:v}.16b",
                "aese {l3:v}.16b, {t3:v}.16b",
                "aesmc {l3:v}.16b, {l3:v}.16b",
                "cmp {ptr}, {end64}",
                "b.lo 2b",
                ptr = inout(reg) cur => _,
                end64 = in(reg) end64,
                l0 = inout(vreg) l0,
                l1 = inout(vreg) l1,
                l2 = inout(vreg) l2,
                l3 = inout(vreg) l3,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                t3 = out(vreg) _,
                options(readonly, nostack),
            );

            if (len & 63) != 0 {
                let tail = ptr.add(len - 64);
                l0 = aes_round(l0, load16(tail));
                l1 = aes_round(l1, load16(tail.add(16)));
                l2 = aes_round(l2, load16(tail.add(32)));
                l3 = aes_round(l3, load16(tail.add(48)));
            }

            let p0 = aes_round(l0, k1);
            let p1 = aes_round(veorq_u8(p0, l1), k2);
            let p2 = aes_round(veorq_u8(p1, l2), veorq_u8(k3, vlen));
            veorq_u8(p2, l3)
        }
    }

    /// Branchless 2-step 4-lane overlapping fused AES for `65..=128` bytes
    /// (TexQuad 88B, ClipRecord 96/112B, Glass tail 124B).
    ///
    /// # Safety
    /// CPU must support AArch64 `aes`, `ptr` valid for `len` bytes, `65 <= len <= 128`.
    #[target_feature(enable = "aes")]
    #[inline]
    unsafe fn write_aes_aarch64_65_128(
        v0: uint8x16_t,
        vlen: uint8x16_t,
        ptr: *const u8,
        len: usize,
    ) -> uint8x16_t {
        // SAFETY: Caller guarantees `aes` support, `65 <= len <= 128`, and valid reads.
        unsafe {
            let k1 = load_key(&AES_K1);
            let k2 = load_key(&AES_K2);
            let k3 = load_key(&AES_K3);
            let tail = ptr.add(len - 64);
            let l0 = aes_round(v0, load16(ptr));
            let l1 = aes_round(veorq_u8(v0, k1), load16(ptr.add(16)));
            let l2 = aes_round(veorq_u8(v0, k2), load16(ptr.add(32)));
            let l3 = aes_round(veorq_u8(v0, k3), load16(ptr.add(48)));
            let l0 = aes_round(l0, load16(tail));
            let l1 = aes_round(l1, load16(tail.add(16)));
            let l2 = aes_round(l2, load16(tail.add(32)));
            let l3 = aes_round(l3, veorq_u8(load16(tail.add(48)), vlen));
            let p0 = aes_round(l0, k1);
            let p1 = aes_round(veorq_u8(p0, l1), k2);
            let p2 = aes_round(veorq_u8(p1, l2), k3);
            veorq_u8(p2, l3)
        }
    }

    /// Single-round parallel fused AES for `32..=64` bytes.
    ///
    /// # Safety
    /// CPU must support AArch64 `aes`, `ptr` valid for `len` bytes, `32 <= len <= 64`.
    #[target_feature(enable = "aes")]
    #[inline]
    unsafe fn write_aes_aarch64_32_64(
        v0: uint8x16_t,
        vlen: uint8x16_t,
        ptr: *const u8,
        len: usize,
    ) -> uint8x16_t {
        // SAFETY: Caller guarantees `aes` support, `32 <= len <= 64`, and valid reads.
        unsafe {
            let k1 = load_key(&AES_K1);
            if len > 48 {
                let k0 = load_key(&AES_K0);
                let k2 = load_key(&AES_K2);
                let k3 = load_key(&AES_K3);
                let l0 = aes_round(veorq_u8(v0, k0), load16(ptr));
                let l1 = aes_round(veorq_u8(v0, k1), load16(ptr.add(16)));
                let l2 = aes_round(veorq_u8(v0, k2), load16(ptr.add(32)));
                let l3 = aes_round(veorq_u8(v0, k3), veorq_u8(load16(ptr.add(len - 16)), vlen));
                let p0 = aes_round(l0, k1);
                let p1 = aes_round(veorq_u8(p0, l1), k2);
                let p2 = aes_round(veorq_u8(p1, l2), k3);
                veorq_u8(p2, l3)
            } else if len > 32 {
                let k2 = load_key(&AES_K2);
                let l0 = aes_round(v0, load16(ptr));
                let l1 = aes_round(veorq_u8(v0, k1), load16(ptr.add(16)));
                let l2 = aes_round(veorq_u8(v0, k2), veorq_u8(load16(ptr.add(len - 16)), vlen));
                let p0 = aes_round(l0, k1);
                let p1 = aes_round(veorq_u8(p0, l1), k2);
                veorq_u8(p1, l2)
            } else {
                let l0 = aes_round(v0, load16(ptr));
                let l1 = aes_round(veorq_u8(v0, k1), veorq_u8(load16(ptr.add(16)), vlen));
                veorq_u8(aes_round(l0, k1), l1)
            }
        }
    }

    /// Compresses `len >= 32` bytes starting at `ptr` into `(s0, s1)` using
    /// 4-lane fused AArch64 AES (`aese` + `aesmc`).
    ///
    /// # Safety
    /// - CPU must support AArch64 `aes`.
    /// - `ptr` must be valid for reads of `len` bytes.
    /// - `len >= 32`.
    #[target_feature(enable = "aes")]
    #[inline]
    pub(super) unsafe fn write_aes_aarch64(
        s0: u64,
        s1: u64,
        ptr: *const u8,
        len: usize,
    ) -> (u64, u64) {
        // SAFETY: All NEON/AES operations are valid under `#[target_feature(enable = "aes")]`,
        // and all pointer arithmetic stays strictly within `ptr..ptr.add(len)` for `len >= 32`.
        unsafe {
            let v0 = pack_u64x2(s0, s1);
            let vlen = pack_u64x2(len as u64, WY1);
            let out = if len > 128 {
                write_aes_aarch64_gt128(v0, vlen, ptr, len)
            } else if len > 64 {
                write_aes_aarch64_65_128(v0, vlen, ptr, len)
            } else {
                write_aes_aarch64_32_64(v0, vlen, ptr, len)
            };
            unpack_u64x2(out)
        }
    }
}

#[cfg(target_arch = "aarch64")]
use aarch64_aes::write_aes_aarch64;

// ---------------------------------------------------------------------------
// x86-64 4-lane hardware AES engine (AES-NI + SSE4.1)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
mod x86_64_aes {
    use core::arch::x86_64::{
        __m128i, _mm_aesenc_si128, _mm_cvtsi64_si128, _mm_cvtsi128_si64, _mm_extract_epi64,
        _mm_load_si128, _mm_loadu_si128, _mm_set_epi64x, _mm_xor_si128,
    };

    use super::{AES_K0, AES_K1, AES_K2, AES_K3, Key128};

    /// Loads a 16-byte aligned static key into an XMM register.
    ///
    /// # Safety
    /// Caller must ensure SSE2 is enabled (always true on x86-64).
    #[target_feature(enable = "sse2")]
    #[inline]
    unsafe fn load_key(k: &'static Key128) -> __m128i {
        // SAFETY: `Key128` is `#[repr(C, align(16))]` and 16 bytes wide.
        unsafe { _mm_load_si128(core::ptr::from_ref(k).cast::<__m128i>()) }
    }

    /// Loads 16 bytes from an arbitrary (possibly unaligned) pointer.
    ///
    /// # Safety
    /// `ptr` must be valid for a 16-byte read, and SSE2 must be enabled.
    #[target_feature(enable = "sse2")]
    #[inline]
    unsafe fn load16(ptr: *const u8) -> __m128i {
        // SAFETY: Caller guarantees `ptr` is valid for a 16-byte unaligned read.
        unsafe { _mm_loadu_si128(ptr.cast::<__m128i>()) }
    }

    /// 4-lane AES-NI loop + overlapping 64-byte tail for `len > 128`.
    ///
    /// # Safety
    /// CPU must support `aes` + `sse4.1`, `ptr` valid for `len` bytes, `len > 128`.
    #[target_feature(enable = "aes,sse4.1")]
    #[inline]
    unsafe fn write_aes_x86_64_gt128(
        v0: __m128i,
        vlen: __m128i,
        ptr: *const u8,
        len: usize,
    ) -> __m128i {
        // SAFETY: Caller guarantees `aes` + `sse4.1`, `len > 128`, and valid reads.
        unsafe {
            let k0 = load_key(&AES_K0);
            let k1 = load_key(&AES_K1);
            let k2 = load_key(&AES_K2);
            let k3 = load_key(&AES_K3);

            let mut l0 = _mm_xor_si128(load16(ptr), v0);
            let mut l1 = _mm_xor_si128(load16(ptr.add(16)), _mm_xor_si128(v0, k1));
            let mut l2 = _mm_xor_si128(load16(ptr.add(32)), _mm_xor_si128(v0, k2));
            let mut l3 = _mm_xor_si128(load16(ptr.add(48)), _mm_xor_si128(v0, k3));

            let cur = ptr.add(64);
            let end64 = ptr.add(len & !63);
            // SAFETY: `len > 128` guarantees `end64 >= ptr + 128 > cur`, and
            // `end64 - cur` is a positive multiple of 64 within the readable
            // input slice. Unaligned loads feed register-to-register `aesenc`
            // across 4 independent lanes.
            #[cfg(target_feature = "avx")]
            core::arch::asm!(
                "2:",
                "vmovdqu {t0}, [{ptr}]",
                "vmovdqu {t1}, [{ptr} + 16]",
                "vmovdqu {t2}, [{ptr} + 32]",
                "vmovdqu {t3}, [{ptr} + 48]",
                "add {ptr}, 64",
                "vaesenc {l0}, {l0}, {t0}",
                "vaesenc {l1}, {l1}, {t1}",
                "vaesenc {l2}, {l2}, {t2}",
                "vaesenc {l3}, {l3}, {t3}",
                "cmp {ptr}, {end64}",
                "jb 2b",
                ptr = inout(reg) cur => _,
                end64 = in(reg) end64,
                l0 = inout(xmm_reg) l0,
                l1 = inout(xmm_reg) l1,
                l2 = inout(xmm_reg) l2,
                l3 = inout(xmm_reg) l3,
                t0 = out(xmm_reg) _,
                t1 = out(xmm_reg) _,
                t2 = out(xmm_reg) _,
                t3 = out(xmm_reg) _,
                options(readonly, nostack),
            );
            #[cfg(not(target_feature = "avx"))]
            core::arch::asm!(
                "2:",
                "movdqu {t0}, [{ptr}]",
                "movdqu {t1}, [{ptr} + 16]",
                "movdqu {t2}, [{ptr} + 32]",
                "movdqu {t3}, [{ptr} + 48]",
                "add {ptr}, 64",
                "aesenc {l0}, {t0}",
                "aesenc {l1}, {t1}",
                "aesenc {l2}, {t2}",
                "aesenc {l3}, {t3}",
                "cmp {ptr}, {end64}",
                "jb 2b",
                ptr = inout(reg) cur => _,
                end64 = in(reg) end64,
                l0 = inout(xmm_reg) l0,
                l1 = inout(xmm_reg) l1,
                l2 = inout(xmm_reg) l2,
                l3 = inout(xmm_reg) l3,
                t0 = out(xmm_reg) _,
                t1 = out(xmm_reg) _,
                t2 = out(xmm_reg) _,
                t3 = out(xmm_reg) _,
                options(readonly, nostack),
            );

            if (len & 63) != 0 {
                let tail = ptr.add(len - 64);
                l0 = _mm_aesenc_si128(l0, load16(tail));
                l1 = _mm_aesenc_si128(l1, load16(tail.add(16)));
                l2 = _mm_aesenc_si128(l2, load16(tail.add(32)));
                l3 = _mm_aesenc_si128(l3, load16(tail.add(48)));
            }

            l0 = _mm_aesenc_si128(l0, k1);
            l1 = _mm_aesenc_si128(l1, k2);
            l2 = _mm_aesenc_si128(l2, k3);
            l3 = _mm_aesenc_si128(_mm_xor_si128(l3, vlen), k0);
            _mm_xor_si128(_mm_xor_si128(l0, l1), _mm_xor_si128(l2, l3))
        }
    }

    /// Branchless 2-round 4-lane overlapping AES-NI for `65..=128` bytes
    /// (TexQuad 88B, ClipRecord 96/112B, Glass tail 124B).
    ///
    /// # Safety
    /// CPU must support `aes` + `sse4.1`, `ptr` valid for `len` bytes, `65 <= len <= 128`.
    #[target_feature(enable = "aes,sse4.1")]
    #[inline]
    unsafe fn write_aes_x86_64_65_128(
        v0: __m128i,
        vlen: __m128i,
        ptr: *const u8,
        len: usize,
    ) -> __m128i {
        // SAFETY: Caller guarantees `aes` + `sse4.1`, `65 <= len <= 128`, and valid reads.
        unsafe {
            let k0 = load_key(&AES_K0);
            let k1 = load_key(&AES_K1);
            let k2 = load_key(&AES_K2);
            let k3 = load_key(&AES_K3);
            let tail = ptr.add(len - 64);
            let mut l0 = _mm_aesenc_si128(_mm_xor_si128(load16(ptr), v0), load16(tail));
            let mut l1 = _mm_aesenc_si128(
                _mm_xor_si128(load16(ptr.add(16)), _mm_xor_si128(v0, k1)),
                load16(tail.add(16)),
            );
            let mut l2 = _mm_aesenc_si128(
                _mm_xor_si128(load16(ptr.add(32)), _mm_xor_si128(v0, k2)),
                load16(tail.add(32)),
            );
            let mut l3 = _mm_aesenc_si128(
                _mm_xor_si128(load16(ptr.add(48)), _mm_xor_si128(v0, k3)),
                load16(tail.add(48)),
            );
            l0 = _mm_aesenc_si128(l0, k1);
            l1 = _mm_aesenc_si128(l1, k2);
            l2 = _mm_aesenc_si128(l2, k3);
            l3 = _mm_aesenc_si128(_mm_xor_si128(l3, vlen), k0);
            _mm_xor_si128(_mm_xor_si128(l0, l1), _mm_xor_si128(l2, l3))
        }
    }

    /// Single-round parallel AES-NI for `32..=64` bytes.
    ///
    /// # Safety
    /// CPU must support `aes` + `sse4.1`, `ptr` valid for `len` bytes, `32 <= len <= 64`.
    #[target_feature(enable = "aes,sse4.1")]
    #[inline]
    unsafe fn write_aes_x86_64_32_64(
        v0: __m128i,
        vlen: __m128i,
        ptr: *const u8,
        len: usize,
    ) -> __m128i {
        // SAFETY: Caller guarantees `aes` + `sse4.1`, `32 <= len <= 64`, and valid reads.
        unsafe {
            let k0 = load_key(&AES_K0);
            let k1 = load_key(&AES_K1);
            if len > 48 {
                let k2 = load_key(&AES_K2);
                let k3 = load_key(&AES_K3);
                let l0 = _mm_aesenc_si128(_mm_xor_si128(load16(ptr), v0), k0);
                let l1 = _mm_aesenc_si128(
                    _mm_xor_si128(load16(ptr.add(16)), _mm_xor_si128(v0, k1)),
                    k1,
                );
                let l2 = _mm_aesenc_si128(
                    _mm_xor_si128(load16(ptr.add(32)), _mm_xor_si128(v0, k2)),
                    k2,
                );
                let l3 = _mm_aesenc_si128(
                    _mm_xor_si128(
                        load16(ptr.add(len - 16)),
                        _mm_xor_si128(_mm_xor_si128(v0, k3), vlen),
                    ),
                    k3,
                );
                _mm_xor_si128(_mm_xor_si128(l0, l1), _mm_xor_si128(l2, l3))
            } else if len > 32 {
                let k2 = load_key(&AES_K2);
                let l0 = _mm_aesenc_si128(_mm_xor_si128(load16(ptr), v0), k0);
                let l1 = _mm_aesenc_si128(
                    _mm_xor_si128(load16(ptr.add(16)), _mm_xor_si128(v0, k1)),
                    k1,
                );
                let l2 = _mm_aesenc_si128(
                    _mm_xor_si128(
                        load16(ptr.add(len - 16)),
                        _mm_xor_si128(_mm_xor_si128(v0, k2), vlen),
                    ),
                    k2,
                );
                _mm_xor_si128(_mm_xor_si128(l0, l1), l2)
            } else {
                let l0 = _mm_aesenc_si128(_mm_xor_si128(load16(ptr), v0), k0);
                let l1 = _mm_aesenc_si128(
                    _mm_xor_si128(load16(ptr.add(16)), _mm_xor_si128(v0, vlen)),
                    k1,
                );
                _mm_xor_si128(l0, l1)
            }
        }
    }

    /// Compresses `len >= 32` bytes starting at `ptr` into `(s0, s1)` using
    /// 4-lane x86-64 AES-NI (`aesenc`).
    ///
    /// # Safety
    /// - CPU must support x86-64 `aes` and `sse4.1`.
    /// - `ptr` must be valid for reads of `len` bytes.
    /// - `len >= 32`.
    #[target_feature(enable = "aes,sse4.1")]
    #[inline]
    pub(super) unsafe fn write_aes_x86_64(
        s0: u64,
        s1: u64,
        ptr: *const u8,
        len: usize,
    ) -> (u64, u64) {
        // SAFETY: `#[target_feature(enable = "aes,sse4.1")]` guarantees AES-NI
        // and SSE4.1 instructions are legal, and all loads stay strictly within
        // `ptr..ptr.add(len)` for `len >= 32`.
        unsafe {
            let v0 = _mm_set_epi64x(s1 as i64, s0 as i64);
            let vlen = _mm_cvtsi64_si128(len as i64);
            let out = if len > 128 {
                write_aes_x86_64_gt128(v0, vlen, ptr, len)
            } else if len > 64 {
                write_aes_x86_64_65_128(v0, vlen, ptr, len)
            } else {
                write_aes_x86_64_32_64(v0, vlen, ptr, len)
            };
            (
                _mm_cvtsi128_si64(out) as u64,
                _mm_extract_epi64::<1>(out) as u64,
            )
        }
    }
}

#[cfg(target_arch = "x86_64")]
use x86_64_aes::write_aes_x86_64;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn hash_bytes(bytes: &[u8]) -> u64 {
        let mut h = FastHasher::new();
        h.write(bytes);
        h.finish()
    }

    fn hash_bytes_fallback(bytes: &[u8]) -> u64 {
        let mut h = FastHasher::new();
        h.write_fallback(bytes);
        h.finish()
    }

    fn check_avalanche_for_len(len: usize, use_fallback: bool) {
        let mut seed = 0x1234_5678_9abc_def0u64 ^ (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next_u64 = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        let samples = 256usize;
        let mut buf = vec![0u8; len];
        let mut total_flips = 0u64;
        let mut total_trials = 0u64;
        let mut per_out_bit = [0u64; 64];

        for s in 0..samples {
            for chunk in buf.chunks_mut(8) {
                let v = next_u64().to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
            let base = if use_fallback {
                hash_bytes_fallback(&buf)
            } else {
                hash_bytes(&buf)
            };

            for k in 0..8usize {
                let bit_idx = (s * 13 + k * ((len * 8).max(1) / 8).max(1)) % (len * 8);
                buf[bit_idx / 8] ^= 1u8 << (bit_idx % 8);
                let flipped = if use_fallback {
                    hash_bytes_fallback(&buf)
                } else {
                    hash_bytes(&buf)
                };
                buf[bit_idx / 8] ^= 1u8 << (bit_idx % 8);

                let diff = base ^ flipped;
                assert_ne!(
                    diff, 0,
                    "1-bit flip at bit {bit_idx} of len {len} produced collision (fallback={use_fallback})"
                );
                total_flips += u64::from(diff.count_ones());
                total_trials += 1;
                for (bit, slot) in per_out_bit.iter_mut().enumerate() {
                    *slot += (diff >> bit) & 1;
                }
            }
        }

        let mean_bits = total_flips as f64 / total_trials as f64;
        assert!(
            (mean_bits - 32.0).abs() < 0.75,
            "avalanche mean {mean_bits:.3} out of [31.25, 32.75] for len={len} (fallback={use_fallback})"
        );
        for (bit, &count) in per_out_bit.iter().enumerate() {
            let frac = count as f64 / total_trials as f64;
            assert!(
                (frac - 0.5).abs() < 0.06,
                "output bit {bit} flip rate {frac:.3} biased for len={len} (fallback={use_fallback})"
            );
        }
    }

    #[test]
    fn avalanche_across_all_size_classes() {
        let lengths = [
            1, 2, 3, 4, 7, 8, 12, 15, 16, 20, 31, 32, 36, 48, 55, 63, 64, 65, 80, 88, 96, 112,
            124, 128, 129, 144, 160, 256, 272, 288, 320, 448, 1024,
        ];
        for len in lengths {
            check_avalanche_for_len(len, false);
            check_avalanche_for_len(len, true);
        }
    }

    #[test]
    fn scalar_avalanche_every_input_bit() {
        for bit in 0..64u32 {
            let mut flips = 0u64;
            let trials = 128u64;
            for base in 0..trials {
                let v = base.wrapping_mul(0x9e37_79b9_7f4a_7c15);
                let mut h0 = FastHasher::new();
                h0.write_u64(v);
                let mut h1 = FastHasher::new();
                h1.write_u64(v ^ (1u64 << bit));
                let diff = h0.finish() ^ h1.finish();
                assert_ne!(diff, 0);
                flips += u64::from(diff.count_ones());
            }
            let mean = flips as f64 / trials as f64;
            assert!(
                (mean - 32.0).abs() < 2.0,
                "write_u64 bit {bit} mean flips {mean:.2}"
            );
        }
        for bit in 0..32u32 {
            let mut h0 = FastHasher::new();
            h0.write_u32(0x1234_5678);
            let mut h1 = FastHasher::new();
            h1.write_u32(0x1234_5678 ^ (1u32 << bit));
            assert_ne!(h0.finish(), h1.finish());
        }
        for bit in 0..8u32 {
            let mut h0 = FastHasher::new();
            h0.write_u8(0x5a);
            let mut h1 = FastHasher::new();
            h1.write_u8(0x5a ^ (1u8 << bit));
            assert_ne!(h0.finish(), h1.finish());
        }
    }

    #[test]
    fn length_and_zero_padding_sensitivity() {
        let mut seen_aes = HashSet::new();
        let mut seen_fb = HashSet::new();
        for len in 0..=300usize {
            let zeros = vec![0u8; len];
            assert!(
                seen_aes.insert(hash_bytes(&zeros)),
                "zero-buffer collision at len={len} (AES)"
            );
            assert!(
                seen_fb.insert(hash_bytes_fallback(&zeros)),
                "zero-buffer collision at len={len} (fallback)"
            );
        }

        for len in [
            1, 3, 4, 7, 8, 15, 16, 17, 31, 32, 48, 63, 64, 65, 88, 96, 112, 128, 129, 288,
        ] {
            let mut a = vec![0xabu8; len];
            let mut b = a.clone();
            a.push(0);
            b.push(1);
            assert_ne!(hash_bytes(&a), hash_bytes(&b));
            assert_ne!(hash_bytes(&a[..len]), hash_bytes(&a));
            assert_ne!(hash_bytes_fallback(&a), hash_bytes_fallback(&b));
            assert_ne!(hash_bytes_fallback(&a[..len]), hash_bytes_fallback(&a));
        }
    }

    #[test]
    fn order_and_domain_sensitivity() {
        let mut ab = FastHasher::new();
        ab.write_u64(0x1111_2222_3333_4444);
        ab.write_u64(0x5555_6666_7777_8888);
        let mut ba = FastHasher::new();
        ba.write_u64(0x5555_6666_7777_8888);
        ba.write_u64(0x1111_2222_3333_4444);
        assert_ne!(ab.finish(), ba.finish());

        let mut blk_a = [0u8; 64];
        blk_a[0] = 1;
        blk_a[16] = 2;
        blk_a[32] = 3;
        blk_a[48] = 4;
        let mut blk_b = [0u8; 64];
        blk_b[0] = 2;
        blk_b[16] = 1;
        blk_b[32] = 3;
        blk_b[48] = 4;
        assert_ne!(hash_bytes(&blk_a), hash_bytes(&blk_b));
        assert_ne!(hash_bytes_fallback(&blk_a), hash_bytes_fallback(&blk_b));

        // 32-byte and 96-byte block swap order sensitivity.
        let mut b32_a = [0u8; 32];
        b32_a[0] = 1;
        b32_a[16] = 2;
        let mut b32_b = [0u8; 32];
        b32_b[0] = 2;
        b32_b[16] = 1;
        assert_ne!(hash_bytes(&b32_a), hash_bytes(&b32_b));
        assert_ne!(hash_bytes_fallback(&b32_a), hash_bytes_fallback(&b32_b));

        let mut b96_a = [0u8; 96];
        b96_a[0] = 1;
        b96_a[64] = 2;
        let mut b96_b = [0u8; 96];
        b96_b[0] = 2;
        b96_b[64] = 1;
        assert_ne!(hash_bytes(&b96_a), hash_bytes(&b96_b));
        assert_ne!(hash_bytes_fallback(&b96_a), hash_bytes_fallback(&b96_b));

        let mut w1 = FastHasher::new();
        w1.write(&[1u8; 32]);
        w1.write(&[2u8; 64]);
        let mut w2 = FastHasher::new();
        w2.write(&[2u8; 64]);
        w2.write(&[1u8; 32]);
        assert_ne!(w1.finish(), w2.finish());

        let mut h_u8 = FastHasher::new();
        h_u8.write_u8(0);
        let mut h_u16 = FastHasher::new();
        h_u16.write_u16(0);
        let mut h_u32 = FastHasher::new();
        h_u32.write_u32(0);
        let mut h_u64 = FastHasher::new();
        h_u64.write_u64(0);
        let mut h_slice = FastHasher::new();
        h_slice.write(&[0u8]);
        let mut h_4xu8 = FastHasher::new();
        for _ in 0..4 {
            h_4xu8.write_u8(0);
        }
        let digests = [
            h_u8.finish(),
            h_u16.finish(),
            h_u32.finish(),
            h_u64.finish(),
            h_slice.finish(),
            h_4xu8.finish(),
        ];
        let unique: HashSet<u64> = digests.into_iter().collect();
        assert_eq!(unique.len(), digests.len());
    }

    #[test]
    fn unaligned_slice_offsets_produce_identical_hashes() {
        for len in [
            1, 7, 15, 16, 20, 31, 32, 48, 63, 64, 65, 88, 96, 112, 124, 128, 129, 160, 288, 448,
        ] {
            let payload: Vec<u8> = (0..len).map(|i| ((i * 37 + 13) & 0xff) as u8).collect();
            let expected = hash_bytes(&payload);
            let expected_fb = hash_bytes_fallback(&payload);
            let mut backing = vec![0xeeu8; len + 32];
            for align in 0..16 {
                backing[align..align + len].copy_from_slice(&payload);
                assert_eq!(
                    hash_bytes(&backing[align..align + len]),
                    expected,
                    "alignment mismatch at align={align}, len={len} (AES)"
                );
                assert_eq!(
                    hash_bytes_fallback(&backing[align..align + len]),
                    expected_fb,
                    "alignment mismatch at align={align}, len={len} (fallback)"
                );
            }
        }
    }

    #[test]
    fn every_byte_position_affects_digest() {
        for len in [
            1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 48, 49, 63, 64, 65, 88, 112, 127, 128,
            129, 288,
        ] {
            let mut buf = vec![0x42u8; len];
            let base = hash_bytes(&buf);
            let base_fb = hash_bytes_fallback(&buf);
            for i in 0..len {
                buf[i] ^= 0x01;
                assert_ne!(hash_bytes(&buf), base, "byte {i} ignored in len={len} (AES)");
                assert_ne!(
                    hash_bytes_fallback(&buf),
                    base_fb,
                    "byte {i} ignored in len={len} (fallback)"
                );
                buf[i] ^= 0x01;
            }
        }
    }
}
