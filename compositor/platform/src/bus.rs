//! deniald's shared D-Bus system and session connections.
//!
//! Long-lived D-Bus clients share one connection per bus, and with it one
//! socket and one zbus executor thread. Its calls are bounded by
//! [`CALL_TIMEOUT`]. A client that needs another bound or a connection of its
//! own builds one: haptics drops stale taps after 250 ms, a fingerprint verify
//! keeps old signals out of a retry, and an interactive power action waits for
//! polkit.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Bus services answer at once, or after D-Bus activation within this.
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

static SYSTEM: Mutex<Option<zbus::Connection>> = Mutex::new(None);
static SESSION: Mutex<Option<zbus::Connection>> = Mutex::new(None);

/// The shared system bus connection, opened on first use and again once the
/// bus has closed it.
pub async fn system() -> zbus::Result<zbus::Connection> {
    shared(&SYSTEM, zbus::connection::Builder::system).await
}

/// [`system`] for blocking clients.
pub fn blocking_system() -> zbus::Result<zbus::blocking::Connection> {
    async_io::block_on(system()).map(Into::into)
}

/// The shared session bus connection, opened on first use and again once the
/// bus has closed it.
pub async fn session() -> zbus::Result<zbus::Connection> {
    shared(&SESSION, zbus::connection::Builder::session).await
}

/// [`session`] for blocking clients.
pub fn blocking_session() -> zbus::Result<zbus::blocking::Connection> {
    async_io::block_on(session()).map(Into::into)
}

async fn shared(
    slot: &Mutex<Option<zbus::Connection>>,
    builder: fn() -> zbus::Result<zbus::connection::Builder<'static>>,
) -> zbus::Result<zbus::Connection> {
    if let Some(connection) = open(slot) {
        return Ok(connection);
    }
    let connection = builder()?.method_timeout(CALL_TIMEOUT).build().await?;
    let mut shared = slot.lock().unwrap_or_else(PoisonError::into_inner);
    // Two first users may race; the later one drops its connection.
    match shared.as_ref().filter(|existing| !existing.is_closed()) {
        Some(existing) => Ok(existing.clone()),
        None => Ok(shared.insert(connection).clone()),
    }
}

fn open(slot: &Mutex<Option<zbus::Connection>>) -> Option<zbus::Connection> {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|connection| !connection.is_closed())
        .cloned()
}
