//! What the person last pressed in each client.
//!
//! A client may bring a window to the front for the person using it. Its
//! `xdg_activation_v1` token names the event it acts on by serial, and a
//! serial alone says little: every client also gets some without being used.
//! So the presses Denial delivered are kept here, by client.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::Serial;
use smithay::wayland::seat::WaylandFocus;

use super::handlers::DenialClientState;
use super::{WaylandFrontend, XDG_ACTIVATION_TOKEN_LIFETIME};

/// Enough for the last presses before the person moved on: a client they still
/// type in has the keyboard.
const MAX_RECENT_PRESSES: usize = 16;

/// The newest key, button, finger and pen presses one client received.
#[derive(Debug, Default)]
pub(super) struct RecentPresses(VecDeque<(Serial, Instant)>);

impl RecentPresses {
    fn note(&mut self, serial: Serial, now: Instant) {
        if self.0.len() == MAX_RECENT_PRESSES {
            self.0.pop_front();
        }
        self.0.push_back((serial, now));
    }

    /// Whether `serial` is that of a press at most `max_age` old, or of an
    /// event after one. Toolkits also send the serial of the release, or of
    /// the pointer entering what a closing menu uncovers.
    fn account_for(&self, serial: Serial, now: Instant, max_age: Duration) -> bool {
        self.0.iter().any(|(press, at)| {
            now.saturating_duration_since(*at) <= max_age && serial.is_no_older_than(press)
        })
    }
}

impl WaylandFrontend {
    /// Remembers a press delivered to `surface`. A widget keeps its own: each
    /// opens one thing.
    pub(super) fn note_client_press(&mut self, surface: &WlSurface, serial: Serial) {
        let now = Instant::now();
        if let Some(widget_id) = self.widgets.widget_id_for_surface(surface) {
            self.widgets.note_input_serial(widget_id, serial, now);
            return;
        }
        let Some(client) = surface.client() else {
            return;
        };
        // Xwayland has other client data, and no activation tokens.
        if let Some(state) = client.get_data::<DenialClientState>() {
            state
                .recent_presses
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .note(serial, now);
        }
    }

    /// Whether the person is using `client`, so that it may pass the focus on
    /// for the event `serial` names: it has the keyboard, or was pressed a
    /// moment ago.
    pub(super) fn client_in_use(&self, client: &Client, serial: Serial) -> bool {
        let has_keyboard = self.seat.get_keyboard().is_some_and(|keyboard| {
            keyboard
                .last_enter()
                .is_some_and(|enter| serial.is_no_older_than(&enter))
                && keyboard
                    .current_focus()
                    .and_then(|focus| focus.wl_surface().and_then(|surface| surface.client()))
                    .is_some_and(|focused| focused == *client)
        });
        has_keyboard
            || client.get_data::<DenialClientState>().is_some_and(|state| {
                state
                    .recent_presses
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .account_for(serial, Instant::now(), XDG_ACTIVATION_TOKEN_LIFETIME)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_AGE: Duration = Duration::from_secs(10);

    #[test]
    fn a_recent_press_accounts_for_itself_and_what_follows_it() {
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(Serial::from(40), now);

        assert!(presses.account_for(Serial::from(40), now, MAX_AGE));
        assert!(presses.account_for(Serial::from(43), now, MAX_AGE));
        assert!(!presses.account_for(Serial::from(39), now, MAX_AGE));
    }

    #[test]
    fn a_client_nobody_pressed_accounts_for_nothing() {
        let presses = RecentPresses::default();

        assert!(!presses.account_for(Serial::from(40), Instant::now(), MAX_AGE));
    }

    #[test]
    fn an_old_press_accounts_for_nothing() {
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(Serial::from(40), now);

        let later = now + MAX_AGE + Duration::from_millis(1);
        assert!(!presses.account_for(Serial::from(40), later, MAX_AGE));

        // A new press does not vouch for the old one.
        presses.note(Serial::from(90), later);
        assert!(!presses.account_for(Serial::from(40), later, MAX_AGE));
        assert!(presses.account_for(Serial::from(90), later, MAX_AGE));
    }

    #[test]
    fn typing_does_not_push_out_the_newest_presses() {
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        for serial in 0..100 {
            presses.note(Serial::from(serial), now);
        }

        assert_eq!(presses.0.len(), MAX_RECENT_PRESSES);
        assert!(presses.account_for(Serial::from(90), now, MAX_AGE));
        assert!(!presses.account_for(Serial::from(10), now, MAX_AGE));
    }
}
