//! Whether the session is unlocked, kept until the device restarts.
//!
//! A session that logs in by itself (`--start-locked`) starts locked, but
//! when Denial starts again in the same boot, for an update or after a crash,
//! it comes back as it was. The service that starts Denial keeps [`DIRECTORY`]
//! for that, in memory and only for the session's user: it outlives the
//! process, the login session and the user's own runtime directory. Without
//! it nothing is kept and every such start is locked.
//!
//! The file in it exists exactly while the session is unlocked, so whatever
//! goes wrong comes back locked. The shell looks at it as well, for its first
//! picture (`shell_controller.dart`).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use tracing::warn;

const DIRECTORY: &str = "/run/denial";
const UNLOCKED: &str = "unlocked";

pub(super) struct LockRecord {
    unlocked: PathBuf,
}

impl LockRecord {
    /// None where the service keeps no directory.
    pub(super) fn for_this_boot() -> Option<Self> {
        Self::in_directory(Path::new(DIRECTORY))
    }

    fn in_directory(directory: &Path) -> Option<Self> {
        directory.is_dir().then(|| Self {
            unlocked: directory.join(UNLOCKED),
        })
    }

    /// Whether Denial last left the session unlocked in this boot.
    pub(super) fn unlocked(&self) -> bool {
        self.unlocked.exists()
    }

    pub(super) fn set(&self, locked: bool) {
        let (result, already) = if locked {
            (fs::remove_file(&self.unlocked), io::ErrorKind::NotFound)
        } else {
            (
                File::create_new(&self.unlocked).map(drop),
                io::ErrorKind::AlreadyExists,
            )
        };
        if let Err(error) = result
            && error.kind() != already
        {
            warn!(%error, locked, "could not keep the lock state for Denial's next start");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AuthenticationController, UnavailableBackend};
    use super::*;

    #[test]
    fn every_change_of_the_lock_reaches_the_next_start() {
        let directory = std::env::temp_dir().join(format!(
            "deniald-lock-record-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        assert!(LockRecord::in_directory(&directory).is_none());
        fs::create_dir(&directory).unwrap();
        let next_start = LockRecord::in_directory(&directory).unwrap();
        assert!(!next_start.unlocked());

        let controller = AuthenticationController::with_backend(
            Box::new(UnavailableBackend {
                reason: "test".into(),
            }),
            None,
            true,
        )
        .unwrap();
        assert!(
            controller
                .shared
                .lock_record
                .set(LockRecord::in_directory(&directory).unwrap())
                .is_ok()
        );
        controller.shared.set_locked(false);
        assert!(next_start.unlocked());
        controller.lock();
        assert!(!next_start.unlocked());
        // Locking a locked session changes nothing.
        controller.lock();
        assert!(!next_start.unlocked());

        // Setup leaves the file to the person's session.
        next_start.set(false);
        next_start.set(false);
        assert!(next_start.unlocked());
        next_start.set(true);
        next_start.set(true);
        assert!(!next_start.unlocked());
        fs::remove_dir(&directory).unwrap();
    }
}
