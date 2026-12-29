//! Authorized output rendering, raster handoff, and scanout ownership.

use super::*;
use std::sync::atomic::AtomicU64;

// Capture revisions describe scene content, not the repair work required by a
// reused buffer. Keep them unique across renderer/topology generations too.
static NEXT_CAPTURE_REVISION: AtomicU64 = AtomicU64::new(1);
static NEXT_RENDER_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_render_request_id() -> u64 {
    loop {
        let id = NEXT_RENDER_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn next_capture_revision() -> u64 {
    loop {
        let revision = NEXT_CAPTURE_REVISION.fetch_add(1, Ordering::Relaxed);
        if revision != 0 {
            return revision;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BufferState {
    Free,
    Rendering,
    /// Claimed synchronously on the compositor thread for a zero-Flutter
    /// Stagecraft retained scene replay (never touched by Flutter's raster
    /// abandonment reaper).
    Replaying,
    /// The source writer has submitted; an asynchronous transfer still owns it.
    Transferring,
    Ready,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RenderTargetBlocked {
    UnknownView,
    SizeMismatch { expected: PixelSize },
    MissingAuthorization,
    ReadyHandoff,
    NoFreeSlot,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OutputPoolDescriptor<'a> {
    pub(super) output_id: OutputId,
    pub(super) render_view_id: RenderViewId,
    pub(super) configuration_generation: u64,
    pub(super) size: PixelSize,
    pub(super) initial_scanout: usize,
    pub(super) framebuffers: &'a [u32],
}

#[derive(Debug)]
pub(super) struct OutputBufferSlot {
    pub(super) framebuffer: u32,
    pub(super) state: BufferState,
    pub(super) output_refs: usize,
    pub(super) fence: Option<OwnedFd>,
    /// Pixels actually repainted while producing the Ready generation. This
    /// is distinct from `damage`, which is the repair history the slot still
    /// needs before it can represent the newest scene.
    pub(super) ready_damage: Option<DamageRegion>,
    pub(super) damage: DamageRegion,
    pub(super) rendered_at: Option<Instant>,
    pub(super) ready_transaction: u64,
    pub(super) feedback: Vec<crate::surface_feedback::SurfaceFeedback>,
    pub(super) request: Option<OutputFrameRequest>,
    /// The Ready generation goes direct (block 3).
    pub(super) direct: Option<denial_stagecraft::plane_candidates::Direct>,
}

#[derive(Debug)]
pub(super) struct OutputBufferPool {
    pub(super) output_id: OutputId,
    pub(super) render_view_id: RenderViewId,
    pub(super) configuration_generation: u64,
    pub(super) size: PixelSize,
    pub(super) slots: Vec<OutputBufferSlot>,
    pub(super) authorized_request: Option<AuthorizedOutputRequest>,
    capture_revision: u64,
    /// The buffer of the newest frame, unless that frame went direct: what
    /// an output rotation takes as its snapshot.
    shown: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AuthorizedOutputRequest {
    pub(super) request: OutputFrameRequest,
    pub(super) authorized_at: Instant,
    pub(super) completion_id: Option<u64>,
}

#[derive(Debug)]
pub(super) struct OutputBufferBroker {
    pub(super) pools: Vec<OutputBufferPool>,
    pub(super) transaction: u64,
    /// Whether any view presented, started a transfer, or retired an unchanged
    /// no-op frame in the current raster transaction.
    completed_in_transaction: bool,
    /// Requests the raster thread has begun and not completed. A scene rebuild
    /// begins the requests that joined it as well as its own.
    active_completion_ids: Vec<u64>,
}

#[derive(Debug)]
pub struct ReadyOutputFrame {
    pub output_id: OutputId,
    pub render_view_id: RenderViewId,
    pub configuration_generation: u64,
    pub index: usize,
    pub fence: Option<OwnedFd>,
    pub damage: DamageRegion,
    pub(crate) capture_revision: u64,
    pub rendered_at: Option<Instant>,
    pub(crate) raster_transaction: u64,
    pub request: OutputFrameRequest,
    pub(crate) feedback: Vec<crate::surface_feedback::SurfaceFeedback>,
    /// The game buffer for the primary plane and the region of this buffer
    /// for an overlay; only that region of this buffer was drawn.
    pub(crate) direct: Option<denial_stagecraft::plane_candidates::Direct>,
    /// True when produced by Stagecraft's zero-Flutter retained scene replay
    /// path rather than a normal Flutter raster pass.
    pub(crate) retained_replay: bool,
}

/// What a slot keeps once its frame is rendered: the fence that signals
/// completion, when rendering finished, and the client feedback it carries.
pub(super) struct FrameCompletion {
    pub(super) fence: Option<OwnedFd>,
    pub(super) rendered_at: Option<Instant>,
    pub(super) feedback: Vec<crate::surface_feedback::SurfaceFeedback>,
    pub(super) direct: Option<denial_stagecraft::plane_candidates::Direct>,
}

impl OutputBufferBroker {
    pub(super) fn new<'a>(
        descriptors: impl IntoIterator<Item = OutputPoolDescriptor<'a>>,
    ) -> Result<Self, &'static str> {
        let mut output_ids = HashSet::default();
        let mut render_view_ids = HashSet::default();
        let mut framebuffers = HashSet::default();
        let mut pools = Vec::new();
        let mut generation = None;
        for descriptor in descriptors {
            if descriptor.configuration_generation == 0
                || generation.is_some_and(|value| value != descriptor.configuration_generation)
                || !output_ids.insert(descriptor.output_id)
                || !render_view_ids.insert(descriptor.render_view_id)
                || descriptor.size.width == 0
                || descriptor.size.height == 0
                || descriptor.initial_scanout >= descriptor.framebuffers.len()
                || descriptor.framebuffers.len() < 3
                || descriptor
                    .framebuffers
                    .iter()
                    .any(|framebuffer| *framebuffer == 0 || !framebuffers.insert(*framebuffer))
            {
                return Err("invalid physical output framebuffer pool");
            }
            generation = Some(descriptor.configuration_generation);
            let slots = descriptor
                .framebuffers
                .iter()
                .copied()
                .enumerate()
                .map(|(index, framebuffer)| OutputBufferSlot {
                    framebuffer,
                    state: BufferState::Free,
                    output_refs: usize::from(index == descriptor.initial_scanout),
                    fence: None,
                    ready_damage: None,
                    damage: DamageRegion::full(descriptor.size.width, descriptor.size.height),
                    rendered_at: None,
                    ready_transaction: 0,
                    feedback: Vec::new(),
                    request: None,
                    direct: None,
                })
                .collect();
            pools.push(OutputBufferPool {
                output_id: descriptor.output_id,
                render_view_id: descriptor.render_view_id,
                configuration_generation: descriptor.configuration_generation,
                size: descriptor.size,
                slots,
                authorized_request: None,
                capture_revision: next_capture_revision(),
                shown: None,
            });
        }
        if pools.is_empty() {
            return Err("physical output framebuffer pools are empty");
        }
        pools.sort_by_key(|pool| pool.render_view_id);
        Ok(Self {
            pools,
            transaction: 0,
            completed_in_transaction: false,
            active_completion_ids: Vec::new(),
        })
    }

    pub(super) fn begin_transaction(&mut self) {
        self.transaction = self.transaction.wrapping_add(1).max(1);
        self.completed_in_transaction = false;
        self.retire_abandoned_renders();
    }

    pub(super) fn completed_in_transaction(&self) -> bool {
        self.completed_in_transaction
    }

    /// Frees targets whose raster task ended without marking them ready. Call
    /// only on the render thread between raster tasks.
    pub(super) fn retire_abandoned_renders(&mut self) -> usize {
        let mut retired = 0;
        for pool in &mut self.pools {
            for slot in &mut pool.slots {
                if slot.state == BufferState::Rendering && slot.output_refs == 0 {
                    slot.damage.invalidate();
                    slot.state = BufferState::Free;
                    slot.fence = None;
                    slot.ready_damage = None;
                    slot.rendered_at = None;
                    slot.ready_transaction = 0;
                    slot.request = None;
                    slot.direct = None;
                    retired += 1;
                }
            }
        }
        retired
    }

    pub(super) fn target_available(&self, output: OutputId) -> bool {
        self.pools
            .iter()
            .find(|pool| pool.output_id == output)
            .is_some_and(|pool| {
                pool.authorized_request.is_none()
                    && !pool
                        .slots
                        .iter()
                        .any(|slot| slot.state != BufferState::Free)
                    && pool
                        .slots
                        .iter()
                        .any(|slot| slot.state == BufferState::Free && slot.output_refs == 0)
            })
    }

    pub(super) fn authorize(
        &mut self,
        request: OutputFrameRequest,
        now: Instant,
        completion_id: Option<u64>,
    ) -> Option<i64> {
        if request.dirty_serial == 0 || !self.target_available(request.tick.output) {
            return None;
        }
        let pool = self
            .pools
            .iter_mut()
            .find(|pool| pool.output_id == request.tick.output)?;
        pool.authorized_request = Some(AuthorizedOutputRequest {
            request,
            authorized_at: now,
            completion_id,
        });
        Some(pool.render_view_id.get())
    }

    pub(super) fn cancel_authorizations(&mut self, render_view_ids: &[i64]) {
        for pool in &mut self.pools {
            if render_view_ids.contains(&pool.render_view_id.get()) {
                pool.authorized_request = None;
            }
        }
    }

    pub(super) fn expire_authorizations(&mut self, now: Instant) -> usize {
        const COMPLETION_AUTHORIZATION_WATCHDOG: Duration = Duration::from_secs(2);
        let mut expired = 0;
        let mut expired_completion_ids = Vec::new();
        for pool in &mut self.pools {
            let Some(authorization) = pool.authorized_request else {
                continue;
            };
            let elapsed = now.saturating_duration_since(authorization.authorized_at);
            match authorization.completion_id {
                None => {
                    if elapsed >= authorization.request.tick.interval.saturating_mul(2) {
                        pool.authorized_request = None;
                        expired += 1;
                    }
                }
                Some(completion_id) => {
                    let watchdog = authorization
                        .request
                        .tick
                        .interval
                        .saturating_mul(10)
                        .max(COMPLETION_AUTHORIZATION_WATCHDOG);
                    if elapsed >= watchdog {
                        warn!(
                            output = ?pool.output_id,
                            completion_id,
                            elapsed_ms = elapsed.as_millis() as u64,
                            "expired completion-tagged output authorization after watchdog timeout"
                        );
                        pool.authorized_request = None;
                        expired_completion_ids.push(completion_id);
                        expired += 1;
                    }
                }
            }
        }
        for completion_id in expired_completion_ids {
            let still_referenced = self.pools.iter().any(|pool| {
                pool.authorized_request
                    .is_some_and(|authorization| authorization.completion_id == Some(completion_id))
            });
            if !still_referenced {
                self.active_completion_ids
                    .retain(|&active| active != completion_id);
            }
        }
        expired
    }

    pub(super) fn begin_authorization(&mut self, completion_id: u64) {
        if !self.active_completion_ids.contains(&completion_id) {
            self.active_completion_ids.push(completion_id);
        }
    }

    pub(super) fn complete_authorization(&mut self, completion_id: u64) -> usize {
        self.active_completion_ids
            .retain(|&active| active != completion_id);
        let mut released = 0;
        for pool in &mut self.pools {
            if pool
                .authorized_request
                .is_some_and(|authorization| authorization.completion_id == Some(completion_id))
            {
                pool.authorized_request = None;
                released += 1;
            }
        }
        released
    }

    pub(super) fn acquire(
        &mut self,
        render_view_id: i64,
        size: PixelSize,
    ) -> Result<u32, RenderTargetBlocked> {
        let Some(pool) = self
            .pools
            .iter_mut()
            .find(|pool| pool.render_view_id.get() == render_view_id)
        else {
            return Err(RenderTargetBlocked::UnknownView);
        };
        if pool.size != size {
            return Err(RenderTargetBlocked::SizeMismatch {
                expected: pool.size,
            });
        }
        let Some(authorization) = pool.authorized_request else {
            return Err(RenderTargetBlocked::MissingAuthorization);
        };
        if authorization
            .completion_id
            .is_some_and(|id| !self.active_completion_ids.contains(&id))
        {
            return Err(RenderTargetBlocked::MissingAuthorization);
        }
        if pool
            .slots
            .iter()
            .any(|slot| slot.state == BufferState::Ready)
        {
            return Err(RenderTargetBlocked::ReadyHandoff);
        }
        let Some(slot_index) = pool
            .slots
            .iter()
            .position(|slot| slot.state == BufferState::Free && slot.output_refs == 0)
        else {
            return Err(RenderTargetBlocked::NoFreeSlot);
        };
        pool.authorized_request = None;
        let slot = &mut pool.slots[slot_index];
        slot.state = BufferState::Rendering;
        slot.fence = None;
        slot.ready_damage = None;
        slot.rendered_at = None;
        slot.ready_transaction = 0;
        slot.direct = None;
        slot.request = Some(authorization.request);
        Ok(slot.framebuffer)
    }

    pub(super) fn validate_backing_store(
        &self,
        render_view_id: i64,
        framebuffer: u32,
        size: PixelSize,
    ) -> bool {
        self.pools.iter().any(|pool| {
            pool.render_view_id.get() == render_view_id
                && pool.size == size
                && pool
                    .slots
                    .iter()
                    .any(|slot| slot.framebuffer == framebuffer)
        })
    }

    pub(super) fn request_must_present(&self, render_view_id: i64, framebuffer: u32) -> bool {
        self.pools
            .iter()
            .find(|pool| pool.render_view_id.get() == render_view_id)
            .and_then(|pool| {
                pool.slots
                    .iter()
                    .find(|slot| slot.framebuffer == framebuffer)
            })
            .and_then(|slot| slot.request)
            .is_none_or(|request| request.must_present)
    }

    /// Retires a Rendering slot whose composed frame changed nothing and did
    /// not require a KMS flip. The slot returns to Free with its repair damage
    /// intact so later frames stay pixel-exact, and the caller notifies the
    /// frame scheduler to retire the output's dirty serial.
    pub(super) fn complete_noop(
        &mut self,
        render_view_id: i64,
        framebuffer: u32,
    ) -> Option<(OutputId, u64)> {
        let pool = self
            .pools
            .iter_mut()
            .find(|pool| pool.render_view_id.get() == render_view_id)?;
        let slot = pool
            .slots
            .iter_mut()
            .find(|slot| slot.framebuffer == framebuffer && slot.state == BufferState::Rendering)?;
        let request = slot.request.take()?;
        slot.state = BufferState::Free;
        slot.fence = None;
        slot.ready_damage = None;
        slot.rendered_at = None;
        slot.ready_transaction = 0;
        slot.feedback.clear();
        slot.direct = None;
        self.completed_in_transaction = true;
        Some((pool.output_id, request.dirty_serial))
    }

    pub(super) fn begin_transfer(&mut self, framebuffer: u32) -> bool {
        let Some(slot) = self
            .pools
            .iter_mut()
            .flat_map(|pool| &mut pool.slots)
            .find(|slot| slot.framebuffer == framebuffer && slot.state == BufferState::Rendering)
        else {
            return false;
        };
        slot.state = BufferState::Transferring;
        self.completed_in_transaction = true;
        true
    }

    /// A transfer completes independently of Flutter's raster transaction.
    pub(super) fn finish_transfer(&mut self, framebuffer: u32) -> Vec<ReadyOutputFrame> {
        self.take_ready_frames(Some(framebuffer))
    }

    /// Publishes one framebuffer's ready frame immediately without waiting for
    /// other output views in the same raster transaction.
    pub(super) fn finish_framebuffer(&mut self, framebuffer: u32) -> Vec<ReadyOutputFrame> {
        let ready = self.take_ready_frames(Some(framebuffer));
        if !ready.is_empty() {
            self.completed_in_transaction = true;
        }
        ready
    }

    /// Acquires a free output target slot synchronously on the compositor
    /// thread for a zero-Flutter retained scene replay, returning its view ID,
    /// framebuffer handle, and existing repair damage.
    pub(super) fn acquire_for_replay(
        &mut self,
        output: OutputId,
        request: OutputFrameRequest,
    ) -> Option<(i64, u32, Vec<sys::FlutterRect>)> {
        if request.dirty_serial == 0 || !self.target_available(output) {
            return None;
        }
        let pool = self
            .pools
            .iter_mut()
            .find(|pool| pool.output_id == output)?;
        let slot_index = pool
            .slots
            .iter()
            .position(|slot| slot.state == BufferState::Free && slot.output_refs == 0)?;
        let view_id = pool.render_view_id.get();
        let slot = &mut pool.slots[slot_index];
        slot.state = BufferState::Replaying;
        slot.fence = None;
        slot.ready_damage = None;
        slot.rendered_at = None;
        slot.ready_transaction = 0;
        slot.feedback.clear();
        slot.direct = None;
        slot.request = Some(request);
        let mut existing_damage = Vec::new();
        slot.damage.write_flutter(&mut existing_damage);
        Some((view_id, slot.framebuffer, existing_damage))
    }

    /// Cancels an in-progress retained scene replay slot without losing its
    /// repair damage so Flutter can immediately acquire it cleanly.
    pub(super) fn cancel_replay(&mut self, render_view_id: i64, framebuffer: u32) {
        let Some(pool) = self
            .pools
            .iter_mut()
            .find(|pool| pool.render_view_id.get() == render_view_id)
        else {
            return;
        };
        let Some(slot) = pool
            .slots
            .iter_mut()
            .find(|slot| slot.framebuffer == framebuffer && slot.state == BufferState::Replaying)
        else {
            return;
        };
        slot.state = BufferState::Free;
        slot.fence = None;
        slot.ready_damage = None;
        slot.rendered_at = None;
        slot.ready_transaction = 0;
        slot.feedback.clear();
        slot.direct = None;
        slot.request = None;
    }

    /// Finalizes a retained scene replay slot, updating sibling repair damage
    /// and returning the `ReadyOutputFrame` directly to the compositor thread.
    pub(super) fn complete_replay(
        &mut self,
        render_view_id: i64,
        framebuffer: u32,
        frame_damage: &[sys::FlutterRect],
        buffer_damage: &[sys::FlutterRect],
        completion: FrameCompletion,
    ) -> Option<ReadyOutputFrame> {
        if !self.mark_ready_with_feedback(
            render_view_id,
            framebuffer,
            frame_damage,
            buffer_damage,
            completion,
        ) {
            return None;
        }
        let mut ready = self
            .take_ready_frames(Some(framebuffer))
            .into_iter()
            .next()?;
        ready.retained_replay = true;
        Some(ready)
    }

    pub(super) fn mark_ready_with_feedback(
        &mut self,
        render_view_id: i64,
        framebuffer: u32,
        frame_damage: &[sys::FlutterRect],
        buffer_damage: &[sys::FlutterRect],
        completion: FrameCompletion,
    ) -> bool {
        let Some(pool) = self
            .pools
            .iter_mut()
            .find(|pool| pool.render_view_id.get() == render_view_id)
        else {
            return false;
        };
        let Some(index) = pool
            .slots
            .iter()
            .position(|slot| slot.framebuffer == framebuffer)
        else {
            return false;
        };
        if !matches!(
            pool.slots[index].state,
            BufferState::Rendering | BufferState::Replaying | BufferState::Transferring
        ) || pool
            .slots
            .iter()
            .enumerate()
            .any(|(other_index, slot)| other_index != index && slot.state == BufferState::Ready)
        {
            return false;
        }
        let mut frame_damage_region = DamageRegion::empty(pool.size.width, pool.size.height);
        frame_damage_region.replace_from_flutter(frame_damage);
        if frame_damage_region.rect_count() != 0 {
            pool.capture_revision = next_capture_revision();
        }
        let mut buffer_damage_region = DamageRegion::empty(pool.size.width, pool.size.height);
        buffer_damage_region.replace_from_flutter(buffer_damage);
        for (other_index, slot) in pool.slots.iter_mut().enumerate() {
            if other_index != index {
                slot.damage.union(&frame_damage_region);
            }
        }
        pool.shown = completion.direct.is_none().then_some(framebuffer);
        let slot = &mut pool.slots[index];
        slot.damage.clear();
        slot.ready_damage = Some(buffer_damage_region);
        slot.state = BufferState::Ready;
        slot.fence = completion.fence;
        slot.rendered_at = completion.rendered_at;
        slot.feedback = completion.feedback;
        slot.direct = completion.direct;
        slot.ready_transaction = self.transaction;
        true
    }

    pub(super) fn finish_transaction(&mut self) -> Vec<ReadyOutputFrame> {
        let ready = self.take_ready_frames(None);
        if !ready.is_empty() {
            self.completed_in_transaction = true;
        }
        ready
    }

    fn take_ready_frames(&mut self, framebuffer: Option<u32>) -> Vec<ReadyOutputFrame> {
        let transaction = self.transaction;
        let mut outputs = Vec::with_capacity(self.pools.len());
        for pool in &mut self.pools {
            let Some(index) = pool.slots.iter().position(|slot| {
                slot.state == BufferState::Ready
                    && match framebuffer {
                        Some(framebuffer) => slot.framebuffer == framebuffer,
                        None => slot.ready_transaction == transaction,
                    }
            }) else {
                continue;
            };
            let slot = &mut pool.slots[index];
            slot.state = BufferState::Pending;
            let raster_transaction = slot.ready_transaction;
            slot.ready_transaction = 0;
            let request = slot
                .request
                .take()
                .expect("a ready output must retain its timeline request");
            outputs.push(ReadyOutputFrame {
                output_id: pool.output_id,
                render_view_id: pool.render_view_id,
                configuration_generation: pool.configuration_generation,
                index,
                capture_revision: pool.capture_revision,
                fence: slot.fence.take(),
                damage: slot
                    .ready_damage
                    .take()
                    .expect("a ready output must retain its raster damage"),
                rendered_at: slot.rendered_at.take(),
                raster_transaction,
                request,
                feedback: std::mem::take(&mut slot.feedback),
                direct: slot.direct.take(),
                retained_replay: false,
            });
        }
        outputs
    }

    /// Every buffer of `render_view_id` repaints whole when next drawn.
    pub(super) fn damage_all(&mut self, render_view_id: i64) {
        if let Some(pool) = self
            .pools
            .iter_mut()
            .find(|pool| pool.render_view_id.get() == render_view_id)
        {
            for slot in &mut pool.slots {
                slot.damage = DamageRegion::full(pool.size.width, pool.size.height);
            }
        }
    }

    /// The buffer of `render_view_id`'s newest frame, unless that frame
    /// went direct.
    pub(super) fn shown_framebuffer(&self, render_view_id: i64) -> Option<u32> {
        self.pools
            .iter()
            .find(|pool| pool.render_view_id.get() == render_view_id)?
            .shown
    }

    pub(super) fn populate_existing_damage(
        &self,
        framebuffer: isize,
        output: &mut Vec<sys::FlutterRect>,
    ) -> bool {
        let Ok(framebuffer) = u32::try_from(framebuffer) else {
            return false;
        };
        let Some(slot) = self
            .pools
            .iter()
            .flat_map(|pool| &pool.slots)
            .find(|slot| slot.framebuffer == framebuffer)
        else {
            return false;
        };
        slot.damage.write_flutter(output);
        true
    }

    pub(super) fn publish(&mut self, output: &ReadyOutputFrame) -> Result<(), &'static str> {
        let slot = self
            .pools
            .iter_mut()
            .find(|pool| pool.output_id == output.output_id)
            .and_then(|pool| pool.slots.get_mut(output.index))
            .ok_or("Flutter output publication slot is out of range")?;
        if slot.state != BufferState::Pending || slot.output_refs != 0 {
            return Err("Flutter output publication slot is not exclusively pending");
        }
        slot.state = BufferState::Free;
        slot.output_refs = 1;
        Ok(())
    }

    pub(super) fn release_output(
        &mut self,
        output: OutputId,
        index: usize,
    ) -> Result<(), &'static str> {
        let slot = self
            .pools
            .iter_mut()
            .find(|pool| pool.output_id == output)
            .and_then(|pool| pool.slots.get_mut(index))
            .ok_or("Flutter released output slot is out of range")?;
        if slot.output_refs == 0 {
            return Err("released a Flutter buffer without an output owner");
        }
        slot.output_refs -= 1;
        Ok(())
    }

    pub(super) fn retain_output(
        &mut self,
        output: OutputId,
        index: usize,
    ) -> Result<(), &'static str> {
        let slot = self
            .pools
            .iter_mut()
            .find(|pool| pool.output_id == output)
            .and_then(|pool| pool.slots.get_mut(index))
            .ok_or("Flutter retained output slot is out of range")?;
        if slot.state != BufferState::Free || slot.output_refs == 0 {
            return Err("retained a Flutter buffer without a published output owner");
        }
        slot.output_refs = slot
            .output_refs
            .checked_add(1)
            .ok_or("Flutter output reference count overflow")?;
        Ok(())
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use crate::frame_scheduler::FrameTick;

    fn transfer_broker() -> (OutputBufferBroker, OutputId, RenderViewId, PixelSize, u32) {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_millis(16),
                effective_interval: Duration::from_millis(16),
                interval: Duration::from_millis(16),
                render_deadline: now,
                presentation_target: now + Duration::from_millis(16),
            },
            dirty_serial: 1,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        broker.begin_transaction();
        assert_eq!(broker.authorize(request, now, None), Some(view.get()));
        let framebuffer = broker.acquire(view.get(), size).unwrap();
        assert!(broker.begin_transfer(framebuffer));
        (broker, output, view, size, framebuffer)
    }

    #[test]
    fn transfer_source_stays_pinned_across_raster_transactions_and_failures() {
        let (mut broker, output, _, _, framebuffer) = transfer_broker();
        assert!(!broker.begin_transfer(framebuffer));
        assert!(broker.finish_transaction().is_empty());
        for _ in 0..3 {
            broker.begin_transaction();
            assert!(!broker.target_available(output));
            assert!(broker.finish_transaction().is_empty());
            assert!(broker.finish_transfer(framebuffer).is_empty());
        }
        assert_eq!(
            broker.pools[0]
                .slots
                .iter()
                .find(|slot| slot.framebuffer == framebuffer)
                .unwrap()
                .state,
            BufferState::Transferring
        );
    }

    #[test]
    fn late_transfer_publishes_only_the_destination_completion_and_retains_scanout() {
        use std::os::fd::AsRawFd;
        let (mut broker, output, view, _, framebuffer) = transfer_broker();
        broker.begin_transaction();
        let final_fence: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let final_fd = final_fence.as_raw_fd();
        let full = [sys::FlutterRect {
            left: 0.0,
            top: 0.0,
            right: 64.0,
            bottom: 64.0,
        }];
        assert!(broker.mark_ready_with_feedback(
            view.get(),
            framebuffer,
            &full,
            &full,
            FrameCompletion {
                fence: Some(final_fence),
                rendered_at: None,
                feedback: Vec::new(),
                direct: None,
            },
        ));
        let mut ready = broker.finish_transfer(framebuffer);
        assert_eq!(ready.len(), 1);
        let frame = ready.pop().unwrap();
        assert_eq!(frame.fence.as_ref().unwrap().as_raw_fd(), final_fd);
        assert_eq!(frame.output_id, output);
        assert_eq!(frame.request.tick.sequence, 1);
        assert!(broker.finish_transfer(framebuffer).is_empty());
        broker.publish(&frame).unwrap();
        assert_eq!(broker.pools[0].slots[frame.index].output_refs, 1);
    }

    #[test]
    fn delayed_render_waits_for_matching_completion_instead_of_expiring() {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_micros(4167),
                effective_interval: Duration::from_micros(4167),
                interval: Duration::from_micros(4167),
                render_deadline: now,
                presentation_target: now + Duration::from_micros(4167),
            },
            dirty_serial: 1,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        assert_eq!(broker.authorize(request, now, Some(41)), Some(view.get()));
        assert_eq!(
            broker.expire_authorizations(now + Duration::from_secs(1)),
            0
        );
        assert!(!broker.target_available(output));
        assert_eq!(
            broker.acquire(view.get(), size),
            Err(RenderTargetBlocked::MissingAuthorization)
        );
        broker.begin_authorization(41);
        assert!(broker.acquire(view.get(), size).is_ok());
        broker.begin_transaction(); // Abandoned raster work is retired normally.
        assert!(broker.target_available(output));
        assert_eq!(broker.authorize(request, now, Some(42)), Some(view.get()));
        assert_eq!(broker.complete_authorization(41), 0);
        assert!(!broker.target_available(output));
        assert_eq!(broker.complete_authorization(42), 1);
        assert!(broker.target_available(output));
    }

    #[test]
    fn a_rebuild_draws_the_requests_that_joined_it() {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_micros(4167),
                effective_interval: Duration::from_micros(4167),
                interval: Duration::from_micros(4167),
                render_deadline: now,
                presentation_target: now + Duration::from_micros(4167),
            },
            dirty_serial: 1,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        // Request 41 joined rebuild 42, which begins it before itself.
        assert_eq!(broker.authorize(request, now, Some(41)), Some(view.get()));
        broker.begin_authorization(41);
        broker.begin_authorization(42);
        assert!(broker.acquire(view.get(), size).is_ok());
        broker.complete_authorization(42);
        broker.complete_authorization(41);
        assert!(broker.active_completion_ids.is_empty());
    }

    #[test]
    fn raster_idle_retires_a_target_its_task_abandoned() {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_micros(4167),
                effective_interval: Duration::from_micros(4167),
                interval: Duration::from_micros(4167),
                render_deadline: now,
                presentation_target: now + Duration::from_micros(4167),
            },
            dirty_serial: 1,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        assert_eq!(broker.authorize(request, now, Some(41)), Some(view.get()));
        broker.begin_authorization(41);
        assert!(broker.acquire(view.get(), size).is_ok());
        assert_eq!(broker.complete_authorization(41), 0);
        assert!(!broker.target_available(output));
        assert_eq!(broker.retire_abandoned_renders(), 1);
        assert!(broker.target_available(output));
        assert_eq!(broker.retire_abandoned_renders(), 0);
    }

    #[test]
    fn repair_repaint_preserves_scene_revision_after_discarded_ready_frame() {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let initial_revision = broker.pools[0].capture_revision;
        let full = [sys::FlutterRect {
            left: 0.0,
            top: 0.0,
            right: 64.0,
            bottom: 64.0,
        }];
        let now = Instant::now();
        let mut render = |sequence, scene_damage: &[sys::FlutterRect]| {
            broker.begin_transaction();
            let request = OutputFrameRequest {
                tick: FrameTick {
                    output,
                    sequence,
                    nominal_interval: Duration::from_millis(16),
                    effective_interval: Duration::from_millis(16),
                    interval: Duration::from_millis(16),
                    render_deadline: now,
                    presentation_target: now + Duration::from_millis(16),
                },
                dirty_serial: sequence,
                lock_frame_token: 0,
                fingerprint_epoch: 0,
                cursor: Default::default(),
                must_present: true,
            };
            assert_eq!(broker.authorize(request, now, None), Some(view.get()));
            let framebuffer = broker.acquire(view.get(), size).unwrap();
            assert!(broker.mark_ready_with_feedback(
                view.get(),
                framebuffer,
                scene_damage,
                &full,
                FrameCompletion {
                    fence: None,
                    rendered_at: None,
                    feedback: Vec::new(),
                    direct: None,
                },
            ));
            let ready = broker.finish_transaction().pop().unwrap();
            broker.publish(&ready).unwrap();
            // Simulate an unreachable Ready frame being discarded before KMS
            // presents it. Its scene content must survive in the successor.
            broker.release_output(output, ready.index).unwrap();
            ready
        };
        let changed = render(1, &full);
        assert_ne!(changed.capture_revision, initial_revision);
        let repair = render(2, &[]);
        assert_eq!(repair.damage.rect_count(), 1);
        assert_eq!(repair.capture_revision, changed.capture_revision);
        let successor = render(3, &full);
        assert_ne!(successor.capture_revision, repair.capture_revision);
    }

    #[test]
    fn complete_noop_returns_slot_to_free_with_repair_damage_intact() {
        let output = OutputId(7);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_millis(16),
                effective_interval: Duration::from_millis(16),
                interval: Duration::from_millis(16),
                render_deadline: now,
                presentation_target: now + Duration::from_millis(16),
            },
            dirty_serial: 9,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: false,
        };
        broker.begin_transaction();
        assert_eq!(broker.authorize(request, now, None), Some(view.get()));
        let framebuffer = broker.acquire(view.get(), size).unwrap();
        assert!(!broker.request_must_present(view.get(), framebuffer));
        let damage_before = broker.pools[0]
            .slots
            .iter()
            .find(|slot| slot.framebuffer == framebuffer)
            .unwrap()
            .damage
            .rect_count();
        assert!(damage_before > 0);

        assert_eq!(
            broker.complete_noop(view.get(), framebuffer),
            Some((output, 9))
        );
        assert!(broker.completed_in_transaction());
        assert!(broker.target_available(output));
        let slot = broker.pools[0]
            .slots
            .iter()
            .find(|slot| slot.framebuffer == framebuffer)
            .unwrap();
        assert_eq!(slot.state, BufferState::Free);
        assert_eq!(slot.damage.rect_count(), damage_before);
        assert!(broker.finish_transaction().is_empty());
    }

    #[test]
    fn finish_framebuffer_publishes_one_view_without_waiting_for_other_views() {
        let out_a = OutputId(1);
        let out_b = OutputId(2);
        let view_a = RenderViewId::for_output(out_a).unwrap();
        let view_b = RenderViewId::for_output(out_b).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([
            OutputPoolDescriptor {
                output_id: out_a,
                render_view_id: view_a,
                configuration_generation: 1,
                size,
                initial_scanout: 0,
                framebuffers: &[11, 12, 13],
            },
            OutputPoolDescriptor {
                output_id: out_b,
                render_view_id: view_b,
                configuration_generation: 1,
                size,
                initial_scanout: 0,
                framebuffers: &[21, 22, 23],
            },
        ])
        .unwrap();
        let now = Instant::now();
        let make_request = |output, dirty_serial| OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_millis(16),
                effective_interval: Duration::from_millis(16),
                interval: Duration::from_millis(16),
                render_deadline: now,
                presentation_target: now + Duration::from_millis(16),
            },
            dirty_serial,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        broker.begin_transaction();
        assert_eq!(
            broker.authorize(make_request(out_a, 1), now, None),
            Some(view_a.get())
        );
        assert_eq!(
            broker.authorize(make_request(out_b, 2), now, None),
            Some(view_b.get())
        );
        let fb_a = broker.acquire(view_a.get(), size).unwrap();
        let fb_b = broker.acquire(view_b.get(), size).unwrap();

        let full = [sys::FlutterRect {
            left: 0.0,
            top: 0.0,
            right: 64.0,
            bottom: 64.0,
        }];
        assert!(broker.mark_ready_with_feedback(
            view_b.get(),
            fb_b,
            &full,
            &full,
            FrameCompletion {
                fence: None,
                rendered_at: None,
                feedback: Vec::new(),
                direct: None,
            },
        ));
        let ready_b = broker.finish_framebuffer(fb_b);
        assert_eq!(ready_b.len(), 1);
        assert_eq!(ready_b[0].output_id, out_b);
        assert!(broker.completed_in_transaction());
        // View A is still rendering in the same transaction.
        assert!(
            broker
                .pools
                .iter()
                .find(|pool| pool.output_id == out_a)
                .unwrap()
                .slots
                .iter()
                .any(|slot| slot.framebuffer == fb_a && slot.state == BufferState::Rendering)
        );
        // Finishing the transaction does not duplicate view B.
        assert!(broker.finish_transaction().is_empty());
    }

    #[test]
    fn completion_tagged_authorization_expires_after_watchdog_timeout() {
        let output = OutputId(9);
        let view = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(64, 64);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[31, 32, 33],
        }])
        .unwrap();
        let now = Instant::now();
        let request = OutputFrameRequest {
            tick: FrameTick {
                output,
                sequence: 1,
                nominal_interval: Duration::from_millis(16),
                effective_interval: Duration::from_millis(16),
                interval: Duration::from_millis(16),
                render_deadline: now,
                presentation_target: now + Duration::from_millis(16),
            },
            dirty_serial: 1,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
            cursor: Default::default(),
            must_present: true,
        };
        assert_eq!(broker.authorize(request, now, Some(77)), Some(view.get()));
        broker.begin_authorization(77);
        assert!(!broker.target_available(output));

        // Normal legacy expiry (2 * interval) must not drop a completion-tagged
        // authorization early.
        assert_eq!(
            broker.expire_authorizations(now + Duration::from_millis(500)),
            0
        );
        assert!(!broker.target_available(output));

        // Once the watchdog elapses, the lost completion callback is recovered
        // so the output can accept work again.
        assert_eq!(
            broker.expire_authorizations(now + Duration::from_secs(2)),
            1
        );
        assert!(broker.target_available(output));
        assert!(!broker.active_completion_ids.contains(&77));
    }

    #[test]
    fn replay_slot_lifecycle_preserves_damage_on_cancel_and_survives_abandoned_render_reap() {
        let output = OutputId(1);
        let view_id = RenderViewId::for_output(output).unwrap();
        let size = PixelSize::new(1920, 1080);
        let mut broker = OutputBufferBroker::new([OutputPoolDescriptor {
            output_id: output,
            render_view_id: view_id,
            configuration_generation: 1,
            size,
            initial_scanout: 0,
            framebuffers: &[11, 12, 13],
        }])
        .expect("broker");
        let now = Instant::now();
        let interval = Duration::from_millis(16);
        let request = OutputFrameRequest {
            tick: crate::frame_scheduler::FrameTick {
                output,
                sequence: 1,
                nominal_interval: interval,
                effective_interval: interval,
                interval,
                render_deadline: now,
                presentation_target: now + interval,
            },
            dirty_serial: 1,
            cursor: crate::frame_scheduler::FrameCursor::Absent,
            must_present: false,
            lock_frame_token: 0,
            fingerprint_epoch: 0,
        };

        // Acquire for replay -> target becomes busy and is immune to Flutter's
        // abandoned-render reaper running concurrently on another output.
        let (rv, fbo, existing) = broker
            .acquire_for_replay(output, request)
            .expect("replay slot");
        assert_eq!(rv, view_id.get());
        assert_eq!(fbo, 12);
        assert!(!existing.is_empty());
        assert!(!broker.target_available(output));
        assert_eq!(broker.retire_abandoned_renders(), 0);

        // Cancel replay -> slot returns Free with its damage intact so Flutter
        // can immediately acquire it cleanly.
        broker.cancel_replay(rv, fbo);
        assert!(broker.target_available(output));

        // Re-acquire and complete replay -> sibling slots accumulate frame damage
        // and the returned ReadyOutputFrame transitions through publish cleanly.
        let (rv, fbo, _) = broker
            .acquire_for_replay(output, request)
            .expect("replay slot 2");
        let rect = [sys::FlutterRect {
            left: 10.0,
            top: 20.0,
            right: 210.0,
            bottom: 120.0,
        }];
        let ready = broker
            .complete_replay(
                rv,
                fbo,
                &rect,
                &rect,
                FrameCompletion {
                    fence: None,
                    rendered_at: None,
                    feedback: Vec::new(),
                    direct: None,
                },
            )
            .expect("completed replay");
        assert_eq!(ready.output_id, output);
        assert_eq!(ready.index, 1);
        broker.publish(&ready).expect("publish replay output");
        assert!(broker.target_available(output));
        broker.release_output(output, ready.index).expect("release");
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VsyncRegistration {
    Accepted,
    Duplicate,
    AtCapacity,
}

#[derive(Debug, Default)]
pub(super) struct PendingVsyncBatons {
    values: VecDeque<isize>,
}

impl PendingVsyncBatons {
    pub(super) fn register(&mut self, baton: isize) -> VsyncRegistration {
        if self.values.contains(&baton) {
            return VsyncRegistration::Duplicate;
        }
        if self.values.len() == MAX_PENDING_VSYNC_BATONS {
            return VsyncRegistration::AtCapacity;
        }
        self.values.push_back(baton);
        VsyncRegistration::Accepted
    }

    pub(super) fn complete(&mut self, baton: isize) -> bool {
        let Some(index) = self.values.iter().position(|candidate| *candidate == baton) else {
            return false;
        };
        self.values.remove(index);
        true
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.values.is_empty()
    }

    pub(super) fn take_next(&mut self) -> Option<isize> {
        self.values.pop_front()
    }

    pub(super) fn restore_front(&mut self, baton: isize) {
        debug_assert!(self.values.len() < MAX_PENDING_VSYNC_BATONS);
        debug_assert!(!self.values.contains(&baton));
        self.values.push_front(baton);
    }

    pub(super) fn take_all(&mut self) -> VecDeque<isize> {
        mem::take(&mut self.values)
    }
}
