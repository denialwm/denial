use super::super::render_audit_enabled;
use super::focus::request_keyboard_focus;
use super::managed_window::{ManagedWindow, set_client_title_bar};
use super::window_management::{
    ManagedClientStateRequest, activate_window, apply_managed_client_state_request,
    deferred_move_restore, managed_client_grab_allowed, managed_client_move_grab_allowed,
};
use super::window_management::{
    activate_topmost_window, apply_managed_minimize, queue_client_window_placement_for_monitor,
    queue_restored_window_state, queue_window_placement, release_window_focus,
};
use super::*;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::calloop::EventSource;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::wayland::selection::{SelectionSource, SelectionTarget};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use std::collections::HashSet;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tracing::debug;

pub(super) const MAX_WAYLAND_CLIENTS: usize = 128;
const MAX_SURFACES_PER_CLIENT: usize = 1_024;
const MAX_WAYLAND_SURFACES: usize = 16_384;
// Core wayland.xml assigns wl_display.error.no_memory numeric value 2.
const WL_DISPLAY_NO_MEMORY: u32 = 2;

fn initial_toplevel_location(
    output: Option<Rectangle<i32, Logical>>,
    cascade_offset: i32,
) -> Point<i32, Logical> {
    let origin = output.map_or_else(|| Point::from((0, 0)), |output| output.loc);
    Point::from((
        origin.x.saturating_add(cascade_offset),
        origin.y.saturating_add(cascade_offset),
    ))
}

struct SurfaceCommitAudit {
    interval_started: Instant,
    commits: u64,
    visual_updates: u64,
    damage_commits: u64,
    callback_commits: u64,
    buffer_attach_commits: u64,
    buffer_remove_commits: u64,
    first_buffer_commits: u64,
    sampling_change_commits: u64,
}

impl Default for SurfaceCommitAudit {
    fn default() -> Self {
        Self {
            interval_started: Instant::now(),
            commits: 0,
            visual_updates: 0,
            damage_commits: 0,
            callback_commits: 0,
            buffer_attach_commits: 0,
            buffer_remove_commits: 0,
            first_buffer_commits: 0,
            sampling_change_commits: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct SurfaceCommitAuditSample {
    visual_update: bool,
    has_damage: bool,
    has_frame_callbacks: bool,
    buffer_attached: bool,
    buffer_removed: bool,
    first_buffer: bool,
    sampling_changed: bool,
}

fn record_surface_commit_audit(
    frontend: &WaylandFrontend,
    surface: &WlSurface,
    sample: SurfaceCommitAuditSample,
) {
    if !render_audit_enabled() {
        return;
    }

    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    let surface_id = frontend.surface_id(surface);
    let root_id = frontend.surface_id(&root);
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(SurfaceCommitAudit::default()));
        let mut audit = states
            .data_map
            .get::<Mutex<SurfaceCommitAudit>>()
            .expect("surface commit audit was just initialized")
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        audit.commits = audit.commits.saturating_add(1);
        audit.visual_updates = audit
            .visual_updates
            .saturating_add(u64::from(sample.visual_update));
        audit.damage_commits = audit
            .damage_commits
            .saturating_add(u64::from(sample.has_damage));
        audit.callback_commits = audit
            .callback_commits
            .saturating_add(u64::from(sample.has_frame_callbacks));
        audit.buffer_attach_commits = audit
            .buffer_attach_commits
            .saturating_add(u64::from(sample.buffer_attached));
        audit.buffer_remove_commits = audit
            .buffer_remove_commits
            .saturating_add(u64::from(sample.buffer_removed));
        audit.first_buffer_commits = audit
            .first_buffer_commits
            .saturating_add(u64::from(sample.first_buffer));
        audit.sampling_change_commits = audit
            .sampling_change_commits
            .saturating_add(u64::from(sample.sampling_changed));

        let elapsed = audit.interval_started.elapsed();
        if elapsed.as_secs_f64() < 1.0 {
            return;
        }
        info!(
            target: "deniald::render_audit",
            source = "wayland_commit",
            interval_ms = elapsed.as_secs_f64() * 1_000.0,
            ?surface_id,
            ?root_id,
            commits = audit.commits,
            visual_updates = audit.visual_updates,
            damage_commits = audit.damage_commits,
            callback_commits = audit.callback_commits,
            buffer_attach_commits = audit.buffer_attach_commits,
            buffer_remove_commits = audit.buffer_remove_commits,
            first_buffer_commits = audit.first_buffer_commits,
            sampling_change_commits = audit.sampling_change_commits,
            "Wayland surface commit audit"
        );
        *audit = SurfaceCommitAudit::default();
    });
}

fn try_reserve(counter: &AtomicUsize, limit: usize) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current < limit).then_some(current + 1)
        })
        .is_ok()
}

fn release(counter: &AtomicUsize, amount: usize) {
    if amount == 0 {
        return;
    }
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_sub(amount))
    });
}

#[derive(Default)]
pub(super) struct WaylandClientBudget {
    clients: AtomicUsize,
    surfaces: AtomicUsize,
}

impl WaylandClientBudget {
    pub(super) fn try_reserve_client(self: &Arc<Self>) -> Option<DenialClientState> {
        try_reserve(&self.clients, MAX_WAYLAND_CLIENTS).then(|| DenialClientState {
            compositor_state: CompositorClientState::default(),
            apps_scale: AtomicU64::new(1.0_f64.to_bits()),
            budget: Some(Arc::clone(self)),
            surfaces: Mutex::new(HashSet::new()),
            reservation_live: AtomicBool::new(true),
            peer_pid: None,
            peer_uid: None,
            chromium_browser: false,
            gecko_browser: false,
            own_dialog: false,
            security_context: None,
        })
    }
}

const fn commit_affects_published_scene(
    effectively_synchronized: bool,
    has_desktop_owner: bool,
    published_visual_update: bool,
) -> bool {
    // A synchronized subsurface commit only updates cached state. Its parent
    // commit publishes the complete transaction and marks the scene dirty.
    // Conversely, a cursor, drag icon, or otherwise untracked surface has no
    // representation in Flutter's desktop scene even when it has a buffer.
    !effectively_synchronized && has_desktop_owner && published_visual_update
}

const fn commit_has_visual_update(
    first_buffer: bool,
    buffer_attached: bool,
    buffer_removed: bool,
    sampling_changed: bool,
) -> bool {
    // wl_surface.damage describes how a newly pending buffer differs from
    // the current surface contents; it does not itself provide new contents.
    // In particular, Moonlight's independent frame-callback pacer commits
    // damage at output refresh even though its renderer only attaches a new
    // stream buffer at the configured stream rate. Publishing those
    // damage-only commits would resample an unchanged external texture.
    first_buffer || buffer_attached || buffer_removed || sampling_changed
}

const fn surface_commit_kind(
    first_buffer: bool,
    buffer_attached: bool,
    buffer_removed: bool,
    sampling_changed: bool,
) -> Option<super::SurfaceCommitKind> {
    if !commit_has_visual_update(
        first_buffer,
        buffer_attached,
        buffer_removed,
        sampling_changed,
    ) {
        return None;
    }
    if buffer_attached && !first_buffer && !buffer_removed && !sampling_changed {
        Some(super::SurfaceCommitKind::BufferOnly)
    } else {
        Some(super::SurfaceCommitKind::Metadata)
    }
}

fn opaque_regions_signature(regions: Option<&[Rectangle<i32, Logical>]>) -> (usize, u64) {
    let Some(regions) = regions else {
        return (0, 0);
    };
    // Stable, allocation-free FNV-1a over the normalized renderer regions.
    // This runs on the compositor thread, including Chromium's 240 Hz buffer
    // path, so keep it proportional only to the usually tiny region list.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for rect in regions {
        for value in [rect.loc.x, rect.loc.y, rect.size.w, rect.size.h] {
            hash ^= u64::from(value as u32);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    (regions.len(), hash)
}

pub(super) struct DenialClientState {
    pub(super) peer_pid: Option<i32>,
    pub(super) peer_uid: Option<u32>,
    /// A Chromium-based browser: see `app_specific`.
    pub(super) chromium_browser: bool,
    /// A Gecko-based browser: see `app_specific`.
    pub(super) gecko_browser: bool,
    /// One of Denial's own dialogs: see `own_dialogs`.
    pub(super) own_dialog: bool,
    /// Attached when the client connected through a `wp_security_context_v1`
    /// sandbox listener.
    pub(super) security_context: Option<super::security_context::SecurityContext>,
    compositor_state: CompositorClientState,
    /// `f64` bits of the scale this client draws apps at; see `app_scale`.
    apps_scale: AtomicU64,
    budget: Option<Arc<WaylandClientBudget>>,
    surfaces: Mutex<HashSet<ObjectId>>,
    reservation_live: AtomicBool,
}

impl Default for DenialClientState {
    fn default() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            apps_scale: AtomicU64::new(1.0_f64.to_bits()),
            budget: None,
            surfaces: Mutex::new(HashSet::new()),
            reservation_live: AtomicBool::new(true),
            peer_pid: None,
            peer_uid: None,
            chromium_browser: false,
            gecko_browser: false,
            own_dialog: false,
            security_context: None,
        }
    }
}

impl DenialClientState {
    /// Draws this client `scale` times larger than the screen's scale.
    pub(super) fn set_apps_scale(&self, scale: f64) {
        self.apps_scale.store(scale.to_bits(), Ordering::Release);
        self.compositor_state.set_client_scale(scale.recip());
    }

    pub(super) fn apps_scale(&self) -> f64 {
        f64::from_bits(self.apps_scale.load(Ordering::Acquire))
    }

    fn try_register_surface(&self, surface: ObjectId) -> bool {
        let mut surfaces = self
            .surfaces
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Keep this test under the same lock as teardown. Otherwise a surface
        // creation racing client disconnection could reserve quota after the
        // disconnect callback had returned everything.
        if !self.reservation_live.load(Ordering::Acquire) {
            return false;
        }
        if surfaces.contains(&surface) {
            return true;
        }
        if surfaces.len() >= MAX_SURFACES_PER_CLIENT {
            return false;
        }
        if let Some(budget) = self.budget.as_ref()
            && !try_reserve(&budget.surfaces, MAX_WAYLAND_SURFACES)
        {
            return false;
        }
        if surfaces.insert(surface) {
            true
        } else {
            if let Some(budget) = self.budget.as_ref() {
                release(&budget.surfaces, 1);
            }
            false
        }
    }

    fn unregister_surface(&self, surface: &ObjectId) {
        let removed = self
            .surfaces
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(surface);
        if removed && let Some(budget) = self.budget.as_ref() {
            release(&budget.surfaces, 1);
        }
    }

    fn release_reservations(&self) {
        let remaining_surfaces = {
            let mut surfaces = self
                .surfaces
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !self.reservation_live.swap(false, Ordering::AcqRel) {
                return;
            }
            let remaining_surfaces = surfaces.len();
            surfaces.clear();
            remaining_surfaces
        };

        if let Some(budget) = self.budget.as_ref() {
            release(&budget.surfaces, remaining_surfaces);
            release(&budget.clients, 1);
        }
    }
}

impl Drop for DenialClientState {
    fn drop(&mut self) {
        self.release_reservations();
    }
}

impl ClientData for DenialClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        if let DisconnectReason::ProtocolError(error) = &reason {
            warn!(
                ?client_id,
                peer_pid = ?self.peer_pid,
                peer_uid = ?self.peer_uid,
                ?error,
                "Wayland client disconnected after a protocol error"
            );
        }
        // ClientData may remain alive after the connection disappears. Return
        // both reservations promptly; Drop is an idempotent fallback.
        self.release_reservations();
    }
}

#[derive(Clone)]
struct DenialSurfaceOwner(ClientId);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SurfaceCommitMetadata {
    has_damage: bool,
    has_frame_callbacks: bool,
}

impl SurfaceCommitMetadata {
    fn merge_into_current(self, current: &mut Self) {
        current.has_damage |= self.has_damage;
        current.has_frame_callbacks |= self.has_frame_callbacks;
    }
}

impl Cacheable for SurfaceCommitMetadata {
    fn commit(&mut self, _display: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, current: &mut Self, _display: &DisplayHandle) {
        self.merge_into_current(current);
    }
}

fn surface_tree_has_frame_callbacks(root: &WlSurface) -> bool {
    let found = std::cell::Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| {
            if found.get() {
                TraversalAction::Break
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, states, &()| {
            if !found.get() {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                found.set(!attributes.current().frame_callbacks.is_empty());
            }
        },
        |_, _, &()| !found.get(),
    );
    found.get()
}

#[derive(Debug)]
struct CancelledSurfaceReadiness;

impl Blocker for CancelledSurfaceReadiness {
    fn state(&self) -> BlockerState {
        BlockerState::Cancelled
    }
}

fn cancel_unsynchronized_surface_commit(surface: &WlSurface) {
    // The readiness source failed, so the commit cannot wait for its acquire
    // fence, and applying it now would let Flutter sample producer-owned
    // storage still being written. Cancel the transaction instead: Smithay
    // keeps its state and merges it into this surface's next applied commit.
    // signal_unclaimed_release_point covers a detach merged after it.
    add_blocker(surface, CancelledSurfaceReadiness);
}

/// Signal a syncobj release point that Smithay's renderer state left behind.
///
/// Smithay hands a commit's release point to the renderer state only with a
/// newly attached buffer it can sample. When the applied state detaches the
/// surface after a buffer merged in from an earlier commit, or the buffer
/// cannot be sampled, the point stays cached until a later explicit-sync
/// commit on this surface. Producers that wait for it before reusing the
/// buffer, such as Droidloom's layer views, would stall until then. Nothing
/// on this surface is read under the point, so signal it now.
fn signal_unclaimed_release_point(surface: &WlSurface) {
    let unclaimed = with_states(surface, |states| {
        let has_buffer = states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .is_some_and(|renderer| {
                renderer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .buffer()
                    .is_some()
            });
        if has_buffer {
            return None;
        }
        let mut syncobj = states.cached_state.get::<DrmSyncobjCachedState>();
        let syncobj = syncobj.current();
        syncobj.acquire_point = None;
        syncobj.release_point.take()
    });
    if let Some(release_point) = unclaimed {
        if let Err(error) = release_point.signal() {
            warn!(
                %error,
                surface_id = ?surface.id(),
                "could not signal an unclaimed release point"
            );
        }
        debug!(
            surface_id = ?surface.id(),
            "signalled a release point the renderer state did not claim"
        );
    }
}

#[derive(Clone)]
struct PendingFrameDeadline {
    blocker: frame_timeline::FrameDeadlineBlocker,
    token: Option<RegistrationToken>,
}

impl PendingFrameDeadline {
    fn miss<Data>(&mut self, loop_handle: &LoopHandle<'_, Data>) -> Option<bool> {
        if !self.blocker.miss_if_pending() {
            return None;
        }
        if let Some(token) = self.token.take() {
            loop_handle.remove(token);
        }
        Some(false)
    }

    fn release_if_on_time<Data>(
        &mut self,
        loop_handle: &LoopHandle<'_, Data>,
        now: Instant,
    ) -> Option<bool> {
        let ready = self.blocker.release_if_on_time(now)?;
        if let Some(token) = self.token.take() {
            loop_handle.remove(token);
        }
        Some(ready)
    }
}

fn install_frame_deadline_blocker(
    loop_handle: &LoopHandle<'static, RuntimeState>,
    surface: &WlSurface,
    client: &Client,
    target: frame_timeline::FrameTargetReservation,
    blocker: frame_timeline::FrameDeadlineBlocker,
) -> Option<PendingFrameDeadline> {
    let deadline_blocker = blocker.clone();
    let deadline_client = client.clone();
    let deadline_surface = surface.id();
    let token = match loop_handle.insert_source(
        Timer::from_deadline(target.deadline),
        move |_, _, state| {
            if deadline_blocker.miss_if_pending() {
                state
                    .frontend_mut()
                    .frame_target_missed(target, deadline_surface.clone());
                let display_handle = state.frontend().display_handle.clone();
                state
                    .client_compositor_state(&deadline_client)
                    .blocker_cleared(state, &display_handle);
            }
            TimeoutAction::Drop
        },
    ) {
        Ok(token) => token,
        Err(error) => {
            error!(
                ?error,
                surface_id = ?surface.id(),
                "could not arm exact frame latch deadline"
            );
            return None;
        }
    };
    add_blocker(surface, blocker.clone());
    Some(PendingFrameDeadline {
        blocker,
        token: Some(token),
    })
}

/// Counts a frame toward its window's CPU floor once its explicit acquire
/// fence signals, for a direct-plane commit that latches unsignaled and does
/// not install a commit blocker of its own. Non-latched commits share their
/// existing acquire watcher so the same DMA-BUF fd is never registered twice
/// on calloop's epoll instance.
fn count_game_frame_when_ready(
    loop_handle: &LoopHandle<'static, RuntimeState>,
    surface: &WlSurface,
    acquire_point: &smithay::wayland::drm_syncobj::DrmSyncPoint,
) -> bool {
    let counted = surface.clone();
    if let Ok(fence) = acquire_point.export_sync_file() {
        if super::implicit_fence::signalled(&fence) {
            return false;
        }
        let (_, source) = super::implicit_fence::wait(fence);
        return loop_handle
            .insert_source(source, move |_, _, state| {
                if counted.is_alive() {
                    state.frontend_mut().count_game_frame(&counted);
                }
                Ok(())
            })
            .is_ok();
    }
    acquire_point
        .generate_blocker()
        .ok()
        .and_then(|(_, source)| {
            loop_handle
                .insert_source(source, move |_, _, state| {
                    if counted.is_alive() {
                        state.frontend_mut().count_game_frame(&counted);
                    }
                    Ok(())
                })
                .ok()
        })
        .is_some()
}

fn install_acquire_blocker<B, S>(
    state: &mut RuntimeState,
    loop_handle: &LoopHandle<'static, RuntimeState>,
    surface: &WlSurface,
    client: &Client,
    blocker: B,
    source: S,
    count_game_frame: bool,
    frame_target: Option<frame_timeline::FrameTargetReservation>,
    kind: &'static str,
) where
    B: Blocker + Send + 'static,
    S: EventSource<Ret = std::io::Result<()>> + 'static,
{
    let mut frame_deadline_blocker = if let Some(target) = frame_target {
        let deadline_blocker = state.frontend().frame_target_blocker(target);
        let Some(blocker) = install_frame_deadline_blocker(
            loop_handle,
            surface,
            client,
            target,
            deadline_blocker,
        ) else {
            state
                .frontend_mut()
                .frame_target_missed(target, surface.id());
            cancel_unsynchronized_surface_commit(surface);
            return;
        };
        Some(blocker)
    } else {
        None
    };
    let source_client = client.clone();
    let deadline_handle = loop_handle.clone();
    let counted_surface = surface.clone();
    let mut failed_deadline = frame_deadline_blocker.clone();
    match loop_handle.insert_source(source, move |_, _, state| {
        if count_game_frame && counted_surface.is_alive() {
            state.frontend_mut().count_game_frame(&counted_surface);
        }
        if let (Some(deadline), Some(target)) = (frame_deadline_blocker.as_mut(), frame_target)
            && let Some(ready) = deadline.release_if_on_time(&deadline_handle, Instant::now())
        {
            let frontend = state.frontend_mut();
            if ready {
                frontend.frame_target_ready(target, counted_surface.id());
            } else {
                frontend.frame_target_missed(target, counted_surface.id());
            }
        }
        let display_handle = state.frontend().display_handle.clone();
        state
            .client_compositor_state(&source_client)
            .blocker_cleared(state, &display_handle);
        Ok(())
    }) {
        Ok(_) => add_blocker(surface, blocker),
        Err(error) => {
            if let (Some(deadline), Some(target)) = (failed_deadline.as_mut(), frame_target)
                && deadline.miss(loop_handle).is_some()
            {
                state
                    .frontend_mut()
                    .frame_target_missed(target, surface.id());
            }
            error!(
                ?error,
                surface_id = ?surface.id(),
                "could not monitor {kind}"
            );
            cancel_unsynchronized_surface_commit(surface);
        }
    }
}

/// Kernels before 6.4 have no fence deadlines; one refusal stops the tries.
static CLIENT_FENCE_DEADLINES_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Tells the client buffer's driver when Denial takes the buffer. A GPU
/// governor that only sees average load keeps a frame whose GPU work starts
/// late in its period at a clock too slow to finish it in time: busy well
/// under its threshold, the frame still misses. msm raises the clock when the
/// fence is still pending shortly before this deadline.
fn hint_client_fence_deadline(fence: std::os::fd::BorrowedFd<'_>, deadline: Instant) {
    if CLIENT_FENCE_DEADLINES_UNAVAILABLE.load(Ordering::Relaxed) {
        return;
    }
    let deadline_ns = crate::sync_file_deadline::monotonic_ns(deadline);
    if let Err(error) = crate::sync_file_deadline::set(fence, deadline_ns)
        && error != smithay::reexports::rustix::io::Errno::INTR
    {
        CLIENT_FENCE_DEADLINES_UNAVAILABLE.store(true, Ordering::Relaxed);
        debug!(%error, "client buffer fence deadlines unavailable");
    }
}

fn install_surface_readiness_hook(surface: &WlSurface) {
    add_pre_commit_hook::<RuntimeState, _>(surface, |state, _display, surface| {
        // LoopHandle is deliberately fetched at invocation time: Smithay's
        // surface hooks are Send + Sync, while calloop handles are confined to
        // the compositor thread that executes this hook.
        let loop_handle = state.frontend().loop_handle.clone();
        state.frontend_mut().note_thawing_commit_arrived(surface);
        let (acquire_point, dmabuf, has_new_buffer) = with_states(surface, |states| {
            let mut syncobj = states.cached_state.get::<DrmSyncobjCachedState>();
            let acquire_point = syncobj.pending().acquire_point.clone();
            let (dmabuf, has_new_buffer, has_damage, has_frame_callbacks) = {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                let pending = attributes.pending();
                let has_new_buffer = matches!(
                    pending.buffer.as_ref(),
                    Some(BufferAssignment::NewBuffer(_))
                );
                let dmabuf = pending
                    .buffer
                    .as_ref()
                    .and_then(|assignment| match assignment {
                        BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                        _ => None,
                    });
                (
                    dmabuf,
                    has_new_buffer,
                    !pending.damage.is_empty(),
                    !pending.frame_callbacks.is_empty(),
                )
            };
            {
                *states.cached_state.get::<SurfaceCommitMetadata>().pending() =
                    SurfaceCommitMetadata {
                        has_damage,
                        has_frame_callbacks,
                    };
            }
            (acquire_point, dmabuf, has_new_buffer)
        });
        let count_game_frame = has_new_buffer && state.frontend().counts_game_frames(surface);
        let on_plane = dmabuf.is_some() && crate::client_release::latches_unsignaled(surface);
        let frame_target =
            state
                .frontend_mut()
                .accept_frame_timeline_commit(surface, has_new_buffer, on_plane);
        let complete_ready = |state: &mut RuntimeState, count_now: bool| {
            if count_now {
                state.frontend_mut().count_game_frame(surface);
            }
            if let Some(target) = frame_target {
                state
                    .frontend_mut()
                    .frame_target_ready(target, surface.id());
            }
        };
        let Some(dmabuf) = dmabuf else {
            complete_ready(state, count_game_frame);
            return;
        };
        let Some(client) = surface.client() else {
            warn!(surface_id = ?surface.id(), "DMA-BUF commit has no owning Wayland client");
            if let Some(target) = frame_target {
                state
                    .frontend_mut()
                    .frame_target_missed(target, surface.id());
            }
            cancel_unsynchronized_surface_commit(surface);
            return;
        };

        // A surface on a plane latches unsignaled: the commit applies now and
        // the flip waits for its acquire fence (`ScanoutLatch`).
        if on_plane && let Some(point) = acquire_point.as_ref() {
            let count_now =
                count_game_frame && !count_game_frame_when_ready(&loop_handle, surface, point);
            complete_ready(state, count_now);
            return;
        }
        // Where the commit waits for its GPU work, the driver learns when the
        // buffer is needed. A plane's flip sets its own (KMS waits for the
        // fence with the vblank as deadline).
        let buffer_deadline = frame_target
            .map(|target| target.deadline)
            .or_else(|| state.frontend().client_buffer_deadline(surface));
        if let Some(acquire_point) = acquire_point {
            // Export the timeline point's sync_file once:
            // - If the fence is already materialized and signaled, complete the
            //   commit inline with zero eventfd/epoll wakeups.
            // - If materialized and still pending, set the deadline hint and
            //   wait on the sync_file directly instead of creating a separate
            //   eventfd via `generate_blocker()`.
            // - If not yet materialized (future timeline point), fall back to
            //   `generate_blocker()` (`DRM_IOCTL_SYNCOBJ_EVENTFD`).
            if let Ok(fence) = acquire_point.export_sync_file() {
                if super::implicit_fence::signalled(&fence) {
                    complete_ready(state, count_game_frame);
                    return;
                }
                if let Some(deadline) = buffer_deadline {
                    hint_client_fence_deadline(fence.as_fd(), deadline);
                }
                let (blocker, source) = super::implicit_fence::wait(fence);
                install_acquire_blocker(
                    state,
                    &loop_handle,
                    surface,
                    &client,
                    blocker,
                    source,
                    count_game_frame,
                    frame_target,
                    "explicit DMA-BUF acquire fence",
                );
                return;
            }
            let (blocker, source) = match acquire_point.generate_blocker() {
                Ok(pair) => pair,
                Err(error) => {
                    error!(
                        %error,
                        surface_id = ?surface.id(),
                        "could not create explicit DMA-BUF acquire blocker"
                    );
                    if let Some(target) = frame_target {
                        state
                            .frontend_mut()
                            .frame_target_missed(target, surface.id());
                    }
                    cancel_unsynchronized_surface_commit(surface);
                    return;
                }
            };
            install_acquire_blocker(
                state,
                &loop_handle,
                surface,
                &client,
                blocker,
                source,
                count_game_frame,
                frame_target,
                "explicit DMA-BUF acquire point",
            );
            return;
        }

        // Clients without wp_linux_drm_syncobj_v1 still publish their producer
        // write fence through the DMA-BUF reservation object. Delay the surface
        // transaction until those writes are done.
        const KIND: &str = "implicit DMA-BUF acquire fence";
        match super::implicit_fence::export(&dmabuf) {
            Ok(None) => complete_ready(state, count_game_frame),
            Ok(Some(fence)) => {
                if let Some(deadline) = buffer_deadline {
                    hint_client_fence_deadline(fence.as_fd(), deadline);
                }
                let (blocker, source) = super::implicit_fence::wait(fence);
                install_acquire_blocker(
                    state,
                    &loop_handle,
                    surface,
                    &client,
                    blocker,
                    source,
                    count_game_frame,
                    frame_target,
                    KIND,
                );
            }
            // A kernel before 6.0 exports no sync_file: poll the buffer.
            Err(_) => match dmabuf.generate_blocker(Interest::READ) {
                Ok((blocker, source)) => install_acquire_blocker(
                    state,
                    &loop_handle,
                    surface,
                    &client,
                    blocker,
                    source,
                    count_game_frame,
                    frame_target,
                    KIND,
                ),
                Err(_) => complete_ready(state, count_game_frame),
            },
        }
    });
}

#[derive(Default)]
struct LayerSurfaceUnmapCompatibilityState {
    restore_after_commit: Mutex<Option<LayerSurfaceCachedState>>,
    last_valid_client_state: Mutex<Option<LayerSurfaceCachedState>>,
}

const fn should_preserve_layer_surface_client_state(
    is_layer_surface: bool,
    had_acked_configure: bool,
    removes_buffer: bool,
) -> bool {
    is_layer_surface && had_acked_configure && removes_buffer
}

fn layer_surface_client_state_is_valid(state: LayerSurfaceCachedState) -> bool {
    (state.size.w != 0 || state.anchor.anchored_horizontally())
        && (state.size.h != 0 || state.anchor.anchored_vertically())
        && state
            .exclusive_edge
            .is_none_or(|edge| state.anchor.contains(edge))
}

const fn should_restore_layer_surface_client_state(
    is_layer_surface: bool,
    pending_is_valid: bool,
    current_is_mapped: bool,
    attaches_buffer: bool,
    has_last_valid_state: bool,
) -> bool {
    is_layer_surface
        && !pending_is_valid
        && !current_is_mapped
        && !attaches_buffer
        && has_last_valid_state
}

/// Keep the client-controlled layer geometry across an unmap commit.
///
/// Smithay resets all cached layer state when a mapped surface attaches a null
/// buffer. Qt may issue one more bufferless wl_surface.commit while destroying
/// that window. With Smithay's default state, the second commit is rejected as
/// a 0x0 layer surface without opposite anchors and the protocol error tears
/// down every window owned by the client. wlroots retains the client geometry
/// across this transition, which is the behavior Qt layer-shell clients expect.
///
/// Preserve a valid client geometry while a mapped surface detaches its buffer,
/// and reuse the last such geometry for later bufferless teardown commits. Qt
/// can destroy the layer-surface object before its final wl_surface commit;
/// Smithay resets the cached role state at object destruction, so that final
/// commit would otherwise look like a new invalid 0x0 layer surface.
///
/// Initial invalid commits, invalid changes to mapped surfaces, and remaps that
/// attach a new buffer still go through Smithay's normal strict validation.
pub(super) fn install_layer_surface_unmap_compatibility_hooks(surface: &WlSurface) {
    let already_installed = with_states(surface, |states| {
        let installed = states
            .data_map
            .get::<LayerSurfaceUnmapCompatibilityState>()
            .is_some();
        if !installed {
            states
                .data_map
                .insert_if_missing_threadsafe(LayerSurfaceUnmapCompatibilityState::default);
        }
        installed
    });
    if already_installed {
        return;
    }

    add_pre_commit_hook::<RuntimeState, _>(surface, |_state, _display, surface| {
        let is_layer_surface =
            smithay::wayland::compositor::get_role(surface) == Some(LAYER_SURFACE_ROLE);
        if !is_layer_surface {
            return;
        }
        let (pending, current_is_mapped, removes_buffer, attaches_buffer) =
            with_states(surface, |states| {
                let (removes_buffer, attaches_buffer) = {
                    let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                    (
                        matches!(
                            attributes.pending().buffer.as_ref(),
                            Some(BufferAssignment::Removed)
                        ),
                        matches!(
                            attributes.pending().buffer.as_ref(),
                            Some(BufferAssignment::NewBuffer(_))
                        ),
                    )
                };
                let mut layer_state = states.cached_state.get::<LayerSurfaceCachedState>();
                (
                    *layer_state.pending(),
                    layer_state.current().last_acked.is_some(),
                    removes_buffer,
                    attaches_buffer,
                )
            });

        let pending_is_valid = layer_surface_client_state_is_valid(pending);
        let replacement = with_states(surface, |states| {
            let compatibility = states
                .data_map
                .get::<LayerSurfaceUnmapCompatibilityState>()
                .expect("missing layer-surface unmap compatibility state");
            let mut last_valid = compatibility
                .last_valid_client_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if pending_is_valid {
                let mut valid = pending;
                valid.last_acked = None;
                *last_valid = Some(valid);
                None
            } else if should_restore_layer_surface_client_state(
                is_layer_surface,
                pending_is_valid,
                current_is_mapped,
                attaches_buffer,
                last_valid.is_some(),
            ) {
                *last_valid
            } else {
                None
            }
        });

        if let Some(replacement) = replacement {
            with_states(surface, |states| {
                let mut layer_state = states.cached_state.get::<LayerSurfaceCachedState>();
                *layer_state.pending() = replacement;
            });
            debug!(
                surface_id = ?surface.id(),
                "restored layer-shell client state for a bufferless teardown commit"
            );
        }

        let effective = replacement.unwrap_or(pending);
        let preserved = should_preserve_layer_surface_client_state(
            is_layer_surface,
            effective.last_acked.is_some(),
            removes_buffer,
        )
        .then(|| {
            let mut preserved = effective;
            preserved.last_acked = None;
            preserved
        });
        if let Some(preserved) = preserved {
            with_states(surface, |states| {
                let compatibility = states
                    .data_map
                    .get::<LayerSurfaceUnmapCompatibilityState>()
                    .expect("missing layer-surface unmap compatibility state");
                *compatibility
                    .restore_after_commit
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(preserved);
            });
        }
    });

    add_post_commit_hook::<RuntimeState, _>(surface, |_state, _display, surface| {
        let preserved = with_states(surface, |states| {
            states
                .data_map
                .get::<LayerSurfaceUnmapCompatibilityState>()
                .expect("missing layer-surface unmap compatibility state")
                .restore_after_commit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        });
        let Some(preserved) = preserved else {
            return;
        };
        with_states(surface, |states| {
            let mut layer_state = states.cached_state.get::<LayerSurfaceCachedState>();
            *layer_state.current() = preserved;
            *layer_state.pending() = preserved;
        });
        debug!(
            surface_id = ?surface.id(),
            "preserved layer-shell client state across surface unmap"
        );
    });
}

#[cfg(test)]
mod frame_deadline_source_tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use smithay::wayland::compositor::{Blocker, BlockerState};
    use std::sync::atomic::AtomicU64;

    #[test]
    fn acquire_callback_removes_queued_deadline_source() {
        let mut event_loop = EventLoop::<Vec<&'static str>>::try_new().unwrap();
        let handle = event_loop.handle();
        let now = Instant::now();
        let blocker = frame_timeline::FrameDeadlineBlocker::new(
            now + Duration::from_millis(50),
            Arc::new(AtomicU64::new(1)),
            1,
        );
        let deadline_blocker = blocker.clone();
        let token = handle
            .insert_source(
                Timer::from_deadline(now + Duration::from_millis(50)),
                move |_, _, events| {
                    deadline_blocker.miss_if_pending();
                    events.push("deadline");
                    TimeoutAction::Drop
                },
            )
            .unwrap();
        let mut pending = PendingFrameDeadline {
            blocker: blocker.clone(),
            token: Some(token),
        };
        let handle_for_acquire = handle.clone();
        handle
            .insert_source(Timer::immediate(), move |_, _, events| {
                events.push("acquire");
                assert_eq!(
                    pending.release_if_on_time(&handle_for_acquire, Instant::now()),
                    Some(true)
                );
                TimeoutAction::Drop
            })
            .unwrap();

        let mut events = Vec::new();
        event_loop
            .dispatch(Some(Duration::ZERO), &mut events)
            .unwrap();
        event_loop
            .dispatch(Some(Duration::from_millis(60)), &mut events)
            .unwrap();
        assert_eq!(events, ["acquire"]);
        assert_eq!(blocker.state(), BlockerState::Released);
    }

    #[test]
    fn already_dispatched_deadline_is_not_removed_by_acquire() {
        let mut event_loop = EventLoop::<Vec<&'static str>>::try_new().unwrap();
        let handle = event_loop.handle();
        let blocker = frame_timeline::FrameDeadlineBlocker::new(
            Instant::now(),
            Arc::new(AtomicU64::new(1)),
            1,
        );
        let deadline_blocker = blocker.clone();
        let handle_for_deadline = handle.clone();
        let token = handle
            .insert_source(Timer::immediate(), move |_, _, events| {
                assert!(deadline_blocker.miss_if_pending());
                events.push("deadline");
                handle_for_deadline
                    .insert_source(Timer::immediate(), |_, _, events| {
                        events.push("unrelated");
                        TimeoutAction::Drop
                    })
                    .unwrap();
                TimeoutAction::Drop
            })
            .unwrap();
        let mut pending = PendingFrameDeadline {
            blocker: blocker.clone(),
            token: Some(token),
        };
        let handle_for_acquire = handle.clone();
        handle
            .insert_source(Timer::immediate(), move |_, _, events| {
                events.push("acquire");
                assert_eq!(
                    pending.release_if_on_time(&handle_for_acquire, Instant::now()),
                    None
                );
                assert_eq!(pending.miss(&handle_for_acquire), None);
                TimeoutAction::Drop
            })
            .unwrap();

        let mut events = Vec::new();
        event_loop
            .dispatch(Some(Duration::ZERO), &mut events)
            .unwrap();
        event_loop
            .dispatch(Some(Duration::ZERO), &mut events)
            .unwrap();
        assert_eq!(events, ["deadline", "acquire", "unrelated"]);
        assert_eq!(blocker.state(), BlockerState::Released);
    }
}

#[cfg(test)]
mod decoration_mode_tests {
    use super::*;

    #[test]
    fn a_client_asking_for_client_side_draws_its_title_bar() {
        assert!(client_draws_title_bar(Some(XdgDecorationMode::ClientSide)));
    }

    #[test]
    fn every_other_negotiating_client_gets_the_shell_title_bar() {
        assert!(!client_draws_title_bar(Some(XdgDecorationMode::ServerSide)));
        assert!(!client_draws_title_bar(None));
    }
}

#[cfg(test)]
mod layer_surface_unmap_compatibility_tests {
    use super::*;
    use smithay::wayland::shell::wlr_layer::Anchor;

    #[test]
    fn preserves_only_mapped_layer_surface_unmaps() {
        assert!(should_preserve_layer_surface_client_state(true, true, true));
        assert!(!should_preserve_layer_surface_client_state(
            false, true, true
        ));
        assert!(!should_preserve_layer_surface_client_state(
            true, false, true
        ));
        assert!(!should_preserve_layer_surface_client_state(
            true, true, false
        ));
    }

    #[test]
    fn validates_zero_size_only_with_opposite_anchors() {
        let mut state = LayerSurfaceCachedState::default();
        assert!(!layer_surface_client_state_is_valid(state));

        state.anchor = Anchor::LEFT | Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM;
        assert!(layer_surface_client_state_is_valid(state));
    }

    #[test]
    fn restores_only_bufferless_unmapped_teardown_commits() {
        assert!(should_restore_layer_surface_client_state(
            true, false, false, false, true
        ));
        assert!(!should_restore_layer_surface_client_state(
            true, false, true, false, true
        ));
        assert!(!should_restore_layer_surface_client_state(
            true, false, false, true, true
        ));
        assert!(!should_restore_layer_surface_client_state(
            true, false, false, false, false
        ));
        assert!(!should_restore_layer_surface_client_state(
            true, true, false, false, true
        ));
    }
}

impl CompositorHandler for RuntimeState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.frontend_mut().compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = xwayland::client_compositor_state(client) {
            return state;
        }
        &client
            .get_data::<DenialClientState>()
            .expect("unknown Wayland client data")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        let (display_handle, client) = {
            let frontend = self.frontend();
            let display_handle = frontend.display_handle.clone();
            let client = display_handle.get_client(surface.id());
            (display_handle, client)
        };
        let client = client.expect("new surface belongs to an unknown Wayland client");
        if let Some(client_state) = client.get_data::<DenialClientState>()
            && !client_state.try_register_surface(surface.id())
        {
            warn!(
                client_id = ?client.id(),
                surface_id = ?surface.id(),
                per_client_limit = MAX_SURFACES_PER_CLIENT,
                global_limit = MAX_WAYLAND_SURFACES,
                "disconnecting Wayland client that exceeded the surface budget"
            );
            client.kill(
                &display_handle,
                ProtocolError {
                    code: WL_DISPLAY_NO_MEMORY,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "Denial Wayland surface budget exhausted".into(),
                },
            );
            return;
        }
        if client.get_data::<DenialClientState>().is_none() && !xwayland::is_client(&client) {
            warn!(client_id = ?client.id(), "disconnecting client with unknown Wayland state");
            client.kill(
                &display_handle,
                ProtocolError {
                    code: WL_DISPLAY_NO_MEMORY,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "Denial rejected an unknown Wayland client".into(),
                },
            );
            return;
        }
        install_surface_readiness_hook(surface);
        if xwayland::is_client(&client) {
            xwayland::pass_each_serial_once(surface);
        }
        with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(|| DenialSurfaceOwner(client.id()));
        });
        self.frontend_mut().register_surface(surface);
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        super::subsurface_position::track::<Self>(surface, parent);
    }

    fn commit(&mut self, surface: &WlSurface) {
        super::app_scale::convert_committed(surface);
        let synchronized = is_sync_subsurface(surface);
        let mut tree_root = surface.clone();
        while let Some(parent) = get_parent(&tree_root) {
            tree_root = parent;
        }
        let root_committed = tree_root == *surface;
        let (window, owning_toplevel, toplevel_candidate) = {
            let frontend = self.frontend();
            if let Some(window) = frontend.window_for_root_surface(&tree_root) {
                (Some(window), Some(tree_root.clone()), tree_root.clone())
            } else {
                let candidate = frontend.toplevel_candidate_for_tree_root(&tree_root);
                let owning_toplevel = (candidate != tree_root
                    && frontend.window_for_root_surface(&candidate).is_some())
                .then(|| candidate.clone());
                (None, owning_toplevel, candidate)
            }
        };
        super::color_management::note_committed_color(surface, &toplevel_candidate);
        let (buffer_update, commit_metadata, self_has_frame_callbacks) =
            with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                let current = attributes.current();
                let buffer_update = match current.buffer.as_ref() {
                    Some(BufferAssignment::NewBuffer(buffer)) => Some(Some(buffer.clone())),
                    Some(BufferAssignment::Removed) => Some(None),
                    None => None,
                };
                let self_has_frame_callbacks = !current.frame_callbacks.is_empty();
                drop(attributes);
                let mut metadata = states.cached_state.get::<SurfaceCommitMetadata>();
                (
                    buffer_update,
                    std::mem::take(metadata.current()),
                    self_has_frame_callbacks,
                )
            });
        // A frameless-asking X11 window's frame follows whether it draws
        // with alpha.
        #[cfg(feature = "xwayland")]
        if root_committed
            && let Some(Some(buffer)) = buffer_update.as_ref()
            && let Some(window) = window.as_ref()
            && let Some(x11) = window.x11_surface()
            && super::managed_window::note_x11_buffer_alpha(x11, buffer)
        {
            self.frontend_mut().reconcile_window_layout(window);
        }
        let has_damage = commit_metadata.has_damage;
        let mut has_frame_callbacks =
            !synchronized && (commit_metadata.has_frame_callbacks || self_has_frame_callbacks);
        if !synchronized && !has_frame_callbacks {
            let children = smithay::wayland::compositor::get_children(surface);
            if !children.is_empty() {
                has_frame_callbacks = children
                    .iter()
                    .any(|child| surface_tree_has_frame_callbacks(child));
            }
        }
        let previous_sampling = with_renderer_surface_state(surface, |state| {
            (
                state.view(),
                state.buffer_size(),
                state.buffer_scale(),
                state.buffer_transform(),
                opaque_regions_signature(state.opaque_regions()),
            )
        });
        let (first_buffer, buffer_attached, buffer_removed) = {
            let frontend = self.frontend();
            (
                buffer_update.as_ref().is_some_and(Option::is_some)
                    && !frontend.surfaces.has_buffer(&surface.id()),
                buffer_update.as_ref().is_some_and(Option::is_some),
                buffer_update.as_ref().is_some_and(Option::is_none),
            )
        };
        if buffer_removed {
            self.frontend_mut().snapshot_widget_surface_if_needed(
                surface,
                super::widget::SnapshotCaptureMode::RetainAndPersist,
            );
            super::input::cancel_touch_for_surface(self, surface);
        }
        if let Some(buffer) = buffer_update {
            let frontend = self.frontend_mut();
            if let Some(buffer) = buffer {
                if get_dmabuf(&buffer).is_ok() {
                    frontend.surfaces.clear_pending_shm_snapshot(&surface.id());
                } else {
                    frontend.surfaces.mark_pending_shm_snapshot(surface.id());
                }
                frontend.surfaces.set_has_buffer(surface.id(), true);
            } else {
                frontend.surfaces.set_has_buffer(surface.id(), false);
                frontend.surfaces.clear_pending_shm_snapshot(&surface.id());
            }
        }
        let attached_release = crate::client_release::take_attached(surface);
        // Read before the renderer state takes the commit's sync points.
        if buffer_attached || buffer_removed {
            crate::client_release::replace_acquire(surface);
        }
        on_commit_buffer_handler::<Self>(surface);
        self.frontend_mut().refresh_surface_fast_rect_hit(surface);
        if buffer_attached || buffer_removed {
            crate::client_release::replace(surface, attached_release);
        }
        signal_unclaimed_release_point(surface);
        if matches!(
            self.frontend()
                .cursor_status,
            CursorImageStatus::Surface(ref cursor_surface) if cursor_surface == surface
        ) {
            with_states(surface, |states| {
                let buffer_delta = states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take();
                if let (Some(buffer_delta), Some(attributes)) = (
                    buffer_delta,
                    states.data_map.get::<CursorImageSurfaceData>(),
                ) {
                    let mut attributes = attributes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    attributes.hotspot =
                        cursor_hotspot_after_buffer_delta(attributes.hotspot, buffer_delta);
                }
            });
        }
        let input_method_changed = {
            let frontend = self.frontend_mut();
            frontend.text_input.surface_committed(surface);
            frontend.synchronize_input_method()
        };
        if input_method_changed {
            self.scene_sync.mark_dirty();
        }
        let mut restored_window_state = None;
        let mut opened_away = None;
        let mut client_sized_window_state = None;
        let mut auxiliary_toplevel_state = None;
        let mut committed_window_metadata_changed = false;
        let frontend = self.frontend_mut();
        let sampling_changed = previous_sampling
            != with_renderer_surface_state(surface, |state| {
                (
                    state.view(),
                    state.buffer_size(),
                    state.buffer_scale(),
                    state.buffer_transform(),
                    opaque_regions_signature(state.opaque_regions()),
                )
            });
        let commit_kind = surface_commit_kind(
            first_buffer,
            buffer_attached,
            buffer_removed,
            sampling_changed,
        );
        let visual_update = commit_kind.is_some();
        record_surface_commit_audit(
            frontend,
            surface,
            SurfaceCommitAuditSample {
                visual_update,
                has_damage,
                has_frame_callbacks,
                buffer_attached,
                buffer_removed,
                first_buffer,
                sampling_changed,
            },
        );
        if let Some(kind) = commit_kind {
            frontend.queue_surface_commit(surface, kind);
        }
        frontend.thaw_on_commit(surface, visual_update);
        let mut published_surface_commits = None;
        let active_cursor_root = (!synchronized)
            .then(|| frontend.active_cursor_root_for(surface))
            .flatten();
        let drag_icon_root = (!synchronized)
            .then(|| frontend.drag_icon_root_for(surface))
            .flatten();
        if frontend.drag_icon.as_ref() == Some(surface) {
            let delta = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
            });
            if let Some(delta) = delta {
                frontend.drag_icon_offset = saturating_point_add(frontend.drag_icon_offset, delta);
                frontend.pending_drag_icon = true;
            }
        }
        let cursor_callback_root = (!synchronized)
            .then(|| frontend.cursor_root_for(surface))
            .flatten();
        if !synchronized {
            {
                // A callback-only Chromium commit must not create a new
                // external-texture generation. Pending synchronized child
                // damage is still published by this parent transaction.
                if let Some(icon_root) = drag_icon_root.as_ref() {
                    let commits = frontend.publish_surface_commits(icon_root);
                    frontend.record_drag_icon_commits(commits);
                } else if let Some(cursor_root) = active_cursor_root.as_ref() {
                    let commits = frontend.publish_cursor_surface_commits(cursor_root);
                    frontend.record_cursor_surface_commits(cursor_root, commits);
                } else {
                    published_surface_commits = Some(
                        frontend.publish_surface_commits_for_toplevel(
                            surface,
                            owning_toplevel.as_ref(),
                        ),
                    );
                }
            }
            if let Some(ref window) = window {
                let previous_content_geometry = if root_committed {
                    super::app_scale::effective_window_geometry(&tree_root, window)
                } else {
                    window.geometry()
                };
                let previous_target_geometry = frontend.window_geometry_target(window);
                // app_id, parent, constraints and explicit state requests are
                // final for the XDG initial commit. Resolve placement here,
                // immediately before the first configure. Normal toplevels
                // retain only Denial's location intent and receive a zero-size
                // configure so the client can reveal its own dimensions.
                if root_committed {
                    opened_away = frontend.open_by_rule(window);
                    frontend.open_picture_in_picture(window);
                }
                frontend.reconcile_window_layout(window);
                if root_committed {
                    // After reconciliation: hints sent with the first buffer
                    // still decide whether the window tiles.
                    let shown =
                        !buffer_removed && frontend.surfaces.has_buffer(&tree_root.id());
                    if let Some(record) =
                        frontend.ensure_window_record_for_surface(&tree_root.id())
                    {
                        record.shown = shown;
                    }
                }
                let restored = frontend.restore_xdg_window_placement(window);
                if let Some((restored, target)) = restored {
                    restored_window_state = Some((window.clone(), restored, target));
                }
                window.on_commit();
                if root_committed {
                    super::app_scale::snap_implicit_geometry(&tree_root, window.bbox());
                }
                if root_committed
                    && !buffer_removed
                    && let Some(managed) = ManagedWindow::new(window)
                {
                    // The latest coalesced size remains in Smithay's pending
                    // state until the preceding request reaches this commit.
                    managed.flush_pending_resize();
                }
                if frontend.mobile_shell
                    && frontend.recorded_exact_window_geometry(window).is_none()
                {
                    frontend.configure_mobile_window(window);
                }
                if root_committed && frontend.mobile_shell {
                    frontend.fit_enlarged_app(window);
                }
                frontend.reconcile_committed_window_geometry(window);
                if root_committed {
                    if buffer_removed {
                        frontend.forget_xdg_transient_window_placement(window);
                    } else {
                        frontend.reconcile_xdg_transient_window_placement(window);
                    }
                }
                let client_sized_target = frontend.reconcile_client_sized_window_placement(window);
                let auxiliary_toplevel_target =
                    frontend.reconcile_initial_auxiliary_toplevel_placement(window);
                {
                    let current_target_geometry = frontend.window_geometry_target(window);
                    if previous_target_geometry != current_target_geometry
                        || previous_content_geometry != window.geometry()
                        || first_buffer
                        || buffer_removed
                    {
                        frontend.update_window_output_membership(window);
                    }
                    committed_window_metadata_changed |= previous_content_geometry
                        != window.geometry()
                        || previous_target_geometry != current_target_geometry
                        || auxiliary_toplevel_target.is_some();
                }
                if root_committed {
                    if buffer_removed {
                        frontend.remove_foreign_toplevel(&tree_root);
                    } else {
                        if first_buffer {
                            frontend.announce_foreign_toplevel(window);
                        }
                        if frontend.has_image_copy_sessions() {
                            frontend.refresh_image_copy_constraints_if_changed();
                        }
                    }
                }
                if let Some(target) = client_sized_target {
                    client_sized_window_state = Some((window.clone(), target));
                }
                if let Some(target) = auxiliary_toplevel_target {
                    auxiliary_toplevel_state = Some((window.clone(), target));
                }
            }
        }
        let (owning_layer, input_method_popup, owning_widget) = if owning_toplevel.is_some() {
            (None, None, None)
        } else {
            let owning_layer = frontend.layer_root_for_candidate(&toplevel_candidate);
            let input_method_popup = owning_layer
                .is_none()
                .then(|| frontend.input_method.popup_root_surface(surface))
                .flatten();
            let owning_widget = (owning_layer.is_none() && input_method_popup.is_none())
                .then(|| frontend.widgets.widget_root_for_surface(surface))
                .flatten();
            (owning_layer, input_method_popup, owning_widget)
        };
        let widget_metadata_changed = if owning_widget.is_some() {
            let has_buffer = frontend.surfaces.has_buffer(&surface.id());
            frontend
                .widgets
                .commit_surface(surface, buffer_attached, has_buffer)
        } else {
            false
        };
        let owning_widget_configured = owning_widget
            .as_ref()
            .is_some_and(|widget_root| frontend.widgets.surface_is_configured(&widget_root.id()));
        if has_frame_callbacks {
            // A client cursor's scheduling contract is independent of
            // whether policy currently lets Flutter display its artwork.
            // Xwayland retains one cursor upload until this callback arrives
            // and otherwise cannot submit a later non-null X cursor.
            if let Some(icon_root) = drag_icon_root.as_ref() {
                frontend
                    .pending_drag_frame_callback_roots
                    .insert(icon_root.id());
            } else if let Some(cursor_root) = cursor_callback_root.as_ref() {
                frontend
                    .pending_cursor_frame_callback_roots
                    .insert(cursor_root.id());
            } else if let Some((layer_root, _)) = owning_layer.as_ref() {
                frontend
                    .pending_layer_frame_callback_roots
                    .insert(layer_root.id());
            } else if let Some(popup_root) = input_method_popup.as_ref() {
                frontend
                    .pending_input_method_frame_callbacks
                    .insert(popup_root.id());
            } else if let Some(widget_root) = owning_widget.as_ref() {
                frontend
                    .pending_widget_frame_callback_roots
                    .insert(widget_root.id());
            } else {
                let owner = owning_toplevel.as_ref().unwrap_or(&toplevel_candidate);
                frontend.queue_window_frame_callbacks(owner.id());
            }
        }
        let has_published_owner = owning_toplevel.is_some()
            || owning_layer.is_some()
            || input_method_popup.is_some()
            || owning_widget_configured;
        let published_visual_update = published_surface_commits.as_ref().is_some_and(|published| {
            published.metadata_changed || !published.buffer_surface_ids.is_empty()
        });
        let affects_published_scene = commit_affects_published_scene(
            synchronized,
            has_published_owner,
            published_visual_update,
        );
        handle_xdg_commit(
            &mut frontend.popups,
            root_committed.then_some(window.as_ref()).flatten(),
            surface,
        );
        let layer_geometry_changed = if let Some((layer_root, output_id)) = owning_layer.as_ref() {
            frontend.commit_layer_surface(surface, layer_root, *output_id)
        } else {
            false
        };
        if let Some((layer_root, _)) = owning_layer.as_ref()
            && layer_root == surface
        {
            self.settle_layer_keyboard(layer_root);
        }
        if let Some(opened) = opened_away {
            super::window_rules::settle(self, opened);
        }
        if let Some((window, restored, target)) = restored_window_state {
            queue_restored_window_state(self, &window, restored, target);
        }
        if let Some((window, target)) = client_sized_window_state {
            queue_client_window_placement_for_monitor(
                self,
                &window,
                target,
                target,
                WindowPlacementPhase::End,
                WindowPlacementChange::Resize,
            );
        }
        if let Some((window, target)) = auxiliary_toplevel_state {
            queue_client_window_placement_for_monitor(
                self,
                &window,
                target,
                target,
                WindowPlacementPhase::End,
                WindowPlacementChange::Move,
            );
        }
        if layer_geometry_changed || widget_metadata_changed {
            self.scene_sync.mark_dirty();
        }
        if let Some(published) = published_surface_commits {
            if committed_window_metadata_changed {
                // Placement reconciliation can rearrange sibling tiles and
                // transient descendants, so it is a desktop-wide change.
                self.scene_sync.mark_dirty();
            } else if affects_published_scene && published.metadata_changed {
                let owner = owning_toplevel
                    .as_ref()
                    .and_then(|root| self.wayland.as_ref()?.surface_id(root));
                if let Some(window_id) = owner {
                    self.scene_sync.mark_window_dirty(window_id);
                } else {
                    self.scene_sync.mark_dirty();
                }
            } else if affects_published_scene {
                self.scene_sync
                    .mark_surfaces_dirty(published.buffer_surface_ids.iter().copied());
            }
            self.frontend_mut()
                .recycle_published_surface_ids(published.buffer_surface_ids);
        }
        if buffer_attached {
            super::ambient::committed(self, surface);
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.frontend_mut().snapshot_widget_surface_if_needed(
            surface,
            super::widget::SnapshotCaptureMode::RetainAndPersist,
        );
        super::input::cancel_touch_for_surface(self, surface);
        // A system-backend ObjectId is already invalid by the time this
        // callback runs, so DisplayHandle::get_client(surface.id()) is not a
        // reliable way to find the owner. The ClientId captured at creation
        // remains usable while that client is alive.
        let owner = with_states(surface, |states| {
            states
                .data_map
                .get::<DenialSurfaceOwner>()
                .map(|owner| owner.0.clone())
        });
        if let Some(frontend) = self.wayland.as_ref()
            && let Some(owner) = owner
            && let Ok(client_data) = frontend
                .display_handle
                .backend_handle()
                .get_client_data(owner)
            && let Some(client_state) = (*client_data).downcast_ref::<DenialClientState>()
        {
            client_state.unregister_surface(&surface.id());
        }
        let orphaned_window = self.frontend().window_for_root_surface(surface);
        let was_focused = orphaned_window
            .as_ref()
            .is_some_and(|window| release_window_focus(self, window));
        let (tracked_in_scene, layout_changed) = {
            let frontend = self.frontend_mut();
            frontend.remove_foreign_toplevel(surface);
            if frontend.drag_icon.as_ref() == Some(surface) {
                frontend.drag_icon = None;
                frontend.pending_drag_icon = true;
            }
            let widget_detached = frontend.detach_widget_surface(surface);
            let tracked_in_scene = frontend.surface_id(surface).is_some_and(|id| {
                frontend.scene_surface_windows.contains_key(&id)
                    || frontend.scene_layer_surface_roots.contains(&id)
                    || frontend.scene_surface_widgets.contains(&id)
            }) || orphaned_window.is_some()
                || widget_detached
                || frontend.popups.find_popup(surface).is_some()
                || frontend.layer_root_surface(surface).is_some()
                || frontend.input_method.owns_popup_surface(surface);
            let layout_changed = frontend.remove_surface_state(surface, true);
            (tracked_in_scene, layout_changed)
        };
        if was_focused {
            activate_topmost_window(self);
        }
        if tracked_in_scene || layout_changed {
            self.scene_sync.mark_dirty();
        }
    }
}

impl BufferHandler for RuntimeState {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
        // Clients may destroy a buffer once it is released, including SHM
        // buffers that deniald releases right after snapshotting them. The
        // surface keeps those contents, so it stays buffered.
        let is_dmabuf = get_dmabuf(buffer).is_ok();
        self.frontend_mut().buffer_destroyed(is_dmabuf);
    }
}

impl DrmSyncobjHandler for RuntimeState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.frontend_mut().drm_syncobj_state.as_mut()
    }
}

impl ShmHandler for RuntimeState {
    fn shm_state(&self) -> &ShmState {
        &self.frontend().shm_state
    }
}

impl DmabufHandler for RuntimeState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.frontend_mut().dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        self.frontend_mut().queue_dmabuf_import(dmabuf, notifier);
    }
}

impl OutputHandler for RuntimeState {
    fn output_bound(&mut self, output: Output, wl_output: wl_output::WlOutput) {
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.foreign_toplevel_output_bound(&output, &wl_output);
        }
    }
}

impl smithay::wayland::fractional_scale::FractionalScaleHandler for RuntimeState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.frontend().update_surface_fractional_scale(&surface);
    }
}

impl denial_core::touch_grab::TouchCancellation for RuntimeState {
    type Recipient = Client;

    fn touch_recipient(&self, focus: &Self::TouchFocus) -> Option<Client> {
        focus.client()
    }

    fn cancel_touch_recipient(&mut self, client: &Client) {
        let touch = self.frontend().seat.get_touch().expect("seat has no touch");
        // client_touch only locks the resource list, not the inner grab lock.
        for resource in touch.client_touch(client) {
            resource.cancel();
        }
    }
}

impl SeatHandler for RuntimeState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = super::focus::ClientSurface;
    type TouchFocus = super::focus::ClientSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.frontend_mut().seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        let frontend = self.frontend_mut();
        frontend.update_tablet_cursor_image(image);
    }

    fn led_state_changed(
        &mut self,
        _seat: &Seat<Self>,
        led_state: smithay::input::keyboard::LedState,
    ) {
        let leds = led_state.into();
        for device in self.input_devices.keyboards.values_mut() {
            device.led_update(leds);
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocusTarget>) {
        if focused.is_some_and(|focus| !matches!(focus, KeyboardFocusTarget::Flutter)) {
            self.frontend_mut().clear_local_flutter_focus();
        }
        let display_handle = self.frontend().display_handle.clone();
        let client = focused
            .and_then(WaylandFocus::wl_surface)
            .and_then(|surface| display_handle.get_client(surface.id()).ok());
        let focused_surface = focused
            .and_then(WaylandFocus::wl_surface)
            .map(|surface| surface.into_owned());
        let focus_kind = focused
            .map(KeyboardFocusTarget::seat_focus_kind)
            .unwrap_or(super::SeatFocusKind::None);
        let input_method_changed = {
            let frontend = self.frontend_mut();
            frontend.text_input.set_keyboard_focus(
                &display_handle,
                focused_surface.clone(),
                focus_kind,
            );
            frontend.refresh_keyboard_resize();
            frontend.synchronize_input_method()
        };
        let attention_changed = self
            .frontend_mut()
            .attention_focus_changed(focused_surface.as_ref());
        if input_method_changed || attention_changed {
            self.scene_sync.mark_dirty();
        }
        self.frontend_mut()
            .shortcuts_inhibit_focus_changed(focused_surface.clone());
        // An X11 window's surface belongs to Xwayland, which serves every X11
        // application; the window names its own process. Smithay reads that
        // property as it changes, so no request to Xwayland waits here.
        let focused_process = match focused {
            #[cfg(feature = "xwayland")]
            Some(KeyboardFocusTarget::X11(surface)) => surface
                .pid()
                .and_then(|pid| libc::pid_t::try_from(pid).ok()),
            _ => client
                .as_ref()
                .and_then(|client| client.get_credentials(&display_handle).ok())
                .map(|credentials| credentials.pid),
        };
        crate::cpu_scheduling::focus_changed(focused_process);
        self.frontend_mut()
            .shortcut_recording_focus_changed(focused_process);
        self.frontend_mut()
            .cpu_floor_focus(focused_surface.as_ref(), focused_process);
        set_data_device_focus(&display_handle, seat, client.clone());
        set_primary_focus(&display_handle, seat, client);
        {
            super::clipboard_io::cancel_primary_copy(self);
            self.frontend_mut().primary_selection.clear();
            super::clipboard_io::release_deferred_clipboard_capture(self, focused_surface.as_ref());
        }
    }
}

// wp_cursor_shape_manager_v1 shares its dispatcher with tablet cursor shapes.
// Keep tablet-tool cursor requests on the same software-cursor path used by
// client pointer cursors so Flutter can publish them with the scene.
impl TabletSeatHandler for RuntimeState {
    type ToolFocus = WlSurface;

    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: CursorImageStatus,
    ) {
        let frontend = self.frontend_mut();
        frontend.update_cursor_image(image);
    }
}

impl PointerConstraintsHandler for RuntimeState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if self.secure_session_locked() {
            return;
        }
        if self
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.pointer_constraint_released_for_surface(surface))
        {
            return;
        }
        if pointer
            .current_focus()
            .is_some_and(|focus| focus.0 == *surface)
        {
            smithay::wayland::pointer_constraints::with_pointer_constraint(
                surface,
                pointer,
                |constraint| {
                    if let Some(constraint) = constraint {
                        constraint.activate();
                    }
                },
            );
        }
    }
}

impl SelectionHandler for RuntimeState {
    type SelectionUserData = super::super::clipboard::ClipboardSelection;

    fn new_selection(
        &mut self,
        selection: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if self.secure_session_locked() {
            return;
        }
        let mime_types = source
            .as_ref()
            .map(SelectionSource::mime_types)
            .unwrap_or_default();
        match selection {
            SelectionTarget::Clipboard => {
                clipboard_io::observe_selection(
                    self,
                    clipboard_io::CaptureOwner::Wayland,
                    &mime_types,
                );
            }
            SelectionTarget::Primary => {
                clipboard_io::observe_primary_selection(
                    self,
                    clipboard_io::CaptureOwner::Wayland,
                    &mime_types,
                );
            }
        }
        if let Err(error) = self
            .frontend_mut()
            .xwayland
            .publish_selection(selection, source.map(|_| mime_types))
        {
            warn!(%error, ?selection, "could not publish Wayland selection to Xwayland");
        }
    }

    fn send_selection(
        &mut self,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &super::super::clipboard::ClipboardSelection,
    ) {
        if self.secure_session_locked() {
            return;
        }
        if selection == SelectionTarget::Clipboard
            && let Some(item_id) = user_data.history_item_id()
        {
            clipboard_io::send_retained_selection(self, item_id, &mime_type, fd);
            return;
        }
        if let Err(error) = self
            .frontend_mut()
            .xwayland
            .send_selection(selection, mime_type, fd)
        {
            warn!(%error, ?selection, "could not transfer Xwayland selection data to Wayland");
        }
    }
}

impl DataDeviceHandler for RuntimeState {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.frontend_mut().data_device_state
    }
}

impl PrimarySelectionHandler for RuntimeState {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.frontend_mut().primary_selection_state
    }
}

impl ExtDataControlHandler for RuntimeState {
    fn data_control_state(&mut self) -> &mut ExtDataControlState {
        &mut self.frontend_mut().ext_data_control_state
    }
}

impl WlrDataControlHandler for RuntimeState {
    fn data_control_state(&mut self) -> &mut WlrDataControlState {
        &mut self.frontend_mut().wlr_data_control_state
    }
}

impl DndGrabHandler for RuntimeState {
    fn dropped(
        &mut self,
        target: Option<smithay::input::dnd::DndTarget<'_, Self>>,
        validated: bool,
        _seat: Seat<Self>,
        _location: Point<f64, Logical>,
    ) {
        {
            super::shell_drop::finish(self, target.is_none(), validated);
            self.frontend_mut().finish_drag();
        }
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: Point<f64, Logical>) {
        {
            super::shell_drop::finish(self, false, false);
            self.frontend_mut().finish_drag();
        }
    }
}

impl WaylandDndGrabHandler for RuntimeState {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        if self.secure_session_locked() {
            source.cancel();
            return;
        }
        match type_ {
            GrabType::Pointer => {
                let Some(pointer) = seat.get_pointer() else {
                    warn!("cancelled pointer DND request on a seat without a pointer");
                    source.cancel();
                    return;
                };
                let Some(start_data) = pointer.grab_start_data() else {
                    warn!("cancelled pointer DND request without an active pointer grab");
                    source.cancel();
                    return;
                };
                let display_handle = self.frontend().display_handle.clone();
                let source = self.frontend_mut().shell_drops.start(source);
                let grab = DnDGrab::new_pointer(&display_handle, start_data, source, seat);
                pointer.set_grab(self, grab, serial, Focus::Keep);
                self.frontend_mut().start_client_drag(icon);
            }
            GrabType::Touch => source.cancel(),
        }
    }
}

impl XdgShellHandler for RuntimeState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.frontend_mut().xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let focus = surface.wl_surface().clone();
        let keyboard = self
            .frontend()
            .seat
            .get_keyboard()
            .expect("seat has no keyboard");
        // Denial's own dialogs open pinned and without the keyboard.
        let own_dialog = super::own_dialogs::from_dialog(&focus);
        let window = Window::new_wayland_window(surface.clone());
        // The camera over the lock screen runs from the start, and comes to
        // the front of the apps only if the phone unlocks under it: an unlock
        // from the lock screen shows the app that was there before.
        let lock_camera = self.lock_camera.granted()
            && self
                .frontend()
                .window_of_lock_camera(&window, &self.lock_camera);
        let takes_focus = !own_dialog && !lock_camera;
        let initial_activation = {
            let frontend = self.frontend_mut();
            frontend.register_window(&focus);
            frontend.defer_initial_auxiliary_toplevel_placement(&focus);
            if frontend.windows_covered() && !lock_camera {
                // Opened behind the lock screen: suspended from the start.
                surface.with_pending_state(|pending| {
                    pending.states.set(xdg_toplevel::State::Suspended);
                });
            }
            let offset = frontend.next_window_offset;
            frontend.next_window_offset = (frontend.next_window_offset + 48).min(384);
            let output_geometry = frontend.new_window_output_geometry();
            let location = initial_toplevel_location(output_geometry, offset);
            frontend
                .space
                .map_element(window.clone(), location, !lock_camera);
            frontend.update_window_output_membership(&window);
            frontend.remember_layout_insertion_anchor(&window);
            if own_dialog && let Some(window_id) = frontend.surface_id(&focus) {
                frontend.set_window_pinned(window_id, None, true, false);
            }
            if takes_focus {
                for candidate in frontend.space.elements() {
                    let changed = candidate.set_activated(candidate == &window);
                    if changed && let Some(toplevel) = candidate.toplevel() {
                        toplevel.send_pending_configure();
                    }
                }
            }
            let initial_activation = frontend.surface_id(&focus).filter(|_| takes_focus);
            initial_activation
        };
        if takes_focus {
            request_keyboard_focus(
                self,
                &keyboard,
                Some(KeyboardFocusTarget::Wayland(focus)),
                SERIAL_COUNTER.next_serial(),
            );
        }
        if let Some(window_id) = initial_activation {
            self.window_events
                .pending
                .push(PendingWindowEvent::Activated(window_id));
        }
        self.scene_sync.mark_dirty();
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        let frontend = self.frontend_mut();
        frontend.unconstrain_popup(&surface);
        let wl_surface = surface.wl_surface().clone();
        let _ = frontend.popups.track_popup(PopupKind::Xdg(surface));
        frontend.update_surface_fractional_scale(&wl_surface);
        self.scene_sync.mark_dirty();
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let frontend = self.frontend_mut();
        if let Some(window) = frontend.window_for_root_surface(surface.wl_surface()) {
            frontend.reconcile_xdg_parent_change(&window);
        }
        self.scene_sync.mark_dirty();
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let (tracked, window_id) = {
            let frontend = self.frontend_mut();
            let root = surface.wl_surface();
            if let Some(window) = frontend.window_for_root_surface(root) {
                frontend.adopt_picture_in_picture_before_first_buffer(&window);
                frontend.update_foreign_toplevel(&window);
                (true, frontend.surface_id(root))
            } else {
                (false, None)
            }
        };
        if let Some(window_id) = window_id {
            self.scene_sync.mark_window_dirty(window_id);
        } else if tracked {
            self.scene_sync.mark_dirty();
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let (tracked, window_id) = {
            let frontend = self.frontend_mut();
            let root = surface.wl_surface();
            if let Some(window) = frontend.window_for_root_surface(root) {
                frontend.adopt_picture_in_picture_before_first_buffer(&window);
                frontend.update_foreign_toplevel(&window);
                (true, frontend.surface_id(root))
            } else {
                (false, None)
            }
        };
        if let Some(window_id) = window_id {
            self.scene_sync.mark_window_dirty(window_id);
        } else if tracked {
            self.scene_sync.mark_dirty();
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        let frontend = self.frontend_mut();
        frontend.unconstrain_popup(&surface);
        // The new popup state becomes current only when the client acknowledges
        // this configure and commits the popup surface. Queueing metadata on
        // that surface publishes the committed position even when the client
        // reuses its buffer without attaching or damaging it.
        frontend.queue_surface_commit(surface.wl_surface(), SurfaceCommitKind::Metadata);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        let Some(window) = window else {
            return;
        };
        if !managed_client_move_grab_allowed(self, &window) {
            warn!("ignored managed-window move while its geometry is constrained");
            return;
        }
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let start_data = self
            .frontend_mut()
            .take_client_pointer_press(surface.wl_surface(), serial)
            .or_else(|| checked_pointer_grab(&seat, surface.wl_surface(), serial));
        let Some(start_data) = start_data else {
            warn!(
                ?serial,
                "rejected XDG move without a matching implicit grab"
            );
            return;
        };
        let (initial_location, pending_restore) = {
            let frontend = self.frontend();
            (
                frontend.space.element_location(&window).unwrap_or_default(),
                deferred_move_restore(frontend, &window),
            )
        };
        if pending_restore.is_none() {
            self.frontend_mut().queue_drag_position(start_data.location);
            let geometry = self.frontend().window_geometry_target(&window);
            queue_window_placement(
                self,
                &window,
                geometry,
                WindowPlacementPhase::Begin,
                WindowPlacementChange::Move,
            );
        }
        let pointer = seat.get_pointer().expect("seat has no pointer");
        pointer.set_grab(
            self,
            MoveSurfaceGrab::new(start_data, window, initial_location, pending_restore),
            serial,
            Focus::Clear,
        );
        self.scene_sync.mark_dirty();
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edge: xdg_toplevel::ResizeEdge,
    ) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        let Some(window) = window else {
            return;
        };
        if !managed_client_grab_allowed(self, &window) {
            warn!("ignored managed-window resize while its geometry is constrained");
            return;
        }
        let Some(edges) = ResizeEdges::from_xdg(edge) else {
            return;
        };
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let start_data = self
            .frontend_mut()
            .take_client_pointer_press(surface.wl_surface(), serial)
            .or_else(|| checked_pointer_grab(&seat, surface.wl_surface(), serial));
        let Some(start_data) = start_data else {
            warn!(
                ?serial,
                "rejected XDG resize without a matching implicit grab"
            );
            return;
        };
        let (initial_location, initial_size) = {
            let frontend = self.frontend();
            (
                frontend.space.element_location(&window).unwrap_or_default(),
                frontend.window_geometry_target(&window).size,
            )
        };
        {
            let geometry = self.frontend().window_geometry_target(&window);
            queue_window_placement(
                self,
                &window,
                geometry,
                WindowPlacementPhase::Begin,
                WindowPlacementChange::Resize,
            );
        }
        self.frontend()
            .prepare_window_interactive_resize(&window, initial_size, false);
        let pointer = seat.get_pointer().expect("seat has no pointer");
        pointer.set_grab(
            self,
            ResizeSurfaceGrab::new(start_data, window, edges, initial_location, initial_size),
            serial,
            Focus::Clear,
        );
        self.scene_sync.mark_dirty();
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        if let Some(window) = window {
            apply_managed_client_state_request(self, &window, ManagedClientStateRequest::Maximize);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        if let Some(window) = window {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Unmaximize,
            );
        }
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        output: Option<wl_output::WlOutput>,
    ) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        if let Some(window) = window {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Fullscreen(output),
            );
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(surface.wl_surface()));
        if let Some(window) = window {
            apply_managed_client_state_request(
                self,
                &window,
                ManagedClientStateRequest::Unfullscreen,
            );
        }
    }

    fn minimize_request(&mut self, _surface: ToplevelSurface) {
        if let Some(window) = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(_surface.wl_surface()))
        {
            apply_managed_minimize(self, &window, true);
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat): Option<Seat<RuntimeState>> = Seat::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let mut grab = {
            let frontend = self.frontend_mut();
            let tracked_root = frontend.space.elements().any(|window| {
                window
                    .toplevel()
                    .is_some_and(|toplevel| toplevel.wl_surface() == &root)
            });
            if !tracked_root {
                return;
            }
            let result = frontend.popups.grab_popup(
                KeyboardFocusTarget::Wayland(root.clone()),
                kind,
                &seat,
                serial,
            );
            match result {
                Ok(grab) => grab,
                Err(error) => {
                    warn!(?error, ?serial, "rejected XDG popup grab");
                    return;
                }
            }
        };

        {
            let frontend = self.frontend_mut();
            frontend.client_pointer_capture = None;
            frontend.client_pointer_buttons.clear();
            frontend.client_pointer_presses.clear();
        }

        let previous_serial = grab.previous_serial().unwrap_or_else(|| grab.serial());
        let keyboard = seat.get_keyboard();
        let pointer = seat.get_pointer();
        let keyboard_conflict = keyboard.as_ref().is_some_and(|keyboard| {
            keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(previous_serial))
        });
        let pointer_conflict = pointer.as_ref().is_some_and(|pointer| {
            pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(previous_serial))
        });
        if keyboard_conflict || pointer_conflict {
            grab.ungrab(PopupUngrabStrategy::All);
            warn!(
                ?serial,
                keyboard_conflict, pointer_conflict, "rejected XDG popup grab over another grab"
            );
            self.scene_sync.mark_dirty();
            return;
        }

        if self
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.text_input.shell_captures_keyboard())
        {
            grab.ungrab(PopupUngrabStrategy::All);
            self.scene_sync.mark_dirty();
            return;
        }

        if let Some(keyboard) = keyboard {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = pointer {
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        {
            self.frontend_mut().client_popup_grab = Some(grab);
        }
        self.scene_sync.mark_dirty();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        super::input::cancel_touch_for_surface(self, surface.wl_surface());
        // Look up directly in `Space` because `ToplevelSurface::alive()` is
        // already false here and `wl_surface.destroy` may have already cleared
        // output membership.
        let window = self
            .frontend()
            .space
            .elements()
            .find(|window| {
                window
                    .toplevel()
                    .is_some_and(|toplevel| toplevel.wl_surface() == surface.wl_surface())
            })
            .cloned();
        let was_focused = window
            .as_ref()
            .is_some_and(|window| release_window_focus(self, window));
        // Native Wayland clients choose their normal size and may create
        // independent auxiliary toplevels with the same app_id. Destruction
        // is therefore not evidence of user placement intent; interactive
        // shell move/resize/state actions persist at their own end boundary.
        // Cleanup remains unconditional because role destruction can arrive
        // after Space has already lost the window.
        {
            let frontend = self.frontend_mut();
            frontend.remove_foreign_toplevel(surface.wl_surface());
            if let Some(window) = window.as_ref() {
                frontend.remove_window_from_layout(window, true);
            }
            frontend.remove_surface_state(surface.wl_surface(), false);
            if let Some(window) = window {
                frontend.space.unmap_elem(&window);
            }
        }
        if was_focused {
            activate_topmost_window(self);
        }
        self.scene_sync.mark_dirty();
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        super::input::cancel_touch_for_surface(self, surface.wl_surface());
        let frontend = self.frontend_mut();
        frontend.remove_surface_state(surface.wl_surface(), false);
        // The Flutter path does not call WaylandFrontend::render(), where
        // PopupManager cleanup normally lives. Reap dead popup trees and grabs
        // here so role churn cannot retain one entry per destroyed popup.
        frontend.popups.cleanup();
        self.scene_sync.mark_dirty();
    }
}

/// Decides whether an `xdg_activation_v1` request may focus and raise its
/// target window or should degrade to a wants-attention hint.
const fn xdg_activation_allows_focus(
    stale: bool,
    attention_only: bool,
    window_on_phone: bool,
    recent_phone_press: bool,
) -> bool {
    if stale {
        return false;
    }
    !attention_only || (window_on_phone && recent_phone_press)
}

/// Marks an activation token that came without user interaction.
struct AttentionOnly;

impl XdgActivationHandler for RuntimeState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.frontend_mut().xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if !self.client_activation_permitted() {
            return false;
        }
        // Tokens minted by clients must prove recent user interaction to move
        // the focus. Shell launch tokens bypass this callback and are trusted
        // by construction through create_external_token.
        let frontend = self.frontend_mut();
        let interacted = data.serial.is_some_and(|(serial, seat_resource)| {
            if Seat::from_resource(&seat_resource) != Some(frontend.seat.clone()) {
                return false;
            }
            let keyboard_recent = frontend
                .seat
                .get_keyboard()
                .and_then(|keyboard| keyboard.last_enter())
                .is_some_and(|last_enter| serial.is_no_older_than(&last_enter));
            keyboard_recent
                || frontend.widgets.accepts_activation_serial(
                    data.surface.as_ref(),
                    serial,
                    XDG_ACTIVATION_TOKEN_LIFETIME,
                )
        });
        if !interacted {
            data.user_data
                .insert_if_missing_threadsafe(|| AttentionOnly);
            frontend
                .xdg_activation_state
                .retain_tokens(|_, data| data.timestamp.elapsed() <= XDG_ACTIVATION_TOKEN_LIFETIME);
        }
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Activation tokens are capabilities. Consume every recognized token
        // exactly once, including rejected or stale requests.
        self.activation_state().remove_token(&token);
        if !self.client_activation_permitted() {
            debug!(app_id = ?data.app_id, "rejected locked XDG activation request");
            return;
        }

        let mut root = surface;
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let window = self
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_root_surface(&root));
        let Some(window) = window else {
            debug!(app_id = ?data.app_id, "ignored XDG activation for an unmanaged surface");
            return;
        };
        let stale = data.timestamp.elapsed() > XDG_ACTIVATION_TOKEN_LIFETIME;
        let attention_only = data.user_data.get::<AttentionOnly>().is_some();
        let window_on_phone = self.frontend().window_on_phone(&window);
        let recent_phone_press = self.frontend().recent_phone_press(MOBILE_ACTIVATION_GRACE);
        if !xdg_activation_allows_focus(stale, attention_only, window_on_phone, recent_phone_press) {
            // The app may not take the focus, but the user can hear about it.
            if self.frontend_mut().set_wants_attention(&window, true) {
                self.scene_sync.mark_dirty();
            }
        } else if activate_window(self, &window, SERIAL_COUNTER.next_serial()) {
            debug!(
                app_id = ?data.app_id,
                mobile_fallback = attention_only && window_on_phone && recent_phone_press,
                "honored XDG activation request"
            );
        }
    }
}

impl XdgForeignHandler for RuntimeState {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self
            .wayland
            .as_mut()
            .expect("XDG foreign dispatched without Wayland frontend")
            .xdg_foreign_state
    }
}

const fn shell_decoration_mode() -> XdgDecorationMode {
    // Flutter owns the visible frame, title bar, shadows, and window actions.
    // Advertising client-side decorations would render a second frame inside
    // that shell-owned frame, so Denial deliberately keeps one policy for
    // defaults as well as explicit client requests.
    XdgDecorationMode::ServerSide
}

/// Whether a client that asked for `requested` draws its own title bar: one
/// that asks for client-side decorations, as a browser with its tabs in the
/// title bar does. The shell then leaves its title bar out and keeps the
/// rest of its frame. A client that never uses xdg-decoration does not get
/// here: it draws its own too (`ClientTitleBar`).
const fn client_draws_title_bar(requested: Option<XdgDecorationMode>) -> bool {
    matches!(requested, Some(XdgDecorationMode::ClientSide))
}

fn configure_shell_decoration(
    state: &mut RuntimeState,
    toplevel: &ToplevelSurface,
    requested: Option<XdgDecorationMode>,
) {
    set_client_title_bar(toplevel, client_draws_title_bar(requested));
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(shell_decoration_mode());
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
    // The shell reframes the window from its next description.
    state.scene_sync.mark_dirty();
}

impl XdgDecorationHandler for RuntimeState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        configure_shell_decoration(self, &toplevel, None);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: XdgDecorationMode) {
        configure_shell_decoration(self, &toplevel, Some(mode));
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        configure_shell_decoration(self, &toplevel, None);
    }
}

fn handle_xdg_commit(
    popups: &mut PopupManager,
    root_window: Option<&Window>,
    surface: &WlSurface,
) {
    if let Some(toplevel) = root_window.and_then(Window::toplevel) {
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .expect("missing XDG toplevel state")
                .lock()
                .expect("poisoned XDG toplevel state")
                .initial_configure_sent
        });
        if !initial_configure_sent {
            toplevel.send_configure();
        }
    }

    popups.commit(surface);
    if let Some(PopupKind::Xdg(popup)) = popups.find_popup(surface)
        && !popup.is_initial_configure_sent()
        && let Err(error) = popup.send_configure()
    {
        // A client may destroy the popup while its requests are being
        // drained. Reject that popup without escalating a stale resource into
        // a compositor-wide panic.
        warn!(%error, surface_id = ?surface.id(), "initial XDG popup configure failed");
    }
}

#[cfg(test)]
mod xdg_activation_policy_tests {
    use super::xdg_activation_allows_focus;

    #[test]
    fn desktop_attention_only_tokens_never_steal_focus() {
        assert!(!xdg_activation_allows_focus(false, true, false, true));
        assert!(!xdg_activation_allows_focus(false, true, false, false));
        assert!(xdg_activation_allows_focus(false, false, false, false));
    }

    #[test]
    fn phone_honors_attention_only_tokens_only_after_recent_press() {
        assert!(xdg_activation_allows_focus(false, true, true, true));
        assert!(!xdg_activation_allows_focus(false, true, true, false));
        assert!(!xdg_activation_allows_focus(true, true, true, true));
        assert!(!xdg_activation_allows_focus(true, false, true, true));
    }
}
