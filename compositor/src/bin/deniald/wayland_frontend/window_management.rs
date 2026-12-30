use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle, Size};
use smithay::utils::{Point, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;
use tracing::{debug, warn};

use super::super::PendingWindowEvent;
use super::super::RuntimeState;
use super::super::window_grab::{
    DeferredMoveRestore, LayoutPreviewSet, centered_restored_content_geometry, constrain_dimension,
    resting_below_top_edge,
};
use super::super::window_layout::{LayoutDirection, LayoutSpace};
use super::super::window_placement_store::RestoredWindowPlacement;
use super::super::wire::{
    WindowAction, WindowCommand, WindowGeometry, WindowPlacementChange, WindowPlacementPhase,
};
use super::LayoutDropTarget;
use super::WindowGeometryAuthority;
use super::clamp_window_geometry;
use super::focus::clear_keyboard_focus;
use super::focus::request_keyboard_focus;
use super::managed_window::{
    ClientStateRequestKind, ClientWindowState, ManagedWindow, ManagedWindowFacts,
};
use super::window_presentation::{
    ShellFixedMaximizeTransition, ShellFullscreenExit, ShellWindowPresentation,
};
use super::{WaylandFrontend, WindowId};

pub(super) fn bound_geometry_size(
    mut geometry: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    geometry.size = Size::from((
        constrain_dimension(geometry.size.w, 1, 0),
        constrain_dimension(geometry.size.h, 1, 0),
    ));
    geometry
}

pub(super) fn configured_window_size(
    requested: Size<i32, Logical>,
    minimum: Size<i32, Logical>,
    maximum: Size<i32, Logical>,
    compositor_owned: bool,
) -> Size<i32, Logical> {
    if compositor_owned {
        requested
    } else {
        Size::from((
            constrain_dimension(requested.w, minimum.w, maximum.w),
            constrain_dimension(requested.h, minimum.h, maximum.h),
        ))
    }
}

/// What the shell draws around the content of a window it decorates, in
/// logical pixels.
///
/// A window is three rectangles: the frame the user sees, the content the
/// client draws, and what lies between. This is the between, and the only
/// place it is defined: every content rectangle is its frame less this.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in super::super) struct ShellFrame {
    pub(in super::super) left: i32,
    pub(in super::super) top: i32,
    pub(in super::super) right: i32,
    pub(in super::super) bottom: i32,
}

impl ShellFrame {
    pub(in super::super) const NONE: Self = Self::uniform(0);

    pub(super) const fn uniform(width: i32) -> Self {
        Self {
            left: width,
            top: width,
            right: width,
            bottom: width,
        }
    }

    pub(in super::super) const fn width(self) -> i32 {
        self.left.saturating_add(self.right)
    }

    pub(in super::super) const fn height(self) -> i32 {
        self.top.saturating_add(self.bottom)
    }

    /// The frame of a window whose client draws its own title bar: the top
    /// edge as wide as the side ones. What a frame's top edge has beyond its
    /// side is its title bar.
    pub(super) const fn without_title_bar(self) -> Self {
        Self {
            top: self.left,
            ..self
        }
    }
}

/// The frames the shell declared with `ConfigureWindowFrame`. Until it does,
/// they are those of Denial's own desktop: none, as it paints its border
/// outside a window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ShellFrames {
    pub(super) normal: ShellFrame,
    pub(super) maximized: Option<ShellFrame>,
}

impl Default for ShellFrames {
    fn default() -> Self {
        Self {
            normal: ShellFrame::NONE,
            maximized: None,
        }
    }
}

impl ShellFrames {
    /// These frames without their title bars, for a window whose client
    /// draws its own.
    pub(super) fn without_title_bar(self) -> Self {
        Self {
            normal: self.normal.without_title_bar(),
            maximized: self.maximized.map(ShellFrame::without_title_bar),
        }
    }

    /// These frames for a window described by `facts`: without their title
    /// bars when its client draws its own.
    pub(super) fn for_facts(self, facts: &ManagedWindowFacts) -> Self {
        if facts.client_title_bar {
            self.without_title_bar()
        } else {
            self
        }
    }

    /// The frame around a window described by `facts`, maximized or not.
    pub(super) fn frame_from_facts(
        self,
        facts: &ManagedWindowFacts,
        maximized: bool,
        managed_layout: bool,
    ) -> ShellFrame {
        if !facts.server_side_decorated {
            return ShellFrame::NONE;
        }
        let frames = self.for_facts(facts);
        if maximized {
            frames.maximized_window(true, managed_layout)
        } else {
            frames.window(true)
        }
    }

    /// The frame of a window that is neither maximized nor fullscreen.
    pub(super) const fn window(self, shell_draws_frame: bool) -> ShellFrame {
        if shell_draws_frame {
            self.normal
        } else {
            ShellFrame::NONE
        }
    }

    /// The frame of a maximized window.
    pub(super) const fn maximized_window(
        self,
        shell_draws_frame: bool,
        managed_layout: bool,
    ) -> ShellFrame {
        if !shell_draws_frame {
            return ShellFrame::NONE;
        }
        match self.maximized {
            Some(frame) => frame,
            None if managed_layout => self.normal,
            None => ShellFrame::NONE,
        }
    }
}

/// The content of a window whose outer rectangle is `frame`. A frame too
/// small to hold its own edges is all content.
pub(super) fn shell_content_geometry(
    mut frame: Rectangle<i32, Logical>,
    margins: ShellFrame,
) -> Rectangle<i32, Logical> {
    if frame.size.w > margins.width() && frame.size.h > margins.height() {
        frame.loc.x = frame.loc.x.saturating_add(margins.left);
        frame.loc.y = frame.loc.y.saturating_add(margins.top);
        frame.size.w -= margins.width();
        frame.size.h -= margins.height();
    }
    frame
}

/// The outer rectangle of a window whose content is `content`.
pub(in super::super) fn shell_frame_geometry(
    mut content: Rectangle<i32, Logical>,
    margins: ShellFrame,
) -> Rectangle<i32, Logical> {
    content.loc.x = content.loc.x.saturating_sub(margins.left);
    content.loc.y = content.loc.y.saturating_sub(margins.top);
    content.size.w = content.size.w.saturating_add(margins.width());
    content.size.h = content.size.h.saturating_add(margins.height());
    content
}

impl super::WaylandFrontend {
    /// The frames the shell draws on the output `geometry` lies on.
    pub(super) fn shell_frames_at(&self, geometry: Rectangle<i32, Logical>) -> ShellFrames {
        if self.output_shell_frames.is_empty() {
            return self.shell_frames;
        }
        self.output_for_geometry(geometry)
            .and_then(|entry| i64::try_from(entry.id.0).ok())
            .and_then(|monitor_id| self.output_shell_frames.get(&monitor_id))
            .copied()
            .unwrap_or(self.shell_frames)
    }

    /// The output-level frames the shell draws for `window`, before applying
    /// per-window decoration facts.
    fn output_shell_frames_of(&self, window: &Window) -> ShellFrames {
        if self.output_shell_frames.is_empty() {
            self.shell_frames
        } else {
            self.shell_frames_at(self.window_geometry_target(window))
        }
    }

    /// The frame around `window` while it is neither maximized nor fullscreen,
    /// reusing pre-fetched `facts`.
    pub(super) fn frame_for_facts(
        &self,
        window: &Window,
        facts: &ManagedWindowFacts,
    ) -> ShellFrame {
        self.output_shell_frames_of(window)
            .frame_from_facts(facts, false, self.window_layout_manages_geometry())
    }

    /// The frame around `window` while it is neither maximized nor
    /// fullscreen.
    pub(super) fn frame_for(&self, window: &Window) -> ShellFrame {
        let Some(facts) = ManagedWindow::new(window).map(|managed| managed.facts()) else {
            return ShellFrame::NONE;
        };
        self.frame_for_facts(window, &facts)
    }

    /// The frame around `window` while it is maximized.
    pub(super) fn maximized_frame_for(&self, window: &Window) -> ShellFrame {
        let Some(facts) = ManagedWindow::new(window).map(|managed| managed.facts()) else {
            return ShellFrame::NONE;
        };
        self.output_shell_frames_of(window).frame_from_facts(
            &facts,
            true,
            self.window_layout_manages_geometry(),
        )
    }

    /// The frame around `window` placed at `geometry`, by the output that
    /// lies on, maximized or not.
    pub(super) fn frame_at(
        &self,
        window: &Window,
        geometry: Rectangle<i32, Logical>,
        maximized: bool,
    ) -> ShellFrame {
        let Some(facts) = ManagedWindow::new(window).map(|managed| managed.facts()) else {
            return ShellFrame::NONE;
        };
        self.shell_frames_at(geometry).frame_from_facts(
            &facts,
            maximized,
            self.window_layout_manages_geometry(),
        )
    }
}

/// Drop client-protocol fullscreen/maximize state before a shell-owned
/// configure or SUPER pointer interaction.
///
/// Denial's Flutter fullscreen is deliberately independent from XDG/EWMH
/// state. Keeping those states coupled makes a game's focus-loss request undo
/// SUPER+F and causes normal shell resize commands to be rejected.
pub(super) fn clear_client_geometry_constraints(window: &Window) -> bool {
    ManagedWindow::new(window).is_some_and(|window| window.clear_geometry_constraints())
}

/// Applies shell-owned geometry through the one managed-window adapter.
///
/// Policy callers never branch on XDG versus Xwayland. The only backend
/// distinction is the terminal protocol handshake: XDG needs a configure
/// serial, while `set_window_geometry_target` emits the X11 configure.
pub(super) fn configure_shell_owned_geometry(
    state: &mut RuntimeState,
    window: &Window,
    target: Rectangle<i32, Logical>,
    authority: WindowGeometryAuthority,
) {
    clear_client_geometry_constraints(window);
    if let Some(window) = ManagedWindow::new(window) {
        window.prepare_shell_geometry(target);
    }
    state
        .frontend_mut()
        .set_window_geometry_target_with_authority(window, target, authority);
}

fn shell_maximized_geometry(
    frontend: &WaylandFrontend,
    window: &Window,
    from: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let output = frontend.output_for_geometry(from)?.output.clone();
    let output_geometry = frontend.space.output_geometry(&output)?;
    Some(shell_content_geometry(
        frontend.maximize_work_area(Some(&output), output_geometry),
        frontend.maximized_frame_for(window),
    ))
}

/// Whether a shell configure only repeats the rectangle a fullscreen or
/// maximized client already has.
fn echoes_client_state_geometry(
    client: ClientWindowState,
    current_target: Rectangle<i32, Logical>,
    requested_target: Rectangle<i32, Logical>,
) -> bool {
    (client.fullscreen || client.maximized) && current_target == requested_target
}

fn authoritative_geometry_rejects_configure(
    geometry_owned: bool,
    current_target: Rectangle<i32, Logical>,
    requested_target: Rectangle<i32, Logical>,
) -> bool {
    geometry_owned && current_target != requested_target
}

pub(super) fn transfer_restore_geometry(
    mut restore: Rectangle<i32, Logical>,
    source_output: Rectangle<i32, Logical>,
    destination_output: Rectangle<i32, Logical>,
    destination_bounds: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let translated_coordinate = |coordinate: i32, source: i32, destination: i32| {
        (i64::from(coordinate) - i64::from(source) + i64::from(destination))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    restore.loc = Point::from((
        translated_coordinate(restore.loc.x, source_output.loc.x, destination_output.loc.x),
        translated_coordinate(restore.loc.y, source_output.loc.y, destination_output.loc.y),
    ));
    clamp_window_geometry(restore, destination_bounds)
}

/// Activates one managed client window through the single native focus path.
///
/// The Flutter scene owns Denial's visible z-order while Smithay and Xwayland
/// retain independent focus/stacking state. Keeping all three updates in one
/// transaction prevents a client from becoming keyboard-active underneath a
/// different visible window.
pub(super) fn activate_window(
    state: &mut RuntimeState,
    window: &Window,
    serial: smithay::utils::Serial,
) -> bool {
    {
        let Some((window_id, minimized)) = state.wayland.as_ref().and_then(|frontend| {
            let root = frontend.window_root_surface(window)?;
            Some((
                frontend.surface_id(&root)?,
                frontend.surface_is_minimized(&root.id()),
            ))
        }) else {
            return false;
        };
        if minimized {
            state.frontend_mut().restore_window_workspace(window_id);
        } else if !state.frontend().window_is_on_active_workspace(window_id) {
            return false;
        }
    }
    let (keyboard, keyboard_focus) = {
        let frontend = state.frontend();
        let keyboard = frontend.seat.get_keyboard().expect("seat has no keyboard");
        let Some(keyboard_focus) = frontend.keyboard_focus_for_window(window) else {
            return false;
        };
        (keyboard, keyboard_focus)
    };

    let window_id = state.wayland.as_ref().and_then(|frontend| {
        frontend
            .window_root_surface(window)
            .and_then(|surface| frontend.surface_id(&surface))
    });

    let resumed;
    {
        let frontend = state.frontend_mut();
        {
            resumed = frontend
                .window_root_surface(window)
                .is_some_and(|surface| frontend.set_surface_minimized(surface.id(), false));
            if resumed && let Some(managed) = ManagedWindow::new(window) {
                managed.prepare_minimized(false, frontend.window_covered(window));
            }
            if resumed {
                frontend.reconcile_window_layout(window);
            }
            frontend.restore_mobile_split_siblings(window);
        }

        frontend.raise_window(window, true);
        for candidate in frontend.space.elements() {
            let changed = candidate.set_activated(candidate == window);
            if let Some(managed) = ManagedWindow::new(candidate) {
                managed.prepare_activation(changed || (candidate == window && resumed));
            }
        }
    }

    request_keyboard_focus(state, &keyboard, Some(keyboard_focus), serial);
    if let Some(window_id) = window_id {
        state.frontend_mut().record_workspace_focus(window_id);
        state
            .window_events
            .pending
            .push_activation(window_id, resumed);
    }
    state.scene_sync.mark_dirty();
    true
}

/// Activates a window wherever it is: its monitor shows the window's workspace
/// first. A minimized window belongs to none and returns on the one showing.
pub(super) fn activate_window_on_its_workspace(
    state: &mut RuntimeState,
    window: &Window,
    serial: smithay::utils::Serial,
) -> bool {
    let hidden_on = state.wayland.as_ref().and_then(|frontend| {
        let root = frontend.window_root_surface(window)?;
        let window_id = frontend.surface_id(&root)?;
        if frontend.surface_is_minimized(&root.id())
            || frontend.window_is_on_active_workspace(window_id)
        {
            return None;
        }
        let location = frontend.workspace_location(window_id)?;
        Some((i64::try_from(location.output.0).ok()?, location.workspace))
    });
    if let Some((monitor_id, workspace_id)) = hidden_on {
        switch_monitor_workspace(state, monitor_id, workspace_id);
    }
    activate_window(state, window, serial)
}

/// Gives focus to the topmost remaining managed client window.
///
/// Window destruction removes the current keyboard target independently from
/// Flutter's visible stack. Re-enter the ordinary activation path so the
/// replacement receives protocol keyboard focus as well as shell activation.
pub(super) fn activate_topmost_window(state: &mut RuntimeState) -> bool {
    let next = {
        let frontend = state.frontend();
        frontend
            .space
            .elements()
            .rfind(|candidate| {
                ManagedWindow::new(candidate)
                    .is_some_and(|managed| !managed.facts().override_redirect)
                    && frontend.window_root_surface(candidate).is_some_and(|root| {
                        root.is_alive()
                            && !frontend.surface_is_minimized(&root.id())
                            && frontend
                                .surface_id(&root)
                                .is_some_and(|id| frontend.window_is_on_active_workspace(id))
                    })
            })
            .cloned()
    };
    next.is_some_and(|window| activate_window(state, &window, SERIAL_COUNTER.next_serial()))
}

/// Gives focus to a usable window when a workspace has no remembered target.
///
/// Native windows retain a compositor-owned stacking order, so try them from
/// topmost to bottommost. Local Flutter windows do not currently have an
/// equivalent native stack; they remain a last-resort target for workspaces
/// that contain no activatable client window.
pub(super) fn activate_workspace_fallback(
    state: &mut RuntimeState,
    monitor_id: i64,
    workspace_id: u8,
) -> bool {
    let Some(output_id) = u64::try_from(monitor_id).ok() else {
        return false;
    };
    let (client_windows, local_window_ids) = {
        let frontend = state.frontend();
        let belongs_to_workspace = |window_id| {
            frontend
                .workspace_location(window_id)
                .is_some_and(|location| {
                    location.output.0 == output_id && location.workspace == workspace_id
                })
        };
        let client_windows = frontend
            .space
            .elements()
            .rev()
            .filter(|candidate| {
                ManagedWindow::new(candidate)
                    .is_some_and(|managed| !managed.facts().override_redirect)
                    && frontend.window_root_surface(candidate).is_some_and(|root| {
                        root.is_alive()
                            && !frontend.surface_is_minimized(&root.id())
                            && frontend
                                .surface_id(&root)
                                .is_some_and(&belongs_to_workspace)
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        let local_window_ids = frontend
            .local_windows
            .iter()
            .filter(|window| {
                !frontend.window_is_minimized(window.id) && belongs_to_workspace(window.id)
            })
            .map(|window| window.id)
            .collect::<Vec<_>>();
        (client_windows, local_window_ids)
    };

    for window in client_windows {
        if activate_window(state, &window, SERIAL_COUNTER.next_serial()) {
            return true;
        }
    }
    local_window_ids
        .into_iter()
        .any(|window_id| activate_local_flutter_window(state, window_id))
}

fn apply_window_command(state: &mut RuntimeState, command: WindowCommand) {
    match command {
        WindowCommand::Minimize { window_id } => {
            minimize_toplevel_by_id(state, window_id);
        }
        WindowCommand::CreateLocal {
            app_id,
            title,
            geometry,
        } => create_local_window(state, app_id, title, geometry),
        WindowCommand::SwitchWorkspace {
            monitor_id,
            workspace_id,
        } => {
            switch_monitor_workspace(state, monitor_id, workspace_id);
        }
        WindowCommand::MoveToWorkspace {
            window_id,
            monitor_id,
            workspace_id,
            follow,
        } => {
            move_window_to_workspace(state, window_id, monitor_id, workspace_id, follow);
        }
        WindowCommand::MoveToOutput {
            window_id,
            monitor_id,
        } => {
            move_window_between_phone_and_desk(state, window_id, monitor_id, true);
        }
        WindowCommand::DropOnWorkspace {
            window_id,
            monitor_id,
            workspace_id,
            geometry,
        } => {
            drop_window_on_workspace(state, window_id, monitor_id, workspace_id, geometry);
        }
        WindowCommand::PreviewWorkspaceDrop {
            window_id,
            monitor_id,
            workspace_id,
            geometry,
        } => {
            preview_window_drop_on_workspace(state, window_id, monitor_id, workspace_id, geometry);
        }
        WindowCommand::HoldPet { pet_id, hold } => {
            if let Some(frontend) = state.wayland.as_mut()
                && frontend.hold_pet(pet_id, hold)
            {
                state.scene_sync.mark_window_dirty(pet_id);
            }
        }
        WindowCommand::CarryPet {
            pet_id,
            velocity_x,
            velocity_y,
        } => {
            if let Some(frontend) = state.wayland.as_mut() {
                frontend.carry_pet(pet_id, Point::from((velocity_x, velocity_y)));
            }
        }
        WindowCommand::Place {
            window_id,
            request_id,
            place,
            apply,
        } => super::window_place::place_window(state, window_id, request_id, place, apply),
        WindowCommand::BeginMove { window_id } => {
            super::input::begin_shell_window_grab(state, window_id, None);
        }
        WindowCommand::BeginResize { window_id, edges } => {
            super::input::begin_shell_window_grab(state, window_id, Some(edges));
        }
        WindowCommand::ConfigureFrame {
            monitor_id,
            margins,
            maximized,
        } => {
            let frame = |margins: super::super::wire::WindowFrameMargins| ShellFrame {
                left: margins.left,
                top: margins.top,
                right: margins.right,
                bottom: margins.bottom,
            };
            let frames = ShellFrames {
                normal: frame(margins),
                maximized: maximized.map(frame),
            };
            if state.frontend_mut().set_shell_frames(monitor_id, frames) {
                state.scene_sync.mark_dirty();
            }
        }
        WindowCommand::JoinSplitGroup {
            window_id,
            target_window_id,
            direction,
        } => {
            if state
                .frontend_mut()
                .join_mobile_split_group(window_id, target_window_id, direction)
            {
                state.scene_sync.mark_dirty();
            }
        }
        WindowCommand::LeaveSplitGroup { window_id } => {
            if state.frontend_mut().leave_mobile_split_group(window_id) {
                state.scene_sync.mark_dirty();
            }
        }
        WindowCommand::ResizeSplitDivider {
            group_id,
            path,
            ratio,
        } => {
            if state
                .frontend_mut()
                .resize_mobile_split_divider(group_id, path, ratio)
            {
                state.scene_sync.mark_dirty();
            }
        }
        command => apply_targeted_window_command(state, command),
    }
}

fn create_local_window(
    state: &mut RuntimeState,
    app_id: String,
    title: String,
    geometry: WindowGeometry,
) {
    let created = state
        .frontend_mut()
        .create_local_flutter_window(app_id, title, geometry);
    match created {
        Ok(window_id) => {
            activate_local_flutter_window(state, window_id);
        }
        Err(error) => warn!(?error, "could not create local Flutter window"),
    }
}

fn apply_targeted_window_command(state: &mut RuntimeState, command: WindowCommand) {
    let window_id = command
        .window_id()
        .expect("non-global window command is missing its target");
    let is_local = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.is_local_flutter_window(window_id));
    if is_local {
        apply_local_window_command(state, window_id, command);
        return;
    }
    // A layer surface, such as a phone's system dialog, takes Back too.
    if let WindowCommand::NavigateBack { .. } = command
        && let Some(layer) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.layer_surface_for_id(window_id))
    {
        super::input::navigate_back_layer(state, layer);
        return;
    }

    let window = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.window_for_id(window_id));
    let Some(window) = window else {
        warn!(window_id, ?command, "ignored command for stale window");
        return;
    };
    let root_surface = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.window_root_surface(&window));
    let Some(root_surface) = root_surface else {
        warn!(
            window_id,
            "ignored command for a window without a root surface"
        );
        return;
    };
    apply_client_window_command(state, window_id, &window, &root_surface, command);
}

fn apply_local_window_command(state: &mut RuntimeState, window_id: u64, command: WindowCommand) {
    match command {
        WindowCommand::Close { .. } => {
            let removed = state.frontend_mut().remove_local_flutter_window(window_id);
            if removed {
                state.scene_sync.mark_dirty();
            }
        }
        WindowCommand::Focus { .. } => {
            activate_local_flutter_window(state, window_id);
        }
        // In-bundle Flutter windows live in the shell's own isolate, which
        // routes Back to them itself.
        WindowCommand::NavigateBack { .. } => {}
        WindowCommand::Configure { geometry, .. } => {
            let changed = state
                .frontend_mut()
                .configure_local_flutter_window(window_id, geometry);
            if changed {
                state.scene_sync.mark_dirty();
            }
        }
        WindowCommand::Minimize { .. }
        | WindowCommand::CreateLocal { .. }
        | WindowCommand::SwitchWorkspace { .. }
        | WindowCommand::MoveToWorkspace { .. }
        | WindowCommand::MoveToOutput { .. }
        | WindowCommand::DropOnWorkspace { .. }
        | WindowCommand::PreviewWorkspaceDrop { .. }
        | WindowCommand::HoldPet { .. }
        | WindowCommand::CarryPet { .. }
        | WindowCommand::Place { .. }
        | WindowCommand::BeginMove { .. }
        | WindowCommand::BeginResize { .. }
        | WindowCommand::ConfigureFrame { .. }
        | WindowCommand::JoinSplitGroup { .. }
        | WindowCommand::LeaveSplitGroup { .. }
        | WindowCommand::ResizeSplitDivider { .. } => unreachable!(),
    }
}

fn apply_client_window_command(
    state: &mut RuntimeState,
    window_id: u64,
    window: &Window,
    root_surface: &WlSurface,
    command: WindowCommand,
) {
    match command {
        WindowCommand::Close { .. } => {
            close_window(window);
        }
        WindowCommand::Focus { .. } => {
            activate_window(state, window, SERIAL_COUNTER.next_serial());
        }
        WindowCommand::NavigateBack { .. } => {
            super::input::navigate_back(state, window);
        }
        WindowCommand::Configure {
            geometry,
            exact,
            layout_drop,
            ..
        } => configure_client_window(
            state,
            window_id,
            window,
            root_surface,
            geometry,
            exact,
            layout_drop,
        ),
        WindowCommand::Minimize { .. }
        | WindowCommand::CreateLocal { .. }
        | WindowCommand::SwitchWorkspace { .. }
        | WindowCommand::MoveToWorkspace { .. }
        | WindowCommand::MoveToOutput { .. }
        | WindowCommand::DropOnWorkspace { .. }
        | WindowCommand::PreviewWorkspaceDrop { .. }
        | WindowCommand::HoldPet { .. }
        | WindowCommand::CarryPet { .. }
        | WindowCommand::Place { .. }
        | WindowCommand::BeginMove { .. }
        | WindowCommand::BeginResize { .. }
        | WindowCommand::ConfigureFrame { .. }
        | WindowCommand::JoinSplitGroup { .. }
        | WindowCommand::LeaveSplitGroup { .. }
        | WindowCommand::ResizeSplitDivider { .. } => unreachable!(),
    }
}

fn apply_layout_drop_from_command(
    state: &mut RuntimeState,
    window: &Window,
    geometry: WindowGeometry,
) -> bool {
    let scene_origin = state.frontend().atlas_origin;
    let drop_location = Point::<i32, Logical>::from((
        clamped_scene_coordinate(geometry.x + geometry.width / 2.0 + scene_origin.x),
        clamped_scene_coordinate(geometry.y + geometry.height / 2.0 + scene_origin.y),
    ));
    let layout_geometry = {
        let frontend = state.frontend_mut();
        frontend
            .apply_layout_drop(window, drop_location, None)
            .then(|| frontend.window_geometry_target(window))
    };
    let Some(layout_geometry) = layout_geometry else {
        return false;
    };

    queue_transient_window_placement(
        state,
        window,
        layout_geometry,
        WindowPlacementPhase::End,
        WindowPlacementChange::Move,
    );
    state.scene_sync.mark_dirty();
    true
}

fn clamped_scene_coordinate(coordinate: f64) -> i32 {
    coordinate
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub(super) fn transfer_shell_restore_between_outputs(
    frontend: &mut WaylandFrontend,
    root_surface: &WlSurface,
    current_target: Rectangle<i32, Logical>,
    requested_target: Rectangle<i32, Logical>,
) -> bool {
    let output_transfer = frontend
        .output_for_geometry(current_target)
        .and_then(|source| {
            frontend
                .output_for_geometry(requested_target)
                .map(|destination| {
                    (
                        source.id,
                        source.logical_geometry,
                        destination.id,
                        destination.logical_geometry,
                        destination.output.clone(),
                    )
                })
        })
        .filter(|(source_id, _, destination_id, _, _)| source_id != destination_id);
    let Some((_, source_geometry, _, destination_geometry, destination_output)) = output_transfer
    else {
        return false;
    };

    let destination_bounds =
        frontend.maximize_work_area(Some(&destination_output), destination_geometry);
    let Some(presentation) = frontend
        .window_record_for_surface_mut(&root_surface.id())
        .and_then(|record| record.shell_presentation.as_mut())
    else {
        return false;
    };
    presentation.map_geometries(|geometry| {
        transfer_restore_geometry(
            geometry,
            source_geometry,
            destination_geometry,
            destination_bounds,
        )
    });
    true
}

fn configure_client_window(
    state: &mut RuntimeState,
    window_id: u64,
    window: &Window,
    root_surface: &WlSurface,
    geometry: WindowGeometry,
    exact: bool,
    layout_drop: bool,
) {
    if layout_drop && apply_layout_drop_from_command(state, window, geometry) {
        return;
    }

    let mobile_window = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.mobile_window_geometry(window).is_some());
    if mobile_window {
        state.frontend_mut().configure_mobile_window(window);
        return;
    }

    let frontend = state.frontend();
    let geometry_owned =
        frontend.window_is_layout_managed(window) || frontend.window_geometry_authoritative(window);
    let scene_origin = frontend.atlas_origin;
    let Some(managed) = ManagedWindow::new(window) else {
        return;
    };
    let facts = managed.facts();
    if !exact && facts.client_state.resizing {
        debug!(
            window_id,
            "ignored Flutter configure during an active client resize"
        );
        return;
    }
    if facts.override_redirect {
        warn!(
            window_id,
            "ignored Flutter configure for an unmanaged window"
        );
        return;
    }

    let requested_size = Size::<i32, Logical>::from((
        geometry.width.round() as i32,
        geometry.height.round() as i32,
    ));
    // Fullscreen owns the output rectangle. Games commonly make their current
    // maximized resolution both the X11 minimum and maximum; honoring those
    // hints here would leave the native surface maximized while Flutter
    // stretches it fullscreen.
    let size = configured_window_size(
        requested_size,
        facts.minimum_size,
        facts.maximum_size,
        exact || geometry_owned,
    );
    let target_location = Point::<i32, Logical>::from((
        clamped_scene_coordinate(geometry.x + scene_origin.x),
        clamped_scene_coordinate(geometry.y + scene_origin.y),
    ));
    let target = Rectangle::new(target_location, size);
    if !exact
        && authoritative_geometry_rejects_configure(
            geometry_owned,
            frontend.window_geometry_target(window),
            target,
        )
    {
        // Flutter mirrors compositor geometry for rendering and also emits
        // interactive stacking placement. A managed layout remains the sole
        // geometry authority, except while shell fullscreen temporarily
        // overlays its retained tile.
        return;
    }

    let (preserve_client_state, transferred_shell_restore) = {
        let frontend = state.frontend_mut();
        let current_target = frontend.window_geometry_target(window);
        let preserve_client_state =
            !exact && echoes_client_state_geometry(facts.client_state, current_target, target);
        let transferred_shell_restore =
            transfer_shell_restore_between_outputs(frontend, root_surface, current_target, target);
        (preserve_client_state, transferred_shell_restore)
    };
    if !preserve_client_state {
        // A different rectangle is a shell-authored move/resize, so the client
        // protocol must stop constraining geometry. An identical fullscreen or
        // maximized rectangle is only Flutter echoing the XDG/EWMH transition
        // Rust already granted; clearing it would make browsers require a
        // second click.
        clear_client_geometry_constraints(window);
        state
            .frontend_mut()
            .clear_restore_geometry(&root_surface.id());
    }

    managed.prepare_shell_geometry(target);
    let frontend = state.frontend_mut();
    frontend.set_window_geometry_target_policy(window, target, exact);
    if transferred_shell_restore {
        frontend.remember_window_placement(window);
    }
    if layout_drop {
        queue_window_placement(
            state,
            window,
            target,
            WindowPlacementPhase::End,
            WindowPlacementChange::Move,
        );
    }
    state.scene_sync.mark_dirty();
}

/// Drops `commands` the shell sent while the session is locked. A place
/// request is still answered, as refused, so its sender is not left waiting.
pub(in super::super) fn refuse_window_commands(
    state: &mut RuntimeState,
    commands: impl IntoIterator<Item = WindowCommand>,
) {
    for command in commands {
        match command {
            WindowCommand::Place {
                window_id,
                request_id,
                ..
            } => super::window_place::refuse_place(state, window_id, request_id),
            // What the shell draws is a fact, not an action on a window: it
            // holds while the session is locked too.
            command @ WindowCommand::ConfigureFrame { .. } => apply_window_command(state, command),
            _ => {}
        }
    }
}

pub(in super::super) fn apply_window_commands(
    state: &mut RuntimeState,
    commands: impl IntoIterator<Item = WindowCommand>,
) -> Result<(), std::io::Error> {
    let mut had_commands = false;
    for command in commands {
        had_commands = true;
        apply_window_command(state, command);
    }
    // Shell commands arrive independently of client input and presentation.
    // In particular, a close sent after its preview leaves the screen must
    // reach the client even when no further client or output frame is due.
    if had_commands && let Some(frontend) = state.wayland.as_mut() {
        frontend.display_handle.flush_clients()?;
    }
    Ok(())
}

pub(super) fn switch_monitor_workspace(
    state: &mut RuntimeState,
    monitor_id: i64,
    workspace_id: u8,
) -> bool {
    let changed = state
        .frontend_mut()
        .switch_workspace(monitor_id, workspace_id);
    if !changed {
        return false;
    }

    let focused = focused_window(state);
    if let Some(window) = focused {
        let remains_visible = state.wayland.as_ref().is_some_and(|frontend| {
            frontend
                .window_root_surface(&window)
                .and_then(|root| frontend.surface_id(&root))
                .is_some_and(|window_id| frontend.window_is_on_active_workspace(window_id))
        });
        if !remains_visible {
            release_window_focus(state, &window);
        }
    }
    if let Some(local) = focused_local_window(state) {
        let remains_visible = state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_is_on_active_workspace(local));
        if !remains_visible {
            state.frontend_mut().clear_local_flutter_focus();
        }
    }
    state.queue_workspace_action(monitor_id, workspace_id);
    let remembered = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.remembered_workspace_focus(monitor_id, workspace_id));
    let restored_focus = remembered.is_some_and(|window_id| {
        if state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.is_local_flutter_window(window_id))
        {
            activate_local_flutter_window(state, window_id)
        } else if let Some(window) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_id(window_id))
        {
            activate_window(state, &window, SERIAL_COUNTER.next_serial())
        } else {
            false
        }
    });
    if !restored_focus {
        activate_workspace_fallback(state, monitor_id, workspace_id);
    }
    state.scene_sync.mark_dirty();
    true
}

pub(super) fn move_window_to_workspace(
    state: &mut RuntimeState,
    window_id: u64,
    monitor_id: Option<i64>,
    workspace_id: u8,
    follow: bool,
) -> bool {
    let requested_output = monitor_id
        .and_then(|monitor_id| u64::try_from(monitor_id).ok())
        .map(denial_core::topology::OutputId);
    restore_minimized_window_for_move(state, window_id);
    let location = {
        let frontend = state.frontend_mut();
        let location = frontend.move_window_to_workspace(window_id, requested_output, workspace_id);
        if let Some(location) = location {
            if let Some(destination) = requested_output {
                move_window_geometry_to_output(frontend, window_id, destination);
            }
            if let Some(window) = frontend.window_for_id(window_id) {
                frontend.move_window_layout_to_workspace(&window, location);
            }
        }
        location
    };
    let Some(location) = location else {
        return false;
    };
    let monitor_id = match i64::try_from(location.output.0) {
        Ok(monitor_id) => monitor_id,
        Err(_) => return false,
    };
    if follow {
        switch_monitor_workspace(state, monitor_id, workspace_id);
        if state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.is_local_flutter_window(window_id))
        {
            activate_local_flutter_window(state, window_id);
        } else if let Some(window) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_id(window_id))
        {
            activate_window(state, &window, SERIAL_COUNTER.next_serial());
        }
    } else {
        if focused_local_window(state) == Some(window_id) {
            state.frontend_mut().clear_local_flutter_focus();
        }
        if let Some(window) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_id(window_id))
        {
            release_window_focus(state, &window);
        }
    }
    state.scene_sync.mark_dirty();
    true
}

/// One overview drag's planned drop onto a workspace.
///
/// Rust keeps the decision between pointer samples so the edge hysteresis of
/// native tile drags applies, and the commit lands exactly where the last
/// preview showed.
pub(super) struct WorkspaceDropPreview {
    window_id: u64,
    planned: Option<(LayoutSpace, Option<LayoutDropTarget>)>,
    windows: LayoutPreviewSet,
}

/// Plans an overview drop of `window_id` onto a workspace, which may be
/// hidden, and publishes every affected tile as a LayoutPreview placement.
/// The dragged window's own planned rectangle is included as its landing slot.
/// A request without geometry ends the preview.
pub(super) fn preview_window_drop_on_workspace(
    state: &mut RuntimeState,
    window_id: u64,
    monitor_id: i64,
    workspace_id: u8,
    geometry: Option<WindowGeometry>,
) {
    let request = geometry.and_then(|geometry| {
        resolve_workspace_drop(state, window_id, monitor_id, workspace_id, geometry)
    });
    let Some((window, space, location)) = request else {
        clear_workspace_drop_preview(state);
        return;
    };
    let mut preview = take_workspace_drop_preview(state, window_id);
    let frontend = state.frontend();
    let previous = preview
        .planned
        .as_ref()
        .filter(|(planned_space, _)| *planned_space == space)
        .and_then(|(_, target)| target.as_ref());
    let target = frontend.workspace_drop_target(&window, space, location, previous);
    let planned = Some((space, target));
    if preview.planned != planned {
        let (space, target) = planned.as_ref().expect("planned drop was just resolved");
        let placements = frontend.layout_drop_preview_in(&window, *space, target.as_ref(), true);
        preview.windows.publish(state, placements, Some(&window));
        preview.planned = planned;
    }
    state.frontend_mut().workspace_drop_preview = Some(preview);
}

/// Takes the preview of `window_id`, ending a stale preview of another window.
fn take_workspace_drop_preview(state: &mut RuntimeState, window_id: u64) -> WorkspaceDropPreview {
    match state.frontend_mut().workspace_drop_preview.take() {
        Some(preview) if preview.window_id == window_id => preview,
        stale => {
            if let Some(mut stale) = stale {
                stale.windows.clear(state);
            }
            WorkspaceDropPreview {
                window_id,
                planned: None,
                windows: LayoutPreviewSet::default(),
            }
        }
    }
}

pub(super) fn clear_workspace_drop_preview(state: &mut RuntimeState) {
    if let Some(mut preview) = state.frontend_mut().workspace_drop_preview.take() {
        preview.windows.clear(state);
    }
}

/// Commits an overview drop onto a workspace without switching to it.
///
/// A minimized window is restored and resumed first. Tiled windows land at
/// the previewed position; windows the layout cannot hold only change
/// workspace. Flutter's preview ends with every affected tile's final layout
/// rectangle.
pub(super) fn drop_window_on_workspace(
    state: &mut RuntimeState,
    window_id: u64,
    monitor_id: i64,
    workspace_id: u8,
    geometry: WindowGeometry,
) -> bool {
    let mut preview = take_workspace_drop_preview(state, window_id);
    let Some((window, space, location)) =
        resolve_workspace_drop(state, window_id, monitor_id, workspace_id, geometry)
    else {
        preview.windows.clear(state);
        return move_window_to_workspace(state, window_id, Some(monitor_id), workspace_id, false);
    };
    let previewed = preview
        .planned
        .take()
        .filter(|(planned_space, _)| *planned_space == space)
        .map(|(_, target)| target);

    restore_minimized_window_for_move(state, window_id);
    {
        let frontend = state.frontend_mut();
        let target = previewed
            .unwrap_or_else(|| frontend.workspace_drop_target(&window, space, location, None));
        if frontend
            .move_window_to_workspace(window_id, Some(space.output), space.workspace)
            .is_some()
        {
            move_window_geometry_to_output(frontend, window_id, space.output);
        }
        if !frontend.apply_workspace_drop(&window, space, target) {
            let location = frontend.workspace_location(window_id);
            if let Some(location) = location {
                frontend.move_window_layout_to_workspace(&window, location);
            }
        }
    }
    preview.windows.clear(state);
    if !state.frontend().window_is_on_active_workspace(window_id) {
        release_window_focus(state, &window);
    }
    state.scene_sync.mark_dirty();
    true
}

/// Resolves an overview drop request to a managed client window, its target
/// layout space, and the scene point under the dragged preview's centre.
/// Flutter-owned windows have no compositor layout leaf and return `None`.
fn resolve_workspace_drop(
    state: &RuntimeState,
    window_id: u64,
    monitor_id: i64,
    workspace_id: u8,
    geometry: WindowGeometry,
) -> Option<(Window, LayoutSpace, Point<i32, Logical>)> {
    let frontend = state.wayland.as_ref()?;
    if frontend.is_local_flutter_window(window_id)
        || !(1..=frontend.layout_workspace_count()).contains(&workspace_id)
    {
        return None;
    }
    let window = frontend.window_for_id(window_id)?;
    let output = u64::try_from(monitor_id)
        .ok()
        .map(denial_core::topology::OutputId)
        .filter(|output| {
            frontend
                .outputs
                .iter()
                .any(|candidate| candidate.id == *output)
        })?;
    let origin = frontend.atlas_origin;
    let location = Point::<i32, Logical>::from((
        clamped_scene_coordinate(geometry.x + geometry.width / 2.0 + origin.x),
        clamped_scene_coordinate(geometry.y + geometry.height / 2.0 + origin.y),
    ));
    Some((window, LayoutSpace::new(output, workspace_id), location))
}

/// Restores a minimized window into the workspace model before it moves.
///
/// Activation is not the only way back from minimization: the overview can
/// place a minimized window directly on another workspace. Protocol clients
/// are resumed exactly as activation resumes them, so the window never
/// arrives suspended (XDG) or hidden (X11) on its new workspace.
/// Moves a client window between the phone and a desk, then, with
/// `activate`, brings it to the front there.
fn move_window_between_phone_and_desk(
    state: &mut RuntimeState,
    window_id: u64,
    monitor_id: i64,
    activate: bool,
) {
    let Some(destination) = u64::try_from(monitor_id)
        .ok()
        .map(denial_core::topology::OutputId)
    else {
        return;
    };
    let Some(window) = state.wayland.as_ref().and_then(|frontend| {
        (!frontend.is_local_flutter_window(window_id))
            .then(|| frontend.window_for_id(window_id))
            .flatten()
    }) else {
        return;
    };
    restore_minimized_window_for_move(state, window_id);
    if !state
        .frontend_mut()
        .move_window_between_phone_and_desk(&window, destination)
    {
        return;
    }
    if activate {
        activate_window(state, &window, SERIAL_COUNTER.next_serial());
    }
    state.scene_sync.mark_dirty();
}

/// Ends a desk window's drag beside the phone. Let go of with the pointer on
/// the phone, the window goes there and keeps its desk place from before the
/// drag; let go of with only its body over the phone, it returns to that
/// place. Returns whether the drag ended that way, with the window back at
/// `initial` as far as the desk shell is concerned.
pub(crate) fn finish_desk_window_drag(
    state: &mut RuntimeState,
    window: &Window,
    initial: Rectangle<i32, Logical>,
    pointer: Point<f64, Logical>,
) -> bool {
    let Some(frontend) = state.wayland.as_mut() else {
        return false;
    };
    let Some(phone) = frontend.phone_beside_desk() else {
        return false;
    };
    if !frontend
        .output_for_geometry(initial)
        .is_some_and(|output| frontend.output_is_desk(output))
    {
        return false;
    }
    let dropped_on_phone = frontend.point_on_phone(pointer);
    if !dropped_on_phone && !frontend.window_on_phone(window) {
        return false;
    }
    frontend.set_window_geometry_target(window, initial);
    if dropped_on_phone && frontend.move_window_between_phone_and_desk(window, phone) {
        activate_window(state, window, SERIAL_COUNTER.next_serial());
    }
    state.scene_sync.mark_dirty();
    true
}

fn restore_minimized_window_for_move(state: &mut RuntimeState, window_id: u64) {
    let frontend = state.frontend_mut();
    if !frontend.window_is_minimized(window_id) {
        return;
    }
    let client_window = (!frontend.is_local_flutter_window(window_id))
        .then(|| frontend.window_for_id(window_id))
        .flatten()
        .and_then(|window| {
            let root = frontend.window_root_surface(&window)?;
            Some((window, root))
        });
    let Some((window, root)) = client_window else {
        frontend.set_local_flutter_window_minimized(window_id, false);
        return;
    };
    if !frontend.set_surface_minimized(root.id(), false) {
        return;
    }
    if let Some(managed) = ManagedWindow::new(&window) {
        managed.prepare_minimized(false, frontend.window_covered(&window));
    }
    state
        .window_events
        .pending
        .push(PendingWindowEvent::Action(window_id, WindowAction::Restore));
}

/// Shows one window over the phone's lock screen, restored and running: the
/// calls app's while one of its calls stands, the clock app's while its
/// alarm rings, or the camera's while `lock_camera` lets it. The screen wakes
/// when a window first shows there, and an under-display fingerprint reader
/// rests while it is in front.
pub(crate) fn synchronize_over_lock_window(state: &mut RuntimeState) {
    let app_id = state.over_lock_app();
    let camera = state.lock_camera_turn(app_id.is_some());
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let window = match app_id {
        Some(app_id) => frontend.window_of_app(&app_id),
        None => camera.over_lock.and_then(|id| frontend.window_for_id(id)),
    };
    let shown = frontend.set_over_lock_window(window);
    if let Some(authentication) = &state.authentication {
        authentication.cover_fingerprint(frontend.lock_screen_has_window());
    }
    if let Some(window) = camera.put_away {
        put_lock_camera_away(state, window);
    }
    if let Some(window) = camera
        .bring_forward
        .and_then(|id| state.frontend().window_for_id(id))
    {
        activate_window(state, &window, SERIAL_COUNTER.next_serial());
    }
    let Some(window) = shown else {
        return;
    };
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    if let Some(window_id) = frontend
        .window_root_surface(&window)
        .and_then(|root| frontend.surface_id(&root))
    {
        restore_minimized_window_for_move(state, window_id);
    }
    state.note_user_activity();
    state.scene_sync.mark_dirty();
}

/// The person left the camera over the lock screen: the lock screen covers
/// it again.
pub(crate) fn leave_lock_camera(state: &mut RuntimeState) {
    if let Some(window) = state.lock_camera.leave() {
        state.frontend_mut().set_over_lock_window(None);
        put_lock_camera_away(state, window);
    }
}

fn put_lock_camera_away(state: &mut RuntimeState, window_id: u64) {
    let window = state.frontend().window_for_id(window_id);
    if let Some(window) = window
        && !state.frontend().window_is_minimized(window_id)
    {
        apply_managed_minimize(state, &window, true);
    }
    state.scene_sync.mark_dirty();
}

fn move_window_geometry_to_output(
    frontend: &mut super::WaylandFrontend,
    window_id: u64,
    destination: denial_core::topology::OutputId,
) {
    let Some(destination_geometry) = frontend
        .outputs
        .iter()
        .find(|output| output.id == destination)
        .map(|output| output.logical_geometry)
    else {
        return;
    };
    if frontend.is_local_flutter_window(window_id) {
        let Some(current) = frontend.local_flutter_window_geometry(window_id) else {
            return;
        };
        let current_rect = Rectangle::<i32, Logical>::new(
            Point::from((current.x.round() as i32, current.y.round() as i32)),
            Size::from((current.width.round() as i32, current.height.round() as i32)),
        );
        let Some(source_geometry) = frontend
            .output_for_geometry(current_rect)
            .map(|output| output.logical_geometry)
        else {
            return;
        };
        let target = transfer_restore_geometry(
            current_rect,
            source_geometry,
            destination_geometry,
            destination_geometry,
        );
        frontend.set_local_flutter_window_global_geometry(
            window_id,
            WindowGeometry {
                x: f64::from(target.loc.x),
                y: f64::from(target.loc.y),
                width: f64::from(target.size.w),
                height: f64::from(target.size.h),
            },
        );
        return;
    }
    let Some(window) = frontend.window_for_id(window_id) else {
        return;
    };
    let current = frontend.window_geometry_target(&window);
    let Some(source_geometry) = frontend
        .output_for_geometry(current)
        .map(|output| output.logical_geometry)
    else {
        return;
    };
    let target = transfer_restore_geometry(
        current,
        source_geometry,
        destination_geometry,
        destination_geometry,
    );
    frontend.set_window_geometry_target(&window, target);
}

pub(super) fn activate_local_flutter_window(state: &mut RuntimeState, window_id: u64) -> bool {
    let frontend = state.frontend_mut();
    if frontend.window_is_minimized(window_id) {
        frontend.set_local_flutter_window_minimized(window_id, false);
    } else if !frontend.window_is_on_active_workspace(window_id) {
        return false;
    }
    if !frontend.focus_local_flutter_window(window_id) {
        return false;
    }
    frontend.record_workspace_focus(window_id);
    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    deactivate_client_windows(state.frontend_mut());
    clear_keyboard_focus(state, &keyboard, SERIAL_COUNTER.next_serial());
    state
        .window_events
        .pending
        .push(PendingWindowEvent::Activated(window_id));
    state.scene_sync.mark_dirty();
    true
}

fn deactivate_client_windows(frontend: &mut super::WaylandFrontend) {
    for candidate in frontend.space.elements() {
        let changed = candidate.set_activated(false);
        if let Some(managed) = ManagedWindow::new(candidate) {
            managed.prepare_activation(changed);
        }
    }
}

pub(in super::super) fn queue_local_flutter_window_placement(
    state: &mut RuntimeState,
    window_id: u64,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    let placement = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.local_flutter_window_placement(window_id, phase, change));
    if let Some(placement) = placement {
        state
            .window_events
            .pending
            .push(PendingWindowEvent::Placement(placement));
    }
}

pub(in super::super) fn queue_window_placement(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    queue_window_placement_for_monitor(state, window, geometry, geometry, phase, change);
}

/// Publishes compositor-owned presentation geometry without treating it as a
/// stacking placement to restore in a future session. Layout drags use this
/// for their translated preview and their authoritative destination tile.
pub(in super::super) fn queue_transient_window_placement(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    queue_window_placement_for_monitor_with_persistence(
        state, window, geometry, geometry, phase, change, false,
    );
}

/// Publishes transient geometry while retaining the layout row's physical
/// output even when a scrolling tile is mostly or completely off-screen.
pub(in super::super) fn queue_transient_window_placement_for_monitor(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    monitor_geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    queue_window_placement_for_monitor_with_persistence(
        state,
        window,
        geometry,
        monitor_geometry,
        phase,
        change,
        false,
    );
}

pub(super) fn queue_window_placement_for_monitor(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    monitor_geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    queue_window_placement_for_monitor_with_persistence(
        state,
        window,
        geometry,
        monitor_geometry,
        phase,
        change,
        true,
    );
}

pub(super) fn queue_client_window_placement_for_monitor(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    monitor_geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
) {
    queue_window_placement_for_monitor_with_persistence(
        state,
        window,
        geometry,
        monitor_geometry,
        phase,
        change,
        false,
    );
}

fn queue_window_placement_for_monitor_with_persistence(
    state: &mut RuntimeState,
    window: &Window,
    geometry: Rectangle<i32, Logical>,
    monitor_geometry: Rectangle<i32, Logical>,
    phase: WindowPlacementPhase,
    change: WindowPlacementChange,
    persist: bool,
) {
    let placement = {
        let frontend = state.frontend();
        let Some(placement) =
            frontend.window_placement(window, geometry, monitor_geometry, phase, change)
        else {
            return;
        };
        placement
    };
    if persist && phase == WindowPlacementPhase::End {
        state
            .frontend_mut()
            .remember_window_geometry(window, geometry);
    }
    state
        .window_events
        .pending
        .push(PendingWindowEvent::Placement(placement));
}

pub(super) fn queue_restored_window_state(
    state: &mut RuntimeState,
    window: &Window,
    restored: RestoredWindowPlacement,
    target: Rectangle<i32, Logical>,
) {
    // Rust retains the normal restore rectangle. Flutter mirrors the applied
    // target; publishing the restore rectangle here would shrink a maximized
    // or fullscreen window after its authoritative snapshot arrives.
    queue_client_window_placement_for_monitor(
        state,
        window,
        target,
        target,
        WindowPlacementPhase::End,
        WindowPlacementChange::Resize,
    );
    if restored.state.maximized {
        queue_window_action_for_window(state, window, WindowAction::Maximize);
    }
    if restored.state.fullscreen {
        queue_window_action_for_window(state, window, WindowAction::Fullscreen);
    }
}

pub(super) fn queue_window_action_for_window(
    state: &mut RuntimeState,
    window: &Window,
    action: WindowAction,
) {
    let window_id = state.wayland.as_ref().and_then(|frontend| {
        frontend
            .window_root_surface(window)
            .and_then(|surface| frontend.surface_id(&surface))
    });
    if let Some(window_id) = window_id {
        state
            .window_events
            .pending
            .push(PendingWindowEvent::Action(window_id, action));
    }
}

fn focused_window(state: &RuntimeState) -> Option<Window> {
    let frontend = state.wayland.as_ref()?;
    let focused = frontend.seat.get_keyboard()?.current_focus()?;
    let surface = focused.wl_surface()?;
    let root = frontend.owning_toplevel_surface(&surface)?;
    frontend.window_for_root_surface(&root)
}

pub(super) fn resize_focused_toplevel(
    state: &mut RuntimeState,
    action: super::super::keyboard_resize::KeyboardResize,
) -> bool {
    let Some(frontend) = state.wayland.as_ref() else {
        return false;
    };
    // Do not compete with an interactive grab or resize mobile full-output windows.
    if (frontend.mobile_shell && !frontend.phone_with_desk())
        || frontend.compositor_pointer_grab_active
        || frontend
            .seat
            .get_pointer()
            .is_some_and(|pointer| pointer.is_grabbed())
        || frontend
            .seat
            .get_touch()
            .is_some_and(|touch| touch.is_grabbed())
    {
        return false;
    }
    if let Some(window_id) = focused_local_window(state) {
        return resize_local_toplevel(state, window_id, action);
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    let Some(managed) = ManagedWindow::new(&window) else {
        return false;
    };
    if frontend.window_on_phone(&window) {
        return false;
    }
    let facts = managed.facts();
    let presentation = frontend.managed_window_presentation(&window);
    if facts.override_redirect
        || facts.client_state.resizing
        || presentation.fullscreen
        || presentation.maximized
        || frontend.window_geometry_locked(&window)
    {
        return false;
    }
    if frontend.window_is_layout_managed(&window) {
        let changed = state
            .frontend_mut()
            .resize_layout_window_from_keyboard(&window, action);
        if changed.is_empty() {
            return false;
        }
        for (affected, geometry) in changed {
            // Publish every sibling moved by the split, keeping layout geometry
            // out of the floating-window placement/restore store.
            queue_transient_window_placement(
                state,
                &affected,
                geometry,
                WindowPlacementPhase::End,
                WindowPlacementChange::Resize,
            );
        }
        state.scene_sync.mark_dirty();
        return true;
    }
    if !managed_client_grab_allowed(state, &window) {
        return false;
    }
    // Use the last requested geometry, so repeated keys accumulate even when a
    // Wayland client has not yet acknowledged the preceding configure.
    let current = frontend.window_geometry_target(&window);
    let Some(output) = frontend.output_for_geometry(current) else {
        return false;
    };
    let frame = frontend.maximize_work_area(Some(&output.output), output.logical_geometry);
    let work_area = shell_content_geometry(frame, frontend.frame_for_facts(&window, &facts));
    let target = action.geometry(
        current,
        work_area,
        facts.minimum_size,
        facts.maximum_size,
        frontend.settings.keyboard_resize_step(),
    );
    if target == current {
        return false;
    }
    managed.prepare_shell_geometry(target);
    let frontend = state.frontend_mut();
    frontend.set_window_geometry_target_with_authority(
        &window,
        target,
        WindowGeometryAuthority::Pending,
    );
    queue_window_placement(
        state,
        &window,
        target,
        WindowPlacementPhase::End,
        WindowPlacementChange::Resize,
    );
    state.scene_sync.mark_dirty();
    true
}

fn resize_local_toplevel(
    state: &mut RuntimeState,
    window_id: u64,
    action: super::super::keyboard_resize::KeyboardResize,
) -> bool {
    let frontend = state.frontend();
    if frontend.input_layout.as_ref().is_some_and(|layout| {
        layout
            .windows
            .iter()
            .any(|region| region.window_id == window_id && region.geometry_locked())
    }) {
        return false;
    }
    let Some(geometry) = frontend.local_flutter_window_geometry(window_id) else {
        return false;
    };
    let current = Rectangle::new(
        Point::from((geometry.x.round() as i32, geometry.y.round() as i32)),
        Size::from((
            geometry.width.round() as i32,
            geometry.height.round() as i32,
        )),
    );
    let Some(output) = frontend.output_for_geometry(current) else {
        return false;
    };
    let work_area = frontend.maximize_work_area(Some(&output.output), output.logical_geometry);
    let target = action.geometry(
        current,
        work_area,
        // Match the minimum used by LocalFlutterWindowGrab.
        Size::from((64, 64)),
        Size::from((0, 0)),
        frontend.settings.keyboard_resize_step(),
    );
    if target == current {
        return false;
    }
    state
        .frontend_mut()
        .set_local_flutter_window_global_geometry(
            window_id,
            WindowGeometry {
                x: f64::from(target.loc.x),
                y: f64::from(target.loc.y),
                width: f64::from(target.size.w),
                height: f64::from(target.size.h),
            },
        );
    queue_local_flutter_window_placement(
        state,
        window_id,
        WindowPlacementPhase::End,
        WindowPlacementChange::Resize,
    );
    state.scene_sync.mark_dirty();
    true
}

pub(super) fn focus_toplevel_in_direction(
    state: &mut RuntimeState,
    direction: LayoutDirection,
) -> bool {
    let Some(focused) = focused_window(state) else {
        return false;
    };
    let target = state.frontend().layout_neighbor_window(&focused, direction);
    target.is_some_and(|target| activate_window(state, &target, SERIAL_COUNTER.next_serial()))
}

pub(super) fn swap_toplevel_in_direction(
    state: &mut RuntimeState,
    direction: LayoutDirection,
) -> bool {
    let Some(focused) = focused_window(state) else {
        return false;
    };
    let Some(target) = state.frontend().layout_neighbor_window(&focused, direction) else {
        return false;
    };
    let changed = state.frontend_mut().swap_layout_windows(&focused, &target);
    if !changed {
        return false;
    }
    for window in [&focused, &target] {
        let geometry = state.frontend().window_geometry_target(window);
        queue_transient_window_placement(
            state,
            window,
            geometry,
            WindowPlacementPhase::End,
            WindowPlacementChange::Move,
        );
    }
    state.scene_sync.mark_dirty();
    true
}

/// Gives the keyboard to `landed_on`, the window the pointer has just landed
/// on in `output`, else to the topmost window of the output's visible
/// workspace. With neither, the window focused on another monitor lets go of
/// the keyboard, so typing does not go back to the monitor just left.
pub(super) fn focus_output(
    state: &mut RuntimeState,
    output: denial_core::topology::OutputId,
    landed_on: Option<Window>,
) -> bool {
    if let Some(window) = landed_on {
        if focused_window(state).as_ref() == Some(&window) {
            return true;
        }
        if activate_window(state, &window, SERIAL_COUNTER.next_serial()) {
            return true;
        }
    }
    let workspace = state.frontend().active_workspace(output);
    if let Ok(monitor_id) = i64::try_from(output.0)
        && activate_workspace_fallback(state, monitor_id, workspace)
    {
        return true;
    }
    if let Some(window) = focused_window(state) {
        release_window_focus(state, &window);
    }
    if focused_local_window(state).is_some() {
        state.frontend_mut().clear_local_flutter_focus();
    }
    false
}

/// Drop keyboard/activation focus only when `window` currently owns it.
///
/// Minimized clients remain mapped so Flutter can keep presenting their live
/// desktop widget. That makes clearing focus an explicit operation rather than
/// a side effect of unmapping the Wayland surface.
pub(super) fn release_window_focus(state: &mut RuntimeState, window: &Window) -> bool {
    if focused_window(state).as_ref() != Some(window) {
        return false;
    }

    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    let changed = window.set_activated(false);
    if let Some(managed) = ManagedWindow::new(window) {
        managed.prepare_activation(changed);
    }
    clear_keyboard_focus(state, &keyboard, SERIAL_COUNTER.next_serial());
    state.scene_sync.mark_dirty();
    true
}

fn focused_local_window(state: &RuntimeState) -> Option<u64> {
    state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.focused_local_flutter_window())
}

pub(super) fn focused_workspace_window(state: &RuntimeState) -> Option<(u64, i64)> {
    let frontend = state.wayland.as_ref()?;
    let window_id = frontend.focused_local_flutter_window().or_else(|| {
        let window = focused_window(state)?;
        let root = frontend.window_root_surface(&window)?;
        frontend.surface_id(&root)
    })?;
    let location = frontend.workspace_location(window_id)?;
    Some((window_id, i64::try_from(location.output.0).ok()?))
}

pub(super) fn queue_local_window_action(
    state: &mut RuntimeState,
    window_id: u64,
    action: WindowAction,
) {
    state
        .window_events
        .pending
        .push(PendingWindowEvent::Action(window_id, action));
    state.scene_sync.mark_dirty();
}

pub(super) fn toggle_always_on_top_focused_toplevel(state: &mut RuntimeState) -> bool {
    let local_window_id = focused_local_window(state);
    let client_window = local_window_id
        .is_none()
        .then(|| focused_window(state))
        .flatten();
    let window_id = local_window_id.or_else(|| {
        let frontend = state.wayland.as_ref()?;
        let root = frontend.window_root_surface(client_window.as_ref()?)?;
        frontend.surface_id(&root)
    });
    let Some(window_id) = window_id else {
        return false;
    };

    let frontend = state.frontend_mut();
    let pinned = !frontend.window_id_is_pinned(window_id);
    frontend.set_window_pinned(window_id, client_window.as_ref(), pinned, true);
    state.scene_sync.mark_dirty();
    true
}

pub(super) fn minimize_focused_toplevel(state: &mut RuntimeState) -> bool {
    if let Some(window_id) = focused_local_window(state) {
        return minimize_toplevel_by_id(state, window_id);
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    minimize_window(state, &window)
}

pub(super) fn minimize_all_toplevels(state: &mut RuntimeState) -> bool {
    let (local_window_ids, client_windows) = {
        let frontend = state.frontend();
        let local_window_ids = frontend
            .local_windows
            .iter()
            .filter(|window| frontend.window_is_on_active_workspace(window.id))
            .map(|window| window.id)
            .collect::<Vec<_>>();
        let client_windows = frontend
            .space
            .elements()
            .filter(|window| {
                ManagedWindow::new(window).is_some_and(|managed| !managed.facts().override_redirect)
                    && frontend.window_root_surface(window).is_some_and(|root| {
                        root.is_alive()
                            && !frontend.surface_is_minimized(&root.id())
                            && frontend
                                .surface_id(&root)
                                .is_some_and(|id| frontend.window_is_on_active_workspace(id))
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        (local_window_ids, client_windows)
    };

    let mut minimized = false;
    for window_id in local_window_ids {
        minimized |= minimize_toplevel_by_id(state, window_id);
    }
    for window in client_windows {
        minimized |= minimize_window(state, &window);
    }
    minimized
}

pub(super) fn minimize_toplevel_by_id(state: &mut RuntimeState, window_id: u64) -> bool {
    let local = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.is_local_flutter_window(window_id));
    if local {
        let frontend = state.frontend_mut();
        if frontend.focused_local_flutter_window() == Some(window_id) {
            frontend.clear_local_flutter_focus();
        }
        if !frontend.set_local_flutter_window_minimized(window_id, true) {
            return false;
        }
        queue_local_window_action(state, window_id, WindowAction::Minimize);
        return true;
    }
    let Some(window) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.window_for_id(window_id))
    else {
        return false;
    };
    minimize_window(state, &window)
}

fn minimize_window(state: &mut RuntimeState, window: &Window) -> bool {
    apply_managed_minimize(state, window, true)
}

pub(super) fn close_focused_toplevel(state: &mut RuntimeState) -> bool {
    if let Some(window_id) = focused_local_window(state) {
        return close_toplevel_by_id(state, window_id);
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    close_window(&window)
}

pub(super) fn close_toplevel_by_id(state: &mut RuntimeState, window_id: u64) -> bool {
    let local = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.is_local_flutter_window(window_id));
    if local {
        let removed = state.frontend_mut().remove_local_flutter_window(window_id);
        if removed {
            state.scene_sync.mark_dirty();
        }
        return removed;
    }
    let Some(window) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.window_for_id(window_id))
    else {
        return false;
    };
    close_window(&window)
}

fn close_window(window: &Window) -> bool {
    ManagedWindow::new(window).is_some_and(|window| window.close())
}

struct ShellGeometryTransition {
    target: Rectangle<i32, Logical>,
    action: WindowAction,
    arrange_layout: bool,
}

pub(super) fn toggle_scrolling_layout_maximize(state: &mut RuntimeState, window: &Window) -> bool {
    let presentation = state.frontend().managed_window_presentation(window);
    if !presentation.fullscreen && state.frontend().window_geometry_locked(window) {
        return true;
    }

    let maximized = {
        let frontend = state.frontend_mut();
        let Some(root) = frontend.window_root_surface(window) else {
            return false;
        };
        let surface_id = root.id();
        let maximized = presentation.fullscreen || !frontend.window_is_layout_maximized(window);
        let layout_maximized = frontend.window_is_layout_maximized(window);
        if layout_maximized != maximized && !frontend.set_layout_window_maximized(window, maximized)
        {
            return true;
        }
        if presentation.fullscreen {
            frontend.take_shell_presentation(&surface_id);
            frontend.clear_restore_geometry(&surface_id);
            clear_client_geometry_constraints(window);
        }
        frontend.arrange_layout_windows();
        maximized
    };
    queue_window_action_for_window(
        state,
        window,
        if maximized {
            WindowAction::Maximize
        } else {
            WindowAction::Restore
        },
    );
    state.scene_sync.mark_dirty();
    true
}

fn resolve_fixed_maximize_transition(
    frontend: &mut WaylandFrontend,
    window: &Window,
    client: ClientWindowState,
) -> Option<ShellGeometryTransition> {
    let root_surface = frontend.window_root_surface(window)?;
    let surface_id = root_surface.id();
    let shell_presentation = frontend.take_shell_presentation(&surface_id);
    let shell_transition = shell_presentation.map(|presentation| {
        if client.fullscreen
            && let ShellWindowPresentation::Maximized { normal_geometry } = presentation
        {
            ShellFixedMaximizeTransition::SelectMaximized {
                normal_geometry,
                existing_geometry: None,
            }
        } else {
            presentation.toggle_fixed_maximize()
        }
    });

    let transition = match shell_transition {
        Some(ShellFixedMaximizeTransition::RestoreNormal { geometry }) => {
            frontend.clear_restore_geometry(&surface_id);
            ShellGeometryTransition {
                target: bound_geometry_size(geometry),
                action: WindowAction::Restore,
                arrange_layout: frontend.window_is_layout_managed(window),
            }
        }
        Some(ShellFixedMaximizeTransition::SelectMaximized {
            normal_geometry,
            existing_geometry,
        }) => {
            let target = if let Some(existing_geometry) = existing_geometry {
                bound_geometry_size(existing_geometry)
            } else if let Some(target) = shell_maximized_geometry(frontend, window, normal_geometry)
            {
                target
            } else {
                if let Some(presentation) = shell_presentation {
                    frontend.set_shell_presentation(&surface_id, presentation);
                }
                return None;
            };
            frontend.set_shell_presentation(
                &surface_id,
                ShellWindowPresentation::Maximized { normal_geometry },
            );
            ShellGeometryTransition {
                target,
                action: WindowAction::Maximize,
                arrange_layout: false,
            }
        }
        None if client.fullscreen => {
            let normal_geometry = frontend
                .take_restore_geometry(&surface_id)
                .unwrap_or_else(|| frontend.window_geometry_target(window));
            let target = shell_maximized_geometry(frontend, window, normal_geometry)?;
            frontend.set_shell_presentation(
                &surface_id,
                ShellWindowPresentation::Maximized { normal_geometry },
            );
            ShellGeometryTransition {
                target,
                action: WindowAction::Maximize,
                arrange_layout: false,
            }
        }
        None if client.maximized => {
            let normal_geometry = frontend
                .take_restore_geometry(&surface_id)
                .unwrap_or_else(|| frontend.window_geometry_target(window));
            ShellGeometryTransition {
                target: bound_geometry_size(normal_geometry),
                action: WindowAction::Restore,
                arrange_layout: frontend.window_is_layout_managed(window),
            }
        }
        None => {
            let normal_geometry = bound_geometry_size(frontend.window_geometry_target(window));
            let target = shell_maximized_geometry(frontend, window, normal_geometry)?;
            frontend.set_shell_presentation(
                &surface_id,
                ShellWindowPresentation::Maximized { normal_geometry },
            );
            ShellGeometryTransition {
                target,
                action: WindowAction::Maximize,
                arrange_layout: false,
            }
        }
    };
    Some(transition)
}

/// Applies SUPER+W maximize. Scrolling layouts own maximize in their retained
/// node; fixed layouts own it in the window's shell presentation record.
pub(super) fn toggle_shell_maximize_focused_toplevel(state: &mut RuntimeState) -> bool {
    if let Some(window_id) = focused_local_window(state) {
        queue_local_window_action(state, window_id, WindowAction::ToggleMaximize);
        return true;
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    toggle_shell_maximize_window(state, &window)
}

/// Maximizes `window`, or restores it when it is maximized. The shortcut and
/// a place request by window id share this one transition.
pub(super) fn toggle_shell_maximize_window(state: &mut RuntimeState, window: &Window) -> bool {
    let window = window.clone();
    let client = ManagedWindow::new(&window)
        .map(|window| window.facts().client_state)
        .unwrap_or_default();

    let scrolling_maximize = state.frontend().window_is_scrolling_layout_managed(&window);
    if scrolling_maximize {
        return toggle_scrolling_layout_maximize(state, &window);
    }
    let frontend = state.frontend();
    let presentation = frontend.managed_window_presentation(&window);
    if !presentation.fullscreen && frontend.window_geometry_locked(&window) {
        return true;
    }

    let transition = resolve_fixed_maximize_transition(state.frontend_mut(), &window, client);
    let Some(transition) = transition else {
        return false;
    };
    let authority = if transition.action == WindowAction::Maximize {
        WindowGeometryAuthority::Shell
    } else {
        WindowGeometryAuthority::Pending
    };
    configure_shell_owned_geometry(state, &window, transition.target, authority);
    if transition.arrange_layout {
        state.frontend_mut().arrange_layout_windows();
    }
    state.frontend_mut().remember_window_placement(&window);
    // State-setting actions are deliberate here. If Flutter is still
    // reconciling a fresh window snapshot, an idempotent Restore/Maximize
    // cannot invert the shell state the compositor just applied.
    queue_window_action_for_window(state, &window, transition.action);
    state.scene_sync.mark_dirty();
    true
}

fn toggle_local_vertical_maximize(state: &mut RuntimeState, window_id: u64) -> bool {
    let (target, restore) = {
        let frontend = state.frontend_mut();
        let Some(current) = frontend.local_flutter_window_geometry(window_id) else {
            return false;
        };
        if let Some((y, height)) = frontend
            .window_record_mut(window_id)
            .and_then(|record| record.vertical_restore_geometry.take())
        {
            (
                WindowGeometry {
                    x: current.x,
                    y,
                    width: current.width,
                    height,
                },
                None,
            )
        } else {
            let current_rect = Rectangle::<i32, Logical>::new(
                Point::from((current.x.round() as i32, current.y.round() as i32)),
                Size::from((
                    current.width.round().max(1.0) as i32,
                    current.height.round().max(1.0) as i32,
                )),
            );
            let Some(output) = frontend
                .output_for_geometry(current_rect)
                .map(|entry| entry.output.clone())
            else {
                return false;
            };
            let Some(output_geometry) = frontend.space.output_geometry(&output) else {
                return false;
            };
            let work_area = frontend.maximize_work_area(Some(&output), output_geometry);
            (
                WindowGeometry {
                    x: current.x,
                    y: f64::from(work_area.loc.y),
                    width: current.width,
                    height: f64::from(work_area.size.h),
                },
                Some((current.y, current.height)),
            )
        }
    };

    let frontend = state.frontend_mut();
    frontend.set_local_flutter_window_global_geometry(window_id, target);
    if let Some(restore) = restore {
        frontend
            .window_registry
            .ensure(WindowId::new(window_id))
            .vertical_restore_geometry = Some(restore);
    }
    queue_local_flutter_window_placement(
        state,
        window_id,
        WindowPlacementPhase::End,
        WindowPlacementChange::Resize,
    );
    state.scene_sync.mark_dirty();
    true
}

fn toggle_client_vertical_maximize(state: &mut RuntimeState, window: &Window) -> bool {
    let client_fullscreen =
        ManagedWindow::new(window).is_some_and(|window| window.facts().client_state.fullscreen);
    let (target, restore) = {
        let frontend = state.frontend_mut();
        if client_fullscreen || frontend.window_geometry_locked(window) {
            return true;
        }
        let Some(root_surface) = frontend.window_root_surface(window) else {
            return false;
        };
        let surface_id = root_surface.id();
        let current = bound_geometry_size(frontend.window_geometry_target(window));
        if let Some((y, height)) = frontend
            .window_record_for_surface_mut(&surface_id)
            .and_then(|record| record.vertical_restore_geometry.take())
        {
            (
                Rectangle::new(
                    Point::from((current.loc.x, y as i32)),
                    Size::from((current.size.w, height as i32)),
                ),
                None,
            )
        } else {
            let Some(output) = frontend
                .output_for_geometry(current)
                .map(|entry| entry.output.clone())
            else {
                return false;
            };
            let Some(output_geometry) = frontend.space.output_geometry(&output) else {
                return false;
            };
            let frame = frontend.maximize_work_area(Some(&output), output_geometry);
            let content = shell_content_geometry(frame, frontend.frame_for(window));
            (
                Rectangle::new(
                    Point::from((current.loc.x, content.loc.y)),
                    Size::from((current.size.w, content.size.h)),
                ),
                Some((
                    surface_id,
                    (f64::from(current.loc.y), f64::from(current.size.h)),
                )),
            )
        }
    };

    clear_client_geometry_constraints(window);
    if let Some(window) = ManagedWindow::new(window) {
        window.prepare_shell_geometry(target);
    }
    let frontend = state.frontend_mut();
    let authority = if restore.is_some() {
        WindowGeometryAuthority::Shell
    } else {
        WindowGeometryAuthority::Pending
    };
    frontend.set_window_geometry_target_with_authority(window, target, authority);
    if let Some((surface_id, geometry)) = restore {
        if let Some(record) = frontend.ensure_window_record_for_surface(&surface_id) {
            record.vertical_restore_geometry = Some(geometry);
        }
    }
    queue_window_placement_for_monitor(
        state,
        window,
        target,
        target,
        WindowPlacementPhase::End,
        WindowPlacementChange::Resize,
    );
    state.scene_sync.mark_dirty();
    true
}

/// Toggles a work-area-height alignment while preserving the focused window's
/// current horizontal position and width.
pub(super) fn toggle_shell_vertical_maximize_focused_toplevel(state: &mut RuntimeState) -> bool {
    if let Some(window_id) = focused_local_window(state) {
        return toggle_local_vertical_maximize(state, window_id);
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    toggle_client_vertical_maximize(state, &window)
}

fn resolve_shell_fullscreen_exit(
    frontend: &mut WaylandFrontend,
    window: &Window,
    root: &WlSurface,
    current: Rectangle<i32, Logical>,
) -> Option<ShellGeometryTransition> {
    let surface_id = root.id();
    let shell_presentation = frontend.take_shell_presentation(&surface_id);
    let transition = match shell_presentation.and_then(ShellWindowPresentation::exit_fullscreen) {
        Some(ShellFullscreenExit::Normal { geometry }) => ShellGeometryTransition {
            target: bound_geometry_size(geometry),
            action: WindowAction::Restore,
            arrange_layout: frontend.window_is_layout_managed(window),
        },
        Some(ShellFullscreenExit::Maximized {
            normal_geometry,
            geometry,
            layout_owned,
        }) => {
            if layout_owned && frontend.window_is_scrolling_layout_managed(window) {
                frontend.set_layout_window_maximized(window, true);
                ShellGeometryTransition {
                    target: bound_geometry_size(geometry),
                    action: WindowAction::Maximize,
                    arrange_layout: true,
                }
            } else {
                let target = if layout_owned {
                    let Some(target) = shell_maximized_geometry(frontend, window, normal_geometry)
                    else {
                        if let Some(presentation) = shell_presentation {
                            frontend.set_shell_presentation(&surface_id, presentation);
                        }
                        return None;
                    };
                    target
                } else {
                    bound_geometry_size(geometry)
                };
                frontend.set_shell_presentation(
                    &surface_id,
                    ShellWindowPresentation::Maximized { normal_geometry },
                );
                ShellGeometryTransition {
                    target,
                    action: WindowAction::Maximize,
                    arrange_layout: false,
                }
            }
        }
        Some(ShellFullscreenExit::Area {
            normal_geometry,
            geometry,
            share,
        }) => {
            frontend.set_shell_presentation(
                &surface_id,
                ShellWindowPresentation::Area {
                    normal_geometry,
                    share,
                },
            );
            ShellGeometryTransition {
                target: bound_geometry_size(geometry),
                action: WindowAction::Restore,
                arrange_layout: false,
            }
        }
        None if let Some(ShellWindowPresentation::Maximized { normal_geometry }) =
            shell_presentation =>
        {
            let Some(target) = shell_maximized_geometry(frontend, window, normal_geometry) else {
                frontend.set_shell_presentation(
                    &surface_id,
                    ShellWindowPresentation::Maximized { normal_geometry },
                );
                return None;
            };
            frontend.set_shell_presentation(
                &surface_id,
                ShellWindowPresentation::Maximized { normal_geometry },
            );
            ShellGeometryTransition {
                target,
                action: WindowAction::Maximize,
                arrange_layout: false,
            }
        }
        None => {
            let target = frontend
                .take_restore_geometry(&surface_id)
                .unwrap_or(current);
            let layout_maximized = frontend.window_is_layout_maximized(window);
            ShellGeometryTransition {
                target: bound_geometry_size(target),
                action: if layout_maximized {
                    WindowAction::Maximize
                } else {
                    WindowAction::Restore
                },
                arrange_layout: frontend.window_is_layout_managed(window),
            }
        }
    };
    Some(transition)
}

fn resolve_shell_fullscreen_entry(
    frontend: &mut WaylandFrontend,
    window: &Window,
    root: &WlSurface,
    current: Rectangle<i32, Logical>,
    client: ClientWindowState,
    output: Option<Rectangle<i32, Logical>>,
) -> Option<ShellGeometryTransition> {
    let assigned_output = frontend
        .managed_layout_space(window)
        .map(|space| space.output);
    // A layout keeps a window on the output of its tile. Elsewhere a place
    // request may name the output; the shortcut takes the window's own.
    let target = assigned_output
        .and_then(|output| {
            frontend
                .outputs
                .iter()
                .find(|entry| entry.id == output)
                .map(|entry| entry.logical_geometry)
        })
        .or(output)
        .or_else(|| {
            frontend
                .output_for_geometry(current)
                .map(|entry| entry.logical_geometry)
        })?;

    let surface_id = root.id();
    let previous = frontend.take_shell_presentation(&surface_id).or_else(|| {
        client
            .maximized
            .then(|| ShellWindowPresentation::Maximized {
                normal_geometry: frontend
                    .take_restore_geometry(&surface_id)
                    .unwrap_or(current),
            })
    });
    let layout_normal_geometry = frontend.window_is_layout_maximized(window).then(|| {
        frontend
            .window_record_for_surface(&surface_id)
            .and_then(|record| record.layout_restore_geometry)
            .unwrap_or(current)
    });
    frontend.set_shell_presentation(
        &surface_id,
        ShellWindowPresentation::fullscreen(current, previous, layout_normal_geometry),
    );
    Some(ShellGeometryTransition {
        target,
        action: WindowAction::Fullscreen,
        arrange_layout: false,
    })
}

pub(super) fn toggle_shell_fullscreen_focused_toplevel(state: &mut RuntimeState) -> bool {
    if let Some(window_id) = focused_local_window(state) {
        queue_local_window_action(state, window_id, WindowAction::ToggleFullscreen);
        return true;
    }
    let Some(window) = focused_window(state) else {
        return false;
    };
    toggle_shell_fullscreen_window(state, &window, None)
}

/// Makes `window` fullscreen, or ends its fullscreen. `output` is the
/// output's rectangle a place request asked for; the shortcut passes none.
pub(super) fn toggle_shell_fullscreen_window(
    state: &mut RuntimeState,
    window: &Window,
    output: Option<Rectangle<i32, Logical>>,
) -> bool {
    let window = window.clone();
    let client = ManagedWindow::new(&window)
        .map(|window| window.facts().client_state)
        .unwrap_or_default();

    // SUPER+F is compositor-owned. Rust resolves one physical output and
    // applies the complete geometry before Flutter mirrors the state; the
    // multi-output Flutter canvas is never a fullscreen target.
    let initial = {
        let frontend = state.frontend();
        let root = frontend.window_root_surface(&window);
        root.map(|root| {
            (
                root,
                frontend.managed_window_presentation(&window),
                bound_geometry_size(frontend.window_geometry_target(&window)),
                frontend.exact_window_geometry(&window).is_some(),
            )
        })
    };
    let Some((root, presentation, current, exact_geometry)) = initial else {
        return false;
    };
    if !presentation.fullscreen && exact_geometry {
        return true;
    }

    let transition = {
        let frontend = state.frontend_mut();
        if presentation.fullscreen {
            resolve_shell_fullscreen_exit(frontend, &window, &root, current)
        } else {
            resolve_shell_fullscreen_entry(frontend, &window, &root, current, client, output)
        }
    };
    let Some(transition) = transition else {
        return false;
    };

    if transition.arrange_layout {
        clear_client_geometry_constraints(&window);
        state.frontend_mut().arrange_layout_windows();
    } else {
        // A share of the work area is kept as firmly as maximize is.
        let keeps_area = state
            .frontend()
            .window_record_for_surface(&root.id())
            .and_then(|record| record.shell_presentation)
            .is_some_and(|presentation| presentation.area_share().is_some());
        let authority = if keeps_area
            || matches!(
                transition.action,
                WindowAction::Fullscreen | WindowAction::Maximize
            ) {
            WindowGeometryAuthority::Shell
        } else {
            WindowGeometryAuthority::Pending
        };
        configure_shell_owned_geometry(state, &window, transition.target, authority);
    }
    state.frontend_mut().remember_window_placement(&window);
    queue_window_action_for_window(state, &window, transition.action);
    state.scene_sync.mark_dirty();
    true
}

/// A protocol client request after XDG/Xwayland callback admission.
///
/// The optional output resource is meaningful only to XDG fullscreen's wire
/// acknowledgement. Output selection, geometry ownership, layout interaction,
/// and Flutter publication are otherwise identical for every managed window.
pub(super) enum ManagedClientStateRequest {
    Maximize,
    Unmaximize,
    Fullscreen(Option<wl_output::WlOutput>),
    Unfullscreen,
}

impl ManagedClientStateRequest {
    fn kind(&self) -> ClientStateRequestKind {
        match self {
            Self::Maximize => ClientStateRequestKind::Maximize,
            Self::Unmaximize => ClientStateRequestKind::Unmaximize,
            Self::Fullscreen(_) => ClientStateRequestKind::Fullscreen,
            Self::Unfullscreen => ClientStateRequestKind::Unfullscreen,
        }
    }

    fn fullscreen_output(&self) -> Option<&wl_output::WlOutput> {
        match self {
            Self::Fullscreen(output) => output.as_ref(),
            Self::Maximize | Self::Unmaximize | Self::Unfullscreen => None,
        }
    }
}

fn request_enters_client_state(kind: ClientStateRequestKind) -> bool {
    matches!(
        kind,
        ClientStateRequestKind::Maximize | ClientStateRequestKind::Fullscreen
    )
}

fn client_state_unconstrained_after(
    kind: ClientStateRequestKind,
    before: ClientWindowState,
) -> bool {
    match kind {
        ClientStateRequestKind::Unmaximize => !before.fullscreen,
        ClientStateRequestKind::Unfullscreen => !before.maximized,
        ClientStateRequestKind::Maximize | ClientStateRequestKind::Fullscreen => false,
    }
}

fn resolve_entering_client_state_target(
    state: &mut RuntimeState,
    window: &Window,
    request: &ManagedClientStateRequest,
    kind: ClientStateRequestKind,
    current: Rectangle<i32, Logical>,
    scrolling_layout_maximize: bool,
) -> Option<(Rectangle<i32, Logical>, Option<wl_output::WlOutput>)> {
    let requested_output_resource = request.fullscreen_output();
    let (output, monitor, fullscreen_output) = {
        let frontend = state.frontend();
        let requested_output = requested_output_resource
            .and_then(Output::from_resource)
            .filter(|candidate| {
                frontend
                    .outputs
                    .iter()
                    .any(|entry| entry.output == *candidate)
            });
        let fullscreen_output = requested_output
            .as_ref()
            .and_then(|_| requested_output_resource.cloned());
        let output = requested_output
            .or_else(|| {
                frontend.managed_layout_space(window).and_then(|space| {
                    frontend
                        .outputs
                        .iter()
                        .find(|entry| entry.id == space.output)
                        .map(|entry| entry.output.clone())
                })
            })
            .or_else(|| {
                frontend
                    .output_for_geometry(current)
                    .map(|entry| entry.output.clone())
            })?;
        let monitor = frontend.space.output_geometry(&output)?;
        (output, monitor, fullscreen_output)
    };

    if kind == ClientStateRequestKind::Fullscreen {
        return Some((monitor, fullscreen_output));
    }

    debug_assert_eq!(kind, ClientStateRequestKind::Maximize);
    if scrolling_layout_maximize
        && let Some(target) = state.frontend_mut().layout_target_for_window(window)
    {
        return Some((target, fullscreen_output));
    }

    let frontend = state.frontend();
    let target = shell_content_geometry(
        frontend.maximize_work_area(Some(&output), monitor),
        frontend.maximized_frame_for(window),
    );
    Some((target, fullscreen_output))
}

pub(super) fn store_client_restore_geometry(
    state: &mut RuntimeState,
    root: &WlSurface,
    current: Rectangle<i32, Logical>,
) {
    let restore = bound_geometry_size(current);
    let frontend = state.frontend_mut();
    if let Some(record) = frontend.ensure_window_record_for_surface(&root.id())
        && record.restore_geometry.is_none()
    {
        record.restore_geometry = Some(restore);
    }
}

fn apply_client_state_geometry(
    state: &mut RuntimeState,
    window: &Window,
    target: Option<Rectangle<i32, Logical>>,
    restore: Option<Rectangle<i32, Logical>>,
    unconstrained_after: bool,
) {
    if let Some(target) = target {
        state
            .frontend_mut()
            .set_window_geometry_target_with_authority(
                window,
                target,
                WindowGeometryAuthority::ClientState,
            );
        // State entry has already happened in Rust. This packet describes the
        // current rectangle, not the normal rectangle retained for state exit.
        queue_client_window_placement_for_monitor(
            state,
            window,
            target,
            target,
            WindowPlacementPhase::End,
            WindowPlacementChange::Resize,
        );
        return;
    }
    if !unconstrained_after {
        return;
    }

    let layout_managed = state.frontend().window_is_layout_managed(window);
    if layout_managed {
        state.frontend_mut().arrange_layout_windows();
    } else if let Some(restore) = restore {
        state
            .frontend_mut()
            .set_window_geometry_target(window, restore);
    } else {
        let frontend = state.frontend_mut();
        frontend.defer_client_sized_window_placement(window);
        frontend.clear_window_geometry_intent(window);
    }
}

fn publish_client_state_to_shell(state: &mut RuntimeState, window: &Window) {
    let presentation = state.frontend().managed_window_presentation(window);
    let action = if presentation.fullscreen {
        WindowAction::Fullscreen
    } else if presentation.maximized {
        WindowAction::Maximize
    } else {
        WindowAction::Restore
    };
    queue_window_action_for_window(state, window, action);
}

/// Applies one client state request through Denial's managed-window path.
///
/// XDG state/configure serials and X11 EWMH setters remain terminal protocol
/// handshakes. They do not own any shell policy beyond this function.
pub(super) fn apply_managed_client_state_request(
    state: &mut RuntimeState,
    window: &Window,
    request: ManagedClientStateRequest,
) -> bool {
    {
        let fullscreen = match request {
            ManagedClientStateRequest::Fullscreen(_) => Some(true),
            ManagedClientStateRequest::Unfullscreen => Some(false),
            _ => None,
        };
        if let Some(fullscreen) = fullscreen
            && state
                .frontend_mut()
                .set_mobile_fullscreen(window, fullscreen)
        {
            state.scene_sync.mark_dirty();
            return true;
        }
    }

    if let Some(exact) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.exact_window_geometry(window))
    {
        configure_shell_owned_geometry(state, window, exact, WindowGeometryAuthority::Exact);
        state.scene_sync.mark_dirty();
        return true;
    }

    let scrolling_layout_maximize =
        matches!(
            request,
            ManagedClientStateRequest::Maximize | ManagedClientStateRequest::Unmaximize
        ) && state.frontend().window_is_scrolling_layout_managed(window);
    if scrolling_layout_maximize {
        let maximized = matches!(request, ManagedClientStateRequest::Maximize);
        state
            .frontend_mut()
            .set_layout_window_maximized(window, maximized);
    } else if matches!(request, ManagedClientStateRequest::Maximize)
        && state.frontend().window_is_layout_managed(window)
    {
        // Fixed managed layouts continue rejecting client maximize rather
        // than letting a screen-sized overlay obscure their remaining tiles.
        state.frontend_mut().arrange_layout_windows();
        state.scene_sync.mark_dirty();
        return true;
    }

    let root = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.window_root_surface(window));
    let Some(root) = root else {
        return false;
    };
    state
        .frontend_mut()
        .mark_client_geometry_state_request(&root);

    if state.frontend().window_shell_fullscreen_locked(window) {
        // Shell fullscreen is the geometry authority. Reject client attempts
        // to replace it and reassert the one retained target for both protocols.
        let target = state.frontend().window_geometry_target(window);
        configure_shell_owned_geometry(state, window, target, WindowGeometryAuthority::Shell);
        state.scene_sync.mark_dirty();
        return true;
    }

    let Some(managed) = ManagedWindow::new(window) else {
        return false;
    };
    let before = managed.facts().client_state;
    let kind = request.kind();
    let entering = request_enters_client_state(kind);
    let unconstrained_after = client_state_unconstrained_after(kind, before);
    let current = state.frontend().window_geometry_target(window);
    let (target, fullscreen_output) = if entering {
        let Some((target, fullscreen_output)) = resolve_entering_client_state_target(
            state,
            window,
            &request,
            kind,
            current,
            scrolling_layout_maximize,
        ) else {
            return false;
        };
        (Some(target), fullscreen_output)
    } else {
        (None, None)
    };

    if !before.fullscreen
        && !before.maximized
        && entering
        && managed.can_store_client_restore()
        && current.size.w > 0
        && current.size.h > 0
    {
        store_client_restore_geometry(state, &root, current);
    }
    let restore = if !entering && unconstrained_after {
        state
            .frontend_mut()
            .take_restore_geometry(&root.id())
            .map(bound_geometry_size)
    } else {
        None
    };

    let target_size = target.or(restore).map(|geometry| geometry.size);
    if !managed.prepare_client_state_request(kind, target_size, fullscreen_output) {
        return false;
    }

    apply_client_state_geometry(state, window, target, restore, unconstrained_after);
    if scrolling_layout_maximize {
        state.frontend_mut().arrange_layout_windows();
    }
    publish_client_state_to_shell(state, window);
    state.scene_sync.mark_dirty();
    true
}

/// Common admission gate for protocol-initiated resize grabs.
pub(super) fn managed_client_grab_allowed(state: &RuntimeState, window: &Window) -> bool {
    let Some(facts) = ManagedWindow::new(window).map(|window| window.facts()) else {
        return false;
    };
    if facts.override_redirect
        || facts.client_state.fullscreen
        || facts.client_state.maximized
        || state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_is_layout_managed(window))
    {
        return false;
    }
    if state.wayland.as_ref().is_some_and(|frontend| {
        frontend.window_shell_fullscreen_locked(window)
            || frontend.exact_window_geometry(window).is_some()
    }) {
        return false;
    }
    true
}

/// Admission gate for protocol-initiated floating move grabs. Unlike resize, a
/// maximized floating client may begin a move grab; moving past the drag
/// threshold unmaximizes and anchors it under the pointer.
pub(super) fn managed_client_move_grab_allowed(state: &RuntimeState, window: &Window) -> bool {
    let Some(facts) = ManagedWindow::new(window).map(|window| window.facts()) else {
        return false;
    };
    if facts.override_redirect
        || facts.client_state.fullscreen
        || state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.window_is_layout_managed(window))
    {
        return false;
    }
    if state.wayland.as_ref().is_some_and(|frontend| {
        frontend.window_shell_fullscreen_locked(window)
            || frontend.exact_window_geometry(window).is_some()
    }) {
        return false;
    }
    true
}

/// Returns the free-size restore target when dragging `window` should wait for
/// the drag threshold before releasing a snapped or maximized presentation.
pub(crate) fn deferred_move_restore(
    frontend: &WaylandFrontend,
    window: &Window,
) -> Option<DeferredMoveRestore> {
    if frontend.window_is_layout_managed(window) {
        return None;
    }
    let presentation = frontend.managed_window_presentation(window);
    if presentation.fullscreen {
        return None;
    }
    match frontend.window_shell_presentation(window) {
        Some(ShellWindowPresentation::Maximized { normal_geometry }) => Some(DeferredMoveRestore {
            normal_size: bound_geometry_size(normal_geometry).size,
            was_maximized: true,
        }),
        Some(ShellWindowPresentation::Area {
            normal_geometry, ..
        }) => Some(DeferredMoveRestore {
            normal_size: bound_geometry_size(normal_geometry).size,
            was_maximized: false,
        }),
        Some(ShellWindowPresentation::Fullscreen { .. }) => None,
        None if presentation.maximized => {
            let root = frontend.window_root_surface(window);
            let normal_size = root
                .as_ref()
                .and_then(|surface| frontend.window_record_for_surface(&surface.id()))
                .and_then(|record| record.restore_geometry)
                .map(|geometry| bound_geometry_size(geometry).size)
                .unwrap_or_else(|| bound_geometry_size(frontend.window_geometry_target(window)).size);
            Some(DeferredMoveRestore {
                normal_size,
                was_maximized: true,
            })
        }
        None => None,
    }
}

pub(crate) fn window_accepts_deferred_move_grab(
    frontend: &WaylandFrontend,
    window: &Window,
) -> bool {
    ManagedWindow::new(window).is_some_and(|managed| {
        let facts = managed.facts();
        !facts.override_redirect
            && !facts.client_state.fullscreen
            && !frontend.window_shell_fullscreen_locked(window)
            && !frontend.window_is_layout_managed(window)
    })
}

/// Releases a snapped or maximized window when an interactive move crosses the
/// drag threshold, anchoring its restored free size under the pointer.
pub(crate) fn release_window_for_move_drag(
    state: &mut RuntimeState,
    window: &Window,
    restore: DeferredMoveRestore,
    pointer_current: Point<f64, Logical>,
) -> Rectangle<i32, Logical> {
    let restored = {
        let frontend = state.frontend();
        let current_content = frontend.window_geometry_target(window);
        let current_margins = if restore.was_maximized {
            frontend.maximized_frame_for(window)
        } else {
            frontend.frame_for(window)
        };
        let normal_margins = frontend.frame_for(window);
        let (minimum, maximum) = frontend.window_size_constraints(window);
        let restored_size = configured_window_size(restore.normal_size, minimum, maximum, false);
        centered_restored_content_geometry(
            current_content,
            current_margins,
            normal_margins,
            restored_size,
            pointer_current,
        )
    };
    if let Some(root) = state.frontend().window_root_surface(window) {
        let frontend = state.frontend_mut();
        let surface_id = root.id();
        frontend.take_shell_presentation(&surface_id);
        frontend.clear_restore_geometry(&surface_id);
    }
    configure_shell_owned_geometry(state, window, restored, WindowGeometryAuthority::Pending);
    if restore.was_maximized {
        queue_window_action_for_window(state, window, WindowAction::Restore);
    }
    restored
}

/// Ends the drag of a window centered on the pointer: one let go with its
/// title bar above the work area of the pointer's output moves down to show
/// it. Returns where the window rests.
pub(crate) fn rest_window_below_top_edge(
    state: &mut RuntimeState,
    window: &Window,
    current: Rectangle<i32, Logical>,
    pointer: Point<f64, Logical>,
) -> Rectangle<i32, Logical> {
    let frontend = state.frontend_mut();
    let at_pointer = Rectangle::new(pointer.to_i32_floor(), (1, 1).into());
    let Some(work_area) = frontend
        .output_for_geometry(at_pointer)
        .map(|entry| frontend.maximize_work_area(Some(&entry.output), entry.logical_geometry))
    else {
        return current;
    };
    let resting = resting_below_top_edge(current, frontend.frame_for(window).top, work_area.loc.y);
    if resting != current {
        frontend.set_window_geometry_target(window, resting);
    }
    resting
}

pub(super) fn apply_managed_minimize(
    state: &mut RuntimeState,
    window: &Window,
    minimized: bool,
) -> bool {
    let Some(managed) = ManagedWindow::new(window) else {
        return false;
    };
    let Some((root, covered)) = state.wayland.as_ref().and_then(|frontend| {
        Some((
            frontend.window_root_surface(window)?,
            frontend.window_covered(window),
        ))
    }) else {
        return false;
    };
    managed.prepare_minimized(minimized, covered);
    state
        .frontend_mut()
        .set_surface_minimized(root.id(), minimized);
    if minimized {
        state
            .frontend_mut()
            .remove_window_from_layout(window, false);
        release_window_focus(state, window);
        queue_window_action_for_window(state, window, WindowAction::Minimize);
    } else {
        state.frontend_mut().reconcile_window_layout(window);
        queue_window_action_for_window(state, window, WindowAction::Restore);
    }
    state.scene_sync.mark_dirty();
    true
}

/// Finalize the window side of a committed output-membership change.
///
/// KMS calls this only after retired CRTCs are dark and after replacement
/// Flutter startup can no longer fail. Keeping it separate from
/// `update_topology` also leaves rollback free to restore the untouched layout
/// trees when publication or engine startup fails.
pub(crate) fn finalize_topology_window_reconciliation(
    state: &mut RuntimeState,
    reconciliation: super::topology::TopologyWindowReconciliation,
) {
    for (window_id, output) in reconciliation.windows_to_return {
        if let Ok(monitor_id) = i64::try_from(output.0) {
            move_window_between_phone_and_desk(state, window_id, monitor_id, false);
        }
    }
    if !reconciliation.layout_membership_changed {
        return;
    }

    let mut changed = false;
    for window_id in reconciliation.windows_to_minimize {
        let local = state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.is_local_flutter_window(window_id));
        if local {
            let frontend = state.frontend_mut();
            if frontend.focused_local_flutter_window() == Some(window_id) {
                frontend.clear_local_flutter_focus();
            }
            changed |= frontend.set_local_flutter_window_minimized(window_id, true);
            continue;
        }

        let Some(window) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_for_id(window_id))
        else {
            continue;
        };
        let Some(root) = state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_root_surface(&window))
        else {
            continue;
        };
        if let Some(managed) = ManagedWindow::new(&window) {
            managed.prepare_suspended(true);
        }
        let frontend = state.frontend_mut();
        changed |= frontend.set_surface_minimized(root.id(), true);
        changed |= frontend.detach_window_from_layout(&window, false);
        release_window_focus(state, &window);
    }

    changed |= state
        .wayland
        .as_mut()
        .is_some_and(WaylandFrontend::arrange_layout_windows);
    if changed {
        state.scene_sync.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::{Logical, Point, Rectangle, Size};

    use super::{
        ClientWindowState, ShellFrame, ShellFrames, authoritative_geometry_rejects_configure,
        configured_window_size, echoes_client_state_geometry, shell_content_geometry,
        shell_frame_geometry,
    };

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((width, height)))
    }

    #[test]
    fn managed_layout_accepts_shell_fullscreen_geometry() {
        let tile = rect(10, 10, 940, 1040);
        let fullscreen = rect(0, 0, 1920, 1080);

        assert!(authoritative_geometry_rejects_configure(
            true, tile, fullscreen
        ));
        assert!(!authoritative_geometry_rejects_configure(true, tile, tile));
        assert!(!authoritative_geometry_rejects_configure(
            false, tile, fullscreen
        ));
    }

    #[test]
    fn a_shell_echo_keeps_the_client_state_and_a_move_ends_it() {
        let granted = rect(0, 33, 1508, 975);
        let moved = rect(40, 33, 1508, 975);
        let normal = ClientWindowState::default();
        let maximized = ClientWindowState {
            maximized: true,
            ..normal
        };
        let fullscreen = ClientWindowState {
            fullscreen: true,
            ..normal
        };

        for client in [maximized, fullscreen] {
            assert!(echoes_client_state_geometry(client, granted, granted));
            assert!(!echoes_client_state_geometry(client, granted, moved));
        }
        assert!(!echoes_client_state_geometry(normal, granted, granted));
    }

    #[test]
    fn shell_fullscreen_overrides_fixed_client_size_hints() {
        let maximized = Size::<i32, Logical>::from((2542, 1397));
        let fullscreen = Size::<i32, Logical>::from((2560, 1440));

        assert_eq!(
            configured_window_size(fullscreen, maximized, maximized, false),
            maximized,
        );
        assert_eq!(
            configured_window_size(fullscreen, maximized, maximized, true),
            fullscreen,
        );
    }

    #[test]
    fn managed_layout_overrides_fixed_client_size_hints() {
        let client_fixed = Size::<i32, Logical>::from((2280, 1397));
        let tile = Size::<i32, Logical>::from((1265, 1397));

        assert_eq!(
            configured_window_size(tile, client_fixed, client_fixed, false),
            client_fixed,
        );
        assert_eq!(
            configured_window_size(tile, client_fixed, client_fixed, true),
            tile,
        );
    }

    #[test]
    fn managed_layout_maximize_reserves_the_shell_frame() {
        let frame = rect(8, 40, 1904, 1032);
        let frames = ShellFrames {
            normal: ShellFrame::uniform(1),
            maximized: None,
        };
        let content = |shell_draws_frame, managed_layout| {
            shell_content_geometry(
                frame,
                frames.maximized_window(shell_draws_frame, managed_layout),
            )
        };

        assert_eq!(content(true, true), rect(9, 41, 1902, 1030));
        assert_eq!(content(true, false), frame);
        assert_eq!(content(false, true), frame);
    }

    #[test]
    fn a_declared_frame_is_the_only_difference_between_frame_and_content() {
        let title_bar = ShellFrame {
            left: 1,
            top: 32,
            right: 1,
            bottom: 1,
        };
        let frame = rect(100, 50, 802, 633);
        let content = shell_content_geometry(frame, title_bar);

        assert_eq!(content, rect(101, 82, 800, 600));
        assert_eq!(shell_frame_geometry(content, title_bar), frame);
        // A frame that cannot hold its own edges is all content.
        assert_eq!(
            shell_content_geometry(rect(0, 0, 2, 20), title_bar),
            rect(0, 0, 2, 20),
        );
    }

    #[test]
    fn a_declared_maximized_frame_applies_in_every_layout() {
        let title_bar_only = ShellFrame {
            top: 32,
            ..ShellFrame::NONE
        };
        let frames = ShellFrames {
            normal: ShellFrame::uniform(1),
            maximized: Some(title_bar_only),
        };

        assert_eq!(frames.maximized_window(true, false), title_bar_only);
        assert_eq!(frames.maximized_window(true, true), title_bar_only);
        assert_eq!(frames.maximized_window(false, true), ShellFrame::NONE);
    }

    #[test]
    fn a_client_title_bar_takes_only_the_frames_title_bar_away() {
        let frames = ShellFrames {
            normal: ShellFrame {
                left: 1,
                top: 40,
                right: 1,
                bottom: 1,
            },
            maximized: Some(ShellFrame {
                top: 40,
                ..ShellFrame::NONE
            }),
        };

        let titleless = frames.without_title_bar();
        assert_eq!(titleless.normal, ShellFrame::uniform(1));
        assert_eq!(titleless.maximized, Some(ShellFrame::NONE));
        // A frame without a title bar keeps all it has.
        let plain = ShellFrames {
            normal: ShellFrame::uniform(1),
            maximized: None,
        };
        assert_eq!(plain.without_title_bar(), plain);
    }

    #[test]
    fn frame_from_facts_combines_decoration_and_title_bar_flags() {
        let frames = ShellFrames {
            normal: ShellFrame {
                left: 1,
                top: 40,
                right: 1,
                bottom: 1,
            },
            maximized: Some(ShellFrame {
                top: 40,
                ..ShellFrame::NONE
            }),
        };
        let make_facts = |server_side_decorated, client_title_bar| super::ManagedWindowFacts {
            client_state: super::ClientWindowState::default(),
            server_side_decorated,
            client_title_bar,
            auxiliary: false,
            override_redirect: false,
            minimum_size: Size::from((0, 0)),
            maximum_size: Size::from((0, 0)),
            x11: false,
            protocol_window_id: None,
            transient_parent_id: None,
            opacity: 1.0,
        };

        let decorated = make_facts(true, false);
        assert_eq!(frames.frame_from_facts(&decorated, false, false), frames.normal);
        assert_eq!(
            frames.frame_from_facts(&decorated, true, false),
            frames.maximized.unwrap()
        );

        let client_bar = make_facts(true, true);
        assert_eq!(
            frames.frame_from_facts(&client_bar, false, false),
            ShellFrame::uniform(1)
        );
        assert_eq!(
            frames.frame_from_facts(&client_bar, true, false),
            ShellFrame::NONE
        );

        let undecorated = make_facts(false, false);
        assert_eq!(
            frames.frame_from_facts(&undecorated, false, true),
            ShellFrame::NONE
        );
        assert_eq!(
            frames.frame_from_facts(&undecorated, true, true),
            ShellFrame::NONE
        );
    }
}
