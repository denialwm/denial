//! What `windows.get` on the control socket reports: the session's windows,
//! what holds idling off, and the window the CPU floors treat as a game.
//! Built when asked, from what Denial already keeps; nothing here runs per
//! frame.

use serde::Serialize;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource as _;

use super::WaylandFrontend;
use super::managed_window::ManagedWindow;
use super::scene_input::WindowFrameCadence;

#[derive(Debug, Default, Serialize)]
pub(crate) struct WindowsReport {
    pub(crate) windows: Vec<WindowReport>,
    pub(crate) idle_inhibitors: Vec<IdleInhibitorReport>,
    /// What keeps the system awake but lets the screen go dark and lock.
    pub(crate) sleep_holds: Vec<SleepHoldReport>,
    pub(crate) game: Option<GameWindowReport>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SleepHoldReport {
    /// `sound` for a stream that plays, `recording` for one that records
    /// from a microphone, `dbus` for an app that asked through the inhibit
    /// portal, `logind` for a systemd-logind sleep block inhibitor.
    pub(crate) why: &'static str,
    pub(crate) app: Option<String>,
    pub(crate) pid: Option<i32>,
}

#[derive(Debug, Serialize)]
pub(crate) struct WindowReport {
    /// The window's stable id, the one the shell and foreign toplevels use.
    pub(crate) id: String,
    pub(crate) pid: Option<i32>,
    pub(crate) app_id: String,
    pub(crate) title: String,
    pub(crate) x11: bool,
    /// The connector of the output the window is on.
    pub(crate) output: Option<String>,
    pub(crate) focused: bool,
    pub(crate) fullscreen: bool,
    pub(crate) minimized: bool,
    /// The lock screen covers the window and keeps it suspended.
    pub(crate) locked: bool,
    /// How often the window gets frame callbacks.
    pub(crate) frames: FramePolicy,
    /// No frame callbacks until the window is restored.
    pub(crate) paused: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FramePolicy {
    /// Every frame of the output it is on.
    Output,
    /// On an inactive workspace: capped at the configured off-workspace rate.
    Throttled,
    /// The composer hides all of it: one a second.
    OnceASecond,
    /// Minimized on the phone: none until it is restored.
    None,
}

#[derive(Debug, Serialize)]
pub(crate) struct IdleInhibitorReport {
    /// `wayland` for a surface's idle inhibitor, `dbus` for an app that
    /// asked through the inhibit portal, `motion` for the focused
    /// full-screen window while what it shows moves, `user` for the "stay
    /// awake" quick tile.
    pub(crate) why: &'static str,
    pub(crate) pid: Option<i32>,
    pub(crate) window: Option<String>,
    /// Whether it holds idling off now: a Wayland inhibitor counts only
    /// while its window is shown and not minimized.
    pub(crate) active: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct GameWindowReport {
    pub(crate) window: Option<String>,
    pub(crate) pid: Option<i32>,
    /// The game's key for the CPU hints, to match their report.
    #[serde(skip)]
    pub(crate) key: u64,
}

impl WaylandFrontend {
    pub(crate) fn windows_report(&self) -> WindowsReport {
        let focused = self.focused_root().map(|root| root.id());
        let windows = self
            .space
            .elements()
            .filter_map(|window| self.window_report(window, focused.as_ref()))
            .collect();
        let game = self.game_window().map(|(key, surface)| GameWindowReport {
            window: self.surface_id(surface).map(|id| id.to_string()),
            pid: self
                .window_for_root_surface(surface)
                .and_then(|window| self.window_pid(&window)),
            key,
        });
        WindowsReport {
            sleep_holds: Vec::new(),
            windows,
            idle_inhibitors: self.idle_inhibitor_report(),
            game,
        }
    }

    fn window_report(
        &self,
        window: &Window,
        focused: Option<&smithay::reexports::wayland_server::backend::ObjectId>,
    ) -> Option<WindowReport> {
        let root = self.window_root_surface(window)?;
        let managed = ManagedWindow::new(window)?;
        let id = self.surface_id(&root)?;
        let root_id = root.id();
        let (title, app_id) = managed.metadata();
        let minimized = self.surface_is_minimized(&root_id);
        let paused = self.window_paused(&root_id);
        let frames = if paused {
            FramePolicy::None
        } else {
            match self.window_frame_cadence(window) {
                WindowFrameCadence::Output => FramePolicy::Output,
                WindowFrameCadence::OffWorkspace(_) => FramePolicy::Throttled,
                WindowFrameCadence::OnceASecond => FramePolicy::OnceASecond,
            }
        };
        let output = match self.managed_layout_space(window) {
            Some(space) => self.outputs.iter().find(|entry| entry.id == space.output),
            None => self
                .space
                .element_geometry(window)
                .and_then(|geometry| self.output_for_geometry(geometry)),
        }
        .map(|entry| entry.connector.clone());
        Some(WindowReport {
            id: id.to_string(),
            pid: self.window_pid(window),
            app_id,
            title,
            x11: managed.facts().x11,
            output,
            focused: focused == Some(&root_id),
            fullscreen: self.managed_window_presentation(window).fullscreen,
            minimized,
            locked: self.window_covered(window),
            frames,
            paused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_shape_task_managers_read() {
        let report = WindowsReport {
            windows: vec![WindowReport {
                id: "17".to_owned(),
                pid: Some(42),
                app_id: "org.game".to_owned(),
                title: "Game".to_owned(),
                x11: false,
                output: Some("DSI-1".to_owned()),
                focused: true,
                fullscreen: true,
                minimized: false,
                locked: false,
                frames: FramePolicy::OnceASecond,
                paused: false,
            }],
            idle_inhibitors: vec![IdleInhibitorReport {
                why: "wayland",
                pid: Some(42),
                window: Some("17".to_owned()),
                active: true,
            }],
            sleep_holds: vec![SleepHoldReport {
                why: "sound",
                app: Some("org.music".to_owned()),
                pid: Some(51),
            }],
            game: Some(GameWindowReport {
                window: Some("17".to_owned()),
                pid: Some(42),
                key: 3,
            }),
        };
        let value = serde_json::to_value(&report).expect("serializes");
        assert_eq!(value["windows"][0]["frames"], "once_a_second");
        assert_eq!(value["windows"][0]["output"], "DSI-1");
        assert_eq!(value["idle_inhibitors"][0]["why"], "wayland");
        assert_eq!(value["sleep_holds"][0]["app"], "org.music");
        assert_eq!(value["game"]["window"], "17");
        assert!(value["game"].get("key").is_none());
        let empty = serde_json::to_value(WindowsReport::default()).expect("serializes");
        assert!(empty["game"].is_null());
    }
}
