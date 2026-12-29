//! How often a minimized window may draw, and what Denial shows meanwhile.
//!
//! On the phone a minimized window gets no frame callbacks: it is paused, and
//! Denial keeps showing its last frame. Some clients draw a transparent
//! buffer once they are suspended; that frame never reaches the scene. The
//! callbacks a paused window asks for are parked and sent once it is
//! restored, and the kept frame stays until the restored window shows a new
//! one. The desktop shell lets minimized windows draw at the output's rate,
//! and so do windows on a desk next to the phone.
//!
//! A window that committed a frame while minimized shows that frame as soon
//! as it is restored. The kept frame holds the buffer of an older frame, and
//! a client may need that buffer back before it draws again: Chrome
//! acknowledges a frame only once the buffer of the frame before it is
//! released. Keeping the old frame until a new one arrives would wait for
//! good.
//!
//! A restored window that keeps its kept frame for a second reports what its
//! surfaces committed meanwhile: how many commits arrived, how many applied
//! and how many applied while it still counted as minimized. For three
//! seconds after a restore, each of the window's surfaces reports the
//! commits it applied and the buffers it published to the scene.
//!
//! The session lock screen covers every window: all of them are suspended
//! while the session is locked, so apps stay paused until it unlocks. One
//! window may show over the phone's lock screen and keep running: the calls
//! app's while its call stands, the clock app's while its alarm rings, or the
//! camera's on the terms of `lock_camera`. Windows on inactive desktop
//! workspaces are suspended the same way until their workspace becomes active.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Size};
use smithay::wayland::compositor::{TraversalAction, with_states, with_surface_tree_upward};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use tracing::{info, warn};

use super::WaylandFrontend;
use super::managed_window::ManagedWindow;

/// How often a window gets frame callbacks. Per-app rates for minimized
/// windows go here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramePace {
    /// Every output frame it is on.
    Output,
    /// None until it is restored.
    Paused,
}

/// How long a restored window may show its kept frame before it reports.
const THAW_REPORT: Duration = Duration::from_secs(1);

/// How long Denial follows a restored window's surfaces before it reports.
const RESTORE_WATCH: Duration = Duration::from_secs(3);

/// Hard ceiling for briefly waking a minimized mobile window to paint a new
/// split/standalone size for Recents before re-suspending it.
const RESIZE_WAKE_TIMEOUT: Duration = Duration::from_millis(750);

/// Short settle grace after a woken minimized window commits its resized frame,
/// allowing subsurfaces or multi-layer clients to finish painting cleanly.
const RESIZE_WAKE_SETTLE: Duration = Duration::from_millis(120);

/// Fallback ceiling for a thawing desktop window that committed while hidden
/// and does not repaint immediately upon un-suspending.
const DESKTOP_THAW_FALLBACK: Duration = Duration::from_millis(500);

/// A minimized mobile window temporarily woken to render a new layout size in
/// Recents without stealing focus or changing its minimized state.
#[derive(Debug)]
struct ResizeWake {
    target_size: Size<i32, Logical>,
    initial_size: Size<i32, Logical>,
    deadline: Instant,
    settle_at: Option<Instant>,
    received_visual: bool,
}

/// What one surface of a restored window did since the restore.
#[derive(Debug, Default)]
struct SurfaceTally {
    applied: u32,
    visual: u32,
    published: u32,
}

/// The window restored last, followed for [`RESTORE_WATCH`].
#[derive(Debug)]
struct RestoreWatch {
    root: ObjectId,
    since: Instant,
    /// Publishes skipped because the window was frozen.
    held: u32,
    surfaces: HashMap<ObjectId, SurfaceTally>,
}

/// A restored window still showing its kept frame, and what its surfaces
/// committed since it was restored.
#[derive(Debug)]
struct Thaw {
    since: Instant,
    /// Optional fallback deadline for desktop thaws so static clients that do
    /// not redraw on un-suspend still publish any held frame.
    deadline: Option<Instant>,
    /// Commits that reached Denial, before any blocker held them.
    arrived: u32,
    /// Commits Denial applied.
    applied: u32,
    /// Applied commits with new content while the window was minimized.
    visual_while_minimized: u32,
    reported: bool,
}

impl Thaw {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            deadline: None,
            arrived: 0,
            applied: 0,
            visual_while_minimized: 0,
            reported: false,
        }
    }

    fn with_deadline(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..Self::new()
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct MinimizedWindows {
    /// Paused windows that asked for a frame callback.
    parked: HashSet<ObjectId>,
    /// Desktop windows whose kept frame is frozen while suspended so post-hide
    /// blank commits (such as Steam/CEF on `_NET_WM_STATE_HIDDEN`) do not
    /// overwrite Overview or workspace-transition textures.
    frozen_suspended: HashSet<ObjectId>,
    /// Restored windows still showing their kept frame.
    thawing: HashMap<ObjectId, Thaw>,
    /// Minimized mobile windows briefly woken to paint a new layout size.
    resize_wakes: HashMap<ObjectId, ResizeWake>,
    /// The window restored last, while it is followed.
    watch: Option<RestoreWatch>,
    /// The textures of frozen windows in the scene last built: they keep
    /// their frame without being given a new one.
    kept_textures: Vec<u64>,
    /// The lock screen covers every window.
    covered: bool,
    /// The window shown over the lock screen, by root surface.
    over_lock: Option<ObjectId>,
}

fn window_names_app(window: &Window, app_id: &str) -> bool {
    ManagedWindow::new(window)
        .and_then(|managed| managed.identity())
        .is_some_and(|identity| identity.app_id() == app_id)
}

impl WaylandFrontend {
    fn frame_pace(&self, root: &ObjectId) -> FramePace {
        if self.surface_is_minimized(root)
            && self.root_on_phone(root)
            && !self.minimized_windows.resize_wakes.contains_key(root)
        {
            FramePace::Paused
        } else {
            FramePace::Output
        }
    }

    /// Whether the minimized window rooted at `root` is briefly woken to
    /// repaint at a newly assigned layout size.
    pub(super) fn resize_wake_active(&self, root: &ObjectId) -> bool {
        self.minimized_windows.resize_wakes.contains_key(root)
    }

    /// Briefly wakes a minimized mobile window so it can process a new split
    /// or standalone configure and commit a fresh preview frame for Recents,
    /// without focusing it or altering its logical minimized state.
    pub(super) fn wake_minimized_for_resize(
        &mut self,
        window: &Window,
        target_size: Size<i32, Logical>,
    ) {
        if !self.mobile_shell || self.window_covered(window) {
            return;
        }
        let Some(root_surface) = self.window_root_surface(window) else {
            return;
        };
        let root = root_surface.id();
        if !self.surface_is_minimized(&root) || !self.root_on_phone(&root) {
            return;
        }
        let client_target = super::app_scale::client_size(&root_surface, target_size);
        let initial_size = window.geometry().size;
        let now = Instant::now();
        self.minimized_windows.resize_wakes.insert(
            root.clone(),
            ResizeWake {
                target_size: client_target,
                initial_size,
                deadline: now + RESIZE_WAKE_TIMEOUT,
                settle_at: None,
                received_visual: false,
            },
        );
        self.sync_window_suspended(window);
        // Release any buffer held from while minimized so clients like
        // Chromium are never blocked waiting on an old buffer release.
        if self.publish_held_frames(&root)
            && let Some(wake) = self.minimized_windows.resize_wakes.get_mut(&root)
        {
            wake.received_visual = true;
        }
        if self.minimized_windows.parked.remove(&root) {
            self.pending_frame_callback_windows.insert(root);
        }
    }

    /// Earliest instant at which a briefly woken minimized window should
    /// return to suspended state.
    pub(crate) fn resize_wake_deadline(&self) -> Option<Instant> {
        self.minimized_windows
            .resize_wakes
            .values()
            .map(|wake| wake.settle_at.unwrap_or(wake.deadline))
            .min()
    }

    /// Re-suspends any minimized mobile windows whose brief resize wake has
    /// settled or timed out, freezing their newly resized preview frames.
    pub(crate) fn expire_resize_wakes(&mut self, now: Instant) -> bool {
        if self.minimized_windows.resize_wakes.is_empty() {
            return false;
        }
        let expired: Vec<ObjectId> = self
            .minimized_windows
            .resize_wakes
            .iter()
            .filter_map(|(root, wake)| {
                let until = wake.settle_at.unwrap_or(wake.deadline);
                (now >= until).then(|| root.clone())
            })
            .collect();
        if expired.is_empty() {
            return false;
        }
        for root in expired {
            self.minimized_windows.resize_wakes.remove(&root);
            if !self.surface_is_minimized(&root) || !self.root_on_phone(&root) {
                continue;
            }
            if self.pending_frame_callback_windows.remove(&root) {
                self.minimized_windows.parked.insert(root.clone());
            }
            if let Some(window) = self.window_for_object_id(&root) {
                self.sync_window_suspended(&window);
            }
        }
        true
    }

    /// Whether the window rooted at `root` gets no frame callbacks until it
    /// is restored.
    pub(super) fn window_paused(&self, root: &ObjectId) -> bool {
        self.frame_pace(root) == FramePace::Paused
    }

    /// Queues the frame callbacks of the window rooted at `root` for the next
    /// output frame, or parks them while the window is paused.
    pub(super) fn queue_window_frame_callbacks(&mut self, root: ObjectId) {
        match self.frame_pace(&root) {
            FramePace::Output => {
                self.pending_frame_callback_windows.insert(root);
            }
            FramePace::Paused => {
                self.minimized_windows.parked.insert(root);
            }
        }
    }

    /// Follows the window rooted at `root` being minimized or restored.
    pub(super) fn minimized_changed(&mut self, root: &ObjectId, minimized: bool) {
        if !self.root_on_phone(root) {
            return;
        }
        self.minimized_windows.resize_wakes.remove(root);
        if minimized {
            if let Some(thaw) = self.minimized_windows.thawing.remove(root)
                && !thaw.reported
                && thaw.since.elapsed() >= THAW_REPORT
            {
                warn!(
                    surface_id = ?root,
                    frozen_ms = thaw.since.elapsed().as_millis() as u64,
                    arrived = thaw.arrived,
                    applied = thaw.applied,
                    visual_while_minimized = thaw.visual_while_minimized,
                    "restored window minimized again while still showing its kept frame"
                );
            }
            if self.pending_frame_callback_windows.remove(root) {
                self.minimized_windows.parked.insert(root.clone());
            }
        } else {
            self.keep_window_on_phone(root);
            self.report_restore_watch();
            info!(surface_id = ?root, "window restored");
            self.minimized_windows.watch = Some(RestoreWatch {
                root: root.clone(),
                since: Instant::now(),
                held: 0,
                surfaces: HashMap::new(),
            });
            if !self.publish_held_frames(root) {
                self.minimized_windows
                    .thawing
                    .insert(root.clone(), Thaw::new());
            }
            if self.minimized_windows.parked.remove(root) {
                self.pending_frame_callback_windows.insert(root.clone());
            }
        }
    }

    /// Publishes the frames the restored window rooted at `root` committed
    /// while it was minimized, which the kept frame held back. Returns
    /// whether there were any: the window then shows them at once, and the
    /// buffers under its kept frame go back to the client.
    fn publish_held_frames(&mut self, root: &ObjectId) -> bool {
        let Some(surface) = self
            .space
            .elements()
            .find_map(|window| self.window_root_surface(window).filter(|s| s.id() == *root))
        else {
            return false;
        };
        let mut held = 0_u32;
        with_surface_tree_upward(
            &surface,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, _, _| {
                held += u32::from(self.surfaces.has_pending_commit(&surface.id()))
            },
            |_, _, _| true,
        );
        if held == 0 {
            return false;
        }
        let published = self.publish_surface_commits(&surface);
        info!(
            surface_id = ?root,
            surfaces = held,
            "restored window shows the frame it committed while minimized"
        );
        self.recycle_published_surface_ids(published.buffer_surface_ids);
        true
    }


    /// Whether the lock screen covers every window: they stay suspended.
    pub(super) fn windows_covered(&self) -> bool {
        self.minimized_windows.covered
    }

    /// Whether the lock screen keeps `window` suspended: every window but the
    /// one shown over it.
    pub(super) fn window_covered(&self, window: &Window) -> bool {
        self.minimized_windows.covered && !self.window_over_lock(window)
    }

    pub(super) fn window_id_covered(&self, window_id: u64) -> bool {
        if !self.minimized_windows.covered {
            return false;
        }
        let over_lock_id = self
            .minimized_windows
            .over_lock
            .as_ref()
            .and_then(|root| self.surfaces.stable_id(root));
        over_lock_id != Some(window_id)
    }

    /// Whether `window` should currently be told it is suspended/hidden
    /// (`xdg_toplevel::State::Suspended` on Wayland, `_NET_WM_STATE_HIDDEN`
    /// and `WM_STATE = IconicState` on X11).
    pub(super) fn window_should_suspend(&self, window: &Window) -> bool {
        let root = self.window_root_surface(window);
        let minimized = root
            .as_ref()
            .is_some_and(|root| self.surface_is_minimized(&root.id()));
        let resize_wake = root
            .as_ref()
            .is_some_and(|root| self.resize_wake_active(&root.id()));
        should_suspend_window(
            self.window_covered(window),
            minimized,
            resize_wake,
            self.window_on_inactive_workspace(window),
        )
    }

    /// Synchronizes `window`'s protocol-level suspended/hidden state with its
    /// current lock-cover, minimized, resize-wake, and workspace visibility.
    /// On desktop, keeps the last pre-suspend frame frozen while suspended so
    /// clients that clear their surface on suspend or `_NET_WM_STATE_HIDDEN`
    /// do not overwrite Overview or workspace previews with a blank frame.
    ///
    /// Returns `true` when un-suspending a desktop window immediately
    /// published held frames and the scene should be resynchronized.
    pub(super) fn sync_window_suspended(&mut self, window: &Window) -> bool {
        let should_suspend = self.window_should_suspend(window);
        let managed = ManagedWindow::new(window);
        let is_x11 = managed.as_ref().is_some_and(|managed| managed.facts().x11);
        let mut published_held = false;
        if let Some(root) = self.window_root_surface(window) {
            let root_id = root.id();
            if self.root_on_phone(&root_id) {
                self.minimized_windows.frozen_suspended.remove(&root_id);
            } else {
                let was_frozen = self.minimized_windows.frozen_suspended.contains(&root_id);
                let has_published = should_suspend
                    && self.surfaces.stable_id(&root_id).is_some_and(|id| {
                        self.scene_surface_windows.contains_key(&id)
                            || self.scene_surface_windows.values().any(|&owner| owner == id)
                    });
                match desktop_freeze_transition(
                    was_frozen,
                    should_suspend,
                    has_published,
                    is_x11,
                ) {
                    DesktopFreezeTransition::NoChange => {}
                    DesktopFreezeTransition::Freeze => {
                        self.minimized_windows.thawing.remove(&root_id);
                        self.minimized_windows.frozen_suspended.insert(root_id);
                    }
                    DesktopFreezeTransition::ThawOnNextVisual => {
                        self.minimized_windows.frozen_suspended.remove(&root_id);
                        self.minimized_windows.thawing.insert(
                            root_id,
                            Thaw::with_deadline(Instant::now() + DESKTOP_THAW_FALLBACK),
                        );
                    }
                    DesktopFreezeTransition::PublishHeldOrThaw => {
                        self.minimized_windows.frozen_suspended.remove(&root_id);
                        if self.publish_held_frames(&root_id) {
                            published_held = true;
                        } else {
                            self.minimized_windows.thawing.insert(
                                root_id,
                                Thaw::with_deadline(Instant::now() + DESKTOP_THAW_FALLBACK),
                            );
                        }
                    }
                }
            }
        }
        if let Some(managed) = managed {
            managed.prepare_suspended(should_suspend);
        }
        published_held
    }

    /// Synchronizes every mapped managed window's suspended/hidden state.
    pub(super) fn sync_all_windows_suspended(&mut self) -> bool {
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        let mut published_held = false;
        for window in &windows {
            published_held |= self.sync_window_suspended(window);
        }
        published_held
    }

    /// Earliest fallback deadline for a thawing desktop window.
    pub(crate) fn desktop_thaw_deadline(&self) -> Option<Instant> {
        self.minimized_windows
            .thawing
            .values()
            .filter_map(|thaw| thaw.deadline)
            .min()
    }

    /// Releases desktop windows whose thaw fallback elapsed without a fresh
    /// visual commit, publishing any commits held while suspended.
    pub(crate) fn expire_desktop_thaws(&mut self, now: Instant) -> bool {
        if self.minimized_windows.thawing.is_empty() {
            return false;
        }
        let expired: Vec<ObjectId> = self
            .minimized_windows
            .thawing
            .iter()
            .filter_map(|(root, thaw)| {
                thaw.deadline
                    .is_some_and(|deadline| now >= deadline)
                    .then(|| root.clone())
            })
            .collect();
        if expired.is_empty() {
            return false;
        }
        for root in expired {
            self.minimized_windows.thawing.remove(&root);
            if !self.window_frozen(&root) {
                self.publish_held_frames(&root);
            }
        }
        true
    }

    pub(super) fn window_over_lock(&self, window: &Window) -> bool {
        self.minimized_windows
            .over_lock
            .as_ref()
            .is_some_and(|over_lock| {
                self.window_root_surface(window)
                    .is_some_and(|root| root.id() == *over_lock)
            })
    }

    /// The window of `app_id`, as it names itself.
    pub(super) fn window_of_app(&self, app_id: &str) -> Option<Window> {
        self.space
            .elements()
            .find(|window| window_names_app(window, app_id))
            .cloned()
    }

    /// Whether `window` belongs to the process Denial started for the lock
    /// screen's camera: an unsandboxed Wayland client in that process's
    /// session.
    pub(super) fn window_of_lock_camera(
        &self,
        window: &Window,
        camera: &crate::lock_camera::LockCamera,
    ) -> bool {
        let Some(process) = camera.process() else {
            return false;
        };
        window
            .toplevel()
            .and_then(|toplevel| toplevel.wl_surface().client())
            .filter(super::security_context::is_public_session_client)
            .and_then(|client| client.get_credentials(&self.display_handle).ok())
            // SAFETY: getsid reads a number and touches no memory.
            .is_some_and(|credentials| unsafe { libc::getsid(credentials.pid) } == process)
    }

    /// The window the lock screen's camera has open, whatever its state.
    pub(crate) fn lock_camera_window(
        &self,
        camera: &crate::lock_camera::LockCamera,
    ) -> Option<crate::lock_camera::CameraWindow> {
        camera.process()?;
        let app_id = self.settings.camera_app();
        self.space.elements().find_map(|window| {
            if !window_names_app(window, app_id) || !self.window_of_lock_camera(window, camera) {
                return None;
            }
            let root = self.window_root_surface(window)?;
            Some(crate::lock_camera::CameraWindow {
                id: self.surface_id(&root)?,
                minimized: self.surface_is_minimized(&root.id()),
                drawn: !window.bbox().is_empty(),
            })
        })
    }

    /// Shows `window` over the lock screen and lets it run, or none with
    /// `None`. Returns the window when it newly shows there.
    pub(super) fn set_over_lock_window(&mut self, window: Option<Window>) -> Option<Window> {
        let window = window.filter(|_| self.mobile_shell && self.minimized_windows.covered);
        let root = window
            .as_ref()
            .and_then(|window| self.window_root_surface(window))
            .map(|root| root.id());
        if root == self.minimized_windows.over_lock {
            return None;
        }
        let previous = std::mem::replace(&mut self.minimized_windows.over_lock, root);
        self.charge_hold_dirty = true;
        if let Some(previous) = previous
            && let Some(previous_window) = self.window_for_object_id(&previous)
        {
            self.sync_window_suspended(&previous_window);
        }
        let window = window?;
        if let Some(managed) = ManagedWindow::new(&window) {
            managed.prepare_suspended(false);
        }
        Some(window)
    }

    /// Follows the session lock: suspends every window while the lock screen
    /// covers it, and gives unlocked windows back their state.
    pub(crate) fn set_windows_covered(&mut self, covered: bool) -> bool {
        if self.minimized_windows.covered == covered {
            return false;
        }
        self.minimized_windows.covered = covered;
        self.minimized_windows.over_lock = None;
        if covered {
            self.minimized_windows.resize_wakes.clear();
        }
        self.charge_hold_dirty = true;
        self.sync_all_windows_suspended()
    }

    pub(crate) fn mobile_shell(&self) -> bool {
        self.mobile_shell
    }

    /// Whether any window is currently frozen or thawing and therefore keeping
    /// its last rendered frame.
    pub(super) fn has_potentially_frozen_windows(&self) -> bool {
        !self.minimized_windows.thawing.is_empty()
            || !self.minimized_windows.frozen_suspended.is_empty()
            || (self.mobile_shell
                && self
                    .window_registry
                    .iter()
                    .any(|(_, record)| record.minimized))
    }

    /// Whether the window rooted at `root` shows its kept frame instead of
    /// its committed buffers.
    pub(super) fn window_frozen(&self, root: &ObjectId) -> bool {
        if self.root_on_phone(root) {
            if let Some(wake) = self.minimized_windows.resize_wakes.get(root) {
                return !wake.received_visual;
            }
            return self.surface_is_minimized(root)
                || self.minimized_windows.thawing.contains_key(root);
        }
        self.minimized_windows.frozen_suspended.contains(root)
            || self.minimized_windows.thawing.contains_key(root)
    }

    /// A commit reached a surface, before any blocker holds it.
    pub(super) fn note_thawing_commit_arrived(&mut self, surface: &WlSurface) {
        if self.minimized_windows.thawing.is_empty() {
            return;
        }
        let Some(root) = self.owning_toplevel_surface(surface) else {
            return;
        };
        let root = root.id();
        if let Some(thaw) = self.minimized_windows.thawing.get_mut(&root) {
            thaw.arrived += 1;
            self.report_long_thaw(&root);
        }
    }

    /// A surface's commit applied. One with new content makes a restored
    /// window it belongs to show its buffers again from this commit on.
    pub(super) fn thaw_on_commit(&mut self, surface: &WlSurface, visual: bool) {
        if let Some(tally) = self.watched_surface(surface) {
            tally.applied += 1;
            tally.visual += u32::from(visual);
        }
        if self
            .minimized_windows
            .watch
            .as_ref()
            .is_some_and(|watch| watch.since.elapsed() >= RESTORE_WATCH)
        {
            self.report_restore_watch();
        }
        if visual
            && !self.minimized_windows.resize_wakes.is_empty()
            && let Some(root_surface) = self.owning_toplevel_surface(surface)
        {
            let root = root_surface.id();
            if self.minimized_windows.resize_wakes.contains_key(&root) {
                let (committed_size, acked_target) = self
                    .window_for_object_id(&root)
                    .map(|window| {
                        let size = window.geometry().size;
                        let target = self
                            .minimized_windows
                            .resize_wakes
                            .get(&root)
                            .map(|wake| wake.target_size);
                        let acked = window.toplevel().is_some_and(|toplevel| {
                            target.is_some()
                                && with_states(toplevel.wl_surface(), |states| {
                                    states
                                        .data_map
                                        .get::<XdgToplevelSurfaceData>()
                                        .is_some_and(|data| {
                                            data.lock()
                                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                                .last_acked
                                                .as_ref()
                                                .and_then(|configure| configure.state.size)
                                                == target
                                        })
                                })
                        });
                        (size, acked)
                    })
                    .unwrap_or((Size::from((0, 0)), false));
                if let Some(wake) = self.minimized_windows.resize_wakes.get_mut(&root) {
                    wake.received_visual = true;
                    let resized = committed_size != wake.initial_size
                        || ((committed_size.w - wake.target_size.w).abs() <= 4
                            && (committed_size.h - wake.target_size.h).abs() <= 4);
                    if wake.settle_at.is_none() && (resized || acked_target) {
                        let now = Instant::now();
                        wake.settle_at = Some((now + RESIZE_WAKE_SETTLE).min(wake.deadline));
                    }
                }
            }
        }
        if self.minimized_windows.thawing.is_empty() {
            return;
        }
        let Some(root) = self.owning_toplevel_surface(surface) else {
            return;
        };
        let root = root.id();
        let still_frozen = self.surface_is_minimized(&root)
            || self.minimized_windows.frozen_suspended.contains(&root);
        let Some(thaw) = self.minimized_windows.thawing.get_mut(&root) else {
            return;
        };
        thaw.applied += 1;
        if !visual {
            self.report_long_thaw(&root);
            return;
        }
        if still_frozen {
            thaw.visual_while_minimized += 1;
            self.report_long_thaw(&root);
            return;
        }
        let thaw = self
            .minimized_windows
            .thawing
            .remove(&root)
            .expect("thawing window exists");
        info!(
            surface_id = ?root,
            by = ?surface.id(),
            frozen_ms = thaw.since.elapsed().as_millis() as u64,
            arrived = thaw.arrived,
            applied = thaw.applied,
            "restored window shows new frames again"
        );
    }

    /// The tally of `surface` when it belongs to the followed window.
    fn watched_surface(&mut self, surface: &WlSurface) -> Option<&mut SurfaceTally> {
        let watched = self.minimized_windows.watch.as_ref()?.root.clone();
        let root = self.owning_toplevel_surface(surface)?;
        if root.id() != watched {
            return None;
        }
        Some(
            self.minimized_windows
                .watch
                .as_mut()?
                .surfaces
                .entry(surface.id())
                .or_default(),
        )
    }

    /// A publish of the window rooted at `root` waited for it to thaw.
    pub(super) fn note_held_publish(&mut self, root: &ObjectId) {
        if let Some(watch) = self.minimized_windows.watch.as_mut()
            && watch.root == *root
        {
            watch.held += 1;
        }
    }

    /// `surface`'s applied commit reached the scene.
    pub(super) fn note_published(&mut self, surface: &WlSurface) {
        if let Some(tally) = self.watched_surface(surface) {
            tally.published += 1;
        }
    }

    fn report_restore_watch(&mut self) {
        let Some(watch) = self.minimized_windows.watch.take() else {
            return;
        };
        info!(
            surface_id = ?watch.root,
            watched_ms = watch.since.elapsed().as_millis() as u64,
            held = watch.held,
            minimized = self.surface_is_minimized(&watch.root),
            frozen = self.window_frozen(&watch.root),
            surfaces = watch.surfaces.len(),
            "restored window after the restore"
        );
        for (surface, tally) in &watch.surfaces {
            let stable_id = self.surfaces.stable_id(surface);
            info!(
                root = ?watch.root,
                surface_id = ?surface,
                stable_id,
                in_scene = stable_id.is_some_and(|id| self.scene_surface_windows.contains_key(&id)),
                applied = tally.applied,
                visual = tally.visual,
                published = tally.published,
                "restored window surface"
            );
        }
    }

    fn report_long_thaw(&mut self, root: &ObjectId) {
        let minimized = self.surface_is_minimized(root);
        let Some(thaw) = self.minimized_windows.thawing.get_mut(root) else {
            return;
        };
        if thaw.reported || thaw.since.elapsed() < THAW_REPORT {
            return;
        }
        thaw.reported = true;
        warn!(
            surface_id = ?root,
            frozen_ms = thaw.since.elapsed().as_millis() as u64,
            arrived = thaw.arrived,
            applied = thaw.applied,
            visual_while_minimized = thaw.visual_while_minimized,
            minimized,
            "restored window still shows its kept frame"
        );
    }

    pub(super) fn clear_kept_textures(&mut self) {
        self.minimized_windows.kept_textures.clear();
    }

    pub(super) fn keep_texture(&mut self, texture_id: u64) {
        self.minimized_windows.kept_textures.push(texture_id);
    }

    /// The textures of frozen windows in the scene last built.
    pub fn kept_texture_ids(&self) -> &[u64] {
        &self.minimized_windows.kept_textures
    }

    pub(super) fn forget_minimized_window(&mut self, root: &ObjectId) {
        self.minimized_windows.parked.remove(root);
        self.minimized_windows.frozen_suspended.remove(root);
        self.minimized_windows.thawing.remove(root);
        self.minimized_windows.resize_wakes.remove(root);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopFreezeTransition {
    NoChange,
    Freeze,
    ThawOnNextVisual,
    PublishHeldOrThaw,
}

fn desktop_freeze_transition(
    was_frozen: bool,
    should_suspend: bool,
    has_published: bool,
    is_x11: bool,
) -> DesktopFreezeTransition {
    if should_suspend {
        if has_published {
            DesktopFreezeTransition::Freeze
        } else {
            DesktopFreezeTransition::NoChange
        }
    } else if was_frozen {
        if is_x11 {
            DesktopFreezeTransition::ThawOnNextVisual
        } else {
            DesktopFreezeTransition::PublishHeldOrThaw
        }
    } else {
        DesktopFreezeTransition::NoChange
    }
}

fn should_suspend_window(
    covered: bool,
    minimized: bool,
    resize_wake: bool,
    inactive_workspace: bool,
) -> bool {
    covered || (minimized && !resize_wake) || inactive_workspace
}

#[cfg(test)]
mod tests {
    use super::{DesktopFreezeTransition, desktop_freeze_transition, should_suspend_window};

    #[test]
    fn suspend_policy_combines_lock_minimize_resize_wake_and_workspace() {
        // Active, visible, unlocked window runs normally.
        assert!(!should_suspend_window(false, false, false, false));
        // Lock screen suspends even when active or during a resize wake.
        assert!(should_suspend_window(true, false, false, false));
        assert!(should_suspend_window(true, true, true, false));
        // Minimized suspends unless briefly woken for Recents resize.
        assert!(should_suspend_window(false, true, false, false));
        assert!(!should_suspend_window(false, true, true, false));
        // Inactive workspace suspends even when not minimized.
        assert!(should_suspend_window(false, false, false, true));
    }

    #[test]
    fn desktop_freeze_protects_published_windows_and_thaws_cleanly() {
        // Newly opened window on an inactive workspace has no kept frame yet.
        assert_eq!(
            desktop_freeze_transition(false, true, false, true),
            DesktopFreezeTransition::NoChange
        );
        // Published window freezes before signaling suspend.
        assert_eq!(
            desktop_freeze_transition(false, true, true, true),
            DesktopFreezeTransition::Freeze
        );
        assert_eq!(
            desktop_freeze_transition(false, true, true, false),
            DesktopFreezeTransition::Freeze
        );
        // X11 window waits for first fresh visual commit on restore so post-hide
        // blank frames (such as Steam/CEF) never flash.
        assert_eq!(
            desktop_freeze_transition(true, false, false, true),
            DesktopFreezeTransition::ThawOnNextVisual
        );
        // Wayland window publishes held frames immediately (releasing buffers
        // for clients like Chromium) or waits in thaw if none were committed.
        assert_eq!(
            desktop_freeze_transition(true, false, false, false),
            DesktopFreezeTransition::PublishHeldOrThaw
        );
        // Unfrozen active window stays untouched.
        assert_eq!(
            desktop_freeze_transition(false, false, true, true),
            DesktopFreezeTransition::NoChange
        );
    }
}
