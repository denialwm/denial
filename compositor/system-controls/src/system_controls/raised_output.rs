//! The media volume while a call, an alarm or a notification has the output
//! raised to be heard. Phonewave's denial-sounds plays them, and notes the
//! volume it puts back in `$XDG_RUNTIME_DIR/denial-sounds/output-NAME`:
//! `0 32768 32768`, 1 for a muted output and then PulseAudio's volume of each
//! channel. That is the media volume then, not what the output is at, and
//! whoever changes the media volume changes it there. The note counts while a
//! player has the file `holders` locked, or `gate` as it begins or ends: a
//! program that died leaves the note behind.

use std::ffi::CStr;
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A raised output, as it will be put back.
pub(super) struct RaisedOutput {
    path: PathBuf,
    /// PulseAudio's volume of each channel.
    pub(super) volume: Vec<u32>,
    pub(super) muted: bool,
}

impl RaisedOutput {
    /// The output `sink`, when it is raised.
    pub(super) fn of(sink: &CStr) -> Option<Self> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        Self::noted(&runtime.join("denial-sounds"), sink)
    }

    fn noted(folder: &Path, sink: &CStr) -> Option<Self> {
        if sink.to_bytes().contains(&b'/') {
            return None;
        }
        let mut name = std::ffi::OsString::from("output-");
        name.push(std::ffi::OsStr::from_bytes(sink.to_bytes()));
        let path = folder.join(name);
        let text = fs::read_to_string(&path).ok()?;
        let mut values = text.split_whitespace().map(|value| value.parse().ok());
        let muted = values.next()?? != 0;
        let volume = values.collect::<Option<Vec<u32>>>()?;
        (!volume.is_empty() && held(folder)).then_some(Self {
            path,
            volume,
            muted,
        })
    }

    /// Changes what is put back.
    pub(super) fn note(&self) -> io::Result<()> {
        let mut text = u8::from(self.muted).to_string();
        for value in &self.volume {
            text += &format!(" {value}");
        }
        // Whole at once for the player that reads it.
        let part = self.path.with_file_name(".part-denial");
        fs::write(&part, text)?;
        fs::rename(part, &self.path)
    }
}

/// Whether some player has the output, or is about to put it back.
fn held(folder: &Path) -> bool {
    let locked = |name| {
        File::open(folder.join(name))
            .is_ok_and(|file| matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)))
    };
    // In this order: the last player takes the gate before it lets go.
    locked("holders") || locked("gate")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_media_volume_is_what_will_be_put_back() {
        let folder =
            std::env::temp_dir().join(format!("denial-raised-output-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let sink = c"alsa_output.speaker";
        let noted = || RaisedOutput::noted(&folder, sink);
        assert!(noted().is_none());
        fs::write(folder.join("output-alsa_output.speaker"), "1 0 32768").unwrap();
        // Left behind by a player that died.
        assert!(noted().is_none());
        let holders = File::create(folder.join("holders")).unwrap();
        holders.lock_shared().unwrap();

        let mut raised = noted().unwrap();
        assert_eq!((raised.muted, &raised.volume[..]), (true, &[0, 32_768][..]));
        raised.muted = false;
        raised.volume = vec![65_536; 2];
        raised.note().unwrap();
        let again = noted().unwrap();
        assert_eq!((again.muted, again.volume), (false, vec![65_536; 2]));
        assert!(RaisedOutput::noted(&folder, c"another").is_none());
        // The last one puts the output back now.
        let gate = File::create(folder.join("gate")).unwrap();
        gate.lock().unwrap();
        drop(holders);
        assert!(noted().is_some());
        drop(gate);
        assert!(noted().is_none());
        fs::remove_dir_all(folder).unwrap();
    }
}
