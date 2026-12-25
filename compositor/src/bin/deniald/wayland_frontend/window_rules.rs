//! Where new windows open, as the running plugins' rules say. The shell sends
//! the rules ahead of time, so a window never waits for it to open.

use serde::Deserialize;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::shell::xdg::ToplevelSurface;

use denial_core::topology::OutputId;

use super::super::RuntimeState;
use super::managed_window::ManagedWindow;
use super::window_registry::WindowId;
use super::workspace::WorkspaceLocation;
use super::{PendingClientSizedPlacement, WaylandFrontend, window_management};

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowRule {
    app_id: String,
    /// Part of the window's title.
    title: Option<String>,
    /// The connector of the screen it opens on.
    output: Option<String>,
    workspace: Option<u8>,
    /// Whether the screen switches to `workspace` with the window.
    follow: bool,
    floating: bool,
    size: Option<(i32, i32)>,
    /// Across the work area, from -1 at the left and top edges to 1.
    position: Option<(f64, f64)>,
}

impl WindowRule {
    fn matches(&self, app_id: &str, title: &str) -> bool {
        self.app_id == app_id && self.title.as_ref().is_none_or(|part| title.contains(part))
    }

    /// Whether the rule itself places a window no layout manages.
    fn places(&self) -> bool {
        self.output.is_some() || self.size.is_some() || self.position.is_some()
    }
}

/// Logical margin between a newly opened Picture-in-Picture window and the
/// desktop work area's edges.
pub(super) const PIP_MARGIN: i32 = 24;

/// Whether a window's app_id or title identifies a browser Picture-in-Picture
/// player window.
pub(super) fn is_picture_in_picture(app_id: Option<&str>, title: &str) -> bool {
    app_id.is_some_and(|id| id.ends_with(".pip"))
        || title.eq_ignore_ascii_case("picture-in-picture")
        || title.eq_ignore_ascii_case("picture in picture")
        || title == "画中画"
}

/// Insets `area` by `margin` on each edge, keeping dimensions non-negative.
pub(super) fn inset_area(area: Rectangle<i32, Logical>, margin: i32) -> Rectangle<i32, Logical> {
    let margin = margin.max(0);
    let inset_x = margin.min(area.size.w / 2);
    let inset_y = margin.min(area.size.h / 2);
    Rectangle::new(
        Point::from((area.loc.x + inset_x, area.loc.y + inset_y)),
        Size::from((area.size.w - 2 * inset_x, area.size.h - 2 * inset_y)),
    )
}

/// `size` inside `area`, `at` of the way across the room left over.
pub(super) fn aligned(
    size: Size<i32, Logical>,
    area: Rectangle<i32, Logical>,
    at: (f64, f64),
) -> Rectangle<i32, Logical> {
    let place = |start: i32, length: i32, size: i32, at: f64| {
        let room = f64::from((length - size).max(0));
        start + (room * (at.clamp(-1.0, 1.0) + 1.0) / 2.0).round() as i32
    };
    Rectangle::new(
        Point::from((
            place(area.loc.x, area.size.w, size.w, at.0),
            place(area.loc.y, area.size.h, size.h, at.1),
        )),
        size,
    )
}

/// A window a rule opened on a workspace that does not show.
pub(super) struct OpenedAway {
    window_id: u64,
    output: OutputId,
    workspace: u8,
    follow: bool,
}

impl WaylandFrontend {
    pub(crate) fn set_window_rules(&mut self, rules: Vec<WindowRule>) {
        self.window_rules = rules;
    }

    /// The rule for a window that stands on its own on a desktop.
    pub(super) fn window_rule(&self, window: &Window) -> Option<WindowRule> {
        if self.window_rules.is_empty()
            || self.window_on_phone(window)
            || self.window_has_transient_parent(window)
        {
            return None;
        }
        let managed = ManagedWindow::new(window)?;
        let identity = managed.identity()?;
        let title = managed.metadata().0;
        self.window_rules
            .iter()
            .find(|rule| rule.matches(identity.app_id(), &title))
            .cloned()
    }

    /// The screen `rule` names, or the one under `geometry`.
    fn rule_output(&self, rule: &WindowRule, geometry: Rectangle<i32, Logical>) -> Option<usize> {
        self.outputs
            .iter()
            .position(|output| Some(&output.connector) == rule.output.as_ref())
            .or_else(|| self.output_index_for_geometry(geometry))
    }

    /// Where an X11 window opens, in place of `initial`.
    #[cfg(feature = "xwayland")]
    pub(super) fn rule_geometry(
        &self,
        rule: &WindowRule,
        initial: Rectangle<i32, Logical>,
    ) -> Option<Rectangle<i32, Logical>> {
        let output = &self.outputs[self.rule_output(rule, initial).filter(|_| rule.places())?];
        let area = self.maximize_work_area(Some(&output.output), output.logical_geometry);
        let size = rule.size.map_or(initial.size, Size::from);
        let size = Size::from((size.w.min(area.size.w), size.h.min(area.size.h)));
        Some(aligned(size, area, rule.position.unwrap_or_default()))
    }

    /// Floats a window and gives it its workspace, before the layout takes it.
    pub(super) fn assign_by_rule(
        &mut self,
        window: &Window,
        rule: &WindowRule,
    ) -> Option<OpenedAway> {
        let root = self.window_root_surface(window)?;
        let window_id = self.surface_id(&root)?;
        let output = self.rule_output(rule, self.window_geometry_target(window))?;
        let output = self.outputs[output].id;
        let workspace = rule
            .workspace
            .filter(|workspace| (1..=self.workspace_count()).contains(workspace))
            .filter(|_| self.workspaces_enabled());
        let shown = self.active_workspace(output);
        let record = self.window_registry.ensure(WindowId::new(window_id));
        record.floating = rule.floating;
        let workspace = workspace.filter(|_| record.workspace.is_none())?;
        record.workspace = Some(WorkspaceLocation { output, workspace });
        (workspace != shown).then_some(OpenedAway {
            window_id,
            output,
            workspace,
            follow: rule.follow,
        })
    }

    /// Applies a Wayland window's rule on its initial commit, when its
    /// application id, title and parent are known and nothing is configured.
    pub(super) fn open_by_rule(&mut self, window: &Window) -> Option<OpenedAway> {
        let toplevel = window.toplevel().cloned()?;
        if self.window_rules.is_empty() || toplevel.is_initial_configure_sent() {
            return None;
        }
        let rule = self.window_rule(window)?;
        let state = self.window_placement_state(window);
        if rule.places() && !state.maximized && !state.fullscreen {
            self.place_by_rule(window, &toplevel, &rule);
        }
        self.assign_by_rule(window, &rule)
    }

    fn place_by_rule(&mut self, window: &Window, toplevel: &ToplevelSurface, rule: &WindowRule) {
        let current = self.window_geometry_target(window);
        let Some(output) = self.rule_output(rule, current) else {
            return;
        };
        let output = &self.outputs[output];
        let (output_id, geometry) = (output.id, output.logical_geometry);
        // The layout reads the window's screen from here.
        self.space.relocate_element(window, geometry.loc);
        self.update_window_output_membership(window);
        let root = toplevel.wl_surface();
        if let Some(size) = rule.size {
            let size = Size::from((size.0.min(geometry.size.w), size.1.min(geometry.size.h)));
            let size = super::app_scale::client_size(root, size);
            toplevel.with_pending_state(|pending| pending.size = Some(size));
        }
        use smithay::reexports::wayland_server::Resource;
        if let Some(record) = self.ensure_window_record_for_surface(&root.id()) {
            // Neither its last place nor the pointer's counts.
            record.restored_position = true;
            record.pending_auxiliary_toplevel_placement = None;
            record.pending_client_sized_placement = Some(PendingClientSizedPlacement {
                requested_location: geometry.loc,
                output_id,
                position: Some(rule.position.unwrap_or_default()),
                margin: 0,
            });
        }
    }
}

/// Shows the workspace a window opened on, or leaves the user where they are.
pub(super) fn settle(state: &mut RuntimeState, opened: OpenedAway) {
    let OpenedAway {
        window_id,
        output,
        workspace,
        follow,
    } = opened;
    let shown = state.frontend().active_workspace(output);
    if window_management::move_window_to_workspace(state, window_id, None, workspace, follow)
        && !follow
        && let Ok(monitor_id) = i64::try_from(output.0)
    {
        window_management::activate_workspace_fallback(state, monitor_id, shown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_shells_rules() {
        let rules: Vec<WindowRule> = serde_json::from_str(
            r#"[{"appId":"org.kde.kcalc","title":null,"output":"DP-1","workspace":null,
                 "follow":true,"floating":true,"size":[400,600],"position":[1.0,-1.0]}]"#,
        )
        .unwrap();
        assert!(rules[0].matches("org.kde.kcalc", "KCalc"));
        assert!(!rules[0].matches("org.kde.kate", "KCalc"));
        assert!(rules[0].places());
    }

    #[test]
    fn a_window_takes_its_place_across_the_room_left_over() {
        let area = Rectangle::new((100, 30).into(), (1000, 700).into());
        let size = Size::from((400, 300));
        let at = |x, y| aligned(size, area, (x, y)).loc;
        assert_eq!(at(0.0, 0.0), (400, 230).into());
        assert_eq!(at(-1.0, 1.0), (100, 430).into());
        assert_eq!(
            aligned((2000, 300).into(), area, (1.0, 0.0)).loc.x,
            area.loc.x
        );
    }

    #[test]
    fn picture_in_picture_recognition_and_corner_inset() {
        assert!(is_picture_in_picture(
            Some("org.denialwm.Vector5.pip"),
            "Video"
        ));
        assert!(is_picture_in_picture(Some("firefox"), "Picture-in-Picture"));
        assert!(is_picture_in_picture(
            Some("chromium"),
            "Picture in picture"
        ));
        assert!(is_picture_in_picture(Some("firefox"), "画中画"));
        assert!(!is_picture_in_picture(
            Some("org.denialwm.Vector5"),
            "Vector5"
        ));
        assert!(!is_picture_in_picture(None, "Watch video"));

        let work_area = Rectangle::new((0, 32).into(), (1920, 1048).into());
        let placed = aligned(
            (480, 270).into(),
            inset_area(work_area, PIP_MARGIN),
            (1.0, 1.0),
        );
        assert_eq!(placed.loc, (1920 - 24 - 480, 32 + 1048 - 24 - 270).into());
        assert_eq!(placed.size, (480, 270).into());

        // Tiny work areas never underflow.
        let tiny = inset_area(Rectangle::new((0, 0).into(), (20, 10).into()), PIP_MARGIN);
        assert_eq!(tiny.size, (0, 0).into());
    }
}
