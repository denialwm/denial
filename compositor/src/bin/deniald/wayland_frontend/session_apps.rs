//! The processes behind the session's windows and Wayland connections, which
//! `session_end` asks to quit before the display goes away.

use smithay::desktop::Window;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::Resource as _;
use smithay::reexports::wayland_server::backend::ClientId;

use super::managed_window::ManagedWindow;
use super::{RuntimeState, WaylandFrontend};
use crate::system_controls::AudioStreamState;

impl WaylandFrontend {
    /// Every Wayland client's process except Xwayland's, and the process each
    /// mapped X11 window names. May repeat a process.
    pub(crate) fn session_app_pids(&self) -> Vec<i32> {
        let backend = self.display_handle.backend_handle();
        let xwayland = self.xwayland.client_id();
        let mut clients = Vec::<ClientId>::new();
        // The closure runs under the backend lock: only collect here.
        backend.with_all_clients(|client| clients.push(client));
        let pids = clients
            .into_iter()
            .filter(|client| Some(client) != xwayland.as_ref())
            .filter_map(|client| backend.get_client_credentials(client).ok())
            .map(|credentials| credentials.pid)
            .collect::<Vec<_>>();
        #[cfg(feature = "xwayland")]
        let pids = {
            let mut pids = pids;
            pids.extend(
                self.space
                    .elements()
                    .filter_map(|window| window.x11_surface()?.pid())
                    .filter_map(|pid| i32::try_from(pid).ok()),
            );
            pids
        };
        pids
    }

    /// Gives each stream the app id of the window its process, or a process it
    /// descends from, has open.
    pub(crate) fn name_stream_apps(&self, streams: &mut [AudioStreamState]) {
        if streams.iter().all(|stream| stream.processes.is_empty()) {
            return;
        }
        let windows = self
            .space
            .elements()
            .filter_map(|window| Some((self.window_pid(window)?, window)))
            .collect::<Vec<_>>();
        for stream in streams {
            let owner = stream.processes.iter().find_map(|process| {
                let (_, window) = windows.iter().find(|(pid, _)| pid == process)?;
                let (_, app_id) = ManagedWindow::new(window)?.metadata();
                Some(app_id).filter(|app_id| !app_id.is_empty())
            });
            if let Some(owner) = owner {
                stream.app_id = owner;
            }
        }
    }

    pub(super) fn window_pid(&self, window: &Window) -> Option<i32> {
        #[cfg(feature = "xwayland")]
        if let Some(surface) = window.x11_surface() {
            return i32::try_from(surface.pid()?).ok();
        }
        let client = window.toplevel()?.wl_surface().client()?;
        let credentials = client.get_credentials(&self.display_handle).ok()?;
        Some(credentials.pid)
    }

    pub(crate) fn loop_handle(&self) -> &LoopHandle<'static, RuntimeState> {
        &self.loop_handle
    }
}
