//! Copy native-endian Wayland ARGB/XRGB/ABGR/XBGR8888 into owned RGBA storage.
//!
//! Read SHM through raw pointers: another process may write it concurrently,
//! so it must never be borrowed as a Rust slice. No reads exceed one row.

/// Copies at or above 256 KiB use non-temporal streaming loads/stores on
/// AArch64 (`prfm pldl1strm` + `ldnp`/`stnp`) and x86-64 AVX2
/// (`vmovdqu`/`vmovntdq` + `sfence`) to avoid evicting hot compositor L2/L3
/// working sets during large SHM frame snapshots.
#[cfg(all(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    target_endian = "little"
))]
const STREAMING_COPY_THRESHOLD_BYTES: usize = 256 * 1024;

/// AArch64 non-temporal streaming copy (64 bytes/iteration) using
/// `prfm pldl1strm`, `ldnp`, `stnp`, and `dmb ishst`.
///
/// # Safety
/// `src` must be readable and `dst` writable for `len` bytes with no overlap,
/// and `len` must be at least 64.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
unsafe fn copy_non_temporal_aarch64(mut src: *const u8, mut dst: *mut u8, mut len: usize) {
    // Align `dst` to a 64-byte cache line so every 64-byte `stnp` pair writes
    // a full cache line without Read-For-Ownership.
    let align_rem = (64 - (dst as usize & 63)) & 63;
    if align_rem > 0 {
        // SAFETY: caller guarantees `len >= 64 > align_rem` and non-overlapping ranges.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, align_rem);
            src = src.add(align_rem);
            dst = dst.add(align_rem);
        }
        len -= align_rem;
    }
    debug_assert_eq!(dst as usize & 63, 0);

    let total_chunks = len / 64;
    let rem = len % 64;
    // Prefetch 256 bytes (4 cache lines) ahead while at least 4 chunks remain.
    let prefetched_chunks = total_chunks.saturating_sub(4);
    let tail_chunks = total_chunks - prefetched_chunks;

    if prefetched_chunks > 0 {
        // SAFETY: `prefetched_chunks * 64 + 256 <= len`; `src` is readable and
        // `dst` is 64-byte aligned and writable across the full range.
        unsafe {
            core::arch::asm!(
                "2:",
                "prfm pldl1strm, [{src}, #256]",
                "ldnp q0, q1, [{src}]",
                "ldnp q2, q3, [{src}, #32]",
                "add {src}, {src}, #64",
                "stnp q0, q1, [{dst}]",
                "stnp q2, q3, [{dst}, #32]",
                "add {dst}, {dst}, #64",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                src = inout(reg) src,
                dst = inout(reg) dst,
                cnt = inout(reg) prefetched_chunks => _,
                out("v0") _,
                out("v1") _,
                out("v2") _,
                out("v3") _,
                options(nostack),
            );
        }
    }

    if tail_chunks > 0 {
        // SAFETY: `tail_chunks * 64` bytes remain in both non-overlapping ranges
        // and `dst` remains 64-byte aligned.
        unsafe {
            core::arch::asm!(
                "2:",
                "ldnp q0, q1, [{src}]",
                "ldnp q2, q3, [{src}, #32]",
                "add {src}, {src}, #64",
                "stnp q0, q1, [{dst}]",
                "stnp q2, q3, [{dst}, #32]",
                "add {dst}, {dst}, #64",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                src = inout(reg) src,
                dst = inout(reg) dst,
                cnt = inout(reg) tail_chunks => _,
                out("v0") _,
                out("v1") _,
                out("v2") _,
                out("v3") _,
                options(nostack),
            );
        }
    }

    // SAFETY: store barrier ensures non-temporal `stnp` writes are visible in
    // inner-shareable domain before subsequent consumers read `dst`.
    unsafe {
        core::arch::asm!("dmb ishst", options(nostack, preserves_flags));
    }

    if rem > 0 {
        // SAFETY: `rem` tail bytes remain inside both non-overlapping ranges.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, rem);
        }
    }
}

/// x86-64 AVX2 non-temporal streaming copy using `vmovdqu`, `vmovntdq`, and `sfence`.
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("avx2")`. `src` must be
/// readable and `dst` writable for `len` bytes with no overlap, and `len >= 64`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_non_temporal_avx2(mut src: *const u8, mut dst: *mut u8, mut len: usize) {
    use std::arch::x86_64::{
        _MM_HINT_NTA, _mm_prefetch, _mm_sfence, _mm256_loadu_si256, _mm256_stream_si256,
    };

    // `vmovntdq` requires 32-byte alignment on `dst`.
    let align_rem = (32 - (dst as usize & 31)) & 31;
    if align_rem > 0 {
        // SAFETY: caller guarantees `len >= 64 > align_rem` and non-overlapping ranges.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, align_rem);
            src = src.add(align_rem);
            dst = dst.add(align_rem);
        }
        len -= align_rem;
    }
    debug_assert_eq!(dst as usize & 31, 0);

    while len >= 128 {
        // SAFETY: 128 bytes remain in both non-overlapping ranges; `dst` is 32-byte aligned.
        unsafe {
            if len >= 384 {
                _mm_prefetch(src.add(256).cast(), _MM_HINT_NTA);
                _mm_prefetch(src.add(320).cast(), _MM_HINT_NTA);
            }
            let v0 = _mm256_loadu_si256(src.cast());
            let v1 = _mm256_loadu_si256(src.add(32).cast());
            let v2 = _mm256_loadu_si256(src.add(64).cast());
            let v3 = _mm256_loadu_si256(src.add(96).cast());
            _mm256_stream_si256(dst.cast(), v0);
            _mm256_stream_si256(dst.add(32).cast(), v1);
            _mm256_stream_si256(dst.add(64).cast(), v2);
            _mm256_stream_si256(dst.add(96).cast(), v3);
            src = src.add(128);
            dst = dst.add(128);
        }
        len -= 128;
    }
    while len >= 32 {
        // SAFETY: 32 bytes remain in both non-overlapping ranges; `dst` is 32-byte aligned.
        unsafe {
            let v = _mm256_loadu_si256(src.cast());
            _mm256_stream_si256(dst.cast(), v);
            src = src.add(32);
            dst = dst.add(32);
        }
        len -= 32;
    }
    // Order all non-temporal stores before returning or touching tail.
    _mm_sfence();
    if len > 0 {
        // SAFETY: `len` tail bytes remain in both non-overlapping ranges.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, len);
        }
    }
}

/// Copy 4-byte-per-pixel native Wayland 8888 pixels without CPU channel
/// swizzling or alpha rewriting.
///
/// On little-endian hosts (x86_64, aarch64), Wayland `ARGB8888`/`XRGB8888`
/// pixels are already laid out as `[B, G, R, A/X]` (`VK_FORMAT_B8G8R8A8_UNORM`)
/// and `ABGR8888`/`XBGR8888` as `[R, G, B, A/X]` (`VK_FORMAT_R8G8B8A8_UNORM`).
/// Small copies use `copy_nonoverlapping`; copies `>= 256 KiB` use non-temporal
/// streaming instructions so large SHM frames do not thrash L2/L3 cache.
///
/// # Safety
/// `source` must be readable and `destination` writable for `pixels * 4`
/// bytes, with no overlap. The destination may be uninitialized. Callers
/// remain responsible for the wl_shm access/SIGBUS guard and range checks.
pub(super) unsafe fn copy_shm_native_8888(
    source: *const u8,
    destination: *mut u8,
    pixels: usize,
) {
    if pixels == 0 {
        return;
    }
    #[cfg(target_endian = "little")]
    {
        let bytes = pixels * 4;
        #[cfg(target_arch = "aarch64")]
        if bytes >= STREAMING_COPY_THRESHOLD_BYTES {
            // SAFETY: caller validated non-overlapping `bytes >= 256 KiB` ranges.
            unsafe {
                copy_non_temporal_aarch64(source, destination, bytes);
            }
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if bytes >= STREAMING_COPY_THRESHOLD_BYTES && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 checked at runtime; caller validated non-overlapping `bytes >= 256 KiB`.
            unsafe {
                copy_non_temporal_avx2(source, destination, bytes);
            }
            return;
        }
        // SAFETY: raw pointer copy avoids borrowing concurrently writable SHM
        // as a Rust slice; caller validated non-overlapping `bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(source, destination, bytes);
        }
    }
    #[cfg(target_endian = "big")]
    {
        for index in 0..pixels {
            // SAFETY: one complete 32-bit pixel remains in both buffers.
            unsafe {
                let value = source.add(index * 4).cast::<u32>().read_unaligned();
                let bytes = value.to_le_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.add(index * 4), 4);
            }
        }
    }
}

/// AVX2 `vpshufb` BGRA/BGRX -> RGBA8 conversion (1 instruction per 8 pixels).
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("avx2")`. `source` and
/// `destination` must cover `pixels * 4` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_shm_8888_avx2(
    source: &mut *const u8,
    destination: &mut *mut u8,
    mut remaining: usize,
    force_opaque: bool,
    track_alpha: bool,
    alpha_or: &mut u8,
) -> usize {
    use std::arch::x86_64::{
        _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8,
        _mm_shuffle_epi8, _mm_shuffle_epi32, _mm_storeu_si128, _mm256_castsi256_si128,
        _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_setr_epi8, _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_storeu_si256,
    };
    let shuffle256 = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, // lane 0
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, // lane 1
    );
    let shuffle128 = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let opaque256 = _mm256_set1_epi32(if force_opaque {
        0xff00_0000_u32 as i32
    } else {
        0
    });
    let opaque128 = _mm_set1_epi32(if force_opaque {
        0xff00_0000_u32 as i32
    } else {
        0
    });

    let mut src = *source;
    let mut dst = *destination;

    if track_alpha {
        let mut acc256 = _mm256_setzero_si256();
        while remaining >= 16 {
            // SAFETY: 16 complete pixels (64 bytes) remain in both ranges.
            unsafe {
                let first = _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256);
                let second =
                    _mm256_shuffle_epi8(_mm256_loadu_si256(src.add(32).cast()), shuffle256);
                _mm256_storeu_si256(dst.cast(), first);
                _mm256_storeu_si256(dst.add(32).cast(), second);
                acc256 = _mm256_or_si256(acc256, _mm256_or_si256(first, second));
                src = src.add(64);
                dst = dst.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let converted = _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256);
                _mm256_storeu_si256(dst.cast(), converted);
                acc256 = _mm256_or_si256(acc256, converted);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        let mut acc128 = _mm_or_si128(
            _mm256_castsi256_si128(acc256),
            _mm256_extracti128_si256::<1>(acc256),
        );
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let converted = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle128);
                _mm_storeu_si128(dst.cast(), converted);
                acc128 = _mm_or_si128(acc128, converted);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
        let folded = _mm_or_si128(acc128, _mm_shuffle_epi32::<0b01_00_11_10>(acc128));
        let folded = _mm_or_si128(folded, _mm_shuffle_epi32::<0b10_11_00_01>(folded));
        *alpha_or |= ((_mm_cvtsi128_si32(folded) as u32) >> 24) as u8;
    } else if force_opaque {
        while remaining >= 16 {
            // SAFETY: 16 complete pixels (64 bytes) remain in both ranges.
            unsafe {
                let first = _mm256_or_si256(
                    _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256),
                    opaque256,
                );
                let second = _mm256_or_si256(
                    _mm256_shuffle_epi8(_mm256_loadu_si256(src.add(32).cast()), shuffle256),
                    opaque256,
                );
                _mm256_storeu_si256(dst.cast(), first);
                _mm256_storeu_si256(dst.add(32).cast(), second);
                src = src.add(64);
                dst = dst.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let converted = _mm256_or_si256(
                    _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256),
                    opaque256,
                );
                _mm256_storeu_si256(dst.cast(), converted);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let converted = _mm_or_si128(
                    _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle128),
                    opaque128,
                );
                _mm_storeu_si128(dst.cast(), converted);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
    } else {
        while remaining >= 16 {
            // SAFETY: 16 complete pixels (64 bytes) remain in both ranges.
            unsafe {
                let first = _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256);
                let second =
                    _mm256_shuffle_epi8(_mm256_loadu_si256(src.add(32).cast()), shuffle256);
                _mm256_storeu_si256(dst.cast(), first);
                _mm256_storeu_si256(dst.add(32).cast(), second);
                src = src.add(64);
                dst = dst.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let converted = _mm256_shuffle_epi8(_mm256_loadu_si256(src.cast()), shuffle256);
                _mm256_storeu_si256(dst.cast(), converted);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let converted = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle128);
                _mm_storeu_si128(dst.cast(), converted);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
    }

    *source = src;
    *destination = dst;
    remaining
}

/// SSSE3 `pshufb` BGRA/BGRX -> RGBA8 conversion (1 instruction per 4 pixels).
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("ssse3")`. `source` and
/// `destination` must cover `pixels * 4` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn copy_shm_8888_ssse3(
    source: &mut *const u8,
    destination: &mut *mut u8,
    mut remaining: usize,
    force_opaque: bool,
    track_alpha: bool,
    alpha_or: &mut u8,
) -> usize {
    use std::arch::x86_64::{
        _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8,
        _mm_setzero_si128, _mm_shuffle_epi8, _mm_shuffle_epi32, _mm_storeu_si128,
    };
    let shuffle = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let opaque = _mm_set1_epi32(if force_opaque {
        0xff00_0000_u32 as i32
    } else {
        0
    });
    let mut src = *source;
    let mut dst = *destination;

    if track_alpha {
        let mut acc = _mm_setzero_si128();
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let first = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle);
                let second = _mm_shuffle_epi8(_mm_loadu_si128(src.add(16).cast()), shuffle);
                _mm_storeu_si128(dst.cast(), first);
                _mm_storeu_si128(dst.add(16).cast(), second);
                acc = _mm_or_si128(acc, _mm_or_si128(first, second));
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let converted = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle);
                _mm_storeu_si128(dst.cast(), converted);
                acc = _mm_or_si128(acc, converted);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
        let folded = _mm_or_si128(acc, _mm_shuffle_epi32::<0b01_00_11_10>(acc));
        let folded = _mm_or_si128(folded, _mm_shuffle_epi32::<0b10_11_00_01>(folded));
        *alpha_or |= ((_mm_cvtsi128_si32(folded) as u32) >> 24) as u8;
    } else {
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let mut first = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle);
                let mut second = _mm_shuffle_epi8(_mm_loadu_si128(src.add(16).cast()), shuffle);
                if force_opaque {
                    first = _mm_or_si128(first, opaque);
                    second = _mm_or_si128(second, opaque);
                }
                _mm_storeu_si128(dst.cast(), first);
                _mm_storeu_si128(dst.add(16).cast(), second);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let mut converted = _mm_shuffle_epi8(_mm_loadu_si128(src.cast()), shuffle);
                if force_opaque {
                    converted = _mm_or_si128(converted, opaque);
                }
                _mm_storeu_si128(dst.cast(), converted);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
    }

    *source = src;
    *destination = dst;
    remaining
}

/// # Safety
/// `source` must be readable and `destination` writable for `pixels * 4`
/// bytes, with no overlap. The destination may be uninitialized. Callers
/// remain responsible for the wl_shm access/SIGBUS guard and range checks.
pub(super) unsafe fn copy_shm_8888(
    mut source: *const u8,
    mut destination: *mut u8,
    pixels: usize,
    force_opaque: bool,
    track_transparency: bool,
) -> bool {
    let empty = pixels == 0;
    let track_alpha = track_transparency && !force_opaque;
    let mut alpha_or = 0u8;
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    let pixels = {
        let mut remaining = pixels;
        use std::arch::aarch64::{
            vbslq_u8, vdupq_n_u8, vdupq_n_u32, vgetq_lane_u8, vld1q_u8, vorrq_u8,
            vreinterpretq_u8_u16, vreinterpretq_u8_u32, vreinterpretq_u16_u8, vrev32q_u16,
            vst1q_u8,
        };
        // AArch64 baseline NEON: swap R/B using rev32.8h + bsl instead of tbl
        // so both narrow in-order cores (Cortex-A520) and out-of-order cores
        // (Cortex-A720) run at full SIMD throughput. XRGB alpha becomes 0xff.
        // SAFETY: AArch64 guarantees baseline NEON for this target.
        let (keep_ga, opaque) = unsafe {
            (
                vreinterpretq_u8_u32(vdupq_n_u32(0xff00_ff00)),
                vreinterpretq_u8_u32(vdupq_n_u32(0xff00_0000)),
            )
        };
        if track_alpha {
            // SAFETY: AArch64 guarantees baseline NEON for this target.
            let mut all_channels = unsafe { vdupq_n_u8(0) };
            while remaining >= 8 {
                // SAFETY: eight complete pixels remain inside the caller's row.
                unsafe {
                    let a0 = vld1q_u8(source);
                    let a1 = vld1q_u8(source.add(16));
                    let r0 = vbslq_u8(
                        keep_ga,
                        a0,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a0))),
                    );
                    let r1 = vbslq_u8(
                        keep_ga,
                        a1,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a1))),
                    );
                    all_channels = vorrq_u8(all_channels, vorrq_u8(r0, r1));
                    vst1q_u8(destination, r0);
                    vst1q_u8(destination.add(16), r1);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let a = vld1q_u8(source);
                    let converted = vbslq_u8(
                        keep_ga,
                        a,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a))),
                    );
                    all_channels = vorrq_u8(all_channels, converted);
                    vst1q_u8(destination, converted);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
            // SAFETY: baseline NEON and compile-time lane indices within 0..16.
            alpha_or |= unsafe {
                vgetq_lane_u8::<3>(all_channels)
                    | vgetq_lane_u8::<7>(all_channels)
                    | vgetq_lane_u8::<11>(all_channels)
                    | vgetq_lane_u8::<15>(all_channels)
            };
        } else if force_opaque {
            while remaining >= 16 {
                // SAFETY: sixteen complete pixels remain inside the caller's row.
                unsafe {
                    let a0 = vld1q_u8(source);
                    let a1 = vld1q_u8(source.add(16));
                    let a2 = vld1q_u8(source.add(32));
                    let a3 = vld1q_u8(source.add(48));
                    let r0 = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a0,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a0))),
                        ),
                        opaque,
                    );
                    let r1 = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a1,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a1))),
                        ),
                        opaque,
                    );
                    let r2 = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a2,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a2))),
                        ),
                        opaque,
                    );
                    let r3 = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a3,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a3))),
                        ),
                        opaque,
                    );
                    vst1q_u8(destination, r0);
                    vst1q_u8(destination.add(16), r1);
                    vst1q_u8(destination.add(32), r2);
                    vst1q_u8(destination.add(48), r3);
                    source = source.add(64);
                    destination = destination.add(64);
                }
                remaining -= 16;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let a = vld1q_u8(source);
                    let converted = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a))),
                        ),
                        opaque,
                    );
                    vst1q_u8(destination, converted);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
        } else {
            while remaining >= 16 {
                // SAFETY: sixteen complete pixels remain inside the caller's row.
                unsafe {
                    let a0 = vld1q_u8(source);
                    let a1 = vld1q_u8(source.add(16));
                    let a2 = vld1q_u8(source.add(32));
                    let a3 = vld1q_u8(source.add(48));
                    let r0 = vbslq_u8(
                        keep_ga,
                        a0,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a0))),
                    );
                    let r1 = vbslq_u8(
                        keep_ga,
                        a1,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a1))),
                    );
                    let r2 = vbslq_u8(
                        keep_ga,
                        a2,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a2))),
                    );
                    let r3 = vbslq_u8(
                        keep_ga,
                        a3,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a3))),
                    );
                    vst1q_u8(destination, r0);
                    vst1q_u8(destination.add(16), r1);
                    vst1q_u8(destination.add(32), r2);
                    vst1q_u8(destination.add(48), r3);
                    source = source.add(64);
                    destination = destination.add(64);
                }
                remaining -= 16;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let a = vld1q_u8(source);
                    let converted = vbslq_u8(
                        keep_ga,
                        a,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a))),
                    );
                    vst1q_u8(destination, converted);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
        }
        remaining
    };
    #[cfg(target_arch = "x86_64")]
    let pixels = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 verified at runtime; caller validated non-overlapping ranges.
        unsafe {
            copy_shm_8888_avx2(
                &mut source,
                &mut destination,
                pixels,
                force_opaque,
                track_alpha,
                &mut alpha_or,
            )
        }
    } else if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: SSSE3 verified at runtime; caller validated non-overlapping ranges.
        unsafe {
            copy_shm_8888_ssse3(
                &mut source,
                &mut destination,
                pixels,
                force_opaque,
                track_alpha,
                &mut alpha_or,
            )
        }
    } else {
        let mut remaining = pixels;
        use std::arch::x86_64::{
            __m128i, _mm_and_si128, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128,
            _mm_set1_epi32, _mm_setzero_si128, _mm_shuffle_epi32, _mm_slli_epi32, _mm_srli_epi32,
            _mm_storeu_si128,
        };
        // SSE2 baseline fallback when neither AVX2 nor SSSE3 is present.
        // SAFETY: SSE2 is always available on x86_64.
        let (green_alpha, low_byte, opaque) = unsafe {
            (
                _mm_set1_epi32(0xff00ff00_u32 as i32),
                _mm_set1_epi32(0xff),
                _mm_set1_epi32(if force_opaque {
                    0xff000000_u32 as i32
                } else {
                    0
                }),
            )
        };
        let convert = |value: __m128i| unsafe {
            // SAFETY: SSE2 is always available on x86_64.
            let kept = _mm_and_si128(value, green_alpha);
            let red = _mm_and_si128(_mm_srli_epi32::<16>(value), low_byte);
            let blue = _mm_slli_epi32::<16>(_mm_and_si128(value, low_byte));
            _mm_or_si128(_mm_or_si128(kept, opaque), _mm_or_si128(red, blue))
        };
        if track_alpha {
            // SAFETY: SSE2 is always available on x86_64.
            let mut all_channels = unsafe { _mm_setzero_si128() };
            while remaining >= 8 {
                // SAFETY: eight complete pixels remain inside the caller's row.
                unsafe {
                    let first = convert(_mm_loadu_si128(source.cast()));
                    let second = convert(_mm_loadu_si128(source.add(16).cast()));
                    _mm_storeu_si128(destination.cast(), first);
                    _mm_storeu_si128(destination.add(16).cast(), second);
                    all_channels = _mm_or_si128(all_channels, _mm_or_si128(first, second));
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let converted = convert(_mm_loadu_si128(source.cast()));
                    _mm_storeu_si128(destination.cast(), converted);
                    all_channels = _mm_or_si128(all_channels, converted);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
            // SAFETY: SSE2 is always available on x86_64.
            let lanes = unsafe {
                let folded = _mm_or_si128(
                    all_channels,
                    _mm_shuffle_epi32::<0b01_00_11_10>(all_channels),
                );
                let folded = _mm_or_si128(folded, _mm_shuffle_epi32::<0b10_11_00_01>(folded));
                _mm_cvtsi128_si32(folded) as u32
            };
            alpha_or |= (lanes >> 24) as u8;
        } else {
            while remaining >= 8 {
                // SAFETY: eight complete pixels remain inside the caller's row.
                unsafe {
                    let first = convert(_mm_loadu_si128(source.cast()));
                    let second = convert(_mm_loadu_si128(source.add(16).cast()));
                    _mm_storeu_si128(destination.cast(), first);
                    _mm_storeu_si128(destination.add(16).cast(), second);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let converted = convert(_mm_loadu_si128(source.cast()));
                    _mm_storeu_si128(destination.cast(), converted);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
        }
        remaining
    };
    if track_alpha {
        for _ in 0..pixels {
            // SAFETY: one complete pixel remains. Native-endian loading matches
            // Wayland's numeric ARGB format on both little- and big-endian hosts.
            unsafe {
                let value = source.cast::<u32>().read_unaligned();
                destination.add(0).write(((value >> 16) & 0xff) as u8);
                destination.add(1).write(((value >> 8) & 0xff) as u8);
                destination.add(2).write((value & 0xff) as u8);
                let alpha = (value >> 24) as u8;
                destination.add(3).write(alpha);
                alpha_or |= alpha;
                source = source.add(4);
                destination = destination.add(4);
            }
        }
    } else {
        for _ in 0..pixels {
            // SAFETY: one complete pixel remains. Native-endian loading matches
            // Wayland's numeric ARGB format on both little- and big-endian hosts.
            unsafe {
                let value = source.cast::<u32>().read_unaligned();
                destination.add(0).write(((value >> 16) & 0xff) as u8);
                destination.add(1).write(((value >> 8) & 0xff) as u8);
                destination.add(2).write((value & 0xff) as u8);
                let alpha = if force_opaque {
                    255
                } else {
                    (value >> 24) as u8
                };
                destination.add(3).write(alpha);
                source = source.add(4);
                destination = destination.add(4);
            }
        }
    }
    if !track_transparency {
        false
    } else if force_opaque {
        empty
    } else {
        alpha_or == 0
    }
}

/// AVX2 ABGR/XBGR -> RGBA8 copy with alpha force-opaque or alpha-OR tracking.
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("avx2")`. `source` and
/// `destination` must cover `remaining * 4` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_shm_rgba8888_avx2(
    source: &mut *const u8,
    destination: &mut *mut u8,
    mut remaining: usize,
    force_opaque: bool,
    track_alpha: bool,
    alpha_or: &mut u8,
) -> usize {
    use std::arch::x86_64::{
        _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_shuffle_epi32,
        _mm_storeu_si128, _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_loadu_si256,
        _mm256_or_si256, _mm256_set1_epi32, _mm256_setzero_si256, _mm256_storeu_si256,
    };
    let mut src = *source;
    let mut dst = *destination;

    if track_alpha {
        let mut acc256 = _mm256_setzero_si256();
        while remaining >= 16 {
            // SAFETY: 16 complete pixels (64 bytes) remain in both ranges.
            unsafe {
                let first = _mm256_loadu_si256(src.cast());
                let second = _mm256_loadu_si256(src.add(32).cast());
                _mm256_storeu_si256(dst.cast(), first);
                _mm256_storeu_si256(dst.add(32).cast(), second);
                acc256 = _mm256_or_si256(acc256, _mm256_or_si256(first, second));
                src = src.add(64);
                dst = dst.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let v = _mm256_loadu_si256(src.cast());
                _mm256_storeu_si256(dst.cast(), v);
                acc256 = _mm256_or_si256(acc256, v);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        let mut acc128 = _mm_or_si128(
            _mm256_castsi256_si128(acc256),
            _mm256_extracti128_si256::<1>(acc256),
        );
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let v = _mm_loadu_si128(src.cast());
                _mm_storeu_si128(dst.cast(), v);
                acc128 = _mm_or_si128(acc128, v);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
        let folded = _mm_or_si128(acc128, _mm_shuffle_epi32::<0b01_00_11_10>(acc128));
        let folded = _mm_or_si128(folded, _mm_shuffle_epi32::<0b10_11_00_01>(folded));
        *alpha_or |= ((_mm_cvtsi128_si32(folded) as u32) >> 24) as u8;
    } else if force_opaque {
        let opaque256 = _mm256_set1_epi32(0xff00_0000_u32 as i32);
        let opaque128 = _mm_set1_epi32(0xff00_0000_u32 as i32);
        while remaining >= 16 {
            // SAFETY: 16 complete pixels (64 bytes) remain in both ranges.
            unsafe {
                let first = _mm256_or_si256(_mm256_loadu_si256(src.cast()), opaque256);
                let second = _mm256_or_si256(_mm256_loadu_si256(src.add(32).cast()), opaque256);
                _mm256_storeu_si256(dst.cast(), first);
                _mm256_storeu_si256(dst.add(32).cast(), second);
                src = src.add(64);
                dst = dst.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 complete pixels (32 bytes) remain in both ranges.
            unsafe {
                let v = _mm256_or_si256(_mm256_loadu_si256(src.cast()), opaque256);
                _mm256_storeu_si256(dst.cast(), v);
                src = src.add(32);
                dst = dst.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 complete pixels (16 bytes) remain in both ranges.
            unsafe {
                let v = _mm_or_si128(_mm_loadu_si128(src.cast()), opaque128);
                _mm_storeu_si128(dst.cast(), v);
                src = src.add(16);
                dst = dst.add(16);
            }
            remaining -= 4;
        }
    }

    *source = src;
    *destination = dst;
    remaining
}

/// Copy native-endian Wayland ABGR/XBGR8888 into owned RGBA storage.
///
/// # Safety
/// `source` must be readable and `destination` writable for `pixels * 4`
/// bytes, with no overlap. The destination may be uninitialized. Callers
/// remain responsible for the wl_shm access/SIGBUS guard and range checks.
pub(super) unsafe fn copy_shm_rgba8888(
    mut source: *const u8,
    mut destination: *mut u8,
    pixels: usize,
    force_opaque: bool,
    track_transparency: bool,
) -> bool {
    let empty = pixels == 0;
    #[cfg(target_endian = "little")]
    {
        if !force_opaque && !track_transparency {
            // SAFETY: on little-endian hosts, ABGR8888 is already RGBA8 in
            // memory; delegates to native copy (with streaming path for >=256 KiB).
            unsafe {
                copy_shm_native_8888(source, destination, pixels);
            }
            return false;
        }
    }
    let track_alpha = track_transparency && !force_opaque;
    let mut alpha_or = 0u8;

    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    let pixels = {
        let mut remaining = pixels;
        use std::arch::aarch64::{vdupq_n_u8, vgetq_lane_u8, vld1q_u8, vorrq_u8, vst1q_u8};
        let opaque = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        // SAFETY: local array holds 16 initialized bytes.
        let opaque = unsafe { vld1q_u8(opaque.as_ptr()) };
        if track_alpha {
            // SAFETY: AArch64 guarantees baseline NEON.
            let mut all_channels = unsafe { vdupq_n_u8(0) };
            while remaining >= 8 {
                // SAFETY: 8 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let first = vld1q_u8(source);
                    let second = vld1q_u8(source.add(16));
                    all_channels = vorrq_u8(all_channels, vorrq_u8(first, second));
                    vst1q_u8(destination, first);
                    vst1q_u8(destination.add(16), second);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: 4 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let v = vld1q_u8(source);
                    all_channels = vorrq_u8(all_channels, v);
                    vst1q_u8(destination, v);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
            // SAFETY: baseline NEON and compile-time lane indices within 0..16.
            alpha_or |= unsafe {
                vgetq_lane_u8::<3>(all_channels)
                    | vgetq_lane_u8::<7>(all_channels)
                    | vgetq_lane_u8::<11>(all_channels)
                    | vgetq_lane_u8::<15>(all_channels)
            };
        } else if force_opaque {
            while remaining >= 8 {
                // SAFETY: 8 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let first = vorrq_u8(vld1q_u8(source), opaque);
                    let second = vorrq_u8(vld1q_u8(source.add(16)), opaque);
                    vst1q_u8(destination, first);
                    vst1q_u8(destination.add(16), second);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: 4 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let v = vorrq_u8(vld1q_u8(source), opaque);
                    vst1q_u8(destination, v);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
        }
        remaining
    };

    #[cfg(target_arch = "x86_64")]
    let pixels = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 checked at runtime; caller validated non-overlapping ranges.
        unsafe {
            copy_shm_rgba8888_avx2(
                &mut source,
                &mut destination,
                pixels,
                force_opaque,
                track_alpha,
                &mut alpha_or,
            )
        }
    } else {
        let mut remaining = pixels;
        use std::arch::x86_64::{
            _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setzero_si128,
            _mm_shuffle_epi32, _mm_storeu_si128,
        };
        if track_alpha {
            // SAFETY: SSE2 is always available on x86_64.
            let mut acc = unsafe { _mm_setzero_si128() };
            while remaining >= 8 {
                // SAFETY: 8 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let first = _mm_loadu_si128(source.cast());
                    let second = _mm_loadu_si128(source.add(16).cast());
                    _mm_storeu_si128(destination.cast(), first);
                    _mm_storeu_si128(destination.add(16).cast(), second);
                    acc = _mm_or_si128(acc, _mm_or_si128(first, second));
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: 4 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let v = _mm_loadu_si128(source.cast());
                    _mm_storeu_si128(destination.cast(), v);
                    acc = _mm_or_si128(acc, v);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
            // SAFETY: SSE2 is always available on x86_64.
            let lanes = unsafe {
                let folded = _mm_or_si128(acc, _mm_shuffle_epi32::<0b01_00_11_10>(acc));
                let folded = _mm_or_si128(folded, _mm_shuffle_epi32::<0b10_11_00_01>(folded));
                _mm_cvtsi128_si32(folded) as u32
            };
            alpha_or |= (lanes >> 24) as u8;
        } else if force_opaque {
            // SAFETY: SSE2 is always available on x86_64.
            let opaque = unsafe { _mm_set1_epi32(0xff00_0000_u32 as i32) };
            while remaining >= 8 {
                // SAFETY: 8 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let first = _mm_or_si128(_mm_loadu_si128(source.cast()), opaque);
                    let second = _mm_or_si128(_mm_loadu_si128(source.add(16).cast()), opaque);
                    _mm_storeu_si128(destination.cast(), first);
                    _mm_storeu_si128(destination.add(16).cast(), second);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: 4 complete pixels remain in both non-overlapping ranges.
                unsafe {
                    let v = _mm_or_si128(_mm_loadu_si128(source.cast()), opaque);
                    _mm_storeu_si128(destination.cast(), v);
                    source = source.add(16);
                    destination = destination.add(16);
                }
                remaining -= 4;
            }
        }
        remaining
    };

    if track_alpha {
        for _ in 0..pixels {
            // SAFETY: one complete pixel remains. Wayland ABGR8888 stores R in
            // the low byte and A in the high byte of the native-endian u32.
            unsafe {
                let value = source.cast::<u32>().read_unaligned();
                destination.add(0).write((value & 0xff) as u8);
                destination.add(1).write(((value >> 8) & 0xff) as u8);
                destination.add(2).write(((value >> 16) & 0xff) as u8);
                let alpha = (value >> 24) as u8;
                destination.add(3).write(alpha);
                alpha_or |= alpha;
                source = source.add(4);
                destination = destination.add(4);
            }
        }
    } else {
        for _ in 0..pixels {
            // SAFETY: one complete pixel remains.
            unsafe {
                let value = source.cast::<u32>().read_unaligned();
                destination.add(0).write((value & 0xff) as u8);
                destination.add(1).write(((value >> 8) & 0xff) as u8);
                destination.add(2).write(((value >> 16) & 0xff) as u8);
                let alpha = if force_opaque {
                    255
                } else {
                    (value >> 24) as u8
                };
                destination.add(3).write(alpha);
                source = source.add(4);
                destination = destination.add(4);
            }
        }
    }
    if !track_transparency {
        false
    } else if force_opaque {
        empty
    } else {
        alpha_or == 0
    }
}

#[cfg(test)]
mod tests {
    use super::{copy_shm_8888, copy_shm_native_8888, copy_shm_rgba8888};

    #[test]
    fn transparency_summary_uses_alpha_only_and_includes_every_vector_tail() {
        for pixels in 1..130 {
            let mut source = vec![0u8; pixels * 4];
            let mut destination = vec![0u8; pixels * 4];
            for rgba in source.chunks_exact_mut(4) {
                rgba[..3].copy_from_slice(&[71, 83, 29]);
            }
            // SAFETY: equal-sized non-overlapping buffers.
            assert!(unsafe {
                copy_shm_8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    true,
                )
            });
            // SAFETY: equal-sized non-overlapping buffers.
            assert!(!unsafe {
                copy_shm_8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    false,
                )
            });
            // SAFETY: equal-sized non-overlapping buffers.
            assert!(!unsafe {
                copy_shm_8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    true,
                    true,
                )
            });
            for index in 0..pixels {
                source[index * 4 + 3] = 1;
                // SAFETY: equal-sized non-overlapping buffers.
                assert!(!unsafe {
                    copy_shm_8888(
                        source.as_ptr(),
                        destination.as_mut_ptr(),
                        pixels,
                        false,
                        true,
                    )
                });
                source[index * 4 + 3] = 0;
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exact_row_access_at_guard_pages() {
        use std::ffi::c_void;
        unsafe extern "C" {
            fn mmap(
                address: *mut c_void,
                len: usize,
                protection: i32,
                flags: i32,
                fd: i32,
                offset: isize,
            ) -> *mut c_void;
            fn mprotect(address: *mut c_void, len: usize, protection: i32) -> i32;
            fn munmap(address: *mut c_void, len: usize) -> i32;
        }
        // A multiple of all supported Linux base-page sizes on these targets.
        const REGION: usize = 65536;
        // SAFETY: two independent anonymous mappings; the second half of each
        // mapping is inaccessible. Any vector overread/overwrite faults here.
        unsafe {
            let source = mmap(std::ptr::null_mut(), REGION * 2, 3, 0x22, -1, 0).cast::<u8>();
            let destination = mmap(std::ptr::null_mut(), REGION * 2, 3, 0x22, -1, 0).cast::<u8>();
            assert_ne!(source as usize, usize::MAX);
            assert_ne!(destination as usize, usize::MAX);
            assert_eq!(mprotect(source.add(REGION).cast(), REGION, 0), 0);
            assert_eq!(mprotect(destination.add(REGION).cast(), REGION, 0), 0);
            for pixels in 0..130 {
                let source_row = source.add(REGION - pixels * 4);
                let destination_row = destination.add(REGION - pixels * 4);
                source_row.write_bytes(0xba, pixels * 4);
                for opaque in [false, true] {
                    for track in [false, true] {
                        copy_shm_8888(source_row, destination_row, pixels, opaque, track);
                        for index in 0..pixels * 4 {
                            assert_eq!(
                                destination_row.add(index).read(),
                                if opaque && index % 4 == 3 { 255 } else { 0xba }
                            );
                        }
                        copy_shm_rgba8888(source_row, destination_row, pixels, opaque, track);
                        for index in 0..pixels * 4 {
                            assert_eq!(
                                destination_row.add(index).read(),
                                if opaque && index % 4 == 3 { 255 } else { 0xba }
                            );
                        }
                    }
                }
            }
            assert_eq!(munmap(source.cast(), REGION * 2), 0);
            assert_eq!(munmap(destination.cast(), REGION * 2), 0);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn streaming_native_copy_respects_guard_pages_and_alignments() {
        use std::ffi::c_void;
        unsafe extern "C" {
            fn mmap(
                address: *mut c_void,
                len: usize,
                protection: i32,
                flags: i32,
                fd: i32,
                offset: isize,
            ) -> *mut c_void;
            fn mprotect(address: *mut c_void, len: usize, protection: i32) -> i32;
            fn munmap(address: *mut c_void, len: usize) -> i32;
        }
        // 512 KiB readable/writable + 64 KiB inaccessible guard page.
        const REGION: usize = 512 * 1024;
        const GUARD: usize = 65536;
        // SAFETY: two independent mappings with inaccessible guard tail pages.
        unsafe {
            let source = mmap(std::ptr::null_mut(), REGION + GUARD, 3, 0x22, -1, 0).cast::<u8>();
            let destination =
                mmap(std::ptr::null_mut(), REGION + GUARD, 3, 0x22, -1, 0).cast::<u8>();
            assert_ne!(source as usize, usize::MAX);
            assert_ne!(destination as usize, usize::MAX);
            assert_eq!(mprotect(source.add(REGION).cast(), GUARD, 0), 0);
            assert_eq!(mprotect(destination.add(REGION).cast(), GUARD, 0), 0);

            for extra_pixels in [0usize, 1, 3, 7, 15, 17, 31, 33] {
                let pixels = 65536 + extra_pixels; // >= 256 KiB -> streaming path
                let bytes = pixels * 4;
                let src_ptr = source.add(REGION - bytes);
                let dst_ptr = destination.add(REGION - bytes);
                for i in 0..bytes {
                    src_ptr.add(i).write((i.wrapping_mul(29) ^ 0x5c) as u8);
                    dst_ptr.add(i).write(0xaa);
                }
                copy_shm_native_8888(src_ptr, dst_ptr, pixels);
                for i in 0..bytes {
                    assert_eq!(
                        dst_ptr.add(i).read(),
                        src_ptr.add(i).read(),
                        "mismatch at byte {i} for pixels={pixels}"
                    );
                }
            }

            assert_eq!(munmap(source.cast(), REGION + GUARD), 0);
            assert_eq!(munmap(destination.cast(), REGION + GUARD), 0);
        }
    }

    #[test]
    fn streaming_native_copy_handles_unaligned_src_and_dst_above_threshold() {
        let pixels = 65536 + 19; // 262,220 bytes (> 256 KiB, non-multiple of 64)
        let bytes = pixels * 4;
        let mut source = vec![0xeeu8; bytes + 128];
        for (i, byte) in source.iter_mut().enumerate() {
            *byte = (i.wrapping_mul(73) ^ (i >> 5)) as u8;
        }
        for src_off in [0usize, 1, 4, 13, 31, 32, 47, 63] {
            for dst_off in [0usize, 1, 4, 15, 28, 31, 32, 60, 63] {
                let mut destination = vec![0x5au8; bytes + 128];
                // SAFETY: non-overlapping slices within allocated vectors.
                unsafe {
                    copy_shm_native_8888(
                        source.as_ptr().add(src_off),
                        destination.as_mut_ptr().add(dst_off),
                        pixels,
                    );
                }
                assert!(destination[..dst_off].iter().all(|&b| b == 0x5a));
                assert_eq!(
                    &destination[dst_off..dst_off + bytes],
                    &source[src_off..src_off + bytes],
                    "src_off={src_off} dst_off={dst_off}"
                );
                assert!(destination[dst_off + bytes..].iter().all(|&b| b == 0x5a));
            }
        }
    }

    #[test]
    fn all_vector_tails_alignments_and_alpha_values_match_numeric_argb() {
        for pixels in 0..130 {
            for source_alignment in 0..16 {
                for destination_alignment in 0..16 {
                    let mut source = vec![0xa5; source_alignment + pixels * 4 + 16];
                    let mut expected = Vec::new();
                    for pixel in 0..pixels {
                        let argb = (pixel as u32).wrapping_mul(0x9e3779b9) ^ 0x30579bc1;
                        source[source_alignment + pixel * 4..source_alignment + pixel * 4 + 4]
                            .copy_from_slice(&argb.to_ne_bytes());
                        expected.extend_from_slice(&[
                            (argb >> 16) as u8,
                            (argb >> 8) as u8,
                            argb as u8,
                            (argb >> 24) as u8,
                        ]);
                    }
                    for opaque in [false, true] {
                        for track in [false, true] {
                            let mut destination =
                                vec![0x5a; destination_alignment + pixels * 4 + 16];
                            // SAFETY: both row ranges are allocated and do not overlap.
                            unsafe {
                                copy_shm_8888(
                                    source.as_ptr().add(source_alignment),
                                    destination.as_mut_ptr().add(destination_alignment),
                                    pixels,
                                    opaque,
                                    track,
                                );
                            }
                            for (index, actual) in destination.iter().enumerate() {
                                let expected = if index >= destination_alignment
                                    && index < destination_alignment + pixels * 4
                                {
                                    let offset = index - destination_alignment;
                                    if opaque && offset % 4 == 3 {
                                        255
                                    } else {
                                        expected[offset]
                                    }
                                } else {
                                    0x5a
                                };
                                assert_eq!(
                                    *actual, expected,
                                    "pixels={pixels} src={source_alignment} dst={destination_alignment} opaque={opaque} track={track} byte={index}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rgba8888_copy_preserves_channels_and_tracks_transparency_only_when_requested() {
        for pixels in [0usize, 1, 3, 4, 7, 8, 15, 16, 19, 33, 65] {
            let mut source = vec![0u8; pixels * 4];
            for (index, px) in source.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *px = [index as u8, (index * 3) as u8, (index * 7) as u8, 0];
            }
            let mut destination = vec![0xffu8; pixels * 4];
            // SAFETY: equal-sized non-overlapping buffers.
            assert!(!unsafe {
                copy_shm_rgba8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    false,
                )
            });
            assert_eq!(destination, source);
            // SAFETY: equal-sized non-overlapping buffers.
            assert!(unsafe {
                copy_shm_rgba8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    true,
                )
            });
            if pixels > 0 {
                source[(pixels - 1) * 4 + 3] = 1;
                // SAFETY: equal-sized non-overlapping buffers.
                assert!(!unsafe {
                    copy_shm_rgba8888(
                        source.as_ptr(),
                        destination.as_mut_ptr(),
                        pixels,
                        false,
                        true,
                    )
                });
                source[(pixels - 1) * 4 + 3] = 0;
            }
            // SAFETY: equal-sized non-overlapping buffers.
            let opaque_result = unsafe {
                copy_shm_rgba8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    true,
                    true,
                )
            };
            assert_eq!(opaque_result, pixels == 0);
            for (index, px) in destination.as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(px, &[index as u8, (index * 3) as u8, (index * 7) as u8, 255]);
            }
        }
    }

    #[test]
    fn padded_rows_ignore_padding_and_preserve_source() {
        let width = 13;
        let stride = width * 4 + 19;
        let height = 7;
        let source: Vec<u8> = (0..stride * height).map(|n| (n * 37) as u8).collect();
        let before = source.clone();
        let mut destination = vec![0; width * height * 4];
        for row in 0..height {
            // SAFETY: each source row and packed destination row fit exactly.
            unsafe {
                copy_shm_8888(
                    source.as_ptr().add(row * stride),
                    destination.as_mut_ptr().add(row * width * 4),
                    width,
                    false,
                    false,
                );
            }
            for pixel in 0..width {
                let index = row * stride + pixel * 4;
                let value = u32::from_ne_bytes(source[index..index + 4].try_into().unwrap());
                assert_eq!(
                    &destination[(row * width + pixel) * 4..(row * width + pixel + 1) * 4],
                    &[
                        (value >> 16) as u8,
                        (value >> 8) as u8,
                        value as u8,
                        (value >> 24) as u8
                    ]
                );
            }
        }
        assert_eq!(source, before);
    }
}
