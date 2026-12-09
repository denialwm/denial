//! Copy native-endian Wayland ARGB/XRGB/ABGR/XBGR8888 into owned RGBA storage.
//!
//! Read SHM through raw pointers: another process may write it concurrently,
//! so it must never be borrowed as a Rust slice. No reads exceed one row.

/// Copy 4-byte-per-pixel native Wayland 8888 pixels without CPU channel
/// swizzling or alpha rewriting.
///
/// On little-endian hosts (x86_64, aarch64), Wayland `ARGB8888`/`XRGB8888`
/// pixels are already laid out as `[B, G, R, A/X]` (`VK_FORMAT_B8G8R8A8_UNORM`)
/// and `ABGR8888`/`XBGR8888` as `[R, G, B, A/X]` (`VK_FORMAT_R8G8B8A8_UNORM`),
/// so this reduces to a single raw-pointer `copy_nonoverlapping`.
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
        // SAFETY: raw pointer copy avoids borrowing concurrently writable SHM
        // as a Rust slice; caller validated non-overlapping `pixels * 4` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(source, destination, pixels * 4);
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
            vdupq_n_u8, vgetq_lane_u8, vld1q_u8, vorrq_u8, vqtbl1q_u8, vst1q_u8,
        };
        // AArch64's baseline SIMD handles four pixels without alignment
        // requirements. XRGB's undefined alpha byte must become 0xff.
        let shuffle = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
        let opaque = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        // SAFETY: both local arrays contain sixteen initialized bytes.
        let (shuffle, opaque) = unsafe { (vld1q_u8(shuffle.as_ptr()), vld1q_u8(opaque.as_ptr())) };
        if track_alpha {
            // SAFETY: AArch64 guarantees baseline NEON for this target.
            let mut all_channels = unsafe { vdupq_n_u8(0) };
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                // Unaligned vector accesses are supported; no padding is read.
                unsafe {
                    let converted = vqtbl1q_u8(vld1q_u8(source), shuffle);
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
        } else {
            while remaining >= 8 {
                // SAFETY: eight complete pixels remain inside the caller's row.
                unsafe {
                    let first = vqtbl1q_u8(vld1q_u8(source), shuffle);
                    let second = vqtbl1q_u8(vld1q_u8(source.add(16)), shuffle);
                    let (first, second) = if force_opaque {
                        (vorrq_u8(first, opaque), vorrq_u8(second, opaque))
                    } else {
                        (first, second)
                    };
                    vst1q_u8(destination, first);
                    vst1q_u8(destination.add(16), second);
                    source = source.add(32);
                    destination = destination.add(32);
                }
                remaining -= 8;
            }
            while remaining >= 4 {
                // SAFETY: four complete pixels remain inside the caller's row.
                unsafe {
                    let converted = vqtbl1q_u8(vld1q_u8(source), shuffle);
                    let converted = if force_opaque {
                        vorrq_u8(converted, opaque)
                    } else {
                        converted
                    };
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
    let pixels = {
        let mut remaining = pixels;
        use std::arch::x86_64::{
            __m128i, _mm_and_si128, _mm_cvtsi128_si32, _mm_loadu_si128, _mm_or_si128,
            _mm_set1_epi32, _mm_setzero_si128, _mm_shuffle_epi32, _mm_slli_epi32, _mm_srli_epi32,
            _mm_storeu_si128,
        };
        // SSE2 is part of the x86_64 baseline: no runtime detection. Each
        // 32-bit lane is one native ARGB value; swap R and B, keep G and A.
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
                // Unaligned loads and stores; no padding is read.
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
                // Unaligned loads and stores; no padding is read.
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
            // memory; raw pointer copy avoids borrowing concurrently writable
            // SHM as a Rust slice.
            unsafe {
                std::ptr::copy_nonoverlapping(source, destination, pixels * 4);
            }
            return false;
        }
    }
    let track_alpha = track_transparency && !force_opaque;
    let mut alpha_or = 0u8;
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
    use super::{copy_shm_8888, copy_shm_rgba8888};

    #[test]
    fn transparency_summary_uses_alpha_only_and_includes_every_vector_tail() {
        for pixels in 1..130 {
            let mut source = vec![0u8; pixels * 4];
            let mut destination = vec![0u8; pixels * 4];
            for rgba in source.chunks_exact_mut(4) {
                rgba[..3].copy_from_slice(&[71, 83, 29]);
            }
            assert!(unsafe {
                copy_shm_8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    true,
                )
            });
            assert!(!unsafe {
                copy_shm_8888(
                    source.as_ptr(),
                    destination.as_mut_ptr(),
                    pixels,
                    false,
                    false,
                )
            });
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
                    }
                }
            }
            assert_eq!(munmap(source.cast(), REGION * 2), 0);
            assert_eq!(munmap(destination.cast(), REGION * 2), 0);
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
        let pixels = 19;
        let mut source = vec![0u8; pixels * 4];
        for (index, px) in source.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[index as u8, (index * 3) as u8, (index * 7) as u8, 0]);
        }
        let mut destination = vec![0xffu8; pixels * 4];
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
        assert!(unsafe {
            copy_shm_rgba8888(
                source.as_ptr(),
                destination.as_mut_ptr(),
                pixels,
                false,
                true,
            )
        });
        assert!(!unsafe {
            copy_shm_rgba8888(
                source.as_ptr(),
                destination.as_mut_ptr(),
                pixels,
                true,
                true,
            )
        });
        for (index, px) in destination.chunks_exact(4).enumerate() {
            assert_eq!(px, &[index as u8, (index * 3) as u8, (index * 7) as u8, 255]);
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
