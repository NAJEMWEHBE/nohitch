//! Shared Keymap (`bindings.ini`) parser, canonical key-token table,
//! line-preserving patcher, per-user seeding/update merge, and cross-process
//! locked atomic writer used by both the Runtime (`larp-hle`) and the
//! Control Deck (`app/src-tauri`).
#![deny(unsafe_op_in_unsafe_fn, unused_must_use)]

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// File name of the Keymap in both the shipped folder and the per-user state folder.
pub const BINDINGS_FILE_NAME: &str = "bindings.ini";
/// Embedded copy of the shipped default `assets/bindings.ini` layout used as Reset fallback.
pub const SHIPPED_DEFAULT_KEYMAP: &str = include_str!("../../../assets/bindings.ini");
/// Environment variable holding a player-set Keymap override path.
pub const BINDINGS_ENV_VAR: &str = "LARP_MNK_BINDINGS";
/// Environment variable overriding the NoHitch per-user state folder.
pub const STATE_DIR_ENV_VAR: &str = "NOHITCH_STATE_DIR";
/// Maximum accepted `bindings.ini` size in bytes (64 KiB).
pub const MAX_KEYMAP_BYTES: u64 = 64 * 1024;
/// Valid finite range for stick/wheel `Sensitivity` (`bindings.ini`).
pub const SENSITIVITY_MIN: f32 = 0.0001;
pub const SENSITIVITY_MAX: f32 = 1.0;
/// Valid finite range for native mouse look `AimSensitivity` (radians per count).
pub const AIM_SENSITIVITY_MIN: f32 = 0.00005;
pub const AIM_SENSITIVITY_MAX: f32 = 0.05;
/// Maximum valid percentage for `RumbleIntensity` (`0..=100`).
pub const RUMBLE_INTENSITY_MAX: u8 = 100;
/// Maximum valid percentage for `LeftDeadzone` and `RightDeadzone` (`0..=30`).
pub const STICK_DEADZONE_MAX: u8 = 30;
/// Maximum valid percentage for `TriggerDeadzone` (`0..=25`).
pub const TRIGGER_DEADZONE_MAX: u8 = 25;

/// Reads a `bindings.ini` file with a strict [`MAX_KEYMAP_BYTES`] size cap.
pub fn read_keymap_bytes_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() > MAX_KEYMAP_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("keymap file exceeds {MAX_KEYMAP_BYTES} byte size limit"),
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_KEYMAP_BYTES as usize));
    file.take(MAX_KEYMAP_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_KEYMAP_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("keymap file exceeds {MAX_KEYMAP_BYTES} byte size limit"),
        ));
    }
    Ok(bytes)
}

/// Reads a UTF-8 `bindings.ini` file with a strict [`MAX_KEYMAP_BYTES`] size cap.
pub fn read_keymap_string_bounded(path: &Path) -> std::io::Result<String> {
    let bytes = read_keymap_bytes_bounded(path)?;
    String::from_utf8(bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("invalid UTF-8: {e}")))
}

/// Pseudo virtual-key codes for mouse wheel notches (unassigned in Win32 VK space).
pub const WHEEL_UP_VK: u8 = 0x0E;
pub const WHEEL_DOWN_VK: u8 = 0x0F;

/// Canonical button output names in `bindings.ini` (case-insensitive).
pub const BUTTON_NAMES: [&str; 14] = [
    "A", "B", "X", "Y", "LB", "RB", "LS", "RS", "Menu", "View", "DpadUp", "DpadDown", "DpadLeft",
    "DpadRight",
];

/// Canonical trigger and stick axis output names in `bindings.ini` (case-insensitive).
pub const AXIS_NAMES: [&str; 10] = [
    "LT",
    "RT",
    "MoveLeft",
    "MoveRight",
    "MoveDown",
    "MoveUp",
    "LookLeft",
    "LookRight",
    "LookDown",
    "LookUp",
];

/// Named non-alphanumeric key tokens shared between the Runtime parser and Control Deck.
pub const NAMED_KEYS: &[(&str, u8)] = &[
    ("Mouse1", 1),
    ("Mouse2", 2),
    ("Mouse3", 4),
    ("Mouse4", 5),
    ("Mouse5", 6),
    ("WheelUp", WHEEL_UP_VK),
    ("WheelDown", WHEEL_DOWN_VK),
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Shift", 0x10),
    ("Ctrl", 0x11),
    ("Alt", 0x12),
    ("CapsLock", 0x14),
    ("Esc", 0x1B),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Numpad0", 0x60),
    ("Numpad1", 0x61),
    ("Numpad2", 0x62),
    ("Numpad3", 0x63),
    ("Numpad4", 0x64),
    ("Numpad5", 0x65),
    ("Numpad6", 0x66),
    ("Numpad7", 0x67),
    ("Numpad8", 0x68),
    ("Numpad9", 0x69),
    ("F2", 0x71),
    ("F3", 0x72),
    ("F4", 0x73),
    ("F5", 0x74),
    ("F6", 0x75),
    ("F11", 0x7A),
    ("F12", 0x7B),
];

/// Virtual-key codes always reserved for NoHitch hotkeys (F1, F9, F10).
pub const RESERVED_KEY_VKS: [u8; 3] = [0x70, 0x78, 0x79];

/// Virtual-key codes additionally reserved in diagnostics builds (F7, F8).
pub const DIAGNOSTICS_RESERVED_KEY_VKS: [u8; 2] = [0x76, 0x77];

/// Returns `true` when `vk` is reserved for NoHitch's own hotkeys (F1, F9, F10 always;
/// F7 and F8 additionally in diagnostics builds). Alt (0x12) and Enter (0x0D) alone are not reserved.
pub fn is_reserved_vk(vk: u8, diagnostics_build: bool) -> bool {
    RESERVED_KEY_VKS.contains(&vk)
        || (diagnostics_build && DIAGNOSTICS_RESERVED_KEY_VKS.contains(&vk))
}

/// Logical group in the Controls Guide and Quick Controls Overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionGroup {
    Movement,
    Camera,
    Actions,
    Menus,
}

impl ActionGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movement => "movement",
            Self::Camera => "camera",
            Self::Actions => "actions",
            Self::Menus => "menus",
        }
    }
}

/// Canonical action entry shared between the Runtime and Control Deck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionSpec {
    pub output: &'static str,
    pub group: ActionGroup,
    pub xbox_prompt: &'static str,
    pub ps_ascii: &'static str,
    pub ps_shape: &'static str,
    pub i18n_key: &'static str,
    pub linked: bool,
    pub optional: bool,
}

/// Single canonical action table in Controls Guide display order.
/// Mirrors `CANONICAL_ACTIONS` in `app/src/contracts/controls.ts` (enforced by contract test).
pub const CANONICAL_ACTIONS: &[ActionSpec] = &[
    // Movement
    ActionSpec {
        output: "MoveUp",
        group: ActionGroup::Movement,
        xbox_prompt: "LS Up",
        ps_ascii: "L Stick Up",
        ps_shape: "l-stick-up",
        i18n_key: "controls.action.moveUp",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "MoveDown",
        group: ActionGroup::Movement,
        xbox_prompt: "LS Down",
        ps_ascii: "L Stick Down",
        ps_shape: "l-stick-down",
        i18n_key: "controls.action.moveDown",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "MoveLeft",
        group: ActionGroup::Movement,
        xbox_prompt: "LS Left",
        ps_ascii: "L Stick Left",
        ps_shape: "l-stick-left",
        i18n_key: "controls.action.moveLeft",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "MoveRight",
        group: ActionGroup::Movement,
        xbox_prompt: "LS Right",
        ps_ascii: "L Stick Right",
        ps_shape: "l-stick-right",
        i18n_key: "controls.action.moveRight",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "Sprint",
        group: ActionGroup::Movement,
        xbox_prompt: "LS",
        ps_ascii: "L3",
        ps_shape: "l3",
        i18n_key: "controls.action.sprint",
        linked: true,
        optional: false,
    },
    ActionSpec {
        output: "LS",
        group: ActionGroup::Movement,
        xbox_prompt: "LS",
        ps_ascii: "L3",
        ps_shape: "l3",
        i18n_key: "controls.action.ls",
        linked: true,
        optional: false,
    },
    // Camera / Aim
    ActionSpec {
        output: "LT",
        group: ActionGroup::Camera,
        xbox_prompt: "LT",
        ps_ascii: "L2",
        ps_shape: "l2",
        i18n_key: "controls.action.lt",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "RT",
        group: ActionGroup::Camera,
        xbox_prompt: "RT",
        ps_ascii: "R2",
        ps_shape: "r2",
        i18n_key: "controls.action.rt",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "RS",
        group: ActionGroup::Camera,
        xbox_prompt: "RS",
        ps_ascii: "R3",
        ps_shape: "r3",
        i18n_key: "controls.action.rs",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "LookUp",
        group: ActionGroup::Camera,
        xbox_prompt: "RS Up",
        ps_ascii: "R Stick Up",
        ps_shape: "r-stick-up",
        i18n_key: "controls.action.lookUp",
        linked: false,
        optional: true,
    },
    ActionSpec {
        output: "LookDown",
        group: ActionGroup::Camera,
        xbox_prompt: "RS Down",
        ps_ascii: "R Stick Down",
        ps_shape: "r-stick-down",
        i18n_key: "controls.action.lookDown",
        linked: false,
        optional: true,
    },
    ActionSpec {
        output: "LookLeft",
        group: ActionGroup::Camera,
        xbox_prompt: "RS Left",
        ps_ascii: "R Stick Left",
        ps_shape: "r-stick-left",
        i18n_key: "controls.action.lookLeft",
        linked: false,
        optional: true,
    },
    ActionSpec {
        output: "LookRight",
        group: ActionGroup::Camera,
        xbox_prompt: "RS Right",
        ps_ascii: "R Stick Right",
        ps_shape: "r-stick-right",
        i18n_key: "controls.action.lookRight",
        linked: false,
        optional: true,
    },
    // Actions
    ActionSpec {
        output: "A",
        group: ActionGroup::Actions,
        xbox_prompt: "A",
        ps_ascii: "Cross",
        ps_shape: "cross",
        i18n_key: "controls.action.a",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "B",
        group: ActionGroup::Actions,
        xbox_prompt: "B",
        ps_ascii: "Circle",
        ps_shape: "circle",
        i18n_key: "controls.action.b",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "X",
        group: ActionGroup::Actions,
        xbox_prompt: "X",
        ps_ascii: "Square",
        ps_shape: "square",
        i18n_key: "controls.action.x",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "Y",
        group: ActionGroup::Actions,
        xbox_prompt: "Y",
        ps_ascii: "Triangle",
        ps_shape: "triangle",
        i18n_key: "controls.action.y",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "LB",
        group: ActionGroup::Actions,
        xbox_prompt: "LB",
        ps_ascii: "L1",
        ps_shape: "l1",
        i18n_key: "controls.action.lb",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "RB",
        group: ActionGroup::Actions,
        xbox_prompt: "RB",
        ps_ascii: "R1",
        ps_shape: "r1",
        i18n_key: "controls.action.rb",
        linked: false,
        optional: false,
    },
    // Menus / Map
    ActionSpec {
        output: "Menu",
        group: ActionGroup::Menus,
        xbox_prompt: "Menu",
        ps_ascii: "Options",
        ps_shape: "options",
        i18n_key: "controls.action.menu",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "View",
        group: ActionGroup::Menus,
        xbox_prompt: "View",
        ps_ascii: "Create",
        ps_shape: "create",
        i18n_key: "controls.action.view",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "DpadUp",
        group: ActionGroup::Menus,
        xbox_prompt: "D-Pad Up",
        ps_ascii: "D-Pad Up",
        ps_shape: "dpad-up",
        i18n_key: "controls.action.dpadUp",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "DpadDown",
        group: ActionGroup::Menus,
        xbox_prompt: "D-Pad Down",
        ps_ascii: "D-Pad Down",
        ps_shape: "dpad-down",
        i18n_key: "controls.action.dpadDown",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "DpadLeft",
        group: ActionGroup::Menus,
        xbox_prompt: "D-Pad Left",
        ps_ascii: "D-Pad Left",
        ps_shape: "dpad-left",
        i18n_key: "controls.action.dpadLeft",
        linked: false,
        optional: false,
    },
    ActionSpec {
        output: "DpadRight",
        group: ActionGroup::Menus,
        xbox_prompt: "D-Pad Right",
        ps_ascii: "D-Pad Right",
        ps_shape: "dpad-right",
        i18n_key: "controls.action.dpadRight",
        linked: false,
        optional: false,
    },
];

/// Looks up a canonical action by Keymap output name (case-insensitive).
pub fn canonical_action(output: &str) -> Option<&'static ActionSpec> {
    CANONICAL_ACTIONS
        .iter()
        .find(|spec| spec.output.eq_ignore_ascii_case(output.trim()))
}

/// Returns the parsed virtual-key slice bound to `output` (case-insensitive) in `km`.
pub fn slots_for_action<'a>(km: &'a ParsedKeymap, output: &str) -> &'a [u8] {
    let trimmed = output.trim();
    if trimmed.eq_ignore_ascii_case("Sprint") {
        return &km.sprint;
    }
    if let Some(idx) = BUTTON_NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(trimmed))
    {
        return &km.buttons[idx];
    }
    if let Some(idx) = AXIS_NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(trimmed))
    {
        return &km.axes[idx];
    }
    &[]
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Input Mode gating for the Runtime (`InputMode` line in `bindings.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum InputMode {
    /// Both controllers and keyboard & mouse are active.
    #[default]
    Auto = 0,
    /// Only controllers reach the title (NoHitch hotkeys and F10 keys stay active).
    Controller = 1,
    /// Only keyboard & mouse reach the title; physical host pads are zeroed before merge.
    Kbm = 2,
}

impl InputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Controller => "controller",
            Self::Kbm => "kbm",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "controller" => Some(Self::Controller),
            "kbm" => Some(Self::Kbm),
            _ => None,
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Controller,
            2 => Self::Kbm,
            _ => Self::Auto,
        }
    }
}

/// Prompt Profile override or live auto-selection (`PromptProfile` line in `bindings.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PromptProfile {
    #[default]
    Auto = 0,
    PlayStation = 1,
    Xbox = 2,
    Pc = 3,
}

impl PromptProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::PlayStation => "playstation",
            Self::Xbox => "xbox",
            Self::Pc => "pc",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "playstation" => Some(Self::PlayStation),
            "xbox" => Some(Self::Xbox),
            "pc" => Some(Self::Pc),
            _ => None,
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::PlayStation,
            2 => Self::Xbox,
            3 => Self::Pc,
            _ => Self::Auto,
        }
    }
}

/// How the pad sprints when keyboard & mouse is active (`SprintMode` line in `bindings.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SprintMode {
    #[default]
    Click,
    HoldLs,
    TapA,
    HoldA,
}

impl SprintMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::HoldLs => "hold",
            Self::TapA => "tap",
            Self::HoldA => "holda",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "click" => Some(Self::Click),
            "hold" | "holdls" => Some(Self::HoldLs),
            "tap" | "tapa" => Some(Self::TapA),
            "holda" => Some(Self::HoldA),
            _ => None,
        }
    }
}

/// Native look and menu-mouse settings parsed from `bindings.ini`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimSettings {
    pub native: bool,
    pub sensitivity: Option<f32>,
    pub invert_y: bool,
    pub menus: bool,
}

impl Default for AimSettings {
    fn default() -> Self {
        Self {
            native: true,
            sensitivity: None,
            invert_y: false,
            menus: true,
        }
    }
}

/// Controller tuning settings parsed from `bindings.ini`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadTuning {
    pub rumble_intensity: u8,
    pub left_deadzone: u8,
    pub right_deadzone: u8,
    pub trigger_deadzone: u8,
    pub pad_invert_y: bool,
    pub swap_sticks: bool,
    pub swap_bumpers_triggers: bool,
}

impl Default for PadTuning {
    fn default() -> Self {
        Self {
            rumble_intensity: 100,
            left_deadzone: 0,
            right_deadzone: 0,
            trigger_deadzone: 0,
            pad_invert_y: false,
            swap_sticks: false,
            swap_bumpers_triggers: false,
        }
    }
}

/// Parsed representation of `bindings.ini`.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedKeymap {
    pub buttons: [Vec<u8>; 14],
    pub axes: [Vec<u8>; 10],
    pub sprint: Vec<u8>,
    pub sensitivity: f32,
    pub sprint_mode: SprintMode,
    pub aim: AimSettings,
    pub input_mode: InputMode,
    pub prompt_profile: PromptProfile,
    pub profile_indicator: bool,
    pub pad: PadTuning,
}

impl Default for ParsedKeymap {
    fn default() -> Self {
        Self {
            buttons: Default::default(),
            axes: Default::default(),
            sprint: Vec::new(),
            sensitivity: 0.045,
            sprint_mode: SprintMode::default(),
            aim: AimSettings::default(),
            input_mode: InputMode::Auto,
            prompt_profile: PromptProfile::Auto,
            profile_indicator: true,
            pad: PadTuning::default(),
        }
    }
}

/// Parse error carrying the 1-based line number and offending line content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub text: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.text)
    }
}

impl std::error::Error for ParseError {}

/// A single patch operation applied by [`patch_text`] and [`patch_file_locked`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Patch {
    /// Updates the last occurrence of a single-value setting (or appends it if absent).
    Setting { key: String, value: String },
    /// Updates Primary and Secondary slots for a key output while preserving any tokens past slot 2.
    ActionSlots {
        action: String,
        primary: Option<String>,
        secondary: Option<String>,
    },
}

/// Result of seeding or merging the per-user Keymap from the shipped layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedOutcome {
    /// Per-user Keymap did not exist and was created from the shipped layout.
    Seeded,
    /// Per-user Keymap already existed; `merged_lines` new shipped outputs were appended.
    AlreadyPresent { merged_lines: usize },
    /// Neither the per-user Keymap nor a shipped layout existed.
    NoSource,
}

/// Resolves the NoHitch per-user state directory: `NOHITCH_STATE_DIR` if non-empty,
/// else `%LOCALAPPDATA%\NoHitch`.
pub fn resolve_state_dir(
    state_dir_env: Option<OsString>,
    local_app_data_env: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = state_dir_env.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    local_app_data_env
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("NoHitch"))
}

/// [`resolve_state_dir`] from this process's environment.
pub fn state_dir_from_env() -> Option<PathBuf> {
    resolve_state_dir(
        std::env::var_os(STATE_DIR_ENV_VAR),
        std::env::var_os("LOCALAPPDATA"),
    )
}

/// Canonical per-user Keymap path inside `state_dir`.
pub fn default_keymap_path(state_dir: &Path) -> PathBuf {
    state_dir.join(BINDINGS_FILE_NAME)
}

fn parse_flag(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn parse_u8_max(input: &str, max: u8) -> Option<u8> {
    let trimmed = input.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u8>().ok().filter(|&v| v <= max)
}

/// Parses a single key token from `bindings.ini` into its virtual-key code.
pub fn parse_key_token(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    if trimmed.len() == 1 && trimmed.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(trimmed.as_bytes()[0].to_ascii_uppercase());
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u8::from_str_radix(hex, 16)
            .ok()
            .filter(|&v| v > 0 && v < 255);
    }
    NAMED_KEYS
        .iter()
        .find(|(canonical, _)| canonical.eq_ignore_ascii_case(trimmed))
        .map(|(_, vk)| *vk)
}

/// Formats a virtual-key code into its canonical token for `bindings.ini`.
/// Always returns a named token when one exists, else `0xNN` uppercase hex.
/// Wheel pseudo-keys (`0x0E`, `0x0F`) always format as `WheelUp`/`WheelDown`.
pub fn format_key_token(vk: u8) -> Option<String> {
    if vk == 0 || vk == 255 {
        return None;
    }
    if let Some((canonical, _)) = NAMED_KEYS.iter().find(|(_, code)| *code == vk) {
        return Some((*canonical).to_string());
    }
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return Some((vk as char).to_string());
    }
    Some(format!("0x{vk:02X}"))
}

/// Parses a `bindings.ini` document.
///
/// Follows the exact rules of the Runtime:
/// - UTF-8 BOM at the start is ignored.
/// - `#` starts a comment anywhere on a line.
/// - Output names are case-insensitive.
/// - Single-value settings keep the last occurrence.
/// - Key outputs join tokens across lines; an empty value (`Action =`) parses as unbound.
pub fn parse_keymap(file: &str) -> Result<ParsedKeymap, ParseError> {
    let mut km = ParsedKeymap::default();
    let file = file.strip_prefix('\u{feff}').unwrap_or(file);
    for (i, raw_line) in file.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = || ParseError {
            line: i + 1,
            text: line.to_string(),
        };
        let (out, input) = line.split_once('=').ok_or_else(err)?;
        let out = out.trim();
        let val = input.trim();

        if out.eq_ignore_ascii_case("Sensitivity") {
            km.sensitivity = val
                .parse::<f32>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(err)?
                .clamp(SENSITIVITY_MIN, SENSITIVITY_MAX);
            continue;
        }
        if out.eq_ignore_ascii_case("AimSensitivity") {
            km.aim.sensitivity = Some(
                val.parse::<f32>()
                    .ok()
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .ok_or_else(err)?
                    .clamp(AIM_SENSITIVITY_MIN, AIM_SENSITIVITY_MAX),
            );
            continue;
        }
        if out.eq_ignore_ascii_case("NativeAim") {
            km.aim.native = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("MenuMouse") {
            km.aim.menus = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("SprintMode") {
            km.sprint_mode = SprintMode::parse(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("InvertY") {
            km.aim.invert_y = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("InputMode") {
            km.input_mode = InputMode::parse(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("PromptProfile") {
            km.prompt_profile = PromptProfile::parse(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("ProfileIndicator") {
            km.profile_indicator = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("RumbleIntensity") {
            km.pad.rumble_intensity = parse_u8_max(val, RUMBLE_INTENSITY_MAX).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("LeftDeadzone") {
            km.pad.left_deadzone = parse_u8_max(val, STICK_DEADZONE_MAX).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("RightDeadzone") {
            km.pad.right_deadzone = parse_u8_max(val, STICK_DEADZONE_MAX).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("TriggerDeadzone") {
            km.pad.trigger_deadzone = parse_u8_max(val, TRIGGER_DEADZONE_MAX).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("PadInvertY") {
            km.pad.pad_invert_y = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("SwapSticks") {
            km.pad.swap_sticks = parse_flag(val).ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("SwapBumpersTriggers") {
            km.pad.swap_bumpers_triggers = parse_flag(val).ok_or_else(err)?;
            continue;
        }

        let keys: Vec<u8> = if val.is_empty() {
            Vec::new()
        } else {
            val.split(',')
                .map(|k| parse_key_token(k).ok_or_else(err))
                .collect::<Result<Vec<_>, _>>()?
        };

        if out.eq_ignore_ascii_case("Sprint") {
            km.sprint.extend(keys);
        } else if let Some(idx) = BUTTON_NAMES.iter().position(|n| n.eq_ignore_ascii_case(out)) {
            km.buttons[idx].extend(keys);
        } else if let Some(idx) = AXIS_NAMES.iter().position(|n| n.eq_ignore_ascii_case(out)) {
            km.axes[idx].extend(keys);
        } else {
            return Err(err());
        }
    }
    Ok(km)
}

struct SplitLine {
    body: String,
    ending: String,
}

fn split_preserving_endings(text: &str) -> (bool, Vec<SplitLine>, String) {
    let (has_bom, rest) = match text.strip_prefix('\u{feff}') {
        Some(stripped) => (true, stripped),
        None => (false, text),
    };
    let mut lines = Vec::new();
    let mut default_ending: Option<&str> = None;
    let bytes = rest.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            if default_ending.is_none() {
                default_ending = Some("\r\n");
            }
            lines.push(SplitLine {
                body: rest[start..i].to_string(),
                ending: "\r\n".to_string(),
            });
            i += 2;
            start = i;
        } else if bytes[i] == b'\n' {
            if default_ending.is_none() {
                default_ending = Some("\n");
            }
            lines.push(SplitLine {
                body: rest[start..i].to_string(),
                ending: "\n".to_string(),
            });
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        lines.push(SplitLine {
            body: rest[start..].to_string(),
            ending: String::new(),
        });
    }
    let eol = default_ending.unwrap_or(if cfg!(windows) { "\r\n" } else { "\n" });
    (has_bom, lines, eol.to_string())
}

fn join_preserving_endings(has_bom: bool, lines: &[SplitLine]) -> String {
    let mut out = String::new();
    if has_bom {
        out.push('\u{feff}');
    }
    for line in lines {
        out.push_str(&line.body);
        out.push_str(&line.ending);
    }
    out
}

/// Parses a single line's LHS key name (if it is a `key = value` line outside `#` comments).
fn line_key_and_value(body: &str) -> Option<(&str, &str)> {
    let code = body.split('#').next().unwrap_or("");
    let (lhs, rhs) = code.split_once('=')?;
    let key = lhs.trim();
    if key.is_empty() {
        return None;
    }
    Some((key, rhs.trim()))
}

/// Replaces only the value portion of a `key = value` line, preserving key spelling,
/// leading/spacing around `=`, and any trailing `# comment`.
fn rewrite_line_value(body: &str, new_value: &str) -> String {
    let (code_part, comment_part) = match body.find('#') {
        Some(idx) => (&body[..idx], &body[idx..]),
        None => (body, ""),
    };
    let trimmed_code = code_part.trim_end();
    let ws_before_comment = &code_part[trimmed_code.len()..];
    let Some(eq_idx) = trimmed_code.find('=') else {
        return body.to_string();
    };
    let lhs_with_eq = &trimmed_code[..=eq_idx];
    let after_eq = &trimmed_code[eq_idx + 1..];
    let leading_ws_len = after_eq.len() - after_eq.trim_start().len();
    let space_after_eq = if leading_ws_len > 0 {
        &after_eq[..leading_ws_len]
    } else {
        " "
    };

    if new_value.is_empty() {
        if comment_part.is_empty() {
            lhs_with_eq.to_string()
        } else {
            let gap = if ws_before_comment.is_empty() {
                " "
            } else {
                ws_before_comment
            };
            format!("{lhs_with_eq}{gap}{comment_part}")
        }
    } else {
        format!("{lhs_with_eq}{space_after_eq}{new_value}{ws_before_comment}{comment_part}")
    }
}

fn append_line(lines: &mut Vec<SplitLine>, body: String, eol: &str) {
    if let Some(last) = lines.last_mut() {
        if last.ending.is_empty() {
            last.ending = eol.to_string();
        }
    }
    lines.push(SplitLine {
        body,
        ending: eol.to_string(),
    });
}

fn apply_setting_patch(lines: &mut Vec<SplitLine>, key: &str, value: &str, eol: &str) {
    let last_idx = lines
        .iter()
        .rposition(|l| line_key_and_value(&l.body).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key)));
    if let Some(idx) = last_idx {
        lines[idx].body = rewrite_line_value(&lines[idx].body, value);
    } else {
        let body = if value.is_empty() {
            format!("{key} =")
        } else {
            format!("{key} = {value}")
        };
        append_line(lines, body, eol);
    }
}

fn apply_action_slots_patch(
    lines: &mut Vec<SplitLine>,
    action: &str,
    primary: Option<&str>,
    secondary: Option<&str>,
    eol: &str,
) {
    // Gather all occurrences of `action` and their parsed token lists in file order.
    let mut occs: Vec<(usize, Vec<String>)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if let Some((k, val)) = line_key_and_value(&line.body) {
            if k.eq_ignore_ascii_case(action) {
                let tokens = if val.is_empty() {
                    Vec::new()
                } else {
                    val.split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect()
                };
                occs.push((idx, tokens));
            }
        }
    }

    if occs.is_empty() {
        let vals: Vec<&str> = [primary, secondary].into_iter().flatten().collect();
        let body = if vals.is_empty() {
            format!("{action} =")
        } else {
            format!("{action} = {}", vals.join(", "))
        };
        append_line(lines, body, eol);
        return;
    }

    // Locate the first two token slots across all lines of this action.
    let mut slot_locs: Vec<(usize, usize)> = Vec::new();
    for (occ_i, (_, toks)) in occs.iter().enumerate() {
        for tok_i in 0..toks.len() {
            slot_locs.push((occ_i, tok_i));
            if slot_locs.len() == 2 {
                break;
            }
        }
        if slot_locs.len() == 2 {
            break;
        }
    }

    let original_occs = occs.clone();

    match slot_locs.as_slice() {
        [] => {
            // Action lines exist, all currently empty (e.g. `A =`).
            let last = occs.len() - 1;
            let vals: Vec<String> = [primary, secondary]
                .into_iter()
                .flatten()
                .map(ToString::to_string)
                .collect();
            occs[last].1 = vals;
        }
        &[(occ0, tok0)] => match (primary, secondary) {
            (Some(p), Some(s)) => {
                occs[occ0].1[tok0] = p.to_string();
                occs[occ0].1.insert(tok0 + 1, s.to_string());
            }
            (Some(p), None) => {
                occs[occ0].1[tok0] = p.to_string();
            }
            (None, Some(s)) => {
                occs[occ0].1[tok0] = s.to_string();
            }
            (None, None) => {
                occs[occ0].1.remove(tok0);
            }
        },
        &[(occ0, tok0), (occ1, tok1)] => {
            // Mutate slot 1 before slot 0 so same-line removal does not shift tok0.
            match secondary {
                Some(s) => occs[occ1].1[tok1] = s.to_string(),
                None => {
                    occs[occ1].1.remove(tok1);
                }
            }
            match primary {
                Some(p) => occs[occ0].1[tok0] = p.to_string(),
                None => {
                    occs[occ0].1.remove(tok0);
                }
            }
        }
        _ => unreachable!(),
    }

    for ((line_idx, new_toks), (_, old_toks)) in occs.iter().zip(original_occs.iter()) {
        if new_toks != old_toks {
            let joined = new_toks.join(", ");
            lines[*line_idx].body = rewrite_line_value(&lines[*line_idx].body, &joined);
        }
    }
}

/// Applies `patches` to `original` while keeping untouched lines, comments, BOM,
/// case, and line endings byte-for-byte.
pub fn patch_text(original: &str, patches: &[Patch]) -> String {
    let (has_bom, mut lines, eol) = split_preserving_endings(original);
    for patch in patches {
        match patch {
            Patch::Setting { key, value } => apply_setting_patch(&mut lines, key, value, &eol),
            Patch::ActionSlots {
                action,
                primary,
                secondary,
            } => apply_action_slots_patch(
                &mut lines,
                action,
                primary.as_deref(),
                secondary.as_deref(),
                &eol,
            ),
        }
    }
    join_preserving_endings(has_bom, &lines)
}

/// Appends any `key = value` lines present in `shipped` whose key has no line at all
/// (case-insensitive) in `existing`. Intentionally cleared lines (`Action =`) count as
/// present and are never re-added. Returns `None` when nothing needed appending.
pub fn merge_missing_from_shipped(existing: &str, shipped: &str) -> Option<(String, usize)> {
    let (has_bom, mut lines, eol) = split_preserving_endings(existing);
    let mut defined: HashSet<String> = HashSet::new();
    for line in &lines {
        if let Some((key, _)) = line_key_and_value(&line.body) {
            defined.insert(key.to_ascii_lowercase());
        }
    }

    let shipped_no_bom = shipped.strip_prefix('\u{feff}').unwrap_or(shipped);
    let mut added = 0usize;
    for raw in shipped_no_bom.lines() {
        if let Some((key, _)) = line_key_and_value(raw) {
            let lower = key.to_ascii_lowercase();
            if !defined.contains(&lower) {
                append_line(&mut lines, raw.to_string(), &eol);
                added += 1;
            }
        }
    }

    if added == 0 {
        None
    } else {
        Some((join_preserving_endings(has_bom, &lines), added))
    }
}

/// Cross-process exclusive lock on a sibling `{file}.lock` file.
struct FileLock {
    file: File,
}

impl FileLock {
    fn acquire(target: &Path, timeout: Duration) -> Result<Self, String> {
        let parent = target
            .parent()
            .ok_or_else(|| "keymap path has no parent directory".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create keymap directory {}: {e}", parent.display()))?;
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "keymap path has no valid file name".to_string())?;
        let lock_path = parent.join(format!("{file_name}.lock"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("cannot open lock file {}: {e}", lock_path.display()))?;

        lock_exclusive(&file, timeout)
            .map_err(|e| format!("cannot lock {}: {e}", lock_path.display()))?;
        Ok(Self { file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = unlock_exclusive(&self.file);
    }
}

#[cfg(windows)]
fn lock_exclusive(file: &File, timeout: Duration) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let deadline = Instant::now() + timeout;
    loop {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        // SAFETY: `file` is open for the duration of the call and `overlapped` is valid.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                u32::MAX,
                u32::MAX,
                &mut overlapped,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        return Err(err);
    }
}

#[cfg(windows)]
fn unlock_exclusive(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` is open and currently locked by this handle.
    let ok = unsafe {
        UnlockFileEx(
            file.as_raw_handle() as HANDLE,
            0,
            u32::MAX,
            u32::MAX,
            &mut overlapped,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn lock_exclusive(_file: &File, _timeout: Duration) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn unlock_exclusive(_file: &File) -> std::io::Result<()> {
    Ok(())
}

/// Writes `bytes` to a unique sibling temp file, flushes with `sync_all()`,
/// and atomically replaces `target` (retrying briefly on Windows sharing violations).
pub fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "target path has no valid file name",
            )
        })?;
    fs::create_dir_all(parent)?;

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        atomic_replace_file(&tmp_path, target)
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

#[cfg(windows)]
fn atomic_replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let tmp_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();

    for attempt in 0..20 {
        // SAFETY: both paths are valid NUL-terminated UTF-16 buffers.
        let ok = unsafe {
            MoveFileExW(
                tmp_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        if (code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_ACCESS_DENIED as i32)
            && attempt < 19
        {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        return Err(err);
    }
    unreachable!()
}

#[cfg(not(windows))]
fn atomic_replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(tmp, dst)
}

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Takes an exclusive cross-process lock on `{target}.lock`, reads `target` from disk,
/// runs `build_patches` against the current file text, applies the returned patches
/// preserving comments/formatting, writes a unique temp file + `sync_all()`,
/// atomically replaces `target`, and returns the new file text.
pub fn patch_file_locked_with<F>(target: &Path, build_patches: F) -> Result<String, String>
where
    F: FnOnce(&str) -> Result<Vec<Patch>, String>,
{
    let _lock = FileLock::acquire(target, LOCK_TIMEOUT)?;
    let existing = match read_keymap_string_bounded(target) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", target.display())),
    };
    let patches = build_patches(&existing)?;
    let updated = patch_text(&existing, &patches);
    atomic_write_bytes(target, updated.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
    Ok(updated)
}

/// Takes an exclusive cross-process lock on `{target}.lock`, reads `target` from disk,
/// applies `patches` preserving comments/formatting, writes a unique temp file + `sync_all()`,
/// atomically replaces `target`, and returns the new file text.
pub fn patch_file_locked(target: &Path, patches: &[Patch]) -> Result<String, String> {
    patch_file_locked_with(target, |_| Ok(patches.to_vec()))
}

/// Atomically restores `user_path` to the shipped default `bindings.ini` under the
/// cross-process lock. Uses `shipped_path` when it exists on disk, otherwise falls back
/// to the embedded [`SHIPPED_DEFAULT_KEYMAP`].
pub fn reset_file_locked(user_path: &Path, shipped_path: Option<&Path>) -> Result<(), String> {
    let _lock = FileLock::acquire(user_path, LOCK_TIMEOUT)?;
    let bytes = if let Some(src) = shipped_path.filter(|p| p.is_file()) {
        read_keymap_bytes_bounded(src)
            .map_err(|e| format!("cannot read shipped keymap {}: {e}", src.display()))?
    } else {
        SHIPPED_DEFAULT_KEYMAP.as_bytes().to_vec()
    };
    atomic_write_bytes(user_path, &bytes)
        .map_err(|e| format!("cannot reset keymap {}: {e}", user_path.display()))
}

/// Under the cross-process lock on `user_path`:
/// - If `user_path` does not exist and `shipped_path` is a readable file, copies it atomically.
/// - If `user_path` already exists and `shipped_path` is a readable file, appends any newly
///   shipped outputs that have no line at all in `user_path` (leaving cleared `Action =` lines alone).
/// - If neither exists, returns [`SeedOutcome::NoSource`].
pub fn seed_or_merge_user_keymap(
    user_path: &Path,
    shipped_path: Option<&Path>,
) -> Result<SeedOutcome, String> {
    let shipped = shipped_path.filter(|p| p.is_file());
    if !user_path.exists() && shipped.is_none() {
        return Ok(SeedOutcome::NoSource);
    }

    let _lock = FileLock::acquire(user_path, LOCK_TIMEOUT)?;
    if !user_path.exists() {
        let Some(src) = shipped else {
            return Ok(SeedOutcome::NoSource);
        };
        let bytes = read_keymap_bytes_bounded(src)
            .map_err(|e| format!("cannot read shipped keymap {}: {e}", src.display()))?;
        atomic_write_bytes(user_path, &bytes)
            .map_err(|e| format!("cannot seed keymap {}: {e}", user_path.display()))?;
        return Ok(SeedOutcome::Seeded);
    }

    let Some(src) = shipped else {
        return Ok(SeedOutcome::AlreadyPresent { merged_lines: 0 });
    };

    let existing = read_keymap_string_bounded(user_path)
        .map_err(|e| format!("cannot read user keymap {}: {e}", user_path.display()))?;
    let shipped_text = read_keymap_string_bounded(src)
        .map_err(|e| format!("cannot read shipped keymap {}: {e}", src.display()))?;

    if let Some((merged, count)) = merge_missing_from_shipped(&existing, &shipped_text) {
        atomic_write_bytes(user_path, merged.as_bytes())
            .map_err(|e| format!("cannot update user keymap {}: {e}", user_path.display()))?;
        Ok(SeedOutcome::AlreadyPresent {
            merged_lines: count,
        })
    } else {
        Ok(SeedOutcome::AlreadyPresent { merged_lines: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SHIPPED: &str = include_str!("../../../assets/bindings.ini");

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "nohitch-keymap-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shipped_layout_parses_with_default_new_settings() {
        let km = parse_keymap(SHIPPED).expect("assets/bindings.ini must parse");
        assert_eq!(km.input_mode, InputMode::Auto);
        assert_eq!(km.prompt_profile, PromptProfile::Auto);
        assert!(km.profile_indicator);
        assert!(km.aim.menus);
        assert_eq!(km.buttons[0], vec![13, 32]); // A = Enter, Space
        assert_eq!(km.axes[1], vec![1]); // RT = Mouse1
        assert_eq!(km.sprint, vec![16]); // Shift
    }

    #[test]
    fn parses_new_settings_case_insensitively_and_rejects_bad_values() {
        let km = parse_keymap(
            "\u{feff}# header\n\
             inputmode = CONTROLLER # couch\n\
             PromptProfile = playstation\n\
             ProfileIndicator = off\n\
             SprintMode = holda\n",
        )
        .unwrap();
        assert_eq!(km.input_mode, InputMode::Controller);
        assert_eq!(km.prompt_profile, PromptProfile::PlayStation);
        assert!(!km.profile_indicator);
        assert_eq!(km.sprint_mode, SprintMode::HoldA);

        let kbm = parse_keymap("InputMode = kbm\nPromptProfile = pc\nProfileIndicator = on\n").unwrap();
        assert_eq!(kbm.input_mode, InputMode::Kbm);
        assert_eq!(kbm.prompt_profile, PromptProfile::Pc);
        assert!(kbm.profile_indicator);

        let err = parse_keymap("A = Enter\nInputMode = gamepad_priority\n").unwrap_err();
        assert_eq!(err.line, 2);
        assert!(err.to_string().starts_with("line 2:"));
    }

    #[test]
    fn empty_key_output_parses_as_unbound() {
        let km = parse_keymap("A = # cleared by player\nSprint =\nLookUp = \n").unwrap();
        assert!(km.buttons[0].is_empty());
        assert!(km.sprint.is_empty());
        assert!(km.axes[9].is_empty());
    }

    #[test]
    fn parses_and_formats_all_canonical_key_tokens() {
        let pairs = [
            ("Mouse1", 1u8),
            ("Mouse2", 2),
            ("Mouse3", 4),
            ("Mouse4", 5),
            ("Mouse5", 6),
            ("WheelUp", WHEEL_UP_VK),
            ("WheelDown", WHEEL_DOWN_VK),
            ("Backspace", 0x08),
            ("Tab", 0x09),
            ("Enter", 0x0D),
            ("Shift", 0x10),
            ("Ctrl", 0x11),
            ("Alt", 0x12),
            ("CapsLock", 0x14),
            ("Esc", 0x1B),
            ("Space", 0x20),
            ("PageUp", 0x21),
            ("PageDown", 0x22),
            ("End", 0x23),
            ("Home", 0x24),
            ("Left", 0x25),
            ("Up", 0x26),
            ("Right", 0x27),
            ("Down", 0x28),
            ("Insert", 0x2D),
            ("Delete", 0x2E),
            ("Numpad0", 0x60),
            ("Numpad9", 0x69),
            ("F2", 0x71),
            ("F6", 0x75),
            ("F11", 0x7A),
            ("F12", 0x7B),
            ("A", b'A'),
            ("0", b'0'),
        ];
        for (name, vk) in pairs {
            assert_eq!(parse_key_token(name), Some(vk), "parse {name}");
            assert_eq!(parse_key_token(&name.to_ascii_lowercase()), Some(vk), "parse lower {name}");
            assert_eq!(format_key_token(vk).as_deref(), Some(name), "format {vk:#04x}");
        }
        // OEM punctuation falls back to 0xNN and round-trips.
        assert_eq!(format_key_token(0xBA).as_deref(), Some("0xBA"));
        assert_eq!(parse_key_token("0xBA"), Some(0xBA));
        // Wheel pseudo-keys format as names, never 0x0E/0x0F.
        assert_eq!(format_key_token(0x0E).as_deref(), Some("WheelUp"));
        assert_eq!(format_key_token(0x0F).as_deref(), Some("WheelDown"));
    }

    #[test]
    fn patches_single_value_setting_on_last_duplicate_and_preserves_bom_crlf_and_comments() {
        let original = "\u{feff}# Top comment\r\nInputMode = auto # first\r\nA = Enter, Space # confirm\r\ninputmode = kbm # active one\r\n";
        let patched = patch_text(
            original,
            &[Patch::Setting {
                key: "InputMode".into(),
                value: "controller".into(),
            }],
        );
        assert_eq!(
            patched,
            "\u{feff}# Top comment\r\nInputMode = auto # first\r\nA = Enter, Space # confirm\r\ninputmode = controller # active one\r\n"
        );
        let parsed = parse_keymap(&patched).unwrap();
        assert_eq!(parsed.input_mode, InputMode::Controller);
    }

    #[test]
    fn appends_missing_setting_using_existing_line_endings() {
        let lf = "A = Enter\nSensitivity = 0.05\n";
        let out_lf = patch_text(
            lf,
            &[Patch::Setting {
                key: "InputMode".into(),
                value: "kbm".into(),
            }],
        );
        assert_eq!(out_lf, "A = Enter\nSensitivity = 0.05\nInputMode = kbm\n");

        let crlf_no_tail = "A = Enter\r\nSensitivity = 0.05";
        let out_crlf = patch_text(
            crlf_no_tail,
            &[Patch::Setting {
                key: "InputMode".into(),
                value: "controller".into(),
            }],
        );
        assert_eq!(out_crlf, "A = Enter\r\nSensitivity = 0.05\r\nInputMode = controller\r\n");
    }

    #[test]
    fn patches_action_slots_across_lines_keeps_extra_tokens_and_leaves_empty_when_cleared() {
        let src = "# layout\nA = Enter # primary\nA = Space, G, H # secondary + extras\nB = Backspace\n";
        // Edit both slots across two lines, keeping G and H untouched.
        let edited = patch_text(
            src,
            &[Patch::ActionSlots {
                action: "A".into(),
                primary: Some("F".into()),
                secondary: Some("X".into()),
            }],
        );
        assert_eq!(
            edited,
            "# layout\nA = F # primary\nA = X, G, H # secondary + extras\nB = Backspace\n"
        );

        // Clearing B's last token leaves `B =` so updates never re-add it.
        let cleared = patch_text(
            src,
            &[Patch::ActionSlots {
                action: "B".into(),
                primary: None,
                secondary: None,
            }],
        );
        assert_eq!(
            cleared,
            "# layout\nA = Enter # primary\nA = Space, G, H # secondary + extras\nB =\n"
        );
        let parsed = parse_keymap(&cleared).unwrap();
        assert!(parsed.buttons[1].is_empty());
    }

    #[test]
    fn seed_copies_once_merges_only_new_outputs_and_respects_cleared_actions() {
        let dir = TempDir::new("seed");
        let shipped = dir.join("shipped.ini");
        let user = dir.join("state").join("bindings.ini");

        // Neither exists -> NoSource.
        assert_eq!(seed_or_merge_user_keymap(&user, None).unwrap(), SeedOutcome::NoSource);
        assert!(!user.exists());

        // Shipped exists -> copies exact bytes.
        fs::write(&shipped, "A = Enter, Space\r\nB = Backspace\r\n").unwrap();
        assert_eq!(
            seed_or_merge_user_keymap(&user, Some(&shipped)).unwrap(),
            SeedOutcome::Seeded
        );
        assert_eq!(fs::read_to_string(&user).unwrap(), "A = Enter, Space\r\nB = Backspace\r\n");

        // Player rebinds A and clears B.
        patch_file_locked(
            &user,
            &[
                Patch::ActionSlots {
                    action: "A".into(),
                    primary: Some("F".into()),
                    secondary: None,
                },
                Patch::ActionSlots {
                    action: "B".into(),
                    primary: None,
                    secondary: None,
                },
            ],
        )
        .unwrap();

        // Update ships a new action `X = R` and `Y = F`.
        fs::write(&shipped, "A = Enter, Space\r\nB = Backspace\r\nX = R\r\nY = F\r\n").unwrap();
        assert_eq!(
            seed_or_merge_user_keymap(&user, Some(&shipped)).unwrap(),
            SeedOutcome::AlreadyPresent { merged_lines: 2 }
        );
        let km = parse_keymap(&fs::read_to_string(&user).unwrap()).unwrap();
        assert_eq!(km.buttons[0], vec![b'F'], "player rebind preserved");
        assert!(km.buttons[1].is_empty(), "player-cleared action never re-added");
        assert_eq!(km.buttons[2], vec![b'R'], "newly shipped X appended");
        assert_eq!(km.buttons[3], vec![b'F'], "newly shipped Y appended");
    }

    #[test]
    fn concurrent_locked_writes_to_different_lines_both_survive_with_no_tmp_leftovers() {
        let dir = TempDir::new("concurrent");
        let target = dir.join("bindings.ini");
        fs::write(&target, "InputMode = auto\nPromptProfile = auto\nA = Enter\n").unwrap();

        let p1 = target.clone();
        let p2 = target.clone();
        let t1 = std::thread::spawn(move || {
            for i in 0..15 {
                let mode = if i % 2 == 0 { "controller" } else { "kbm" };
                patch_file_locked(
                    &p1,
                    &[Patch::Setting {
                        key: "InputMode".into(),
                        value: mode.into(),
                    }],
                )
                .unwrap();
            }
        });
        let t2 = std::thread::spawn(move || {
            for i in 0..15 {
                let prof = if i % 2 == 0 { "playstation" } else { "xbox" };
                patch_file_locked(
                    &p2,
                    &[Patch::Setting {
                        key: "PromptProfile".into(),
                        value: prof.into(),
                    }],
                )
                .unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        let text = fs::read_to_string(&target).unwrap();
        let km = parse_keymap(&text).unwrap();
        assert_eq!(km.input_mode, InputMode::Controller); // i = 14 -> even -> controller
        assert_eq!(km.prompt_profile, PromptProfile::PlayStation); // i = 14 -> even -> playstation
        assert_eq!(km.buttons[0], vec![13]);

        // No leftover .tmp.* files.
        let tmps = fs::read_dir(&*dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(tmps, 0);
    }

    #[test]
    fn resolve_state_dir_prefers_nohitch_state_dir_then_localappdata() {
        assert_eq!(
            resolve_state_dir(Some(OsString::from(r"D:\CustomState")), Some(OsString::from(r"C:\Local"))),
            Some(PathBuf::from(r"D:\CustomState"))
        );
        assert_eq!(
            resolve_state_dir(Some(OsString::new()), Some(OsString::from(r"C:\Local"))),
            Some(PathBuf::from(r"C:\Local").join("NoHitch"))
        );
        assert_eq!(resolve_state_dir(None, None), None);
    }

    #[test]
    fn canonical_action_table_covers_every_keymap_output_once_with_expected_groups_and_flags() {
        let mut expected: HashSet<&str> = HashSet::new();
        for name in BUTTON_NAMES {
            expected.insert(name);
        }
        for name in AXIS_NAMES {
            expected.insert(name);
        }
        expected.insert("Sprint");

        assert_eq!(CANONICAL_ACTIONS.len(), expected.len());

        let mut seen = HashSet::new();
        let mut groups = HashSet::new();
        for spec in CANONICAL_ACTIONS {
            assert!(
                seen.insert(spec.output),
                "duplicate canonical action {}",
                spec.output
            );
            assert!(
                expected.contains(spec.output),
                "unexpected canonical action {}",
                spec.output
            );
            assert!(!spec.xbox_prompt.is_empty());
            assert!(!spec.ps_ascii.is_empty());
            assert!(spec.ps_ascii.is_ascii());
            assert!(!spec.ps_shape.is_empty());
            assert!(spec.i18n_key.starts_with("controls.action."));
            groups.insert(spec.group);
        }
        assert_eq!(groups.len(), 4);

        let optional: Vec<&str> = CANONICAL_ACTIONS
            .iter()
            .filter(|a| a.optional)
            .map(|a| a.output)
            .collect();
        assert_eq!(optional, vec!["LookUp", "LookDown", "LookLeft", "LookRight"]);
        for spec in CANONICAL_ACTIONS.iter().filter(|a| a.optional) {
            assert_eq!(spec.group, ActionGroup::Camera);
        }

        let linked: Vec<&str> = CANONICAL_ACTIONS
            .iter()
            .filter(|a| a.linked)
            .map(|a| a.output)
            .collect();
        assert_eq!(linked, vec!["Sprint", "LS"]);

        assert_eq!(canonical_action("moveup").map(|a| a.output), Some("MoveUp"));
        assert!(canonical_action("UnknownAction").is_none());
    }

    #[test]
    fn named_keys_round_trip_and_never_collide_with_reserved_vks() {
        let mut seen_names = HashSet::new();
        let mut seen_vks = HashSet::new();
        for &(name, vk) in NAMED_KEYS {
            assert!(seen_names.insert(name.to_ascii_lowercase()), "dup name {name}");
            assert!(seen_vks.insert(vk), "dup vk {vk:#04x}");
            assert!(!RESERVED_KEY_VKS.contains(&vk), "named key {name} is reserved");
            assert!(
                !DIAGNOSTICS_RESERVED_KEY_VKS.contains(&vk),
                "named key {name} is diagnostics-reserved"
            );
            assert_eq!(parse_key_token(name), Some(vk));
            assert_eq!(format_key_token(vk).as_deref(), Some(name));
        }
        assert_eq!(RESERVED_KEY_VKS, [0x70, 0x78, 0x79]);
        assert_eq!(DIAGNOSTICS_RESERVED_KEY_VKS, [0x76, 0x77]);
    }

    #[test]
    fn slots_for_action_reads_buttons_axes_and_sprint_from_parsed_keymap() {
        let km = parse_keymap(SHIPPED).expect("shipped layout parses");
        assert_eq!(slots_for_action(&km, "A"), &[0x0D, 0x20]);
        assert_eq!(slots_for_action(&km, "rt"), &[0x01]);
        assert_eq!(slots_for_action(&km, "Sprint"), &[0x10]);
        assert_eq!(slots_for_action(&km, "LookUp"), &[] as &[u8]);
        assert_eq!(slots_for_action(&km, "NoSuchAction"), &[] as &[u8]);
    }

    #[test]
    fn reserved_vk_check_and_reset_file_locked_restore_shipped_defaults_atomically() {
        assert!(is_reserved_vk(0x70, false)); // F1
        assert!(is_reserved_vk(0x78, false)); // F9
        assert!(is_reserved_vk(0x79, false)); // F10
        assert!(!is_reserved_vk(0x76, false)); // F7 allowed in release
        assert!(is_reserved_vk(0x76, true)); // F7 reserved in diagnostics
        assert!(is_reserved_vk(0x77, true)); // F8 reserved in diagnostics
        assert!(!is_reserved_vk(0x12, true)); // Alt alone bindable
        assert!(!is_reserved_vk(0x0D, true)); // Enter alone bindable

        let dir = TempDir::new("reset");
        let shipped = dir.join("shipped.ini");
        let user = dir.join("state").join("bindings.ini");
        fs::write(&shipped, "# custom shipped\nA = Enter, Space\n").unwrap();
        fs::create_dir_all(user.parent().unwrap()).unwrap();
        fs::write(&user, "A = G\nInvertY = on\n").unwrap();

        reset_file_locked(&user, Some(&shipped)).expect("reset from shipped file");
        assert_eq!(
            fs::read_to_string(&user).unwrap(),
            "# custom shipped\nA = Enter, Space\n"
        );

        // Falls back to embedded SHIPPED_DEFAULT_KEYMAP when shipped file is missing.
        reset_file_locked(&user, None).expect("reset from embedded defaults");
        assert_eq!(fs::read_to_string(&user).unwrap(), SHIPPED_DEFAULT_KEYMAP);
        let parsed = parse_keymap(&fs::read_to_string(&user).unwrap()).unwrap();
        assert_eq!(parsed.buttons[0], vec![13, 32]);
    }

    #[test]
    fn parse_keymap_clamps_sensitivity_to_finite_safe_range() {
        let huge = parse_keymap("Sensitivity = 1e38\nAimSensitivity = 100\n").unwrap();
        assert!(
            huge.sensitivity <= 1.0 && huge.sensitivity.is_finite(),
            "Sensitivity must be clamped to safe max, got {}",
            huge.sensitivity
        );
        let tiny = parse_keymap("Sensitivity = 1e-30\nAimSensitivity = 1e-30\n").unwrap();
        assert!(
            tiny.sensitivity >= 0.0001,
            "Sensitivity must be clamped to safe min, got {}",
            tiny.sensitivity
        );
        assert!(
            tiny.aim.sensitivity.unwrap() >= 0.00005 && huge.aim.sensitivity.unwrap() <= 0.05,
            "AimSensitivity must stay in runtime safe range"
        );
    }

    #[test]
    fn keymap_file_ops_refuse_files_larger_than_64_kib() {
        let dir = TempDir::new("oversized");
        let path = dir.join("bindings.ini");
        let oversized = format!("A = Enter\n# {}\n", "x".repeat(70 * 1024));
        fs::write(&path, &oversized).unwrap();

        let err = patch_file_locked(
            &path,
            &[Patch::Setting {
                key: "InvertY".into(),
                value: "on".into(),
            }],
        )
        .expect_err("oversized bindings.ini (>64 KiB) must be refused");
        assert!(err.to_ascii_lowercase().contains("limit") || err.to_ascii_lowercase().contains("too large") || err.contains("65536"), "{err}");
    }

    #[test]
    fn pad_tuning_defaults_when_absent_and_in_shipped_keymap() {
        let absent = parse_keymap("A = Enter\n").unwrap();
        assert_eq!(absent.pad, PadTuning::default());
        assert_eq!(absent.pad.rumble_intensity, 100);
        assert_eq!(absent.pad.left_deadzone, 0);
        assert_eq!(absent.pad.right_deadzone, 0);
        assert_eq!(absent.pad.trigger_deadzone, 0);
        assert!(!absent.pad.pad_invert_y);
        assert!(!absent.pad.swap_sticks);
        assert!(!absent.pad.swap_bumpers_triggers);

        let shipped = parse_keymap(SHIPPED).expect("shipped bindings.ini must parse");
        assert_eq!(shipped.pad, PadTuning::default());
    }

    #[test]
    fn pad_tuning_parses_case_insensitively_and_at_valid_bounds() {
        let km = parse_keymap(
            "rumbleintensity = 100 # max\n\
             LEFTDEADZONE = 30\n\
             RightDeadzone = 30\n\
             triggerdeadzone = 25\n\
             padinverty = ON\n\
             SWAPSTICKS = true\n\
             SwapBumpersTriggers = yes\n",
        )
        .unwrap();
        assert_eq!(
            km.pad,
            PadTuning {
                rumble_intensity: 100,
                left_deadzone: 30,
                right_deadzone: 30,
                trigger_deadzone: 25,
                pad_invert_y: true,
                swap_sticks: true,
                swap_bumpers_triggers: true,
            }
        );

        let zeros = parse_keymap(
            "RumbleIntensity = 0\n\
             LeftDeadzone = 0\n\
             RightDeadzone = 0\n\
             TriggerDeadzone = 0\n\
             PadInvertY = off\n\
             SwapSticks = 0\n\
             SwapBumpersTriggers = no\n",
        )
        .unwrap();
        assert_eq!(
            zeros.pad,
            PadTuning {
                rumble_intensity: 0,
                left_deadzone: 0,
                right_deadzone: 0,
                trigger_deadzone: 0,
                pad_invert_y: false,
                swap_sticks: false,
                swap_bumpers_triggers: false,
            }
        );
    }

    #[test]
    fn pad_tuning_rejects_out_of_range_values_and_invalid_flags_with_line_number() {
        let cases = [
            ("A = Enter\nRumbleIntensity = 101\n", 2),
            ("A = Enter\n# comment\nLeftDeadzone = 31\n", 3),
            ("RightDeadzone = 31\n", 1),
            ("A = Enter\nTriggerDeadzone = 26\n", 2),
            ("A = Enter\nLeftDeadzone = -1\n", 2),
            ("A = Enter\nRumbleIntensity = loud\n", 2),
            ("A = Enter\nPadInvertY = maybe\n", 2),
            ("A = Enter\nSwapSticks = 2\n", 2),
            ("A = Enter\nSwapBumpersTriggers = \n", 2),
        ];
        for (input, expected_line) in cases {
            let err = parse_keymap(input).unwrap_err();
            assert_eq!(err.line, expected_line, "input: {input:?}");
            assert!(
                err.to_string().starts_with(&format!("line {expected_line}:")),
                "unexpected error display: {err}"
            );
        }
    }
}
