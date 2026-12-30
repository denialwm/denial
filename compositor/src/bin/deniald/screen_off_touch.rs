//! Raw touchscreen contacts do not wake a powered-off display, nor reach one
//! lit only to draw the always-on clock. Remember their slots through a later
//! independent wake so an orphan motion/up cannot enter UI. A contact that was
//! down before its display went dark is over there: what it touched hears of it
//! once, as a cancellation, since its release never comes.
use std::collections::{HashMap, HashSet};

use denial_core::topology::OutputId;

#[derive(Clone, Copy)]
pub(super) enum Event {
    Down(i32),
    Motion(i32),
    Up(i32),
    Cancel,
    Frame,
}

#[derive(Default)]
pub(super) struct Filter {
    held: HashSet<(String, i32)>,
    /// The contacts that entered UI, with the display each is on.
    live: HashMap<(String, i32), Option<OutputId>>,
    /// Contacts that entered UI and left a dark display since.
    lifted: Vec<i32>,
    /// A display lit only to draw the always-on clock.
    dark: bool,
}

impl Filter {
    pub(super) fn remove_device(&mut self, device: &str) {
        self.held.retain(|(name, _)| name != device);
        self.live.retain(|(name, _), _| name != device);
    }

    /// Whether [`Self::take_darkened`] has anything to look at.
    pub(super) fn has_contacts(&self) -> bool {
        !self.live.is_empty() || !self.lifted.is_empty()
    }

    /// The contacts whose display went dark since the last call, for the
    /// caller to cancel in UI.
    pub(super) fn take_darkened(&mut self, lit: impl Fn(OutputId) -> bool) -> Vec<i32> {
        let mut slots = std::mem::take(&mut self.lifted);
        self.live.retain(|(_, slot), output| {
            let stays = output.is_none_or(&lit);
            if !stays {
                slots.push(*slot);
            }
            stays
        });
        slots
    }

    pub(super) fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
    }

    pub(super) fn suppress(
        &mut self,
        device: &str,
        output: Option<OutputId>,
        event: Event,
        powered: bool,
    ) -> bool {
        let powered = powered && !self.dark;
        let blocked = self.held.iter().any(|(name, _)| name == device);
        match event {
            Event::Down(slot) | Event::Motion(slot) => {
                if !powered || blocked {
                    let contact = (device.to_owned(), slot);
                    if self.live.remove(&contact).is_some() {
                        self.lifted.push(slot);
                    }
                    self.held.insert(contact);
                    true
                } else {
                    if matches!(event, Event::Down(_)) {
                        self.live.insert((device.to_owned(), slot), output);
                    }
                    false
                }
            }
            Event::Up(slot) => {
                let contact = (device.to_owned(), slot);
                let entered = self.live.remove(&contact).is_some();
                let suppressed = self.held.remove(&contact) || !powered;
                if entered && suppressed {
                    self.lifted.push(slot);
                }
                suppressed
            }
            Event::Cancel => {
                let suppressed = blocked || !powered;
                if suppressed {
                    let live = self.live.keys().filter(|(name, _)| name == device);
                    self.lifted.extend(live.map(|(_, slot)| *slot));
                }
                self.remove_device(device);
                suppressed
            }
            Event::Frame => blocked || !powered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screen_off_contact_stays_quarantined_after_power_button_wake() {
        let mut f = Filter::default();
        assert!(f.suppress("touch", None, Event::Down(0), false));
        assert!(f.suppress("touch", None, Event::Motion(0), true));
        assert!(f.suppress("touch", None, Event::Frame, true));
        assert!(f.suppress("touch", None, Event::Up(0), true));
        assert!(!f.suppress("touch", None, Event::Down(0), true));
    }
    #[test]
    fn contact_during_an_always_on_refresh_stays_quarantined() {
        let mut f = Filter::default();
        f.set_dark(true);
        assert!(f.suppress("touch", None, Event::Down(0), true));
        f.set_dark(false);
        assert!(f.suppress("touch", None, Event::Motion(0), true));
        assert!(f.suppress("touch", None, Event::Up(0), true));
        assert!(!f.suppress("touch", None, Event::Down(0), true));
    }
    #[test]
    fn lit_touchscreen_is_independent_of_another_sleeping_touchscreen() {
        let mut f = Filter::default();
        assert!(f.suppress("sleep", None, Event::Down(0), false));
        assert!(!f.suppress("lit", None, Event::Down(0), true));
        assert!(!f.suppress("lit", None, Event::Up(0), true));
        assert!(f.suppress("sleep", None, Event::Up(0), false));
    }
    #[test]
    fn multitouch_removal_and_cancel_reset_only_the_relevant_device() {
        let mut f = Filter::default();
        assert!(f.suppress("a", None, Event::Down(0), false));
        assert!(f.suppress("a", None, Event::Down(1), true));
        assert!(f.suppress("b", None, Event::Down(0), false));
        assert!(f.suppress("a", None, Event::Up(0), true));
        assert!(f.suppress("a", None, Event::Up(1), true));
        assert!(!f.suppress("a", None, Event::Down(2), true));
        assert!(f.suppress("b", None, Event::Cancel, true));
        assert!(!f.suppress("b", None, Event::Down(1), true));
        f.remove_device("a");
        assert!(!f.suppress("a", None, Event::Down(0), true));
    }
    #[test]
    fn a_contact_is_cancelled_once_when_its_display_goes_dark() {
        let phone = Some(OutputId(1));
        let desk = Some(OutputId(2));
        let mut f = Filter::default();
        assert!(!f.suppress("phone", phone, Event::Down(0), true));
        assert!(!f.suppress("desk", desk, Event::Down(3), true));
        assert!(f.take_darkened(|_| true).is_empty());
        // A resting finger sends nothing: the display alone ends it.
        assert_eq!(f.take_darkened(|output| Some(output) != phone), [0]);
        assert!(f.take_darkened(|output| Some(output) != phone).is_empty());
        assert!(f.suppress("phone", phone, Event::Up(0), false));
        assert!(f.take_darkened(|output| Some(output) != phone).is_empty());
        assert!(!f.suppress("desk", desk, Event::Up(3), true));
        assert!(!f.suppress("phone", phone, Event::Down(0), true));
    }
    #[test]
    fn a_contact_that_moves_or_lifts_in_the_dark_is_cancelled_too() {
        let phone = Some(OutputId(1));
        for last in [Event::Motion(0), Event::Up(0), Event::Cancel] {
            let mut f = Filter::default();
            assert!(!f.suppress("phone", phone, Event::Down(0), true));
            assert!(f.suppress("phone", phone, last, false));
            assert_eq!(f.take_darkened(|_| false), [0]);
            assert!(f.take_darkened(|_| false).is_empty());
        }
        let mut f = Filter::default();
        assert!(!f.suppress("phone", phone, Event::Down(0), true));
        assert!(!f.suppress("phone", phone, Event::Up(0), true));
        assert!(f.take_darkened(|_| false).is_empty());
    }
}
