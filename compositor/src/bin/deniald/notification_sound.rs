//! Plays what a notification sounds like: its own `sound-file`, else the
//! person's `sound.notificationTone`. `docs/protocol/NOTIFICATION_HINTS.md`
//! says what sounds and what does not.
//!
//! A sound is one short run of `pw-play` that a thread of its own watches.
//! One plays at a time, and what arrives with it or right after it is covered
//! by it.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::notification_server::{NotificationEvent, NotificationEventKind};

/// A phone's notification tone, from Phonewave's denial-sounds package.
const DEFAULT_TONE: &str = "/usr/share/sounds/denial/notifications/Notification.wav";
const PLAYER: &str = "pw-play";
/// From the start of one sound to the start of the next at the soonest.
const MINIMUM_GAP: Duration = Duration::from_secs(1);
/// A longer file ends here, and so does a player that hangs.
const LONGEST: Duration = Duration::from_secs(10);

/// What decides whether a notification sounds, besides the notification.
#[derive(Clone, Copy, Debug)]
pub(super) struct Policy<'a> {
    /// `sound.notificationTone`: empty for the default, `none`, or a path.
    pub(super) tone: &'a str,
    pub(super) phone: bool,
    pub(super) do_not_disturb: bool,
    /// A call rings or is under way.
    pub(super) on_call: bool,
}

/// The files `event` may play, the first that is there first; none for a
/// silent one.
pub(super) fn sound_for(event: &NotificationEvent, policy: Policy<'_>) -> Vec<PathBuf> {
    let Some(notification) = &event.notification else {
        return Vec::new();
    };
    let own = Some(&notification.sound_file).filter(|file| file.starts_with('/'));
    let posted = match event.kind {
        // A quiet one, or one a restarted shell is told of again.
        NotificationEventKind::Added => notification.alert,
        // The words may be the same as before: two messages can be.
        NotificationEventKind::Replaced => own.is_some(),
        NotificationEventKind::Closed => false,
    };
    // A desktop has no default tone, and no sound at all without a tone.
    let enabled = policy.phone || policy.tone.starts_with('/');
    if !posted
        || !enabled
        || notification.suppress_sound
        || policy.do_not_disturb
        || policy.on_call
        || matches!(
            notification.category.as_str(),
            "call.incoming" | "call" | "alarm.ringing"
        )
    {
        return Vec::new();
    }
    let mut files = Vec::new();
    files.extend(own.map(PathBuf::from));
    if policy.tone != "none" {
        if policy.tone.starts_with('/') {
            files.push(PathBuf::from(policy.tone));
        }
        if policy.phone {
            files.push(PathBuf::from(DEFAULT_TONE));
        }
    }
    files
}

#[derive(Default)]
pub(super) struct NotificationSounds {
    /// While a sound plays and until the next may start.
    busy: Arc<AtomicBool>,
}

impl NotificationSounds {
    /// Plays the first of `files` that is a regular file, at `volume` (0 to
    /// 1). Returns at once: files and the player are a thread's business.
    pub(super) fn play(&self, files: Vec<PathBuf>, volume: f64) {
        if files.is_empty() || volume <= 0.0 || self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let busy = Busy(Arc::clone(&self.busy));
        let player = thread::Builder::new()
            .name("denial-sound".into())
            .spawn(move || {
                let _busy = busy;
                crate::cpu_scheduling::normalize_current_worker("notifications");
                let started = Instant::now();
                let Some(file) = files.iter().find(|file| is_regular(file)) else {
                    return;
                };
                if let Err(error) = run(&mut player_command(file, volume), LONGEST) {
                    warn!(%error, file = %file.display(), "could not play a notification sound");
                }
                thread::sleep(MINIMUM_GAP.saturating_sub(started.elapsed()));
            });
        if let Err(error) = player {
            warn!(%error, "could not start the notification sound thread");
        }
    }
}

/// Lets the next sound play once dropped, however its thread ends.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Never a pipe or a device, which could hold the player or make noise.
fn is_regular(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|metadata| metadata.is_file())
}

fn player_command(file: &Path, volume: f64) -> Command {
    // pw-play takes a linear amplitude; a volume as the ear and every slider
    // here have it is its cube root.
    let amplitude = volume.clamp(0.0, 1.0).powi(3);
    let mut command = Command::new(PLAYER);
    command
        .arg("--media-role=Notification")
        .arg(format!("--volume={amplitude:.4}"))
        .arg(file)
        // pw-play reads the volume with the locale's decimal separator.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Out of the compositor's signal group. No `pre_exec`, here or
        // elsewhere: with one, the standard library forks, which copies the
        // compositor's page tables while its other threads wait.
        .process_group(0);
    command
}

/// Runs `command` to its end, or for `longest`.
fn run(command: &mut Command, longest: Duration) -> io::Result<()> {
    let mut child = command.spawn()?;
    crate::memory_protection::drop_for_child(child.id());
    if !ended_within(&child, longest) {
        debug!("ending a notification sound that is too long");
        // Fails only when it has just ended.
        let _ = child.kill();
        child.wait()?;
        return Ok(());
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{PLAYER}: {status}")))
    }
}

/// Waits for `child` to end. One that cannot be watched counts as running
/// too long.
fn ended_within(child: &Child, longest: Duration) -> bool {
    let Some(exited) = crate::flutter_runtime::system_command::open_pidfd(child.id()) else {
        return false;
    };
    let deadline = Instant::now() + longest;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut poll_fd = libc::pollfd {
            fd: exited.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd whose descriptor outlives the call.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, left.as_millis() as libc::c_int) };
        if ready >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return ready > 0;
        }
    }
}

#[cfg(test)]
#[path = "notification_sound/tests.rs"]
mod tests;
