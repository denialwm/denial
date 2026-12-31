//! Plays what a notification sounds like: its own sound, else the person's
//! `sound.notificationTone`. `docs/protocol/NOTIFICATION_HINTS.md`
//! says what sounds and what does not.
//!
//! A sound is one short run of a player that a thread of its own watches.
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

/// What one of Denial's own tones starts with, in a setting as in
/// `sound-name`. No freedesktop sound name has a colon.
const DENIAL_PREFIX: &str = "denial:";
/// A phone's notification tone, one of Denial's own.
const DEFAULT_TONE: &str = "denial:Notification";
/// Phonewave's denial-sounds plays a file or one of Denial's own tones, which
/// are code in it, at the notification volume whatever the media volume is.
const PLAYER: &str = "denial-sounds";
/// Plays a file where that is not installed, under the media volume. Denial's
/// own tones are silent there.
const FILE_PLAYER: &str = "pw-play";
/// From the start of one sound to the start of the next at the soonest.
const MINIMUM_GAP: Duration = Duration::from_secs(1);
/// A longer file ends here, and so does a player that hangs.
const LONGEST: Duration = Duration::from_secs(10);
/// A player told to end has this long: it puts the output's volume back.
const ENDING: Duration = Duration::from_secs(2);

/// Something to play.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sound {
    File(PathBuf),
    /// One of Denial's own tones, by name.
    Denial(String),
}

impl Sound {
    /// What `tone` names: an absolute path or `denial:NAME`.
    fn named(tone: &str) -> Option<Self> {
        if tone.starts_with('/') {
            Some(Self::File(PathBuf::from(tone)))
        } else {
            tone.strip_prefix(DENIAL_PREFIX)
                .map(|name| Self::Denial(name.to_owned()))
        }
    }
}

/// What decides whether a notification sounds, besides the notification.
#[derive(Clone, Copy, Debug)]
pub(super) struct Policy<'a> {
    /// `sound.notificationTone`: empty for the default, `none`, a path or
    /// `denial:NAME`.
    pub(super) tone: &'a str,
    pub(super) phone: bool,
    pub(super) do_not_disturb: bool,
    /// A call rings or is under way.
    pub(super) on_call: bool,
}

/// What `event` may play, the first that plays; none for a silent one.
pub(super) fn sounds_for(event: &NotificationEvent, policy: Policy<'_>) -> Vec<Sound> {
    let Some(notification) = &event.notification else {
        return Vec::new();
    };
    let own = [&notification.sound_file, &notification.sound_name]
        .into_iter()
        .find_map(|sound| Sound::named(sound));
    let posted = notification.sound.unwrap_or(match event.kind {
        // A quiet one, or one a restarted shell is told of again.
        NotificationEventKind::Added => notification.alert,
        // The words may be the same as before: two messages can be.
        NotificationEventKind::Replaced => own.is_some(),
        NotificationEventKind::Closed => false,
    });
    // A desktop has no default tone, and no sound at all without a tone.
    let chosen = Sound::named(policy.tone);
    let enabled = policy.phone || chosen.is_some();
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
    let default = Some(DEFAULT_TONE)
        .filter(|_| policy.phone && policy.tone != "none")
        .and_then(Sound::named);
    own.into_iter().chain(chosen).chain(default).collect()
}

#[derive(Default)]
pub(super) struct NotificationSounds {
    /// While a sound plays and until the next may start.
    busy: Arc<AtomicBool>,
}

impl NotificationSounds {
    /// Plays the first of `sounds` that plays, at `volume` (0 to 1). Returns
    /// at once: files and the player are a thread's business.
    pub(super) fn play(&self, sounds: Vec<Sound>, volume: f64) {
        if sounds.is_empty() || volume <= 0.0 || self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let busy = Busy(Arc::clone(&self.busy));
        let player = thread::Builder::new()
            .name("denial-sound".into())
            .spawn(move || {
                let _busy = busy;
                crate::cpu_scheduling::normalize_current_worker("notifications");
                let started = Instant::now();
                if !sounds.iter().any(|sound| played(sound, volume)) {
                    return;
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

/// Plays `sound` to its end. False when it cannot be played.
fn played(sound: &Sound, volume: f64) -> bool {
    if matches!(sound, Sound::File(file) if !is_regular(file)) {
        return false;
    }
    let mut result = run(&mut player_command(sound), LONGEST);
    if let Sound::File(file) = sound
        && result.as_ref().is_err_and(is_missing)
    {
        result = run(&mut file_player_command(file, volume), LONGEST);
    }
    match result {
        Ok(()) => true,
        Err(error) if is_missing(&error) => {
            debug!("no {PLAYER}: a notification is silent");
            false
        }
        Err(error) => {
            warn!(%error, ?sound, "could not play a notification sound");
            false
        }
    }
}

fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// Never a pipe or a device, which could hold the player or make noise.
fn is_regular(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|metadata| metadata.is_file())
}

/// It reads the volume from the settings itself.
fn player_command(sound: &Sound) -> Command {
    let mut command = Command::new(PLAYER);
    command.args(["play", "notification"]);
    match sound {
        Sound::File(file) => command.arg(file),
        Sound::Denial(name) => command.arg(name),
    };
    quiet(command)
}

fn file_player_command(file: &Path, volume: f64) -> Command {
    // pw-play takes a linear amplitude; a volume as the ear and every slider
    // here have it is its cube root.
    let amplitude = volume.clamp(0.0, 1.0).powi(3);
    let mut command = Command::new(FILE_PLAYER);
    command
        .arg(file)
        .arg("--media-role=Notification")
        .arg(format!("--volume={amplitude:.4}"))
        // pw-play reads the volume with the locale's decimal separator.
        .env("LC_ALL", "C");
    quiet(command)
}

fn quiet(mut command: Command) -> Command {
    command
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
        // SAFETY: the child is not reaped yet, so the number is its own.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        if !ended_within(&child, ENDING) {
            // Fails only when it has just ended.
            let _ = child.kill();
        }
        child.wait()?;
        return Ok(());
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("the player ended with {status}")))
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
