//! Interactive managed-window move/resize grabs owned by the native frontend.

use smithay::backend::input::ButtonState;
use smithay::desktop::Window;
use smithay::input::Seat;
#[cfg(feature = "xwayland")]
use smithay::input::pointer::PointerHandle;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle,
    RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Serial, Size};
#[cfg(feature = "xwayland")]
use smithay::xwayland::xwm::ResizeEdge as X11ResizeEdge;

use super::RuntimeState;
use super::wayland_frontend::LayoutDropTarget;
use super::window_layout::LayoutResizeEdges;
use super::wire::{WindowGeometry, WindowPlacementChange, WindowPlacementPhase};

type PointerFocus = <RuntimeState as smithay::input::SeatHandler>::PointerFocus;

pub(super) use super::window_layout::{MAX_WINDOW_DIMENSION, constrain_dimension};

fn requested_resize_dimension(initial: i32, delta: f64, grows_with_pointer: bool) -> i32 {
    if !delta.is_finite() {
        return initial;
    }
    let delta = if grows_with_pointer { delta } else { -delta };
    round_to_i32_saturating(f64::from(initial) + delta, initial)
}

fn round_to_i32_saturating(value: f64, fallback: i32) -> i32 {
    if value.is_nan() {
        fallback
    } else if value <= f64::from(i32::MIN) {
        i32::MIN
    } else if value >= f64::from(i32::MAX) {
        i32::MAX
    } else {
        value.round() as i32
    }
}

fn translated_move_location(
    initial: Point<i32, Logical>,
    pointer_start: Point<f64, Logical>,
    pointer_current: Point<f64, Logical>,
) -> Option<Point<i32, Logical>> {
    if !pointer_start.x.is_finite()
        || !pointer_start.y.is_finite()
        || !pointer_current.x.is_finite()
        || !pointer_current.y.is_finite()
    {
        return None;
    }
    let delta = pointer_current - pointer_start;
    Some(Point::from((
        round_to_i32_saturating(f64::from(initial.x) + delta.x, initial.x),
        round_to_i32_saturating(f64::from(initial.y) + delta.y, initial.y),
    )))
}

fn anchored_resize_origin(origin: i32, initial_extent: i32, resized_extent: i32) -> i32 {
    let anchored = i64::from(origin) + i64::from(initial_extent) - i64::from(resized_extent);
    anchored.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

macro_rules! forward_pointer_events {
    () => {
        fn relative_motion(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            focus: Option<(PointerFocus, Point<f64, Logical>)>,
            event: &RelativeMotionEvent,
        ) {
            handle.relative_motion(data, focus, event);
        }

        fn axis(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            details: AxisFrame,
        ) {
            handle.axis(data, details);
        }

        fn frame(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
        ) {
            handle.frame(data);
        }

        fn gesture_swipe_begin(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GestureSwipeBeginEvent,
        ) {
            handle.gesture_swipe_begin(data, event);
        }

        fn gesture_swipe_update(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GestureSwipeUpdateEvent,
        ) {
            handle.gesture_swipe_update(data, event);
        }

        fn gesture_swipe_end(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GestureSwipeEndEvent,
        ) {
            handle.gesture_swipe_end(data, event);
        }

        fn gesture_pinch_begin(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GesturePinchBeginEvent,
        ) {
            handle.gesture_pinch_begin(data, event);
        }

        fn gesture_pinch_update(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GesturePinchUpdateEvent,
        ) {
            handle.gesture_pinch_update(data, event);
        }

        fn gesture_pinch_end(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GesturePinchEndEvent,
        ) {
            handle.gesture_pinch_end(data, event);
        }

        fn gesture_hold_begin(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GestureHoldBeginEvent,
        ) {
            handle.gesture_hold_begin(data, event);
        }

        fn gesture_hold_end(
            &mut self,
            data: &mut RuntimeState,
            handle: &mut PointerInnerHandle<'_, RuntimeState>,
            event: &GestureHoldEndEvent,
        ) {
            handle.gesture_hold_end(data, event);
        }
    };
}

pub(super) fn checked_pointer_grab(
    seat: &Seat<RuntimeState>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<GrabStartData<RuntimeState>> {
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    focus
        .id()
        .same_client_as(&surface.id())
        .then_some(start_data)
}

/// Whether `pointer` already drives an interactive move or resize of `window`.
///
/// Chromium-based X11 clients such as Steam can send `_NET_WM_MOVERESIZE`
/// twice for one press. Replacing the active grab would end its placement
/// transaction, which leaves Flutter painting the window at its pre-drag
/// position until release, and would restart the delta from the original
/// press with an already-moved origin.
#[cfg(feature = "xwayland")]
pub(super) fn pointer_grab_drives_window(
    pointer: &PointerHandle<RuntimeState>,
    window: &Window,
) -> bool {
    pointer
        .with_grab(|_, grab| {
            grab.downcast_ref::<MoveSurfaceGrab>()
                .is_some_and(|grab| &grab.window == window)
                || grab
                    .downcast_ref::<ResizeSurfaceGrab>()
                    .is_some_and(|grab| &grab.window == window)
        })
        .unwrap_or(false)
}

fn window_is_mapped(data: &RuntimeState, window: &Window) -> bool {
    let Some(frontend) = data.wayland.as_ref() else {
        return false;
    };
    let Some(surface) = frontend.window_root_surface(window) else {
        return false;
    };
    surface.is_alive()
        && frontend
            .space
            .elements()
            .any(|candidate| candidate == window)
}

fn window_accepts_grab_updates(data: &RuntimeState, window: &Window) -> bool {
    window_is_mapped(data, window)
        && data
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_accepts_grab_updates(window))
}

/// Distance in logical pixels a pointer must travel before dragging a snapped
/// or maximized window releases its snapped or maximized geometry.
const DEFERRED_RESTORE_DRAG_THRESHOLD: f64 = 4.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DeferredMoveRestore {
    pub(super) normal_size: Size<i32, Logical>,
    pub(super) was_maximized: bool,
}

/// Computes the content rectangle for a snapped or maximized window once a drag
/// pulls it back to its free size.
///
/// The outer frame is centered on the pointer, wherever the snapped window was
/// held.
pub(super) fn centered_restored_content_geometry(
    current_content: Rectangle<i32, Logical>,
    current_margins: super::wayland_frontend::ShellFrame,
    normal_margins: super::wayland_frontend::ShellFrame,
    restored_content_size: Size<i32, Logical>,
    pointer_current: Point<f64, Logical>,
) -> Rectangle<i32, Logical> {
    let current_frame =
        super::wayland_frontend::shell_frame_geometry(current_content, current_margins);
    let restored_frame_size: Size<i32, Logical> = Size::from((
        restored_content_size
            .w
            .saturating_add(normal_margins.width())
            .max(1),
        restored_content_size
            .h
            .saturating_add(normal_margins.height())
            .max(1),
    ));
    let frame_x = if pointer_current.x.is_finite() {
        round_to_i32_saturating(
            pointer_current.x - 0.5 * f64::from(restored_frame_size.w),
            current_frame.loc.x,
        )
    } else {
        current_frame.loc.x
    };
    let frame_y = if pointer_current.y.is_finite() {
        round_to_i32_saturating(
            pointer_current.y - 0.5 * f64::from(restored_frame_size.h),
            current_frame.loc.y,
        )
    } else {
        current_frame.loc.y
    };
    let content_loc = Point::from((
        frame_x.saturating_add(normal_margins.left),
        frame_y.saturating_add(normal_margins.top),
    ));
    Rectangle::new(content_loc, restored_content_size)
}

/// Where a window centered on the pointer comes to rest: moved down when its
/// frame would start above the work area, where nothing could take its title
/// bar.
pub(super) fn resting_below_top_edge(
    content: Rectangle<i32, Logical>,
    frame_top: i32,
    work_area_top: i32,
) -> Rectangle<i32, Logical> {
    let top = content.loc.y.max(work_area_top.saturating_add(frame_top));
    Rectangle::new((content.loc.x, top).into(), content.size)
}

fn pointer_exceeded_drag_threshold(
    start: Point<f64, Logical>,
    current: Point<f64, Logical>,
) -> bool {
    if !start.x.is_finite()
        || !start.y.is_finite()
        || !current.x.is_finite()
        || !current.y.is_finite()
    {
        return false;
    }
    let dx = current.x - start.x;
    let dy = current.y - start.y;
    dx * dx + dy * dy >= DEFERRED_RESTORE_DRAG_THRESHOLD * DEFERRED_RESTORE_DRAG_THRESHOLD
}

pub(super) struct MoveSurfaceGrab {
    start_data: GrabStartData<RuntimeState>,
    window: Window,
    initial_location: Point<i32, Logical>,
    last_pointer_location: Point<f64, Logical>,
    forward_buttons: bool,
    pending_restore: Option<DeferredMoveRestore>,
    /// The window left its snapped or maximized place in this drag, and has
    /// been centered on the pointer since.
    centered: bool,
}

impl MoveSurfaceGrab {
    pub(super) fn new(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        initial_location: Point<i32, Logical>,
        pending_restore: Option<DeferredMoveRestore>,
    ) -> Self {
        let last_pointer_location = start_data.location;
        Self {
            start_data,
            window,
            initial_location,
            last_pointer_location,
            forward_buttons: true,
            pending_restore,
            centered: false,
        }
    }

    /// Build a compositor-owned grab. Pointer button transitions still pass
    /// through Smithay so its physical pressed-button bookkeeping remains
    /// correct, but are not leaked to the client below the SUPER binding.
    pub(super) fn new_compositor(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        initial_location: Point<i32, Logical>,
        pending_restore: Option<DeferredMoveRestore>,
    ) -> Self {
        let last_pointer_location = start_data.location;
        Self {
            start_data,
            window,
            initial_location,
            last_pointer_location,
            forward_buttons: false,
            pending_restore,
            centered: false,
        }
    }
}

impl PointerGrab<RuntimeState> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if let Some(restore) = self.pending_restore {
            let valid = window_is_mapped(data, &self.window)
                && data.wayland.as_ref().is_some_and(|frontend| {
                    super::wayland_frontend::window_accepts_deferred_move_grab(
                        frontend,
                        &self.window,
                    )
                });
            if !valid {
                handle.unset_grab(self, data, event.serial, event.time, true);
                return;
            }
            if !pointer_exceeded_drag_threshold(self.start_data.location, event.location) {
                return;
            }
            self.pending_restore = None;
            self.centered = true;
            let restored = super::wayland_frontend::release_window_for_move_drag(
                data,
                &self.window,
                restore,
                event.location,
            );
            self.initial_location = restored.loc;
            self.start_data.location = event.location;
            self.last_pointer_location = event.location;
            data.frontend_mut().queue_drag_position(event.location);
            super::wayland_frontend::queue_window_placement(
                data,
                &self.window,
                restored,
                WindowPlacementPhase::Begin,
                WindowPlacementChange::Move,
            );
            data.scene_sync.mark_dirty();
            return;
        }
        if !window_accepts_grab_updates(data, &self.window) {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        self.last_pointer_location = event.location;
        let Some(location) = translated_move_location(
            self.initial_location,
            self.start_data.location,
            event.location,
        ) else {
            return;
        };
        let geometry = {
            let frontend = data.frontend();
            let current = frontend.window_geometry_target(&self.window);
            Rectangle::new(location, current.size)
        };
        {
            let frontend = data.frontend_mut();
            frontend.set_window_geometry_target(&self.window, geometry);
            frontend.queue_drag_position(event.location);
        }
        {
            super::wayland_frontend::queue_window_placement(
                data,
                &self.window,
                geometry,
                WindowPlacementPhase::Update,
                WindowPlacementChange::Move,
            );
        }
        // The placement event is the authoritative high-rate Flutter update.
        // Rebuilding the complete surface snapshot for every pointer sample is
        // redundant; the final grab state is synchronized from unset().
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        if self.forward_buttons {
            handle.button(data, event);
        }
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        if !self.forward_buttons {
            data.frontend_mut()
                .set_compositor_pointer_grab_active(false);
        }
        if self.pending_restore.is_some() {
            // The pointer released before moving past the drag threshold, so
            // the window kept its snapped or maximized presentation and never
            // began a placement transaction.
            return;
        }
        if window_accepts_grab_updates(data, &self.window) {
            let current = data.frontend().window_geometry_target(&self.window);
            let initial = Rectangle::new(self.initial_location, current.size);
            let geometry = if super::wayland_frontend::finish_desk_window_drag(
                data,
                &self.window,
                initial,
                self.last_pointer_location,
            ) {
                initial
            } else if self.centered {
                super::wayland_frontend::rest_window_below_top_edge(
                    data,
                    &self.window,
                    current,
                    self.last_pointer_location,
                )
            } else {
                current
            };
            super::wayland_frontend::queue_window_placement(
                data,
                &self.window,
                geometry,
                WindowPlacementPhase::End,
                WindowPlacementChange::Move,
            );
        }
        data.scene_sync.mark_dirty();
    }
}

/// The user dragging a desktop pet (`denial-pet-v1`), from a press on it.
/// Denial moves the layer itself while the shell names what would hold it;
/// the pet gets no pointer events until it is let go, and then hears only
/// where.
pub(super) struct PetMoveGrab {
    start_data: GrabStartData<RuntimeState>,
    surface: WlSurface,
    /// Where the pet is held, from its top left.
    hold: Point<f64, Logical>,
}

impl PetMoveGrab {
    pub(super) fn new(
        start_data: GrabStartData<RuntimeState>,
        surface: WlSurface,
        hold: Point<f64, Logical>,
    ) -> Self {
        Self {
            start_data,
            surface,
            hold,
        }
    }
}

impl PointerGrab<RuntimeState> for PetMoveGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if !event.location.x.is_finite() || !event.location.y.is_finite() {
            return;
        }
        let dragged = data
            .wayland
            .as_mut()
            .and_then(|frontend| frontend.drag_pet(&self.surface, event.location - self.hold));
        match dragged {
            Some(id) => data.scene_sync.mark_window_dirty(id),
            // No longer a pet, or no longer mapped.
            None => handle.unset_grab(self, data, event.serial, event.time, true),
        }
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        if let Some(frontend) = data.wayland.as_mut() {
            frontend.drop_pet(&self.surface);
        }
        data.scene_sync.mark_dirty();
    }
}

/// Compositor-owned SUPER+drag for managed layouts.
///
/// The layout leaf remains authoritative while Flutter paints the dragged
/// window at a translated presentation rectangle. Drop previews keep the
/// authoritative layout untouched while speculatively configuring affected
/// clients to the exact sizes planned by a cloned layout.
pub(super) struct TileMoveGrab {
    start_data: GrabStartData<RuntimeState>,
    window: Window,
    initial_geometry: Rectangle<i32, Logical>,
    last_geometry: Rectangle<i32, Logical>,
    last_pointer_location: Point<f64, Logical>,
    preview_target: Option<LayoutDropTarget>,
    preview: LayoutPreviewSet,
}

impl TileMoveGrab {
    pub(super) fn new(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        initial_geometry: Rectangle<i32, Logical>,
    ) -> Self {
        let last_pointer_location = start_data.location;
        Self {
            start_data,
            window,
            initial_geometry,
            last_geometry: initial_geometry,
            last_pointer_location,
            preview_target: None,
            preview: LayoutPreviewSet::default(),
        }
    }

    pub(super) fn update(
        &mut self,
        data: &mut RuntimeState,
        position: Point<f64, Logical>,
    ) -> bool {
        let managed = data
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_is_layout_managed(&self.window));
        if !managed || !window_is_mapped(data, &self.window) {
            return false;
        }
        let Some(location) = translated_move_location(
            self.initial_geometry.loc,
            self.start_data.location,
            position,
        ) else {
            return true;
        };
        self.last_pointer_location = position;
        self.last_geometry.loc = location;
        let drop_location = Point::from((
            round_to_i32_saturating(position.x, self.initial_geometry.loc.x),
            round_to_i32_saturating(position.y, self.initial_geometry.loc.y),
        ));
        let target = data.frontend().layout_drop_target_at(
            &self.window,
            drop_location,
            self.preview_target.as_ref(),
        );
        self.update_preview(data, target);
        super::wayland_frontend::queue_transient_window_placement(
            data,
            &self.window,
            self.last_geometry,
            WindowPlacementPhase::Update,
            WindowPlacementChange::Move,
        );
        true
    }

    pub(super) fn finish(&mut self, data: &mut RuntimeState) {
        data.frontend_mut()
            .set_compositor_pointer_grab_active(false);
        if !window_is_mapped(data, &self.window) {
            self.clear_preview(data);
            return;
        }
        // Publish one exact release sample even when the button-up races the
        // frame sampler. Dart folds it into the retained translation before
        // consuming the authoritative layout destination below.
        super::wayland_frontend::queue_transient_window_placement(
            data,
            &self.window,
            self.last_geometry,
            WindowPlacementPhase::Update,
            WindowPlacementChange::Move,
        );
        if super::wayland_frontend::finish_desk_window_drag(
            data,
            &self.window,
            self.initial_geometry,
            self.last_pointer_location,
        ) {
            self.clear_preview(data);
            super::wayland_frontend::queue_transient_window_placement(
                data,
                &self.window,
                self.initial_geometry,
                WindowPlacementPhase::End,
                WindowPlacementChange::Move,
            );
            return;
        }
        let final_geometry = {
            let frontend = data.frontend_mut();
            if frontend.window_is_layout_managed(&self.window) {
                let location = Point::from((
                    round_to_i32_saturating(
                        self.last_pointer_location.x,
                        self.initial_geometry.loc.x,
                    ),
                    round_to_i32_saturating(
                        self.last_pointer_location.y,
                        self.initial_geometry.loc.y,
                    ),
                ));
                frontend.apply_layout_drop(&self.window, location, self.preview_target.clone());
            }
            frontend.window_geometry_target(&self.window)
        };
        self.clear_preview(data);
        super::wayland_frontend::queue_transient_window_placement(
            data,
            &self.window,
            final_geometry,
            WindowPlacementPhase::End,
            WindowPlacementChange::Move,
        );
        data.scene_sync.mark_dirty();
    }

    fn update_preview(&mut self, data: &mut RuntimeState, target: Option<LayoutDropTarget>) {
        if self.preview_target == target {
            return;
        }
        let planned = target
            .as_ref()
            .filter(|target| target.window() != &self.window)
            .map(|target| data.frontend().layout_drop_preview(&self.window, target))
            .unwrap_or_default();
        self.preview.publish(data, planned, None);
        self.preview_target = target;
    }

    fn clear_preview(&mut self, data: &mut RuntimeState) {
        self.preview_target = None;
        self.preview.clear(data);
    }
}

/// Windows speculatively configured for one planned layout drop.
///
/// SUPER+drag and overview drops publish the same transient transaction:
/// affected tiles begin or update toward their planned rectangles, and tiles
/// that are no longer affected end at their authoritative layout geometry.
#[derive(Default)]
pub(super) struct LayoutPreviewSet {
    windows: Vec<Window>,
}

impl LayoutPreviewSet {
    /// `dragged` is reported without a speculative configure. Its drag
    /// presents it; the planned rectangle only marks where it will land.
    pub(super) fn publish(
        &mut self,
        data: &mut RuntimeState,
        planned: Vec<(Window, Rectangle<i32, Logical>)>,
        dragged: Option<&Window>,
    ) {
        let previous = std::mem::take(&mut self.windows);
        for window in &previous {
            if planned.iter().any(|(candidate, _)| candidate == window)
                || !window_is_mapped(data, window)
            {
                continue;
            }
            end_layout_preview(data, window);
        }
        for (window, geometry) in planned {
            let continuing = previous.iter().any(|candidate| candidate == &window);
            if dragged != Some(&window) {
                data.frontend_mut()
                    .update_window_layout_preview(&window, geometry.size);
            }
            super::wayland_frontend::queue_transient_window_placement(
                data,
                &window,
                geometry,
                if continuing {
                    WindowPlacementPhase::Update
                } else {
                    WindowPlacementPhase::Begin
                },
                WindowPlacementChange::LayoutPreview,
            );
            self.windows.push(window);
        }
    }

    pub(super) fn clear(&mut self, data: &mut RuntimeState) {
        for window in std::mem::take(&mut self.windows) {
            if window_is_mapped(data, &window) {
                end_layout_preview(data, &window);
            }
        }
    }
}

fn end_layout_preview(data: &mut RuntimeState, window: &Window) {
    let geometry = data.frontend().window_geometry_target(window);
    data.frontend_mut().finish_window_layout_preview(window);
    super::wayland_frontend::queue_transient_window_placement(
        data,
        window,
        geometry,
        WindowPlacementPhase::End,
        WindowPlacementChange::LayoutPreview,
    );
}

impl PointerGrab<RuntimeState> for TileMoveGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if !self.update(data, event.location) {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        self.finish(data);
    }
}

/// Compositor-owned SUPER+RMB resize for a managed layout leaf.
///
/// The grab publishes every geometry changed by the layout, not only the
/// window under the pointer. This keeps sibling tiles and client configures in
/// one interactive transaction when a shared split boundary moves.
pub(super) struct TileResizeGrab {
    start_data: GrabStartData<RuntimeState>,
    window: Window,
    edges: LayoutResizeEdges,
    last_pointer_location: Point<f64, Logical>,
    affected_windows: Vec<Window>,
}

impl TileResizeGrab {
    pub(super) fn new(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        edges: LayoutResizeEdges,
    ) -> Self {
        let last_pointer_location = start_data.location;
        Self {
            start_data,
            affected_windows: vec![window.clone()],
            window,
            edges,
            last_pointer_location,
        }
    }
}

impl PointerGrab<RuntimeState> for TileResizeGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        let managed = data
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_is_layout_managed(&self.window));
        if !managed || !window_is_mapped(data, &self.window) {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        if !event.location.x.is_finite()
            || !event.location.y.is_finite()
            || !self.last_pointer_location.x.is_finite()
            || !self.last_pointer_location.y.is_finite()
        {
            return;
        }
        let delta = event.location - self.last_pointer_location;
        self.last_pointer_location = event.location;
        let changed =
            data.frontend_mut()
                .resize_layout_window(&self.window, self.edges, delta.x, delta.y);
        for (window, geometry) in changed {
            if !self
                .affected_windows
                .iter()
                .any(|candidate| candidate == &window)
            {
                self.affected_windows.push(window.clone());
            }
            super::wayland_frontend::queue_transient_window_placement(
                data,
                &window,
                geometry,
                WindowPlacementPhase::Update,
                WindowPlacementChange::Resize,
            );
        }
        data.scene_sync.mark_dirty();
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        data.frontend_mut()
            .set_compositor_pointer_grab_active(false);
        for window in self.affected_windows.clone() {
            if !window_is_mapped(data, &window) {
                continue;
            }
            let geometry = data.frontend().window_geometry_target(&window);
            super::wayland_frontend::queue_transient_window_placement(
                data,
                &window,
                geometry,
                WindowPlacementPhase::End,
                WindowPlacementChange::Resize,
            );
        }
        data.scene_sync.mark_dirty();
    }
}

#[derive(Clone, Copy)]
pub(super) struct ResizeEdges {
    top: bool,
    bottom: bool,
    left: bool,
    right: bool,
}

impl ResizeEdges {
    pub(super) fn from_xdg(edge: xdg_toplevel::ResizeEdge) -> Option<Self> {
        use xdg_toplevel::ResizeEdge as Edge;
        let edges = match edge {
            Edge::Top => Self::new(true, false, false, false),
            Edge::Bottom => Self::new(false, true, false, false),
            Edge::Left => Self::new(false, false, true, false),
            Edge::Right => Self::new(false, false, false, true),
            Edge::TopLeft => Self::new(true, false, true, false),
            Edge::BottomLeft => Self::new(false, true, true, false),
            Edge::TopRight => Self::new(true, false, false, true),
            Edge::BottomRight => Self::new(false, true, false, true),
            _ => return None,
        };
        Some(edges)
    }

    #[cfg(feature = "xwayland")]
    pub(super) const fn from_x11(edge: X11ResizeEdge) -> Self {
        match edge {
            X11ResizeEdge::Top => Self::new(true, false, false, false),
            X11ResizeEdge::Bottom => Self::new(false, true, false, false),
            X11ResizeEdge::Left => Self::new(false, false, true, false),
            X11ResizeEdge::Right => Self::new(false, false, false, true),
            X11ResizeEdge::TopLeft => Self::new(true, false, true, false),
            X11ResizeEdge::BottomLeft => Self::new(false, true, true, false),
            X11ResizeEdge::TopRight => Self::new(true, false, false, true),
            X11ResizeEdge::BottomRight => Self::new(false, true, false, true),
        }
    }

    const fn new(top: bool, bottom: bool, left: bool, right: bool) -> Self {
        Self {
            top,
            bottom,
            left,
            right,
        }
    }
}

/// Compositor-owned SUPER+pointer grab for a window whose content and native
/// identity are local to the embedded Flutter shell. It publishes the same
/// placement phases as XDG/X11 grabs, without inventing a Wayland surface.
pub(super) struct LocalFlutterWindowGrab {
    start_data: GrabStartData<RuntimeState>,
    window_id: u64,
    initial_geometry: WindowGeometry,
    last_geometry: WindowGeometry,
    change: WindowPlacementChange,
    resize_edges: Option<ResizeEdges>,
}

impl LocalFlutterWindowGrab {
    pub(super) fn new_move(
        start_data: GrabStartData<RuntimeState>,
        window_id: u64,
        geometry: WindowGeometry,
    ) -> Self {
        Self {
            start_data,
            window_id,
            initial_geometry: geometry,
            last_geometry: geometry,
            change: WindowPlacementChange::Move,
            resize_edges: None,
        }
    }

    pub(super) fn new_resize(
        start_data: GrabStartData<RuntimeState>,
        window_id: u64,
        geometry: WindowGeometry,
        resize_edges: ResizeEdges,
    ) -> Self {
        Self {
            start_data,
            window_id,
            initial_geometry: geometry,
            last_geometry: geometry,
            change: WindowPlacementChange::Resize,
            resize_edges: Some(resize_edges),
        }
    }

    fn update_geometry(&mut self, location: Point<f64, Logical>) {
        if !location.x.is_finite()
            || !location.y.is_finite()
            || !self.start_data.location.x.is_finite()
            || !self.start_data.location.y.is_finite()
        {
            return;
        }
        let delta = location - self.start_data.location;
        let Some(edges) = self.resize_edges else {
            self.last_geometry.x = (self.initial_geometry.x + delta.x).round();
            self.last_geometry.y = (self.initial_geometry.y + delta.y).round();
            return;
        };

        let requested_width = if edges.left {
            self.initial_geometry.width - delta.x
        } else if edges.right {
            self.initial_geometry.width + delta.x
        } else {
            self.initial_geometry.width
        };
        let requested_height = if edges.top {
            self.initial_geometry.height - delta.y
        } else if edges.bottom {
            self.initial_geometry.height + delta.y
        } else {
            self.initial_geometry.height
        };
        let width = constrain_local_dimension(requested_width, self.initial_geometry.width);
        let height = constrain_local_dimension(requested_height, self.initial_geometry.height);
        self.last_geometry = WindowGeometry {
            x: if edges.left {
                self.initial_geometry.x + self.initial_geometry.width - width
            } else {
                self.initial_geometry.x
            },
            y: if edges.top {
                self.initial_geometry.y + self.initial_geometry.height - height
            } else {
                self.initial_geometry.y
            },
            width,
            height,
        };
    }
}

fn constrain_local_dimension(requested: f64, fallback: f64) -> f64 {
    if requested.is_finite() {
        requested
            .round()
            .clamp(64.0, f64::from(MAX_WINDOW_DIMENSION))
    } else {
        fallback
    }
}

impl PointerGrab<RuntimeState> for LocalFlutterWindowGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if !data
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.is_local_flutter_window(self.window_id))
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        self.update_geometry(event.location);
        {
            let frontend = data.frontend_mut();
            frontend.set_local_flutter_window_global_geometry(self.window_id, self.last_geometry);
            if self.resize_edges.is_none() {
                frontend.queue_drag_position(event.location);
            }
        }
        super::wayland_frontend::queue_local_flutter_window_placement(
            data,
            self.window_id,
            WindowPlacementPhase::Update,
            self.change,
        );
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        if data
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.is_local_flutter_window(self.window_id))
        {
            super::wayland_frontend::queue_local_flutter_window_placement(
                data,
                self.window_id,
                WindowPlacementPhase::End,
                self.change,
            );
        }
        data.scene_sync.mark_dirty();
    }
}

pub(super) struct ResizeSurfaceGrab {
    start_data: GrabStartData<RuntimeState>,
    window: Window,
    edges: ResizeEdges,
    initial_location: Point<i32, Logical>,
    initial_size: Size<i32, Logical>,
    last_location: Point<i32, Logical>,
    last_size: Size<i32, Logical>,
    finished: bool,
    forward_buttons: bool,
}

impl ResizeSurfaceGrab {
    pub(super) fn new(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        edges: ResizeEdges,
        initial_location: Point<i32, Logical>,
        initial_size: Size<i32, Logical>,
    ) -> Self {
        let initial_size = Size::from((
            initial_size.w.clamp(1, MAX_WINDOW_DIMENSION),
            initial_size.h.clamp(1, MAX_WINDOW_DIMENSION),
        ));
        Self {
            start_data,
            window,
            edges,
            initial_location,
            initial_size,
            last_location: initial_location,
            last_size: initial_size,
            finished: false,
            forward_buttons: true,
        }
    }

    /// Equivalent to [`Self::new`], but consumes the initiating pointer button
    /// as a compositor binding instead of forwarding it to the client.
    pub(super) fn new_compositor(
        start_data: GrabStartData<RuntimeState>,
        window: Window,
        edges: ResizeEdges,
        initial_location: Point<i32, Logical>,
        initial_size: Size<i32, Logical>,
    ) -> Self {
        let mut grab = Self::new(start_data, window, edges, initial_location, initial_size);
        grab.forward_buttons = false;
        grab
    }

    fn finish(&mut self, data: &mut RuntimeState) {
        if self.finished {
            return;
        }
        self.finished = true;
        if !self.forward_buttons {
            data.frontend_mut()
                .set_compositor_pointer_grab_active(false);
        }
        let constrained = data
            .wayland
            .as_ref()
            .is_none_or(|frontend| !frontend.window_accepts_grab_updates(&self.window));
        if let Some(frontend) = data.wayland.as_ref() {
            frontend.prepare_window_interactive_resize(&self.window, self.last_size, true);
        }
        if constrained || !window_is_mapped(data, &self.window) {
            data.scene_sync.mark_dirty();
            return;
        }
        let target = Rectangle::new(self.last_location, self.last_size);
        data.frontend_mut()
            .set_window_geometry_target(&self.window, target);
        super::wayland_frontend::queue_window_placement(
            data,
            &self.window,
            target,
            WindowPlacementPhase::End,
            WindowPlacementChange::Resize,
        );
        data.scene_sync.mark_dirty();
    }
}

impl PointerGrab<RuntimeState> for ResizeSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        _focus: Option<(PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if !window_accepts_grab_updates(data, &self.window)
            || data.wayland.as_ref().is_none_or(|frontend| {
                !frontend.window_accepts_interactive_resize_updates(&self.window)
            })
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        let delta = event.location - self.start_data.location;
        let mut requested_width = self.initial_size.w;
        let mut requested_height = self.initial_size.h;
        if self.edges.left {
            requested_width = requested_resize_dimension(self.initial_size.w, delta.x, false);
        } else if self.edges.right {
            requested_width = requested_resize_dimension(self.initial_size.w, delta.x, true);
        }
        if self.edges.top {
            requested_height = requested_resize_dimension(self.initial_size.h, delta.y, false);
        } else if self.edges.bottom {
            requested_height = requested_resize_dimension(self.initial_size.h, delta.y, true);
        }

        let (minimum, maximum) = data
            .wayland
            .as_ref()
            .map(|frontend| frontend.window_size_constraints(&self.window))
            .unwrap_or_else(|| (Size::from((1, 1)), Size::from((0, 0))));
        self.last_size = Size::from((
            constrain_dimension(requested_width, minimum.w, maximum.w),
            constrain_dimension(requested_height, minimum.h, maximum.h),
        ));
        self.last_location = Point::from((
            if self.edges.left {
                anchored_resize_origin(
                    self.initial_location.x,
                    self.initial_size.w,
                    self.last_size.w,
                )
            } else {
                self.initial_location.x
            },
            if self.edges.top {
                anchored_resize_origin(
                    self.initial_location.y,
                    self.initial_size.h,
                    self.last_size.h,
                )
            } else {
                self.initial_location.y
            },
        ));

        data.frontend()
            .prepare_window_interactive_resize(&self.window, self.last_size, false);
        let target = Rectangle::new(self.last_location, self.last_size);
        data.frontend_mut()
            .set_window_geometry_target(&self.window, target);
        super::wayland_frontend::queue_window_placement(
            data,
            &self.window,
            target,
            WindowPlacementPhase::Update,
            WindowPlacementChange::Resize,
        );
        // Client commits publish new texture/size metadata.  Until then the
        // placement event lets Flutter scale the last buffer without a second
        // full-scene walk for this pointer sample.
    }

    fn button(
        &mut self,
        data: &mut RuntimeState,
        handle: &mut PointerInnerHandle<'_, RuntimeState>,
        event: &ButtonEvent,
    ) {
        if self.forward_buttons {
            handle.button(data, event);
        }
        if event.state == ButtonState::Released
            && !handle.current_pressed().contains(&self.start_data.button)
        {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    forward_pointer_events!();

    fn start_data(&self) -> &GrabStartData<RuntimeState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RuntimeState) {
        self.finish(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translated_move_location_preserves_pointer_offset_and_rejects_non_finite_input() {
        let initial = Point::<i32, Logical>::from((100, 200));
        let start = Point::<f64, Logical>::from((320.25, 180.75));
        assert_eq!(
            translated_move_location(initial, start, Point::from((400.75, 151.25))),
            Some(Point::from((181, 171)))
        );
        assert_eq!(
            translated_move_location(initial, start, Point::from((f64::NAN, 151.25))),
            None
        );
    }

    #[test]
    fn a_restored_window_is_centered_on_the_pointer() {
        let title_bar = super::super::wayland_frontend::ShellFrame {
            left: 0,
            top: 40,
            right: 0,
            bottom: 0,
        };
        let maximized = Rectangle::new((0, 72).into(), (1920, 1008).into());
        let restored = centered_restored_content_geometry(
            maximized,
            title_bar,
            title_bar,
            Size::from((800, 600)),
            Point::from((1440.0, 557.0)),
        );
        // The frame, title bar included, spans 1040..1840 by 237..877.
        assert_eq!(
            restored,
            Rectangle::new((1040, 277).into(), (800, 600).into())
        );

        let none = super::super::wayland_frontend::ShellFrame::NONE;
        let right_half = Rectangle::new((960, 32).into(), (960, 1048).into());
        let restored = centered_restored_content_geometry(
            right_half,
            none,
            none,
            Size::from((800, 600)),
            Point::from((1195.0, 50.0)),
        );
        assert_eq!(
            restored,
            Rectangle::new((795, -250).into(), (800, 600).into())
        );
    }

    #[test]
    fn a_centered_window_rests_with_its_title_bar_in_the_work_area() {
        let above = Rectangle::new((795, -250).into(), (800, 600).into());
        assert_eq!(
            resting_below_top_edge(above, 40, 32),
            Rectangle::new((795, 72).into(), (800, 600).into())
        );
        let below = Rectangle::new((795, 73).into(), (800, 600).into());
        assert_eq!(resting_below_top_edge(below, 40, 32), below);
    }

    #[test]
    fn pointer_exceeded_drag_threshold_gates_clicks_from_drags() {
        let start = Point::<f64, Logical>::from((500.0, 20.0));
        assert!(!pointer_exceeded_drag_threshold(start, start));
        assert!(!pointer_exceeded_drag_threshold(
            start,
            Point::from((502.0, 22.0))
        ));
        assert!(pointer_exceeded_drag_threshold(
            start,
            Point::from((504.0, 20.0))
        ));
        assert!(!pointer_exceeded_drag_threshold(
            start,
            Point::from((f64::NAN, 30.0))
        ));
    }
}
