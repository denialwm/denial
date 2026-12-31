//! Which client the person pressed last, and what.
//!
//! A client may bring a window to the front for the person using it. Its
//! `xdg_activation_v1` token names the event it acts on by serial, and a
//! serial alone says little: every client also gets some without being used.
//! So the presses Denial delivered are kept here, those of the client that got
//! the last one. A press in another client ends what they allowed: the person
//! works there now, and no window may come over that.
//!
//! A press the shell takes ends nothing: moving a window or looking at the
//! overview is no use of another client. Where the shell leads to one, the
//! first press or text there counts.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::Serial;
use smithay::wayland::seat::WaylandFocus;

use super::{WaylandFrontend, XDG_ACTIVATION_TOKEN_LIFETIME};

/// Enough for the last presses before the person moved on: a client they still
/// type in has the keyboard.
const MAX_RECENT_PRESSES: usize = 16;

/// The newest key, button, finger and pen presses of the client that received
/// the last one.
#[derive(Debug, Default)]
pub(super) struct RecentPresses {
    client: Option<ClientId>,
    presses: VecDeque<(Serial, Instant)>,
}

impl RecentPresses {
    /// `client` received a press: those of any other are over.
    fn pressed_in(&mut self, client: ClientId) {
        if self.client.as_ref() != Some(&client) {
            self.client = Some(client);
            self.presses.clear();
        }
    }

    fn note(&mut self, client: ClientId, serial: Serial, now: Instant) {
        self.pressed_in(client);
        if self.presses.len() == MAX_RECENT_PRESSES {
            self.presses.pop_front();
        }
        self.presses.push_back((serial, now));
    }

    /// Whether `serial` is that of a press in `client` at most `max_age` old,
    /// or of an event after one. Toolkits also send the serial of the release,
    /// or of the pointer entering what a closing menu uncovers.
    fn account_for(
        &self,
        client: &ClientId,
        serial: Serial,
        now: Instant,
        max_age: Duration,
    ) -> bool {
        self.client.as_ref() == Some(client)
            && self.presses.iter().any(|(press, at)| {
                now.saturating_duration_since(*at) <= max_age && serial.is_no_older_than(press)
            })
    }
}

impl WaylandFrontend {
    /// Remembers a press delivered to `surface`. A widget keeps its own: each
    /// opens one thing.
    pub(super) fn note_client_press(&mut self, surface: &WlSurface, serial: Serial) {
        let now = Instant::now();
        let client = surface.client().map(|client| client.id());
        if let Some(widget_id) = self.widgets.widget_id_for_surface(surface) {
            self.widgets.note_input_serial(widget_id, serial, now);
            if let Some(client) = client {
                self.recent_presses.pressed_in(client);
            }
        } else if let Some(client) = client {
            self.recent_presses.note(client, serial, now);
        }
    }

    /// Remembers text written in `surface` through an input method or the
    /// shell's keyboard, which take the presses themselves.
    pub(super) fn note_client_text(&mut self, surface: &WlSurface) {
        if let Some(client) = surface.client() {
            self.recent_presses.pressed_in(client.id());
        }
    }

    /// Whether the person is using `client`, so that it may pass the focus on
    /// for the event `serial` names: it has the keyboard, or was pressed a
    /// moment ago and no other client since.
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
            || self.recent_presses.account_for(
                &client.id(),
                serial,
                Instant::now(),
                XDG_ACTIVATION_TOKEN_LIFETIME,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    const MAX_AGE: Duration = Duration::from_secs(10);

    fn clients<const N: usize>() -> [ClientId; N] {
        let mut display = Display::<()>::new().unwrap().handle();
        std::array::from_fn(|_| {
            let (_, server) = UnixStream::pair().unwrap();
            display.insert_client(server, Arc::new(())).unwrap().id()
        })
    }

    #[test]
    fn a_recent_press_accounts_for_itself_and_what_follows_it() {
        let [app] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(app.clone(), Serial::from(40), now);

        assert!(presses.account_for(&app, Serial::from(40), now, MAX_AGE));
        assert!(presses.account_for(&app, Serial::from(43), now, MAX_AGE));
        assert!(!presses.account_for(&app, Serial::from(39), now, MAX_AGE));
    }

    #[test]
    fn a_client_nobody_pressed_accounts_for_nothing() {
        let [app, other] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        assert!(!presses.account_for(&app, Serial::from(40), now, MAX_AGE));

        presses.note(other, Serial::from(40), now);
        assert!(!presses.account_for(&app, Serial::from(40), now, MAX_AGE));
    }

    #[test]
    fn a_press_in_another_client_ends_the_ones_before_it() {
        let [slow, typing] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(slow.clone(), Serial::from(40), now);
        presses.note(typing.clone(), Serial::from(50), now);

        assert!(!presses.account_for(&slow, Serial::from(40), now, MAX_AGE));
        assert!(!presses.account_for(&slow, Serial::from(60), now, MAX_AGE));
        assert!(presses.account_for(&typing, Serial::from(50), now, MAX_AGE));

        // Used again, it may; its older press stays over.
        presses.note(slow.clone(), Serial::from(70), now);
        assert!(presses.account_for(&slow, Serial::from(70), now, MAX_AGE));
        assert!(!presses.account_for(&slow, Serial::from(40), now, MAX_AGE));
    }

    #[test]
    fn a_press_on_a_widget_ends_another_client_s_and_not_its_own() {
        let [app, other] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(app.clone(), Serial::from(40), now);
        presses.pressed_in(app.clone());
        assert!(presses.account_for(&app, Serial::from(40), now, MAX_AGE));

        presses.pressed_in(other.clone());
        assert!(!presses.account_for(&app, Serial::from(40), now, MAX_AGE));
        assert!(!presses.account_for(&other, Serial::from(60), now, MAX_AGE));
    }

    #[test]
    fn an_old_press_accounts_for_nothing() {
        let [app] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        presses.note(app.clone(), Serial::from(40), now);

        let later = now + MAX_AGE + Duration::from_millis(1);
        assert!(!presses.account_for(&app, Serial::from(40), later, MAX_AGE));

        // A new press does not vouch for the old one.
        presses.note(app.clone(), Serial::from(90), later);
        assert!(!presses.account_for(&app, Serial::from(40), later, MAX_AGE));
        assert!(presses.account_for(&app, Serial::from(90), later, MAX_AGE));
    }

    #[test]
    fn typing_does_not_push_out_the_newest_presses() {
        let [app] = clients();
        let now = Instant::now();
        let mut presses = RecentPresses::default();
        for serial in 0..100 {
            presses.note(app.clone(), Serial::from(serial), now);
        }

        assert_eq!(presses.presses.len(), MAX_RECENT_PRESSES);
        assert!(presses.account_for(&app, Serial::from(90), now, MAX_AGE));
        assert!(!presses.account_for(&app, Serial::from(10), now, MAX_AGE));
    }
}
