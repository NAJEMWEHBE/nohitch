//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `larp_gpu::overlay`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use larp_game::settings::{Page, When};
use larp_gpu::livetelemetry::{InputFamily, SdlTypes};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};
use larp_keymap::{
    ActionSpec, CANONICAL_ACTIONS, InputMode, ParsedKeymap, Patch, PromptProfile, SprintMode,
    slots_for_action,
};

use crate::modules::gameinput::controls_overlay::{
    self, action_short_label, active_binding_text, clip_ascii, effective_family, input_mode_label,
    profile_label, prompt_profile_setting_label, sanitize_ascii, sdl_notice_text,
    sprint_mode_label,
};
use crate::modules::gameinput::mnk::{self, KeymapAccess};

use super::{Pick, QUEUED, State, file, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
pub const CONTROLS_SHORTCUT: u32 = 0x200;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PAGE_COUNT: usize = 3;
const CONTROLS_PAGE: usize = 2;
const GRAPHICS_PAGES: [Page; 2] = [Page::Picture, Page::Untested];

/// Backend data source for the F10 Controls page (live Runtime state in
/// production; injectable in tests for zero-env-var deterministic verification).
#[derive(Clone, Default)]
pub(super) enum ControlsSource {
    #[default]
    Live,
    #[cfg(test)]
    Injected {
        store: Option<std::sync::Arc<mnk::KeymapStore>>,
        state_dir: Option<std::path::PathBuf>,
        active_family: InputFamily,
        sdl_types: SdlTypes,
    },
}

impl ControlsSource {
    fn access(&self) -> KeymapAccess {
        match self {
            Self::Live => mnk::keymap_access_for(
                mnk::active_store().map(|s| s.path()),
                larp_keymap::state_dir_from_env().as_deref(),
            ),
            #[cfg(test)]
            Self::Injected {
                store, state_dir, ..
            } => mnk::keymap_access_for(
                store.as_ref().map(|s| s.path()),
                state_dir.as_deref(),
            ),
        }
    }

    fn keymap(&self) -> Option<Arc<ParsedKeymap>> {
        match self {
            Self::Live => mnk::parsed_keymap(),
            #[cfg(test)]
            Self::Injected { store, .. } => store.as_ref().and_then(|s| s.parsed_snapshot()),
        }
    }

    fn active_family(&self) -> InputFamily {
        match self {
            Self::Live => controls_overlay::active_family(),
            #[cfg(test)]
            Self::Injected { active_family, .. } => *active_family,
        }
    }

    fn sdl_types(&self) -> SdlTypes {
        match self {
            Self::Live => controls_overlay::sdl_types(),
            #[cfg(test)]
            Self::Injected { sdl_types, .. } => *sdl_types,
        }
    }

    fn reload_after_write(&self) {
        match self {
            Self::Live => {
                if let Some(store) = mnk::active_store() {
                    let _ = store.reload_now();
                }
            }
            #[cfg(test)]
            Self::Injected { store, .. } => {
                if let Some(store) = store {
                    let _ = store.reload_now();
                }
            }
        }
    }
}

/// Live-editable Keymap settings on the F10 Controls page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlItem {
    InputMode,
    PromptProfile,
    ProfileIndicator,
    AimSensitivity,
    Sensitivity,
    InvertY,
    MenuMouse,
    SprintMode,
}

const CONTROL_ITEMS: [ControlItem; 8] = [
    ControlItem::InputMode,
    ControlItem::PromptProfile,
    ControlItem::ProfileIndicator,
    ControlItem::AimSensitivity,
    ControlItem::Sensitivity,
    ControlItem::InvertY,
    ControlItem::MenuMouse,
    ControlItem::SprintMode,
];

/// Draft value being edited on the F10 Controls page.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ControlDraft {
    InputMode(InputMode),
    PromptProfile(PromptProfile),
    Bool(bool),
    Float(f32),
    SprintMode(SprintMode),
}

/// Active edit session for a Controls page row; tracks whether the user
/// stepped away from the initial value so Confirm-without-change never
/// rewrites the player's `bindings.ini`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ControlsEdit {
    initial: ControlDraft,
    draft: ControlDraft,
    changed: bool,
}

#[derive(Clone, Copy)]
enum ControlRow {
    Setting(ControlItem),
    LookCamera,
    Action(&'static ActionSpec),
}

impl ControlItem {
    fn label(self) -> &'static str {
        match self {
            Self::InputMode => "Input Mode",
            Self::PromptProfile => "Prompt Profile",
            Self::ProfileIndicator => "Switch Notice",
            Self::AimSensitivity => "Mouse Look Sensitivity",
            Self::Sensitivity => "Wheel/Stick Sensitivity",
            Self::InvertY => "Invert Y",
            Self::MenuMouse => "Menu Mouse",
            Self::SprintMode => "Sprint Mode",
        }
    }

    fn ini_key(self) -> &'static str {
        match self {
            Self::InputMode => "InputMode",
            Self::PromptProfile => "PromptProfile",
            Self::ProfileIndicator => "ProfileIndicator",
            Self::AimSensitivity => "AimSensitivity",
            Self::Sensitivity => "Sensitivity",
            Self::InvertY => "InvertY",
            Self::MenuMouse => "MenuMouse",
            Self::SprintMode => "SprintMode",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Self::InputMode => "Choose which devices reach the title (Auto, Controller Only, or KB & Mouse Only).",
            Self::PromptProfile => "Follow the last device touched (Auto) or lock PlayStation, Xbox, or PC prompts.",
            Self::ProfileIndicator => "Show a 2-second bottom-right notice when the active Prompt Profile switches.",
            Self::AimSensitivity => "Native 1:1 mouse camera look speed (AimSensitivity in radians per count).",
            Self::Sensitivity => "Mouse speed for the weapon wheel and stick-emulated look (Sensitivity).",
            Self::InvertY => "Flip vertical mouse look for both native camera look and stick-emulated look.",
            Self::MenuMouse => "Point, click, and scroll on the title's menus and map with the mouse.",
            Self::SprintMode => "How the Sprint key triggers sprinting (Click, Hold, Tap, or Hold A).",
        }
    }

    fn current_draft(self, km: &ParsedKeymap) -> ControlDraft {
        match self {
            Self::InputMode => ControlDraft::InputMode(km.input_mode),
            Self::PromptProfile => ControlDraft::PromptProfile(km.prompt_profile),
            Self::ProfileIndicator => ControlDraft::Bool(km.profile_indicator),
            Self::AimSensitivity => ControlDraft::Float(
                crate::mouselook::normalize_aim_sensitivity(km.aim.sensitivity),
            ),
            Self::Sensitivity => ControlDraft::Float(km.sensitivity),
            Self::InvertY => ControlDraft::Bool(km.aim.invert_y),
            Self::MenuMouse => ControlDraft::Bool(km.aim.menus),
            Self::SprintMode => ControlDraft::SprintMode(km.sprint_mode),
        }
    }

    fn step(self, draft: ControlDraft, dir: i32) -> ControlDraft {
        match (self, draft) {
            (Self::InputMode, ControlDraft::InputMode(m)) => {
                const ALL: [InputMode; 3] = [InputMode::Auto, InputMode::Controller, InputMode::Kbm];
                let idx = ALL.iter().position(|&x| x == m).unwrap_or(0) as i32;
                let next = (idx + dir).rem_euclid(ALL.len() as i32) as usize;
                ControlDraft::InputMode(ALL[next])
            }
            (Self::PromptProfile, ControlDraft::PromptProfile(p)) => {
                const ALL: [PromptProfile; 4] = [
                    PromptProfile::Auto,
                    PromptProfile::PlayStation,
                    PromptProfile::Xbox,
                    PromptProfile::Pc,
                ];
                let idx = ALL.iter().position(|&x| x == p).unwrap_or(0) as i32;
                let next = (idx + dir).rem_euclid(ALL.len() as i32) as usize;
                ControlDraft::PromptProfile(ALL[next])
            }
            (Self::ProfileIndicator | Self::InvertY | Self::MenuMouse, ControlDraft::Bool(b)) => {
                ControlDraft::Bool(!b)
            }
            (Self::AimSensitivity, ControlDraft::Float(v)) => {
                ControlDraft::Float(step_aim_sensitivity(v, dir))
            }
            (Self::Sensitivity, ControlDraft::Float(v)) => {
                ControlDraft::Float(step_wheel_sensitivity(v, dir))
            }
            (Self::SprintMode, ControlDraft::SprintMode(m)) => {
                const ALL: [SprintMode; 4] = [
                    SprintMode::Click,
                    SprintMode::HoldLs,
                    SprintMode::TapA,
                    SprintMode::HoldA,
                ];
                let idx = ALL.iter().position(|&x| x == m).unwrap_or(0) as i32;
                let next = (idx + dir).rem_euclid(ALL.len() as i32) as usize;
                ControlDraft::SprintMode(ALL[next])
            }
            (_, other) => other,
        }
    }

    fn display(self, draft: ControlDraft) -> String {
        match (self, draft) {
            (Self::InputMode, ControlDraft::InputMode(m)) => input_mode_label(m).to_owned(),
            (Self::PromptProfile, ControlDraft::PromptProfile(p)) => {
                prompt_profile_setting_label(p).to_owned()
            }
            (Self::ProfileIndicator | Self::InvertY | Self::MenuMouse, ControlDraft::Bool(b)) => {
                if b { "On" } else { "Off" }.to_owned()
            }
            (Self::AimSensitivity, ControlDraft::Float(v)) => {
                let scale = v / crate::mouselook::DEFAULT_SENS;
                format!("{scale:.2}x ({})", format_decimal(v, 4))
            }
            (Self::Sensitivity, ControlDraft::Float(v)) => {
                let scale = v / 0.045;
                format!("{scale:.2}x ({})", format_decimal(v, 3))
            }
            (Self::SprintMode, ControlDraft::SprintMode(m)) => sprint_mode_label(m).to_owned(),
            _ => "-".to_owned(),
        }
    }

    fn ini_value(self, draft: ControlDraft) -> String {
        match (self, draft) {
            (Self::InputMode, ControlDraft::InputMode(m)) => m.as_str().to_owned(),
            (Self::PromptProfile, ControlDraft::PromptProfile(p)) => p.as_str().to_owned(),
            (Self::ProfileIndicator | Self::InvertY | Self::MenuMouse, ControlDraft::Bool(b)) => {
                if b { "on" } else { "off" }.to_owned()
            }
            (Self::AimSensitivity, ControlDraft::Float(v)) => format_decimal(v, 4),
            (Self::Sensitivity, ControlDraft::Float(v)) => format_decimal(v, 3),
            (Self::SprintMode, ControlDraft::SprintMode(m)) => m.as_str().to_owned(),
            _ => String::new(),
        }
    }
}

fn step_aim_sensitivity(cur: f32, dir: i32) -> f32 {
    let step = if dir >= 0 {
        if cur < 0.0030 - 1e-6 {
            0.0001
        } else if cur < 0.0100 - 1e-6 {
            0.0002
        } else if cur < 0.0250 - 1e-6 {
            0.0005
        } else {
            0.0025
        }
    } else if cur <= 0.0030 + 1e-6 {
        0.0001
    } else if cur <= 0.0100 + 1e-6 {
        0.0002
    } else if cur <= 0.0250 + 1e-6 {
        0.0005
    } else {
        0.0025
    };
    let next = (cur + step * (dir.signum() as f32)).clamp(0.0001, 0.0500);
    (next * 10_000.0).round() / 10_000.0
}

fn step_wheel_sensitivity(cur: f32, dir: i32) -> f32 {
    let next = (cur + 0.005 * (dir.signum() as f32)).clamp(0.005, 0.250);
    (next * 1000.0).round() / 1000.0
}

fn format_decimal(v: f32, places: usize) -> String {
    let format_at = |p: usize| -> String {
        let s = format!("{v:.p$}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed.is_empty() || trimmed == "-" {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let mut out = format_at(places);
    if v.is_finite() && v > 0.0 {
        let mut p = places;
        while out == "0" && p < 8 {
            p += 1;
            out = format_at(p);
        }
        if out == "0" {
            out = format!("{v}");
        }
    }
    out
}

fn controls_rows(effective: InputFamily, keymap: Option<&ParsedKeymap>) -> Vec<ControlRow> {
    let mut out = Vec::with_capacity(CONTROL_ITEMS.len() + CANONICAL_ACTIONS.len() + 1);
    for item in CONTROL_ITEMS {
        out.push(ControlRow::Setting(item));
    }
    out.push(ControlRow::LookCamera);
    for spec in CANONICAL_ACTIONS {
        if spec.optional {
            let show_optional = effective == InputFamily::Pc
                && keymap.is_some_and(|km| !slots_for_action(km, spec.output).is_empty());
            if !show_optional {
                continue;
            }
        }
        out.push(ControlRow::Action(spec));
    }
    out
}

fn readonly_hint(access: &KeymapAccess) -> Option<String> {
    match access {
        KeymapAccess::Writable(_) => None,
        KeymapAccess::ReadOnlyOverride(path) => Some(format!(
            "Read-only custom Keymap: edit {}",
            sanitize_ascii(&path.display().to_string())
        )),
        KeymapAccess::NoKeymap => {
            Some("Read-only: open the Control Deck to create your Keymap.".to_owned())
        }
    }
}

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// Page to return to when `F1` toggles back from the Controls page.
    return_page: Option<usize>,
    /// While a graphics value is being chosen: its index in the option's picks
    /// (0 the default).
    edit: Option<usize>,
    /// While a Controls page setting is being edited.
    controls_edit: Option<ControlsEdit>,
    /// Backend data source for the Controls page (`Live` in production).
    controls_source: ControlsSource,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing until all is let go.
    swallow: bool,
    /// A line for the next panel (a refused change or status confirmation).
    note: Option<String>,
}

/// Lock-free mirror of `State.menu.open` so the poll loop avoids taking `STATE` twice per poll.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Resets [`OPEN`] to `false`. Callers must hold [`state()`] while replacing or clearing `State`.
pub(super) fn reset_open_flag() {
    OPEN.store(false, Ordering::Release);
}

/// Whether the F10 settings menu is currently open (lock-free).
pub fn is_open() -> bool {
    OPEN.load(Ordering::Acquire)
}

/// The options of graphics page `page`, by index into the state's: not one given
/// at the launch alone.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    let Some(&kind) = GRAPHICS_PAGES.get(page) else {
        return Vec::new();
    };
    (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == kind && !s.opts[i].def.at_launch())
        .collect()
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// The menu's share of a poll of the input: `held`, the actions held now,
/// and whether anything at all is pressed. True if the title is to get no
/// input from this poll.
pub fn input(held: u32, anything: bool) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            controls_overlay::dismiss_for_f10();
            s.menu.open = true;
            OPEN.store(true, Ordering::Release);
            s.menu.swallow = false;
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if s.menu.swallow && anything {
            return true;
        }
        s.menu.swallow = false;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn close(s: &mut State) {
    s.menu.open = false;
    OPEN.store(false, Ordering::Release);
    s.menu.edit = None;
    s.menu.controls_edit = None;
    s.menu.return_page = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = true;
    overlay::hide();
}

fn keep_cursor_in_view(s: &mut State) {
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on(s: &mut State, act: u32) {
    s.menu.note = None;
    if act & CONTROLS_SHORTCUT != 0 {
        s.menu.edit = None;
        s.menu.controls_edit = None;
        if s.menu.page == CONTROLS_PAGE {
            s.menu.page = s.menu.return_page.take().unwrap_or(0);
        } else {
            s.menu.return_page = Some(s.menu.page);
            s.menu.page = CONTROLS_PAGE;
        }
        keep_cursor_in_view(s);
        return;
    }

    if s.menu.page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }

    let page = s.menu.page;
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));

    if let Some(e) = s.menu.edit {
        let Some(&o) = list.get(at) else {
            s.menu.edit = None;
            return;
        };
        let n = s.opts[o].def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
        s.menu.return_page = None;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
        s.menu.return_page = None;
    } else if act & BACK != 0 {
        close(s);
        return;
    } else if !list.is_empty() {
        let o = list[at];
        if act & UP != 0 {
            s.menu.cursor[page] = (at + list.len() - 1) % list.len();
        } else if act & DOWN != 0 {
            s.menu.cursor[page] = (at + 1) % list.len();
        } else if act & CONFIRM != 0 {
            match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => {
                    s.menu.note = Some(format!(
                        "Fixed by {var} in the environment: not changed here."
                    ))
                }
                None => s.menu.edit = Some(index(s.opts[o].wanted)),
            }
        }
    }
    keep_cursor_in_view(s);
}

fn act_on_controls(s: &mut State, act: u32) {
    let km = s.menu.controls_source.keymap();
    let default_km = ParsedKeymap::default();
    let effective_km: &ParsedKeymap = km.as_deref().unwrap_or(&default_km);
    let effective = effective_family(
        s.menu.controls_source.active_family(),
        effective_km.prompt_profile,
    );
    let rows = controls_rows(effective, km.as_deref());
    let at = s.menu.cursor[CONTROLS_PAGE].min(rows.len().saturating_sub(1));

    if let Some(mut edit) = s.menu.controls_edit {
        let Some(ControlRow::Setting(item)) = rows.get(at).copied() else {
            s.menu.controls_edit = None;
            return;
        };
        if act & (UP | LEFT) != 0 {
            edit.draft = item.step(edit.draft, -1);
            edit.changed = true;
            s.menu.controls_edit = Some(edit);
        } else if act & (DOWN | RIGHT) != 0 {
            edit.draft = item.step(edit.draft, 1);
            edit.changed = true;
            s.menu.controls_edit = Some(edit);
        } else if act & CONFIRM != 0 {
            s.menu.controls_edit = None;
            if edit.changed && edit.draft != edit.initial {
                save_control_setting(s, item, edit.draft);
            }
        } else if act & BACK != 0 {
            s.menu.controls_edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + rows.len() - 1) % rows.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + 1) % rows.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (CONTROLS_PAGE + PAGE_COUNT - 1) % PAGE_COUNT;
        s.menu.return_page = None;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (CONTROLS_PAGE + 1) % PAGE_COUNT;
        s.menu.return_page = None;
    } else if act & CONFIRM != 0 {
        match rows.get(at) {
            Some(ControlRow::Setting(item)) => {
                let access = s.menu.controls_source.access();
                match access {
                    KeymapAccess::Writable(_) => {
                        let draft = item.current_draft(effective_km);
                        s.menu.controls_edit = Some(ControlsEdit {
                            initial: draft,
                            draft,
                            changed: false,
                        });
                    }
                    other => {
                        s.menu.note = readonly_hint(&other);
                    }
                }
            }
            Some(ControlRow::LookCamera | ControlRow::Action(_)) => {
                s.menu.note = Some("Rebind PC keys in the Control Deck Controls tab.".to_owned());
            }
            None => {}
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    keep_cursor_in_view(s);
}

fn save_control_setting(s: &mut State, item: ControlItem, draft: ControlDraft) {
    let access = s.menu.controls_source.access();
    let KeymapAccess::Writable(path) = access else {
        s.menu.note = readonly_hint(&access);
        return;
    };
    let key = item.ini_key().to_owned();
    let value = item.ini_value(draft);
    match larp_keymap::patch_file_locked(
        &path,
        &[Patch::Setting {
            key: key.clone(),
            value: value.clone(),
        }],
    ) {
        Ok(_) => {
            s.menu.controls_source.reload_after_write();
            s.menu.note = Some(format!("Saved {key} = {value} (live)."));
            tracing::info!(file = %path.display(), key, value, "settings controls: updated keymap live");
        }
        Err(err) => {
            let clean = sanitize_ascii(&err);
            s.menu.note = Some(format!("Could not save {key}: {clean}"));
            tracing::warn!(file = %path.display(), key, error = %err, "settings controls: keymap write failed");
        }
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now {
                "at once, by the layer"
            } else {
                "at the title's frame reset, which the layer asks for"
            }
            .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now {
                "at once"
            } else {
                "at once, by the title's frame reset"
            }
            .to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

/// Words of `text` in lines of at most `width` characters.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span {
        column,
        text: text.into(),
        tone,
    }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

fn footer_hints(effective: InputFamily, editing: bool) -> &'static str {
    match (effective, editing) {
        (InputFamily::PlayStation, true) => {
            "Left/Right choose   Cross/Enter set   Circle/Esc cancel"
        }
        (InputFamily::PlayStation, false) => {
            "Up/Down move  L1/R1 page  Cross/Enter edit  Circle/Esc close  F10 hide"
        }
        (InputFamily::Xbox, true) => "Left/Right choose   A/Enter set   B/Esc cancel",
        (InputFamily::Xbox, false) => {
            "Up/Down move  LB/RB page  A/Enter edit  B/Esc close  F10 hide"
        }
        (InputFamily::Pc, true) => "Left/Right choose   Enter set   Esc cancel",
        (InputFamily::Pc, false) => {
            "Up/Down move  Left/Right page  Enter edit  Esc close  F10 hide"
        }
    }
}

fn build_title_row(page: usize) -> Row {
    let mut title = vec![span(1, "Settings", Tone::Heading)];
    let mut column = 34;
    for (i, name) in ["Picture", "Untested", "Controls"].iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 2;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

fn build_controls_panel(s: &State) -> Panel {
    let km = s.menu.controls_source.keymap();
    let default_km = ParsedKeymap::default();
    let effective_km: &ParsedKeymap = km.as_deref().unwrap_or(&default_km);
    let effective = effective_family(
        s.menu.controls_source.active_family(),
        effective_km.prompt_profile,
    );
    let access = s.menu.controls_source.access();
    let is_writable = matches!(access, KeymapAccess::Writable(_));
    let sdl = s.menu.controls_source.sdl_types();
    let list = controls_rows(effective, km.as_deref());
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];

    let mut rows = Vec::new();
    rows.push(build_title_row(CONTROLS_PAGE));

    let subtitle = format!(
        "Profile: {}   Mode: {}",
        profile_label(effective),
        input_mode_label(effective_km.input_mode)
    );
    rows.push(row(
        Band::Plain,
        vec![
            span(1, clip_ascii(&subtitle, (WHEN_AT - 2) as usize), Tone::Dim),
            span(
                WHEN_AT + 6,
                format!("{}/{}", at + 1, list.len().max(1)),
                Tone::Dim,
            ),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(entry) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = Vec::new();
        match entry {
            ControlRow::Setting(item) => {
                spans.push(span(LABEL_AT, item.label(), label_tone));
                let draft = if selected {
                    s.menu
                        .controls_edit
                        .map(|e| e.draft)
                        .unwrap_or_else(|| item.current_draft(effective_km))
                } else {
                    item.current_draft(effective_km)
                };
                let val_str = if selected && s.menu.controls_edit.is_some() {
                    format!("< {} >", item.display(draft))
                } else {
                    item.display(draft)
                };
                let val_tone = if is_writable { Tone::Value } else { Tone::Fixed };
                spans.push(span(VALUE_AT, clip_ascii(&val_str, 24), val_tone));
                if is_writable {
                    spans.push(span(WHEN_AT, "now", Tone::Now));
                } else {
                    spans.push(span(WHEN_AT, "[Read-only]", Tone::Fixed));
                }
            }
            ControlRow::LookCamera => {
                let active = match effective {
                    InputFamily::PlayStation => "R Stick",
                    InputFamily::Xbox => "RS",
                    InputFamily::Pc => "Mouse",
                };
                spans.push(span(LABEL_AT, "Look / Camera", label_tone));
                spans.push(span(VALUE_AT, active, Tone::Value));
                spans.push(span(WHEN_AT, "Xbox: RS", Tone::Dim));
            }
            ControlRow::Action(spec) => {
                let active = active_binding_text(spec, effective, km.as_deref());
                spans.push(span(LABEL_AT, action_short_label(spec.output), label_tone));
                spans.push(span(VALUE_AT, clip_ascii(&active, 24), Tone::Value));
                let xbox_ref = format!("Xbox: {}", spec.xbox_prompt);
                spans.push(span(WHEN_AT, clip_ascii(&xbox_ref, 15), Tone::Dim));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }

    rows.push(rule());
    let about_text = match list.get(at) {
        Some(ControlRow::Setting(item)) => item.about().to_owned(),
        Some(ControlRow::LookCamera) => {
            "Camera look: mouse in PC mode, right stick on controllers.".to_owned()
        }
        Some(ControlRow::Action(spec)) => format!(
            "Game prompt: Xbox {}. Active control: {} (rebind PC keys in Control Deck).",
            spec.xbox_prompt,
            active_binding_text(spec, effective, km.as_deref())
        ),
        None => String::new(),
    };
    let mut about = wrap(&sanitize_ascii(&about_text), (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let (effect_text, effect_tone) = match readonly_hint(&access) {
        Some(hint) => (hint, Tone::Fixed),
        None => (
            "Takes effect at once (written safely to per-user bindings.ini).".to_owned(),
            Tone::Now,
        ),
    };
    let mut effect = wrap(&sanitize_ascii(&effect_text), (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }

    let (status_line, status_tone) = if let Some(ref note) = s.menu.note {
        (clip_ascii(note, (COLUMNS - 2) as usize), Tone::Later)
    } else if let Some(sdl_warn) = sdl_notice_text(sdl) {
        (clip_ascii(sdl_warn, (COLUMNS - 2) as usize), Tone::Fixed)
    } else {
        (
            "F1 toggles between Controls and previous Settings page.".to_owned(),
            Tone::Dim,
        )
    };
    rows.push(row(Band::Plain, vec![span(1, status_line, status_tone)]));
    rows.push(rule());
    rows.push(row(
        Band::Plain,
        vec![span(
            1,
            footer_hints(effective, s.menu.controls_edit.is_some()),
            Tone::Dim,
        )],
    ));

    Panel {
        columns: COLUMNS,
        rows,
    }
}

/// Builds the panel for the F10 settings menu as it stands.
fn build_panel(s: &State) -> Panel {
    if s.menu.page == CONTROLS_PAGE {
        return build_controls_panel(s);
    }
    let page = s.menu.page;
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let km = s.menu.controls_source.keymap().unwrap_or_default();
    let effective = effective_family(s.menu.controls_source.active_family(), km.prompt_profile);
    let mut rows = Vec::new();
    rows.push(build_title_row(page));
    let about_page = match GRAPHICS_PAGES[page] {
        Page::Picture => "Read in the title's code.",
        Page::Untested => "Read by the title; their effect on this host is not known.",
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(
                WHEN_AT + 6,
                format!("{}/{}", if list.is_empty() { 0 } else { at + 1 }, list.len()),
                Tone::Dim,
            ),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                String::new(),
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    rows.push(row(
        Band::Plain,
        vec![span(
            1,
            footer_hints(effective, s.menu.edit.is_some()),
            Tone::Dim,
        )],
    ));
    Panel {
        columns: COLUMNS,
        rows,
    }
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    overlay::show(build_panel(s));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use larp_gpu::livetelemetry::{InputFamily, SdlTypes};
    use larp_gpu::overlay::is_printable_ascii;
    use larp_keymap::{InputMode, PromptProfile, SprintMode};

    use crate::modules::gameinput::mnk::KeymapStore;

    static MENU_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = MENU_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "nohitch-f10-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn panel_text(panel: &Panel) -> String {
        panel
            .rows
            .iter()
            .flat_map(|r| r.spans.iter().map(|s| s.text.as_str()))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    fn test_state(source: ControlsSource) -> State {
        let mut s = State {
            path: PathBuf::from("settings-test.ini"),
            file: file::File::parse(""),
            opts: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        s.menu.open = true;
        s.menu.controls_source = source;
        s
    }

    #[test]
    fn f10_f1_shortcut_jumps_to_controls_page_and_returns_to_previous_page() {
        let mut s = test_state(ControlsSource::Injected {
            store: None,
            state_dir: None,
            active_family: InputFamily::PlayStation,
            sdl_types: SdlTypes::Ok,
        });
        // Start on page 1 (Untested), press F1 shortcut -> Controls page (2).
        s.menu.page = 1;
        act_on(&mut s, CONTROLS_SHORTCUT);
        assert_eq!(s.menu.page, CONTROLS_PAGE);

        // Press F1 shortcut again -> returns to page 1 (Untested).
        act_on(&mut s, CONTROLS_SHORTCUT);
        assert_eq!(s.menu.page, 1);

        // Navigating with NEXT_PAGE cycles through Picture -> Untested -> Controls -> Picture.
        s.menu.page = 0;
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, 1);
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, CONTROLS_PAGE);
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, 0);
    }

    #[test]
    fn f10_controls_page_writes_all_eight_settings_preserving_comments_and_reloads_live() {
        let dir = TempDir::new("writable");
        let path = dir.0.join("bindings.ini");
        let initial = "\
# Player personal comment -- keep intact
MenuMouse = on # inline menu comment
Sensitivity = 0.045
AimSensitivity = 0.0015
InvertY = off
SprintMode = click
InputMode = auto
PromptProfile = auto
ProfileIndicator = on
MoveUp = W
A = Enter, Space
";
        fs::write(&path, initial).unwrap();
        let store = Arc::new(KeymapStore::new(path.clone()));
        assert_eq!(
            store.reload_now(),
            crate::modules::gameinput::mnk::ReloadStatus::Loaded
        );

        let mut s = test_state(ControlsSource::Injected {
            store: Some(Arc::clone(&store)),
            state_dir: Some(dir.0.clone()),
            active_family: InputFamily::Pc,
            sdl_types: SdlTypes::Ok,
        });
        s.menu.page = CONTROLS_PAGE;

        // 0: InputMode Auto -> Controller Only
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert_eq!(store.input_mode(), InputMode::Controller);

        // 1: PromptProfile Auto -> PlayStation
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert_eq!(store.prompt_profile(), PromptProfile::PlayStation);

        // 2: Switch Notice (ProfileIndicator) On -> Off
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert!(!store.profile_indicator());

        // 3: Mouse Look Sensitivity (AimSensitivity) 0.0015 -> 0.0016
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert!((store.aim_sensitivity() - 0.0016).abs() < 1e-6);

        // 4: Wheel/Stick Sensitivity (Sensitivity) 0.045 -> 0.050
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert!((store.sensitivity() - 0.050).abs() < 1e-5);

        // 5: Invert Y Off -> On
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert!(store.invert_y());

        // 6: Menu Mouse On -> Off
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert!(!store.menu_mouse());

        // 7: Sprint Mode click -> hold
        act_on(&mut s, DOWN);
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert_eq!(
            store.parsed_snapshot().unwrap().sprint_mode,
            SprintMode::HoldLs
        );

        // Verify comments and untouched bindings survived intact on disk.
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# Player personal comment -- keep intact"), "{saved}");
        assert!(saved.contains("# inline menu comment"), "{saved}");
        assert!(saved.contains("MoveUp = W"), "{saved}");
        assert!(saved.contains("A = Enter, Space"), "{saved}");
    }

    #[test]
    fn f10_controls_page_enforces_readonly_on_custom_override_and_missing_keymap() {
        let state_dir = TempDir::new("ro-state");
        let custom_dir = TempDir::new("ro-custom");
        let custom_path = custom_dir.0.join("bindings.ini");
        let original = "# Custom player file\nInputMode = auto\nInvertY = off\n";
        fs::write(&custom_path, original).unwrap();
        let store = Arc::new(KeymapStore::new(custom_path.clone()));
        assert_eq!(
            store.reload_now(),
            crate::modules::gameinput::mnk::ReloadStatus::Loaded
        );

        let mut s = test_state(ControlsSource::Injected {
            store: Some(Arc::clone(&store)),
            state_dir: Some(state_dir.0.clone()),
            active_family: InputFamily::Xbox,
            sdl_types: SdlTypes::Ok,
        });
        s.menu.page = CONTROLS_PAGE;
        let panel = build_panel(&s);
        assert!(is_printable_ascii(&panel));
        let text = panel_text(&panel);
        assert!(
            text.contains("[Read-only]"),
            "override must show [Read-only]: {text}"
        );
        assert!(
            text.contains("edit "),
            "override must explain where to edit: {text}"
        );

        // Trying to edit and confirm must NOT write or mutate the file.
        act_on(&mut s, CONFIRM);
        act_on(&mut s, RIGHT);
        act_on(&mut s, CONFIRM);
        assert_eq!(fs::read_to_string(&custom_path).unwrap(), original);
        assert_eq!(store.input_mode(), InputMode::Auto);

        // Missing per-user Keymap also displays [Read-only] with Control Deck hint.
        let mut s_missing = test_state(ControlsSource::Injected {
            store: None,
            state_dir: Some(state_dir.0.clone()),
            active_family: InputFamily::Pc,
            sdl_types: SdlTypes::Ok,
        });
        s_missing.menu.page = CONTROLS_PAGE;
        let panel_missing = build_panel(&s_missing);
        assert!(is_printable_ascii(&panel_missing));
        let missing_text = panel_text(&panel_missing);
        assert!(missing_text.contains("[Read-only]"), "{missing_text}");
        assert!(missing_text.contains("Control Deck"), "{missing_text}");
        act_on(&mut s_missing, CONFIRM);
        assert!(!state_dir.0.join("bindings.ini").exists());
    }

    #[test]
    fn f10_controls_page_shows_sdl_notices_and_dynamic_profile_hints_in_pure_ascii() {
        for (family, expected_hint) in [
            (InputFamily::PlayStation, "Cross/Enter"),
            (InputFamily::Xbox, "A/Enter"),
            (InputFamily::Pc, "Enter"),
        ] {
            for sdl in [SdlTypes::Ok, SdlTypes::Missing, SdlTypes::Old] {
                let mut s = test_state(ControlsSource::Injected {
                    store: None,
                    state_dir: None,
                    active_family: family,
                    sdl_types: sdl,
                });
                s.menu.page = CONTROLS_PAGE;
                let panel = build_panel(&s);
                assert!(
                    is_printable_ascii(&panel),
                    "F10 panel must be 100% printable ASCII for {family:?}/{sdl:?}"
                );
                let text = panel_text(&panel);
                assert!(
                    text.contains(expected_hint),
                    "missing dynamic hint {expected_hint} in: {text}"
                );
                match sdl {
                    SdlTypes::Ok => assert!(!text.contains("SDL3.dll")),
                    SdlTypes::Missing => assert!(text.contains("SDL3.dll missing"), "{text}"),
                    SdlTypes::Old => assert!(text.contains("SDL3.dll too old"), "{text}"),
                }
            }
        }
    }

    #[test]
    fn f10_controls_page_confirm_without_change_preserves_file_verbatim() {
        let dir = TempDir::new("confirm-noop");
        let path = dir.0.join("bindings.ini");
        let initial = "\
# Keep exact custom precision
Sensitivity = 0.0456
AimSensitivity = 0.00155
MoveUp = W
";
        fs::write(&path, initial).unwrap();
        let store = Arc::new(KeymapStore::new(path.clone()));
        assert_eq!(
            store.reload_now(),
            crate::modules::gameinput::mnk::ReloadStatus::Loaded
        );

        let mut s = test_state(ControlsSource::Injected {
            store: Some(Arc::clone(&store)),
            state_dir: Some(dir.0.clone()),
            active_family: InputFamily::Pc,
            sdl_types: SdlTypes::Ok,
        });
        s.menu.page = CONTROLS_PAGE;
        // Navigate to row 3 (AimSensitivity) and Confirm-Confirm without moving left/right.
        s.menu.cursor[CONTROLS_PAGE] = 3;
        act_on(&mut s, CONFIRM);
        act_on(&mut s, CONFIRM);
        assert_eq!(fs::read_to_string(&path).unwrap(), initial);
        assert_eq!(s.menu.note, None);

        // Navigate to row 4 (Sensitivity = 0.0456) and Confirm-Confirm without moving left/right.
        s.menu.cursor[CONTROLS_PAGE] = 4;
        act_on(&mut s, CONFIRM);
        act_on(&mut s, CONFIRM);
        assert_eq!(fs::read_to_string(&path).unwrap(), initial);
        assert_eq!(s.menu.note, None);
    }

    #[test]
    fn f10_format_decimal_never_rounds_tiny_positive_values_to_zero() {
        let sens_str = format_decimal(0.0004, 3);
        assert_ne!(sens_str, "0", "0.0004 must not round to 0");
        let parsed_sens = larp_keymap::parse_keymap(&format!("Sensitivity = {sens_str}\n"))
            .expect("formatted tiny Sensitivity must remain parseable");
        assert!(parsed_sens.sensitivity > 0.0);

        let aim_str = format_decimal(0.00004, 4);
        assert_ne!(aim_str, "0", "0.00004 must not round to 0");
        let parsed_aim = larp_keymap::parse_keymap(&format!("AimSensitivity = {aim_str}\n"))
            .expect("formatted tiny AimSensitivity must remain parseable");
        assert!(parsed_aim.aim.sensitivity.unwrap() > 0.0);

        let item_sens = ControlItem::Sensitivity.ini_value(ControlDraft::Float(0.0004));
        assert_ne!(item_sens, "0");
        assert!(larp_keymap::parse_keymap(&format!("Sensitivity = {item_sens}\n")).is_ok());

        let item_aim = ControlItem::AimSensitivity.ini_value(ControlDraft::Float(0.00004));
        assert_ne!(item_aim, "0");
        assert!(larp_keymap::parse_keymap(&format!("AimSensitivity = {item_aim}\n")).is_ok());
    }

    #[test]
    fn settings_is_open_reads_atomically_without_relocking_state() {
        let _test_lock = crate::mouselook::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _state_guard = state();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let open = is_open();
            let _ = tx.send(open);
        });
        let result = rx.recv_timeout(Duration::from_millis(150));
        drop(_state_guard);
        let _ = handle.join();
        assert!(result.is_ok(), "settings::is_open() must not acquire the settings mutex");
    }
}
