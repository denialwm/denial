//! Compositor-owned inactivity policy for locking, display power, and suspend.
//!
//! Flutter publishes one bounded, versioned configuration packet. Physical
//! input and visible Wayland idle inhibitors remain native concerns, so the
//! policy keeps working while the shell is busy, restarting, or all outputs
//! are powered down.

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::CStr;
use std::fmt;
use std::time::{Duration, Instant};

use denial_core::topology::OutputId;

pub const CHANNEL: &CStr = c"denial/idle_policy";
pub const DISPLAY_POWER_CHANNEL: &CStr = c"denial/display_power";
/// The "stay awake" quick tile, one byte both ways: the shell asks for the
/// hold (1) or drops it (0), and deniald says whether it holds now.
pub const STAY_AWAKE_CHANNEL: &CStr = c"denial/stay_awake";

const LEGACY_PACKET_BYTES: usize = size_of::<u64>();
const PACKET_BYTES: usize = 32;
const LEGACY_CONFIGURATION_PACKET_VERSION: u8 = 1;
const SUSPEND_MODE_CONFIGURATION_PACKET_VERSION: u8 = 2;
const POWER_BUTTON_CONFIGURATION_PACKET_VERSION: u8 = 3;
const SCREEN_OFF_LOCK_PACKET_VERSION: u8 = 4;
/// Version 4 with the long press in the high nibble of the power button byte.
const LONG_PRESS_PACKET_VERSION: u8 = 5;
/// Version 5 with the idle sleep in the high nibble of the suspend mode byte.
const PACKET_VERSION: u8 = 6;
const LOCK_ENABLED: u8 = 1 << 0;
const DPMS_ENABLED: u8 = 1 << 1;
const SUSPEND_ENABLED: u8 = 1 << 2;
const SCREEN_OFF_LOCK_ENABLED: u8 = 1 << 3;
const ENABLED_MASK: u8 = LOCK_ENABLED | DPMS_ENABLED | SUSPEND_ENABLED;
const DISPLAY_POWER_OFF: u8 = 1;
const DISPLAY_POWER_ON: u8 = 2;
/// From deniald to the shell on the display power channel: the power button
/// was held, so the shell opens its power menu.
pub const DISPLAY_POWER_MENU: u8 = 3;
/// From deniald to the shell on the display power channel: the session is
/// ending, so the shell covers every output while the apps quit.
pub const DISPLAY_POWER_SESSION_ENDING: u8 = 4;
/// How long the power button is held before it counts as a long press.
const LONG_PRESS: Duration = Duration::from_millis(500);
const MAX_TIMEOUT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LOCK_AFTER_DPMS_DELAY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdlePowerRequest {
    pub output: OutputId,
    pub powered: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IdlePolicyConfiguration {
    pub lock_timeout: Option<Duration>,
    pub dpms_timeout: Option<Duration>,
    pub suspend_timeout: Option<Duration>,
    pub suspend_mode: SuspendMode,
    /// What `suspend_timeout` puts the system into.
    pub idle_sleep: IdleSleep,
    pub power_button_action: PowerButtonAction,
    /// What holding the power button does on the desktop. The mobile shell
    /// always opens its power menu.
    pub power_button_long_press: PowerButtonLongPress,
    /// How long a session stays unlocked once its screen goes dark, by the
    /// power button or by the idle timeout. None locks at once on the power
    /// button, unless idle locking is off too, and leaves idle locking to
    /// `lock_timeout`.
    pub lock_after_screen_off: Option<Duration>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum PowerButtonAction {
    #[default]
    Dpms = 0,
    Suspend = 1,
    Hibernate = 2,
    PowerOff = 3,
    /// Only the idle sleep asks for this; the power button never sends it.
    SuspendThenHibernate = 4,
}

impl PowerButtonAction {
    fn decode(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Dpms),
            1 => Some(Self::Suspend),
            2 => Some(Self::Hibernate),
            3 => Some(Self::PowerOff),
            _ => None,
        }
    }

    pub fn logind_method(self) -> Option<&'static str> {
        match self {
            Self::Dpms => None,
            Self::Suspend => Some("Suspend"),
            Self::Hibernate => Some("Hibernate"),
            Self::PowerOff => Some("PowerOff"),
            Self::SuspendThenHibernate => Some("SuspendThenHibernate"),
        }
    }
}

/// What the system does once it has been idle for `suspend_timeout`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum IdleSleep {
    #[default]
    Suspend = 0,
    Hibernate = 1,
    /// logind suspends, then hibernates after its own delay.
    SuspendThenHibernate = 2,
}

impl IdleSleep {
    fn decode(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Suspend),
            1 => Some(Self::Hibernate),
            2 => Some(Self::SuspendThenHibernate),
            _ => None,
        }
    }

    pub fn power_action(self) -> PowerButtonAction {
        match self {
            Self::Suspend => PowerButtonAction::Suspend,
            Self::Hibernate => PowerButtonAction::Hibernate,
            Self::SuspendThenHibernate => PowerButtonAction::SuspendThenHibernate,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum PowerButtonLongPress {
    #[default]
    Nothing = 0,
    PowerMenu = 1,
    Suspend = 2,
    Hibernate = 3,
    PowerOff = 4,
}

impl PowerButtonLongPress {
    fn decode(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Nothing),
            1 => Some(Self::PowerMenu),
            2 => Some(Self::Suspend),
            3 => Some(Self::Hibernate),
            4 => Some(Self::PowerOff),
            _ => None,
        }
    }

    /// The system action this long press asks logind for, if any.
    pub fn system_action(self) -> Option<PowerButtonAction> {
        match self {
            Self::Nothing | Self::PowerMenu => None,
            Self::Suspend => Some(PowerButtonAction::Suspend),
            Self::Hibernate => Some(PowerButtonAction::Hibernate),
            Self::PowerOff => Some(PowerButtonAction::PowerOff),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum SuspendMode {
    #[default]
    SystemDefault = 0,
    S2Idle = 1,
    Shallow = 2,
    Deep = 3,
}

impl SuspendMode {
    fn decode(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::SystemDefault),
            1 => Some(Self::S2Idle),
            2 => Some(Self::Shallow),
            3 => Some(Self::Deep),
            _ => None,
        }
    }

    pub fn kernel_value(self) -> Option<&'static str> {
        match self {
            Self::SystemDefault => None,
            Self::S2Idle => Some("s2idle"),
            Self::Shallow => Some("shallow"),
            Self::Deep => Some("deep"),
        }
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct IdlePolicyActions {
    pub power_requests: Vec<IdlePowerRequest>,
    pub lock: bool,
    pub suspend: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdlePolicyPacketError {
    InvalidSize(usize),
    UnsupportedVersion(u8),
    InvalidFlags(u8),
    InvalidSuspendMode(u8),
    InvalidIdleSleep(u8),
    InvalidPowerButtonAction(u8),
    InvalidPowerButtonLongPress(u8),
    NonZeroReservedBytes,
    ZeroTimeout(&'static str),
    TimeoutTooLarge {
        action: &'static str,
        milliseconds: u64,
    },
    TimeoutAfterSuspend(&'static str),
}

impl fmt::Display for IdlePolicyPacketError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize(size) => write!(
                formatter,
                "idle policy packet has {size} bytes; expected {LEGACY_PACKET_BYTES} or {PACKET_BYTES}"
            ),
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "unsupported idle policy packet version {version}"
                )
            }
            Self::InvalidFlags(flags) => {
                write!(
                    formatter,
                    "idle policy packet has invalid flags {flags:#04x}"
                )
            }
            Self::InvalidSuspendMode(mode) => {
                write!(
                    formatter,
                    "idle policy packet has invalid suspend mode {mode}"
                )
            }
            Self::InvalidIdleSleep(sleep) => {
                write!(
                    formatter,
                    "idle policy packet has invalid idle sleep {sleep}"
                )
            }
            Self::InvalidPowerButtonAction(action) => {
                write!(
                    formatter,
                    "idle policy packet has invalid power button action {action}"
                )
            }
            Self::InvalidPowerButtonLongPress(action) => {
                write!(
                    formatter,
                    "idle policy packet has invalid power button long press {action}"
                )
            }
            Self::NonZeroReservedBytes => {
                formatter.write_str("idle policy packet reserved bytes must be zero")
            }
            Self::ZeroTimeout(action) => {
                write!(formatter, "idle {action} timeout must be greater than zero")
            }
            Self::TimeoutTooLarge {
                action,
                milliseconds,
            } => write!(
                formatter,
                "idle {action} timeout {milliseconds} ms exceeds the seven-day limit"
            ),
            Self::TimeoutAfterSuspend(action) => write!(
                formatter,
                "idle {action} timeout must not exceed the suspend timeout"
            ),
        }
    }
}

impl Error for IdlePolicyPacketError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayPowerPacketError {
    InvalidPacket,
}

impl fmt::Display for DisplayPowerPacketError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("display power packet must contain a one-byte DPMS command")
    }
}

impl Error for DisplayPowerPacketError {}

/// What the shell asks of the displays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayPowerRequest {
    /// The screen goes dark as the power button turns it off.
    Off,
    /// The dark displays light up, as an input would light them: a
    /// notification arrived.
    On,
}

pub fn decode_display_power(packet: &[u8]) -> Result<DisplayPowerRequest, DisplayPowerPacketError> {
    match packet {
        [DISPLAY_POWER_OFF] => Ok(DisplayPowerRequest::Off),
        [DISPLAY_POWER_ON] => Ok(DisplayPowerRequest::On),
        _ => Err(DisplayPowerPacketError::InvalidPacket),
    }
}

pub fn decode_stay_awake(packet: &[u8]) -> Option<bool> {
    match packet {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

pub fn decode_configuration(
    packet: &[u8],
) -> Result<IdlePolicyConfiguration, IdlePolicyPacketError> {
    if packet.len() == LEGACY_PACKET_BYTES {
        let milliseconds = u64::from_le_bytes(
            packet
                .try_into()
                .expect("legacy idle policy packet size was checked"),
        );
        return Ok(IdlePolicyConfiguration {
            dpms_timeout: (milliseconds != 0)
                .then(|| decode_timeout("display power-off", milliseconds))
                .transpose()?,
            ..IdlePolicyConfiguration::default()
        });
    }
    if packet.len() != PACKET_BYTES {
        return Err(IdlePolicyPacketError::InvalidSize(packet.len()));
    }
    let mut lock_after_screen_off = None;
    let mut enabled_mask = ENABLED_MASK;
    let mut power_button_long_press = PowerButtonLongPress::Nothing;
    let mut idle_sleep = IdleSleep::Suspend;
    let (suspend_mode, power_button_action) = match packet[0] {
        LEGACY_CONFIGURATION_PACKET_VERSION => {
            if packet[2..8].iter().any(|byte| *byte != 0) {
                return Err(IdlePolicyPacketError::NonZeroReservedBytes);
            }
            (SuspendMode::SystemDefault, PowerButtonAction::Dpms)
        }
        SUSPEND_MODE_CONFIGURATION_PACKET_VERSION => {
            if packet[3..8].iter().any(|byte| *byte != 0) {
                return Err(IdlePolicyPacketError::NonZeroReservedBytes);
            }
            (
                SuspendMode::decode(packet[2])
                    .ok_or(IdlePolicyPacketError::InvalidSuspendMode(packet[2]))?,
                PowerButtonAction::Dpms,
            )
        }
        POWER_BUTTON_CONFIGURATION_PACKET_VERSION => {
            if packet[4..8].iter().any(|byte| *byte != 0) {
                return Err(IdlePolicyPacketError::NonZeroReservedBytes);
            }
            (
                SuspendMode::decode(packet[2])
                    .ok_or(IdlePolicyPacketError::InvalidSuspendMode(packet[2]))?,
                PowerButtonAction::decode(packet[3])
                    .ok_or(IdlePolicyPacketError::InvalidPowerButtonAction(packet[3]))?,
            )
        }
        version @ (SCREEN_OFF_LOCK_PACKET_VERSION | LONG_PRESS_PACKET_VERSION | PACKET_VERSION) => {
            let mut button = packet[3];
            let mut mode = packet[2];
            if version == PACKET_VERSION {
                idle_sleep = IdleSleep::decode(mode >> 4)
                    .ok_or(IdlePolicyPacketError::InvalidIdleSleep(mode >> 4))?;
                mode &= 0x0f;
            }
            if version >= LONG_PRESS_PACKET_VERSION {
                power_button_long_press = PowerButtonLongPress::decode(button >> 4).ok_or(
                    IdlePolicyPacketError::InvalidPowerButtonLongPress(button >> 4),
                )?;
                button &= 0x0f;
            }
            enabled_mask |= SCREEN_OFF_LOCK_ENABLED;
            let milliseconds = u32::from_le_bytes(
                packet[4..8]
                    .try_into()
                    .expect("screen-off lock delay has a fixed packet width"),
            );
            if packet[1] & SCREEN_OFF_LOCK_ENABLED != 0 {
                lock_after_screen_off =
                    Some(decode_timeout("screen-off lock", u64::from(milliseconds))?);
            } else if milliseconds != 0 {
                return Err(IdlePolicyPacketError::NonZeroReservedBytes);
            }
            (
                SuspendMode::decode(mode).ok_or(IdlePolicyPacketError::InvalidSuspendMode(mode))?,
                PowerButtonAction::decode(button)
                    .ok_or(IdlePolicyPacketError::InvalidPowerButtonAction(button))?,
            )
        }
        version => return Err(IdlePolicyPacketError::UnsupportedVersion(version)),
    };
    let flags = packet[1];
    if flags & !enabled_mask != 0 {
        return Err(IdlePolicyPacketError::InvalidFlags(flags));
    }
    let lock_timeout = decode_packet_timeout("lock", &packet[8..16])?;
    let dpms_timeout = decode_packet_timeout("display power-off", &packet[16..24])?;
    let suspend_timeout = decode_packet_timeout("suspend", &packet[24..32])?;
    if lock_timeout > suspend_timeout {
        return Err(IdlePolicyPacketError::TimeoutAfterSuspend("lock"));
    }
    if dpms_timeout > suspend_timeout {
        return Err(IdlePolicyPacketError::TimeoutAfterSuspend(
            "display power-off",
        ));
    }

    Ok(IdlePolicyConfiguration {
        lock_timeout: (flags & LOCK_ENABLED != 0).then_some(lock_timeout),
        dpms_timeout: (flags & DPMS_ENABLED != 0).then_some(dpms_timeout),
        suspend_timeout: (flags & SUSPEND_ENABLED != 0).then_some(suspend_timeout),
        suspend_mode,
        idle_sleep,
        power_button_action,
        power_button_long_press,
        lock_after_screen_off,
    })
}

fn decode_packet_timeout(
    action: &'static str,
    bytes: &[u8],
) -> Result<Duration, IdlePolicyPacketError> {
    let milliseconds = u64::from_le_bytes(
        bytes
            .try_into()
            .expect("idle policy timeout has a fixed packet width"),
    );
    if milliseconds == 0 {
        return Err(IdlePolicyPacketError::ZeroTimeout(action));
    }
    decode_timeout(action, milliseconds)
}

fn decode_timeout(
    action: &'static str,
    milliseconds: u64,
) -> Result<Duration, IdlePolicyPacketError> {
    let timeout = Duration::from_millis(milliseconds);
    if timeout > MAX_TIMEOUT {
        return Err(IdlePolicyPacketError::TimeoutTooLarge {
            action,
            milliseconds,
        });
    }
    Ok(timeout)
}

/// Physical power keys are consumed before ordinary input-to-wake handling.
/// Releases and duplicate presses must never reverse the requested transition.
/// With `chords` (the mobile shell), Power and Volume Down together, in
/// either order, take a screenshot instead.
#[derive(Default)]
pub struct PowerButton {
    held_devices: BTreeSet<String>,
    toggle_pending: bool,
    volume_down_held: bool,
    /// Volume Down's press waits for Power, which may follow at once.
    volume_down_held_back: bool,
    /// Volume Down's press went to a screenshot, so its release does too.
    volume_down_taken: bool,
    screenshot_requested: bool,
    /// When the press still held becomes a long press. It counts only while
    /// its toggle still waits for the release.
    long_press_at: Option<Instant>,
}

/// Where a Volume Down transition goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeDownRoute {
    /// To the seat, as usual.
    Deliver,
    /// Nowhere: it is part of a screenshot.
    Take,
    /// Nowhere yet: Power may follow. Deliver the press once
    /// `take_held_volume_down` says it still waits.
    HoldBack,
    /// A release while the press waited: deliver the press, then this.
    DeliverHeldPress,
}

impl PowerButton {
    pub fn note_key(&mut self, device: &str, pressed: bool, chords: bool, now: Instant) {
        if pressed {
            if self.held_devices.insert(device.to_owned()) {
                if chords && self.volume_down_held {
                    self.screenshot_requested = true;
                    // A press that still waits never reaches the seat.
                    self.volume_down_taken = std::mem::take(&mut self.volume_down_held_back);
                    self.long_press_at = None;
                } else {
                    self.toggle_pending = !self.toggle_pending;
                    self.long_press_at = now.checked_add(LONG_PRESS);
                }
            }
        } else {
            self.held_devices.remove(device);
            if self.held_devices.is_empty() {
                self.long_press_at = None;
            }
        }
    }

    pub fn note_volume_down(&mut self, pressed: bool, chords: bool) -> VolumeDownRoute {
        if !pressed {
            self.volume_down_held = false;
            if std::mem::take(&mut self.volume_down_taken) {
                return VolumeDownRoute::Take;
            }
            if std::mem::take(&mut self.volume_down_held_back) {
                return VolumeDownRoute::DeliverHeldPress;
            }
            return VolumeDownRoute::Deliver;
        }
        self.volume_down_held = true;
        if !chords {
            return VolumeDownRoute::Deliver;
        }
        if !self.held_devices.is_empty() {
            // Power's toggle waits for its release; the chord cancels it.
            self.toggle_pending = false;
            self.long_press_at = None;
            self.screenshot_requested = true;
            self.volume_down_taken = true;
            return VolumeDownRoute::Take;
        }
        self.volume_down_held_back = true;
        VolumeDownRoute::HoldBack
    }

    /// Power did not follow: whether the held press still waits, now to be
    /// delivered.
    pub fn take_held_volume_down(&mut self) -> bool {
        std::mem::take(&mut self.volume_down_held_back)
    }

    pub fn remove_device(&mut self, device: &str) {
        self.held_devices.remove(device);
        if self.held_devices.is_empty() {
            self.long_press_at = None;
        }
    }

    /// Whether the button has been held long enough while its toggle waited
    /// for the release. The long press takes the toggle: the release does
    /// nothing.
    pub fn take_long_press(&mut self, now: Instant) -> bool {
        let Some(at) = self.long_press_at else {
            return false;
        };
        if !self.toggle_pending {
            // The press already acted, as a dark screen wakes at once.
            self.long_press_at = None;
            return false;
        }
        if now < at {
            return false;
        }
        self.long_press_at = None;
        self.toggle_pending = false;
        true
    }

    pub fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        match self.long_press_at {
            Some(at) if self.toggle_pending => timeout.min(at.saturating_duration_since(now)),
            _ => timeout,
        }
    }

    /// The toggle a press asked for. With `wait_for_release` it comes only
    /// once the button is up, so Volume Down can still turn it into a
    /// screenshot.
    pub fn take_toggle(&mut self, wait_for_release: bool) -> bool {
        if wait_for_release && !self.held_devices.is_empty() {
            return false;
        }
        std::mem::take(&mut self.toggle_pending)
    }

    pub fn take_screenshot(&mut self) -> bool {
        std::mem::take(&mut self.screenshot_requested)
    }
}

/// While a desk shares the session, the phone's panel keeps its own idle
/// clock: it goes dark when nobody touches it, and the power button turns
/// only it off and on, without locking.
#[derive(Debug)]
struct PhoneScreen {
    output: OutputId,
    last_touch: Instant,
    dpms_triggered: bool,
}

/// How long a phone that woke from sleep by itself stays up once it is dark
/// and nothing holds sleep off, when its network still has to reconnect.
const UNATTENDED_SLEEP_DELAY: Duration = Duration::from_secs(20);

/// How long an unattended wake stays up when Wi-Fi already came back up
/// across s2idle via WoWLAN: keepalives and push notifications finish in well
/// under a second without waiting for a scan and association. Longer than a
/// driver takes to notice that the access point is gone: until then the link
/// still counts as up.
const UNATTENDED_CONNECTED_SLEEP_DELAY: Duration = Duration::from_secs(6);

/// How long a phone stays up once its user is done with it: its screen went
/// dark and nothing holds sleep off.
const DARK_SLEEP_DELAY: Duration = Duration::from_secs(30);

/// A dark phone that moved this much over the network during
/// `DARK_SLEEP_DELAY` still loads something, and stays up for another one.
const BUSY_NETWORK_BYTES: u64 = 1 << 20;

#[derive(Debug)]
pub struct IdlePolicy {
    configuration: IdlePolicyConfiguration,
    last_activity: Instant,
    inhibited: bool,
    /// An app holds automatic sleep off; the screen still turns off and
    /// locks on time.
    suspend_inhibited: bool,
    /// When a handheld was last free to sleep again: what held it off may
    /// have done so for longer than the timeout.
    suspend_freed_at: Option<Instant>,
    lock_triggered: bool,
    dpms_triggered: bool,
    suspend_triggered: bool,
    /// The mobile shell runs: a dark screen means its user is done.
    handheld: bool,
    /// How long a dark handheld stays up. None leaves sleep to the timeout.
    quiet_delay: Option<Duration>,
    /// Since when such a system is dark with nothing holding sleep off.
    quiet_since: Option<Instant>,
    /// The `quiet_since` the network's byte count was read for, and the count.
    quiet_network: Option<(Instant, u64)>,
    blanked_outputs: BTreeSet<OutputId>,
    manually_blanked: bool,
    /// When the dark screen locks, while `lock_after_screen_off` counts.
    screen_off_lock_at: Option<Instant>,
    /// When an inhibition that lasts only while something keeps happening
    /// ends unless it happens again: idling is looked at again then.
    inhibition_lapses_at: Option<Instant>,
    phone: Option<PhoneScreen>,
}

impl Default for IdlePolicy {
    fn default() -> Self {
        Self {
            // Remain disabled until the persisted Flutter setting reaches the
            // compositor. This avoids applying a transient default while the
            // shell restores its settings file.
            configuration: IdlePolicyConfiguration::default(),
            last_activity: Instant::now(),
            inhibited: false,
            suspend_inhibited: false,
            suspend_freed_at: None,
            lock_triggered: false,
            dpms_triggered: false,
            suspend_triggered: false,
            handheld: false,
            quiet_delay: None,
            quiet_since: None,
            quiet_network: None,
            blanked_outputs: BTreeSet::new(),
            manually_blanked: false,
            screen_off_lock_at: None,
            inhibition_lapses_at: None,
            phone: None,
        }
    }
}

impl IdlePolicy {
    /// What the idle timeout puts the system into.
    pub fn idle_sleep(&self) -> IdleSleep {
        self.configuration.idle_sleep
    }

    pub fn power_button_action(&self) -> PowerButtonAction {
        self.configuration.power_button_action
    }

    pub fn power_button_long_press(&self) -> PowerButtonLongPress {
        self.configuration.power_button_long_press
    }

    /// Follows a desk joining the phone (`phone` names the phone's panel) or
    /// leaving it. Returns whether to lock: the phone's panel went dark at the
    /// desk without locking, and it is now the only screen.
    pub fn set_phone_with_desk(&mut self, phone: Option<OutputId>, now: Instant) -> bool {
        let current = self.phone.as_ref().map(|screen| screen.output);
        if current == phone {
            return false;
        }
        self.phone = phone.map(|output| PhoneScreen {
            output,
            last_touch: now,
            dpms_triggered: false,
        });
        match (current, phone) {
            (Some(output), None) if self.blanked_outputs.contains(&output) => {
                self.manually_blanked = true;
                self.screen_went_off(now)
                    .unwrap_or(self.configuration.lock_timeout.is_some())
            }
            _ => false,
        }
    }

    /// Whether the mobile shell runs. A phone or tablet sleeps
    /// `DARK_SLEEP_DELAY` after its screen went dark, if the timeout does not
    /// come first; a PC, and a phone beside a desk, with the timeout alone.
    pub fn set_handheld(&mut self, handheld: bool) {
        if std::mem::replace(&mut self.handheld, handheld) != handheld {
            self.note_used();
        }
    }

    /// Someone uses the system.
    fn note_used(&mut self) {
        self.quiet_delay = self.handheld.then_some(DARK_SLEEP_DELAY);
        self.quiet_since = None;
    }

    /// Whether the phone's panel keeps its own idle clock.
    pub fn phone_output(&self) -> Option<OutputId> {
        self.phone.as_ref().map(|screen| screen.output)
    }

    /// A finger touched the phone's panel.
    pub fn note_phone_touch(&mut self, now: Instant) {
        self.note_used();
        if let Some(phone) = self.phone.as_mut() {
            phone.last_touch = now;
            phone.dpms_triggered = false;
        }
    }

    /// The phone's panel goes dark once nobody touched it for the display
    /// timeout, while the desk keeps its own. A visible inhibitor on the
    /// phone holds it lit.
    pub fn evaluate_phone(
        &mut self,
        now: Instant,
        inhibited: bool,
        powered: bool,
    ) -> Option<IdlePowerRequest> {
        let timeout = self.configuration.dpms_timeout;
        let phone = self.phone.as_mut()?;
        if inhibited {
            phone.last_touch = now;
            phone.dpms_triggered = false;
            return None;
        }
        if phone.dpms_triggered
            || !powered
            || timeout
                .is_none_or(|timeout| now.saturating_duration_since(phone.last_touch) < timeout)
        {
            return None;
        }
        phone.dpms_triggered = true;
        self.blanked_outputs.insert(phone.output);
        Some(IdlePowerRequest {
            output: phone.output,
            powered: false,
        })
    }

    /// A physical power press overrides the current output power state, even
    /// when an external power client originally switched the displays off.
    /// With a desk, it turns only the phone's panel off and on and never
    /// locks: the user goes on at the desk.
    pub fn toggle_now(
        &mut self,
        outputs: impl IntoIterator<Item = (OutputId, bool)>,
        now: Instant,
    ) -> IdlePolicyActions {
        self.note_used();
        self.reset_idle_interval(now);
        let outputs = outputs.into_iter().collect::<Vec<_>>();
        if let Some(phone) = self.phone.as_mut() {
            let output = phone.output;
            let powered = outputs
                .iter()
                .any(|(candidate, powered)| *candidate == output && *powered);
            if powered {
                phone.dpms_triggered = true;
                self.blanked_outputs.insert(output);
            } else {
                phone.last_touch = now;
                phone.dpms_triggered = false;
                self.blanked_outputs.remove(&output);
            }
            return IdlePolicyActions {
                power_requests: vec![IdlePowerRequest {
                    output,
                    powered: !powered,
                }],
                ..IdlePolicyActions::default()
            };
        }
        if outputs.iter().any(|(_, powered)| *powered) {
            IdlePolicyActions {
                power_requests: self.blank_now(outputs),
                lock: self
                    .screen_went_off(now)
                    .unwrap_or(self.configuration.lock_timeout.is_some()),
                ..IdlePolicyActions::default()
            }
        } else {
            self.blanked_outputs.clear();
            self.manually_blanked = false;
            self.screen_off_lock_at = None;
            IdlePolicyActions {
                power_requests: outputs
                    .into_iter()
                    .map(|(output, _)| IdlePowerRequest {
                        output,
                        powered: true,
                    })
                    .collect(),
                ..IdlePolicyActions::default()
            }
        }
    }

    /// Blanks every powered output explicitly while retaining native
    /// input-to-wake semantics independently of the configured idle timeout.
    pub fn blank_now(
        &mut self,
        outputs: impl IntoIterator<Item = (OutputId, bool)>,
    ) -> Vec<IdlePowerRequest> {
        let mut requests = Vec::new();
        for (output, powered) in outputs {
            // One the idle timeout is turning off already is the user's now.
            self.manually_blanked |= powered;
            if powered && self.blanked_outputs.insert(output) {
                requests.push(IdlePowerRequest {
                    output,
                    powered: false,
                });
            }
        }
        requests
    }

    /// Whether the user turned this output off, not the idle timeout, and
    /// nothing has asked for its light since.
    pub fn blanked_by_user(&self, output: OutputId) -> bool {
        self.manually_blanked && self.blanked_outputs.contains(&output)
    }

    pub fn configure(
        &mut self,
        configuration: IdlePolicyConfiguration,
        now: Instant,
    ) -> Vec<IdlePowerRequest> {
        if self.configuration == configuration {
            return Vec::new();
        }
        self.configuration = configuration;
        self.reset_idle_interval(now);
        if configuration.dpms_timeout.is_none() {
            return self.wake_blanked_outputs();
        }
        Vec::new()
    }

    /// The wake key targets the built-in panel, including an externally
    /// blanked display. It can never toggle a lit display off or unlock.
    pub fn wake_output_now(&mut self, output: OutputId, now: Instant) -> IdlePowerRequest {
        self.note_used();
        self.reset_idle_interval(now);
        if let Some(phone) = self.phone.as_mut().filter(|phone| phone.output == output) {
            phone.last_touch = now;
            phone.dpms_triggered = false;
        }
        self.blanked_outputs.remove(&output);
        self.manually_blanked &= !self.blanked_outputs.is_empty();
        self.screen_off_lock_at = None;
        IdlePowerRequest {
            output,
            powered: true,
        }
    }

    /// How long the user has not touched any input device.
    pub fn idle_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_activity)
    }

    /// The system came back from sleep. An alarm or a timer may have woken
    /// it, not the user, so a fresh interval starts and the next timeout
    /// suspends again. Dark screens stay dark: `Instant` stops during sleep,
    /// so without this the interval before the sleep would still count.
    ///
    /// An `unattended` system, a phone that nobody has woken yet, sleeps again
    /// `UNATTENDED_SLEEP_DELAY` after it is dark and nothing holds sleep off,
    /// if the timeout does not come first. After a sleep that failed the
    /// timeout alone counts, so it is not tried again so soon. Both end when
    /// someone uses the system.
    pub fn note_resume(&mut self, now: Instant, unattended: bool) {
        self.note_resume_connected(now, unattended, false);
    }

    /// Like [`Self::note_resume`], shortening the unattended hold to
    /// `UNATTENDED_CONNECTED_SLEEP_DELAY` when `network_up` is true (a WoWLAN
    /// link stayed associated across sleep so no scan/reconnect window is
    /// needed).
    pub fn note_resume_connected(&mut self, now: Instant, unattended: bool, network_up: bool) {
        self.reset_idle_interval(now);
        let delay = if network_up {
            UNATTENDED_CONNECTED_SLEEP_DELAY
        } else {
            UNATTENDED_SLEEP_DELAY
        };
        self.quiet_delay = unattended.then_some(delay);
        self.quiet_since = unattended.then_some(now);
    }

    /// Looks at the link again when the hold of a phone that woke connected is
    /// over. If it did not last, the phone was away from its access point and
    /// needs the time to reconnect after all, counted from the same moment.
    /// Called before `evaluate`, which otherwise puts the phone to sleep.
    pub fn recheck_link(&mut self, now: Instant, link_up: impl FnOnce() -> bool) {
        if self.quiet_delay == Some(UNATTENDED_CONNECTED_SLEEP_DELAY)
            && !self.suspend_triggered
            && self.quiet_sleep_at().is_some_and(|at| now >= at)
            && !link_up()
        {
            self.quiet_delay = Some(UNATTENDED_SLEEP_DELAY);
        }
    }

    /// An inhibition holds only until `at` unless renewed, as a moving
    /// full-screen window's does: the policy looks again then.
    pub fn inhibition_lapses_at(&mut self, at: Option<Instant>) {
        self.inhibition_lapses_at = at;
    }

    /// Hold automatic sleep off, or let it come again. Sleep that the
    /// inactivity already earned comes at the next evaluation once released,
    /// on a phone after `DARK_SLEEP_DELAY`. Returns whether that changed.
    pub fn set_suspend_inhibited(&mut self, inhibited: bool, now: Instant) -> bool {
        let changed = std::mem::replace(&mut self.suspend_inhibited, inhibited) != inhibited;
        if changed && !inhibited {
            self.suspend_freed_at = self.handheld.then_some(now);
            if let Some(since) = self.quiet_since.as_mut() {
                // A dark phone's delay counts again from here.
                *since = now;
            }
        }
        changed
    }

    /// Keeps a dark phone up while it still loads something, though never past
    /// the timeout. `count` reads how many bytes the network moved so far: once
    /// when the phone goes dark, and once more when its delay is over. Called
    /// around `evaluate`. A phone that woke by itself is left alone.
    pub fn follow_network(&mut self, now: Instant, count: impl FnOnce() -> Option<u64>) {
        let follows = self.quiet_delay == Some(DARK_SLEEP_DELAY) && !self.suspend_triggered;
        let Some((since, due)) = self
            .quiet_since
            .zip(self.quiet_sleep_at())
            .filter(|_| follows)
        else {
            self.quiet_network = None;
            return;
        };
        match self.quiet_network {
            Some((from, _)) if from == since && now < due => {}
            Some((from, before)) if from == since => {
                if let Some(bytes) = count()
                    && bytes.saturating_sub(before) >= BUSY_NETWORK_BYTES
                {
                    self.quiet_since = Some(now);
                    self.quiet_network = Some((now, bytes));
                }
            }
            _ => self.quiet_network = count().map(|bytes| (since, bytes)),
        }
    }

    /// The user's own hold ended, maybe with the screen already dark and
    /// nothing left to wake the event loop: the timeouts count from now.
    /// Whatever else still inhibits is seen when the first of them is due.
    pub fn note_inhibition_ended(&mut self, now: Instant) {
        if std::mem::replace(&mut self.inhibited, false) {
            self.reset_idle_interval(now);
        }
    }

    pub fn note_activity(&mut self, now: Instant) -> Vec<IdlePowerRequest> {
        self.note_used();
        self.light_screens(now)
    }

    /// A notification lights the screens for their usual timeout. Nobody may
    /// be there to see it, so an unattended phone stays unattended.
    pub fn light_screens(&mut self, now: Instant) -> Vec<IdlePowerRequest> {
        // Not to sleep on the way there.
        self.quiet_since = None;
        self.reset_idle_interval(now);
        self.wake_blanked_outputs()
    }

    pub fn evaluate<I>(&mut self, now: Instant, inhibited: bool, outputs: I) -> IdlePolicyActions
    where
        I: IntoIterator<Item = (OutputId, bool)>,
        I::IntoIter: Clone,
    {
        // The dark screen locks on time even while playback holds idling
        // off: the user chose to turn it off.
        let screen_off_lock = self.screen_off_lock_at.is_some_and(|at| now >= at);
        if screen_off_lock {
            self.screen_off_lock_at = None;
        }
        if inhibited {
            self.quiet_since = None;
            if !std::mem::replace(&mut self.inhibited, true) {
                self.reset_idle_interval(now);
            }
            // If playback starts remotely or between the timeout edge and the
            // KMS transition, honor it immediately rather than requiring a
            // separate physical input event.
            return IdlePolicyActions {
                // Inhibitors prevent automatic sleep; they cannot undo the
                // user's power button or explicit screen-off request.
                power_requests: if self.manually_blanked {
                    Vec::new()
                } else {
                    self.wake_blanked_outputs()
                },
                lock: screen_off_lock,
                ..IdlePolicyActions::default()
            };
        }
        if std::mem::replace(&mut self.inhibited, false) {
            // Give the user a full configured interval after playback ends.
            self.reset_idle_interval(now);
        }

        let outputs = outputs.into_iter();
        self.blanked_outputs
            .retain(|blanked| outputs.clone().any(|(output, _)| output == *blanked));
        let elapsed = now.saturating_duration_since(self.last_activity);
        let mut actions = IdlePolicyActions {
            lock: screen_off_lock,
            ..IdlePolicyActions::default()
        };

        if !self.lock_triggered
            && self
                .effective_lock_timeout()
                .is_some_and(|timeout| elapsed >= timeout)
        {
            self.lock_triggered = true;
            actions.lock = true;
        }

        let phone = self.phone_output();
        let dpms_due = self
            .configuration
            .dpms_timeout
            .is_some_and(|timeout| elapsed >= timeout);
        // A screen this policy turned off counts as dark before, and also
        // without, its KMS transition.
        let lit = outputs
            .clone()
            .any(|(output, powered)| powered && !self.blanked_outputs.contains(&output));
        self.follow_quiet(now, lit);
        let suspend_due = !self.suspend_inhibited
            && !self.suspend_triggered
            && (self.suspend_timeout_at().is_some_and(|at| now >= at)
                || self
                    .quiet_sleep_at()
                    .is_some_and(|deadline| now >= deadline));
        let can_suspend = suspend_due
            && (phone.is_none()
                || !outputs
                    .clone()
                    .any(|(output, powered)| Some(output) == phone && powered));
        if !self.dpms_triggered && (dpms_due || can_suspend) {
            self.dpms_triggered = true;
            self.follow_quiet(now, false);
            // The phone's panel keeps its own clock beside a desk.
            for (output, powered) in outputs.clone().filter(|(output, _)| Some(*output) != phone) {
                if powered && self.blanked_outputs.insert(output) {
                    actions.power_requests.push(IdlePowerRequest {
                        output,
                        powered: false,
                    });
                }
            }
            if !actions.power_requests.is_empty() && self.screen_went_off(now) == Some(true) {
                actions.lock = true;
            }
        }

        // If display-off and suspend share a threshold, or display-off is
        // disabled so suspend blanks the outputs first, give the compositor
        // one dispatch boundary to commit DPMS before logind suspends.
        // Beside a desk, nothing suspends while a screen is still lit.
        if actions.power_requests.is_empty()
            && (phone.is_none() || !outputs.clone().any(|(_, powered)| powered))
            && suspend_due
        {
            self.suspend_triggered = true;
            actions.suspend = true;
        }
        actions
    }

    /// The next instant at which inactivity can trigger an action.
    ///
    /// Input, inhibitor, configuration, and explicit power events wake the
    /// compositor independently. Between those edges the idle policy needs no
    /// polling; this deadline is the only timer it contributes.
    pub fn next_deadline(&self) -> Option<Instant> {
        let phone = self.phone.as_ref().and_then(|phone| {
            (!phone.dpms_triggered)
                .then_some(self.configuration.dpms_timeout?)
                .map(|timeout| phone.last_touch + timeout)
        });
        let idle = match (self.next_idle_deadline(), phone) {
            (Some(idle), Some(phone)) => Some(idle.min(phone)),
            (idle, phone) => idle.or(phone),
        };
        [idle, self.screen_off_lock_at, self.inhibition_lapses_at]
            .into_iter()
            .flatten()
            .min()
    }

    fn next_idle_deadline(&self) -> Option<Instant> {
        if self.inhibited {
            return None;
        }
        let mut deadline = None;
        if !self.lock_triggered {
            deadline = earlier(deadline, self.effective_lock_timeout());
        }
        if !self.dpms_triggered {
            deadline = earlier(deadline, self.configuration.dpms_timeout);
        }
        let deadline = deadline.map(|timeout| self.last_activity + timeout);
        let sleep = (!self.suspend_triggered && !self.suspend_inhibited)
            .then(|| [self.suspend_timeout_at(), self.quiet_sleep_at()])
            .into_iter()
            .flatten()
            .flatten();
        deadline.into_iter().chain(sleep).min()
    }

    /// When the timeout puts the system to sleep. A phone whose charger is
    /// pulled after hours has `DARK_SLEEP_DELAY` first: someone has it in
    /// hand.
    fn suspend_timeout_at(&self) -> Option<Instant> {
        let at = self.last_activity + self.effective_suspend_timeout()?;
        Some(
            self.suspend_freed_at
                .map_or(at, |freed| at.max(freed + DARK_SLEEP_DELAY)),
        )
    }

    /// Follows how long a phone is dark, `quiet_delay` allowing it to sleep
    /// for that. Beside a desk only the timeout counts, unless the phone woke
    /// by itself.
    fn follow_quiet(&mut self, now: Instant, lit: bool) {
        let timeout_alone = match self.quiet_delay {
            None => true,
            Some(delay) => delay == DARK_SLEEP_DELAY && self.phone.is_some(),
        };
        if timeout_alone || (lit && !self.dpms_triggered) {
            self.quiet_since = None;
        } else {
            self.quiet_since.get_or_insert(now);
        }
    }

    /// When a dark phone sleeps. Never with automatic sleep off or held off,
    /// and not before its lock delay is over: sleep locks the session.
    pub fn quiet_sleep_at(&self) -> Option<Instant> {
        if self.suspend_inhibited {
            return None;
        }
        self.effective_suspend_timeout()?;
        let sleep = self.quiet_since? + self.quiet_delay?;
        Some(
            self.screen_off_lock_at
                .map_or(sleep, |lock| sleep.max(lock)),
        )
    }

    pub fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.next_deadline().map_or(timeout, |deadline| {
            timeout.min(deadline.saturating_duration_since(now))
        })
    }

    pub fn note_external_power_request(&mut self, output: OutputId, _powered: bool) {
        // Explicit clients own their choice. In particular, an output which
        // wlopm leaves off must not be revived by the next activity edge.
        self.blanked_outputs.remove(&output);
    }

    pub fn note_power_failure(&mut self, output: OutputId, _now: Instant) {
        self.blanked_outputs.remove(&output);
        // `dpms_triggered` remains set so a rejected KMS transition does not
        // retry every event-loop turn or postpone later suspend.
    }

    fn reset_idle_interval(&mut self, now: Instant) {
        self.last_activity = now;
        self.lock_triggered = false;
        self.dpms_triggered = false;
        self.suspend_triggered = false;
    }

    /// The screen just went dark: with a screen-off delay configured,
    /// whether to lock now, else when, kept for `evaluate`. None when no
    /// delay is configured.
    fn screen_went_off(&mut self, now: Instant) -> Option<bool> {
        let delay = self.configuration.lock_after_screen_off?;
        if delay.is_zero() {
            return Some(true);
        }
        self.screen_off_lock_at.get_or_insert(now + delay);
        Some(false)
    }

    fn effective_lock_timeout(&self) -> Option<Duration> {
        self.configuration.lock_timeout.map(|timeout| {
            if self.configuration.dpms_timeout == Some(timeout) {
                timeout + LOCK_AFTER_DPMS_DELAY
            } else {
                timeout
            }
        })
    }

    fn effective_suspend_timeout(&self) -> Option<Duration> {
        self.configuration.suspend_timeout.map(|timeout| {
            self.effective_lock_timeout()
                .map_or(timeout, |lock_timeout| timeout.max(lock_timeout))
        })
    }

    /// Beside a desk, the phone's dark panel stays dark: only its power
    /// button, the wake key or a touch on it light it.
    fn wake_blanked_outputs(&mut self) -> Vec<IdlePowerRequest> {
        self.manually_blanked = false;
        self.screen_off_lock_at = None;
        let mut blanked = std::mem::take(&mut self.blanked_outputs);
        if let Some(phone) = self.phone_output()
            && blanked.remove(&phone)
        {
            self.blanked_outputs.insert(phone);
        }
        blanked
            .into_iter()
            .map(|output| IdlePowerRequest {
                output,
                powered: true,
            })
            .collect()
    }
}

fn earlier(current: Option<Duration>, candidate: Option<Duration>) -> Option<Duration> {
    match (current, candidate) {
        (Some(current), Some(candidate)) => Some(current.min(candidate)),
        (current, candidate) => current.or(candidate),
    }
}

#[cfg(test)]
#[path = "idle_policy/tests.rs"]
mod tests;
