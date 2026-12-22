//! Client buffers as the renderers sample them: SHM snapshots, dmabufs and
//! the guards that hold them, and what changed between their generations.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use smithay::backend::allocator::Buffer as _;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::utils::Buffer as RendererBufferGuard;
use tracing::warn;

use crate::mapped_shm::{MappedShmPool, MappedShmStorage, PendingMappedShm};
use crate::native_window_pool::NativeWindowStorage;

pub const MAX_RECYCLED_SHM_BUFFERS: usize = 8;
pub const MAX_RECYCLED_SHM_BYTES: usize = 64 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct ShmSnapshotPoolState {
    buffers: Vec<Vec<u8>>,
    retained_bytes: usize,
}

pub struct ShmSnapshotPool {
    state: Mutex<ShmSnapshotPoolState>,
    mapped: Option<Arc<MappedShmPool>>,
}

impl ShmSnapshotPool {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ShmSnapshotPoolState {
                buffers: Vec::with_capacity(MAX_RECYCLED_SHM_BUFFERS),
                retained_bytes: 0,
            }),
            mapped: None,
        }
    }

    pub fn new_for_device(device: smithay::backend::drm::DrmDeviceFd) -> Self {
        let mut pool = Self::new();
        match MappedShmPool::new(device) {
            Ok(mapped) => pool.mapped = Some(Arc::new(mapped)),
            Err(error) => warn!(%error, "mapped SHM GBM initialization unavailable"),
        }
        pool
    }

    pub fn enable_mapped(
        &self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    ) {
        if let Some(pool) = &self.mapped {
            pool.enable(renderer);
        }
    }

    pub fn acquire_mapped(&self, width: u32, height: u32) -> Option<PendingMappedShm> {
        self.mapped.as_ref()?.acquire(width, height)
    }

    pub fn disable_mapped(&self, error: &std::io::Error) {
        if let Some(pool) = &self.mapped {
            pool.disable(error);
        }
    }

    pub fn acquire(&self, desired_len: usize) -> Vec<u8> {
        let mut state = lock(&self.state);
        let candidate = state
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, buffer)| buffer.capacity() >= desired_len)
            .min_by_key(|(_, buffer)| buffer.capacity())
            .map(|(index, _)| index);
        let Some(index) = candidate else {
            return Vec::new();
        };
        let mut buffer = state.buffers.swap_remove(index);
        state.retained_bytes = state.retained_bytes.saturating_sub(buffer.capacity());
        buffer.clear();
        buffer
    }

    pub fn recycle(&self, mut buffer: Vec<u8>) {
        buffer.clear();
        let retained = buffer.capacity();
        if retained == 0 || retained > MAX_RECYCLED_SHM_BYTES {
            return;
        }
        let mut state = lock(&self.state);
        let Some(next_retained) = state.retained_bytes.checked_add(retained) else {
            return;
        };
        if state.buffers.len() >= MAX_RECYCLED_SHM_BUFFERS || next_retained > MAX_RECYCLED_SHM_BYTES
        {
            return;
        }
        state.buffers.push(buffer);
        state.retained_bytes = next_retained;
    }
}

/// Pixel byte layout of a CPU-backed `ShmTextureFrame`.
///
/// Preserving the native Wayland `wl_shm` byte order avoids a full-frame CPU
/// BGRA->RGBA swizzle and XRGB/XBGR alpha-fill loop on the Stagecraft Vulkan
/// path (`VK_FORMAT_B8G8R8A8_UNORM` + `ComponentSwizzle::ONE` on alpha).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ShmPixelFormat {
    /// Four bytes per pixel in memory order `[R, G, B, A]`.
    #[default]
    Rgba8,
    /// Four bytes per pixel in memory order `[R, G, B, X]`, sampled with alpha 1.0.
    Rgbx8,
    /// Four bytes per pixel in memory order `[B, G, R, A]`.
    Bgra8,
    /// Four bytes per pixel in memory order `[B, G, R, X]`, sampled with alpha 1.0.
    Bgrx8,
}

impl ShmPixelFormat {
    pub const fn is_opaque(self) -> bool {
        matches!(self, Self::Rgbx8 | Self::Bgrx8)
    }

    pub const fn is_bgra(self) -> bool {
        matches!(self, Self::Bgra8 | Self::Bgrx8)
    }
}

/// Convert tightly packed `src` pixels in `format` into tightly packed RGBA8
/// inside `dst`. Both slices must have the same length (a multiple of 4).
///
/// Uses 128-bit/256-bit SIMD burst stores (and 32-bit word tail stores) so
/// callers writing directly into Write-Combining Vulkan staging memory
/// (`staging.mapped`) never issue byte-at-a-time stores.
pub fn copy_shm_as_rgba8(src: &[u8], dst: &mut [u8], format: ShmPixelFormat) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    let len = src.len().min(dst.len()) & !3;
    if len == 0 {
        return;
    }
    if format == ShmPixelFormat::Rgba8 {
        dst[..len].copy_from_slice(&src[..len]);
        return;
    }
    let swap_rb = format.is_bgra();
    let force_opaque = format.is_opaque();
    let mut s = src.as_ptr();
    let mut d = dst.as_mut_ptr();
    let mut pixels = len / 4;

    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        use std::arch::aarch64::{
            vbslq_u8, vdupq_n_u32, vld1q_u8, vorrq_u8, vreinterpretq_u8_u16, vreinterpretq_u8_u32,
            vreinterpretq_u16_u8, vrev32q_u16, vst1q_u8,
        };
        // Swap R and B inside [B, G, R, A] using rev32.8h ([R, A, B, G]) + bsl
        // with mask [0x00, 0xff, 0x00, 0xff]. Unlike vqtbl1q_u8 (tbl), both
        // rev32 and bsl run at full SIMD throughput on narrow in-order cores
        // (Cortex-A520) and out-of-order cores (Cortex-A720) alike.
        // SAFETY: AArch64 guarantees baseline NEON.
        let (keep_ga, opaque) = unsafe {
            (
                vreinterpretq_u8_u32(vdupq_n_u32(0xff00_ff00)),
                vreinterpretq_u8_u32(vdupq_n_u32(0xff00_0000)),
            )
        };
        if swap_rb && !force_opaque {
            while pixels >= 16 {
                // SAFETY: 16 pixels (64 bytes) remain in both non-overlapping slices.
                unsafe {
                    let a0 = vld1q_u8(s);
                    let a1 = vld1q_u8(s.add(16));
                    let a2 = vld1q_u8(s.add(32));
                    let a3 = vld1q_u8(s.add(48));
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
                    vst1q_u8(d, r0);
                    vst1q_u8(d.add(16), r1);
                    vst1q_u8(d.add(32), r2);
                    vst1q_u8(d.add(48), r3);
                    s = s.add(64);
                    d = d.add(64);
                }
                pixels -= 16;
            }
            while pixels >= 4 {
                // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
                unsafe {
                    let a = vld1q_u8(s);
                    let r = vbslq_u8(
                        keep_ga,
                        a,
                        vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a))),
                    );
                    vst1q_u8(d, r);
                    s = s.add(16);
                    d = d.add(16);
                }
                pixels -= 4;
            }
        } else if swap_rb {
            while pixels >= 16 {
                // SAFETY: 16 pixels (64 bytes) remain in both non-overlapping slices.
                unsafe {
                    let a0 = vld1q_u8(s);
                    let a1 = vld1q_u8(s.add(16));
                    let a2 = vld1q_u8(s.add(32));
                    let a3 = vld1q_u8(s.add(48));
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
                    vst1q_u8(d, r0);
                    vst1q_u8(d.add(16), r1);
                    vst1q_u8(d.add(32), r2);
                    vst1q_u8(d.add(48), r3);
                    s = s.add(64);
                    d = d.add(64);
                }
                pixels -= 16;
            }
            while pixels >= 4 {
                // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
                unsafe {
                    let a = vld1q_u8(s);
                    let r = vorrq_u8(
                        vbslq_u8(
                            keep_ga,
                            a,
                            vreinterpretq_u8_u16(vrev32q_u16(vreinterpretq_u16_u8(a))),
                        ),
                        opaque,
                    );
                    vst1q_u8(d, r);
                    s = s.add(16);
                    d = d.add(16);
                }
                pixels -= 4;
            }
        } else {
            // Rgbx8: preserve RGB, force alpha = 0xff in 128-bit bursts.
            while pixels >= 16 {
                // SAFETY: 16 pixels (64 bytes) remain in both non-overlapping slices.
                unsafe {
                    let v0 = vorrq_u8(vld1q_u8(s), opaque);
                    let v1 = vorrq_u8(vld1q_u8(s.add(16)), opaque);
                    let v2 = vorrq_u8(vld1q_u8(s.add(32)), opaque);
                    let v3 = vorrq_u8(vld1q_u8(s.add(48)), opaque);
                    vst1q_u8(d, v0);
                    vst1q_u8(d.add(16), v1);
                    vst1q_u8(d.add(32), v2);
                    vst1q_u8(d.add(48), v3);
                    s = s.add(64);
                    d = d.add(64);
                }
                pixels -= 16;
            }
            while pixels >= 4 {
                // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
                unsafe {
                    let v = vorrq_u8(vld1q_u8(s), opaque);
                    vst1q_u8(d, v);
                    s = s.add(16);
                    d = d.add(16);
                }
                pixels -= 4;
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 checked at runtime; `s` and `d` cover `pixels * 4` bytes.
            pixels = unsafe { copy_shm_as_rgba8_avx2(&mut s, &mut d, pixels, swap_rb, force_opaque) };
        } else if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 checked at runtime; `s` and `d` cover `pixels * 4` bytes.
            pixels =
                unsafe { copy_shm_as_rgba8_ssse3(&mut s, &mut d, pixels, swap_rb, force_opaque) };
        } else {
            // SAFETY: SSE2 is baseline on x86_64; `s` and `d` cover `pixels * 4` bytes.
            pixels =
                unsafe { copy_shm_as_rgba8_sse2(&mut s, &mut d, pixels, swap_rb, force_opaque) };
        }
    }

    // 32-bit word tail (never byte-at-a-time into WC staging memory).
    for _ in 0..pixels {
        // SAFETY: one 4-byte pixel remains in both `s` and `d`.
        unsafe {
            let px = s.cast::<[u8; 4]>().read_unaligned();
            let out = match format {
                ShmPixelFormat::Rgba8 => px,
                ShmPixelFormat::Rgbx8 => [px[0], px[1], px[2], 255],
                ShmPixelFormat::Bgra8 => [px[2], px[1], px[0], px[3]],
                ShmPixelFormat::Bgrx8 => [px[2], px[1], px[0], 255],
            };
            d.cast::<u32>().write_unaligned(u32::from_ne_bytes(out));
            s = s.add(4);
            d = d.add(4);
        }
    }
}

/// AVX2 256-bit WC-burst RGBA8 conversion.
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("avx2")`. `src` and `dst` must
/// cover `remaining * 4` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_shm_as_rgba8_avx2(
    src: &mut *const u8,
    dst: &mut *mut u8,
    mut remaining: usize,
    swap_rb: bool,
    force_opaque: bool,
) -> usize {
    use std::arch::x86_64::{
        _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_storeu_si256,
    };
    let mut s = *src;
    let mut d = *dst;
    let opaque256 = _mm256_set1_epi32(0xff00_0000_u32 as i32);
    let opaque128 = _mm_set1_epi32(0xff00_0000_u32 as i32);

    if swap_rb {
        let shuf256 = _mm256_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, // lane 0
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, // lane 1
        );
        let shuf128 = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
        while remaining >= 16 {
            // SAFETY: 16 pixels (64 bytes) remain in both non-overlapping slices.
            unsafe {
                let mut v0 = _mm256_shuffle_epi8(_mm256_loadu_si256(s.cast()), shuf256);
                let mut v1 = _mm256_shuffle_epi8(_mm256_loadu_si256(s.add(32).cast()), shuf256);
                if force_opaque {
                    v0 = _mm256_or_si256(v0, opaque256);
                    v1 = _mm256_or_si256(v1, opaque256);
                }
                _mm256_storeu_si256(d.cast(), v0);
                _mm256_storeu_si256(d.add(32).cast(), v1);
                s = s.add(64);
                d = d.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 pixels (32 bytes) remain in both non-overlapping slices.
            unsafe {
                let mut v = _mm256_shuffle_epi8(_mm256_loadu_si256(s.cast()), shuf256);
                if force_opaque {
                    v = _mm256_or_si256(v, opaque256);
                }
                _mm256_storeu_si256(d.cast(), v);
                s = s.add(32);
                d = d.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let mut v = _mm_shuffle_epi8(_mm_loadu_si128(s.cast()), shuf128);
                if force_opaque {
                    v = _mm_or_si128(v, opaque128);
                }
                _mm_storeu_si128(d.cast(), v);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    } else {
        while remaining >= 16 {
            // SAFETY: 16 pixels (64 bytes) remain in both non-overlapping slices.
            unsafe {
                let v0 = _mm256_or_si256(_mm256_loadu_si256(s.cast()), opaque256);
                let v1 = _mm256_or_si256(_mm256_loadu_si256(s.add(32).cast()), opaque256);
                _mm256_storeu_si256(d.cast(), v0);
                _mm256_storeu_si256(d.add(32).cast(), v1);
                s = s.add(64);
                d = d.add(64);
            }
            remaining -= 16;
        }
        while remaining >= 8 {
            // SAFETY: 8 pixels (32 bytes) remain in both non-overlapping slices.
            unsafe {
                let v = _mm256_or_si256(_mm256_loadu_si256(s.cast()), opaque256);
                _mm256_storeu_si256(d.cast(), v);
                s = s.add(32);
                d = d.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let v = _mm_or_si128(_mm_loadu_si128(s.cast()), opaque128);
                _mm_storeu_si128(d.cast(), v);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    }

    *src = s;
    *dst = d;
    remaining
}

/// SSSE3 128-bit WC-burst RGBA8 conversion.
///
/// # Safety
/// Caller must verify `is_x86_feature_detected!("ssse3")`. `src` and `dst` must
/// cover `remaining * 4` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn copy_shm_as_rgba8_ssse3(
    src: &mut *const u8,
    dst: &mut *mut u8,
    mut remaining: usize,
    swap_rb: bool,
    force_opaque: bool,
) -> usize {
    use std::arch::x86_64::{
        _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128,
    };
    let mut s = *src;
    let mut d = *dst;
    let opaque = _mm_set1_epi32(0xff00_0000_u32 as i32);

    if swap_rb {
        let shuf = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
        while remaining >= 8 {
            // SAFETY: 8 pixels (32 bytes) remain in both non-overlapping slices.
            unsafe {
                let mut v0 = _mm_shuffle_epi8(_mm_loadu_si128(s.cast()), shuf);
                let mut v1 = _mm_shuffle_epi8(_mm_loadu_si128(s.add(16).cast()), shuf);
                if force_opaque {
                    v0 = _mm_or_si128(v0, opaque);
                    v1 = _mm_or_si128(v1, opaque);
                }
                _mm_storeu_si128(d.cast(), v0);
                _mm_storeu_si128(d.add(16).cast(), v1);
                s = s.add(32);
                d = d.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let mut v = _mm_shuffle_epi8(_mm_loadu_si128(s.cast()), shuf);
                if force_opaque {
                    v = _mm_or_si128(v, opaque);
                }
                _mm_storeu_si128(d.cast(), v);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    } else {
        while remaining >= 8 {
            // SAFETY: 8 pixels (32 bytes) remain in both non-overlapping slices.
            unsafe {
                let v0 = _mm_or_si128(_mm_loadu_si128(s.cast()), opaque);
                let v1 = _mm_or_si128(_mm_loadu_si128(s.add(16).cast()), opaque);
                _mm_storeu_si128(d.cast(), v0);
                _mm_storeu_si128(d.add(16).cast(), v1);
                s = s.add(32);
                d = d.add(32);
            }
            remaining -= 8;
        }
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let v = _mm_or_si128(_mm_loadu_si128(s.cast()), opaque);
                _mm_storeu_si128(d.cast(), v);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    }

    *src = s;
    *dst = d;
    remaining
}

/// SSE2 128-bit WC-burst RGBA8 conversion fallback.
///
/// # Safety
/// SSE2 is baseline on x86_64. `src` and `dst` must cover `remaining * 4`
/// non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
unsafe fn copy_shm_as_rgba8_sse2(
    src: &mut *const u8,
    dst: &mut *mut u8,
    mut remaining: usize,
    swap_rb: bool,
    force_opaque: bool,
) -> usize {
    use std::arch::x86_64::{
        _mm_and_si128, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_slli_epi32,
        _mm_srli_epi32, _mm_storeu_si128,
    };
    let mut s = *src;
    let mut d = *dst;
    // SAFETY: SSE2 is always available on x86_64.
    let (ga, low, opaque) = unsafe {
        (
            _mm_set1_epi32(0xff00_ff00_u32 as i32),
            _mm_set1_epi32(0xff),
            _mm_set1_epi32(if force_opaque {
                0xff00_0000_u32 as i32
            } else {
                0
            }),
        )
    };
    if swap_rb {
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let v = _mm_loadu_si128(s.cast());
                let kept = _mm_and_si128(v, ga);
                let red = _mm_and_si128(_mm_srli_epi32::<16>(v), low);
                let blue = _mm_slli_epi32::<16>(_mm_and_si128(v, low));
                let out = _mm_or_si128(_mm_or_si128(kept, opaque), _mm_or_si128(red, blue));
                _mm_storeu_si128(d.cast(), out);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    } else {
        while remaining >= 4 {
            // SAFETY: 4 pixels (16 bytes) remain in both non-overlapping slices.
            unsafe {
                let out = _mm_or_si128(_mm_loadu_si128(s.cast()), opaque);
                _mm_storeu_si128(d.cast(), out);
                s = s.add(16);
                d = d.add(16);
            }
            remaining -= 4;
        }
    }
    *src = s;
    *dst = d;
    remaining
}

pub fn convert_shm_to_rgba8(src: &[u8], format: ShmPixelFormat) -> Vec<u8> {
    let mut out = vec![0u8; src.len()];
    copy_shm_as_rgba8(src, &mut out, format);
    out
}

pub struct ShmPixelStorage {
    pub pixels: Option<Vec<u8>>,
    pub pool: Weak<ShmSnapshotPool>,
    pub mapped: Option<Arc<MappedShmStorage>>,
    pub fully_transparent: bool,
    pub format: ShmPixelFormat,
    /// Lazy RGBA8 conversion populated only when a legacy RGBA8 consumer
    /// (GLES fallback or hardware cursor sampler) calls `pixels()` on a
    /// non-RGBA8 frame. Untouched on the Stagecraft Vulkan path.
    rgba_fallback: OnceLock<Vec<u8>>,
    /// Revision of the immediately preceding frame that `dirty_rects` apply
    /// to when this frame was produced by a partial-damage update.
    pub previous_revision: Option<u64>,
    /// Clipped buffer-coordinate dirty rectangles `[x, y, width, height]`
    /// relative to `previous_revision`. `None` means the full frame changed.
    pub dirty_rects: Option<Vec<[u32; 4]>>,
}

impl Drop for ShmPixelStorage {
    fn drop(&mut self) {
        let Some(pixels) = self.pixels.take() else {
            return;
        };
        if let Some(pool) = self.pool.upgrade() {
            pool.recycle(pixels);
        }
    }
}

#[derive(Clone)]
pub struct ShmTextureFrame {
    pub width: u32,
    pub height: u32,
    pub revision: u64,
    pub rgba: Arc<ShmPixelStorage>,
    pub feedback: Option<crate::surface_feedback::SurfaceFeedback>,
    pub color: Option<Arc<denial_color::color_space::SurfaceColor>>,
    /// The surface's opaque region covers it: see `ExternalTextureSource::opaque`.
    pub opaque: bool,
}

impl ShmTextureFrame {
    pub fn new_owned(
        width: u32,
        height: u32,
        revision: u64,
        rgba: Vec<u8>,
    ) -> Result<Self, &'static str> {
        Self::from_pixels_inner(
            width,
            height,
            revision,
            rgba,
            ShmPixelFormat::Rgba8,
            Weak::new(),
            None,
            None,
            None,
        )
    }

    pub fn new_owned_with_format(
        width: u32,
        height: u32,
        revision: u64,
        pixels: Vec<u8>,
        format: ShmPixelFormat,
    ) -> Result<Self, &'static str> {
        Self::from_pixels_inner(
            width,
            height,
            revision,
            pixels,
            format,
            Weak::new(),
            None,
            None,
            None,
        )
    }

    pub fn new_pooled(
        width: u32,
        height: u32,
        revision: u64,
        rgba: Vec<u8>,
        pool: &Arc<ShmSnapshotPool>,
        fully_transparent: bool,
    ) -> Result<Self, &'static str> {
        Self::from_pixels_inner(
            width,
            height,
            revision,
            rgba,
            ShmPixelFormat::Rgba8,
            Arc::downgrade(pool),
            Some(fully_transparent),
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_pooled_with_format(
        width: u32,
        height: u32,
        revision: u64,
        pixels: Vec<u8>,
        format: ShmPixelFormat,
        pool: &Arc<ShmSnapshotPool>,
        fully_transparent: bool,
        previous_revision: Option<u64>,
        dirty_rects: Option<Vec<[u32; 4]>>,
    ) -> Result<Self, &'static str> {
        Self::from_pixels_inner(
            width,
            height,
            revision,
            pixels,
            format,
            Arc::downgrade(pool),
            Some(fully_transparent),
            previous_revision,
            dirty_rects,
        )
    }

    pub fn from_pixels(
        width: u32,
        height: u32,
        revision: u64,
        rgba: Vec<u8>,
        pool: Weak<ShmSnapshotPool>,
    ) -> Result<Self, &'static str> {
        Self::from_pixels_inner(
            width,
            height,
            revision,
            rgba,
            ShmPixelFormat::Rgba8,
            pool,
            None,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_pixels_inner(
        width: u32,
        height: u32,
        revision: u64,
        pixels: Vec<u8>,
        format: ShmPixelFormat,
        pool: Weak<ShmSnapshotPool>,
        fully_transparent: Option<bool>,
        previous_revision: Option<u64>,
        dirty_rects: Option<Vec<[u32; 4]>>,
    ) -> Result<Self, &'static str> {
        let expected = usize::try_from(width)
            .ok()
            .and_then(|width| width.checked_mul(usize::try_from(height).ok()?))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("SHM texture dimensions overflow")?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err("SHM texture has invalid dimensions or payload length");
        }
        let fully_transparent = fully_transparent.unwrap_or_else(|| {
            if format.is_opaque() {
                false
            } else {
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[3] == 0)
            }
        });
        Ok(Self {
            width,
            height,
            revision,
            feedback: None,
            color: None,
            opaque: false,
            // Keep the snapshot's Vec allocation intact. Converting Vec<u8>
            // into Arc<[u8]> may copy the complete client frame.
            rgba: Arc::new(ShmPixelStorage {
                pixels: Some(pixels),
                pool,
                mapped: None,
                fully_transparent,
                format,
                rgba_fallback: OnceLock::new(),
                previous_revision,
                dirty_rects,
            }),
        })
    }

    pub fn new_mapped(
        width: u32,
        height: u32,
        revision: u64,
        mapped: Arc<MappedShmStorage>,
        fully_transparent: bool,
    ) -> Self {
        Self {
            width,
            height,
            revision,
            feedback: None,
            color: None,
            opaque: false,
            rgba: Arc::new(ShmPixelStorage {
                pixels: None,
                pool: Weak::new(),
                mapped: Some(mapped),
                fully_transparent,
                format: ShmPixelFormat::Rgba8,
                rgba_fallback: OnceLock::new(),
                previous_revision: None,
                dirty_rects: None,
            }),
        }
    }

    /// Native-format pixels in `self.format()` layout. Zero-copy and
    /// zero-swizzle on the Stagecraft Vulkan path.
    pub fn raw_pixels(&self) -> &[u8] {
        self.rgba
            .pixels
            .as_deref()
            .expect("live SHM frame lost its pixel storage")
    }

    pub fn format(&self) -> ShmPixelFormat {
        self.rgba.format
    }

    pub fn previous_revision(&self) -> Option<u64> {
        self.rgba.previous_revision
    }

    pub fn dirty_rects(&self) -> Option<&[[u32; 4]]> {
        self.rgba.dirty_rects.as_deref()
    }

    /// Tightly packed RGBA8 pixels. Returns the underlying storage directly
    /// for `Rgba8` frames and lazily converts `Bgra8` / `Bgrx8` / `Rgbx8` on
    /// demand for legacy RGBA8 consumers (GLES fallback, software cursor).
    pub fn pixels(&self) -> &[u8] {
        let raw = self.raw_pixels();
        if self.rgba.format == ShmPixelFormat::Rgba8 {
            return raw;
        }
        self.rgba
            .rgba_fallback
            .get_or_init(|| convert_shm_to_rgba8(raw, self.rgba.format))
            .as_slice()
    }

    /// Reclaim the underlying pixel `Vec<u8>` without copying when no other
    /// owner still holds a strong reference to this frame's storage.
    /// Existing weak `ShmPixelsId` tokens keep the old `Arc` allocation
    /// address reserved so a new `ShmTextureFrame` gets a distinct identity.
    pub fn try_take_pixels(self) -> Result<(Vec<u8>, ShmPixelFormat), Self> {
        let Self {
            width,
            height,
            revision,
            rgba,
            feedback,
            color,
            opaque,
        } = self;
        match Arc::try_unwrap(rgba) {
            Ok(mut storage) => {
                if let Some(pixels) = storage.pixels.take() {
                    Ok((pixels, storage.format))
                } else {
                    Err(Self {
                        width,
                        height,
                        revision,
                        rgba: Arc::new(storage),
                        feedback,
                        color,
                        opaque,
                    })
                }
            }
            Err(rgba) => Err(Self {
                width,
                height,
                revision,
                rgba,
                feedback,
                color,
                opaque,
            }),
        }
    }

    /// Names these pixels while anything holds the name: storage is
    /// immutable once published, so the same name means the same pixels.
    pub fn pixels_id(&self) -> ShmPixelsId {
        ShmPixelsId(Arc::downgrade(&self.rgba))
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn same_cursor_pixels(&self, other: &Self) -> bool {
        self.revision == other.revision && Arc::ptr_eq(&self.rgba, &other.rgba)
    }

    pub fn pixels_if_single(&self) -> Option<[u8; 4]> {
        if self.width != 1 || self.height != 1 {
            return None;
        }
        let raw: [u8; 4] = self
            .rgba
            .pixels
            .as_deref()?
            .try_into()
            .expect("one SHM pixel is four bytes");
        Some(match self.rgba.format {
            ShmPixelFormat::Rgba8 => raw,
            ShmPixelFormat::Rgbx8 => [raw[0], raw[1], raw[2], 255],
            ShmPixelFormat::Bgra8 => [raw[2], raw[1], raw[0], raw[3]],
            ShmPixelFormat::Bgrx8 => [raw[2], raw[1], raw[0], 255],
        })
    }

    pub fn is_fully_transparent(&self) -> bool {
        self.rgba.fully_transparent
    }
}

/// A frame's pixel storage, by identity (`ShmTextureFrame::pixels_id`). The
/// weak reference keeps the allocation's address from being reused.
#[derive(Clone)]
pub struct ShmPixelsId(Weak<ShmPixelStorage>);

impl PartialEq for ShmPixelsId {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

impl ShmPixelsId {
    pub fn names(&self, frame: &ShmTextureFrame) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&frame.rgba))
    }
}

#[derive(Clone)]
pub enum ExternalBufferGuard {
    Wayland {
        // Drops first: wl_buffer.release precedes the release point.
        _guard: RendererBufferGuard,
        release: Option<Arc<denial_kms::client_release::ClientRelease>>,
        /// The client's acquire fence, when the commit applied before it
        /// signalled (`denial_kms::client_release::ScanoutLatch`).
        acquire: Option<Arc<OwnedFd>>,
        /// The surface's latch.
        latch: Option<Arc<denial_kms::client_release::ScanoutLatch>>,
    },
    OwnedShm {
        frame: ShmTextureFrame,
    },
    OwnedNative {
        storage: Arc<NativeWindowStorage>,
    },
}

impl ExternalBufferGuard {
    /// Hand `fence`, a submission that sampled this guard's buffer, to the
    /// client release, and stop holding the release.
    pub fn sampled_by(&mut self, fence: &Arc<OwnedFd>) {
        if let Self::Wayland { release, .. } = self
            && let Some(release) = release.take()
        {
            release.sampled_by(fence);
        }
    }

    /// The client's acquire fence when the buffer was latched before it
    /// signalled and it has not signalled yet.
    pub fn pending_acquire(&self) -> Option<&Arc<OwnedFd>> {
        match self {
            Self::Wayland {
                acquire: Some(fence),
                ..
            } if !signalled(fence) => Some(fence),
            _ => None,
        }
    }

    /// Wait on the CPU for a pending acquire fence: for a renderer that
    /// samples the buffer and cannot wait for it on the GPU.
    pub fn wait_acquire(&self) {
        use std::os::fd::AsRawFd;
        if let Some(fence) = self.pending_acquire() {
            let mut poll = libc::pollfd {
                fd: fence.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for a live descriptor; EINTR retries.
            while unsafe { libc::poll(&mut poll, 1, -1) } < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {}
        }
    }

    pub fn latch(&self) -> Option<&Arc<denial_kms::client_release::ScanoutLatch>> {
        match self {
            Self::Wayland { latch, .. } => latch.as_ref(),
            _ => None,
        }
    }

    pub fn owned_native(&self) -> Option<&Arc<NativeWindowStorage>> {
        match self {
            Self::OwnedNative { storage } => Some(storage),
            _ => None,
        }
    }

    pub fn owned_shm(&self) -> Option<&ShmTextureFrame> {
        match self {
            Self::OwnedShm { frame } => Some(frame),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub enum ExternalTextureSource {
    Dmabuf {
        dmabuf: Dmabuf,
        buffer_guard: Option<ExternalBufferGuard>,
        revision: u64,
        feedback: Option<crate::surface_feedback::SurfaceFeedback>,
        color: Option<Arc<denial_color::color_space::SurfaceColor>>,
        /// See `ExternalTextureSource::opaque`.
        opaque: bool,
    },
    Shm(ShmTextureFrame),
}

impl ExternalTextureSource {
    /// A single fully transparent pixel, as a client shows on a surface it
    /// keeps mapped but hidden: drawing it changes nothing.
    pub fn shows_nothing(&self) -> bool {
        let frame = match self {
            Self::Shm(frame) => frame,
            Self::Dmabuf {
                buffer_guard: Some(ExternalBufferGuard::OwnedShm { frame }),
                ..
            } => frame,
            Self::Dmabuf { .. } => return false,
        };
        frame.pixels_if_single() == Some([0; 4])
    }

    /// The buffer's size in pixels.
    pub fn pixel_size(&self) -> (u32, u32) {
        match self {
            Self::Dmabuf { dmabuf, .. } => (dmabuf.width(), dmabuf.height()),
            Self::Shm(frame) => (frame.width(), frame.height()),
        }
    }

    pub fn feedback(&self) -> Option<crate::surface_feedback::SurfaceFeedback> {
        match self {
            Self::Dmabuf { feedback, .. } => feedback.clone(),
            Self::Shm(frame) => frame.feedback.clone(),
        }
    }

    pub fn color(
        &self,
    ) -> Option<Arc<denial_color::color_space::SurfaceColor>> {
        match self {
            Self::Dmabuf { color, .. } => color.clone(),
            Self::Shm(frame) => frame.color.clone(),
        }
    }

    /// The surface shows these pixels at full opacity and its opaque region
    /// (`wl_surface.set_opaque_region`) covers all of it: what lies under it
    /// cannot be seen, whatever alpha the buffer's format carries.
    pub fn opaque(&self) -> bool {
        match self {
            Self::Dmabuf { opaque, .. } => *opaque,
            Self::Shm(frame) => frame.opaque,
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            Self::Dmabuf { revision, .. } => *revision,
            Self::Shm(frame) => frame.revision,
        }
    }

    pub fn same_generation(&self, other: &Self) -> bool {
        match (self.feedback(), other.feedback()) {
            (Some(a), Some(b)) if a.same(&b) => {}
            (None, None) => {}
            _ => return false,
        }
        if self.color() != other.color() {
            return false;
        }

        match (self, other) {
            (
                Self::Dmabuf {
                    dmabuf: current_buffer,
                    revision: current,
                    ..
                },
                Self::Dmabuf {
                    dmabuf: next_buffer,
                    revision: next,
                    ..
                },
            ) => current == next && current_buffer == next_buffer,
            (Self::Shm(current), Self::Shm(next)) => {
                current.revision == next.revision
                    && current.width == next.width
                    && current.height == next.height
                    && Arc::ptr_eq(&current.rgba, &next.rgba)
            }
            _ => false,
        }
    }
}

/// What changed in a surface's buffer since the frame published before it,
/// in buffer pixels `[x, y, width, height]`, between two of its commits.
#[derive(Clone, Debug)]
pub struct BufferDamage {
    pub since: Option<smithay::backend::renderer::utils::CommitCounter>,
    pub commit: smithay::backend::renderer::utils::CommitCounter,
    pub rects: Vec<[i32; 4]>,
}

/// What changed in a texture's pixels over some frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PixelDamage {
    #[default]
    Nothing,
    /// Buffer pixels `[x, y, width, height]`.
    Rects(Vec<[i32; 4]>),
    Whole,
}

impl PixelDamage {
    /// More rects than this become their bounds.
    const MAX_RECTS: usize = 16;

    pub fn join(&mut self, more: Self) {
        *self = match (std::mem::take(self), more) {
            (Self::Whole, _) | (_, Self::Whole) => Self::Whole,
            (Self::Nothing, more) => more,
            (this, Self::Nothing) => this,
            (Self::Rects(mut rects), Self::Rects(more)) => {
                rects.extend(more);
                if rects.len() > Self::MAX_RECTS {
                    let bounds = rects.iter().fold(rects[0], |[x, y, w, h], r| {
                        let (left, top) = (x.min(r[0]), y.min(r[1]));
                        let right = (x + w).max(r[0] + r[2]);
                        let bottom = (y + h).max(r[1] + r[3]);
                        [left, top, right - left, bottom - top]
                    });
                    rects = vec![bounds];
                }
                Self::Rects(rects)
            }
        };
    }
}

/// The generations that last became a slot's current, oldest first, each
/// with what changed from the one before it.
#[derive(Clone, Debug, Default)]
pub struct DamageHistory(VecDeque<HistoryEntry>);

#[derive(Clone, Debug)]
struct HistoryEntry {
    generation: u64,
    previous: Option<u64>,
    damage: PixelDamage,
}

impl DamageHistory {
    const KEPT: usize = 8;

    pub fn push(&mut self, generation: u64, previous: Option<u64>, damage: PixelDamage) {
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back(HistoryEntry {
            generation,
            previous,
            damage,
        });
    }

    /// The buffer pixels that changed from generation `old` to `new`
    /// (`[x, y, width, height]`); None when that is not known.
    pub fn between(&self, old: u64, new: u64) -> Option<Vec<[i32; 4]>> {
        let mut changed = PixelDamage::Nothing;
        let mut at = new;
        for _ in 0..Self::KEPT {
            if at == old {
                return match changed {
                    PixelDamage::Nothing => Some(Vec::new()),
                    PixelDamage::Rects(rects) => Some(rects),
                    PixelDamage::Whole => None,
                };
            }
            let entry = self.0.iter().rev().find(|entry| entry.generation == at)?;
            changed.join(entry.damage.clone());
            at = entry.previous?;
        }
        None
    }
}

/// Whether a sync_file has signalled, without waiting.
fn signalled(fence: &OwnedFd) -> bool {
    use std::os::fd::AsRawFd;
    let mut poll = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd for a live descriptor, no timeout.
    unsafe { libc::poll(&mut poll, 1, 0) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_bgra_and_bgrx_preserve_raw_bytes_and_lazily_swizzle_for_rgba_fallback() {
        let bgra = ShmTextureFrame::new_owned_with_format(
            2,
            1,
            1,
            vec![10, 20, 30, 40, 50, 60, 70, 80],
            ShmPixelFormat::Bgra8,
        )
        .unwrap();
        assert_eq!(bgra.format(), ShmPixelFormat::Bgra8);
        assert_eq!(bgra.raw_pixels(), &[10, 20, 30, 40, 50, 60, 70, 80]);
        assert!(bgra.rgba.rgba_fallback.get().is_none());
        assert_eq!(bgra.pixels(), &[30, 20, 10, 40, 70, 60, 50, 80]);
        assert!(bgra.rgba.rgba_fallback.get().is_some());

        let bgrx = ShmTextureFrame::new_owned_with_format(
            1,
            1,
            2,
            vec![11, 22, 33, 0],
            ShmPixelFormat::Bgrx8,
        )
        .unwrap();
        assert_eq!(bgrx.format(), ShmPixelFormat::Bgrx8);
        assert!(!bgrx.is_fully_transparent());
        assert_eq!(bgrx.raw_pixels(), &[11, 22, 33, 0]);
        assert_eq!(bgrx.pixels_if_single(), Some([33, 22, 11, 255]));
        assert!(bgrx.rgba.rgba_fallback.get().is_none());
        assert_eq!(bgrx.pixels(), &[33, 22, 11, 255]);

        let rgbx = ShmTextureFrame::new_owned_with_format(
            1,
            1,
            3,
            vec![99, 88, 77, 12],
            ShmPixelFormat::Rgbx8,
        )
        .unwrap();
        assert!(!rgbx.is_fully_transparent());
        assert_eq!(rgbx.pixels_if_single(), Some([99, 88, 77, 255]));
        assert_eq!(rgbx.pixels(), &[99, 88, 77, 255]);
    }

    #[test]
    fn try_take_pixels_reclaims_buffer_when_unique_and_keeps_distinct_pixels_id() {
        let pool = Arc::new(ShmSnapshotPool::new());
        let first = ShmTextureFrame::new_pooled_with_format(
            2,
            2,
            1,
            vec![1; 16],
            ShmPixelFormat::Bgra8,
            &pool,
            false,
            None,
            None,
        )
        .unwrap();
        let old_id = first.pixels_id();
        let old_ptr = first.raw_pixels().as_ptr();

        // While another strong clone exists, reclaiming fails without losing the frame.
        let held = first.clone();
        let first = first.try_take_pixels().expect_err("shared frame cannot be unwrapped");
        drop(held);

        // Once unique (even while old_id Weak is alive), reclaiming reuses the Vec allocation.
        let (mut recycled, format) = match first.try_take_pixels() {
            Ok(reclaimed) => reclaimed,
            Err(_) => panic!("unique frame must reclaim its Vec"),
        };
        assert_eq!(format, ShmPixelFormat::Bgra8);
        assert_eq!(recycled.as_ptr(), old_ptr);
        recycled[0] = 9;

        let second = ShmTextureFrame::new_pooled_with_format(
            2,
            2,
            2,
            recycled,
            format,
            &pool,
            false,
            Some(1),
            Some(vec![[0, 0, 1, 1]]),
        )
        .unwrap();
        assert!(!old_id.names(&second));
        assert_eq!(second.previous_revision(), Some(1));
        assert_eq!(second.dirty_rects(), Some(&[[0, 0, 1, 1]][..]));
    }

    #[test]
    fn simd_copy_shm_as_rgba8_matches_scalar_across_formats_lengths_and_alignments() {
        let formats = [
            ShmPixelFormat::Rgba8,
            ShmPixelFormat::Rgbx8,
            ShmPixelFormat::Bgra8,
            ShmPixelFormat::Bgrx8,
        ];
        for pixels in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 67] {
            let bytes = pixels * 4;
            let mut src_buf = vec![0u8; bytes + 16];
            for (i, b) in src_buf.iter_mut().enumerate() {
                *b = (i.wrapping_mul(53) ^ 0x3a) as u8;
            }
            for src_off in [0usize, 1, 4, 7] {
                for dst_off in [0usize, 1, 4, 11] {
                    let src = &src_buf[src_off..src_off + bytes];
                    for format in formats {
                        let mut dst_buf = vec![0x5au8; bytes + 16];
                        copy_shm_as_rgba8(src, &mut dst_buf[dst_off..dst_off + bytes], format);
                        assert!(dst_buf[..dst_off].iter().all(|&b| b == 0x5a));
                        assert!(dst_buf[dst_off + bytes..].iter().all(|&b| b == 0x5a));
                        for p in 0..pixels {
                            let s = &src[p * 4..p * 4 + 4];
                            let d = &dst_buf[dst_off + p * 4..dst_off + p * 4 + 4];
                            let expected = match format {
                                ShmPixelFormat::Rgba8 => [s[0], s[1], s[2], s[3]],
                                ShmPixelFormat::Rgbx8 => [s[0], s[1], s[2], 255],
                                ShmPixelFormat::Bgra8 => [s[2], s[1], s[0], s[3]],
                                ShmPixelFormat::Bgrx8 => [s[2], s[1], s[0], 255],
                            };
                            assert_eq!(
                                d, &expected,
                                "format={format:?} pixels={pixels} src_off={src_off} dst_off={dst_off} p={p}"
                            );
                        }
                    }
                }
            }
        }
    }
}
