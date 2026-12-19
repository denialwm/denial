//! Direct scanout (`docs/direct_scanout_plan.md`). Lists each output's
//! planes once. Observing (block 2), it tries each new arrangement
//! Stagecraft observed (`denial_stagecraft::plane_candidates`) with
//! `TEST_ONLY`, which never changes what the display shows, and logs it.
//! With planes on (block 3), it tries each new direct arrangement as it
//! would be committed, the cover on the primary plane and the region above
//! it on an overlay plane, and tells Stagecraft which it may draw direct;
//! it also holds the framebuffers of client buffers and the overlay plane.
//! A YCbCr cover (block 8) has the primary plane convert it with
//! `COLOR_ENCODING` and `COLOR_RANGE`, as Stagecraft would.
use std::collections::HashMap;

use super::*;
use crate::kms_state::{
    Overlay, ScanoutFramebuffer, framebuffer_from_client_dmabuf, opaque_fourcc,
};
use crate::{AtomicCommitFlags, ControlDevice, DrmDeviceFd, RawResourceHandle};
use denial_core::environment::{Planes, planes};
use denial_stagecraft::plane_candidates::{
    self, Cover, Direct, Encoding, MAX_OVERLAY_BANDS, PlaneBuffer, Ycbcr,
};
use smithay::backend::allocator::dmabuf::{Dmabuf, WeakDmabuf};
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::{Buffer as _, Format};
use smithay::backend::drm::PlaneInfo;
use smithay::reexports::drm::control::{atomic::AtomicModeReq, framebuffer, plane, property};

/// Arrangements tried, kept so each is tried and logged once.
const TRIED: usize = 256;
/// Framebuffers kept for client buffers: a game's swapchain and a few more.
const FRAMEBUFFERS: usize = 16;
/// Direct arrangements `TEST_ONLY` refuses in a row before planes are off.
const REFUSALS: u32 = 8;
/// A plane's properties for a buffer, in Volition's cursor plane order.
const PLANE_PROPERTIES: [&str; 10] = [
    "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H",
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    overlay: bool,
    format: Format,
    size: (u32, u32),
    source: [u32; 4],
    target: [i32; 4],
}

impl Shape {
    fn of(buffer: &PlaneBuffer, overlay: bool) -> Self {
        Self {
            overlay,
            format: buffer.dmabuf.format(),
            size: (buffer.dmabuf.width(), buffer.dmabuf.height()),
            source: buffer.source.map(f32::to_bits),
            target: buffer.target,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectKey {
    format: Format,
    size: (u32, u32),
    source: [u32; 4],
    target: [i32; 4],
    ycbcr: Option<Ycbcr>,
    transparent: bool,
    overlay: Option<[i32; 4]>,
    overlay_extra: Option<[i32; 4]>,
    output_size: (u32, u32),
}

impl DirectKey {
    fn of(direct: &Direct, output_size: (u32, u32)) -> Self {
        Self::from_parts(
            direct.buffer.dmabuf.format(),
            (direct.buffer.dmabuf.width(), direct.buffer.dmabuf.height()),
            direct.buffer.source,
            direct.buffer.target,
            direct.buffer.ycbcr,
            direct.transparent,
            direct.overlay,
            direct.overlay_extra,
            output_size,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        format: Format,
        size: (u32, u32),
        source: [f32; 4],
        target: [i32; 4],
        ycbcr: Option<Ycbcr>,
        transparent: bool,
        overlay: Option<[i32; 4]>,
        overlay_extra: Option<[i32; 4]>,
        output_size: (u32, u32),
    ) -> Self {
        Self {
            format,
            size,
            source: source.map(f32::to_bits),
            target,
            ycbcr,
            transparent,
            overlay,
            overlay_extra,
            output_size,
        }
    }

    fn matches_primary(
        &self,
        format: Format,
        size: (u32, u32),
        source: [f32; 4],
        target: [i32; 4],
        ycbcr: Option<Ycbcr>,
    ) -> bool {
        self.format == format
            && self.size == size
            && self.source == source.map(f32::to_bits)
            && self.target == target
            && self.ycbcr == ycbcr
    }

    fn matches_buffer(&self, buffer: &PlaneBuffer) -> bool {
        self.matches_primary(
            buffer.dmabuf.format(),
            (buffer.dmabuf.width(), buffer.dmabuf.height()),
            buffer.source,
            buffer.target,
            buffer.ycbcr,
        )
    }
}

fn defer_until(now: Instant, since: Instant) -> Option<Instant> {
    let ready_at = since + plane_candidates::SETTLE;
    (now < ready_at).then_some(ready_at)
}

/// A plane's `COLOR_ENCODING` and `COLOR_RANGE`, and their values for
/// BT.601, BT.709 and BT.2020, and for limited and full range.
#[derive(Clone, Copy)]
struct Colour {
    encoding: property::Handle,
    range: property::Handle,
    encodings: [Option<u64>; 3],
    ranges: [Option<u64>; 2],
}

/// Cached property handles for one KMS plane, queried once in a single pass.
struct CachedPlaneProperties {
    standard: Result<[property::Handle; 10], String>,
    colour: Option<Colour>,
    in_fence_fd: Option<property::Handle>,
}

#[derive(Default)]
pub(super) struct PlaneProbe {
    /// The last arrangement serial tried.
    seen: u64,
    tried: Vec<Shape>,
    /// Direct arrangements `TEST_ONLY` already accepted for this output,
    /// oldest first (LRU promoted on hit), so returning to a known shape
    /// skips `TEST_ONLY`.
    accepted_direct: Vec<DirectKey>,
    /// Uncached direct arrangement waiting for `SETTLE` before running
    /// `TEST_ONLY` or lazily allocating overlay buffers.
    deferred: Option<(u64, Instant)>,
    /// Client buffers' framebuffers, imported once each, oldest first.
    framebuffers: Vec<(WeakDmabuf, Arc<ScanoutFramebuffer>)>,
    /// Imports them (`framebuffer_from_client_dmabuf`), made on first use.
    gbm: Option<GbmDevice<DrmDeviceFd>>,
    /// Per-plane property handles and colour enums, populated once per plane.
    plane_properties: HashMap<plane::Handle, CachedPlaneProperties>,
    /// Direct arrangements refused in a row.
    refusals: u32,
    /// Optional cap (1) if hardware rejected scanning out 2 overlay bands
    /// simultaneously on this output.
    overlay_plane_cap: Option<usize>,
    /// True once lazy hardware underlay allocation was unavailable or failed on
    /// this output.
    underlay_unavailable: bool,
    /// Set once direct scanout has been disabled for the rest of the session.
    disabled: bool,
}

impl PlaneProbe {
    pub(super) fn new(scanout: &Scanout) -> Self {
        if planes() != Planes::Off {
            list_planes(scanout);
        }
        Self::default()
    }

    /// The next check tries the view's arrangement again.
    pub(super) fn probe_again(&mut self) {
        self.seen = 0;
        self.deferred = None;
        self.accepted_direct.clear();
    }

    /// Drops cached `TEST_ONLY` acceptances for `buffer`'s primary shape after
    /// a real direct flip or framebuffer import failed.
    pub(super) fn forget_accepted(&mut self, buffer: &PlaneBuffer) {
        self.accepted_direct
            .retain(|entry| !entry.matches_buffer(buffer));
    }

    fn is_accepted_direct(&mut self, key: &DirectKey) -> bool {
        if let Some(pos) = self.accepted_direct.iter().position(|entry| entry == key) {
            let entry = self.accepted_direct.remove(pos);
            self.accepted_direct.push(entry);
            true
        } else {
            false
        }
    }

    fn remember_accepted_direct(&mut self, key: DirectKey) {
        if let Some(pos) = self.accepted_direct.iter().position(|entry| entry == &key) {
            self.accepted_direct.remove(pos);
        } else if self.accepted_direct.len() == TRIED {
            self.accepted_direct.remove(0);
        }
        self.accepted_direct.push(key);
    }

    fn forget_accepted_key(&mut self, key: &DirectKey) {
        self.accepted_direct.retain(|entry| entry != key);
    }

    pub(super) fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// The framebuffer showing `dmabuf`, opaque (a cover's pixels are), made
    /// on first use and kept while the buffer lives.
    pub(super) fn framebuffer(
        &mut self,
        scanout: &Scanout,
        dmabuf: &Dmabuf,
    ) -> Result<Arc<ScanoutFramebuffer>, String> {
        self.framebuffers.retain(|(buffer, _)| !buffer.is_gone());
        if let Some((_, framebuffer)) = self
            .framebuffers
            .iter()
            .find(|(buffer, _)| buffer.upgrade().as_ref() == Some(dmabuf))
        {
            return Ok(framebuffer.clone());
        }
        let fd = scanout.surface.device_fd();
        let gbm = match &mut self.gbm {
            Some(gbm) => gbm,
            empty => empty.insert(
                GbmDevice::new(fd.clone()).map_err(|error| format!("no GBM device: {error}"))?,
            ),
        };
        let code = opaque_fourcc(dmabuf.format().code);
        let framebuffer = framebuffer_from_client_dmabuf(fd, gbm, dmabuf, code)
            .map_err(|error| format!("no framebuffer: {error}"))?;
        let framebuffer = Arc::new(framebuffer);
        if self.framebuffers.len() == FRAMEBUFFERS {
            self.framebuffers.remove(0);
        }
        self.framebuffers.push((dmabuf.weak(), framebuffer.clone()));
        Ok(framebuffer)
    }

    fn cached_plane(
        &mut self,
        fd: &DrmDeviceFd,
        plane: plane::Handle,
    ) -> &CachedPlaneProperties {
        self.plane_properties
            .entry(plane)
            .or_insert_with(|| query_plane_properties(fd, plane))
    }

    fn plane_properties_for(
        &mut self,
        fd: &DrmDeviceFd,
        plane: plane::Handle,
    ) -> Result<[property::Handle; 10], String> {
        self.cached_plane(fd, plane).standard.clone()
    }

    fn add_plane(
        &mut self,
        request: &mut AtomicModeReq,
        fd: &DrmDeviceFd,
        plane: plane::Handle,
        values: [u64; 10],
    ) -> Result<(), String> {
        let object: RawResourceHandle = plane.into();
        for (property, value) in self.plane_properties_for(fd, plane)?.into_iter().zip(values) {
            request.add_raw_property(object, property, value);
        }
        Ok(())
    }

    /// The primary plane's properties that convert `buffer` as Stagecraft
    /// would: none for RGB, and none for BT.601 limited range, the
    /// display's own default, on a plane without them.
    pub(super) fn primary_colour(
        &mut self,
        scanout: &Scanout,
        buffer: &PlaneBuffer,
    ) -> Result<Vec<(property::Handle, u64)>, String> {
        let Some(ycbcr) = buffer.ycbcr else {
            return Ok(Vec::new());
        };
        let colour = self
            .cached_plane(scanout.surface.device_fd(), scanout.surface.plane())
            .colour;
        let default = Ycbcr {
            encoding: Encoding::Bt601,
            full_range: false,
        };
        let Some(colour) = colour else {
            return if ycbcr == default {
                Ok(Vec::new())
            } else {
                Err("the primary plane has no COLOR_ENCODING and COLOR_RANGE".into())
            };
        };
        let encoding = colour.encodings[match ycbcr.encoding {
            Encoding::Bt601 => 0,
            Encoding::Bt709 => 1,
            Encoding::Bt2020 => 2,
        }]
        .ok_or_else(|| format!("the primary plane has no {:?} encoding", ycbcr.encoding))?;
        let range = colour.ranges[usize::from(ycbcr.full_range)]
            .ok_or("the primary plane lacks that range")?;
        Ok(vec![(colour.encoding, encoding), (colour.range, range)])
    }

    /// Tries the arrangement `view` last observed, when it is new: on its
    /// own while observing, as a direct frame with planes on. `size` is the
    /// output's, `shown` the framebuffer on screen (the overlay's stand-in).
    /// When a direct+overlay or static-underlay candidate appears before
    /// transparent overlay / underlay buffers have been allocated,
    /// `ensure_transparent` and `ensure_underlay` lazily allocate and register
    /// them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check(
        &mut self,
        scanout: &Scanout,
        view: RenderViewId,
        size: (u32, u32),
        shown: Option<framebuffer::Handle>,
        underlay_fb: Option<Arc<ScanoutFramebuffer>>,
        ensure_transparent: impl FnOnce() -> Option<framebuffer::Handle>,
        ensure_underlay: impl FnOnce() -> Option<Arc<ScanoutFramebuffer>>,
    ) {
        let mode = planes();
        if mode == Planes::Off {
            return;
        }
        if mode == Planes::On {
            if self.disabled {
                return;
            }
            let hw_limit = scanout
                .surface
                .planes()
                .overlay
                .len()
                .min(MAX_OVERLAY_BANDS);
            let effective_limit = self
                .overlay_plane_cap
                .map_or(hw_limit, |cap| cap.min(hw_limit));
            plane_candidates::set_max_overlay_planes(view.get(), effective_limit);
            let now = Instant::now();
            if let Some((deferred_serial, ready_at)) = self.deferred
                && now < ready_at
                && plane_candidates::serial(view.get()) == deferred_serial
            {
                return;
            }
            let Some((serial, since, observed)) =
                plane_candidates::changed_with_since(view.get(), self.seen)
            else {
                self.deferred = None;
                return;
            };
            self.deferred = None;
            let allow_overlay =
                plane_candidates::is_overlay_allowed(view.get()) && effective_limit >= 1;
            let mut transparent = plane_candidates::is_transparent(view.get());
            let mut shown = shown;
            let overlays_ready = |direct: &Direct| {
                (0..direct.overlay_count()).all(|slot| scanout.overlays[slot].get().is_some())
            };
            if let Some(direct) = observed.cover.direct(size, transparent, allow_overlay) {
                let key = DirectKey::of(&direct, size);
                if shown.is_some() && overlays_ready(&direct) && self.is_accepted_direct(&key) {
                    self.seen = serial;
                    self.accept_cached_direct(
                        scanout,
                        view,
                        serial,
                        &direct,
                        &key,
                        underlay_fb.as_ref(),
                    );
                    return;
                }
            }
            let underlay_pending = allow_overlay
                && !self.underlay_unavailable
                && matches!(observed.cover, Cover::UnderlayPending { .. });
            let needs_transparent = allow_overlay
                && !transparent
                && (underlay_pending
                    || observed
                        .cover
                        .direct(size, true, true)
                        .is_some_and(|direct| direct.overlay.is_some()));
            let could_direct = underlay_pending
                || needs_transparent
                || observed
                    .cover
                    .direct(size, transparent, allow_overlay)
                    .is_some();
            if !could_direct {
                self.seen = serial;
                return;
            }
            if let Some(ready_at) = defer_until(now, since) {
                self.deferred = Some((serial, ready_at));
                return;
            }
            self.seen = serial;
            if needs_transparent && let Some(overlay_fb) = ensure_transparent() {
                transparent = true;
                shown = Some(overlay_fb);
            }
            if underlay_pending {
                if !transparent || ensure_underlay().is_none() {
                    self.underlay_unavailable = true;
                }
                return;
            }
            if let (Some(direct), Some(shown)) = (
                observed.cover.direct(size, transparent, allow_overlay),
                shown,
            ) {
                let key = DirectKey::of(&direct, size);
                if overlays_ready(&direct) && self.is_accepted_direct(&key) {
                    self.accept_cached_direct(
                        scanout,
                        view,
                        serial,
                        &direct,
                        &key,
                        underlay_fb.as_ref(),
                    );
                } else {
                    self.try_direct(
                        scanout,
                        view,
                        serial,
                        &direct,
                        size,
                        shown,
                        underlay_fb.as_ref(),
                    );
                }
            }
            return;
        }
        let Some((serial, observed)) = plane_candidates::changed(view.get(), self.seen) else {
            return;
        };
        self.seen = serial;
        let planes = scanout.surface.planes();
        if let Cover::Buffer { buffer, .. } = &observed.cover {
            let primary = planes
                .primary
                .iter()
                .find(|info| info.handle == scanout.surface.plane());
            if let Some(primary) = primary
                && self.first(Shape::of(buffer, false))
            {
                let result = try_aligned(self, scanout, primary, buffer);
                report(scanout, "primary", buffer, &result);
            }
        }
        for video in &observed.videos {
            if !self.first(Shape::of(&video.buffer, true)) {
                continue;
            }
            let mut result = Err(format!(
                "no overlay plane takes {:?} {:?}",
                video.buffer.fourcc(),
                video.buffer.modifier()
            ));
            for overlay in &planes.overlay {
                result = try_aligned(self, scanout, overlay, &video.buffer);
                if result.is_ok() {
                    break;
                }
            }
            report(scanout, "overlay", &video.buffer, &result);
        }
    }

    /// Accepts a direct arrangement whose shape already passed `TEST_ONLY`,
    /// after verifying its buffer can still be imported and coloured locally.
    fn accept_cached_direct(
        &mut self,
        scanout: &Scanout,
        view: RenderViewId,
        serial: u64,
        direct: &Direct,
        key: &DirectKey,
        underlay_fb: Option<&Arc<ScanoutFramebuffer>>,
    ) {
        let fb_result = self.primary_colour(scanout, &direct.buffer).and_then(|_| {
            if direct.underlay.is_some() {
                underlay_fb
                    .cloned()
                    .ok_or_else(|| "missing hardware underlay framebuffer".to_owned())
            } else {
                self.framebuffer(scanout, &direct.buffer.dmabuf)
            }
        });
        if let Err(error) = fb_result {
            self.forget_accepted_key(key);
            plane_candidates::refuse(&direct.buffer, &error);
            return;
        }
        self.refusals = 0;
        plane_candidates::accept(view.get(), serial);
        debug!(
            output = scanout.output.name,
            overlay = ?direct.overlay,
            "planes: cached TEST_ONLY accepts direct {}",
            direct.buffer
        );
    }

    /// Tries `direct` as it would be committed; on success Stagecraft may
    /// draw this arrangement direct.
    #[allow(clippy::too_many_arguments)]
    fn try_direct(
        &mut self,
        scanout: &Scanout,
        view: RenderViewId,
        serial: u64,
        direct: &Direct,
        size: (u32, u32),
        shown: framebuffer::Handle,
        underlay_fb: Option<&Arc<ScanoutFramebuffer>>,
    ) {
        // A buffer the display cannot take as a framebuffer (a modifier its
        // planes do not scan out) says nothing about other arrangements:
        // that shape composes, and it does not count toward turning direct
        // frames off for the session.
        let framebuffer = if direct.underlay.is_some() {
            match underlay_fb {
                Some(fb) => Arc::clone(fb),
                None => {
                    plane_candidates::refuse(
                        &direct.buffer,
                        "missing hardware underlay framebuffer",
                    );
                    return;
                }
            }
        } else {
            match self.framebuffer(scanout, &direct.buffer.dmabuf) {
                Ok(framebuffer) => framebuffer,
                Err(error) => {
                    plane_candidates::refuse(&direct.buffer, &error);
                    return;
                }
            }
        };
        let result = self.test_direct(scanout, direct, &framebuffer, size, shown);
        match &result {
            Ok(planes) => {
                self.refusals = 0;
                self.remember_accepted_direct(DirectKey::of(direct, size));
                plane_candidates::accept(view.get(), serial);
                info!(
                    output = scanout.output.name,
                    overlays = ?planes,
                    underlay = direct.underlay.is_some(),
                    "planes: TEST_ONLY accepts direct {}",
                    direct.buffer
                );
            }
            Err(error) => {
                info!(
                    output = scanout.output.name,
                    %error,
                    underlay = direct.underlay.is_some(),
                    "planes: TEST_ONLY refuses direct {}",
                    direct.buffer
                );
                if direct.overlay_extra.is_some() {
                    // Display hardware rejected 2 simultaneous overlay bands:
                    // fall back cleanly to 1-band overlays on this output
                    // without penalizing single-overlay direct scanout.
                    self.overlay_plane_cap = Some(1);
                    plane_candidates::set_max_overlay_planes(view.get(), 1);
                } else if direct.strip.is_some() || direct.underlay.is_some() {
                    // Display drivers that reject sub-CRTC primary planes or
                    // hardware underlay + full-screen overlay compose cleanly
                    // without disabling client direct scanout for the session.
                    plane_candidates::refuse(&direct.buffer, &error);
                } else {
                    self.refusals += 1;
                    if self.refusals == REFUSALS {
                        self.disabled = true;
                        plane_candidates::disable("TEST_ONLY refused direct arrangements in a row");
                    }
                }
            }
        }
    }

    /// The overlay plane handles a direct arrangement needs (0, 1, or 2).
    fn test_direct(
        &mut self,
        scanout: &Scanout,
        direct: &Direct,
        framebuffer: &ScanoutFramebuffer,
        size: (u32, u32),
        shown: framebuffer::Handle,
    ) -> Result<Vec<u32>, String> {
        let buffer = &direct.buffer;
        let primary = scanout.surface.plane();
        let colour = self.primary_colour(scanout, buffer)?;
        let fd = scanout.surface.device_fd();
        let mut request = AtomicModeReq::new();
        self.add_plane(
            &mut request,
            fd,
            primary,
            plane_values(scanout, framebuffer.handle(), buffer.source, buffer.target),
        )?;
        for (property, value) in colour {
            request.add_raw_property(primary.into(), property, value);
        }
        let needed: Vec<[i32; 4]> = direct.overlay_rects().into_iter().flatten().collect();
        if needed.is_empty() {
            for overlay in &scanout.overlays {
                if let Some(overlay) = overlay.get() {
                    self.add_plane(&mut request, fd, overlay.plane.object, [0; 10])?;
                }
            }
            fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, request)
                .map_err(|error| error.to_string())?;
            return Ok(Vec::new());
        }
        let values: Vec<[u64; 10]> = needed
            .iter()
            .map(|&rect| {
                let mr = memory_rect(rect, size.1);
                plane_values(scanout, shown, mr.map(|v| v as f32), mr)
            })
            .collect();
        // Turn off any already-claimed overlay slots beyond `needed.len()`.
        for slot in needed.len()..scanout.overlays.len() {
            if let Some(overlay) = scanout.overlays[slot].get() {
                self.add_plane(&mut request, fd, overlay.plane.object, [0; 10])?;
            }
        }
        // Fast path: every needed slot already has a claimed overlay plane.
        if (0..needed.len()).all(|slot| scanout.overlays[slot].get().is_some()) {
            let mut handles = Vec::with_capacity(needed.len());
            for (slot, &vals) in values.iter().enumerate() {
                let plane_obj = scanout.overlays[slot].get().expect("checked").plane.object;
                self.add_plane(&mut request, fd, plane_obj, vals)?;
                handles.push(u32::from(plane_obj));
            }
            fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, request)
                .map_err(|error| error.to_string())?;
            return Ok(handles);
        }
        // Claim missing slots from `scanout.surface.planes().overlay`, ensuring
        // distinct planes across slots.
        let candidates: Vec<plane::Handle> = scanout
            .surface
            .planes()
            .overlay
            .iter()
            .map(|info| info.handle)
            .collect();
        let slot0_candidates: Vec<plane::Handle> = match scanout.overlays[0].get() {
            Some(ov) => vec![ov.plane.object],
            None => candidates.clone(),
        };
        let mut error = "no overlay plane".to_owned();
        for &p0 in &slot0_candidates {
            if needed.len() == 1 {
                let mut attempt = request.clone();
                self.add_plane(&mut attempt, fd, p0, values[0])?;
                match fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, attempt) {
                    Ok(()) => {
                        if scanout.overlays[0].get().is_none() {
                            let Some(claim) = scanout.surface.claim_plane(p0) else {
                                error = format!("overlay plane {} is taken", u32::from(p0));
                                continue;
                            };
                            let cached = self.cached_plane(fd, p0);
                            let properties = cached.standard.clone()?;
                            let in_fence_fd = cached.in_fence_fd;
                            let plane = volition::CursorPlane {
                                object: p0,
                                properties,
                                in_fence_fd,
                            };
                            scanout.overlays[0].get_or_init(|| Overlay::new(plane, claim));
                        }
                        return Ok(vec![u32::from(p0)]);
                    }
                    Err(refused) => error = format!("overlay planes refuse it: {refused}"),
                }
            } else {
                let slot1_candidates: Vec<plane::Handle> = match scanout.overlays[1].get() {
                    Some(ov) => vec![ov.plane.object],
                    None => candidates.iter().copied().filter(|&p| p != p0).collect(),
                };
                for &p1 in &slot1_candidates {
                    if p1 == p0 {
                        continue;
                    }
                    let mut attempt = request.clone();
                    self.add_plane(&mut attempt, fd, p0, values[0])?;
                    self.add_plane(&mut attempt, fd, p1, values[1])?;
                    match fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, attempt) {
                        Ok(()) => {
                            let claim0 = if scanout.overlays[0].get().is_none() {
                                match scanout.surface.claim_plane(p0) {
                                    Some(c) => Some(c),
                                    None => {
                                        error = format!("overlay plane {} is taken", u32::from(p0));
                                        continue;
                                    }
                                }
                            } else {
                                None
                            };
                            let claim1 = if scanout.overlays[1].get().is_none() {
                                match scanout.surface.claim_plane(p1) {
                                    Some(c) => Some(c),
                                    None => {
                                        error = format!("overlay plane {} is taken", u32::from(p1));
                                        continue;
                                    }
                                }
                            } else {
                                None
                            };
                            if let Some(claim) = claim0 {
                                let cached = self.cached_plane(fd, p0);
                                let properties = cached.standard.clone()?;
                                let in_fence_fd = cached.in_fence_fd;
                                let plane = volition::CursorPlane {
                                    object: p0,
                                    properties,
                                    in_fence_fd,
                                };
                                scanout.overlays[0].get_or_init(|| Overlay::new(plane, claim));
                            }
                            if let Some(claim) = claim1 {
                                let cached = self.cached_plane(fd, p1);
                                let properties = cached.standard.clone()?;
                                let in_fence_fd = cached.in_fence_fd;
                                let plane = volition::CursorPlane {
                                    object: p1,
                                    properties,
                                    in_fence_fd,
                                };
                                scanout.overlays[1].get_or_init(|| Overlay::new(plane, claim));
                            }
                            return Ok(vec![u32::from(p0), u32::from(p1)]);
                        }
                        Err(refused) => error = format!("overlay planes refuse it: {refused}"),
                    }
                }
            }
        }
        Err(error)
    }

    /// Whether `shape` was not tried before; remembers it.
    fn first(&mut self, shape: Shape) -> bool {
        if self.tried.contains(&shape) {
            return false;
        }
        if self.tried.len() == TRIED {
            self.tried.clear();
        }
        self.tried.push(shape);
        true
    }
}

/// Overlay plane `slot`'s part of a commit: `framebuffer`'s `rect` (memory
/// rows, the same on screen), or the plane off. None while direct frames
/// have not claimed `slot`.
pub(super) fn overlay_commit(
    scanout: &Scanout,
    slot: usize,
    shown: Option<(framebuffer::Handle, [i32; 4])>,
    in_fence: Option<Arc<OwnedFd>>,
) -> Option<volition::CursorCommit> {
    let plane = scanout.overlays.get(slot)?.get()?.plane;
    Some(volition::CursorCommit {
        plane,
        values: shown.map_or([0; 10], |(framebuffer, rect)| {
            plane_values(scanout, framebuffer, rect.map(|v| v as f32), rect)
        }),
        in_fence: in_fence.filter(|_| shown.is_some() && plane.takes_in_fence()),
    })
}

/// Tries `buffer` on `info`'s plane, and when the display refuses a source
/// off whole even pixels, again with the even pixels inside it (YUV planes
/// often need them): whether it was moved, and the plane's handle.
fn try_aligned(
    probe: &mut PlaneProbe,
    scanout: &Scanout,
    info: &PlaneInfo,
    buffer: &PlaneBuffer,
) -> Result<(bool, u32), String> {
    let error = match try_on(probe, scanout, info, buffer) {
        Ok(handle) => return Ok((false, handle)),
        Err(error) => error,
    };
    let even_in = |value: f32| (value / 2.0).ceil() * 2.0;
    let even_out = |value: f32| (value / 2.0).floor() * 2.0;
    let [l, t, r, b] = buffer.source;
    let source = [even_in(l), even_in(t), even_out(r), even_out(b)];
    if source == buffer.source || source[0] >= source[2] || source[1] >= source[3] {
        return Err(error);
    }
    let aligned = PlaneBuffer {
        source,
        ..buffer.clone()
    };
    try_on(probe, scanout, info, &aligned)
        .map(|handle| (true, handle))
        .map_err(|_| error)
}

fn report(
    scanout: &Scanout,
    plane: &str,
    buffer: &PlaneBuffer,
    result: &Result<(bool, u32), String>,
) {
    match result {
        Ok((false, handle)) => info!(
            output = scanout.output.name,
            plane, handle, "planes: TEST_ONLY accepts {buffer}"
        ),
        Ok((true, handle)) => info!(
            output = scanout.output.name,
            plane, handle, "planes: TEST_ONLY accepts {buffer} only on whole even source pixels"
        ),
        Err(error) => info!(
            output = scanout.output.name,
            plane, %error, "planes: TEST_ONLY refuses {buffer}"
        ),
    }
}

/// Tries `buffer` alone on `info`'s plane with `TEST_ONLY`: the plane's
/// handle when the display accepts it.
fn try_on(
    probe: &mut PlaneProbe,
    scanout: &Scanout,
    info: &PlaneInfo,
    buffer: &PlaneBuffer,
) -> Result<u32, String> {
    let format = buffer.dmabuf.format();
    let opaque = Format {
        code: opaque_fourcc(format.code),
        ..format
    };
    if !info.formats.contains(&opaque) {
        return Err("the plane does not list the format and modifier".into());
    }
    let framebuffer = probe.framebuffer(scanout, &buffer.dmabuf)?;
    let fd = scanout.surface.device_fd();
    let mut request = AtomicModeReq::new();
    probe.add_plane(
        &mut request,
        fd,
        info.handle,
        plane_values(scanout, framebuffer.handle(), buffer.source, buffer.target),
    )?;
    fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, request)
        .map_err(|error| error.to_string())?;
    Ok(u32::from(info.handle))
}

/// `rect` in Stagecraft's target pixels (rows from the bottom) as memory
/// rows of a `height` high output buffer, which the display shows upright.
pub(super) fn memory_rect([l, t, r, b]: [i32; 4], height: u32) -> [i32; 4] {
    let height = height as i32;
    [l, height - b, r, height - t]
}

/// Values for [`PLANE_PROPERTIES`]: `source` buffer pixels of `framebuffer`
/// shown at `target` output pixels.
fn plane_values(
    scanout: &Scanout,
    framebuffer: framebuffer::Handle,
    source: [f32; 4],
    target: [i32; 4],
) -> [u64; 10] {
    let fixed = |value: f32| (f64::from(value) * 65536.0).round() as u64;
    let [l, t, r, b] = source;
    let [x0, y0, x1, y1] = target;
    [
        u64::from(u32::from(framebuffer)),
        u64::from(u32::from(scanout.output.crtc)),
        fixed(l),
        fixed(t),
        fixed(r - l),
        fixed(b - t),
        i64::from(x0) as u64,
        i64::from(y0) as u64,
        (x1 - x0) as u64,
        (y1 - y0) as u64,
    ]
}

fn enum_values<const N: usize>(
    info: &property::Info,
    names: [&str; N],
) -> [Option<u64>; N] {
    let entries = match info.value_type() {
        property::ValueType::Enum(values) => values.values().1.to_vec(),
        _ => Vec::new(),
    };
    names.map(|name| {
        entries
            .iter()
            .find(|entry| entry.name().to_str() == Ok(name))
            .map(|entry| entry.value())
    })
}

/// Reads all standard plane properties, optional `IN_FENCE_FD`, and optional
/// YCbCr colour properties in a single DRM property scan per plane.
fn query_plane_properties(fd: &DrmDeviceFd, plane: plane::Handle) -> CachedPlaneProperties {
    let properties = match fd.get_properties(plane) {
        Ok(properties) => properties,
        Err(error) => {
            return CachedPlaneProperties {
                standard: Err(error.to_string()),
                colour: None,
                in_fence_fd: None,
            };
        }
    };
    let (handles, _) = properties.as_props_and_values();
    let mut standard_handles: [Option<property::Handle>; 10] = [None; 10];
    let mut encoding: Option<(property::Handle, [Option<u64>; 3])> = None;
    let mut range: Option<(property::Handle, [Option<u64>; 2])> = None;
    let mut in_fence_fd: Option<property::Handle> = None;
    for &handle in handles {
        let Ok(info) = fd.get_property(handle) else {
            continue;
        };
        let Ok(name) = info.name().to_str() else {
            continue;
        };
        if let Some(index) = PLANE_PROPERTIES.iter().position(|&target| target == name) {
            standard_handles[index] = Some(handle);
        } else if name == "IN_FENCE_FD" {
            in_fence_fd = Some(handle);
        } else if name == "COLOR_ENCODING" {
            encoding = Some((
                handle,
                enum_values(
                    &info,
                    [
                        "ITU-R BT.601 YCbCr",
                        "ITU-R BT.709 YCbCr",
                        "ITU-R BT.2020 YCbCr",
                    ],
                ),
            ));
        } else if name == "COLOR_RANGE" {
            range = Some((
                handle,
                enum_values(&info, ["YCbCr limited range", "YCbCr full range"]),
            ));
        }
    }
    let mut resolved = [None; 10];
    let mut missing = None;
    for (index, handle) in standard_handles.into_iter().enumerate() {
        match handle {
            Some(handle) => resolved[index] = Some(handle),
            None => {
                missing = Some(PLANE_PROPERTIES[index]);
                break;
            }
        }
    }
    let standard = match missing {
        Some(name) => Err(format!(
            "plane {} has no {name} property",
            u32::from(plane)
        )),
        None => Ok(resolved.map(|handle| handle.expect("checked all ten plane properties"))),
    };
    let colour = encoding.zip(range).map(|((encoding, encodings), (range, ranges))| Colour {
        encoding,
        range,
        encodings,
        ranges,
    });
    CachedPlaneProperties {
        standard,
        colour,
        in_fence_fd,
    }
}

/// Logs the planes `scanout`'s CRTC can use, once per output name.
fn list_planes(scanout: &Scanout) {
    static LISTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    {
        let mut listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
        if listed.contains(&scanout.output.name) {
            return;
        }
        listed.push(scanout.output.name.clone());
    }
    let fd = scanout.surface.device_fd();
    let planes = scanout.surface.planes();
    let kinds = [
        ("primary", &planes.primary),
        ("cursor", &planes.cursor),
        ("overlay", &planes.overlay),
    ];
    for (kind, infos) in kinds {
        for info in infos {
            let mut fourccs = Vec::new();
            let mut modifiers = Vec::new();
            for format in info.formats.iter() {
                if !fourccs.contains(&format.code) {
                    fourccs.push(format.code);
                }
                if !modifiers.contains(&format.modifier) {
                    modifiers.push(format.modifier);
                }
            }
            info!(
                output = scanout.output.name,
                kind,
                plane = u32::from(info.handle),
                in_use = info.handle == scanout.surface.plane(),
                zpos = ?info.zpos,
                fourccs = ?fourccs,
                modifiers = ?modifiers,
                properties = %properties(fd, info.handle),
                "planes: inventory"
            );
        }
    }
}

fn properties(fd: &DrmDeviceFd, plane: plane::Handle) -> String {
    let Ok(properties) = fd.get_properties(plane) else {
        return "unreadable".into();
    };
    let (handles, _) = properties.as_props_and_values();
    let mut names = Vec::new();
    for &handle in handles {
        if let Ok(info) = fd.get_property(handle)
            && let Ok(name) = info.name().to_str()
        {
            names.push(name.to_owned());
        }
    }
    names.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::allocator::{Fourcc, Modifier};

    fn key(
        code: Fourcc,
        size: (u32, u32),
        transparent: bool,
        overlay: Option<[i32; 4]>,
        ycbcr: Option<Ycbcr>,
    ) -> DirectKey {
        DirectKey::from_parts(
            Format {
                code,
                modifier: Modifier::Linear,
            },
            size,
            [0.0, 0.0, size.0 as f32, size.1 as f32],
            [0, 0, size.0 as i32, size.1 as i32],
            ycbcr,
            transparent,
            overlay,
            None,
            size,
        )
    }

    #[test]
    fn accepted_direct_cache_promotes_hits_and_evicts_oldest() {
        let mut probe = PlaneProbe::default();
        let hot = key(Fourcc::Xrgb8888, (2560, 1440), false, None, None);
        probe.remember_accepted_direct(hot);
        for i in 1..TRIED {
            probe.remember_accepted_direct(key(
                Fourcc::Xrgb8888,
                (1000 + i as u32, 1440),
                false,
                None,
                None,
            ));
        }
        // Touch the first key so it moves to the most-recently-used end.
        assert!(probe.is_accepted_direct(&hot));
        let evicted = key(Fourcc::Xrgb8888, (1001, 1440), false, None, None);
        let newest = key(Fourcc::Xrgb8888, (3840, 2160), false, None, None);
        probe.remember_accepted_direct(newest);
        assert!(probe.is_accepted_direct(&hot));
        assert!(probe.is_accepted_direct(&newest));
        assert!(!probe.is_accepted_direct(&evicted));
    }

    #[test]
    fn direct_key_distinguishes_overlay_transparency_and_ycbcr() {
        let bare = key(Fourcc::Xrgb8888, (2560, 1440), false, None, None);
        let opaque_overlay = key(
            Fourcc::Xrgb8888,
            (2560, 1440),
            false,
            Some([0, 0, 512, 128]),
            None,
        );
        let transparent_overlay = key(
            Fourcc::Xrgb8888,
            (2560, 1440),
            true,
            Some([0, 0, 512, 128]),
            None,
        );
        let yuv = key(
            Fourcc::Nv12,
            (2560, 1440),
            false,
            None,
            Some(Ycbcr {
                encoding: Encoding::Bt709,
                full_range: false,
            }),
        );
        assert_ne!(bare, opaque_overlay);
        assert_ne!(opaque_overlay, transparent_overlay);
        assert_ne!(bare, yuv);
        assert!(opaque_overlay.matches_primary(
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Linear,
            },
            (2560, 1440),
            [0.0, 0.0, 2560.0, 1440.0],
            [0, 0, 2560, 1440],
            None,
        ));
    }

    #[test]
    fn defer_until_waits_for_settle_before_probing() {
        let since = Instant::now();
        let before = since + plane_candidates::SETTLE - Duration::from_millis(1);
        let exact = since + plane_candidates::SETTLE;
        let after = exact + Duration::from_millis(10);
        assert_eq!(defer_until(before, since), Some(exact));
        assert_eq!(defer_until(exact, since), None);
        assert_eq!(defer_until(after, since), None);
    }

    #[test]
    fn probe_again_clears_seen_deferred_and_cached_acceptances() {
        let mut probe = PlaneProbe::default();
        let bare = key(Fourcc::Xrgb8888, (2560, 1440), false, None, None);
        probe.seen = 7;
        probe.deferred = Some((8, Instant::now() + plane_candidates::SETTLE));
        probe.remember_accepted_direct(bare);
        probe.probe_again();
        assert_eq!(probe.seen, 0);
        assert!(probe.deferred.is_none());
        assert!(!probe.is_accepted_direct(&bare));
    }
}
