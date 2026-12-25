//! The first unlock of an encrypted home after boot. Denial started on its
//! defaults without reading the home, which was locked; once the PIN unlocks
//! it, the person's shortcuts and window placements are read again and their
//! settings file is watched, the way a live edit of the files is taken.

use std::error::Error;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use smithay::reexports::calloop::channel::{Event as ChannelEvent, channel};
use tracing::warn;

use super::super::native_shortcut::{NativeEscapeShortcut, ShortcutManager};
use super::super::options::Options;
use super::super::output_topology::RuntimeOutputConfiguration;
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
        self.find_output_configuration();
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
    /// Denial's display configuration was chosen without the home too. The
    /// session launcher, which chooses it, is asked again off the frame loop.
    fn find_output_configuration(&self) {
        let (sender, found) = channel();
        let inserted = self.loop_handle.insert_source(found, |event, _, state| {
            if let ChannelEvent::Msg(outputs) = event {
                state.unlocked_outputs = Some(outputs);
            }
        });
        if let Err(error) = inserted {
            warn!(%error, "could not wait for the unlocked home's display configuration");
            return;
        }
        let started = std::thread::Builder::new()
            .name("home-outputs".to_owned())
            .spawn(move || match output_configuration() {
                Ok(outputs) => {
                    let _ = sender.send(outputs);
                }
                Err(error) => {
                    warn!(%error, "could not read the unlocked home's display configuration");
                }
            });
        if let Err(error) = started {
            warn!(%error, "could not read the unlocked home's display configuration");
        }
    }
}

fn output_configuration() -> Result<(PathBuf, RuntimeOutputConfiguration), Box<dyn Error>> {
    let launcher = std::env::current_exe()?.with_file_name("denial-session");
    let output = Command::new(launcher)
        .arg("--print-output-config")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().into());
    }
    let printed = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    let options = Options::from_output_config(PathBuf::from(OsStr::from_bytes(printed)))?;
    let configuration = RuntimeOutputConfiguration::from_options(&options);
    let path = options.output_config.ok_or("no output configuration")?;
    Ok((path, configuration))
}
