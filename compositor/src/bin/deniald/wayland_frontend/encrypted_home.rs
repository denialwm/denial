//! The first unlock of an encrypted home after boot. Denial started on its
//! defaults without reading the home, which was locked; once the PIN unlocks
//! it, the person's shortcuts and window placements are read again and their
//! settings file is watched, the way a live edit of the files is taken.

use tracing::warn;

use super::super::native_shortcut::{NativeEscapeShortcut, ShortcutManager};
use super::super::settings_watch;
use super::super::window_placement_store::{self, WindowPlacementStore};
use super::WaylandFrontend;

impl WaylandFrontend {
    /// Reads the unlocked home: the shortcut engine to use from now on.
    pub(in super::super) fn read_unlocked_home(&mut self) -> Option<NativeEscapeShortcut> {
        let settings_path = self.settings.path().to_path_buf();
        if let Err(error) = settings_watch::install(&self.loop_handle, &settings_path) {
            warn!(%error, path = %settings_path.display(), "could not watch Denial settings for external edits");
        }
        let placements_path = window_placement_store::default_state_path();
        match WindowPlacementStore::load(placements_path.clone()) {
            Ok(store) => self.window_placements = store,
            Err(error) => {
                warn!(%error, path = ?placements_path, "could not load saved window placements");
            }
        }
        match ShortcutManager::load() {
            Ok(shortcuts) => {
                let engine = shortcuts.engine();
                self.shortcuts = shortcuts;
                Some(engine)
            }
            Err(error) => {
                warn!(%error, "could not load the shortcuts; the defaults stay");
                None
            }
        }
    }
}
