//! `zwlr_foreign_toplevel_management_v1` (v3) protocol state and synchronization.
//!
//! Advertises mapped managed toplevels (Wayland XDG and non-override-redirect
//! XWayland windows) to unsandboxed clients such as taskbars, docks, and
//! wallpaper watchers (`waywallen-layer-shell`).
//!
//! Workspace visibility follows Sway's model: when workspaces are enabled, a
//! non-pinned, non-minimized window on an inactive workspace has no entered
//! outputs (`output_leave` when hidden, `output_enter` when its workspace
//! becomes active again), so watchers that do not know about workspaces still
//! account for per-output window occupancy accurately.

use std::collections::HashMap;

use denial_core::topology::OutputId;
use smithay::desktop::Window;
use smithay::input::Seat;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, State as ForeignState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use smithay::utils::{Logical, Rectangle, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;

use super::managed_window::ManagedWindow;
use super::security_context::is_unsandboxed_client;
use super::window_management::{
    activate_window, apply_managed_minimize, switch_monitor_workspace,
    toggle_shell_fullscreen_window, toggle_shell_maximize_window,
};
use super::{RuntimeState, WaylandFrontend, WaylandOutput};

const MANAGER_VERSION: u32 = 3;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ForeignToplevelStates {
    pub(super) maximized: bool,
    pub(super) minimized: bool,
    pub(super) activated: bool,
    pub(super) fullscreen: bool,
}

impl ForeignToplevelStates {
    pub(super) fn encode(self, version: u32) -> Vec<u8> {
        let mut states = Vec::with_capacity(4 * std::mem::size_of::<u32>());
        let mut push = |state: ForeignState| {
            states.extend_from_slice(&(state as u32).to_ne_bytes());
        };
        if self.maximized {
            push(ForeignState::Maximized);
        }
        if self.minimized {
            push(ForeignState::Minimized);
        }
        if self.activated {
            push(ForeignState::Activated);
        }
        if self.fullscreen && version >= 2 {
            push(ForeignState::Fullscreen);
        }
        states
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ForeignToplevelSnapshot {
    title: String,
    app_id: String,
    states: ForeignToplevelStates,
    outputs: Vec<OutputId>,
    parent: Option<ObjectId>,
}

struct ForeignToplevelHandleEntry {
    handle: ZwlrForeignToplevelHandleV1,
    manager_id: ObjectId,
    entered_outputs: Vec<WlOutput>,
}

struct ManagedForeignToplevel {
    order: u64,
    surface: Weak<WlSurface>,
    snapshot: ForeignToplevelSnapshot,
    handles: Vec<ForeignToplevelHandleEntry>,
}

pub(super) struct ForeignToplevelHandleUserData {
    root: ObjectId,
}

pub(super) struct ForeignToplevelManagement {
    _global: GlobalId,
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    toplevels: HashMap<ObjectId, ManagedForeignToplevel>,
    next_order: u64,
}

impl ForeignToplevelManagement {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<RuntimeState, ZwlrForeignToplevelManagerV1, _>(
                MANAGER_VERSION,
                (),
            ),
            managers: Vec::new(),
            toplevels: HashMap::new(),
            next_order: 1,
        }
    }

    fn has_clients(&self) -> bool {
        !self.managers.is_empty()
            || self
                .toplevels
                .values()
                .any(|entry| !entry.handles.is_empty())
    }
}

fn send_output_membership_diff(
    handle: &ZwlrForeignToplevelHandleV1,
    entered_outputs: &mut Vec<WlOutput>,
    desired_outputs: &[OutputId],
    outputs: &[WaylandOutput],
    client: &Client,
) -> bool {
    let mut changed = false;
    entered_outputs.retain(|wl_output| {
        if !wl_output.is_alive() {
            return false;
        }
        let still_entered = Output::from_resource(wl_output).is_some_and(|output| {
            outputs
                .iter()
                .any(|entry| entry.output == output && desired_outputs.contains(&entry.id))
        });
        if !still_entered {
            handle.output_leave(wl_output);
            changed = true;
            return false;
        }
        true
    });

    for &output_id in desired_outputs {
        let Some(entry) = outputs.iter().find(|entry| entry.id == output_id) else {
            continue;
        };
        for wl_output in entry.output.client_outputs(client) {
            if !wl_output.is_alive() {
                continue;
            }
            if !entered_outputs
                .iter()
                .any(|existing| existing.id() == wl_output.id())
            {
                handle.output_enter(&wl_output);
                entered_outputs.push(wl_output);
                changed = true;
            }
        }
    }
    changed
}

fn resolve_visible_outputs(
    minimized: bool,
    pinned: bool,
    workspaces_enabled: bool,
    minimized_output: Option<OutputId>,
    layout_space: Option<(OutputId, u8)>,
    workspace_location: Option<(OutputId, u8)>,
    geometry_output: Option<OutputId>,
    is_connected: impl Fn(OutputId) -> bool,
    active_workspace: impl Fn(OutputId) -> u8,
) -> Vec<OutputId> {
    if minimized {
        let output = minimized_output
            .filter(|&output| is_connected(output))
            .or_else(|| geometry_output.filter(|&output| is_connected(output)));
        return output.into_iter().collect();
    }

    if let Some((output, workspace)) = layout_space {
        if !is_connected(output) {
            return Vec::new();
        }
        if workspaces_enabled && !pinned && workspace != active_workspace(output) {
            return Vec::new();
        }
        return vec![output];
    }

    if let Some((output, workspace)) = workspace_location {
        if !is_connected(output) {
            return Vec::new();
        }
        if workspaces_enabled && !pinned && workspace != active_workspace(output) {
            return Vec::new();
        }
        return vec![output];
    }

    geometry_output
        .filter(|&output| is_connected(output))
        .into_iter()
        .collect()
}

impl WaylandFrontend {
    fn active_foreign_toplevel_root(&self) -> Option<ObjectId> {
        self.seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .as_ref()
            .and_then(|focus| focus.wl_surface())
            .and_then(|surface| self.owning_toplevel_surface(&surface))
            .filter(|surface| !self.surface_is_minimized(&surface.id()))
            .map(|surface| surface.id())
    }

    fn foreign_toplevel_outputs(
        &self,
        window: &Window,
        root_id: &ObjectId,
        minimized: bool,
    ) -> Vec<OutputId> {
        let minimized_output = self
            .window_record_for_surface(root_id)
            .and_then(|record| record.minimized_output);
        let layout_space = self
            .managed_layout_space(window)
            .map(|space| (space.output, space.workspace));
        let workspace_location = self
            .window_record_for_surface(root_id)
            .and_then(|record| record.workspace)
            .map(|location| (location.output, location.workspace));
        let geometry_output = self
            .output_for_geometry(self.window_geometry_target(window))
            .map(|entry| entry.id);
        resolve_visible_outputs(
            minimized,
            self.window_is_pinned(window),
            self.workspaces_enabled,
            minimized_output,
            layout_space,
            workspace_location,
            geometry_output,
            |output| self.outputs.iter().any(|entry| entry.id == output),
            |output| self.active_workspace(output),
        )
    }

    fn snapshot_foreign_toplevel(
        &self,
        window: &Window,
        root_id: &ObjectId,
        active_root: Option<&ObjectId>,
    ) -> ForeignToplevelSnapshot {
        let (title, app_id) = ManagedWindow::new(window)
            .map(|managed| managed.metadata())
            .unwrap_or_default();
        let minimized = self.surface_is_minimized(root_id);
        let presentation = self.managed_window_presentation(window);
        let states = ForeignToplevelStates {
            maximized: presentation.maximized,
            minimized,
            activated: !minimized && active_root == Some(root_id),
            fullscreen: presentation.fullscreen,
        };
        let outputs = self.foreign_toplevel_outputs(window, root_id, minimized);
        let parent = self
            .transient_parent_window(window)
            .and_then(|parent| self.window_root_surface(&parent))
            .map(|surface| surface.id())
            .filter(|parent_id| {
                parent_id != root_id
                    && self
                        .foreign_toplevel_management
                        .toplevels
                        .contains_key(parent_id)
            });
        ForeignToplevelSnapshot {
            title,
            app_id,
            states,
            outputs,
            parent,
        }
    }

    fn find_parent_handle(
        toplevels: &HashMap<ObjectId, ManagedForeignToplevel>,
        parent_root: Option<&ObjectId>,
        manager_id: &ObjectId,
    ) -> Option<ZwlrForeignToplevelHandleV1> {
        let parent_root = parent_root?;
        toplevels.get(parent_root)?.handles.iter().find_map(|entry| {
            (entry.manager_id == *manager_id && entry.handle.is_alive())
                .then(|| entry.handle.clone())
        })
    }

    pub(super) fn announce_wlr_foreign_toplevel(&mut self, window: &Window, surface: &WlSurface) {
        let root_id = surface.id();
        if self
            .foreign_toplevel_management
            .toplevels
            .contains_key(&root_id)
        {
            self.sync_foreign_toplevel_management();
            return;
        }

        let active_root = self.active_foreign_toplevel_root();
        let snapshot = self.snapshot_foreign_toplevel(window, &root_id, active_root.as_ref());
        let order = self.foreign_toplevel_management.next_order;
        self.foreign_toplevel_management.next_order = order.wrapping_add(1);

        let mut handles = Vec::new();
        self.foreign_toplevel_management
            .managers
            .retain(|manager| manager.is_alive());
        for manager in &self.foreign_toplevel_management.managers {
            let Ok(client) = self.display_handle.get_client(manager.id()) else {
                continue;
            };
            let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, RuntimeState>(
                &self.display_handle,
                manager.version(),
                ForeignToplevelHandleUserData {
                    root: root_id.clone(),
                },
            ) else {
                continue;
            };
            manager.toplevel(&handle);
            handle.title(snapshot.title.clone());
            handle.app_id(snapshot.app_id.clone());
            let mut entered_outputs = Vec::new();
            send_output_membership_diff(
                &handle,
                &mut entered_outputs,
                &snapshot.outputs,
                &self.outputs,
                &client,
            );
            handle.state(snapshot.states.encode(handle.version()));
            if handle.version() >= 3
                && let Some(parent_handle) = Self::find_parent_handle(
                    &self.foreign_toplevel_management.toplevels,
                    snapshot.parent.as_ref(),
                    &manager.id(),
                )
            {
                handle.parent(Some(&parent_handle));
            }
            handle.done();
            handles.push(ForeignToplevelHandleEntry {
                handle,
                manager_id: manager.id(),
                entered_outputs,
            });
        }

        self.foreign_toplevel_management.toplevels.insert(
            root_id,
            ManagedForeignToplevel {
                order,
                surface: surface.downgrade(),
                snapshot,
                handles,
            },
        );
    }

    pub(super) fn remove_wlr_foreign_toplevel(&mut self, surface: &WlSurface) {
        let root_id = surface.id();
        let Some(removed) = self.foreign_toplevel_management.toplevels.remove(&root_id) else {
            return;
        };

        // Clear any child handles that still referenced this parent before
        // closing the parent handle itself.
        for child in self.foreign_toplevel_management.toplevels.values_mut() {
            if child.snapshot.parent.as_ref() == Some(&root_id) {
                child.snapshot.parent = None;
                child.handles.retain(|entry| entry.handle.is_alive());
                for entry in &child.handles {
                    if entry.handle.version() >= 3 {
                        entry.handle.parent(None);
                        entry.handle.done();
                    }
                }
            }
        }

        for entry in removed.handles {
            if entry.handle.is_alive() {
                entry.handle.closed();
            }
        }
    }

    fn bind_foreign_toplevel_manager(
        &mut self,
        client: &Client,
        manager: ZwlrForeignToplevelManagerV1,
    ) {
        self.refresh_wlr_foreign_toplevels(false);
        self.foreign_toplevel_management
            .managers
            .retain(|existing| existing.is_alive());
        self.foreign_toplevel_management
            .managers
            .push(manager.clone());

        let mut ordered_roots: Vec<(u64, ObjectId)> = self
            .foreign_toplevel_management
            .toplevels
            .iter()
            .map(|(root_id, entry)| (entry.order, root_id.clone()))
            .collect();
        ordered_roots.sort_unstable_by_key(|(order, _)| *order);

        let manager_id = manager.id();
        let mut created: Vec<(ObjectId, ZwlrForeignToplevelHandleV1)> =
            Vec::with_capacity(ordered_roots.len());
        // Pass 1: create every handle first so child -> parent references can
        // resolve regardless of ordering.
        for (_, root_id) in &ordered_roots {
            let Ok(handle) = client.create_resource::<ZwlrForeignToplevelHandleV1, _, RuntimeState>(
                &self.display_handle,
                manager.version(),
                ForeignToplevelHandleUserData {
                    root: root_id.clone(),
                },
            ) else {
                continue;
            };
            manager.toplevel(&handle);
            if let Some(toplevel) = self.foreign_toplevel_management.toplevels.get_mut(root_id) {
                toplevel.handles.push(ForeignToplevelHandleEntry {
                    handle: handle.clone(),
                    manager_id: manager_id.clone(),
                    entered_outputs: Vec::new(),
                });
            }
            created.push((root_id.clone(), handle));
        }

        // Pass 2: emit initial metadata, outputs, state, parent, and done.
        for (root_id, handle) in created {
            let Some(snapshot) = self
                .foreign_toplevel_management
                .toplevels
                .get(&root_id)
                .map(|entry| entry.snapshot.clone())
            else {
                continue;
            };
            let parent_handle = (handle.version() >= 3)
                .then(|| {
                    Self::find_parent_handle(
                        &self.foreign_toplevel_management.toplevels,
                        snapshot.parent.as_ref(),
                        &manager_id,
                    )
                })
                .flatten();
            let Some(toplevel) = self.foreign_toplevel_management.toplevels.get_mut(&root_id)
            else {
                continue;
            };
            let Some(handle_entry) = toplevel
                .handles
                .iter_mut()
                .find(|entry| entry.handle.id() == handle.id())
            else {
                continue;
            };
            handle.title(snapshot.title);
            handle.app_id(snapshot.app_id);
            send_output_membership_diff(
                &handle,
                &mut handle_entry.entered_outputs,
                &snapshot.outputs,
                &self.outputs,
                client,
            );
            handle.state(snapshot.states.encode(handle.version()));
            if let Some(parent_handle) = parent_handle.as_ref() {
                handle.parent(Some(parent_handle));
            }
            handle.done();
        }
    }

    pub(super) fn foreign_toplevel_output_bound(&mut self, output: &Output, wl_output: &WlOutput) {
        if !self.foreign_toplevel_management.has_clients() || !wl_output.is_alive() {
            return;
        }
        let Some(output_id) = self
            .outputs
            .iter()
            .find(|entry| entry.output == *output)
            .map(|entry| entry.id)
        else {
            return;
        };
        let Ok(client) = self.display_handle.get_client(wl_output.id()) else {
            return;
        };
        let client_id = client.id();
        for toplevel in self.foreign_toplevel_management.toplevels.values_mut() {
            if !toplevel.snapshot.outputs.contains(&output_id) {
                continue;
            }
            toplevel.handles.retain(|entry| entry.handle.is_alive());
            for entry in &mut toplevel.handles {
                let matches_client = self
                    .display_handle
                    .get_client(entry.handle.id())
                    .is_ok_and(|handle_client| handle_client.id() == client_id);
                if !matches_client {
                    continue;
                }
                if !entry
                    .entered_outputs
                    .iter()
                    .any(|existing| existing.id() == wl_output.id())
                {
                    entry.handle.output_enter(wl_output);
                    entry.entered_outputs.push(wl_output.clone());
                    entry.handle.done();
                }
            }
        }
    }

    pub(crate) fn sync_foreign_toplevel_management(&mut self) {
        if !self.foreign_toplevel_management.has_clients() {
            return;
        }
        self.refresh_wlr_foreign_toplevels(true);
    }

    fn refresh_wlr_foreign_toplevels(&mut self, emit_events: bool) {
        let active_root = self.active_foreign_toplevel_root();
        let root_ids: Vec<ObjectId> = self
            .foreign_toplevel_management
            .toplevels
            .keys()
            .cloned()
            .collect();

        let mut updates: Vec<(ObjectId, ForeignToplevelSnapshot)> = Vec::new();
        for root_id in root_ids {
            let Some(surface) = self
                .foreign_toplevel_management
                .toplevels
                .get(&root_id)
                .and_then(|entry| entry.surface.upgrade().ok())
            else {
                continue;
            };
            let Some(window) = self.window_for_root_surface(&surface) else {
                continue;
            };
            let next = self.snapshot_foreign_toplevel(&window, &root_id, active_root.as_ref());
            let changed = self
                .foreign_toplevel_management
                .toplevels
                .get(&root_id)
                .is_some_and(|entry| entry.snapshot != next);
            if changed {
                updates.push((root_id, next));
            }
        }

        if updates.is_empty() {
            return;
        }

        if !emit_events {
            for (root_id, next) in updates {
                if let Some(entry) = self.foreign_toplevel_management.toplevels.get_mut(&root_id) {
                    entry.snapshot = next;
                }
            }
            return;
        }

        for (root_id, next) in updates {
            let Some(previous) = self
                .foreign_toplevel_management
                .toplevels
                .get(&root_id)
                .map(|entry| entry.snapshot.clone())
            else {
                continue;
            };

            let title_changed = previous.title != next.title;
            let app_id_changed = previous.app_id != next.app_id;
            let states_changed = previous.states != next.states;
            let outputs_changed = previous.outputs != next.outputs;
            let parent_changed = previous.parent != next.parent;

            // Resolve parent handles before taking a mutable borrow of the child.
            let parent_by_manager: HashMap<ObjectId, Option<ZwlrForeignToplevelHandleV1>> =
                if parent_changed {
                    self.foreign_toplevel_management
                        .toplevels
                        .get(&root_id)
                        .map(|entry| {
                            entry
                                .handles
                                .iter()
                                .filter(|h| h.handle.is_alive() && h.handle.version() >= 3)
                                .map(|h| {
                                    (
                                        h.manager_id.clone(),
                                        Self::find_parent_handle(
                                            &self.foreign_toplevel_management.toplevels,
                                            next.parent.as_ref(),
                                            &h.manager_id,
                                        ),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    HashMap::new()
                };

            let Some(entry) = self.foreign_toplevel_management.toplevels.get_mut(&root_id) else {
                continue;
            };
            entry.snapshot = next.clone();
            entry.handles.retain(|h| h.handle.is_alive());

            for handle_entry in &mut entry.handles {
                let mut sent_any = false;
                if title_changed {
                    handle_entry.handle.title(next.title.clone());
                    sent_any = true;
                }
                if app_id_changed {
                    handle_entry.handle.app_id(next.app_id.clone());
                    sent_any = true;
                }
                if outputs_changed
                    && let Ok(client) = self.display_handle.get_client(handle_entry.handle.id())
                    && send_output_membership_diff(
                        &handle_entry.handle,
                        &mut handle_entry.entered_outputs,
                        &next.outputs,
                        &self.outputs,
                        &client,
                    )
                {
                    sent_any = true;
                }
                if states_changed {
                    let prev_bytes = previous.states.encode(handle_entry.handle.version());
                    let next_bytes = next.states.encode(handle_entry.handle.version());
                    if prev_bytes != next_bytes {
                        handle_entry.handle.state(next_bytes);
                        sent_any = true;
                    }
                }
                if parent_changed && handle_entry.handle.version() >= 3 {
                    let parent = parent_by_manager
                        .get(&handle_entry.manager_id)
                        .and_then(|handle| handle.as_ref());
                    if next.parent.is_none() || parent.is_some() {
                        handle_entry.handle.parent(parent);
                        sent_any = true;
                    }
                }
                if sent_any {
                    handle_entry.handle.done();
                }
            }
        }
    }

    fn live_wlr_foreign_toplevel_window(&self, root: &ObjectId) -> Option<Window> {
        let entry = self.foreign_toplevel_management.toplevels.get(root)?;
        let surface = entry.surface.upgrade().ok()?;
        self.window_for_root_surface(&surface)
    }

    fn remove_wlr_manager(&mut self, manager_id: &ObjectId) {
        self.foreign_toplevel_management
            .managers
            .retain(|manager| manager.id() != *manager_id && manager.is_alive());
    }

    fn remove_wlr_handle(&mut self, root: &ObjectId, handle_id: &ObjectId) {
        if let Some(entry) = self.foreign_toplevel_management.toplevels.get_mut(root) {
            entry
                .handles
                .retain(|existing| existing.handle.id() != *handle_id && existing.handle.is_alive());
        }
    }
}

fn ensure_unminimized(state: &mut RuntimeState, window: &Window) {
    let restore = state.wayland.as_ref().and_then(|frontend| {
        let root = frontend.window_root_surface(window)?;
        frontend
            .surface_is_minimized(&root.id())
            .then(|| frontend.surface_id(&root))
    });
    let Some(window_id) = restore else {
        return;
    };
    if let Some(window_id) = window_id {
        state.frontend_mut().restore_window_workspace(window_id);
    }
    apply_managed_minimize(state, window, false);
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for RuntimeState {
    fn can_view(client: Client, _data: &()) -> bool {
        is_unsandboxed_client(&client)
    }

    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        if let Some(frontend) = state.wayland.as_mut() {
            frontend.bind_foreign_toplevel_manager(client, manager);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_foreign_toplevel_manager_v1::Request::Stop => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.remove_wlr_manager(&resource.id());
                }
                resource.finished();
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend.remove_wlr_manager(&resource.id());
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ForeignToplevelHandleUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &ForeignToplevelHandleUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_foreign_toplevel_handle_v1::Request::Destroy) {
            if let Some(frontend) = state.wayland.as_mut() {
                frontend.remove_wlr_handle(&data.root, &resource.id());
            }
            return;
        }

        // Inert handles (closed toplevels) ignore every request except destroy.
        let Some((window, locked, presentation, minimized)) =
            state.wayland.as_ref().and_then(|frontend| {
                let window = frontend.live_wlr_foreign_toplevel_window(&data.root)?;
                let locked = frontend.windows_covered();
                let presentation = frontend.managed_window_presentation(&window);
                let minimized = frontend.surface_is_minimized(&data.root);
                Some((window, locked, presentation, minimized))
            })
        else {
            return;
        };

        if let zwlr_foreign_toplevel_handle_v1::Request::SetRectangle { width, height, .. } =
            request
        {
            if width < 0 || height < 0 {
                resource.post_error(
                    zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle,
                    "foreign toplevel rectangle dimensions must be non-negative",
                );
            }
            return;
        }

        if locked {
            return;
        }

        match request {
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized => {
                if !presentation.maximized {
                    ensure_unminimized(state, &window);
                    toggle_shell_maximize_window(state, &window);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized => {
                if presentation.maximized {
                    toggle_shell_maximize_window(state, &window);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                if !minimized {
                    apply_managed_minimize(state, &window, true);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                if minimized {
                    ensure_unminimized(state, &window);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::Activate { seat } => {
                let seat_matches = Seat::<RuntimeState>::from_resource(&seat)
                    .is_some_and(|requested| state.frontend().seat == requested);
                if !seat_matches {
                    return;
                }
                let workspace_switch = state.wayland.as_ref().and_then(|frontend| {
                    let window_id = frontend.surfaces.stable_id(&data.root)?;
                    if frontend.surface_is_minimized(&data.root)
                        || frontend.window_is_on_active_workspace(window_id)
                    {
                        return None;
                    }
                    let location = frontend.workspace_location(window_id)?;
                    Some((i64::try_from(location.output.0).ok()?, location.workspace))
                });
                if let Some((monitor_id, workspace)) = workspace_switch {
                    switch_monitor_workspace(state, monitor_id, workspace);
                }
                activate_window(state, &window, SERIAL_COUNTER.next_serial());
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                if let Some(managed) = ManagedWindow::new(&window) {
                    managed.close();
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { output } => {
                if !presentation.fullscreen {
                    let target_output: Option<Rectangle<i32, Logical>> =
                        output.as_ref().and_then(|wl_output| {
                            let output = Output::from_resource(wl_output)?;
                            state
                                .frontend()
                                .outputs
                                .iter()
                                .find(|entry| entry.output == output)
                                .map(|entry| entry.logical_geometry)
                        });
                    ensure_unminimized(state, &window);
                    toggle_shell_fullscreen_window(state, &window, target_output);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                if presentation.fullscreen {
                    toggle_shell_fullscreen_window(state, &window, None);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetRectangle { .. }
            | zwlr_foreign_toplevel_handle_v1::Request::Destroy => unreachable!(),
            _ => unreachable!(),
        }

        if let Some(frontend) = state.wayland.as_mut() {
            frontend.sync_foreign_toplevel_management();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrForeignToplevelHandleV1,
        data: &ForeignToplevelHandleUserData,
    ) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend.remove_wlr_handle(&data.root, &resource.id());
        }
    }
}

#[cfg(test)]
#[path = "foreign_toplevel_management_tests.rs"]
mod tests;
