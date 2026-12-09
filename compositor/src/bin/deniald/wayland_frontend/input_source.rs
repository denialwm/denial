//! Libinput source adapter with an explicit end-of-batch edge.
//!
//! Smithay drains every queued libinput event in one `EventSource` callback,
//! but calloop normally exposes only the individual events to the compositor.
//! The final edge lets Denial flush Wayland clients once after the whole batch
//! without adding a timer, wakeup fd, or allocation to the input path.
//!
//! `udev_assign_seat` and `resume` queue a device-added event for every
//! device of the seat, and `suspend` a device-removed event, with nothing to
//! read on libinput's descriptor. Smithay drains the queue only when that
//! descriptor is readable, so after a restart no device existed until some
//! unrelated input or udev event arrived. Before the loop sleeps, the source
//! looks at the head of libinput's queue (a peek that reads nothing) and,
//! while it holds a device event, takes a turn of its own to hand those over
//! as Smithay would. Every other event stays Smithay's.

use std::io;
use std::{
    cell::RefCell,
    collections::HashSet,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    rc::Rc,
};

use smithay::backend::input::{
    Event as InputEventTrait, InputEvent, InputTime, PointerMotionEvent, TouchEvent,
};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::reexports::calloop::{
    self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, generic::Generic};
use smithay::reexports::input::{
    self as libinput, AsRaw as _, Libinput, event::DeviceEvent, event::EventTrait as _,
};
use smithay::reexports::rustix::{fs::OFlags, io as rustix_io};
use smithay::utils::{Logical, Point};
use tracing::{debug, warn};

use super::super::RuntimeState;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CoalescedPointerMotion {
    pub(super) delta: Point<f64, Logical>,
    pub(super) delta_unaccel: Point<f64, Logical>,
    pub(super) time: InputTime,
}

pub(super) enum InputBatchEvent {
    Input(InputEvent<LibinputInputBackend>),
    PointerMotion(CoalescedPointerMotion),
    Complete,
}

#[derive(Default)]
pub(super) struct InputBatchMetadata {
    pub(super) flush_clients: bool,
}

enum BatchCoalesced<T> {
    Pointer(CoalescedPointerMotion),
    Input(T),
}

struct MotionBatchCoalescer<D, T> {
    pending_pointer: Option<(D, CoalescedPointerMotion)>,
    pending_touch: Vec<(D, i32, T)>,
}

impl<D, T> Default for MotionBatchCoalescer<D, T> {
    fn default() -> Self {
        Self {
            pending_pointer: None,
            pending_touch: Vec::new(),
        }
    }
}

impl<D: PartialEq, T> MotionBatchCoalescer<D, T> {
    fn push_pointer(
        &mut self,
        device: D,
        motion: CoalescedPointerMotion,
        emit: &mut impl FnMut(BatchCoalesced<T>),
    ) {
        self.flush_touch(emit);
        match self.pending_pointer.as_mut() {
            Some((pending_device, pending_motion)) if *pending_device == device => {
                pending_motion.delta.x += motion.delta.x;
                pending_motion.delta.y += motion.delta.y;
                pending_motion.delta_unaccel.x += motion.delta_unaccel.x;
                pending_motion.delta_unaccel.y += motion.delta_unaccel.y;
                pending_motion.time = motion.time;
            }
            _ => {
                if let Some((_, previous)) = self.pending_pointer.replace((device, motion)) {
                    emit(BatchCoalesced::Pointer(previous));
                }
            }
        }
    }

    fn push_touch(
        &mut self,
        device: D,
        slot: i32,
        event: T,
        emit: &mut impl FnMut(BatchCoalesced<T>),
    ) {
        self.flush_pointer(emit);
        if let Some((_, _, existing)) = self
            .pending_touch
            .iter_mut()
            .find(|(existing_device, existing_slot, _)| {
                *existing_device == device && *existing_slot == slot
            })
        {
            *existing = event;
        } else {
            self.pending_touch.push((device, slot, event));
        }
    }

    fn flush_pointer(&mut self, emit: &mut impl FnMut(BatchCoalesced<T>)) {
        if let Some((_, motion)) = self.pending_pointer.take() {
            emit(BatchCoalesced::Pointer(motion));
        }
    }

    fn flush_touch(&mut self, emit: &mut impl FnMut(BatchCoalesced<T>)) {
        for (_, _, event) in self.pending_touch.drain(..) {
            emit(BatchCoalesced::Input(event));
        }
    }

    fn flush(&mut self, emit: &mut impl FnMut(BatchCoalesced<T>)) {
        self.flush_pointer(emit);
        self.flush_touch(emit);
    }
}

pub(super) struct LibinputBatchSource {
    inner: LibinputInputBackend,
    context: Libinput,
    /// The turn for device events queued with nothing to read.
    backlog: Option<Token>,
    coalescer: MotionBatchCoalescer<libinput::Device, InputEvent<LibinputInputBackend>>,
}

impl LibinputBatchSource {
    pub(super) fn new(context: Libinput) -> Self {
        Self {
            inner: LibinputInputBackend::new(context.clone()),
            context,
            backlog: None,
            coalescer: MotionBatchCoalescer::default(),
        }
    }

    fn device_event_queued(&self) -> bool {
        // SAFETY: the context lives as long as `self`; the call only reads the
        // type of the queue's head and leaves the queue as it is.
        let head = unsafe { libinput::ffi::libinput_next_event_type(self.context.as_raw_mut()) };
        head == libinput::ffi::libinput_event_type_LIBINPUT_EVENT_DEVICE_ADDED
            || head == libinput::ffi::libinput_event_type_LIBINPUT_EVENT_DEVICE_REMOVED
    }

    /// The queued device events, in order, as Smithay's backend reports them.
    fn drain_device_backlog(&mut self, mut deliver: impl FnMut(InputEvent<LibinputInputBackend>)) {
        while self.device_event_queued() {
            let Some(libinput::Event::Device(event)) = self.context.next() else {
                continue;
            };
            match event {
                DeviceEvent::Added(added) => deliver(InputEvent::DeviceAdded {
                    device: added.device(),
                }),
                DeviceEvent::Removed(removed) => deliver(InputEvent::DeviceRemoved {
                    device: removed.device(),
                }),
                _ => {}
            }
        }
    }
}

impl EventSource for LibinputBatchSource {
    type Event = InputBatchEvent;
    type Metadata = InputBatchMetadata;
    type Ret = ();
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let mut dispatched = false;
        let mut metadata = InputBatchMetadata::default();
        let action = if Some(token) == self.backlog {
            self.drain_device_backlog(|event| {
                dispatched = true;
                callback(InputBatchEvent::Input(event), &mut metadata);
            });
            PostAction::Continue
        } else {
            let coalescer = &mut self.coalescer;
            let mut deliver = |coalesced: BatchCoalesced<InputEvent<LibinputInputBackend>>| match coalesced {
                BatchCoalesced::Pointer(motion) => {
                    callback(InputBatchEvent::PointerMotion(motion), &mut metadata);
                }
                BatchCoalesced::Input(event) => {
                    callback(InputBatchEvent::Input(event), &mut metadata);
                }
            };
            let action = self.inner.process_events(readiness, token, |event, _| {
                dispatched = true;
                match event {
                    InputEvent::PointerMotion { event } => {
                        let device = InputEventTrait::device(&event);
                        let motion = CoalescedPointerMotion {
                            delta: event.delta(),
                            delta_unaccel: event.delta_unaccel(),
                            time: InputEventTrait::time(&event),
                        };
                        coalescer.push_pointer(device, motion, &mut deliver);
                    }
                    InputEvent::TouchMotion { event } => {
                        let device = InputEventTrait::device(&event);
                        let slot = i32::from(event.slot());
                        coalescer.push_touch(
                            device,
                            slot,
                            InputEvent::TouchMotion { event },
                            &mut deliver,
                        );
                    }
                    other => {
                        coalescer.flush(&mut deliver);
                        deliver(BatchCoalesced::Input(other));
                    }
                }
            })?;
            coalescer.flush(&mut deliver);
            action
        };
        if dispatched {
            callback(InputBatchEvent::Complete, &mut metadata);
        }
        Ok(action)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.backlog = Some(token_factory.token());
        self.inner.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.backlog = Some(token_factory.token());
        self.inner.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.backlog = None;
        self.inner.unregister(poll)
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        Ok(self
            .backlog
            .filter(|_| self.device_event_queued())
            .map(|token| (Readiness::EMPTY, token)))
    }
}

const JOYSTICK_EVENT_BYTES: usize = 8;
const JOYSTICK_AXIS_ACTIVITY_THRESHOLD: i32 = 512;
const JS_EVENT_BUTTON: u8 = 0x01;
const JS_EVENT_AXIS: u8 = 0x02;
const JS_EVENT_INIT: u8 = 0x80;

/// libinput deliberately excludes gamepads. Keep a read-only watch on Linux's
/// joystick character devices so gamepad buttons and meaningful axis motion
/// participate in the same compositor-owned idle clock. `input_hotplug` runs
/// the returned scan.
pub(super) fn joystick_scan(
    handle: &LoopHandle<'static, RuntimeState>,
    session: LibSeatSession,
) -> Box<dyn FnMut()> {
    let watched = Rc::new(RefCell::new(HashSet::new()));
    let handle = handle.clone();
    Box::new(move || scan_joysticks(&handle, &session, &watched))
}

fn scan_joysticks(
    handle: &LoopHandle<'static, RuntimeState>,
    session: &LibSeatSession,
    watched: &Rc<RefCell<HashSet<PathBuf>>>,
) {
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return;
    };
    for path in entries.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        name.strip_prefix("js")
            .is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
            })
            .then(|| entry.path())
    }) {
        if watched.borrow().contains(&path) {
            continue;
        }
        if let Err(error) = watch_joystick(handle, session.clone(), watched.clone(), path.clone()) {
            debug!(%error, device = %path.display(), "could not watch joystick for idle activity");
        }
    }
}

fn watch_joystick(
    handle: &LoopHandle<'static, RuntimeState>,
    mut session: LibSeatSession,
    watched: Rc<RefCell<HashSet<PathBuf>>>,
    path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let fd = session.open(
        Path::new(&path),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
    )?;
    watched.borrow_mut().insert(path.clone());
    let device = SeatJoystickFd {
        fd: Some(fd),
        session,
        path,
        watched,
        axes: RefCell::new(JoystickAxes::default()),
    };
    handle.insert_source(
        Generic::new(device, Interest::READ, Mode::Level),
        |_, device, state| {
            let mut buffer = [0u8; JOYSTICK_EVENT_BYTES * 64];
            let mut activity = false;
            loop {
                match rustix_io::read(device.as_fd(), &mut buffer) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(read) => {
                        activity |= joystick_events_have_activity(
                            &buffer[..read],
                            &mut device.as_ref().axes.borrow_mut(),
                        );
                    }
                    Err(rustix_io::Errno::AGAIN) => break,
                    Err(error) => {
                        warn!(%error, "joystick idle-activity source stopped");
                        return Ok(PostAction::Remove);
                    }
                }
            }
            if activity {
                state.note_user_activity();
            }
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}

struct SeatJoystickFd {
    fd: Option<OwnedFd>,
    session: LibSeatSession,
    path: PathBuf,
    watched: Rc<RefCell<HashSet<PathBuf>>>,
    axes: RefCell<JoystickAxes>,
}

impl AsFd for SeatJoystickFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd
            .as_ref()
            .expect("joystick fd is unavailable before drop")
            .as_fd()
    }
}

impl Drop for SeatJoystickFd {
    fn drop(&mut self) {
        self.watched.borrow_mut().remove(&self.path);
        if let Some(fd) = self.fd.take()
            && let Err(error) = self.session.close(fd)
        {
            debug!(%error, device = %self.path.display(), "could not close joystick seat device");
        }
    }
}

struct JoystickAxes {
    values: [i16; 256],
    known: [bool; 256],
}

impl Default for JoystickAxes {
    fn default() -> Self {
        Self {
            values: [0; 256],
            known: [false; 256],
        }
    }
}

fn joystick_events_have_activity(bytes: &[u8], axes: &mut JoystickAxes) -> bool {
    let mut activity = false;
    for event in bytes.as_chunks::<JOYSTICK_EVENT_BYTES>().0 {
        let value = i16::from_ne_bytes([event[4], event[5]]);
        let kind = event[6];
        let axis = usize::from(event[7]);
        let initial = kind & JS_EVENT_INIT != 0;
        match kind & !JS_EVENT_INIT {
            JS_EVENT_BUTTON if !initial => activity = true,
            JS_EVENT_AXIS => {
                if initial {
                    axes.values[axis] = value;
                    axes.known[axis] = true;
                } else if !axes.known[axis] {
                    axes.values[axis] = value;
                    axes.known[axis] = true;
                    activity = true;
                } else if i32::from(value).abs_diff(i32::from(axes.values[axis]))
                    >= JOYSTICK_AXIS_ACTIVITY_THRESHOLD as u32
                {
                    axes.values[axis] = value;
                    activity = true;
                }
            }
            _ => {}
        }
    }
    activity
}

#[cfg(test)]
mod batch_coalescer_tests {
    use super::*;

    fn motion(dx: f64, dy: f64, ux: f64, uy: f64, micros: u64) -> CoalescedPointerMotion {
        CoalescedPointerMotion {
            delta: Point::from((dx, dy)),
            delta_unaccel: Point::from((ux, uy)),
            time: InputTime::from_micros(micros),
        }
    }

    #[derive(Debug, PartialEq)]
    enum Emitted {
        Pointer(CoalescedPointerMotion),
        Touch(&'static str),
        Marker(&'static str),
    }

    #[test]
    fn adjacent_same_device_pointer_motion_coalesces_deltas_and_latest_time() {
        let mut coalescer = MotionBatchCoalescer::<u32, &'static str>::default();
        let mut out = Vec::new();
        let mut emit = |ev| match ev {
            BatchCoalesced::Pointer(m) => out.push(Emitted::Pointer(m)),
            BatchCoalesced::Input(t) => out.push(Emitted::Touch(t)),
        };

        coalescer.push_pointer(1, motion(1.5, -2.0, 2.0, -3.0, 100), &mut emit);
        coalescer.push_pointer(1, motion(2.5, 5.0, 3.0, 7.0, 250), &mut emit);
        coalescer.push_pointer(2, motion(-1.0, 4.0, -1.0, 4.0, 300), &mut emit);
        coalescer.flush(&mut emit);

        assert_eq!(
            out,
            vec![
                Emitted::Pointer(motion(4.0, 3.0, 5.0, 4.0, 250)),
                Emitted::Pointer(motion(-1.0, 4.0, -1.0, 4.0, 300)),
            ]
        );
    }

    #[test]
    fn non_motion_events_flush_pointer_and_touch_without_reordering() {
        let mut coalescer = MotionBatchCoalescer::<u32, &'static str>::default();
        let mut out = Vec::new();
        fn emit(out: &mut Vec<Emitted>, ev: BatchCoalesced<&'static str>) {
            match ev {
                BatchCoalesced::Pointer(m) => out.push(Emitted::Pointer(m)),
                BatchCoalesced::Input(t) => out.push(Emitted::Touch(t)),
            }
        }

        coalescer.push_pointer(1, motion(3.0, 1.0, 3.0, 1.0, 10), &mut |ev| {
            emit(&mut out, ev)
        });
        coalescer.flush(&mut |ev| emit(&mut out, ev));
        out.push(Emitted::Marker("button_down"));
        coalescer.push_pointer(1, motion(2.0, 4.0, 2.0, 4.0, 20), &mut |ev| {
            emit(&mut out, ev)
        });
        coalescer.push_touch(9, 0, "s0_a", &mut |ev| emit(&mut out, ev));
        coalescer.push_touch(9, 1, "s1_a", &mut |ev| emit(&mut out, ev));
        coalescer.push_touch(9, 0, "s0_b", &mut |ev| emit(&mut out, ev));
        coalescer.flush(&mut |ev| emit(&mut out, ev));
        out.push(Emitted::Marker("touch_frame"));
        coalescer.push_touch(9, 0, "s0_c", &mut |ev| emit(&mut out, ev));
        coalescer.flush(&mut |ev| emit(&mut out, ev));

        assert_eq!(
            out,
            vec![
                Emitted::Pointer(motion(3.0, 1.0, 3.0, 1.0, 10)),
                Emitted::Marker("button_down"),
                Emitted::Pointer(motion(2.0, 4.0, 2.0, 4.0, 20)),
                Emitted::Touch("s0_b"),
                Emitted::Touch("s1_a"),
                Emitted::Marker("touch_frame"),
                Emitted::Touch("s0_c"),
            ]
        );
    }
}
