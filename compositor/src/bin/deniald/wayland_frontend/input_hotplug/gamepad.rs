//! Gamepads keep the session awake. libinput leaves them to the compositor,
//! so deniald reads their evdev nodes itself, read only and never grabbed.
//! They keep a lit screen on, but only the home button lights a dark one:
//! a pocket presses a phone's shoulder triggers, a bag a controller's
//! buttons.
//! No seat backend hands out joydev nodes (`js*`): logind and seatd open
//! evdev, DRM and a few others, and revoke what they gave on a pause.

use std::cell::RefCell;
use std::collections::HashSet;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::reexports::rustix::{fs::OFlags, io as rustix_io};
use smithay::reexports::udev;
use tracing::{debug, info, warn};

use super::super::super::RuntimeState;

/// Device types libinput keeps a node for. A seat device has one taker, so
/// a joystick node that is also one of these stays libinput's.
const LIBINPUT_TYPES: [&str; 10] = [
    "ID_INPUT_KEY",
    "ID_INPUT_KEYBOARD",
    "ID_INPUT_MOUSE",
    "ID_INPUT_POINTINGSTICK",
    "ID_INPUT_TOUCHPAD",
    "ID_INPUT_TOUCHSCREEN",
    "ID_INPUT_TABLET",
    "ID_INPUT_TABLET_PAD",
    "ID_INPUT_SWITCH",
    "ID_INPUT_TRACKBALL",
];

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
/// The home (guide) button.
const BTN_MODE: usize = 0x13c;
const ABS_CNT: usize = 0x40;
/// joydev's activity step, 512 on its ±32767 scale, as a share of an axis'
/// own range: a 16-bit stick moves 512, an 8-bit trigger or a hat 1.
const ACTIVITY_STEP: i64 = 512;
const JOYDEV_RANGE: i64 = 65_534;

/// Whether udev's properties make a node a gamepad that libinput leaves.
fn is_gamepad(has: impl Fn(&str) -> bool) -> bool {
    has("ID_INPUT_JOYSTICK") && !LIBINPUT_TYPES.iter().any(|kind| has(kind))
}

/// The gamepad evdev nodes of the input subsystem now.
fn gamepad_nodes() -> std::io::Result<Vec<PathBuf>> {
    let mut enumerator = udev::Enumerator::new()?;
    enumerator.match_subsystem("input")?;
    enumerator.match_property("ID_INPUT_JOYSTICK", "1")?;
    Ok(enumerator
        .scan_devices()?
        .filter(|device| {
            device
                .sysname()
                .to_str()
                .is_some_and(|name| name.starts_with("event"))
        })
        .filter(|device| {
            is_gamepad(|property| {
                device
                    .property_value(property)
                    .is_some_and(|value| value == "1")
            })
        })
        .filter_map(|device| device.devnode().map(Path::to_path_buf))
        .collect())
}

/// The scan `input_hotplug` runs: watches every gamepad node not watched
/// yet.
pub(super) fn scan(
    handle: &LoopHandle<'static, RuntimeState>,
    session: LibSeatSession,
) -> Box<dyn FnMut()> {
    let watched = Rc::new(RefCell::new(HashSet::new()));
    let handle = handle.clone();
    Box::new(move || {
        let nodes = match gamepad_nodes() {
            Ok(nodes) => nodes,
            Err(error) => {
                debug!(%error, "could not list gamepads");
                return;
            }
        };
        for path in nodes {
            if watched.borrow().contains(&path) {
                continue;
            }
            if let Err(error) = watch(&handle, session.clone(), watched.clone(), path.clone()) {
                debug!(%error, device = %path.display(), "could not watch gamepad for idle activity");
            }
        }
    })
}

fn watch(
    handle: &LoopHandle<'static, RuntimeState>,
    mut session: LibSeatSession,
    watched: Rc<RefCell<HashSet<PathBuf>>>,
    path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let fd = session.open(&path, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK)?;
    let axes = Axes::read(fd.as_fd());
    watched.borrow_mut().insert(path.clone());
    info!(device = %path.display(), "watching gamepad for idle activity");
    let device = SeatGamepadFd {
        fd: Some(fd),
        session,
        path,
        watched,
        axes: RefCell::new(axes),
    };
    handle.insert_source(
        Generic::new(device, Interest::READ, Mode::Level),
        |_, device, state| {
            let mut buffer = [0u8; EVENT_BYTES * 64];
            let mut activity = Activity::default();
            loop {
                match rustix_io::read(device.as_fd(), &mut buffer) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(read) => {
                        activity = activity.and(events_activity(
                            &buffer[..read],
                            &mut device.as_ref().axes.borrow_mut(),
                        ));
                    }
                    Err(rustix_io::Errno::AGAIN) => break,
                    // Unplugged, or revoked by a session pause; the resume
                    // rescan opens it again.
                    Err(rustix_io::Errno::NODEV) => return Ok(PostAction::Remove),
                    Err(error) => {
                        warn!(%error, "gamepad idle-activity source stopped");
                        return Ok(PostAction::Remove);
                    }
                }
            }
            if activity.home || (activity.any && !screen_dark(state)) {
                state.note_user_activity();
            }
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}

/// Whether a screen is off (or showing only the always-on picture), which
/// gamepad input other than home leaves so.
fn screen_dark(state: &RuntimeState) -> bool {
    state.output_wake_needed() || super::super::input::phone_panel_dark(state)
}

/// What a read of gamepad events amounts to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Activity {
    /// A button, or an axis that moved its step: keeps a lit screen on.
    any: bool,
    /// The home button went down: lights a dark screen too.
    home: bool,
}

impl Activity {
    fn and(self, other: Self) -> Self {
        Self {
            any: self.any || other.any,
            home: self.home || other.home,
        }
    }
}

struct SeatGamepadFd {
    fd: Option<OwnedFd>,
    session: LibSeatSession,
    path: PathBuf,
    watched: Rc<RefCell<HashSet<PathBuf>>>,
    axes: RefCell<Axes>,
}

impl AsFd for SeatGamepadFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd
            .as_ref()
            .expect("gamepad fd is unavailable before drop")
            .as_fd()
    }
}

impl Drop for SeatGamepadFd {
    fn drop(&mut self) {
        self.watched.borrow_mut().remove(&self.path);
        if let Some(fd) = self.fd.take()
            && let Err(error) = self.session.close(fd)
        {
            debug!(%error, device = %self.path.display(), "could not close gamepad seat device");
        }
    }
}

/// Where each absolute axis last counted, and how far it must move to
/// count again.
#[derive(Clone, Copy)]
struct Axes {
    last: [i32; ABS_CNT],
    step: [i32; ABS_CNT],
    known: [bool; ABS_CNT],
}

impl Default for Axes {
    fn default() -> Self {
        Self {
            last: [0; ABS_CNT],
            step: [1; ABS_CNT],
            known: [false; ABS_CNT],
        }
    }
}

/// `struct input_absinfo`.
#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// `_IOR('E', nr, size)`.
const fn evdev_read(nr: u32, size: usize) -> u32 {
    (2 << 30) | ((size as u32) << 16) | (('E' as u32) << 8) | nr
}

impl Axes {
    /// Each axis' position now as its baseline, and its step from its range.
    fn read(fd: BorrowedFd<'_>) -> Self {
        let mut axes = Self::default();
        let mut bits = [0u8; ABS_CNT / 8];
        // SAFETY: EVIOCGBIT(EV_ABS) writes at most `bits.len()` bytes.
        let read = unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                evdev_read(0x20 + u32::from(EV_ABS), bits.len()) as _,
                bits.as_mut_ptr(),
            )
        };
        if read < 0 {
            return axes;
        }
        for axis in 0..ABS_CNT {
            if bits[axis / 8] & (1 << (axis % 8)) == 0 {
                continue;
            }
            let mut info = AbsInfo::default();
            // SAFETY: EVIOCGABS writes one `struct input_absinfo`.
            let read = unsafe {
                libc::ioctl(
                    fd.as_raw_fd(),
                    evdev_read(0x40 + axis as u32, size_of::<AbsInfo>()) as _,
                    &mut info,
                )
            };
            if read >= 0 {
                axes.learn(axis, &info);
            }
        }
        axes
    }

    fn learn(&mut self, axis: usize, info: &AbsInfo) {
        self.last[axis] = info.value;
        self.step[axis] = activity_step(info.minimum, info.maximum);
        self.known[axis] = true;
    }
}

fn activity_step(minimum: i32, maximum: i32) -> i32 {
    let range = i64::from(maximum) - i64::from(minimum);
    (range * ACTIVITY_STEP / JOYDEV_RANGE).clamp(1, i64::from(i32::MAX)) as i32
}

const EVENT_BYTES: usize = size_of::<libc::input_event>();

/// Any button counts; an axis counts once it moved its step from where it
/// last counted. An axis without a known position takes its first value as
/// the baseline. A press of home is noted apart.
fn events_activity(bytes: &[u8], axes: &mut Axes) -> Activity {
    let mut activity = Activity::default();
    for event in bytes.as_chunks::<EVENT_BYTES>().0 {
        // The time comes first; type, code and value close the struct.
        let kind = u16::from_ne_bytes([event[EVENT_BYTES - 8], event[EVENT_BYTES - 7]]);
        let code = usize::from(u16::from_ne_bytes([
            event[EVENT_BYTES - 6],
            event[EVENT_BYTES - 5],
        ]));
        let value = i32::from_ne_bytes([
            event[EVENT_BYTES - 4],
            event[EVENT_BYTES - 3],
            event[EVENT_BYTES - 2],
            event[EVENT_BYTES - 1],
        ]);
        match kind {
            EV_KEY => {
                activity.any = true;
                activity.home |= code == BTN_MODE && value == 1;
            }
            EV_ABS if code < ABS_CNT => {
                if !axes.known[code] {
                    axes.last[code] = value;
                    axes.known[code] = true;
                } else if i64::from(value).abs_diff(i64::from(axes.last[code]))
                    >= axes.step[code] as u64
                {
                    axes.last[code] = value;
                    activity.any = true;
                }
            }
            _ => {}
        }
    }
    activity
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u16, code: u16, value: i32) -> [u8; EVENT_BYTES] {
        let mut bytes = [0u8; EVENT_BYTES];
        bytes[EVENT_BYTES - 8..EVENT_BYTES - 6].copy_from_slice(&kind.to_ne_bytes());
        bytes[EVENT_BYTES - 6..EVENT_BYTES - 4].copy_from_slice(&code.to_ne_bytes());
        bytes[EVENT_BYTES - 4..].copy_from_slice(&value.to_ne_bytes());
        bytes
    }

    fn stick() -> Axes {
        let mut axes = Axes::default();
        axes.learn(
            0,
            &AbsInfo {
                value: 0,
                minimum: -32768,
                maximum: 32767,
                ..AbsInfo::default()
            },
        );
        axes.learn(
            2,
            &AbsInfo {
                value: 0,
                minimum: 0,
                maximum: 255,
                ..AbsInfo::default()
            },
        );
        axes
    }

    #[test]
    fn the_event_layout_matches_the_kernel() {
        let event = libc::input_event {
            time: libc::timeval {
                tv_sec: 1,
                tv_usec: 2,
            },
            type_: EV_ABS,
            code: 5,
            value: -7,
        };
        // SAFETY: input_event is plain old data of EVENT_BYTES bytes.
        let bytes: [u8; EVENT_BYTES] = unsafe { std::mem::transmute(event) };
        assert_eq!(
            bytes[EVENT_BYTES - 8..],
            super::tests::event(EV_ABS, 5, -7)[EVENT_BYTES - 8..]
        );
    }

    #[test]
    fn buttons_count_and_axes_count_after_their_step() {
        let mut axes = stick();
        assert!(events_activity(&event(EV_KEY, 0x130, 1), &mut axes).any);
        assert!(events_activity(&event(EV_KEY, 0x130, 0), &mut axes).any);
        // A stick's step is joydev's 512, an 8-bit trigger's 1.
        assert!(!events_activity(&event(EV_ABS, 0, 400), &mut axes).any);
        assert!(events_activity(&event(EV_ABS, 0, 600), &mut axes).any);
        assert!(!events_activity(&event(EV_ABS, 0, 900), &mut axes).any);
        assert!(!events_activity(&event(EV_ABS, 2, 0), &mut axes).any);
        assert!(events_activity(&event(EV_ABS, 2, 1), &mut axes).any);
        // Sync events and axes past the table never count.
        assert!(!events_activity(&event(0, 0, 0), &mut axes).any);
        assert!(!events_activity(&event(EV_ABS, 0x40, 9999), &mut axes).any);
    }

    #[test]
    fn only_a_press_of_home_lights_a_dark_screen() {
        let mut axes = stick();
        let home = events_activity(&event(EV_KEY, BTN_MODE as u16, 1), &mut axes);
        assert!(home.any && home.home);
        let release = events_activity(&event(EV_KEY, BTN_MODE as u16, 0), &mut axes);
        assert!(release.any && !release.home);
        let south = events_activity(&event(EV_KEY, 0x130, 1), &mut axes);
        assert!(south.any && !south.home);
        let stick = events_activity(&event(EV_ABS, 0, 600), &mut axes);
        assert!(stick.any && !stick.home);
    }

    #[test]
    fn an_unknown_axis_takes_its_first_value_as_baseline() {
        let mut axes = Axes::default();
        assert!(!events_activity(&event(EV_ABS, 16, -1), &mut axes).any);
        assert!(!events_activity(&event(EV_ABS, 16, -1), &mut axes).any);
        assert!(events_activity(&event(EV_ABS, 16, 0), &mut axes).any);
    }

    #[test]
    fn steps_scale_with_the_axis_range() {
        assert_eq!(activity_step(-32768, 32767), 512);
        assert_eq!(activity_step(0, 255), 1);
        assert_eq!(activity_step(-1, 1), 1);
        assert_eq!(activity_step(0, 1023), 7);
        assert_eq!(activity_step(i32::MIN, i32::MAX), 33_555_456);
    }

    #[test]
    fn only_gamepads_libinput_leaves_are_taken() {
        let with = |properties: &'static [&'static str]| {
            is_gamepad(move |property| properties.contains(&property))
        };
        assert!(with(&["ID_INPUT", "ID_INPUT_JOYSTICK"]));
        assert!(!with(&["ID_INPUT", "ID_INPUT_KEY"]));
        assert!(!with(&["ID_INPUT_JOYSTICK", "ID_INPUT_KEY"]));
        assert!(!with(&["ID_INPUT_JOYSTICK", "ID_INPUT_MOUSE"]));
        assert!(!with(&["ID_INPUT_JOYSTICK", "ID_INPUT_TOUCHPAD"]));
    }
}
