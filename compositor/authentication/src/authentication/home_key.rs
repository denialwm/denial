//! The key of an encrypted home, kept by the phone's encryption service
//! (Phonewave's `phonewave-encryption`). Until the PIN is typed after boot
//! the home's files are unreadable and the service's marker says so; the
//! lock screen then sends the PIN to the service instead of checking the
//! record in the home, and Denial reads the home only once it is unlocked.
//!
//! A PIN change goes to the service too, so the PIN that unlocks the home at
//! the next boot is always the one the lock screen takes.

use super::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

/// Exists while the home is encrypted and its key is not unlocked.
pub const LOCKED_MARKER: &str = "/run/phonewave-encryption/locked";
const SOCKET: &str = "/run/phonewave-encryption/unlock.sock";
const LIMIT: Duration = Duration::from_secs(20);
const REPLY_SIZE: usize = 24;

const STATUS: u32 = 1;
const UNLOCK: u32 = 2;
const CHANGE: u32 = 3;
const RESET: u32 = 4;
const CHECK: u32 = 9;

const UNLOCKED: u32 = 2;
const HELD: u32 = 8;

static LOCKED: AtomicBool = AtomicBool::new(false);
static JUST_UNLOCKED: AtomicBool = AtomicBool::new(false);

/// Reads the marker once, at startup, before anything reads the home.
pub fn initialize() -> bool {
    let locked = Path::new(LOCKED_MARKER).exists();
    LOCKED.store(locked, Ordering::Release);
    locked
}

/// The home was locked when Denial started and has not been unlocked since.
pub fn locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

/// True once, after the PIN unlocked the home: the compositor then reads it.
pub fn take_unlocked() -> bool {
    JUST_UNLOCKED.swap(false, Ordering::AcqRel)
}

fn mark_unlocked() {
    if LOCKED.swap(false, Ordering::AcqRel) {
        JUST_UNLOCKED.store(true, Ordering::Release);
        denial_platform::loop_wake::wake();
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    /// The PIN or password is wrong.
    Rejected,
    /// Too many wrong PINs: wait this long.
    Throttled(u32),
    /// The service does not hold the key this boot, so only the current PIN
    /// can set a new one.
    NotHeld,
    Unavailable(io::Error),
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected => formatter.write_str("the encryption service refused the credential"),
            Self::Throttled(ms) => write!(formatter, "the encryption service waits {ms} ms"),
            Self::NotHeld => formatter
                .write_str("the encryption service needs the current PIN until the phone restarts"),
            Self::Unavailable(error) => write!(formatter, "the encryption service failed: {error}"),
        }
    }
}

impl Error for Failure {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Status {
    pub(super) unlocked: bool,
    pub(super) held: bool,
    pub(super) pin_length: u32,
}

struct Reply {
    status: i32,
    wait_ms: u32,
    flags: u32,
    pin_length: u32,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn call(op: u32, first: &[u8], second: &[u8]) -> io::Result<Reply> {
    let mut stream = UnixStream::connect(SOCKET)?;
    stream.set_read_timeout(Some(LIMIT))?;
    stream.set_write_timeout(Some(LIMIT))?;
    let mut request = Vec::with_capacity(24 + first.len() + second.len());
    request.extend_from_slice(b"PWEN1\0\0\0");
    request.extend_from_slice(&op.to_le_bytes());
    request.extend_from_slice(&(first.len() as u32).to_le_bytes());
    request.extend_from_slice(&(second.len() as u32).to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    request.extend_from_slice(first);
    request.extend_from_slice(second);
    let written = stream.write_all(&request);
    erase_bytes(&mut request);
    written?;
    let mut bytes = [0u8; REPLY_SIZE];
    stream.read_exact(&mut bytes)?;
    if &bytes[..8] != b"PWER1\0\0\0" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid encryption service reply",
        ));
    }
    Ok(Reply {
        status: u32_at(&bytes, 8) as i32,
        wait_ms: u32_at(&bytes, 12),
        flags: u32_at(&bytes, 16),
        pin_length: u32_at(&bytes, 20),
    })
}

fn outcome(reply: Reply) -> Result<(), Failure> {
    match reply.status {
        0 => Ok(()),
        status if status == -libc::EACCES => Err(Failure::Rejected),
        status if status == -libc::EAGAIN => Err(Failure::Throttled(reply.wait_ms.max(1))),
        status if status == -libc::ENOKEY => Err(Failure::NotHeld),
        status => Err(Failure::Unavailable(io::Error::from_raw_os_error(
            status.saturating_neg(),
        ))),
    }
}

/// The service's state, or None where the phone has no encrypted home.
pub(super) fn status() -> Option<Status> {
    let reply = call(STATUS, &[], &[]).ok()?;
    (reply.status == 0 && reply.flags & 1 != 0).then_some(Status {
        unlocked: reply.flags & UNLOCKED != 0,
        held: reply.flags & HELD != 0,
        pin_length: reply.pin_length,
    })
}

/// Unlocks the home with `pin`.
pub(super) fn unlock(pin: &[u8]) -> Result<(), Failure> {
    outcome(call(UNLOCK, pin, &[]).map_err(Failure::Unavailable)?)?;
    mark_unlocked();
    Ok(())
}

/// Seals the home's key with `desired` once `current` proves itself; an
/// empty PIN is the PIN off.
pub(super) fn change(current: &[u8], desired: &[u8]) -> Result<(), Failure> {
    outcome(call(CHANGE, current, desired).map_err(Failure::Unavailable)?)
}

/// Seals the home's key with `desired`, the service checking the account
/// password as root; an empty PIN is the PIN off.
pub(super) fn reset(password: &[u8], desired: &[u8]) -> Result<(), Failure> {
    outcome(call(RESET, password, desired).map_err(Failure::Unavailable)?)
}

/// Whether the service could seal the key now as the next PIN would seal
/// it. Asked before Gatekeeper changes the PIN: a key sealed in TrustZone
/// follows Gatekeeper's secure ID, and a PIN set with the account password
/// gives Gatekeeper a new one that the seal must reach before a restart.
pub(super) fn check() -> Result<(), Failure> {
    outcome(call(CHECK, &[], &[]).map_err(Failure::Unavailable)?)
}

/// Asks again after a failure that is no answer about the credential: the
/// PIN in Gatekeeper has changed already, and the home's seal has to follow
/// it in this boot.
pub(super) fn retried(mut call: impl FnMut() -> Result<(), Failure>) -> Result<(), Failure> {
    let mut attempt = 1;
    loop {
        match call() {
            Err(Failure::Unavailable(error)) if attempt < 3 => {
                warn!(%error, attempt, "the encryption service failed, asking again");
                std::thread::sleep(Duration::from_millis(500));
                attempt += 1;
            }
            result => return result,
        }
    }
}
