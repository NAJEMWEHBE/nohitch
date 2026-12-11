//! In-game Quick Controls Overlay (F1 peek card), 2-second bottom-right
//! Prompt Profile switch notice (`Place::Notice`), and F1/F10 precedence
//! coordination.
//!
//! All rendered text is strictly printable English ASCII (`0x20..=0x7E`),
//! matching `larp_gpu::overlay`'s bitmap font.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU8, Ordering};

use larp_gpu::livetelemetry::{InputFamily, SdlTypes};
use larp_gpu::overlay::{Band, Panel, Row, Span, Tone};
use larp_keymap::{
    ActionGroup, ActionSpec, CANONICAL_ACTIONS, InputMode, ParsedKeymap, PromptProfile,
    SprintMode, format_key_token, slots_for_action,
};

/// Duration of the bottom-right Prompt Profile switch notice (2 seconds in microseconds).
pub(crate) const NOTICE_DURATION_US: u64 = 2_000_000;

/// Virtual-key code for `F1` (`VK_F1`).
pub(crate) const VK_F1: u8 = 0x70;

static ACTIVE_FAMILY: AtomicU8 = AtomicU8::new(0);
static SDL_TYPES_STATE: AtomicU8 = AtomicU8::new(0);

fn family_to_u8(family: InputFamily) -> u8 {
    match family {
        InputFamily::Pc => 0,
        InputFamily::Xbox => 1,
        InputFamily::PlayStation => 2,
    }
}

fn family_from_u8(raw: u8) -> InputFamily {
    match raw {
        1 => InputFamily::Xbox,
        2 => InputFamily::PlayStation,
        _ => InputFamily::Pc,
    }
}

fn sdl_to_u8(sdl: SdlTypes) -> u8 {
    match sdl {
        SdlTypes::Ok => 0,
        SdlTypes::Missing => 1,
        SdlTypes::Old => 2,
    }
}

fn sdl_from_u8(raw: u8) -> SdlTypes {
    match raw {
        1 => SdlTypes::Missing,
        2 => SdlTypes::Old,
        _ => SdlTypes::Ok,
    }
}

/// Publishes the live detected device family and SDL3 type status from the poll thread.
pub(crate) fn set_live_input(family: InputFamily, sdl: SdlTypes) {
    ACTIVE_FAMILY.store(family_to_u8(family), Ordering::Relaxed);
    SDL_TYPES_STATE.store(sdl_to_u8(sdl), Ordering::Relaxed);
}

/// Last device family detected by `tracker::Tracker`.
pub(crate) fn active_family() -> InputFamily {
    family_from_u8(ACTIVE_FAMILY.load(Ordering::Relaxed))
}

/// Current `SDL3.dll` pad-type availability status.
pub(crate) fn sdl_types() -> SdlTypes {
    sdl_from_u8(SDL_TYPES_STATE.load(Ordering::Relaxed))
}

/// Computes the effective Prompt Profile family from the detected family and
/// any player-selected `PromptProfile` override.
pub(crate) fn effective_family(
    active: InputFamily,
    override_profile: PromptProfile,
) -> InputFamily {
    match override_profile {
        PromptProfile::Auto => active,
        PromptProfile::PlayStation => InputFamily::PlayStation,
        PromptProfile::Xbox => InputFamily::Xbox,
        PromptProfile::Pc => InputFamily::Pc,
    }
}

/// Action returned by [`ProfileNotice::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeAction {
    None,
    Show(InputFamily),
    Hide,
}

/// Pure, fake-clock-testable state machine for the 2-second bottom-right
/// Prompt Profile switch notice.
#[derive(Debug, Default)]
pub(crate) struct ProfileNotice {
    last: Option<InputFamily>,
    shown_until: Option<u64>,
}

impl ProfileNotice {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Advances the 2-second switch notice state machine.
    /// - The first observation sets the initial baseline without flashing at boot.
    /// - Subsequent switches show the notice for [`NOTICE_DURATION_US`] when `enabled` is true,
    ///   resetting the deadline on every newer switch.
    /// - Turning `enabled` off immediately hides any visible notice and suppresses future ones.
    pub(crate) fn step(
        &mut self,
        now_us: u64,
        effective: InputFamily,
        enabled: bool,
    ) -> NoticeAction {
        let Some(prev) = self.last else {
            self.last = Some(effective);
            return NoticeAction::None;
        };
        if !enabled {
            self.last = Some(effective);
            return if self.shown_until.take().is_some() {
                NoticeAction::Hide
            } else {
                NoticeAction::None
            };
        }
        if effective != prev {
            self.last = Some(effective);
            self.shown_until = Some(now_us.saturating_add(NOTICE_DURATION_US));
            return NoticeAction::Show(effective);
        }
        if let Some(until) = self.shown_until
            && now_us >= until
        {
            self.shown_until = None;
            return NoticeAction::Hide;
        }
        NoticeAction::None
    }
}

/// Short ASCII display name for an effective Prompt Profile.
pub(crate) fn profile_label(family: InputFamily) -> &'static str {
    match family {
        InputFamily::PlayStation => "PlayStation",
        InputFamily::Xbox => "Xbox",
        InputFamily::Pc => "PC KB+M",
    }
}

/// Display name for a `PromptProfile` setting value.
pub(crate) fn prompt_profile_setting_label(profile: PromptProfile) -> &'static str {
    match profile {
        PromptProfile::Auto => "Auto",
        PromptProfile::PlayStation => "PlayStation",
        PromptProfile::Xbox => "Xbox",
        PromptProfile::Pc => "PC KB+M",
    }
}

/// Display name for an `InputMode` setting value.
pub(crate) fn input_mode_label(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Auto => "Auto",
        InputMode::Controller => "Controller Only",
        InputMode::Kbm => "KB & Mouse Only",
    }
}

/// Display name for a `SprintMode` setting value.
pub(crate) fn sprint_mode_label(mode: SprintMode) -> &'static str {
    match mode {
        SprintMode::Click => "Click",
        SprintMode::HoldLs => "Hold",
        SprintMode::TapA => "Tap",
        SprintMode::HoldA => "Hold A",
    }
}

/// Plain-English ASCII notice when `SDL3.dll` is missing or too old for pad-type detection.
pub(crate) fn sdl_notice_text(sdl: SdlTypes) -> Option<&'static str> {
    match sdl {
        SdlTypes::Ok => None,
        SdlTypes::Missing => {
            Some("SDL3.dll missing: pads use Xbox layout (install SDL3.dll for PlayStation).")
        }
        SdlTypes::Old => {
            Some("SDL3.dll too old for pad types: pads use Xbox layout (update SDL3.dll).")
        }
    }
}

/// Builds the subtle bottom-right notice panel (`Place::Notice`).
pub(crate) fn build_notice_panel(family: InputFamily) -> Panel {
    let label = profile_label(family);
    Panel {
        columns: 24,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span {
                        column: 0,
                        text: "Controls: ".to_owned(),
                        tone: Tone::Dim,
                    },
                    Span {
                        column: 10,
                        text: label.to_owned(),
                        tone: Tone::Value,
                    },
                ],
            },
            Row {
                band: Band::Plain,
                spans: vec![Span {
                    column: 0,
                    text: "F1 Quick Controls".to_owned(),
                    tone: Tone::Dim,
                }],
            },
        ],
    }
}

/// Lightweight atomic signature of the live card inputs.
pub(crate) type CardSignature = (InputFamily, PromptProfile, InputMode, SdlTypes, u64);

/// Lock-free atomic signature of the live Quick Controls card state.
pub(crate) fn live_signature() -> CardSignature {
    let profile_setting = super::mnk::prompt_profile();
    (
        effective_family(active_family(), profile_setting),
        profile_setting,
        super::mnk::input_mode(),
        sdl_types(),
        super::mnk::keymap_revision(),
    )
}

/// Snapshot of live state needed to render the F1 Quick Controls card.
#[derive(Clone, Debug)]
pub(crate) struct CardContext {
    pub(crate) effective: InputFamily,
    pub(crate) profile_setting: PromptProfile,
    pub(crate) input_mode: InputMode,
    pub(crate) sdl_types: SdlTypes,
    pub(crate) keymap: Option<Arc<ParsedKeymap>>,
    pub(crate) keymap_revision: u64,
    pub(crate) hud_keys: larp_gpu::overlay::hud::Keys,
}

impl CardContext {
    pub(crate) fn live() -> Self {
        let profile_setting = super::mnk::prompt_profile();
        Self {
            effective: effective_family(active_family(), profile_setting),
            profile_setting,
            input_mode: super::mnk::input_mode(),
            sdl_types: sdl_types(),
            keymap: super::mnk::parsed_keymap(),
            keymap_revision: super::mnk::keymap_revision(),
            hud_keys: larp_gpu::overlay::hud::keys(),
        }
    }

    pub(crate) fn signature(&self) -> CardSignature {
        (
            self.effective,
            self.profile_setting,
            self.input_mode,
            self.sdl_types,
            self.keymap_revision,
        )
    }
}

/// Action returned by [`QuickControlsCard::step`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CardAction {
    None,
    Show(Panel),
    Hide,
}

/// Pure state machine governing the F1 Quick Controls peek card and F1/F10 precedence.
#[derive(Debug, Default)]
pub(crate) struct QuickControlsCard {
    open: bool,
    held: bool,
    last_signature: Option<(InputFamily, PromptProfile, InputMode, SdlTypes, u64)>,
}

impl QuickControlsCard {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn on_f10_opened(&mut self) {
        self.open = false;
        self.last_signature = None;
    }

    /// Processes one poll of `F1` against F10's state, invoking `build_ctx` ONLY
    /// when the card opens or refreshes due to a changed signature.
    /// Returns `(overlay_action, send_controls_shortcut_to_f10)`.
    pub(crate) fn step_with(
        &mut self,
        f1_held: bool,
        f10_open: bool,
        f10_toggle_pressed: bool,
        sig: CardSignature,
        build_ctx: impl FnOnce() -> CardContext,
    ) -> (CardAction, bool) {
        let f1_pressed = f1_held && !self.held;
        self.held = f1_held;

        if f10_open {
            self.open = false;
            self.last_signature = None;
            return (CardAction::None, f1_pressed);
        }
        if f10_toggle_pressed {
            self.open = false;
            self.last_signature = None;
            return (CardAction::None, false);
        }
        if f1_pressed {
            self.open = !self.open;
            if self.open {
                let ctx = build_ctx();
                self.last_signature = Some(ctx.signature());
                return (CardAction::Show(build_quick_controls_panel(&ctx)), false);
            }
            self.last_signature = None;
            return (CardAction::Hide, false);
        }
        if self.open && self.last_signature != Some(sig) {
            let ctx = build_ctx();
            self.last_signature = Some(ctx.signature());
            return (CardAction::Show(build_quick_controls_panel(&ctx)), false);
        }
        (CardAction::None, false)
    }

    /// Processes one poll of `F1` against F10's state using a pre-built context.
    #[cfg(test)]
    pub(crate) fn step(
        &mut self,
        f1_held: bool,
        f10_open: bool,
        f10_toggle_pressed: bool,
        ctx: &CardContext,
    ) -> (CardAction, bool) {
        self.step_with(f1_held, f10_open, f10_toggle_pressed, ctx.signature(), || {
            ctx.clone()
        })
    }
}

static QUICK_CARD: Mutex<QuickControlsCard> = Mutex::new(QuickControlsCard {
    open: false,
    held: false,
    last_signature: None,
});

/// Called by `settings::menu` whenever F10 opens so the F1 card immediately
/// yields `Place::Middle` and will not restore when F10 closes.
pub(crate) fn dismiss_for_f10() {
    QUICK_CARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .on_f10_opened();
}

/// Processes `F1` on the global quick-controls card using live state, avoiding any
/// `KeymapStore` snapshot lookup unless the card is opening or its atomic signature changed.
pub(crate) fn handle_f1_poll_live(
    f1_held: bool,
    f10_open: bool,
    f10_toggle_pressed: bool,
) -> bool {
    let sig = live_signature();
    let (action, shortcut) = QUICK_CARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .step_with(f1_held, f10_open, f10_toggle_pressed, sig, CardContext::live);
    match action {
        CardAction::Show(panel) => larp_gpu::overlay::show(panel),
        CardAction::Hide => larp_gpu::overlay::hide(),
        CardAction::None => {}
    }
    shortcut
}

#[cfg(test)]
pub(crate) fn reset_quick_card_for_test() {
    let mut card = QUICK_CARD.lock().unwrap_or_else(|e| e.into_inner());
    *card = QuickControlsCard::new();
}

/// Fallback keyboard binding label when no Keymap file is loaded.
fn fallback_binding_for(output: &str) -> &'static str {
    match output {
        "MoveUp" => "W",
        "MoveDown" => "S",
        "MoveLeft" => "A",
        "MoveRight" => "D",
        "LookUp" => "I",
        "LookDown" => "K",
        "LookLeft" => "J",
        "LookRight" => "L",
        "LT" => "Z",
        "RT" => "C",
        "A" => "Enter",
        "B" => "Bksp",
        "X" => "X",
        "Y" => "Y",
        "LB" => "Q",
        "RB" => "E",
        "LS" | "Sprint" => "F",
        "RS" => "H",
        "Menu" => "Esc",
        "View" => "Tab",
        "DpadUp" => "Up",
        "DpadDown" => "Down",
        "DpadLeft" => "Left",
        "DpadRight" => "Right",
        _ => "-",
    }
}

/// Formats the active binding label for `spec` under `family` and live `keymap`.
pub(crate) fn active_binding_text(
    spec: &ActionSpec,
    family: InputFamily,
    keymap: Option<&ParsedKeymap>,
) -> String {
    match family {
        InputFamily::PlayStation => spec.ps_ascii.to_owned(),
        InputFamily::Xbox => spec.xbox_prompt.to_owned(),
        InputFamily::Pc => match keymap {
            Some(km) => format_pc_bindings(slots_for_action(km, spec.output)),
            None => fallback_binding_for(spec.output).to_owned(),
        },
    }
}

enum HalfEntry {
    Group(&'static str),
    Action {
        label: &'static str,
        xbox: &'static str,
        active: String,
    },
    Blank,
}

fn push_group(
    out: &mut Vec<HalfEntry>,
    title: &'static str,
    group: ActionGroup,
    ctx: &CardContext,
) {
    out.push(HalfEntry::Group(title));
    if group == ActionGroup::Camera {
        let active = match ctx.effective {
            InputFamily::PlayStation => "R Stick".to_owned(),
            InputFamily::Xbox => "RS".to_owned(),
            InputFamily::Pc => "Mouse".to_owned(),
        };
        out.push(HalfEntry::Action {
            label: "Look / Cam",
            xbox: "RS",
            active,
        });
    }
    for spec in CANONICAL_ACTIONS.iter().filter(|a| a.group == group) {
        if spec.optional {
            let show_optional = ctx.effective == InputFamily::Pc
                && ctx
                    .keymap
                    .as_ref()
                    .is_some_and(|km| !slots_for_action(km, spec.output).is_empty());
            if !show_optional {
                continue;
            }
        }
        out.push(HalfEntry::Action {
            label: action_short_label(spec.output),
            xbox: spec.xbox_prompt,
            active: active_binding_text(spec, ctx.effective, ctx.keymap.as_deref()),
        });
    }
}

/// Builds the read-only F1 Quick Controls Overlay card (`Place::Middle`).
pub(crate) fn build_quick_controls_panel(ctx: &CardContext) -> Panel {
    const COLUMNS: u16 = 80;
    let mut rows = Vec::new();

    let mode_tag = if ctx.profile_setting == PromptProfile::Auto {
        "Auto"
    } else {
        "Locked"
    };
    let badge = format!("[{}]", profile_label(ctx.effective));
    let badge_col = 52u16;
    let tag_col = badge_col + badge.len() as u16 + 1;
    rows.push(Row {
        band: Band::Title,
        spans: vec![
            Span {
                column: 1,
                text: "Quick Controls".to_owned(),
                tone: Tone::Heading,
            },
            Span {
                column: badge_col,
                text: badge,
                tone: Tone::Value,
            },
            Span {
                column: tag_col,
                text: format!("({mode_tag})"),
                tone: Tone::Dim,
            },
        ],
    });

    let km_note = if ctx.effective == InputFamily::Pc && ctx.keymap.is_none() {
        "Fallback keys (no Keymap)"
    } else {
        "Peek only: gameplay stays live"
    };
    rows.push(Row {
        band: Band::Plain,
        spans: vec![
            Span {
                column: 1,
                text: format!("Input Mode: {}", input_mode_label(ctx.input_mode)),
                tone: Tone::Dim,
            },
            Span {
                column: 41,
                text: km_note.to_owned(),
                tone: Tone::Dim,
            },
        ],
    });
    rows.push(Row {
        band: Band::Rule,
        spans: Vec::new(),
    });

    let active_col_head = match ctx.effective {
        InputFamily::PlayStation => "PlayStation",
        InputFamily::Xbox => "Xbox",
        InputFamily::Pc => "PC Key",
    };
    rows.push(Row {
        band: Band::Plain,
        spans: vec![
            Span { column: 1, text: "Action".to_owned(), tone: Tone::Dim },
            Span { column: 13, text: "Xbox".to_owned(), tone: Tone::Dim },
            Span { column: 23, text: active_col_head.to_owned(), tone: Tone::Dim },
            Span { column: 39, text: "|".to_owned(), tone: Tone::Dim },
            Span { column: 41, text: "Action".to_owned(), tone: Tone::Dim },
            Span { column: 53, text: "Xbox".to_owned(), tone: Tone::Dim },
            Span { column: 65, text: active_col_head.to_owned(), tone: Tone::Dim },
        ],
    });

    let mut left = Vec::new();
    push_group(&mut left, "Movement", ActionGroup::Movement, ctx);
    left.push(HalfEntry::Blank);
    push_group(&mut left, "Camera / Aim", ActionGroup::Camera, ctx);

    let mut right = Vec::new();
    push_group(&mut right, "Actions", ActionGroup::Actions, ctx);
    right.push(HalfEntry::Blank);
    push_group(&mut right, "Menus / Map", ActionGroup::Menus, ctx);

    let body_rows = left.len().max(right.len());
    for i in 0..body_rows {
        let mut spans = Vec::new();
        if let Some(entry) = left.get(i) {
            match entry {
                HalfEntry::Group(name) => {
                    spans.push(Span {
                        column: 1,
                        text: (*name).to_owned(),
                        tone: Tone::Heading,
                    });
                }
                HalfEntry::Action { label, xbox, active } => {
                    spans.push(Span {
                        column: 1,
                        text: clip_ascii(label, 11),
                        tone: Tone::Text,
                    });
                    spans.push(Span {
                        column: 13,
                        text: clip_ascii(xbox, 9),
                        tone: Tone::Dim,
                    });
                    spans.push(Span {
                        column: 23,
                        text: clip_ascii(active, 15),
                        tone: Tone::Value,
                    });
                }
                HalfEntry::Blank => {}
            }
        }
        spans.push(Span {
            column: 39,
            text: "|".to_owned(),
            tone: Tone::Dim,
        });
        if let Some(entry) = right.get(i) {
            match entry {
                HalfEntry::Group(name) => {
                    spans.push(Span {
                        column: 41,
                        text: (*name).to_owned(),
                        tone: Tone::Heading,
                    });
                }
                HalfEntry::Action { label, xbox, active } => {
                    spans.push(Span {
                        column: 41,
                        text: clip_ascii(label, 11),
                        tone: Tone::Text,
                    });
                    spans.push(Span {
                        column: 53,
                        text: clip_ascii(xbox, 11),
                        tone: Tone::Dim,
                    });
                    spans.push(Span {
                        column: 65,
                        text: clip_ascii(active, 14),
                        tone: Tone::Value,
                    });
                }
                HalfEntry::Blank => {}
            }
        }
        rows.push(Row {
            band: Band::Plain,
            spans,
        });
    }

    if let Some(warning) = sdl_notice_text(ctx.sdl_types) {
        rows.push(Row {
            band: Band::Rule,
            spans: Vec::new(),
        });
        rows.push(Row {
            band: Band::Plain,
            spans: vec![Span {
                column: 1,
                text: clip_ascii(warning, (COLUMNS - 2) as usize),
                tone: Tone::Fixed,
            }],
        });
    }

    rows.push(Row {
        band: Band::Rule,
        spans: Vec::new(),
    });
    let footer = format!(
        "F1 hide  F10 settings  {} perf  {} cycle",
        ctx.hud_keys.toggle.label(),
        ctx.hud_keys.cycle.label(),
    );
    rows.push(Row {
        band: Band::Plain,
        spans: vec![Span {
            column: 1,
            text: clip_ascii(&footer, (COLUMNS - 2) as usize),
            tone: Tone::Dim,
        }],
    });

    Panel {
        columns: COLUMNS,
        rows,
    }
}

/// Formats a virtual-key code into a compact, readable ASCII overlay label.
pub(crate) fn format_overlay_key(vk: u8) -> String {
    match vk {
        1 => "LMB".to_owned(),
        2 => "RMB".to_owned(),
        4 => "MMB".to_owned(),
        0x08 => "Bksp".to_owned(),
        0x0E => "WhlUp".to_owned(),
        0x0F => "WhlDn".to_owned(),
        _ => format_key_token(vk).unwrap_or_else(|| format!("0x{vk:02X}")),
    }
}

/// Formats a list of PC virtual-key bindings for an action in the overlay.
pub(crate) fn format_pc_bindings(vks: &[u8]) -> String {
    if vks.is_empty() {
        return "-".to_owned();
    }
    vks.iter()
        .take(2)
        .map(|&vk| format_overlay_key(vk))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Short English ASCII display name for a canonical action output.
pub(crate) fn action_short_label(output: &str) -> &'static str {
    match output {
        "MoveUp" => "Move Up",
        "MoveDown" => "Move Down",
        "MoveLeft" => "Move Left",
        "MoveRight" => "Move Right",
        "Sprint" => "Sprint",
        "LS" => "L Stick",
        "LT" => "Aim",
        "RT" => "Fire/Atk",
        "RS" => "R Stick",
        "LookUp" => "Look Up",
        "LookDown" => "Look Down",
        "LookLeft" => "Look Left",
        "LookRight" => "Look Right",
        "A" => "Confirm",
        "B" => "Back/Dodge",
        "X" => "Reload/Use",
        "Y" => "Switch",
        "LB" => "L Bumper",
        "RB" => "R Bumper",
        "Menu" => "Pause Menu",
        "View" => "Map / View",
        "DpadUp" => "D-Pad Up",
        "DpadDown" => "D-Pad Down",
        "DpadLeft" => "D-Pad Left",
        "DpadRight" => "D-Pad Right",
        _ => "Action",
    }
}

/// Sanitizes any text (such as a filesystem path) into printable ASCII (`0x20..=0x7E`).
pub(crate) fn sanitize_ascii(text: &str) -> String {
    text.chars()
        .map(|c| if (0x20..=0x7E).contains(&(c as u32)) { c } else { '?' })
        .collect()
}

/// Truncates `text` to at most `max_chars` ASCII characters, adding `..` when clipped.
pub(crate) fn clip_ascii(text: &str, max_chars: usize) -> String {
    let clean = sanitize_ascii(text);
    if clean.len() <= max_chars {
        return clean;
    }
    if max_chars <= 2 {
        return clean.chars().take(max_chars).collect();
    }
    let mut out: String = clean.chars().take(max_chars - 2).collect();
    out.push_str("..");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_gpu::overlay::is_printable_ascii;

    fn panel_text(panel: &Panel) -> String {
        panel
            .rows
            .iter()
            .flat_map(|r| r.spans.iter().map(|s| s.text.as_str()))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    fn shipped_keymap() -> ParsedKeymap {
        larp_keymap::parse_keymap(larp_keymap::SHIPPED_DEFAULT_KEYMAP).unwrap()
    }

    fn sample_ctx(effective: InputFamily) -> CardContext {
        CardContext {
            effective,
            profile_setting: PromptProfile::Auto,
            input_mode: InputMode::Auto,
            sdl_types: SdlTypes::Ok,
            keymap: Some(Arc::new(shipped_keymap())),
            keymap_revision: 1,
            hud_keys: larp_gpu::overlay::hud::Keys::default(),
        }
    }

    #[test]
    fn effective_family_follows_auto_and_respects_override() {
        assert_eq!(
            effective_family(InputFamily::PlayStation, PromptProfile::Auto),
            InputFamily::PlayStation
        );
        assert_eq!(
            effective_family(InputFamily::Xbox, PromptProfile::Auto),
            InputFamily::Xbox
        );
        assert_eq!(
            effective_family(InputFamily::Pc, PromptProfile::Auto),
            InputFamily::Pc
        );

        assert_eq!(
            effective_family(InputFamily::Pc, PromptProfile::PlayStation),
            InputFamily::PlayStation
        );
        assert_eq!(
            effective_family(InputFamily::PlayStation, PromptProfile::Xbox),
            InputFamily::Xbox
        );
        assert_eq!(
            effective_family(InputFamily::Xbox, PromptProfile::Pc),
            InputFamily::Pc
        );
    }

    #[test]
    fn notice_shows_for_two_seconds_resets_on_newer_switch_and_respects_indicator_off() {
        let mut notice = ProfileNotice::new();
        // Initial observation establishes baseline without flashing at boot.
        assert_eq!(notice.step(0, InputFamily::Xbox, true), NoticeAction::None);
        assert_eq!(notice.step(100_000, InputFamily::Xbox, true), NoticeAction::None);

        // Switching to PlayStation triggers notice for 2 seconds.
        assert_eq!(
            notice.step(200_000, InputFamily::PlayStation, true),
            NoticeAction::Show(InputFamily::PlayStation)
        );
        // Still showing before 2 seconds elapse.
        assert_eq!(
            notice.step(1_500_000, InputFamily::PlayStation, true),
            NoticeAction::None
        );

        // Newer switch to PC at t=1.5s resets the 2-second timer to t=3.5s.
        assert_eq!(
            notice.step(1_500_000, InputFamily::Pc, true),
            NoticeAction::Show(InputFamily::Pc)
        );
        // Past the original t=2.2s deadline, the newer notice must NOT hide yet!
        assert_eq!(notice.step(2_500_000, InputFamily::Pc, true), NoticeAction::None);
        // At t=3.5s (exactly 2s after newer switch), notice auto-hides.
        assert_eq!(notice.step(3_500_000, InputFamily::Pc, true), NoticeAction::Hide);
        // Subsequent polls stay quiet.
        assert_eq!(notice.step(4_000_000, InputFamily::Pc, true), NoticeAction::None);

        // When ProfileIndicator = off, switches NEVER show a notice.
        assert_eq!(
            notice.step(5_000_000, InputFamily::PlayStation, false),
            NoticeAction::None
        );
        assert_eq!(
            notice.step(5_100_000, InputFamily::Xbox, false),
            NoticeAction::None
        );
        // Re-enabling later without another switch does not fire a stale notice.
        assert_eq!(
            notice.step(5_200_000, InputFamily::Xbox, true),
            NoticeAction::None
        );
    }

    #[test]
    fn notice_hides_immediately_when_indicator_turned_off_mid_display() {
        let mut notice = ProfileNotice::new();
        assert_eq!(notice.step(0, InputFamily::Pc, true), NoticeAction::None);
        assert_eq!(
            notice.step(100_000, InputFamily::PlayStation, true),
            NoticeAction::Show(InputFamily::PlayStation)
        );
        // Turning indicator off while notice is visible hides it immediately.
        assert_eq!(
            notice.step(500_000, InputFamily::PlayStation, false),
            NoticeAction::Hide
        );
        assert_eq!(
            notice.step(600_000, InputFamily::PlayStation, false),
            NoticeAction::None
        );
    }

    #[test]
    fn f1_card_toggles_when_f10_closed_and_obeys_f1_f10_precedence() {
        let mut card = QuickControlsCard::new();
        let ctx_ps = sample_ctx(InputFamily::PlayStation);
        let ctx_pc = sample_ctx(InputFamily::Pc);

        // Press F1 while F10 closed -> opens card.
        let (act, shortcut) = card.step(true, false, false, &ctx_ps);
        assert!(matches!(act, CardAction::Show(_)));
        assert!(!shortcut);
        assert!(card.is_open());

        // Holding F1 does not re-toggle.
        let (act, shortcut) = card.step(true, false, false, &ctx_ps);
        assert_eq!(act, CardAction::None);
        assert!(!shortcut);

        // Switching effective profile while F1 card is open refreshes the card.
        let (act, _) = card.step(false, false, false, &ctx_pc);
        assert!(matches!(act, CardAction::Show(_)));

        // Opening F10 dismisses the F1 card without fighting over Place::Middle.
        let (act, shortcut) = card.step(false, false, true, &ctx_pc);
        assert_eq!(act, CardAction::None);
        assert!(!shortcut);
        assert!(!card.is_open());

        // While F10 is open, pressing F1 sends CONTROLS_SHORTCUT to F10 and NEVER draws F1 card.
        let (act, shortcut) = card.step(true, true, false, &ctx_pc);
        assert_eq!(act, CardAction::None);
        assert!(shortcut);
        assert!(!card.is_open());
        let (act, shortcut) = card.step(false, true, false, &ctx_pc);
        assert_eq!(act, CardAction::None);
        assert!(!shortcut);

        // Closing F10 does NOT restore the F1 card.
        let (act, shortcut) = card.step(false, false, false, &ctx_pc);
        assert_eq!(act, CardAction::None);
        assert!(!shortcut);
        assert!(!card.is_open());

        // F1 toggles open then closed again cleanly.
        assert!(matches!(
            card.step(true, false, false, &ctx_pc).0,
            CardAction::Show(_)
        ));
        let _ = card.step(false, false, false, &ctx_pc);
        assert_eq!(card.step(true, false, false, &ctx_pc).0, CardAction::Hide);
        assert!(!card.is_open());
    }

    #[test]
    fn notice_and_quick_controls_panels_are_100_percent_printable_ascii_for_all_profiles() {
        for family in [InputFamily::PlayStation, InputFamily::Xbox, InputFamily::Pc] {
            let notice = build_notice_panel(family);
            assert!(!notice.rows.is_empty(), "notice panel must render rows");
            assert!(
                is_printable_ascii(&notice),
                "notice panel must be 100% printable ASCII"
            );
            let notice_str = panel_text(&notice);
            assert!(
                notice_str.contains(profile_label(family)),
                "notice must name active profile: {notice_str}"
            );

            let card = build_quick_controls_panel(&sample_ctx(family));
            assert!(!card.rows.is_empty(), "F1 card must render rows");
            assert!(
                is_printable_ascii(&card),
                "F1 card must be 100% printable ASCII"
            );
            let text = panel_text(&card);
            assert!(text.contains("Movement"), "missing Movement group: {text}");
            assert!(text.contains("Camera"), "missing Camera group: {text}");
            assert!(text.contains("Actions"), "missing Actions group: {text}");
            assert!(text.contains("Menus"), "missing Menus group: {text}");
            match family {
                InputFamily::PlayStation => {
                    for label in [
                        "Cross", "Circle", "Square", "Triangle", "L1", "R1", "L2", "R2", "L3",
                        "R3", "Create", "Options",
                    ] {
                        assert!(
                            text.contains(label),
                            "missing PlayStation ASCII label {label} in: {text}"
                        );
                    }
                }
                InputFamily::Xbox => {
                    for label in [
                        "A", "B", "X", "Y", "LB", "RB", "LT", "RT", "LS", "RS", "View", "Menu",
                    ] {
                        assert!(
                            text.contains(label),
                            "missing Xbox label {label} in: {text}"
                        );
                    }
                }
                InputFamily::Pc => {
                    for label in ["LMB", "RMB", "Space", "Shift"] {
                        assert!(
                            text.contains(label),
                            "missing PC binding {label} in: {text}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn quick_controls_pc_card_reflects_live_keymap_rebind() {
        let patched = larp_keymap::patch_text(
            larp_keymap::SHIPPED_DEFAULT_KEYMAP,
            &[
                larp_keymap::Patch::ActionSlots {
                    action: "A".into(),
                    primary: Some("F11".into()),
                    secondary: None,
                },
                larp_keymap::Patch::ActionSlots {
                    action: "RT".into(),
                    primary: Some("Mouse4".into()),
                    secondary: None,
                },
            ],
        );
        let km = larp_keymap::parse_keymap(&patched).unwrap();
        let ctx = CardContext {
            effective: InputFamily::Pc,
            profile_setting: PromptProfile::Pc,
            input_mode: InputMode::Kbm,
            sdl_types: SdlTypes::Ok,
            keymap: Some(Arc::new(km)),
            keymap_revision: 2,
            hud_keys: larp_gpu::overlay::hud::Keys::default(),
        };
        let panel = build_quick_controls_panel(&ctx);
        assert!(is_printable_ascii(&panel));
        let text = panel_text(&panel);
        assert!(text.contains("F11"), "rebound A key must show live: {text}");
        assert!(
            text.contains("Mouse4"),
            "rebound RT key must show live: {text}"
        );
    }

    #[test]
    fn quick_controls_card_footer_lists_real_hud_perf_keys() {
        let panel = build_quick_controls_panel(&sample_ctx(InputFamily::PlayStation));
        let footer = panel
            .rows
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            footer.contains("RShift+F12") && footer.contains("RShift+F11"),
            "F1 card footer must list real performance HUD keys, got: {footer}"
        );
        assert!(
            !footer.contains("F9 perf"),
            "F1 card footer must not hardcode F9 perf, got: {footer}"
        );
        assert!(is_printable_ascii(&panel));

        // Custom HUD keys from LARP_OVERLAY_KEYS also appear in the footer.
        let mut custom = sample_ctx(InputFamily::Pc);
        custom.hud_keys = larp_gpu::overlay::hud::parse_keys("rctrl+home, f6").unwrap();
        let custom_panel = build_quick_controls_panel(&custom);
        let custom_footer = custom_panel
            .rows
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            custom_footer.contains("RCtrl+Home") && custom_footer.contains("F6"),
            "custom HUD keys must show in footer: {custom_footer}"
        );
    }

    #[test]
    fn closed_card_skips_keymap_context_build() {
        let mut card = QuickControlsCard::new();
        let ctx = sample_ctx(InputFamily::PlayStation);
        let sig = ctx.signature();
        let mut builds = 0usize;

        // While card is closed and F1 is not pressed, build_ctx must NEVER run.
        for _ in 0..10 {
            let (act, _) = card.step_with(false, false, false, sig, || {
                builds += 1;
                ctx.clone()
            });
            assert_eq!(act, CardAction::None);
        }
        assert_eq!(builds, 0, "closed card must never build CardContext");

        // Pressing F1 opens the card and builds once.
        let (act, _) = card.step_with(true, false, false, sig, || {
            builds += 1;
            ctx.clone()
        });
        assert!(matches!(act, CardAction::Show(_)));
        assert_eq!(builds, 1);

        // While card stays open with unchanged signature, build_ctx must NOT run again.
        let (act, _) = card.step_with(false, false, false, sig, || {
            builds += 1;
            ctx.clone()
        });
        assert_eq!(act, CardAction::None);
        assert_eq!(builds, 1, "open card with unchanged signature must not rebuild");
    }
}
