//! Native compositor shortcuts evaluated before any shell or client routing.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::atomic_file::{self, AtomicFileError};
use super::keyboard_resize::KeyboardResize;
use super::window_layout::LayoutDirection;

const SHORTCUT_SCHEMA_VERSION: u64 = 15;
const OLDEST_SHORTCUT_SCHEMA_VERSION: u64 = 1;
const MAX_SHORTCUT_FILE_BYTES: usize = 128 * 1024;
pub(super) const MAX_SHORTCUTS: usize = 256;
const MAX_SHORTCUT_EXPRESSION_BYTES: usize = 128;
pub(super) const MAX_SPAWN_ARGUMENTS: usize = 64;
const MAX_SPAWN_ARGUMENT_BYTES: usize = 4096;
const MAX_SHELL_COMMAND_BYTES: usize = 4096;
const WINDOW_SWITCHER_GESTURE_HOLD_DELAY: Duration = Duration::from_millis(190);

const SHORTCUT_V2_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("ThreeFingerSwipeLeft", ShortcutAction::WindowSwitcher),
    ("ThreeFingerSwipeRight", ShortcutAction::WindowSwitcher),
];

const SHORTCUT_V3_ADDITIONS: &[(&str, ShortcutAction)] =
    &[("Super+Shift+M", ShortcutAction::MinimizeAllWindows)];

const SHORTCUT_V4_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("Super+Left", ShortcutAction::FocusLeft),
    ("Super+Right", ShortcutAction::FocusRight),
    ("Super+Up", ShortcutAction::FocusUp),
    ("Super+Down", ShortcutAction::FocusDown),
    ("Super+Ctrl+Left", ShortcutAction::SwapLeft),
    ("Super+Ctrl+Right", ShortcutAction::SwapRight),
    ("Super+Ctrl+Up", ShortcutAction::SwapUp),
    ("Super+Ctrl+Down", ShortcutAction::SwapDown),
];

const SHORTCUT_V5_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("Super+Alt+Left", ShortcutAction::PreviousWorkspace),
    ("Super+Alt+Right", ShortcutAction::NextWorkspace),
    (
        "Super+Alt+Shift+Left",
        ShortcutAction::MoveToPreviousWorkspace,
    ),
    ("Super+Alt+Shift+Right", ShortcutAction::MoveToNextWorkspace),
    ("Super+1", ShortcutAction::SwitchWorkspace1),
    ("Super+2", ShortcutAction::SwitchWorkspace2),
    ("Super+3", ShortcutAction::SwitchWorkspace3),
    ("Super+4", ShortcutAction::SwitchWorkspace4),
    ("Super+5", ShortcutAction::SwitchWorkspace5),
    ("Super+6", ShortcutAction::SwitchWorkspace6),
    ("Super+7", ShortcutAction::SwitchWorkspace7),
    ("Super+8", ShortcutAction::SwitchWorkspace8),
    ("Super+9", ShortcutAction::SwitchWorkspace9),
    ("Super+Shift+1", ShortcutAction::MoveToWorkspace1),
    ("Super+Shift+2", ShortcutAction::MoveToWorkspace2),
    ("Super+Shift+3", ShortcutAction::MoveToWorkspace3),
    ("Super+Shift+4", ShortcutAction::MoveToWorkspace4),
    ("Super+Shift+5", ShortcutAction::MoveToWorkspace5),
    ("Super+Shift+6", ShortcutAction::MoveToWorkspace6),
    ("Super+Shift+7", ShortcutAction::MoveToWorkspace7),
    ("Super+Shift+8", ShortcutAction::MoveToWorkspace8),
    ("Super+Shift+9", ShortcutAction::MoveToWorkspace9),
];

const SHORTCUT_V6_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("FourFingerSwipeRight", ShortcutAction::PreviousWorkspace),
    ("FourFingerSwipeLeft", ShortcutAction::NextWorkspace),
];

const SHORTCUT_V9_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("FourFingerSwipeDown", ShortcutAction::PreviousWorkspace),
    ("FourFingerSwipeUp", ShortcutAction::NextWorkspace),
];

const SHORTCUT_V10_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("Super+Minus", ShortcutAction::ResizeShrinkWidth),
    ("Super+Equal", ShortcutAction::ResizeGrowWidth),
    ("Super+Shift+Minus", ShortcutAction::ResizeShrinkHeight),
    ("Super+Shift+Equal", ShortcutAction::ResizeGrowHeight),
];

const SHORTCUT_V13_ADDITIONS: &[(&str, ShortcutAction)] =
    &[("Super+R", ShortcutAction::CyclePresetWindowWidth)];

const SHORTCUT_V14_ADDITIONS: &[(&str, ShortcutAction)] = &[
    ("Super+WheelUp", ShortcutAction::ScrollLayoutUp),
    ("Super+WheelDown", ShortcutAction::ScrollLayoutDown),
];

const SHORTCUT_V12_PLUGIN_ADDITIONS: &[(&str, &str)] =
    &[("Super+Alt+P", crate::plugin_actions::COLOR_TUNING_ACTION)];

const KEY_ESCAPE: u32 = 1;
const KEY_BACKSPACE: u32 = 14;
const KEY_TAB: u32 = 15;
const KEY_SPACE: u32 = 57;
const KEY_UP: u32 = 103;
const KEY_MUTE: u32 = 113;
const KEY_VOLUME_DOWN: u32 = 114;
const KEY_VOLUME_UP: u32 = 115;
const KEY_BRIGHTNESS_DOWN: u32 = 224;
const KEY_BRIGHTNESS_UP: u32 = 225;
const KEY_UNKNOWN: u32 = 240;
const KEY_MIC_MUTE: u32 = 248;
const KEY_LEFT_CTRL: u32 = 29;
const KEY_LEFT_ALT: u32 = 56;
const KEY_RIGHT_CTRL: u32 = 97;
const KEY_RIGHT_ALT: u32 = 100;
const KEY_LEFT_META: u32 = 125;
const KEY_RIGHT_META: u32 = 126;
const KEY_LEFT_SHIFT: u32 = 42;
const KEY_RIGHT_SHIFT: u32 = 54;
const KEY_F1: u32 = 59;
const KEY_F10: u32 = 68;
const KEY_F11: u32 = 87;
const KEY_F12: u32 = 88;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;
const BTN_TASK: u32 = 0x117;
// One wheel notch is a press and a release of a code past the kernel's last
// one (KEY_MAX, 0x2ff), so a chord names the wheel as it names a key.
const WHEEL_UP: u32 = 0x300;
const WHEEL_DOWN: u32 = 0x301;
const WHEEL_LEFT: u32 = 0x302;
const WHEEL_RIGHT: u32 = 0x303;

const LEFT_MODIFIER: u8 = 1 << 0;
const RIGHT_MODIFIER: u8 = 1 << 1;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Modifier {
    Super,
    Ctrl,
    Alt,
    Shift,
}

impl Modifier {
    const fn flag(self) -> u8 {
        match self {
            Self::Super => 1 << 0,
            Self::Ctrl => 1 << 1,
            Self::Alt => 1 << 2,
            Self::Shift => 1 << 3,
        }
    }

    const fn canonical_name(self) -> &'static str {
        match self {
            Self::Super => "Super",
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum TriggerKey {
    Evdev(u32),
    ModifierTap(Modifier),
    Gesture(ShortcutGesture),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ShortcutTrigger {
    modifiers: u8,
    key: TriggerKey,
    canonical: String,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ShortcutGesture {
    ThreeFingerSwipeUp,
    ThreeFingerSwipeDown,
    ThreeFingerSwipeLeft,
    ThreeFingerSwipeRight,
    FourFingerSwipeUp,
    FourFingerSwipeDown,
    FourFingerSwipeLeft,
    FourFingerSwipeRight,
}

impl ShortcutGesture {
    const fn canonical_name(self) -> &'static str {
        match self {
            Self::ThreeFingerSwipeUp => "ThreeFingerSwipeUp",
            Self::ThreeFingerSwipeDown => "ThreeFingerSwipeDown",
            Self::ThreeFingerSwipeLeft => "ThreeFingerSwipeLeft",
            Self::ThreeFingerSwipeRight => "ThreeFingerSwipeRight",
            Self::FourFingerSwipeUp => "FourFingerSwipeUp",
            Self::FourFingerSwipeDown => "FourFingerSwipeDown",
            Self::FourFingerSwipeLeft => "FourFingerSwipeLeft",
            Self::FourFingerSwipeRight => "FourFingerSwipeRight",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum ShortcutAction {
    Shutdown,
    OpenApplications,
    OpenDashboard,
    ToggleOverview,
    OpenOverview,
    CloseOverview,
    ToggleVerticalMaximize,
    ResizeGrowWidth,
    ResizeShrinkWidth,
    ResizeGrowHeight,
    ResizeShrinkHeight,
    ResetWindowHeight,
    ResetWindowWidth,
    CyclePresetWindowWidth,
    WindowSwitcher,
    OpenClipboard,
    CaptureRegion,
    CloseWindow,
    MinimizeWindow,
    MinimizeAllWindows,
    ToggleMaximize,
    ToggleFullscreen,
    ToggleWindowAlwaysOnTop,
    ReleasePointer,
    LockScreen,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    NextKeyboardLayout,
    PreviousKeyboardLayout,
    OpenSettings,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    FocusNextMonitor,
    FocusPreviousMonitor,
    ScrollLayoutUp,
    ScrollLayoutDown,
    SwapLeft,
    SwapRight,
    SwapUp,
    SwapDown,
    PreviousWorkspace,
    NextWorkspace,
    MoveToPreviousWorkspace,
    MoveToNextWorkspace,
    SwitchWorkspace1,
    SwitchWorkspace2,
    SwitchWorkspace3,
    SwitchWorkspace4,
    SwitchWorkspace5,
    SwitchWorkspace6,
    SwitchWorkspace7,
    SwitchWorkspace8,
    SwitchWorkspace9,
    MoveToWorkspace1,
    MoveToWorkspace2,
    MoveToWorkspace3,
    MoveToWorkspace4,
    MoveToWorkspace5,
    MoveToWorkspace6,
    MoveToWorkspace7,
    MoveToWorkspace8,
    MoveToWorkspace9,
}

impl ShortcutAction {
    pub(super) const ALL: [Self; 67] = [
        Self::OpenApplications,
        Self::OpenDashboard,
        Self::OpenSettings,
        Self::ToggleOverview,
        Self::OpenOverview,
        Self::CloseOverview,
        Self::WindowSwitcher,
        Self::OpenClipboard,
        Self::CaptureRegion,
        Self::CloseWindow,
        Self::MinimizeWindow,
        Self::MinimizeAllWindows,
        Self::ToggleVerticalMaximize,
        Self::ResizeGrowWidth,
        Self::ResizeShrinkWidth,
        Self::ResizeGrowHeight,
        Self::ResizeShrinkHeight,
        Self::ResetWindowHeight,
        Self::ResetWindowWidth,
        Self::CyclePresetWindowWidth,
        Self::ToggleMaximize,
        Self::ToggleFullscreen,
        Self::ToggleWindowAlwaysOnTop,
        Self::ReleasePointer,
        Self::LockScreen,
        Self::Shutdown,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::VolumeMute,
        Self::BrightnessUp,
        Self::BrightnessDown,
        Self::NextKeyboardLayout,
        Self::PreviousKeyboardLayout,
        Self::FocusLeft,
        Self::FocusRight,
        Self::FocusUp,
        Self::FocusDown,
        Self::FocusNextMonitor,
        Self::FocusPreviousMonitor,
        Self::ScrollLayoutUp,
        Self::ScrollLayoutDown,
        Self::SwapLeft,
        Self::SwapRight,
        Self::SwapUp,
        Self::SwapDown,
        Self::PreviousWorkspace,
        Self::NextWorkspace,
        Self::MoveToPreviousWorkspace,
        Self::MoveToNextWorkspace,
        Self::SwitchWorkspace1,
        Self::SwitchWorkspace2,
        Self::SwitchWorkspace3,
        Self::SwitchWorkspace4,
        Self::SwitchWorkspace5,
        Self::SwitchWorkspace6,
        Self::SwitchWorkspace7,
        Self::SwitchWorkspace8,
        Self::SwitchWorkspace9,
        Self::MoveToWorkspace1,
        Self::MoveToWorkspace2,
        Self::MoveToWorkspace3,
        Self::MoveToWorkspace4,
        Self::MoveToWorkspace5,
        Self::MoveToWorkspace6,
        Self::MoveToWorkspace7,
        Self::MoveToWorkspace8,
        Self::MoveToWorkspace9,
    ];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShortcutInputKind {
    Key,
    Pointer,
    Gesture,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShortcutInputCategory {
    Modifier,
    Navigation,
    Editing,
    Punctuation,
    Function,
    Media,
    Hardware,
    Special,
    Gesture,
    Pointer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ShortcutInputDefinition {
    pub(super) canonical: String,
    pub(super) kind: ShortcutInputKind,
    pub(super) category: ShortcutInputCategory,
    pub(super) aliases: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ShortcutValidation {
    Valid {
        canonical: String,
    },
    Conflict {
        canonical: String,
        binding: ShortcutBinding,
    },
    Invalid {
        error: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum ShortcutTarget {
    PluginAction {
        id: String,
    },
    DenialAction {
        action: ShortcutAction,
    },
    Spawn {
        command: Vec<String>,
        #[serde(
            default,
            rename = "desktopFileId",
            skip_serializing_if = "Option::is_none"
        )]
        desktop_file_id: Option<String>,
    },
    SpawnSh {
        command: String,
    },
}

impl ShortcutTarget {
    fn validate(&self) -> Result<(), ShortcutError> {
        match self {
            Self::PluginAction { id } => {
                if crate::plugin_actions::valid_id(id) {
                    Ok(())
                } else {
                    Err(ShortcutError::Document("invalid plugin action ID".into()))
                }
            }
            Self::DenialAction { .. } => Ok(()),
            Self::Spawn {
                command,
                desktop_file_id,
            } => {
                validate_spawn(command)?;
                if let Some(desktop_file_id) = desktop_file_id {
                    crate::settings::validate_desktop_file_id(desktop_file_id).map_err(
                        |error| {
                            ShortcutError::Document(format!(
                                "spawn desktop-file identity is invalid: {error}"
                            ))
                        },
                    )?;
                }
                Ok(())
            }
            Self::SpawnSh { command } => validate_spawn_sh(command),
        }
    }

    fn repeats(&self) -> bool {
        matches!(
            self,
            Self::DenialAction {
                action: ShortcutAction::VolumeUp
                    | ShortcutAction::VolumeDown
                    | ShortcutAction::BrightnessUp
                    | ShortcutAction::BrightnessDown
                    | ShortcutAction::ResizeGrowWidth
                    | ShortcutAction::ResizeShrinkWidth
                    | ShortcutAction::ResizeGrowHeight
                    | ShortcutAction::ResizeShrinkHeight
                    | ShortcutAction::FocusLeft
                    | ShortcutAction::FocusRight
                    | ShortcutAction::FocusUp
                    | ShortcutAction::FocusDown
                    | ShortcutAction::ScrollLayoutUp
                    | ShortcutAction::ScrollLayoutDown
                    | ShortcutAction::SwapLeft
                    | ShortcutAction::SwapRight
                    | ShortcutAction::SwapUp
                    | ShortcutAction::SwapDown
                    | ShortcutAction::PreviousWorkspace
                    | ShortcutAction::NextWorkspace
                    | ShortcutAction::MoveToPreviousWorkspace
                    | ShortcutAction::MoveToNextWorkspace,
            }
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShortcutBinding {
    pub(super) shortcut: String,
    pub(super) target: ShortcutTarget,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShortcutFile {
    pub(super) version: u64,
    pub(super) revision: u64,
    pub(super) shortcuts: Vec<ShortcutBinding>,
}

#[derive(Clone, Debug)]
struct CompiledShortcut {
    trigger: ShortcutTrigger,
    target: ShortcutTarget,
}

#[derive(Debug)]
pub(super) enum ShortcutError {
    Path(String),
    Io(std::io::Error),
    Json(serde_json::Error),
    Document(String),
    Revision { expected: u64, actual: u64 },
    Changed,
    Missing(String),
}

impl fmt::Display for ShortcutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(reason) | Self::Document(reason) | Self::Missing(reason) => {
                formatter.write_str(reason)
            }
            Self::Io(error) => write!(formatter, "shortcut file I/O failed: {error}"),
            Self::Json(error) => write!(formatter, "shortcut file JSON is invalid: {error}"),
            Self::Revision { expected, actual } => write!(
                formatter,
                "shortcut revision conflict: expected {expected}, current revision is {actual}"
            ),
            Self::Changed => formatter.write_str(
                "shortcut file changed outside Denial; restart Denial before saving again",
            ),
        }
    }
}

impl Error for ShortcutError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Path(_)
            | Self::Document(_)
            | Self::Revision { .. }
            | Self::Changed
            | Self::Missing(_) => None,
        }
    }
}

impl From<std::io::Error> for ShortcutError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ShortcutError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<AtomicFileError> for ShortcutError {
    fn from(error: AtomicFileError) -> Self {
        match error {
            AtomicFileError::NotRegularFile(path) => Self::Path(format!(
                "shortcut path {} is not a regular file",
                path.display()
            )),
            AtomicFileError::TooLarge { max_bytes } => {
                Self::Document(format!("shortcut file exceeds {max_bytes} bytes"))
            }
            AtomicFileError::ParentNotDirectory(parent) => Self::Path(format!(
                "shortcut directory {} is not a directory",
                parent.display()
            )),
            AtomicFileError::MissingParent(path) => {
                Self::Path(format!("shortcut path {} has no parent", path.display()))
            }
            AtomicFileError::MissingFileName(_) => {
                Self::Path("shortcut path has no file name".to_owned())
            }
            AtomicFileError::TempAllocationFailed(_) => {
                Self::Path("could not allocate a unique shortcut transaction file".to_owned())
            }
            AtomicFileError::Io(error) => Self::Io(error),
        }
    }
}

pub(super) struct ShortcutManager {
    path: PathBuf,
    file: ShortcutFile,
    persisted_bytes: Vec<u8>,
}

impl ShortcutManager {
    pub(super) fn load() -> Result<Self, ShortcutError> {
        Self::load_path(shortcut_path()?)
    }

    fn load_path(path: PathBuf) -> Result<Self, ShortcutError> {
        let (file, bytes, migration) = match fs::symlink_metadata(&path) {
            // A locked encrypted home hides the file and takes no new one:
            // the defaults serve until it unlocks and the file is read.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && super::authentication::home_key::locked() =>
            {
                let file = default_shortcut_file();
                let persisted_bytes = render_shortcut_file(&file)?;
                return Ok(Self {
                    path,
                    file,
                    persisted_bytes,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_default_file(&path)?;
                read_and_parse(&path)?
            }
            Err(error) => return Err(error.into()),
            Ok(_) => match read_and_parse(&path) {
                Ok(loaded) => loaded,
                Err(error) => {
                    let moved_to = move_invalid_file_aside(&path)?;
                    warn!(
                        %error,
                        path = %path.display(),
                        moved_to = %moved_to.display(),
                        "moved invalid shortcut file aside and restored Denial defaults"
                    );
                    write_default_file(&path)?;
                    read_and_parse(&path)?
                }
            },
        };

        let bytes = if let Some(added) = migration {
            let migrated = render_shortcut_file(&file)?;
            replace_shortcut_file(&path, &migrated)?;
            info!(
                path = %path.display(),
                version = SHORTCUT_SCHEMA_VERSION,
                changed = added,
                "migrated shortcut configuration"
            );
            migrated
        } else {
            bytes
        };
        Ok(Self {
            path,
            file,
            persisted_bytes: bytes,
        })
    }

    pub(super) fn revision(&self) -> u64 {
        self.file.revision
    }

    pub(super) fn file(&self) -> &ShortcutFile {
        &self.file
    }

    pub(super) fn engine(&self) -> ShortcutEngine {
        ShortcutEngine::from_file(&self.file)
            .expect("loaded shortcut file was validated before engine construction")
    }

    pub(super) fn validate_shortcut(
        &self,
        binding: &ShortcutBinding,
        existing_shortcut: Option<&str>,
    ) -> ShortcutValidation {
        if let Err(error) = binding.target.validate() {
            return ShortcutValidation::Invalid {
                error: error.to_string(),
            };
        }
        let trigger = match parse_shortcut(&binding.shortcut) {
            Ok(trigger) => trigger,
            Err(error) => {
                return ShortcutValidation::Invalid {
                    error: error.to_string(),
                };
            }
        };
        let existing = existing_shortcut
            .and_then(|shortcut| parse_shortcut(shortcut).ok())
            .map(|trigger| trigger.canonical);
        let conflict = self.file.shortcuts.iter().find(|binding| {
            let Ok(configured) = parse_shortcut(&binding.shortcut) else {
                return false;
            };
            configured == trigger && existing.as_deref() != Some(configured.canonical.as_str())
        });
        match conflict {
            Some(binding) => ShortcutValidation::Conflict {
                canonical: trigger.canonical,
                binding: binding.clone(),
            },
            None => ShortcutValidation::Valid {
                canonical: trigger.canonical,
            },
        }
    }

    pub(super) fn prepare_add(
        &self,
        expected_revision: u64,
        binding: ShortcutBinding,
    ) -> Result<PreparedShortcutUpdate, ShortcutError> {
        self.check_revision(expected_revision)?;
        let binding = canonical_binding(binding)?;
        let mut file = self.file.clone();
        file.shortcuts.push(binding);
        self.prepare(file)
    }

    pub(super) fn prepare_update(
        &self,
        expected_revision: u64,
        existing_shortcut: &str,
        binding: ShortcutBinding,
    ) -> Result<PreparedShortcutUpdate, ShortcutError> {
        self.check_revision(expected_revision)?;
        let existing = parse_shortcut(existing_shortcut)?.canonical;
        let binding = canonical_binding(binding)?;
        let mut file = self.file.clone();
        let index = file
            .shortcuts
            .iter()
            .position(|configured| configured.shortcut == existing)
            .ok_or_else(|| {
                ShortcutError::Missing(format!("shortcut {existing:?} does not exist"))
            })?;
        file.shortcuts[index] = binding;
        self.prepare(file)
    }

    pub(super) fn prepare_remove(
        &self,
        expected_revision: u64,
        shortcut: &str,
    ) -> Result<PreparedShortcutUpdate, ShortcutError> {
        self.check_revision(expected_revision)?;
        let canonical = parse_shortcut(shortcut)?.canonical;
        let mut file = self.file.clone();
        let index = file
            .shortcuts
            .iter()
            .position(|binding| binding.shortcut == canonical)
            .ok_or_else(|| {
                ShortcutError::Missing(format!("shortcut {canonical:?} does not exist"))
            })?;
        file.shortcuts.remove(index);
        self.prepare(file)
    }

    pub(super) fn prepare_restore(
        &self,
        expected_revision: u64,
    ) -> Result<PreparedShortcutUpdate, ShortcutError> {
        self.check_revision(expected_revision)?;
        self.prepare(default_shortcut_file())
    }

    pub(super) fn commit(
        &mut self,
        mut prepared: PreparedShortcutUpdate,
    ) -> Result<(), ShortcutError> {
        if prepared.target != self.path {
            return Err(ShortcutError::Path(
                "prepared shortcut target does not match the active store".to_owned(),
            ));
        }
        if read_shortcut_bytes(&self.path)? != self.persisted_bytes {
            return Err(ShortcutError::Changed);
        }
        fs::rename(&prepared.temporary, &self.path)?;
        prepared.committed = true;
        self.file = std::mem::replace(&mut prepared.file, empty_shortcut_file());
        self.persisted_bytes = std::mem::take(&mut prepared.bytes);
        atomic_file::sync_parent(&self.path);
        Ok(())
    }

    fn check_revision(&self, expected: u64) -> Result<(), ShortcutError> {
        if expected != self.file.revision {
            return Err(ShortcutError::Revision {
                expected,
                actual: self.file.revision,
            });
        }
        Ok(())
    }

    fn prepare(&self, mut file: ShortcutFile) -> Result<PreparedShortcutUpdate, ShortcutError> {
        file.version = SHORTCUT_SCHEMA_VERSION;
        file.revision = self
            .file
            .revision
            .checked_add(1)
            .ok_or_else(|| ShortcutError::Document("shortcut revision exhausted".to_owned()))?;
        normalize_and_compile_shortcuts(&mut file)?;
        let bytes = render_shortcut_file(&file)?;
        let temporary = atomic_file::write_temporary_file(&self.path, &bytes, true)?;
        let engine = ShortcutEngine::from_file(&file)?;
        Ok(PreparedShortcutUpdate {
            target: self.path.clone(),
            temporary,
            file,
            bytes,
            engine: Some(engine),
            committed: false,
        })
    }
}

pub(super) struct PreparedShortcutUpdate {
    target: PathBuf,
    temporary: PathBuf,
    file: ShortcutFile,
    bytes: Vec<u8>,
    engine: Option<ShortcutEngine>,
    committed: bool,
}

impl PreparedShortcutUpdate {
    pub(super) fn take_engine(&mut self) -> ShortcutEngine {
        self.engine
            .take()
            .expect("prepared shortcut engine was already installed")
    }
}

impl Drop for PreparedShortcutUpdate {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temporary);
        }
    }
}

fn empty_shortcut_file() -> ShortcutFile {
    ShortcutFile {
        version: SHORTCUT_SCHEMA_VERSION,
        revision: 1,
        shortcuts: Vec::new(),
    }
}

fn canonical_binding(binding: ShortcutBinding) -> Result<ShortcutBinding, ShortcutError> {
    binding.target.validate()?;
    Ok(ShortcutBinding {
        shortcut: parse_shortcut(&binding.shortcut)?.canonical,
        target: binding.target,
    })
}

fn validate_spawn(arguments: &[String]) -> Result<(), ShortcutError> {
    if arguments.is_empty() || arguments.len() > MAX_SPAWN_ARGUMENTS {
        return Err(ShortcutError::Document(format!(
            "spawn must contain between 1 and {MAX_SPAWN_ARGUMENTS} arguments"
        )));
    }
    for (index, argument) in arguments.iter().enumerate() {
        if argument.len() > MAX_SPAWN_ARGUMENT_BYTES || argument.contains('\0') {
            return Err(ShortcutError::Document(format!(
                "spawn argument {index} must contain at most {MAX_SPAWN_ARGUMENT_BYTES} bytes and no NUL character"
            )));
        }
    }
    if arguments[0].is_empty() {
        return Err(ShortcutError::Document(
            "spawn program must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn validate_spawn_sh(command: &str) -> Result<(), ShortcutError> {
    if command.is_empty() || command.len() > MAX_SHELL_COMMAND_BYTES || command.contains('\0') {
        return Err(ShortcutError::Document(format!(
            "spawnSh command must contain between 1 and {MAX_SHELL_COMMAND_BYTES} bytes and no NUL character"
        )));
    }
    Ok(())
}

fn read_and_parse(path: &Path) -> Result<(ShortcutFile, Vec<u8>, Option<usize>), ShortcutError> {
    let bytes = read_shortcut_bytes(path)?;
    let mut document = serde_json::from_slice::<serde_json::Value>(&bytes)?;
    let removed = remove_retired_shortcut_actions(&mut document);
    let mut file = serde_json::from_value::<ShortcutFile>(document)?;
    let migration = migrate_shortcut_file(&mut file)?;
    let migration = match migration {
        Some(changed) => Some(changed + removed),
        None if removed > 0 => {
            file.revision = file.revision.saturating_add(1);
            Some(removed)
        }
        None => None,
    };
    normalize_and_compile_shortcuts(&mut file)?;
    Ok((file, bytes, migration))
}

/// Removes actions retired before their typed representation is decoded.
///
/// Version 6 briefly exposed the discarded workspace overview. Cleaning the
/// raw document lets upgraded installations retain every unrelated custom
/// shortcut without keeping the removed action executable or configurable.
fn remove_retired_shortcut_actions(document: &mut serde_json::Value) -> usize {
    let Some(shortcuts) = document
        .get_mut("shortcuts")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return 0;
    };
    let before = shortcuts.len();
    shortcuts.retain(|binding| {
        let target = binding.get("target");
        target
            .and_then(|target| target.get("type"))
            .and_then(serde_json::Value::as_str)
            != Some("denialAction")
            || target
                .and_then(|target| target.get("action"))
                .and_then(serde_json::Value::as_str)
                != Some("openWorkspaces")
    });
    before - shortcuts.len()
}

fn migrate_shortcut_file(file: &mut ShortcutFile) -> Result<Option<usize>, ShortcutError> {
    let invert_workspace_swipe_defaults = matches!(file.version, 6 | 7);
    let additions: &[&[(&str, ShortcutAction)]] = match file.version {
        SHORTCUT_SCHEMA_VERSION => return Ok(None),
        OLDEST_SHORTCUT_SCHEMA_VERSION => &[
            SHORTCUT_V2_ADDITIONS,
            SHORTCUT_V3_ADDITIONS,
            SHORTCUT_V4_ADDITIONS,
            SHORTCUT_V5_ADDITIONS,
            SHORTCUT_V6_ADDITIONS,
            SHORTCUT_V9_ADDITIONS,
        ],
        2 => &[
            SHORTCUT_V3_ADDITIONS,
            SHORTCUT_V4_ADDITIONS,
            SHORTCUT_V5_ADDITIONS,
            SHORTCUT_V6_ADDITIONS,
            SHORTCUT_V9_ADDITIONS,
        ],
        3 => &[
            SHORTCUT_V4_ADDITIONS,
            SHORTCUT_V5_ADDITIONS,
            SHORTCUT_V6_ADDITIONS,
            SHORTCUT_V9_ADDITIONS,
        ],
        4 => &[
            SHORTCUT_V5_ADDITIONS,
            SHORTCUT_V6_ADDITIONS,
            SHORTCUT_V9_ADDITIONS,
        ],
        5 => &[SHORTCUT_V6_ADDITIONS, SHORTCUT_V9_ADDITIONS],
        6 => &[SHORTCUT_V9_ADDITIONS],
        7 => &[SHORTCUT_V9_ADDITIONS],
        8 => &[SHORTCUT_V9_ADDITIONS],
        9..=14 => &[],
        version => {
            return Err(ShortcutError::Document(format!(
                "shortcut version {version} is not supported; expected {OLDEST_SHORTCUT_SCHEMA_VERSION}..={SHORTCUT_SCHEMA_VERSION}"
            )));
        }
    };
    if file.revision == 0 {
        return Err(ShortcutError::Document(
            "shortcut revision must be greater than zero".to_owned(),
        ));
    }
    if file.shortcuts.len() > MAX_SHORTCUTS {
        return Err(ShortcutError::Document(format!(
            "shortcut count exceeds {MAX_SHORTCUTS}"
        )));
    }

    // Up to version 14 openOverview also closed the overview. That action is
    // toggleOverview now.
    let mut changed = migrate_action(
        file,
        ShortcutAction::OpenOverview,
        &ShortcutTarget::DenialAction {
            action: ShortcutAction::ToggleOverview,
        },
    );

    // Versions 10 to 14 already applied earlier migrations. Preserve every
    // user deletion and remapping; add only what came after.
    if file.version >= 10 {
        if file.version == 10 {
            changed += migrate_launcher_targets(file);
        }
        if file.version < 12 {
            changed += add_default_plugin_shortcuts(file)?;
        }
        if file.version < 13 {
            changed += add_default_actions(file, SHORTCUT_V13_ADDITIONS)?;
        }
        if file.version < 14 {
            changed += add_default_actions(file, SHORTCUT_V14_ADDITIONS)?;
        }
        file.version = SHORTCUT_SCHEMA_VERSION;
        file.revision = file.revision.saturating_add(1);
        return Ok(Some(changed));
    }

    // SUPER+Arrow is the directional vocabulary. Relocate only Denial's exact
    // legacy default; a user-authored action on SUPER+Up remains untouched.
    let relocated =
        migrate_default_shortcut(file, "Super+Up", ShortcutAction::ToggleMaximize, "Super+W")?;
    changed += usize::from(relocated);
    if invert_workspace_swipe_defaults {
        changed += usize::from(migrate_default_shortcut_action(
            file,
            "FourFingerSwipeRight",
            ShortcutAction::NextWorkspace,
            ShortcutAction::PreviousWorkspace,
        )?);
        changed += usize::from(migrate_default_shortcut_action(
            file,
            "FourFingerSwipeLeft",
            ShortcutAction::PreviousWorkspace,
            ShortcutAction::NextWorkspace,
        )?);
    }
    let mut configured = HashSet::with_capacity(file.shortcuts.len());
    for binding in &file.shortcuts {
        configured.insert(parse_shortcut(&binding.shortcut)?);
    }
    for additions in additions.iter().copied().chain([
        SHORTCUT_V10_ADDITIONS,
        SHORTCUT_V13_ADDITIONS,
        SHORTCUT_V14_ADDITIONS,
    ]) {
        for &(shortcut, action) in additions {
            let trigger = parse_shortcut(shortcut)?;
            if configured.contains(&trigger) || file.shortcuts.len() == MAX_SHORTCUTS {
                continue;
            }
            configured.insert(trigger.clone());
            file.shortcuts.push(ShortcutBinding {
                shortcut: trigger.canonical,
                target: if action == ShortcutAction::OpenApplications {
                    ShortcutTarget::PluginAction {
                        id: crate::plugin_actions::LEGACY_LAUNCHER_ACTION.into(),
                    }
                } else {
                    ShortcutTarget::DenialAction { action }
                },
            });
            changed += 1;
        }
    }
    changed += migrate_launcher_targets(file);
    changed += add_default_plugin_shortcuts(file)?;
    file.version = SHORTCUT_SCHEMA_VERSION;
    file.revision = file.revision.saturating_add(1);
    Ok(Some(changed))
}

/// Binds Denial actions to triggers the user left free.
fn add_default_actions(
    file: &mut ShortcutFile,
    additions: &[(&str, ShortcutAction)],
) -> Result<usize, ShortcutError> {
    let mut configured = HashSet::with_capacity(file.shortcuts.len());
    for binding in &file.shortcuts {
        configured.insert(parse_shortcut(&binding.shortcut)?);
    }
    let mut changed = 0;
    for &(shortcut, action) in additions {
        let trigger = parse_shortcut(shortcut)?;
        if configured.contains(&trigger) || file.shortcuts.len() == MAX_SHORTCUTS {
            continue;
        }
        configured.insert(trigger.clone());
        file.shortcuts.push(ShortcutBinding {
            shortcut: trigger.canonical,
            target: ShortcutTarget::DenialAction { action },
        });
        changed += 1;
    }
    Ok(changed)
}

/// Binds the default shell actions to triggers the user left free.
fn add_default_plugin_shortcuts(file: &mut ShortcutFile) -> Result<usize, ShortcutError> {
    let mut configured = HashSet::with_capacity(file.shortcuts.len());
    for binding in &file.shortcuts {
        configured.insert(parse_shortcut(&binding.shortcut)?);
    }
    let mut changed = 0;
    for &(shortcut, id) in SHORTCUT_V12_PLUGIN_ADDITIONS {
        let trigger = parse_shortcut(shortcut)?;
        if configured.contains(&trigger) || file.shortcuts.len() == MAX_SHORTCUTS {
            continue;
        }
        configured.insert(trigger.clone());
        file.shortcuts.push(ShortcutBinding {
            shortcut: trigger.canonical,
            target: ShortcutTarget::PluginAction { id: id.into() },
        });
        changed += 1;
    }
    Ok(changed)
}

fn migrate_launcher_targets(file: &mut ShortcutFile) -> usize {
    migrate_action(
        file,
        ShortcutAction::OpenApplications,
        &ShortcutTarget::PluginAction {
            id: crate::plugin_actions::LEGACY_LAUNCHER_ACTION.into(),
        },
    )
}

/// Points every binding of an action at what took its place.
fn migrate_action(file: &mut ShortcutFile, from: ShortcutAction, to: &ShortcutTarget) -> usize {
    let mut changed = 0;
    for binding in &mut file.shortcuts {
        if binding.target == (ShortcutTarget::DenialAction { action: from }) {
            binding.target.clone_from(to);
            changed += 1;
        }
    }
    changed
}

fn migrate_default_shortcut(
    file: &mut ShortcutFile,
    from: &str,
    action: ShortcutAction,
    to: &str,
) -> Result<bool, ShortcutError> {
    let from = parse_shortcut(from)?;
    let to = parse_shortcut(to)?;
    if file
        .shortcuts
        .iter()
        .any(|binding| parse_shortcut(&binding.shortcut).is_ok_and(|trigger| trigger == to))
    {
        return Ok(false);
    }
    let Some(binding) = file.shortcuts.iter_mut().find(|binding| {
        binding.target == (ShortcutTarget::DenialAction { action })
            && parse_shortcut(&binding.shortcut).is_ok_and(|trigger| trigger == from)
    }) else {
        return Ok(false);
    };
    binding.shortcut = to.canonical;
    Ok(true)
}

fn migrate_default_shortcut_action(
    file: &mut ShortcutFile,
    shortcut: &str,
    from: ShortcutAction,
    to: ShortcutAction,
) -> Result<bool, ShortcutError> {
    let shortcut = parse_shortcut(shortcut)?;
    let Some(binding) = file.shortcuts.iter_mut().find(|binding| {
        binding.target == (ShortcutTarget::DenialAction { action: from })
            && parse_shortcut(&binding.shortcut).is_ok_and(|configured| configured == shortcut)
    }) else {
        return Ok(false);
    };
    binding.target = ShortcutTarget::DenialAction { action: to };
    Ok(true)
}

fn read_shortcut_bytes(path: &Path) -> Result<Vec<u8>, ShortcutError> {
    atomic_file::read_regular_file_bounded(path, MAX_SHORTCUT_FILE_BYTES)?.ok_or_else(|| {
        ShortcutError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("shortcut file {} does not exist", path.display()),
        ))
    })
}

fn write_default_file(path: &Path) -> Result<(), ShortcutError> {
    let bytes = render_shortcut_file(&default_shortcut_file())?;
    replace_shortcut_file(path, &bytes)
}

fn replace_shortcut_file(path: &Path, bytes: &[u8]) -> Result<(), ShortcutError> {
    atomic_file::atomic_replace_file(path, bytes, true).map_err(ShortcutError::from)
}

fn render_shortcut_file(file: &ShortcutFile) -> Result<Vec<u8>, ShortcutError> {
    let mut bytes = serde_json::to_vec_pretty(file)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_SHORTCUT_FILE_BYTES {
        return Err(ShortcutError::Document(format!(
            "shortcut file exceeds {MAX_SHORTCUT_FILE_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

fn move_invalid_file_aside(path: &Path) -> Result<PathBuf, ShortcutError> {
    let parent = path.parent().ok_or_else(|| {
        ShortcutError::Path(format!("shortcut path {} has no parent", path.display()))
    })?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for sequence in 0..1_000u16 {
        let suffix = if sequence == 0 {
            String::new()
        } else {
            format!("-{sequence}")
        };
        let candidate = parent.join(format!(
            "shortcuts.invalid-{timestamp}-{}{}.json",
            std::process::id(),
            suffix
        ));
        if fs::symlink_metadata(&candidate).is_ok() {
            continue;
        }
        fs::rename(path, &candidate)?;
        atomic_file::sync_parent(path);
        return Ok(candidate);
    }
    Err(ShortcutError::Path(
        "could not choose a unique invalid shortcut backup name".to_owned(),
    ))
}

fn shortcut_path() -> Result<PathBuf, ShortcutError> {
    let config_home = atomic_file::xdg_dir("XDG_CONFIG_HOME", ".config").ok_or_else(|| {
        ShortcutError::Path(
            "cannot resolve shortcut path: XDG_CONFIG_HOME and HOME are unavailable".to_owned(),
        )
    })?;
    Ok(config_home.join("denial/shortcuts.json"))
}

fn default_shortcut_file() -> ShortcutFile {
    let definitions = [
        ("Ctrl+Alt+Backspace", ShortcutAction::Shutdown),
        ("Super", ShortcutAction::OpenApplications),
        ("Super+A", ShortcutAction::ToggleOverview),
        ("ThreeFingerSwipeUp", ShortcutAction::ToggleOverview),
        ("Super+Shift+Up", ShortcutAction::ToggleVerticalMaximize),
        ("Super+Tab", ShortcutAction::WindowSwitcher),
        ("Super+V", ShortcutAction::OpenClipboard),
        ("Super+Shift+S", ShortcutAction::CaptureRegion),
        ("Super+M", ShortcutAction::MinimizeWindow),
        ("Super+Shift+M", ShortcutAction::MinimizeAllWindows),
        ("Super+W", ShortcutAction::ToggleMaximize),
        ("Super+F", ShortcutAction::ToggleFullscreen),
        ("Super+Escape", ShortcutAction::ReleasePointer),
        ("Super+K", ShortcutAction::CloseWindow),
        ("Super+L", ShortcutAction::LockScreen),
        ("VolumeUp", ShortcutAction::VolumeUp),
        ("VolumeDown", ShortcutAction::VolumeDown),
        ("VolumeMute", ShortcutAction::VolumeMute),
        ("BrightnessUp", ShortcutAction::BrightnessUp),
        ("BrightnessDown", ShortcutAction::BrightnessDown),
        ("Super+VolumeUp", ShortcutAction::BrightnessUp),
        ("Super+VolumeDown", ShortcutAction::BrightnessDown),
        ("Super+Space", ShortcutAction::NextKeyboardLayout),
        ("Super+Shift+Space", ShortcutAction::PreviousKeyboardLayout),
    ];
    ShortcutFile {
        version: SHORTCUT_SCHEMA_VERSION,
        revision: 1,
        shortcuts: definitions
            .into_iter()
            .chain(SHORTCUT_V2_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V4_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V5_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V6_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V9_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V10_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V13_ADDITIONS.iter().copied())
            .chain(SHORTCUT_V14_ADDITIONS.iter().copied())
            .map(|(shortcut, action)| ShortcutBinding {
                shortcut: shortcut.to_owned(),
                target: if action == ShortcutAction::OpenApplications {
                    ShortcutTarget::PluginAction {
                        id: crate::plugin_actions::LEGACY_LAUNCHER_ACTION.into(),
                    }
                } else {
                    ShortcutTarget::DenialAction { action }
                },
            })
            .chain(
                SHORTCUT_V12_PLUGIN_ADDITIONS
                    .iter()
                    .map(|&(shortcut, id)| ShortcutBinding {
                        shortcut: shortcut.to_owned(),
                        target: ShortcutTarget::PluginAction { id: id.into() },
                    }),
            )
            .collect(),
    }
}

fn normalize_and_compile_shortcuts(
    file: &mut ShortcutFile,
) -> Result<Vec<CompiledShortcut>, ShortcutError> {
    let compiled = compile_shortcuts(file)?;
    for (binding, compiled) in file.shortcuts.iter_mut().zip(&compiled) {
        binding.shortcut.clone_from(&compiled.trigger.canonical);
    }
    Ok(compiled)
}

fn compile_shortcuts(file: &ShortcutFile) -> Result<Vec<CompiledShortcut>, ShortcutError> {
    if file.version != SHORTCUT_SCHEMA_VERSION {
        return Err(ShortcutError::Document(format!(
            "shortcut version {} is not supported; expected {SHORTCUT_SCHEMA_VERSION}",
            file.version
        )));
    }
    if file.revision == 0 {
        return Err(ShortcutError::Document(
            "shortcut revision must be greater than zero".to_owned(),
        ));
    }
    if file.shortcuts.len() > MAX_SHORTCUTS {
        return Err(ShortcutError::Document(format!(
            "shortcut count exceeds {MAX_SHORTCUTS}"
        )));
    }
    let mut triggers = HashSet::with_capacity(file.shortcuts.len());
    let mut compiled = Vec::with_capacity(file.shortcuts.len());
    for binding in &file.shortcuts {
        let trigger = parse_shortcut(&binding.shortcut)?;
        if !triggers.insert(trigger.clone()) {
            return Err(ShortcutError::Document(format!(
                "duplicate shortcut {:?}",
                trigger.canonical
            )));
        }
        compiled.push(CompiledShortcut {
            trigger,
            target: {
                binding.target.validate()?;
                binding.target.clone()
            },
        });
    }
    Ok(compiled)
}

fn parse_shortcut(expression: &str) -> Result<ShortcutTrigger, ShortcutError> {
    if expression.is_empty() || expression.len() > MAX_SHORTCUT_EXPRESSION_BYTES {
        return Err(ShortcutError::Document(format!(
            "shortcut expression must contain between 1 and {MAX_SHORTCUT_EXPRESSION_BYTES} bytes"
        )));
    }
    let tokens = expression.split('+').map(str::trim).collect::<Vec<_>>();
    if tokens.is_empty() || tokens.iter().any(|token| token.is_empty()) {
        return Err(ShortcutError::Document(format!(
            "invalid shortcut expression {expression:?}"
        )));
    }
    if tokens.len() == 1
        && let Some(gesture) = parse_gesture(tokens[0])
    {
        return Ok(ShortcutTrigger {
            modifiers: 0,
            key: TriggerKey::Gesture(gesture),
            canonical: gesture.canonical_name().to_owned(),
        });
    }
    if tokens.len() == 1
        && let Some(modifier) = parse_modifier(tokens[0])
    {
        if modifier != Modifier::Super {
            return Err(ShortcutError::Document(format!(
                "modifier-only shortcut {expression:?} is not supported"
            )));
        }
        return Ok(ShortcutTrigger {
            modifiers: 0,
            key: TriggerKey::ModifierTap(modifier),
            canonical: modifier.canonical_name().to_owned(),
        });
    }

    let (key_name, modifier_names) = tokens
        .split_last()
        .ok_or_else(|| ShortcutError::Document("shortcut is empty".to_owned()))?;
    let mut modifiers = 0u8;
    for name in modifier_names {
        let modifier = parse_modifier(name).ok_or_else(|| {
            ShortcutError::Document(format!("unrecognized shortcut modifier {name:?}"))
        })?;
        let flag = modifier.flag();
        if modifiers & flag != 0 {
            return Err(ShortcutError::Document(format!(
                "duplicate shortcut modifier {}",
                modifier.canonical_name()
            )));
        }
        modifiers |= flag;
    }
    if parse_modifier(key_name).is_some() {
        return Err(ShortcutError::Document(format!(
            "shortcut {expression:?} needs a non-modifier key"
        )));
    }
    let (keycode, canonical_key) = parse_key(key_name).ok_or_else(|| {
        ShortcutError::Document(format!("unrecognized shortcut key {key_name:?}"))
    })?;
    if modifiers == 0 && needs_modifier(keycode) {
        return Err(ShortcutError::Document(format!(
            "shortcut {expression:?} needs a modifier such as Super"
        )));
    }
    Ok(ShortcutTrigger {
        modifiers,
        key: TriggerKey::Evdev(keycode),
        canonical: canonical_chord(modifiers, &canonical_key),
    })
}

/// A chord as shortcuts store it: the modifiers in a fixed order, then the
/// key.
fn canonical_chord(modifiers: u8, key: &str) -> String {
    let mut canonical = Vec::new();
    for modifier in [
        Modifier::Super,
        Modifier::Ctrl,
        Modifier::Alt,
        Modifier::Shift,
    ] {
        if modifiers & modifier.flag() != 0 {
            canonical.push(modifier.canonical_name());
        }
    }
    canonical.push(key);
    canonical.join("+")
}

fn parse_gesture(name: &str) -> Option<ShortcutGesture> {
    match name
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "")
        .as_str()
    {
        "threefingerswipeup" | "3fingerswipeup" => Some(ShortcutGesture::ThreeFingerSwipeUp),
        "threefingerswipedown" | "3fingerswipedown" => Some(ShortcutGesture::ThreeFingerSwipeDown),
        "threefingerswipeleft" | "3fingerswipeleft" => Some(ShortcutGesture::ThreeFingerSwipeLeft),
        "threefingerswiperight" | "3fingerswiperight" => {
            Some(ShortcutGesture::ThreeFingerSwipeRight)
        }
        "fourfingerswipeup" | "4fingerswipeup" => Some(ShortcutGesture::FourFingerSwipeUp),
        "fourfingerswipedown" | "4fingerswipedown" => Some(ShortcutGesture::FourFingerSwipeDown),
        "fourfingerswipeleft" | "4fingerswipeleft" => Some(ShortcutGesture::FourFingerSwipeLeft),
        "fourfingerswiperight" | "4fingerswiperight" => Some(ShortcutGesture::FourFingerSwipeRight),
        _ => None,
    }
}

fn parse_modifier(name: &str) -> Option<Modifier> {
    match name.to_ascii_lowercase().as_str() {
        "super" | "meta" | "win" => Some(Modifier::Super),
        "ctrl" | "control" => Some(Modifier::Ctrl),
        "alt" => Some(Modifier::Alt),
        "shift" => Some(Modifier::Shift),
        _ => None,
    }
}

struct NamedKeyDefinition {
    keycode: u32,
    canonical: &'static str,
    aliases: &'static [&'static str],
    category: ShortcutInputCategory,
}

const NAMED_KEYS: &[NamedKeyDefinition] = &[
    NamedKeyDefinition {
        keycode: KEY_ESCAPE,
        canonical: "Escape",
        aliases: &["Esc"],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: KEY_BACKSPACE,
        canonical: "Backspace",
        aliases: &[],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: KEY_TAB,
        canonical: "Tab",
        aliases: &[],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: 28,
        canonical: "Enter",
        aliases: &["Return"],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: KEY_SPACE,
        canonical: "Space",
        aliases: &[],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: 12,
        canonical: "Minus",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 13,
        canonical: "Equal",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 26,
        canonical: "BracketLeft",
        aliases: &["LeftBracket"],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 27,
        canonical: "BracketRight",
        aliases: &["RightBracket"],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 39,
        canonical: "Semicolon",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 40,
        canonical: "Apostrophe",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 41,
        canonical: "Grave",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 43,
        canonical: "Backslash",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 51,
        canonical: "Comma",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 52,
        canonical: "Period",
        aliases: &["Dot"],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 53,
        canonical: "Slash",
        aliases: &[],
        category: ShortcutInputCategory::Punctuation,
    },
    NamedKeyDefinition {
        keycode: 58,
        canonical: "CapsLock",
        aliases: &[],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 69,
        canonical: "NumLock",
        aliases: &[],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 70,
        canonical: "ScrollLock",
        aliases: &[],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 102,
        canonical: "Home",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: KEY_UP,
        canonical: "Up",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 104,
        canonical: "PageUp",
        aliases: &["PgUp"],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 105,
        canonical: "Left",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 106,
        canonical: "Right",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 107,
        canonical: "End",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 108,
        canonical: "Down",
        aliases: &[],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 109,
        canonical: "PageDown",
        aliases: &["PgDown"],
        category: ShortcutInputCategory::Navigation,
    },
    NamedKeyDefinition {
        keycode: 110,
        canonical: "Insert",
        aliases: &[],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: 111,
        canonical: "Delete",
        aliases: &[],
        category: ShortcutInputCategory::Editing,
    },
    NamedKeyDefinition {
        keycode: KEY_MUTE,
        canonical: "VolumeMute",
        aliases: &["AudioMute", "XF86AudioMute"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: KEY_VOLUME_DOWN,
        canonical: "VolumeDown",
        aliases: &["AudioDown", "XF86AudioLowerVolume"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: KEY_VOLUME_UP,
        canonical: "VolumeUp",
        aliases: &["AudioUp", "XF86AudioRaiseVolume"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: KEY_MIC_MUTE,
        canonical: "MicrophoneMute",
        aliases: &["MicMute", "XF86AudioMicMute"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: KEY_BRIGHTNESS_DOWN,
        canonical: "BrightnessDown",
        aliases: &["XF86MonBrightnessDown"],
        category: ShortcutInputCategory::Hardware,
    },
    NamedKeyDefinition {
        keycode: KEY_BRIGHTNESS_UP,
        canonical: "BrightnessUp",
        aliases: &["XF86MonBrightnessUp"],
        category: ShortcutInputCategory::Hardware,
    },
    NamedKeyDefinition {
        keycode: 99,
        canonical: "PrintScreen",
        aliases: &["Print", "SysRq"],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 119,
        canonical: "Pause",
        aliases: &[],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 139,
        canonical: "Menu",
        aliases: &[],
        category: ShortcutInputCategory::Special,
    },
    NamedKeyDefinition {
        keycode: 165,
        canonical: "PreviousTrack",
        aliases: &["XF86AudioPrev"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: 163,
        canonical: "NextTrack",
        aliases: &["XF86AudioNext"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: 164,
        canonical: "PlayPause",
        aliases: &["XF86AudioPlay"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: 166,
        canonical: "StopMedia",
        aliases: &["XF86AudioStop"],
        category: ShortcutInputCategory::Media,
    },
    NamedKeyDefinition {
        keycode: 229,
        canonical: "KeyboardBrightnessDown",
        aliases: &["XF86KbdBrightnessDown"],
        category: ShortcutInputCategory::Hardware,
    },
    NamedKeyDefinition {
        keycode: 230,
        canonical: "KeyboardBrightnessUp",
        aliases: &["XF86KbdBrightnessUp"],
        category: ShortcutInputCategory::Hardware,
    },
    NamedKeyDefinition {
        keycode: WHEEL_UP,
        canonical: "WheelUp",
        aliases: &["WheelScrollUp"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: WHEEL_DOWN,
        canonical: "WheelDown",
        aliases: &["WheelScrollDown"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: WHEEL_LEFT,
        canonical: "WheelLeft",
        aliases: &["WheelScrollLeft"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: WHEEL_RIGHT,
        canonical: "WheelRight",
        aliases: &["WheelScrollRight"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: BTN_MIDDLE,
        canonical: "MouseMiddle",
        aliases: &["MouseButton3"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: BTN_SIDE,
        canonical: "MouseBack",
        aliases: &["MouseButton4"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: BTN_EXTRA,
        canonical: "MouseForward",
        aliases: &["MouseButton5"],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: 0x115,
        canonical: "MouseButton6",
        aliases: &[],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: 0x116,
        canonical: "MouseButton7",
        aliases: &[],
        category: ShortcutInputCategory::Pointer,
    },
    NamedKeyDefinition {
        keycode: BTN_TASK,
        canonical: "MouseButton8",
        aliases: &[],
        category: ShortcutInputCategory::Pointer,
    },
];

/// Without a modifier the wheel scrolls and the middle button pastes, in
/// every app: a shortcut on either alone would take that away. The left and
/// right buttons have no name at all, so no shortcut can take a click.
const fn needs_modifier(evdev_keycode: u32) -> bool {
    matches!(
        evdev_keycode,
        BTN_MIDDLE | WHEEL_UP | WHEEL_DOWN | WHEEL_LEFT | WHEEL_RIGHT
    )
}

/// Whether shortcuts can name this mouse button.
pub(super) const fn is_shortcut_button(button: u32) -> bool {
    matches!(button, BTN_MIDDLE..=BTN_TASK)
}

/// The code of a wheel that turned by these steps, up and left negative, and
/// by how much. One event turns one wheel.
pub(super) fn wheel_turn(horizontal: f64, vertical: f64) -> Option<(u32, f64)> {
    if vertical != 0.0 {
        let code = if vertical < 0.0 { WHEEL_UP } else { WHEEL_DOWN };
        Some((code, vertical.abs()))
    } else if horizontal != 0.0 {
        let code = if horizontal < 0.0 {
            WHEEL_LEFT
        } else {
            WHEEL_RIGHT
        };
        Some((code, horizontal.abs()))
    } else {
        None
    }
}

pub(super) fn supported_inputs() -> Vec<ShortcutInputDefinition> {
    let mut inputs = vec![
        input_definition("Super", ShortcutInputCategory::Modifier, &["Meta", "Win"]),
        input_definition("Ctrl", ShortcutInputCategory::Modifier, &["Control"]),
        input_definition("Alt", ShortcutInputCategory::Modifier, &[]),
        input_definition("Shift", ShortcutInputCategory::Modifier, &[]),
    ];
    inputs.extend(NAMED_KEYS.iter().map(|key| {
        ShortcutInputDefinition {
            canonical: key.canonical.to_owned(),
            kind: if key.category == ShortcutInputCategory::Pointer {
                ShortcutInputKind::Pointer
            } else {
                ShortcutInputKind::Key
            },
            category: key.category,
            aliases: key
                .aliases
                .iter()
                .map(|alias| (*alias).to_owned())
                .collect(),
        }
    }));
    inputs.extend((1..=24).map(|number| ShortcutInputDefinition {
        canonical: format!("F{number}"),
        kind: ShortcutInputKind::Key,
        category: ShortcutInputCategory::Function,
        aliases: Vec::new(),
    }));
    inputs.extend(
        [
            (ShortcutGesture::ThreeFingerSwipeUp, "3FingerSwipeUp"),
            (ShortcutGesture::ThreeFingerSwipeDown, "3FingerSwipeDown"),
            (ShortcutGesture::ThreeFingerSwipeLeft, "3FingerSwipeLeft"),
            (ShortcutGesture::ThreeFingerSwipeRight, "3FingerSwipeRight"),
            (ShortcutGesture::FourFingerSwipeUp, "4FingerSwipeUp"),
            (ShortcutGesture::FourFingerSwipeDown, "4FingerSwipeDown"),
            (ShortcutGesture::FourFingerSwipeLeft, "4FingerSwipeLeft"),
            (ShortcutGesture::FourFingerSwipeRight, "4FingerSwipeRight"),
        ]
        .into_iter()
        .map(|(gesture, alias)| ShortcutInputDefinition {
            canonical: gesture.canonical_name().to_owned(),
            kind: ShortcutInputKind::Gesture,
            category: ShortcutInputCategory::Gesture,
            aliases: vec![alias.to_owned()],
        }),
    );
    inputs
}

fn input_definition(
    canonical: &str,
    category: ShortcutInputCategory,
    aliases: &[&str],
) -> ShortcutInputDefinition {
    ShortcutInputDefinition {
        canonical: canonical.to_owned(),
        kind: ShortcutInputKind::Key,
        category,
        aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
    }
}

/// The evdev keycodes of A to Z. Shortcuts name a key by where it is on a US
/// layout, whatever the layout in use.
const LETTER_KEYCODES: [u32; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45,
    21, 44,
];

fn parse_key(name: &str) -> Option<(u32, String)> {
    let lower = name.to_ascii_lowercase();
    if lower.len() == 1 {
        let byte = lower.as_bytes()[0];
        if byte.is_ascii_lowercase() {
            return Some((
                LETTER_KEYCODES[usize::from(byte - b'a')],
                char::from(byte).to_ascii_uppercase().to_string(),
            ));
        }
        if byte.is_ascii_digit() {
            let keycode = if byte == b'0' {
                11
            } else {
                u32::from(byte - b'0') + 1
            };
            return Some((keycode, char::from(byte).to_string()));
        }
    }
    if let Some(function) = lower
        .strip_prefix('f')
        .and_then(|value| value.parse::<u32>().ok())
    {
        let keycode = match function {
            1..=10 => 58 + function,
            11 => 87,
            12 => 88,
            13..=24 => 170 + function,
            _ => return None,
        };
        return Some((keycode, format!("F{function}")));
    }
    NAMED_KEYS.iter().find_map(|key| {
        (key.canonical.eq_ignore_ascii_case(&lower)
            || key
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&lower)))
        .then(|| (key.keycode, key.canonical.to_owned()))
    })
}

/// The name `parse_key` reads as the key at `evdev_keycode`, if shortcuts
/// can use it.
fn key_name(evdev_keycode: u32) -> Option<String> {
    if let Some(letter) = LETTER_KEYCODES
        .iter()
        .position(|keycode| *keycode == evdev_keycode)
        .and_then(|index| u8::try_from(index).ok())
    {
        return Some(char::from(b'A' + letter).to_string());
    }
    let function = match evdev_keycode {
        2..=10 => return Some((evdev_keycode - 1).to_string()),
        11 => return Some("0".to_owned()),
        59..=68 => Some(evdev_keycode - 58),
        87 => Some(11),
        88 => Some(12),
        183..=194 => Some(evdev_keycode - 170),
        _ => None,
    };
    if let Some(function) = function {
        return Some(format!("F{function}"));
    }
    NAMED_KEYS
        .iter()
        .find(|key| key.keycode == evdev_keycode)
        .map(|key| key.canonical.to_owned())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ShortcutDisposition {
    Forward,
    Consume,
    RequestVtSwitch(i32),
    RequestShutdown,
    RequestApplications,
    PluginAction(String),
    RequestDashboard,
    /// Opens the overview, or goes to the window selected in an open one.
    RequestOverview,
    RequestOpenOverview,
    RequestCloseOverview,
    RequestToggleVerticalMaximize,
    RequestResize(KeyboardResize),
    RequestWindowSwitcherNext,
    RequestWindowSwitcherPrevious,
    RequestWindowSwitcherEnd {
        forward: bool,
    },
    RequestClipboard,
    RequestScreenshotRegion,
    RequestClose,
    RequestMinimize,
    RequestMinimizeAll,
    RequestToggleMaximize,
    RequestToggleFullscreen,
    RequestToggleWindowAlwaysOnTop,
    RequestReleasePointer,
    RequestLock,
    RequestVolumeUp,
    RequestVolumeDown,
    RequestMute,
    RequestBrightnessUp,
    RequestBrightnessDown,
    RequestNextKeyboardLayout,
    RequestPreviousKeyboardLayout,
    RequestOpenSettings,
    RequestFocus(LayoutDirection),
    RequestFocusMonitor {
        forward: bool,
    },
    /// One step of the wheel over the scrolling layout.
    RequestScrollLayout {
        up: bool,
    },
    RequestSwap(LayoutDirection),
    RequestPreviousWorkspace,
    RequestNextWorkspace,
    RequestMoveToPreviousWorkspace,
    RequestMoveToNextWorkspace,
    RequestSwitchWorkspace(u8),
    RequestMoveToWorkspace(u8),
    Spawn {
        command: Vec<String>,
        desktop_file_id: Option<String>,
    },
    SpawnSh(String),
}

impl ShortcutDisposition {
    pub(super) fn repeats_with_timer(&self) -> bool {
        self.repeats_system_control()
            || matches!(
                self,
                Self::RequestResize(
                    KeyboardResize::GrowWidth
                        | KeyboardResize::ShrinkWidth
                        | KeyboardResize::GrowHeight
                        | KeyboardResize::ShrinkHeight
                )
            )
    }

    /// Shortcuts that stay Denial's while an app holds all the others: the
    /// ways out of that app (releasing the pointer, moving to another
    /// monitor), the emergency exit and the hardware controls.
    /// VT switching is handled before any of them.
    pub(super) fn survives_shortcuts_inhibit(&self) -> bool {
        matches!(
            self,
            Self::RequestVtSwitch(_)
                | Self::RequestShutdown
                | Self::RequestReleasePointer
                | Self::RequestFocusMonitor { .. }
                | Self::RequestMute
        ) || self.repeats_system_control()
    }

    pub(super) fn repeats_system_control(&self) -> bool {
        matches!(
            self,
            Self::RequestVolumeUp
                | Self::RequestVolumeDown
                | Self::RequestBrightnessUp
                | Self::RequestBrightnessDown
        )
    }
}

#[derive(Clone, Copy, Debug)]
enum WindowSwitcherRelease {
    Modifier(Modifier),
    Key(u32),
    Gesture {
        owner: ShortcutGesture,
        repeat_after: Instant,
    },
}

#[derive(Clone, Debug)]
pub(super) struct ShortcutEngine {
    bindings: Vec<CompiledShortcut>,
    available_plugin_actions: HashSet<String>,
    ctrl_keys: u8,
    alt_keys: u8,
    shift_keys: u8,
    logo_keys: u8,
    logo_chorded: bool,
    window_switcher_release: Option<WindowSwitcherRelease>,
    captured_keys: HashMap<u32, ShortcutTarget>,
    captured_vt_keys: HashSet<u32>,
    /// The part of a step a fine-grained wheel turned for a chord, by its
    /// code and modifiers.
    wheel_rest: Option<(u32, u8, f64)>,
}

impl Default for ShortcutEngine {
    fn default() -> Self {
        Self::from_file(&default_shortcut_file()).expect("default shortcuts must be valid")
    }
}

impl ShortcutEngine {
    fn from_file(file: &ShortcutFile) -> Result<Self, ShortcutError> {
        Ok(Self {
            bindings: compile_shortcuts(file)?,
            available_plugin_actions: HashSet::new(),
            ctrl_keys: 0,
            alt_keys: 0,
            shift_keys: 0,
            logo_keys: 0,
            logo_chorded: false,
            window_switcher_release: None,
            captured_keys: HashMap::new(),
            captured_vt_keys: HashSet::new(),
            wheel_rest: None,
        })
    }

    pub(super) fn set_plugin_actions(&mut self, catalog: &crate::plugin_actions::ActionCatalog) {
        self.available_plugin_actions = catalog.actions.iter().map(|a| a.id.clone()).collect();
    }

    fn target_available(&self, target: &ShortcutTarget) -> bool {
        match target {
            ShortcutTarget::PluginAction { id } => self.available_plugin_actions.contains(id),
            ShortcutTarget::DenialAction {
                action: ShortcutAction::OpenApplications,
            } => self
                .available_plugin_actions
                .contains(crate::plugin_actions::LEGACY_LAUNCHER_ACTION),
            _ => true,
        }
    }

    pub(super) fn super_held(&self) -> bool {
        self.logo_keys != 0
    }

    fn active_modifiers(&self) -> u8 {
        let mut modifiers = 0;
        if self.logo_keys != 0 {
            modifiers |= Modifier::Super.flag();
        }
        if self.ctrl_keys != 0 {
            modifiers |= Modifier::Ctrl.flag();
        }
        if self.alt_keys != 0 {
            modifiers |= Modifier::Alt.flag();
        }
        if self.shift_keys != 0 {
            modifiers |= Modifier::Shift.flag();
        }
        modifiers
    }

    pub(super) fn gesture_invokes(&self, gesture: ShortcutGesture, action: ShortcutAction) -> bool {
        self.bindings.iter().any(|binding| {
            binding.trigger.modifiers == 0
                && binding.trigger.key == TriggerKey::Gesture(gesture)
                && binding.target == (ShortcutTarget::DenialAction { action })
        })
    }

    pub(super) fn observe_gesture(&mut self, gesture: ShortcutGesture) -> ShortcutDisposition {
        self.observe_gesture_at(gesture, Instant::now())
    }

    fn observe_gesture_at(
        &mut self,
        gesture: ShortcutGesture,
        now: Instant,
    ) -> ShortcutDisposition {
        let target = self
            .bindings
            .iter()
            .find(|binding| {
                binding.trigger.modifiers == 0
                    && binding.trigger.key == TriggerKey::Gesture(gesture)
                    && self.target_available(&binding.target)
            })
            .map(|binding| binding.target.clone());
        if matches!(
            target,
            Some(ShortcutTarget::DenialAction {
                action: ShortcutAction::WindowSwitcher,
            })
        ) {
            if self.window_switcher_release.is_none() {
                self.window_switcher_release = Some(WindowSwitcherRelease::Gesture {
                    owner: gesture,
                    repeat_after: now + WINDOW_SWITCHER_GESTURE_HOLD_DELAY,
                });
            }
            return window_switcher_gesture_step(gesture);
        }
        target
            .map(ShortcutDisposition::from)
            .unwrap_or(ShortcutDisposition::Forward)
    }

    pub(super) fn observe_gesture_repeat(&self, gesture: ShortcutGesture) -> ShortcutDisposition {
        self.observe_gesture_repeat_at(gesture, Instant::now())
    }

    fn observe_gesture_repeat_at(
        &self,
        gesture: ShortcutGesture,
        now: Instant,
    ) -> ShortcutDisposition {
        if matches!(
            self.window_switcher_release,
            Some(WindowSwitcherRelease::Gesture { repeat_after, .. })
                if now >= repeat_after
        ) {
            window_switcher_gesture_step(gesture)
        } else {
            ShortcutDisposition::Consume
        }
    }

    pub(super) fn end_gesture(&mut self, gesture: ShortcutGesture) -> ShortcutDisposition {
        if matches!(
            self.window_switcher_release,
            Some(WindowSwitcherRelease::Gesture { owner, .. }) if owner == gesture
        ) {
            self.window_switcher_release = None;
            ShortcutDisposition::RequestWindowSwitcherEnd { forward: false }
        } else {
            ShortcutDisposition::Forward
        }
    }

    pub(super) fn cancel_gestures(&mut self) {
        if matches!(
            self.window_switcher_release,
            Some(WindowSwitcherRelease::Gesture { .. })
        ) {
            self.window_switcher_release = None;
        }
    }

    fn target_for_key(&self, evdev_keycode: u32) -> Option<(ShortcutTarget, u8)> {
        let modifiers = self.active_modifiers();
        self.bindings.iter().find_map(|binding| {
            (binding.trigger.modifiers == modifiers
                && binding.trigger.key == TriggerKey::Evdev(evdev_keycode)
                && self.target_available(&binding.target))
            .then(|| (binding.target.clone(), binding.trigger.modifiers))
        })
    }

    /// What pressing the key would do now, without pressing it.
    pub(super) fn peek(&self, evdev_keycode: u32) -> Option<ShortcutDisposition> {
        self.target_for_key(evdev_keycode)
            .map(|(target, _)| target.into())
    }

    /// Adds `steps` to what the wheel turned for this chord and returns the
    /// whole steps it completes. Another chord or direction starts over.
    pub(super) fn turn_wheel(&mut self, wheel: u32, steps: f64) -> u32 {
        let modifiers = self.active_modifiers();
        let rest = match self.wheel_rest {
            Some((last, held, rest)) if last == wheel && held == modifiers => rest,
            _ => 0.0,
        };
        let turned = rest + steps;
        self.wheel_rest = Some((wheel, modifiers, turned.fract()));
        turned as u32
    }

    fn modifier_tap_target(&self, modifier: Modifier) -> Option<ShortcutTarget> {
        self.bindings.iter().find_map(|binding| {
            (binding.trigger.key == TriggerKey::ModifierTap(modifier)
                && self.target_available(&binding.target))
            .then(|| binding.target.clone())
        })
    }

    /// Observe a Linux evdev keycode before it enters Smithay's seat state.
    pub(super) fn observe(&mut self, evdev_keycode: u32, pressed: bool) -> ShortcutDisposition {
        let logo_modifier = match evdev_keycode {
            KEY_LEFT_META => Some(LEFT_MODIFIER),
            KEY_RIGHT_META => Some(RIGHT_MODIFIER),
            _ => None,
        };
        if let Some(bit) = logo_modifier {
            if pressed {
                if self.logo_keys == 0 {
                    self.logo_chorded = false;
                }
                self.logo_keys |= bit;
                return ShortcutDisposition::Consume;
            }

            self.logo_keys &= !bit;
            if matches!(
                self.window_switcher_release,
                Some(WindowSwitcherRelease::Modifier(Modifier::Super))
            ) {
                self.window_switcher_release = None;
                if self.logo_keys == 0 {
                    self.logo_chorded = false;
                }
                return ShortcutDisposition::RequestWindowSwitcherEnd { forward: false };
            }
            if self.logo_keys == 0 {
                let chorded = std::mem::take(&mut self.logo_chorded);
                if !chorded && let Some(target) = self.modifier_tap_target(Modifier::Super) {
                    return target.into();
                }
            }
            return ShortcutDisposition::Consume;
        }

        // KEY_UNKNOWN is a HID usage the kernel has no code for, so no one can
        // press it on purpose. Some keyboards' second interface sends it all
        // the time (#476): it must not take a SUPER tap away.
        if pressed && self.logo_keys != 0 && evdev_keycode != KEY_UNKNOWN {
            self.logo_chorded = true;
        }

        let modifier = match evdev_keycode {
            KEY_LEFT_CTRL => Some((Modifier::Ctrl, LEFT_MODIFIER)),
            KEY_RIGHT_CTRL => Some((Modifier::Ctrl, RIGHT_MODIFIER)),
            KEY_LEFT_ALT => Some((Modifier::Alt, LEFT_MODIFIER)),
            KEY_RIGHT_ALT => Some((Modifier::Alt, RIGHT_MODIFIER)),
            KEY_LEFT_SHIFT => Some((Modifier::Shift, LEFT_MODIFIER)),
            KEY_RIGHT_SHIFT => Some((Modifier::Shift, RIGHT_MODIFIER)),
            _ => None,
        };
        if let Some((modifier, bit)) = modifier {
            let keys = match modifier {
                Modifier::Ctrl => &mut self.ctrl_keys,
                Modifier::Alt => &mut self.alt_keys,
                Modifier::Shift => &mut self.shift_keys,
                Modifier::Super => unreachable!("SUPER modifiers are handled above"),
            };
            if pressed {
                *keys |= bit;
            } else {
                *keys &= !bit;
            }
            if !pressed
                && matches!(
                    self.window_switcher_release,
                    Some(WindowSwitcherRelease::Modifier(owner)) if owner == modifier
                )
            {
                self.window_switcher_release = None;
                return ShortcutDisposition::RequestWindowSwitcherEnd { forward: true };
            }
            return ShortcutDisposition::Forward;
        }
        if !pressed {
            if self.captured_vt_keys.remove(&evdev_keycode) {
                return ShortcutDisposition::Consume;
            }
            let captured = self.captured_keys.remove(&evdev_keycode).is_some();
            if matches!(
                self.window_switcher_release,
                Some(WindowSwitcherRelease::Key(owner)) if owner == evdev_keycode
            ) {
                self.window_switcher_release = None;
                return ShortcutDisposition::RequestWindowSwitcherEnd { forward: false };
            }
            return if captured {
                ShortcutDisposition::Consume
            } else {
                ShortcutDisposition::Forward
            };
        }

        if self.captured_vt_keys.contains(&evdev_keycode) {
            return ShortcutDisposition::Consume;
        }
        if self.active_modifiers() == Modifier::Ctrl.flag() | Modifier::Alt.flag()
            && let Some(vt) = vt_for_evdev_keycode(evdev_keycode)
        {
            self.captured_vt_keys.insert(evdev_keycode);
            return ShortcutDisposition::RequestVtSwitch(vt);
        }

        if let Some(target) = self.captured_keys.get(&evdev_keycode) {
            return if target.repeats() {
                target.clone().into()
            } else {
                ShortcutDisposition::Consume
            };
        }
        let Some((target, modifiers)) = self.target_for_key(evdev_keycode) else {
            return ShortcutDisposition::Forward;
        };

        self.captured_keys.insert(evdev_keycode, target.clone());
        if target
            == (ShortcutTarget::DenialAction {
                action: ShortcutAction::WindowSwitcher,
            })
            && self.window_switcher_release.is_none()
        {
            self.window_switcher_release = Some(
                [
                    Modifier::Super,
                    Modifier::Ctrl,
                    Modifier::Alt,
                    Modifier::Shift,
                ]
                .into_iter()
                .find(|modifier| modifiers & modifier.flag() != 0)
                .map_or(
                    WindowSwitcherRelease::Key(evdev_keycode),
                    WindowSwitcherRelease::Modifier,
                ),
            );
        }
        target.into()
    }

    /// A pointer chord such as SUPER+LMB/RMB must suppress the standalone
    /// SUPER-release launcher action.
    pub(super) fn note_pointer_button(&mut self, pressed: bool) {
        if pressed && self.logo_keys != 0 {
            self.logo_chorded = true;
        }
    }

    /// A compositor-consumed pointer-axis action while SUPER is held is also
    /// a chord, so releasing SUPER must not invoke its modifier-tap action.
    pub(super) fn note_pointer_axis(&mut self) {
        if self.logo_keys != 0 {
            self.logo_chorded = true;
        }
    }

    /// A cancelled input source releases modifiers without performing a tap action.
    pub(super) fn cancel_modifier_tap(&mut self) {
        if self.logo_keys != 0 {
            self.logo_chorded = true;
        }
    }

    /// Whether either physical SUPER key is currently compositor-owned.
    pub(super) fn super_pressed(&self) -> bool {
        self.logo_keys != 0
    }

    pub(super) fn reset(&mut self) {
        self.ctrl_keys = 0;
        self.alt_keys = 0;
        self.shift_keys = 0;
        self.logo_keys = 0;
        self.logo_chorded = false;
        self.window_switcher_release = None;
        self.captured_keys.clear();
        self.captured_vt_keys.clear();
        self.wheel_rest = None;
    }

    /// Releases a just-matched key when a context-sensitive action declines
    /// it, allowing both its press and later release to reach the client.
    pub(super) fn pass_through_key(&mut self, evdev_keycode: u32) {
        self.captured_keys.remove(&evdev_keycode);
    }
}

fn vt_for_evdev_keycode(evdev_keycode: u32) -> Option<i32> {
    match evdev_keycode {
        KEY_F1..=KEY_F10 => i32::try_from(evdev_keycode - KEY_F1 + 1).ok(),
        KEY_F11 => Some(11),
        KEY_F12 => Some(12),
        _ => None,
    }
}

fn window_switcher_gesture_step(gesture: ShortcutGesture) -> ShortcutDisposition {
    match gesture {
        ShortcutGesture::ThreeFingerSwipeRight
        | ShortcutGesture::ThreeFingerSwipeDown
        | ShortcutGesture::FourFingerSwipeRight
        | ShortcutGesture::FourFingerSwipeDown => {
            ShortcutDisposition::RequestWindowSwitcherPrevious
        }
        ShortcutGesture::ThreeFingerSwipeUp
        | ShortcutGesture::ThreeFingerSwipeLeft
        | ShortcutGesture::FourFingerSwipeUp
        | ShortcutGesture::FourFingerSwipeLeft => ShortcutDisposition::RequestWindowSwitcherNext,
    }
}

impl From<ShortcutAction> for ShortcutDisposition {
    fn from(action: ShortcutAction) -> Self {
        match action {
            ShortcutAction::Shutdown => Self::RequestShutdown,
            ShortcutAction::OpenApplications => Self::RequestApplications,
            ShortcutAction::OpenDashboard => Self::RequestDashboard,
            ShortcutAction::ToggleOverview => Self::RequestOverview,
            ShortcutAction::OpenOverview => Self::RequestOpenOverview,
            ShortcutAction::CloseOverview => Self::RequestCloseOverview,
            ShortcutAction::ToggleVerticalMaximize => Self::RequestToggleVerticalMaximize,
            ShortcutAction::ResizeGrowWidth => Self::RequestResize(KeyboardResize::GrowWidth),
            ShortcutAction::ResizeShrinkWidth => Self::RequestResize(KeyboardResize::ShrinkWidth),
            ShortcutAction::ResizeGrowHeight => Self::RequestResize(KeyboardResize::GrowHeight),
            ShortcutAction::ResizeShrinkHeight => Self::RequestResize(KeyboardResize::ShrinkHeight),
            ShortcutAction::ResetWindowHeight => Self::RequestResize(KeyboardResize::ResetHeight),
            ShortcutAction::ResetWindowWidth => Self::RequestResize(KeyboardResize::ResetWidth),
            ShortcutAction::CyclePresetWindowWidth => {
                Self::RequestResize(KeyboardResize::CyclePresetWidth)
            }
            ShortcutAction::WindowSwitcher => Self::RequestWindowSwitcherNext,
            ShortcutAction::OpenClipboard => Self::RequestClipboard,
            ShortcutAction::CaptureRegion => Self::RequestScreenshotRegion,
            ShortcutAction::CloseWindow => Self::RequestClose,
            ShortcutAction::MinimizeWindow => Self::RequestMinimize,
            ShortcutAction::MinimizeAllWindows => Self::RequestMinimizeAll,
            ShortcutAction::ToggleMaximize => Self::RequestToggleMaximize,
            ShortcutAction::ToggleFullscreen => Self::RequestToggleFullscreen,
            ShortcutAction::ToggleWindowAlwaysOnTop => Self::RequestToggleWindowAlwaysOnTop,
            ShortcutAction::ReleasePointer => Self::RequestReleasePointer,
            ShortcutAction::LockScreen => Self::RequestLock,
            ShortcutAction::VolumeUp => Self::RequestVolumeUp,
            ShortcutAction::VolumeDown => Self::RequestVolumeDown,
            ShortcutAction::VolumeMute => Self::RequestMute,
            ShortcutAction::BrightnessUp => Self::RequestBrightnessUp,
            ShortcutAction::BrightnessDown => Self::RequestBrightnessDown,
            ShortcutAction::NextKeyboardLayout => Self::RequestNextKeyboardLayout,
            ShortcutAction::PreviousKeyboardLayout => Self::RequestPreviousKeyboardLayout,
            ShortcutAction::OpenSettings => Self::RequestOpenSettings,
            ShortcutAction::FocusLeft => Self::RequestFocus(LayoutDirection::Left),
            ShortcutAction::FocusRight => Self::RequestFocus(LayoutDirection::Right),
            ShortcutAction::FocusUp => Self::RequestFocus(LayoutDirection::Up),
            ShortcutAction::FocusDown => Self::RequestFocus(LayoutDirection::Down),
            ShortcutAction::FocusNextMonitor => Self::RequestFocusMonitor { forward: true },
            ShortcutAction::FocusPreviousMonitor => Self::RequestFocusMonitor { forward: false },
            ShortcutAction::ScrollLayoutUp => Self::RequestScrollLayout { up: true },
            ShortcutAction::ScrollLayoutDown => Self::RequestScrollLayout { up: false },
            ShortcutAction::SwapLeft => Self::RequestSwap(LayoutDirection::Left),
            ShortcutAction::SwapRight => Self::RequestSwap(LayoutDirection::Right),
            ShortcutAction::SwapUp => Self::RequestSwap(LayoutDirection::Up),
            ShortcutAction::SwapDown => Self::RequestSwap(LayoutDirection::Down),
            ShortcutAction::PreviousWorkspace => Self::RequestPreviousWorkspace,
            ShortcutAction::NextWorkspace => Self::RequestNextWorkspace,
            ShortcutAction::MoveToPreviousWorkspace => Self::RequestMoveToPreviousWorkspace,
            ShortcutAction::MoveToNextWorkspace => Self::RequestMoveToNextWorkspace,
            ShortcutAction::SwitchWorkspace1 => Self::RequestSwitchWorkspace(1),
            ShortcutAction::SwitchWorkspace2 => Self::RequestSwitchWorkspace(2),
            ShortcutAction::SwitchWorkspace3 => Self::RequestSwitchWorkspace(3),
            ShortcutAction::SwitchWorkspace4 => Self::RequestSwitchWorkspace(4),
            ShortcutAction::SwitchWorkspace5 => Self::RequestSwitchWorkspace(5),
            ShortcutAction::SwitchWorkspace6 => Self::RequestSwitchWorkspace(6),
            ShortcutAction::SwitchWorkspace7 => Self::RequestSwitchWorkspace(7),
            ShortcutAction::SwitchWorkspace8 => Self::RequestSwitchWorkspace(8),
            ShortcutAction::SwitchWorkspace9 => Self::RequestSwitchWorkspace(9),
            ShortcutAction::MoveToWorkspace1 => Self::RequestMoveToWorkspace(1),
            ShortcutAction::MoveToWorkspace2 => Self::RequestMoveToWorkspace(2),
            ShortcutAction::MoveToWorkspace3 => Self::RequestMoveToWorkspace(3),
            ShortcutAction::MoveToWorkspace4 => Self::RequestMoveToWorkspace(4),
            ShortcutAction::MoveToWorkspace5 => Self::RequestMoveToWorkspace(5),
            ShortcutAction::MoveToWorkspace6 => Self::RequestMoveToWorkspace(6),
            ShortcutAction::MoveToWorkspace7 => Self::RequestMoveToWorkspace(7),
            ShortcutAction::MoveToWorkspace8 => Self::RequestMoveToWorkspace(8),
            ShortcutAction::MoveToWorkspace9 => Self::RequestMoveToWorkspace(9),
        }
    }
}

impl From<ShortcutTarget> for ShortcutDisposition {
    fn from(target: ShortcutTarget) -> Self {
        match target {
            ShortcutTarget::PluginAction { id } => Self::PluginAction(id),
            ShortcutTarget::DenialAction { action } => action.into(),
            ShortcutTarget::Spawn {
                command,
                desktop_file_id,
            } => Self::Spawn {
                command,
                desktop_file_id,
            },
            ShortcutTarget::SpawnSh { command } => Self::SpawnSh(command),
        }
    }
}

pub(super) type NativeEscapeShortcut = ShortcutEngine;

#[path = "native_shortcut/recording.rs"]
mod recording;
pub(super) use recording::{ChordRecorder, Recorded, RecorderKey};

#[cfg(test)]
#[path = "native_shortcut/tests.rs"]
mod tests;
