//! Hardware-accelerated CRC32C hasher (`Crc32Hasher`) and `FastHashMap` /
//! `FastHashSet` for internal, non-adversarial compositor hash tables.
//!
//! - On AArch64 (`std::arch::is_aarch64_feature_detected!("crc")`): executes
//!   dual-lane inline assembly using `crc32cx` (64-bit), `crc32cw` (32-bit),
//!   `crc32ch` (16-bit), and `crc32cb` (8-bit).
//! - On x86-64 (`std::arch::is_x86_feature_detected!("sse4.2")`): executes
//!   dual-lane inline assembly using `crc32` (`crc32q` / `crc32l` / `crc32w` /
//!   `crc32b`).
//! - On CPUs without hardware CRC32C support (or other architectures): falls
//!   back cleanly to an `FxHash`-style multiply-rotate mixer (`0x517cc1b727220a95`)
//!   with zero risk of `SIGILL`.
//! - Maintaining two independent 32-bit CRC32C lanes (`lo`, `hi`) packed in a
//!   `u64` preserves a full 64 bits of hash state, and `finish()` applies a
//!   bijective 64-bit multiply-xorshift so both the top 7 bits (`h2` SwissTable
//!   SIMD control tag) and low bucket-index bits receive full avalanche.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU8, Ordering};

const SEED_LO: u32 = 0x9e37_79b9;
const SEED_HI: u32 = 0x85eb_ca6b;
const INITIAL_STATE: u64 = ((SEED_HI as u64) << 32) | (SEED_LO as u64);
const FINAL_MUL: u64 = 0x9e37_79b9_7f4a_7c15;
const FX_K: u64 = 0x517c_c1b7_2722_0a95;

/// Hash map using [`Crc32BuildHasher`] for internal non-adversarial keys
/// (integer IDs, Vulkan handles, internal descriptors).
pub type FastHashMap<K, V> = HashMap<K, V, Crc32BuildHasher>;

/// Hash set using [`Crc32BuildHasher`] for internal non-adversarial keys.
pub type FastHashSet<T> = HashSet<T, Crc32BuildHasher>;

/// Creates an empty [`FastHashMap`].
#[inline(always)]
pub fn new_map<K, V>() -> FastHashMap<K, V> {
    FastHashMap::with_hasher(Crc32BuildHasher)
}

/// Creates an empty [`FastHashMap`] with at least `capacity` slots.
#[inline(always)]
pub fn map_with_capacity<K, V>(capacity: usize) -> FastHashMap<K, V> {
    FastHashMap::with_capacity_and_hasher(capacity, Crc32BuildHasher)
}

/// Creates an empty [`FastHashSet`].
#[inline(always)]
pub fn new_set<T>() -> FastHashSet<T> {
    FastHashSet::with_hasher(Crc32BuildHasher)
}

/// Creates an empty [`FastHashSet`] with at least `capacity` slots.
#[inline(always)]
pub fn set_with_capacity<T>(capacity: usize) -> FastHashSet<T> {
    FastHashSet::with_capacity_and_hasher(capacity, Crc32BuildHasher)
}

/// Cached runtime CPU feature probe: 0 = uninitialized, 1 = disabled, 2 = enabled.
#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "crc"),
    all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
static HW_CRC32_CACHE: AtomicU8 = AtomicU8::new(0);

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "crc"),
    all(target_arch = "x86_64", target_feature = "sse4.2"),
)))]
#[cold]
#[inline(never)]
fn detect_hw_crc32_slow() -> bool {
    let supported = {
        #[cfg(target_arch = "aarch64")]
        {
            std::arch::is_aarch64_feature_detected!("crc")
        }
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("sse4.2")
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            false
        }
    };
    HW_CRC32_CACHE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
    supported
}

/// Returns `true` when hardware CRC32C instructions are active on this CPU.
#[inline(always)]
pub fn hw_crc32_enabled() -> bool {
    #[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
    {
        true
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
    {
        true
    }
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "crc"),
        all(target_arch = "x86_64", target_feature = "sse4.2"),
    )))]
    {
        match HW_CRC32_CACHE.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => detect_hw_crc32_slow(),
        }
    }
}

#[inline(always)]
fn fx_mix(state: u64, word: u64) -> u64 {
    (state.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

#[inline(always)]
fn finalize_state(state: u64) -> u64 {
    let mixed = state.wrapping_mul(FINAL_MUL);
    mixed ^ (mixed >> 32)
}

#[inline]
fn update_bytes_fallback(mut state: u64, mut bytes: &[u8]) -> u64 {
    while bytes.len() >= 8 {
        let word = u64::from_ne_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        state = fx_mix(state, word);
        bytes = &bytes[8..];
    }
    if bytes.len() >= 4 {
        let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        state = fx_mix(state, u64::from(word));
        bytes = &bytes[4..];
    }
    if bytes.len() >= 2 {
        let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
        state = fx_mix(state, u64::from(word));
        bytes = &bytes[2..];
    }
    if let Some(&b) = bytes.first() {
        state = fx_mix(state, u64::from(b));
    }
    state
}

/// Fast 32-bit hash of a `(u64, u32)` composite key (e.g. Vulkan
/// `(ImageView, ImageLayout)` in `BindlessTable`).
///
/// Uses a single `crc32cx` + `crc32cw` pair on AArch64 (`crc32q` + `crc32l` on
/// x86-64 SSE4.2) and falls back to `FxHash` mixing on older CPUs.
#[inline(always)]
pub fn crc32c_u64_u32(a: u64, b: u32) -> u32 {
    if hw_crc32_enabled() {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
            return unsafe { aarch64_crc32::hash_u64_u32(a, b) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
            return unsafe { x86_64_crc32::hash_u64_u32(a, b) };
        }
    }
    crc32c_u64_u32_fallback(a, b)
}

#[inline(always)]
fn crc32c_u64_u32_fallback(a: u64, b: u32) -> u32 {
    let h = fx_mix(fx_mix(INITIAL_STATE, a), u64::from(b));
    finalize_state(h) as u32
}

/// `BuildHasher` producing [`Crc32Hasher`] instances.
#[derive(Clone, Copy, Debug, Default)]
pub struct Crc32BuildHasher;

impl BuildHasher for Crc32BuildHasher {
    type Hasher = Crc32Hasher;

    #[inline(always)]
    fn build_hasher(&self) -> Self::Hasher {
        Crc32Hasher::new()
    }
}

/// Hardware-accelerated dual-lane CRC32C `Hasher` with software `FxHash`
/// fallback.
#[derive(Clone, Copy, Debug)]
pub struct Crc32Hasher {
    state: u64,
}

impl Crc32Hasher {
    /// Creates a new `Crc32Hasher` initialized with fixed non-zero dual-lane
    /// seeds.
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            state: INITIAL_STATE,
        }
    }

    /// Returns `true` when hardware CRC32C instructions are active on this CPU.
    #[inline(always)]
    pub fn hw_crc32_active() -> bool {
        hw_crc32_enabled()
    }
}

impl Default for Crc32Hasher {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for Crc32Hasher {
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`,
                // and `bytes.as_ptr()` is valid for reads of `bytes.len()` bytes.
                self.state =
                    unsafe { aarch64_crc32::update_bytes(self.state, bytes.as_ptr(), bytes.len()) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`,
                // and `bytes.as_ptr()` is valid for reads of `bytes.len()` bytes.
                self.state =
                    unsafe { x86_64_crc32::update_bytes(self.state, bytes.as_ptr(), bytes.len()) };
                return;
            }
        }
        self.state = update_bytes_fallback(self.state, bytes);
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
                self.state = unsafe { aarch64_crc32::update_u8(self.state, i) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
                self.state = unsafe { x86_64_crc32::update_u8(self.state, i) };
                return;
            }
        }
        self.state = fx_mix(self.state, u64::from(i));
    }

    #[inline(always)]
    fn write_i8(&mut self, i: i8) {
        self.write_u8(i as u8);
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
                self.state = unsafe { aarch64_crc32::update_u16(self.state, i) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
                self.state = unsafe { x86_64_crc32::update_u16(self.state, i) };
                return;
            }
        }
        self.state = fx_mix(self.state, u64::from(i));
    }

    #[inline(always)]
    fn write_i16(&mut self, i: i16) {
        self.write_u16(i as u16);
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
                self.state = unsafe { aarch64_crc32::update_u32(self.state, i) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
                self.state = unsafe { x86_64_crc32::update_u32(self.state, i) };
                return;
            }
        }
        self.state = fx_mix(self.state, u64::from(i));
    }

    #[inline(always)]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
                self.state = unsafe { aarch64_crc32::update_u64(self.state, i) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
                self.state = unsafe { x86_64_crc32::update_u64(self.state, i) };
                return;
            }
        }
        self.state = fx_mix(self.state, i);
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
    fn write_isize(&mut self, i: isize) {
        self.write_u64(i as u64);
    }

    #[inline(always)]
    fn write_u128(&mut self, i: u128) {
        if hw_crc32_enabled() {
            #[cfg(target_arch = "aarch64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_aarch64_feature_detected!("crc")`.
                self.state = unsafe { aarch64_crc32::update_u128(self.state, i) };
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `hw_crc32_enabled()` verified `is_x86_feature_detected!("sse4.2")`.
                self.state = unsafe { x86_64_crc32::update_u128(self.state, i) };
                return;
            }
        }
        self.state = fx_mix(fx_mix(self.state, i as u64), (i >> 64) as u64);
    }

    #[inline(always)]
    fn write_i128(&mut self, i: i128) {
        self.write_u128(i as u128);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        finalize_state(self.state)
    }
}

// ---------------------------------------------------------------------------
// AArch64 hardware CRC32C inline assembly (`crc32cx`/`crc32cw`/`crc32ch`/`crc32cb`)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
mod aarch64_crc32 {
    use super::SEED_LO;

    /// Executes a single `crc32cx` instruction (64-bit input).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn crc32cx(mut crc: u32, val: u64) -> u32 {
        // SAFETY: `#[target_feature(enable = "crc")]` guarantees `crc32cx`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32cx {crc:w}, {crc:w}, {val:x}",
                crc = inout(reg) crc,
                val = in(reg) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Executes a single `crc32cw` instruction (32-bit input).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn crc32cw(mut crc: u32, val: u32) -> u32 {
        // SAFETY: `#[target_feature(enable = "crc")]` guarantees `crc32cw`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32cw {crc:w}, {crc:w}, {val:w}",
                crc = inout(reg) crc,
                val = in(reg) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Executes a single `crc32ch` instruction (16-bit input).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn crc32ch(mut crc: u32, val: u16) -> u32 {
        let val32 = u32::from(val);
        // SAFETY: `#[target_feature(enable = "crc")]` guarantees `crc32ch`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32ch {crc:w}, {crc:w}, {val:w}",
                crc = inout(reg) crc,
                val = in(reg) val32,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Executes a single `crc32cb` instruction (8-bit input).
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn crc32cb(mut crc: u32, val: u8) -> u32 {
        let val32 = u32::from(val);
        // SAFETY: `#[target_feature(enable = "crc")]` guarantees `crc32cb`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32cb {crc:w}, {crc:w}, {val:w}",
                crc = inout(reg) crc,
                val = in(reg) val32,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Hashes `(a, b)` into a 32-bit CRC32C digest using `crc32cx` + `crc32cw`.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn hash_u64_u32(a: u64, b: u32) -> u32 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let crc = crc32cx(SEED_LO, a);
            crc32cw(crc, b)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u64` via two `crc32cx` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_u64(state: u64, val: u64) -> u64 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32cx(state as u32, val);
            let hi = crc32cx((state >> 32) as u32, val.rotate_right(32));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u128` via two `crc32cx` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_u128(state: u64, val: u128) -> u64 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32cx(state as u32, val as u64);
            let hi = crc32cx((state >> 32) as u32, (val >> 64) as u64);
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u32` via two `crc32cw` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_u32(state: u64, val: u32) -> u64 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32cw(state as u32, val);
            let hi = crc32cw((state >> 32) as u32, val.rotate_right(16));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u16` via two `crc32ch` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_u16(state: u64, val: u16) -> u64 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32ch(state as u32, val);
            let hi = crc32ch((state >> 32) as u32, val.rotate_right(8));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u8` via two `crc32cb` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports AArch64 `crc`.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_u8(state: u64, val: u8) -> u64 {
        // SAFETY: CPU `crc` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32cb(state as u32, val);
            let hi = crc32cb((state >> 32) as u32, val.rotate_left(4) ^ 0x5a);
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Compresses `len` bytes starting at `ptr` into packed dual-lane `(lo, hi)`
    /// state using `crc32cx` / `crc32cw` / `crc32ch` / `crc32cb`.
    ///
    /// # Safety
    /// - Caller must ensure the CPU supports AArch64 `crc`.
    /// - `ptr` must be valid for reads of `len` bytes.
    #[target_feature(enable = "crc")]
    #[inline]
    pub(super) unsafe fn update_bytes(state: u64, mut ptr: *const u8, mut len: usize) -> u64 {
        let mut lo = state as u32;
        let mut hi = (state >> 32) as u32;
        // SAFETY: Caller guarantees CPU `crc` support and `ptr` is valid for
        // reads of `len` bytes; every read stays strictly within `0..len`.
        unsafe {
            while len >= 16 {
                let v0 = ptr.cast::<u64>().read_unaligned();
                let v1 = ptr.add(8).cast::<u64>().read_unaligned();
                lo = crc32cx(lo, v0);
                hi = crc32cx(hi, v1);
                ptr = ptr.add(16);
                len -= 16;
            }
            if len >= 8 {
                let v = ptr.cast::<u64>().read_unaligned();
                lo = crc32cx(lo, v);
                hi = crc32cx(hi, v.rotate_right(32));
                ptr = ptr.add(8);
                len -= 8;
            }
            if len >= 4 {
                let v = ptr.cast::<u32>().read_unaligned();
                lo = crc32cw(lo, v);
                hi = crc32cw(hi, v.rotate_right(16));
                ptr = ptr.add(4);
                len -= 4;
            }
            if len >= 2 {
                let v = ptr.cast::<u16>().read_unaligned();
                lo = crc32ch(lo, v);
                hi = crc32ch(hi, v.rotate_right(8));
                ptr = ptr.add(2);
                len -= 2;
            }
            if len == 1 {
                let b = *ptr;
                lo = crc32cb(lo, b);
                hi = crc32cb(hi, b.rotate_left(4) ^ 0x5a);
            }
        }
        u64::from(lo) | (u64::from(hi) << 32)
    }
}

// ---------------------------------------------------------------------------
// x86-64 hardware SSE4.2 CRC32C inline assembly (`crc32q`/`crc32l`/`crc32w`/`crc32b`)
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
mod x86_64_crc32 {
    use super::SEED_LO;

    /// Executes a single 64-bit `crc32` (`crc32q`) instruction.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn crc32q(crc: u32, val: u64) -> u32 {
        let mut acc = u64::from(crc);
        // SAFETY: `#[target_feature(enable = "sse4.2")]` guarantees `crc32`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32 {acc:r}, {val:r}",
                acc = inout(reg) acc,
                val = in(reg) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        acc as u32
    }

    /// Executes a single 32-bit `crc32` (`crc32l`) instruction.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn crc32l(mut crc: u32, val: u32) -> u32 {
        // SAFETY: `#[target_feature(enable = "sse4.2")]` guarantees `crc32`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32 {crc:e}, {val:e}",
                crc = inout(reg) crc,
                val = in(reg) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Executes a single 16-bit `crc32` (`crc32w`) instruction.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn crc32w(mut crc: u32, val: u16) -> u32 {
        // SAFETY: `#[target_feature(enable = "sse4.2")]` guarantees `crc32`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32 {crc:e}, {val:x}",
                crc = inout(reg) crc,
                val = in(reg) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Executes a single 8-bit `crc32` (`crc32b`) instruction.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn crc32b(mut crc: u32, val: u8) -> u32 {
        // SAFETY: `#[target_feature(enable = "sse4.2")]` guarantees `crc32`
        // availability; the instruction operates solely on general-purpose registers.
        unsafe {
            core::arch::asm!(
                "crc32 {crc:e}, {val}",
                crc = inout(reg) crc,
                val = in(reg_byte) val,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        crc
    }

    /// Hashes `(a, b)` into a 32-bit CRC32C digest using `crc32q` + `crc32l`.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn hash_u64_u32(a: u64, b: u32) -> u32 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let crc = crc32q(SEED_LO, a);
            crc32l(crc, b)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u64` via two `crc32q` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_u64(state: u64, val: u64) -> u64 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32q(state as u32, val);
            let hi = crc32q((state >> 32) as u32, val.rotate_right(32));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u128` via two `crc32q` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_u128(state: u64, val: u128) -> u64 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32q(state as u32, val as u64);
            let hi = crc32q((state >> 32) as u32, (val >> 64) as u64);
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u32` via two `crc32l` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_u32(state: u64, val: u32) -> u64 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32l(state as u32, val);
            let hi = crc32l((state >> 32) as u32, val.rotate_right(16));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u16` via two `crc32w` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_u16(state: u64, val: u16) -> u64 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32w(state as u32, val);
            let hi = crc32w((state >> 32) as u32, val.rotate_right(8));
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Updates packed dual-lane `(lo, hi)` state with a `u8` via two `crc32b` ops.
    ///
    /// # Safety
    /// Caller must ensure the CPU supports x86-64 `sse4.2`.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_u8(state: u64, val: u8) -> u64 {
        // SAFETY: CPU `sse4.2` support is guaranteed by caller and `target_feature`.
        unsafe {
            let lo = crc32b(state as u32, val);
            let hi = crc32b((state >> 32) as u32, val.rotate_left(4) ^ 0x5a);
            u64::from(lo) | (u64::from(hi) << 32)
        }
    }

    /// Compresses `len` bytes starting at `ptr` into packed dual-lane `(lo, hi)`
    /// state using `crc32q` / `crc32l` / `crc32w` / `crc32b`.
    ///
    /// # Safety
    /// - Caller must ensure the CPU supports x86-64 `sse4.2`.
    /// - `ptr` must be valid for reads of `len` bytes.
    #[target_feature(enable = "sse4.2")]
    #[inline]
    pub(super) unsafe fn update_bytes(state: u64, mut ptr: *const u8, mut len: usize) -> u64 {
        let mut lo = state as u32;
        let mut hi = (state >> 32) as u32;
        // SAFETY: Caller guarantees CPU `sse4.2` support and `ptr` is valid for
        // reads of `len` bytes; every read stays strictly within `0..len`.
        unsafe {
            while len >= 16 {
                let v0 = ptr.cast::<u64>().read_unaligned();
                let v1 = ptr.add(8).cast::<u64>().read_unaligned();
                lo = crc32q(lo, v0);
                hi = crc32q(hi, v1);
                ptr = ptr.add(16);
                len -= 16;
            }
            if len >= 8 {
                let v = ptr.cast::<u64>().read_unaligned();
                lo = crc32q(lo, v);
                hi = crc32q(hi, v.rotate_right(32));
                ptr = ptr.add(8);
                len -= 8;
            }
            if len >= 4 {
                let v = ptr.cast::<u32>().read_unaligned();
                lo = crc32l(lo, v);
                hi = crc32l(hi, v.rotate_right(16));
                ptr = ptr.add(4);
                len -= 4;
            }
            if len >= 2 {
                let v = ptr.cast::<u16>().read_unaligned();
                lo = crc32w(lo, v);
                hi = crc32w(hi, v.rotate_right(8));
                ptr = ptr.add(2);
                len -= 2;
            }
            if len == 1 {
                let b = *ptr;
                lo = crc32b(lo, b);
                hi = crc32b(hi, b.rotate_left(4) ^ 0x5a);
            }
        }
        u64::from(lo) | (u64::from(hi) << 32)
    }
}

#[cfg(test)]
mod tests {
    use std::hash::Hash;

    use super::*;

    /// Software-only `BuildHasher` exercising the exact `FxHash` fallback path
    /// even on CPUs with hardware CRC32C.
    #[derive(Clone, Copy, Default)]
    struct FallbackBuildHasher;

    #[derive(Clone, Copy)]
    struct FallbackHasher {
        state: u64,
    }

    impl BuildHasher for FallbackBuildHasher {
        type Hasher = FallbackHasher;

        fn build_hasher(&self) -> Self::Hasher {
            FallbackHasher {
                state: INITIAL_STATE,
            }
        }
    }

    impl Hasher for FallbackHasher {
        fn write(&mut self, bytes: &[u8]) {
            self.state = update_bytes_fallback(self.state, bytes);
        }

        fn write_u8(&mut self, i: u8) {
            self.state = fx_mix(self.state, u64::from(i));
        }

        fn write_u16(&mut self, i: u16) {
            self.state = fx_mix(self.state, u64::from(i));
        }

        fn write_u32(&mut self, i: u32) {
            self.state = fx_mix(self.state, u64::from(i));
        }

        fn write_u64(&mut self, i: u64) {
            self.state = fx_mix(self.state, i);
        }

        fn write_usize(&mut self, i: usize) {
            self.write_u64(i as u64);
        }

        fn write_u128(&mut self, i: u128) {
            self.state = fx_mix(fx_mix(self.state, i as u64), (i >> 64) as u64);
        }

        fn finish(&self) -> u64 {
            finalize_state(self.state)
        }
    }

    fn hash_with<S: BuildHasher, T: Hash>(bh: &S, val: &T) -> u64 {
        bh.hash_one(val)
    }

    /// Reference bit-by-bit Castagnoli CRC32C (polynomial 0x82F63B78).
    fn reference_crc32c(mut crc: u32, bytes: &[u8]) -> u32 {
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
            }
        }
        crc
    }

    #[test]
    fn hw_crc32_primitives_match_castagnoli_reference() {
        if !hw_crc32_enabled() {
            return;
        }
        let check_bytes = b"123456789";
        let expected_standard = !reference_crc32c(!0u32, check_bytes);
        assert_eq!(expected_standard, 0xe306_9283);

        #[cfg(target_arch = "aarch64")]
        // SAFETY: `hw_crc32_enabled()` verified `crc` support above.
        unsafe {
            let mut c = !0u32;
            c = aarch64_crc32::crc32cx(c, u64::from_le_bytes(*b"12345678"));
            c = aarch64_crc32::crc32cb(c, b'9');
            assert_eq!(!c, 0xe306_9283);

            let v32 = 0x1234_5678_u32;
            assert_eq!(
                aarch64_crc32::crc32cw(SEED_LO, v32),
                reference_crc32c(SEED_LO, &v32.to_le_bytes())
            );
            let v16 = 0xabcd_u16;
            assert_eq!(
                aarch64_crc32::crc32ch(SEED_LO, v16),
                reference_crc32c(SEED_LO, &v16.to_le_bytes())
            );
        }

        #[cfg(target_arch = "x86_64")]
        // SAFETY: `hw_crc32_enabled()` verified `sse4.2` support above.
        unsafe {
            let mut c = !0u32;
            c = x86_64_crc32::crc32q(c, u64::from_le_bytes(*b"12345678"));
            c = x86_64_crc32::crc32b(c, b'9');
            assert_eq!(!c, 0xe306_9283);

            let v32 = 0x1234_5678_u32;
            assert_eq!(
                x86_64_crc32::crc32l(SEED_LO, v32),
                reference_crc32c(SEED_LO, &v32.to_le_bytes())
            );
            let v16 = 0xabcd_u16;
            assert_eq!(
                x86_64_crc32::crc32w(SEED_LO, v16),
                reference_crc32c(SEED_LO, &v16.to_le_bytes())
            );
        }
    }

    /// Asserts that both the top 7 bits (`h2` = `hash >> 57`, used as SwissTable
    /// SIMD control tags) and bottom 7 bits (`hash & 0x7f`, bucket index) are
    /// well-distributed across 128 bins with zero empty bins and reasonable
    /// chi-squared / max-bucket bounds.
    fn assert_h2_and_low_distribution(hashes: &[u64], label: &str) {
        let n = hashes.len();
        let mut h2_counts = [0usize; 128];
        let mut lo_counts = [0usize; 128];
        let mut bit_ones = [0usize; 64];
        for &h in hashes {
            h2_counts[(h >> 57) as usize] += 1;
            lo_counts[(h & 0x7f) as usize] += 1;
            for (bit, count) in bit_ones.iter_mut().enumerate() {
                *count += ((h >> bit) & 1) as usize;
            }
        }
        let expected = n as f64 / 128.0;
        let h2_chi2: f64 = h2_counts
            .iter()
            .map(|&c| {
                let d = c as f64 - expected;
                (d * d) / expected
            })
            .sum();
        let lo_chi2: f64 = lo_counts
            .iter()
            .map(|&c| {
                let d = c as f64 - expected;
                (d * d) / expected
            })
            .sum();
        let h2_empty = h2_counts.iter().filter(|&&c| c == 0).count();
        let lo_empty = lo_counts.iter().filter(|&&c| c == 0).count();
        assert_eq!(
            h2_empty, 0,
            "{label}: empty h2 bins detected (chi2={h2_chi2:.1})"
        );
        assert_eq!(
            lo_empty, 0,
            "{label}: empty low-bit bins detected (chi2={lo_chi2:.1})"
        );
        // 127 degrees of freedom: mean = 127, 99.99% critical value ~ 200.
        assert!(
            h2_chi2 < 220.0,
            "{label}: poor top-7-bit (h2) uniformity: chi2={h2_chi2:.1}"
        );
        assert!(
            lo_chi2 < 220.0,
            "{label}: poor low-7-bit uniformity: chi2={lo_chi2:.1}"
        );
        // Every individual bit 0..63 should sit near 50% ones (+/- 5%).
        let min_ones = (n * 45) / 100;
        let max_ones = (n * 55) / 100;
        for (bit, &ones) in bit_ones.iter().enumerate() {
            assert!(
                (min_ones..=max_ones).contains(&ones),
                "{label}: bit {bit} biased: {ones}/{n} ones"
            );
        }
    }

    #[test]
    fn crc32_hasher_avalanche_and_h2_distribution() {
        let bh = Crc32BuildHasher;
        let seq_u64: Vec<u64> = (0u64..10_000).map(|k| hash_with(&bh, &k)).collect();
        assert_h2_and_low_distribution(&seq_u64, "seq_u64");

        let aligned_vk: Vec<u64> = (0u64..10_000)
            .map(|i| hash_with(&bh, &(0x7f80_0000_0000_u64 + i * 64)))
            .collect();
        assert_h2_and_low_distribution(&aligned_vk, "aligned_vk_handles");

        let tuples: Vec<u64> = (0u64..10_000)
            .map(|i| hash_with(&bh, &(i * 64, (i % 7) as i32)))
            .collect();
        assert_h2_and_low_distribution(&tuples, "tuple_u64_i32");

        let u128_hi: Vec<u64> = (0u128..10_000)
            .map(|i| hash_with(&bh, &(i << 64)))
            .collect();
        assert_h2_and_low_distribution(&u128_hi, "u128_high_bits");

        // Strict single-bit flip avalanche check on u64 keys.
        let mut total_flips = 0usize;
        let mut h2_flips = 0usize;
        let samples = 256u64;
        for base in 0..samples {
            let key = base.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let h0 = hash_with(&bh, &key);
            for bit in 0..64 {
                let h1 = hash_with(&bh, &(key ^ (1u64 << bit)));
                let diff = h0 ^ h1;
                total_flips += diff.count_ones() as usize;
                h2_flips += (diff >> 57).count_ones() as usize;
            }
        }
        let total_bits = (samples as usize) * 64 * 64;
        let avg_flip_ratio = total_flips as f64 / total_bits as f64;
        let h2_flip_ratio = h2_flips as f64 / ((samples as usize) * 64 * 7) as f64;
        assert!(
            (0.45..=0.55).contains(&avg_flip_ratio),
            "unexpected overall bit-flip ratio: {avg_flip_ratio:.4}"
        );
        assert!(
            (0.45..=0.55).contains(&h2_flip_ratio),
            "unexpected h2 top-7-bit flip ratio: {h2_flip_ratio:.4}"
        );
    }

    #[test]
    fn fast_hash_map_and_fallback_crud_and_resize() {
        fn exercise_map<S: BuildHasher + Default>() {
            let mut map: HashMap<u64, u32, S> = HashMap::default();
            for i in 0u64..4096 {
                let key = 0x1000_0000 + i * 64;
                assert_eq!(map.insert(key, i as u32), None);
            }
            assert_eq!(map.len(), 4096);
            for i in 0u64..4096 {
                let key = 0x1000_0000 + i * 64;
                assert_eq!(map.get(&key), Some(&(i as u32)));
            }
            for i in (0u64..4096).step_by(2) {
                let key = 0x1000_0000 + i * 64;
                assert_eq!(map.remove(&key), Some(i as u32));
            }
            assert_eq!(map.len(), 2048);
            for i in 0u64..4096 {
                let key = 0x1000_0000 + i * 64;
                let expected = if i % 2 == 0 { None } else { Some(&(i as u32)) };
                assert_eq!(map.get(&key), expected);
            }
        }

        exercise_map::<Crc32BuildHasher>();
        exercise_map::<FallbackBuildHasher>();

        // Also test byte slices of every length 0..96 on both hashers.
        let mut seen_hw = FastHashSet::default();
        let mut seen_fb = HashSet::with_hasher(FallbackBuildHasher);
        for len in 0usize..96 {
            let mut buf = vec![0u8; len];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((i * 37) ^ 0xa5) as u8;
            }
            seen_hw.insert(hash_with(&Crc32BuildHasher, &buf));
            seen_fb.insert(hash_with(&FallbackBuildHasher, &buf));
        }
        assert_eq!(seen_hw.len(), 96);
        assert_eq!(seen_fb.len(), 96);

        // Distinct zero-filled slice lengths must produce distinct digests.
        let h9 = {
            let mut h = Crc32Hasher::new();
            h.write(&[0u8; 9]);
            h.finish()
        };
        let h10 = {
            let mut h = Crc32Hasher::new();
            h.write(&[0u8; 10]);
            h.finish()
        };
        assert_ne!(h9, h10);
    }

    #[test]
    fn crc32c_u64_u32_distributes_vulkan_handles() {
        let mut buckets = [0usize; 512];
        for i in 0u64..2048 {
            let view = 0x7f80_0000_0000 + i * 64;
            let layout = (i % 4) as u32;
            let h = crc32c_u64_u32(view, layout);
            buckets[(h as usize) & 511] += 1;
        }
        let max_bucket = buckets.iter().copied().max().unwrap();
        assert!(
            max_bucket <= 18,
            "excessive collisions in 512-bucket distribution: max={max_bucket}"
        );
    }
}
