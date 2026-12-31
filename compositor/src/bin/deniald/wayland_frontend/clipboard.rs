use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use smithay::backend::input::{ButtonState, InputTime, KeyState};
use smithay::input::dnd::{DnDGrab, DndAction, Source, SourceMetadata};
use smithay::input::keyboard::{FilterResult, Keycode};
use smithay::input::pointer::{ButtonEvent, Focus, GrabStartData};
use smithay::reexports::calloop::{
    Interest, Mode, PostAction, generic::Generic, timer::TimeoutAction, timer::Timer,
};
use smithay::reexports::rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use smithay::reexports::rustix::io::{Errno, read, write};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata,
    request_data_device_client_selection, set_data_device_selection,
};
use smithay::wayland::selection::primary_selection::request_primary_client_selection;
use tracing::{debug, warn};

use super::super::clipboard::{
    ClipboardAction, ClipboardCapturePlan, ClipboardDragPayload, ClipboardOrigin,
    ClipboardSelection, ClipboardSourceIdentity, MAX_TEXT_BYTES,
    is_sensitive_selection_mime_types,
};
use super::input::{hold_shell_shift, shell_shift_held};
use super::input_method::input_key;
use super::{RuntimeState, WaylandFrontend};

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;
const BTN_LEFT: u32 = 0x110;
const MAX_DND_TRANSFERS: usize = 8;

struct ClipboardDndSource {
    item_id: u64,
    representations: Vec<(String, Arc<[u8]>)>,
    alive: AtomicBool,
    in_flight: Arc<AtomicUsize>,
}

impl ClipboardDndSource {
    fn new(payload: ClipboardDragPayload) -> Self {
        Self {
            item_id: payload.item_id,
            representations: payload.representations,
            alive: AtomicBool::new(true),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl IsAlive for ClipboardDndSource {
    fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Source for ClipboardDndSource {
    fn metadata(&self) -> Option<SourceMetadata> {
        Some(SourceMetadata {
            mime_types: self
                .representations
                .iter()
                .map(|(mime_type, _)| mime_type.clone())
                .collect(),
            dnd_actions: std::iter::once(DndAction::Copy).collect(),
        })
    }

    fn choose_action(&self, action: DndAction) {
        debug!(
            item_id = self.item_id,
            ?action,
            "clipboard drag action selected"
        );
    }

    fn send(&self, mime_type: &str, fd: OwnedFd) {
        if self
            .in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_DND_TRANSFERS).then_some(count + 1)
            })
            .is_err()
        {
            warn!(
                item_id = self.item_id,
                mime_type, "clipboard drag transfer limit reached"
            );
            return;
        }
        let Some(data) = self
            .representations
            .iter()
            .find(|(offered, _)| offered == mime_type)
            .map(|(_, data)| Arc::clone(data))
        else {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            warn!(
                item_id = self.item_id,
                mime_type, "clipboard drag target requested an unknown MIME type"
            );
            return;
        };
        let item_id = self.item_id;
        let mime_type = mime_type.to_owned();
        let transfer_mime_type = mime_type.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let spawn = thread::Builder::new()
            .name("denial-clipboard-dnd".to_owned())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("clipboard-dnd");
                let mut file = File::from(fd);
                if let Err(error) = file.write_all(&data) {
                    debug!(
                        %error,
                        item_id,
                        mime_type = transfer_mime_type,
                        "clipboard drag data transfer failed"
                    );
                }
                in_flight.fetch_sub(1, Ordering::AcqRel);
            });
        if let Err(error) = spawn {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            warn!(
                %error,
                item_id,
                mime_type, "could not start clipboard drag data transfer"
            );
        }
    }

    fn drop_performed(&self) {
        debug!(item_id = self.item_id, "clipboard drag dropped");
    }

    fn cancel(&self) {
        self.alive.store(false, Ordering::Release);
        debug!(item_id = self.item_id, "clipboard drag cancelled");
    }

    fn finished(&self) {
        self.alive.store(false, Ordering::Release);
        debug!(item_id = self.item_id, "clipboard drag finished");
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaptureOwner {
    Wayland,
    #[cfg(feature = "xwayland")]
    Xwayland,
}

pub(crate) struct DeferredClipboardCapture {
    owner: CaptureOwner,
    plan: ClipboardCapturePlan,
    source_surface: WlSurface,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PrimarySelectionSourceInfo {
    owner: CaptureOwner,
    mime_type: String,
    identity: Option<ClipboardSourceIdentity>,
}

/// Tracks the focused client's `primary-selection-unstable-v1` / X11 `PRIMARY`
/// offer without copying highlights into clipboard history automatically.
#[derive(Debug, Default)]
pub(super) struct PrimarySelectionTracker {
    next_serial: u64,
    overlay_serial: Option<u64>,
    source: Option<PrimarySelectionSourceInfo>,
}

impl PrimarySelectionTracker {
    pub(super) fn observe(
        &mut self,
        owner: CaptureOwner,
        mime_types: &[String],
        identity: Option<ClipboardSourceIdentity>,
    ) {
        if mime_types.is_empty() || is_sensitive_selection_mime_types(mime_types) {
            self.clear();
            return;
        }
        let Some(mime_type) = select_primary_text_mime(mime_types) else {
            self.clear();
            return;
        };
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.overlay_serial = Some(self.next_serial);
        self.source = Some(PrimarySelectionSourceInfo {
            owner,
            mime_type,
            identity,
        });
    }

    pub(super) fn clear(&mut self) {
        self.overlay_serial = None;
        self.source = None;
    }

    /// Suppresses overlay re-triggering (for example when `text-input-v3`
    /// collapses a selection while a client leaves primary selection populated)
    /// without dropping the underlying selection source.
    pub(super) fn suppress_overlay(&mut self) {
        self.overlay_serial = None;
    }

    pub(super) fn overlay_serial(&self) -> Option<u64> {
        self.overlay_serial
    }
}

fn primary_text_mime_priority(mime_type: &str) -> Option<u8> {
    if mime_type.is_empty()
        || mime_type.len() > 256
        || !mime_type.is_ascii()
        || mime_type.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let lowered = mime_type.trim().to_ascii_lowercase();
    match lowered.as_str() {
        "text/plain;charset=utf-8" | "text/plain;charset=utf8" => Some(0),
        "utf8_string" => Some(1),
        "text/plain" => Some(2),
        value if value.starts_with("text/plain;") => Some(3),
        "string" => Some(4),
        "text" => Some(5),
        _ => None,
    }
}

fn select_primary_text_mime(mime_types: &[String]) -> Option<String> {
    mime_types
        .iter()
        .take(256)
        .filter_map(|mime_type| {
            primary_text_mime_priority(mime_type).map(|priority| (priority, mime_type))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, mime_type)| mime_type.clone())
}

pub(super) fn observe_primary_selection(
    state: &mut RuntimeState,
    owner: CaptureOwner,
    mime_types: &[String],
) {
    cancel_primary_copy(state);
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let identity = focused_source_identity(frontend);
    frontend.primary_selection.observe(owner, mime_types, identity);
}

pub(crate) fn cancel_primary_copy(state: &mut RuntimeState) {
    if state.primary_copy_tokens.is_empty() {
        return;
    }
    let Some(handle) = state
        .wayland
        .as_ref()
        .map(|frontend| frontend.loop_handle.clone())
    else {
        state.primary_copy_tokens.clear();
        return;
    };
    for token in state.primary_copy_tokens.drain(..) {
        handle.remove(token);
    }
}

fn start_primary_copy(
    state: &mut RuntimeState,
    source: PrimarySelectionSourceInfo,
) -> Result<(), Box<dyn std::error::Error>> {
    cancel_primary_copy(state);
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let manager = state.clipboard.clone();
    let completed = Arc::new(AtomicBool::new(false));
    let reader_completed = Arc::clone(&completed);
    let origin = source.owner.origin();
    let identity = source.identity.clone();
    let mime_type = source.mime_type.clone();
    let mut payload = Vec::new();
    let reader_token = state.frontend().loop_handle.insert_source(
        Generic::new(reader, Interest::READ, Mode::Level),
        move |_, reader, _| {
            let mut chunk = [0u8; TRANSFER_CHUNK_BYTES];
            loop {
                match read(reader.as_fd(), &mut chunk) {
                    Ok(0) => {
                        if !reader_completed.swap(true, Ordering::AcqRel)
                            && let Ok(text) = std::str::from_utf8(&payload)
                            && !text.is_empty()
                            && let Err(error) =
                                manager.set_text_from(text, origin, identity.clone())
                        {
                            debug!(?error, "could not store copied primary selection");
                        }
                        return Ok(PostAction::Remove);
                    }
                    Ok(length) => {
                        let Some(next) = payload.len().checked_add(length) else {
                            reader_completed.store(true, Ordering::Release);
                            return Ok(PostAction::Remove);
                        };
                        if next > MAX_TEXT_BYTES {
                            reader_completed.store(true, Ordering::Release);
                            return Ok(PostAction::Remove);
                        }
                        payload.extend_from_slice(&chunk[..length]);
                    }
                    Err(Errno::AGAIN) => return Ok(PostAction::Continue),
                    Err(error) => {
                        debug!(%error, "primary selection copy read failed");
                        reader_completed.store(true, Ordering::Release);
                        return Ok(PostAction::Remove);
                    }
                }
            }
        },
    )?;
    state.primary_copy_tokens.push(reader_token);

    let request = match source.owner {
        CaptureOwner::Wayland => {
            let frontend = state.frontend();
            request_primary_client_selection(
                &frontend.seat,
                mime_type.clone(),
                OwnedFd::from(writer),
            )
            .map_err(|error| error.to_string())
        }
        #[cfg(feature = "xwayland")]
        CaptureOwner::Xwayland => state.frontend_mut().xwayland.send_selection(
            SelectionTarget::Primary,
            mime_type.clone(),
            OwnedFd::from(writer),
        ),
    };
    if let Err(error) = request {
        state.frontend().loop_handle.remove(reader_token);
        completed.store(true, Ordering::Release);
        return Err(error.into());
    }

    let timeout_completed = Arc::clone(&completed);
    let timeout_handle = state.frontend().loop_handle.clone();
    let removal_handle = timeout_handle.clone();
    let timer_token =
        timeout_handle.insert_source(Timer::from_duration(CAPTURE_TIMEOUT), move |_, _, _| {
            if !timeout_completed.swap(true, Ordering::AcqRel) {
                removal_handle.remove(reader_token);
            }
            TimeoutAction::Drop
        })?;
    state.primary_copy_tokens.push(timer_token);
    Ok(())
}

impl CaptureOwner {
    fn origin(self) -> ClipboardOrigin {
        match self {
            Self::Wayland => ClipboardOrigin::Wayland,
            #[cfg(feature = "xwayland")]
            Self::Xwayland => ClipboardOrigin::X11,
        }
    }
}

pub(super) fn observe_selection(
    state: &mut RuntimeState,
    owner: CaptureOwner,
    mime_types: &[String],
) {
    cancel_clipboard_captures(state);
    let (identity, source_surface) = state
        .wayland
        .as_ref()
        .map(focused_source)
        .unwrap_or_default();
    let defer_telegram_image = owner == CaptureOwner::Wayland
        && identity.as_ref().is_some_and(telegram_source)
        && source_surface.is_some()
        && mime_types.iter().any(|mime_type| {
            matches!(
                mime_type.to_ascii_lowercase().as_str(),
                "image/png" | "image/webp" | "image/jpeg" | "image/jpg"
            )
        });
    let plan = state
        .clipboard
        .observe_external_selection(owner.origin(), mime_types, identity);
    let Some(plan) = plan else {
        return;
    };
    if defer_telegram_image {
        state.clipboard_deferred_capture = Some(DeferredClipboardCapture {
            owner,
            plan,
            source_surface: source_surface.expect("checked Telegram source surface"),
        });
        debug!("deferred Telegram image capture until pointer or focus leaves the client");
        return;
    }
    schedule_capture(state, owner, plan);
}

fn schedule_capture(state: &mut RuntimeState, owner: CaptureOwner, plan: ClipboardCapturePlan) {
    let handle = state.frontend().loop_handle.clone();
    handle.insert_idle(move |state| start_capture(state, owner, plan));
}

pub(super) fn release_deferred_clipboard_capture(
    state: &mut RuntimeState,
    target_surface: Option<&WlSurface>,
) {
    let should_release = state
        .clipboard_deferred_capture
        .as_ref()
        .is_some_and(|capture| {
            !target_surface
                .is_some_and(|target| capture.source_surface.id().same_client_as(&target.id()))
        });
    if !should_release {
        return;
    }
    let capture = state
        .clipboard_deferred_capture
        .take()
        .expect("checked deferred clipboard capture");
    debug!("starting deferred Telegram image capture outside its active client");
    schedule_capture(state, capture.owner, capture.plan);
}

pub(crate) fn cancel_clipboard_captures(state: &mut RuntimeState) {
    if state.clipboard_deferred_capture.is_none() && state.clipboard_capture_tokens.is_empty() {
        return;
    }
    state.clipboard_deferred_capture = None;
    if state.clipboard_capture_tokens.is_empty() {
        return;
    }
    let Some(handle) = state
        .wayland
        .as_ref()
        .map(|frontend| frontend.loop_handle.clone())
    else {
        state.clipboard_capture_tokens.clear();
        return;
    };
    for token in state.clipboard_capture_tokens.drain(..) {
        handle.remove(token);
    }
}

fn start_capture(state: &mut RuntimeState, owner: CaptureOwner, plan: ClipboardCapturePlan) {
    if !state.clipboard.capture_is_current(plan.epoch) {
        return;
    }
    for representation in plan.representations {
        if !state.clipboard.capture_is_current(plan.epoch) {
            break;
        }
        if let Err(error) = start_representation_capture(
            state,
            owner,
            plan.epoch,
            representation.mime_type,
            representation.max_bytes,
        ) {
            warn!(%error, "could not start clipboard-history capture");
        }
    }
}

fn start_representation_capture(
    state: &mut RuntimeState,
    owner: CaptureOwner,
    epoch: u64,
    mime_type: String,
    maximum: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let manager = state.clipboard.clone();
    let completed = Arc::new(AtomicBool::new(false));
    let reader_completed = Arc::clone(&completed);
    let reader_mime = mime_type.clone();
    let mut payload = Vec::new();
    let reader_token = state.frontend().loop_handle.insert_source(
        Generic::new(reader, Interest::READ, Mode::Level),
        move |_, reader, _| {
            let mut chunk = [0u8; TRANSFER_CHUNK_BYTES];
            loop {
                match read(reader.as_fd(), &mut chunk) {
                    Ok(0) => {
                        if !reader_completed.swap(true, Ordering::AcqRel) {
                            manager.finish_capture(
                                epoch,
                                &reader_mime,
                                Some(std::mem::take(&mut payload)),
                            );
                        }
                        return Ok(PostAction::Remove);
                    }
                    Ok(length) => {
                        let Some(next) = payload.len().checked_add(length) else {
                            if !reader_completed.swap(true, Ordering::AcqRel) {
                                manager.finish_capture(epoch, &reader_mime, None);
                            }
                            return Ok(PostAction::Remove);
                        };
                        if next > maximum {
                            if !reader_completed.swap(true, Ordering::AcqRel) {
                                manager.finish_capture(epoch, &reader_mime, None);
                            }
                            return Ok(PostAction::Remove);
                        }
                        payload.extend_from_slice(&chunk[..length]);
                    }
                    Err(Errno::AGAIN) => return Ok(PostAction::Continue),
                    Err(error) => {
                        debug!(%error, mime_type = reader_mime, "clipboard capture read failed");
                        if !reader_completed.swap(true, Ordering::AcqRel) {
                            manager.finish_capture(epoch, &reader_mime, None);
                        }
                        return Ok(PostAction::Remove);
                    }
                }
            }
        },
    )?;
    state.clipboard_capture_tokens.push(reader_token);

    let request = match owner {
        CaptureOwner::Wayland => {
            let frontend = state.frontend();
            request_data_device_client_selection(
                &frontend.seat,
                mime_type.clone(),
                OwnedFd::from(writer),
            )
            .map_err(|error| error.to_string())
        }
        #[cfg(feature = "xwayland")]
        CaptureOwner::Xwayland => state.frontend_mut().xwayland.send_selection(
            SelectionTarget::Clipboard,
            mime_type.clone(),
            OwnedFd::from(writer),
        ),
    };
    if let Err(error) = request {
        state.frontend().loop_handle.remove(reader_token);
        if !completed.swap(true, Ordering::AcqRel) {
            state.clipboard.finish_capture(epoch, &mime_type, None);
        }
        return Err(error.into());
    }

    let timeout_completed = Arc::clone(&completed);
    let timeout_manager = state.clipboard.clone();
    let timeout_mime = mime_type;
    let timeout_handle = state.frontend().loop_handle.clone();
    let removal_handle = timeout_handle.clone();
    let timer_token =
        timeout_handle.insert_source(Timer::from_duration(CAPTURE_TIMEOUT), move |_, _, _| {
            if !timeout_completed.swap(true, Ordering::AcqRel) {
                removal_handle.remove(reader_token);
                timeout_manager.finish_capture(epoch, &timeout_mime, None);
            }
            TimeoutAction::Drop
        })?;
    state.clipboard_capture_tokens.push(timer_token);
    Ok(())
}

pub(super) fn send_retained_selection(
    state: &mut RuntimeState,
    item_id: u64,
    mime_type: &str,
    fd: OwnedFd,
) {
    let Some(data) = state.clipboard.retained_data(item_id, mime_type) else {
        debug!(
            item_id,
            mime_type, "retained clipboard representation is unavailable"
        );
        return;
    };
    let handle = state.frontend().loop_handle.clone();
    if let Err(error) = install_nonblocking_writer(handle, fd, data) {
        warn!(%error, item_id, mime_type, "could not serve retained clipboard data");
    }
}

fn install_nonblocking_writer(
    handle: smithay::reexports::calloop::LoopHandle<'static, RuntimeState>,
    fd: OwnedFd,
    data: Arc<[u8]>,
) -> Result<(), Box<dyn std::error::Error>> {
    let flags = fcntl_getfl(&fd).unwrap_or(OFlags::WRONLY);
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
    let completed = Arc::new(AtomicBool::new(false));
    let writer_completed = Arc::clone(&completed);
    let mut offset = 0usize;
    let writer_token = handle.insert_source(
        Generic::new(fd, Interest::WRITE, Mode::Level),
        move |_, fd, _| {
            while offset < data.len() {
                match write(fd.as_fd(), &data[offset..]) {
                    Ok(0) => return Ok(PostAction::Continue),
                    Ok(length) => offset += length,
                    Err(Errno::AGAIN) => return Ok(PostAction::Continue),
                    Err(error) => {
                        debug!(%error, "retained clipboard write failed");
                        writer_completed.store(true, Ordering::Release);
                        return Ok(PostAction::Remove);
                    }
                }
            }
            writer_completed.store(true, Ordering::Release);
            Ok(PostAction::Remove)
        },
    )?;
    let timeout_handle = handle.clone();
    handle.insert_source(Timer::from_duration(SEND_TIMEOUT), move |_, _, _| {
        if !completed.swap(true, Ordering::AcqRel) {
            timeout_handle.remove(writer_token);
        }
        TimeoutAction::Drop
    })?;
    Ok(())
}

pub(crate) fn apply_clipboard_actions(state: &mut RuntimeState, actions: Vec<ClipboardAction>) {
    let manager = state.clipboard.clone();
    if state.wayland.is_none() {
        return;
    }
    for action in actions {
        match action {
            ClipboardAction::Publish {
                epoch,
                item_id,
                paste,
            } => {
                let Some(mime_types) = manager.retained_mime_types(epoch, item_id) else {
                    continue;
                };
                {
                    let frontend = state.frontend_mut();
                    set_data_device_selection(
                        &frontend.display_handle,
                        &frontend.seat,
                        mime_types.clone(),
                        ClipboardSelection::History { item_id },
                    );
                    if let Err(error) = frontend
                        .xwayland
                        .publish_selection(SelectionTarget::Clipboard, Some(mime_types))
                    {
                        warn!(%error, item_id, "could not publish retained clipboard to Xwayland");
                    }
                }
                if paste {
                    let _ = paste_into_focused_client(state);
                }
            }
            ClipboardAction::Clear { epoch } => {
                let _ = epoch;
                let frontend = state.frontend_mut();
                let should_clear = current_data_device_selection_userdata(&frontend.seat)
                    .and_then(|selection| selection.history_item_id())
                    .is_some();
                if !should_clear {
                    continue;
                }
                clear_data_device_selection(&frontend.display_handle, &frontend.seat);
                if let Err(error) = frontend
                    .xwayland
                    .publish_selection(SelectionTarget::Clipboard, None)
                {
                    warn!(%error, "could not clear retained Xwayland clipboard");
                }
            }
            ClipboardAction::StartDrag { item_id } => start_retained_drag(state, item_id),
        }
    }
}

const XKB_LEFT_CTRL: u32 = 29 + 8;
const XKB_LEFT_SHIFT: u32 = 42 + 8;
const XKB_A: u32 = 30 + 8;
const XKB_X: u32 = 45 + 8;
const XKB_C: u32 = 46 + 8;
const XKB_V: u32 = 47 + 8;

pub(super) fn copy_focused_selection(state: &mut RuntimeState) -> bool {
    if state.secure_session_locked() {
        return false;
    }
    let (surrounding, primary, identity, is_terminal) = {
        let frontend = state.frontend();
        (
            frontend.text_input.wayland_selected_text(),
            frontend.primary_selection.source.clone(),
            focused_source_identity(frontend),
            is_focused_terminal(frontend),
        )
    };
    if let Some((text, possibly_truncated)) = surrounding
        && (!possibly_truncated || primary.is_none())
    {
        if state
            .clipboard
            .set_text_from(&text, ClipboardOrigin::Wayland, identity)
            .is_ok()
        {
            let actions = state.clipboard.take_actions();
            apply_clipboard_actions(state, actions);
            return true;
        }
        return false;
    }
    if let Some(primary) = primary {
        if let Err(error) = start_primary_copy(state, primary) {
            warn!(%error, "could not copy primary selection into clipboard");
            return false;
        }
        return true;
    }
    if is_terminal {
        return false;
    }
    send_ctrl_shortcut(state, XKB_C, false)
}

pub(super) fn cut_focused_selection(state: &mut RuntimeState) -> bool {
    if state.secure_session_locked() || is_focused_terminal(state.frontend()) {
        return false;
    }
    send_ctrl_shortcut(state, XKB_X, false)
}

pub(super) fn select_all_focused_client(state: &mut RuntimeState) -> bool {
    if state.secure_session_locked() || is_focused_terminal(state.frontend()) {
        return false;
    }
    send_ctrl_shortcut(state, XKB_A, false)
}

pub(super) fn paste_into_focused_client(state: &mut RuntimeState) -> bool {
    if state.secure_session_locked() {
        return false;
    }
    if state.frontend().text_input_targets_flutter() {
        if let Some(text) = state.clipboard.current_text() {
            state.pending_flutter_paste = Some(text);
            return true;
        }
        return false;
    }
    let terminal = is_focused_terminal(state.frontend());
    let delivered = send_ctrl_shortcut(state, XKB_V, terminal);
    if delivered {
        debug!(terminal, "pasted clipboard item into focused client");
    }
    delivered
}

fn send_ctrl_shortcut(state: &mut RuntimeState, key_code: u32, shift: bool) -> bool {
    let (keyboard, time) = {
        let frontend = state.frontend();
        (
            frontend.seat.get_keyboard().expect("seat has no keyboard"),
            InputTime::now(),
        )
    };
    if keyboard.current_focus().is_none() {
        debug!("shortcut injection has no focused client");
        return false;
    }
    let ctrl = Keycode::new(XKB_LEFT_CTRL);
    let shift_key = Keycode::new(XKB_LEFT_SHIFT);
    let key = Keycode::new(key_code);
    if keyboard.pressed_keys().contains(&key) {
        warn!(key_code, "skipped synthetic shortcut while target key is pressed");
        return false;
    }
    // The Shift the shell keyboard holds selects text; the shortcut has none.
    let lifts_shift = !shift && shell_shift_held(state);
    if lifts_shift {
        hold_shell_shift(state, &keyboard, KeyState::Released, time);
    }
    let modifiers = keyboard.modifier_state();
    let inject_ctrl = !modifiers.ctrl;
    let inject_shift = shift && !modifiers.shift;
    if inject_ctrl {
        input_key(
            state,
            &keyboard,
            ctrl,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }
    if inject_shift {
        input_key(
            state,
            &keyboard,
            shift_key,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }
    input_key(
        state,
        &keyboard,
        key,
        KeyState::Pressed,
        SERIAL_COUNTER.next_serial(),
        time,
        |_, _, _| FilterResult::Forward,
    );
    input_key(
        state,
        &keyboard,
        key,
        KeyState::Released,
        SERIAL_COUNTER.next_serial(),
        time,
        |_, _, _| FilterResult::Forward,
    );
    if inject_shift {
        input_key(
            state,
            &keyboard,
            shift_key,
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }
    if inject_ctrl {
        input_key(
            state,
            &keyboard,
            ctrl,
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }
    if lifts_shift {
        hold_shell_shift(state, &keyboard, KeyState::Pressed, time);
    }
    true
}

fn start_retained_drag(state: &mut RuntimeState, item_id: u64) {
    if state.secure_session_locked() || !state.flutter_input.pointer_captured() {
        warn!(
            item_id,
            "rejected clipboard drag without an active shell pointer press"
        );
        return;
    }
    if state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.clipboard_drag_active)
    {
        warn!(item_id, "rejected overlapping clipboard drag");
        return;
    }
    let Some(payload) = state.clipboard.drag_payload(item_id) else {
        warn!(
            item_id,
            "rejected clipboard drag for an unavailable history item"
        );
        return;
    };
    let (press, seat, display_handle) = {
        let frontend = state.frontend_mut();
        let Some(press) = frontend.flutter_pointer_press.take() else {
            warn!(
                item_id,
                "rejected clipboard drag without pointer press metadata"
            );
            return;
        };
        (
            press,
            frontend.seat.clone(),
            frontend.display_handle.clone(),
        )
    };
    if press.button != BTN_LEFT {
        warn!(
            item_id,
            button = press.button,
            "rejected clipboard drag from a non-primary button"
        );
        return;
    }
    let Some(pointer) = seat.get_pointer() else {
        warn!(
            item_id,
            "rejected clipboard drag on a seat without a pointer"
        );
        return;
    };

    // Shell-owned pointer presses deliberately do not enter Smithay's client
    // seat state. Seed a focusless click grab only when Flutter has crossed
    // the drag threshold, then replace it with the compositor DnD grab.
    pointer.button(
        state,
        &ButtonEvent {
            button: press.button,
            state: ButtonState::Pressed,
            serial: press.serial,
            time: press.time,
        },
    );
    let start_data = GrabStartData {
        focus: None,
        button: press.button,
        location: press.location,
    };

    state.frontend_mut().set_clipboard_drag_active(true);
    let source = ClipboardDndSource::new(payload);
    let grab = DnDGrab::new_pointer(&display_handle, start_data, source, seat);
    pointer.set_grab(state, grab, press.serial, Focus::Keep);
    pointer.frame(state);
    state.scene_sync.mark_dirty();
    debug!(item_id, "started compositor clipboard drag");
}

fn focused_source_identity(frontend: &WaylandFrontend) -> Option<ClipboardSourceIdentity> {
    let focus = frontend.seat.get_keyboard()?.current_focus()?;
    let (title, app_id) = focus.window_metadata()?;
    ClipboardSourceIdentity::bounded(app_id, title)
}

fn focused_source(
    frontend: &WaylandFrontend,
) -> (Option<ClipboardSourceIdentity>, Option<WlSurface>) {
    let surface = frontend
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|focus| focus.wl_surface().map(|surface| surface.into_owned()));
    (focused_source_identity(frontend), surface)
}

pub(super) fn is_focused_terminal(frontend: &WaylandFrontend) -> bool {
    if frontend.text_input.is_terminal_editor() {
        return true;
    }
    let Some(identity) = focused_source_identity(frontend) else {
        return false;
    };
    matches!(
        identity.app_id.trim().to_ascii_lowercase().as_str(),
        "kitty"
            | "foot"
            | "footclient"
            | "alacritty"
            | "com.mitchellh.ghostty"
            | "ghostty"
            | "org.wezfurlong.wezterm"
            | "wezterm"
            | "konsole"
            | "org.kde.konsole"
            | "org.gnome.console"
            | "org.gnome.terminal"
            | "kgx"
            | "xfce4-terminal"
            | "rio"
            | "contour"
            | "xterm"
            | "urxvt"
            | "st"
    )
}

fn telegram_source(source: &ClipboardSourceIdentity) -> bool {
    matches!(
        source.app_id.trim().to_ascii_lowercase().as_str(),
        "org.telegram.desktop" | "telegramdesktop" | "telegram-desktop"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_selection_tracker_picks_utf8_text_and_rejects_sensitive() {
        let mut tracker = PrimarySelectionTracker::default();
        tracker.observe(
            CaptureOwner::Wayland,
            &[
                "STRING".to_owned(),
                "text/plain".to_owned(),
                "text/plain;charset=utf-8".to_owned(),
            ],
            None,
        );
        let first = tracker.overlay_serial().expect("text selection serial");
        assert_eq!(
            tracker.source.as_ref().map(|s| s.mime_type.as_str()),
            Some("text/plain;charset=utf-8")
        );

        tracker.suppress_overlay();
        assert!(tracker.overlay_serial().is_none());
        assert!(tracker.source.is_some());

        tracker.observe(
            CaptureOwner::Wayland,
            &["UTF8_STRING".to_owned()],
            None,
        );
        let second = tracker.overlay_serial().expect("new text selection serial");
        assert!(second > first);

        tracker.observe(
            CaptureOwner::Wayland,
            &[
                "text/plain;charset=utf-8".to_owned(),
                "x-kde-passwordManagerHint".to_owned(),
            ],
            None,
        );
        assert!(tracker.overlay_serial().is_none());
        assert!(tracker.source.is_none());
    }
}
