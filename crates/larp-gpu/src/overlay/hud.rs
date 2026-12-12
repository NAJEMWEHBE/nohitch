//! The performance overlay: a small panel over the picture, in a corner of
//! the output, at one of four levels.
//!
//! - **FPS**: one number, the frames a second the swap chain shows; green
//!   at or above the frame-rate target (the title's frame-rate cap), amber
//!   below it, red under half. With frame generation on, the title's own
//!   rate and the multiple the presenter shows under it.
//! - **Simple**: the FPS, the frame time, the 1% low over the last ten
//!   seconds (time-based: the frame time at which the slowest frames make
//!   up 1% of the time), and "Building shaders N left · R/s" while host
//!   pipelines are being made; that line leaves 1.5 s after the queue is
//!   empty.
//! - **Detailed**: Simple, and a frame-time graph (a bar a frame; frames
//!   in which a draw waited for its pipeline are violet), the submitting
//!   thread's preparing and waiting, the card's time, draws a frame,
//!   pipelines made / waiting / dropped, the last stall and its likely
//!   cause, video memory used / budget, the upscaler (which, its preset
//!   and mode, render size to output size), frame generation (which, the
//!   title's rate to the rate shown) and the overlay's own cost.
//! - **Custom**: the Detailed items named in the setting.
//!
//! Every panel is as wide as its widest row ([`fit`]): the FPS level's is
//! the number and "fps", never narrower than "00 fps", so it changes width
//! only when the rate gains or loses a digit past two. Its ground is the
//! same distance from its text's ink on all four sides (`super::ink_frame`:
//! from the first glyph's first pixel, the capitals' top, the baseline or
//! the descenders' foot). A panel that grew keeps its width until the
//! narrower one has fitted for two seconds ([`Steady`]), so a rate about
//! 100 does not change it at every refresh.
//!
//! Settings, read once at start (the Control Deck sends them):
//! `LARP_OVERLAY=off|fps|simple|detailed|custom:<item,item,...>` (FPS if
//! unset), `LARP_OVERLAY_POS=top-left|top-right|bottom-left|bottom-right`
//! (top-left), `LARP_OVERLAY_SCALE=auto|100|125|150|200` (`auto`, as when
//! unset: by the lines the player sees, the window's height on the screen
//! or the picture's where that is less: 100 to 1080 lines, 150 to 1440,
//! 200 above; [`auto_scale`]) and
//! `LARP_OVERLAY_KEYS=<toggle>,<cycle>` (`rshift+f12,rshift+f11`). The
//! toggle key turns the overlay off and back to the level it had; the
//! cycle key steps Off, FPS, Simple, Detailed (and Custom, when one is
//! set), and the new level's name shows for a second. The keys are read
//! in the window's procedure ([`key`]): Right Shift is told from Left
//! Shift, and a key that made a match goes no further, to the title or
//! its polled keyboard ([`taken_in_poll`]).
//!
//! How it is drawn. Off, nothing is: the present reads one atomic, no
//! thread runs, no picture is made. On, each of the title's frames at the
//! present notes its time ([`frame`]); a thread of the overlay's makes the
//! panel's text four times a second from counts kept elsewhere and draws
//! it on the processor into a small picture (premultiplied RGBA, the font
//! at whole pixels with a black outline over a dark ground at 45%); and at
//! every present, after the upscaler and after frame generation, one pass
//! blends that picture and a strip of the graph, drawn anew each frame,
//! over the final picture ([`pass`]). With frame generation by AMD's FSR
//! the layer shows every picture itself, and each gets the panel; with
//! NVIDIA's, Streamline is given the picture without the panel (the
//! HUD-less colour), so the panel is in every frame it shows and is never
//! moved by the generation.
//!
//! TODO(DLSS-G UI buffer): once Streamline's UI colour-and-alpha tag lands
//! (the frame generation work of PR #8, not in this base), draw the panel
//! into that tagged UI buffer too, and never into the HUD-less colour.
//!
//! The overlay's cost (its share of the present thread, its own thread,
//! and its pass on the card by timestamps) shows in Detailed.

pub(crate) mod pass;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::{Band, Look, Panel, Row, Span, Tone};

/// How opaque the panel's ground is: about 45%.
pub(crate) const GROUND_ALPHA: u8 = 115;

// ---------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------

/// How much the overlay shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Level {
    Off = 0,
    Fps = 1,
    Simple = 2,
    Detailed = 3,
    Custom = 4,
}

impl Level {
    fn from_u8(v: u8) -> Level {
        match v {
            1 => Level::Fps,
            2 => Level::Simple,
            3 => Level::Detailed,
            4 => Level::Custom,
            _ => Level::Off,
        }
    }

    /// Its name as the panel shows it for a second after a change.
    pub fn name(self) -> &'static str {
        match self {
            Level::Off => "Off",
            Level::Fps => "FPS",
            Level::Simple => "Simple",
            Level::Detailed => "Detailed",
            Level::Custom => "Custom",
        }
    }
}

/// An item of the Detailed level, which Custom picks from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Item {
    Fps,
    FrameTime,
    Low,
    Shaders,
    Graph,
    Cpu,
    Gpu,
    Draws,
    Pipelines,
    Stall,
    Vram,
    Upscaler,
    FrameGen,
    Cost,
}

/// Every item, in the order the panel shows them, with its id in
/// `LARP_OVERLAY=custom:...` and the label the panel draws: the Control
/// Deck's contract (`app/src/contracts/overlay.ts`, `OVERLAY_ITEMS`), which
/// changes with this table.
pub const ITEMS: [(Item, &str, &str); 14] = [
    (Item::Fps, "fps", "FPS"),
    (Item::FrameTime, "frametime", "Frame time"),
    (Item::Low, "low1", "1% low"),
    (Item::Shaders, "shaders", "Building shaders"),
    (Item::Graph, "graph", "Frame time graph"),
    (Item::Cpu, "cpu", "CPU"),
    (Item::Gpu, "gpu", "GPU"),
    (Item::Draws, "draws", "Draws"),
    (Item::Pipelines, "pipelines", "Pipelines"),
    (Item::Stall, "stall", "Last stall"),
    (Item::Vram, "vram", "Video memory"),
    (Item::Upscaler, "upscaler", "Upscaler"),
    (Item::FrameGen, "framegen", "Frame generation"),
    (Item::Cost, "cost", "Overlay cost"),
];

/// The label `item` is drawn with.
fn label(item: Item) -> &'static str {
    ITEMS[item as usize].2
}

/// A set of [`Item`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Items(u16);

impl Items {
    pub const NONE: Items = Items(0);
    pub const ALL: Items = Items((1 << ITEMS.len()) - 1);
    pub const SIMPLE: Items =
        Items(1 << Item::Fps as u16 | 1 << Item::FrameTime as u16 | 1 << Item::Low as u16 | 1 << Item::Shaders as u16);

    pub fn has(self, item: Item) -> bool {
        self.0 & 1 << item as u16 != 0
    }

    pub fn with(self, item: Item) -> Items {
        Items(self.0 | 1 << item as u16)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// `LARP_OVERLAY`: the level, and Custom's items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub level: Level,
    pub custom: Items,
}

/// [`read_level`] without its warning.
pub fn parse_level(value: &str) -> Result<Setting, String> {
    read_level(value).map(|(setting, _)| setting)
}

/// Reads `LARP_OVERLAY`'s value: `off`, `fps`, `simple`, `detailed` or
/// `custom:<item,item,...>` (the ids of [`ITEMS`], in any order; case and
/// spaces do not matter). An id the Runtime does not know (a newer
/// Deck's) is skipped and the rest kept, with one warning naming every id
/// skipped; a list with none it knows is not taken. Err: why the value is
/// not one.
pub fn read_level(value: &str) -> Result<(Setting, Option<String>), String> {
    let v = value.trim().to_ascii_lowercase();
    let level = |level| Ok((Setting { level, custom: Items::NONE }, None));
    match v.as_str() {
        "off" | "0" | "false" | "none" => level(Level::Off),
        "fps" | "1" | "on" | "true" => level(Level::Fps),
        "simple" => level(Level::Simple),
        "detailed" => level(Level::Detailed),
        _ => {
            let Some(list) = v.strip_prefix("custom:") else {
                return Err(format!(
                    "`{}` is not a level: off, fps, simple, detailed or custom:<item,item,...>",
                    value.trim()
                ));
            };
            let mut custom = Items::NONE;
            let mut unknown = Vec::new();
            for name in list.split(',') {
                let name = name.trim();
                if name.is_empty() {
                    continue;
                }
                match ITEMS.iter().find(|(_, id, _)| *id == name) {
                    Some(&(item, _, _)) => custom = custom.with(item),
                    None => unknown.push(format!("`{name}`")),
                }
            }
            let known = || ITEMS.iter().map(|(_, id, _)| *id).collect::<Vec<_>>().join(", ");
            let unknown = (!unknown.is_empty()).then(|| {
                let (them, are) = if unknown.len() == 1 { ("it", "is not an item") } else { ("them", "are not items") };
                format!("{} {are}; skipped {them} (the items are {})", unknown.join(", "), known())
            });
            if custom.is_empty() {
                return Err(unknown.unwrap_or_else(|| "custom: names no item".to_owned()));
            }
            Ok((Setting { level: Level::Custom, custom }, unknown))
        }
    }
}

/// The output's corner the panel stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Reads `LARP_OVERLAY_POS`'s value.
pub fn parse_corner(value: &str) -> Result<Corner, String> {
    let v: String = value.trim().to_ascii_lowercase().chars().filter(|c| !matches!(c, ' ' | '-' | '_')).collect();
    Ok(match v.as_str() {
        "topleft" => Corner::TopLeft,
        "topright" => Corner::TopRight,
        "bottomleft" => Corner::BottomLeft,
        "bottomright" => Corner::BottomRight,
        _ => return Err(format!("`{}` is not a corner: top-left, top-right, bottom-left or bottom-right", value.trim())),
    })
}

/// The sizes `LARP_OVERLAY_SCALE` takes, in percent.
pub const SCALES: [u32; 4] = [100, 125, 150, 200];

/// Reads `LARP_OVERLAY_SCALE`'s value: one of [`SCALES`] (a `%` after it is
/// allowed), or `auto` (None: by the height the picture is shown at,
/// [`auto_scale`]).
pub fn parse_scale(value: &str) -> Result<Option<u32>, String> {
    let v = value.trim().trim_end_matches('%');
    if v.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    match v.parse::<u32>() {
        Ok(n) if SCALES.contains(&n) => Ok(Some(n)),
        _ => Err(format!("`{}` is not a scale: auto, 100, 125, 150 or 200", value.trim())),
    }
}

/// The scale for `height` lines: 100 to 1080p, 150 at 1440p, 200 at 4K
/// (from 1800 lines); the table [`auto_scale`] reads by the lines seen.
pub fn default_scale(height: u32) -> u32 {
    if height >= 1800 {
        200
    } else if height >= 1260 {
        150
    } else {
        100
    }
}

/// The scale `auto` gives a picture `buffer` lines high that the player
/// sees `seen` lines high (the window's client area in the monitor's
/// pixels; 0 when not known, then taken as `buffer`). It is
/// [`default_scale`] of the lines seen, or of the picture's where those are
/// fewer, so a 4K swap chain shown in a 1440-line window is drawn at 150,
/// not 200 (a 1080p picture stretched to a 4K window is drawn at 100, as
/// before: the stretch already makes it larger). Raised where needed so
/// that a font pixel is at least a pixel and a half on the screen, and
/// never past 200.
pub fn auto_scale(buffer: u32, seen: u32) -> u32 {
    let buffer = buffer.max(1);
    let seen = if seen == 0 { buffer } else { seen };
    let by_lines = pixel_size(default_scale(buffer.min(seen)));
    let least = (3 * buffer).div_ceil(2 * seen);
    by_lines.max(least).min(pixel_size(200)) * 50
}

/// The font's pixels across at a scale: the font is drawn at whole
/// pixels only, so 125 is drawn as 150 is (100: 2, 150: 3, 200: 4).
pub fn pixel_size(scale: u32) -> u32 {
    ((scale * 2 + 50) / 100).max(1)
}

/// A key's side-specific modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    None,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
}

impl Modifier {
    /// Its virtual key (`VK_LSHIFT` and the rest); 0 for none.
    pub fn vk(self) -> u8 {
        match self {
            Modifier::None => 0,
            Modifier::LeftShift => 0xA0,
            Modifier::RightShift => 0xA1,
            Modifier::LeftCtrl => 0xA2,
            Modifier::RightCtrl => 0xA3,
            Modifier::LeftAlt => 0xA4,
            Modifier::RightAlt => 0xA5,
        }
    }
}

/// A key with the modifier that must be held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub modifier: Modifier,
    /// Its virtual key.
    pub key: u8,
}

impl Chord {
    /// Human-readable ASCII label for this chord (e.g. `RShift+F12`, `F6`).
    pub fn label(self) -> String {
        let prefix = match self.modifier {
            Modifier::None => "",
            Modifier::LeftShift => "LShift+",
            Modifier::RightShift => "RShift+",
            Modifier::LeftCtrl => "LCtrl+",
            Modifier::RightCtrl => "RCtrl+",
            Modifier::LeftAlt => "LAlt+",
            Modifier::RightAlt => "RAlt+",
        };
        let key = match self.key {
            0x70..=0x87 => format!("F{}", self.key - 0x6F),
            0x60..=0x69 => format!("Numpad{}", self.key - 0x60),
            b'A'..=b'Z' | b'0'..=b'9' => (self.key as char).to_string(),
            0x2D => "Ins".to_owned(),
            0x2E => "Del".to_owned(),
            0x24 => "Home".to_owned(),
            0x23 => "End".to_owned(),
            0x21 => "PgUp".to_owned(),
            0x22 => "PgDn".to_owned(),
            0x13 => "Pause".to_owned(),
            0x91 => "ScrollLock".to_owned(),
            other => format!("0x{other:02X}"),
        };
        format!("{prefix}{key}")
    }
}

/// The overlay's two keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keys {
    /// Off, and back to the level before.
    pub toggle: Chord,
    /// The next level.
    pub cycle: Chord,
}

const VK_F1: u8 = 0x70;
const VK_F9: u8 = 0x78;
const VK_F10: u8 = 0x79;
const VK_F11: u8 = 0x7A;
const VK_F12: u8 = 0x7B;

fn reserved_hotkey_name(vk: u8) -> Option<&'static str> {
    match vk {
        VK_F1 => Some("F1"),
        VK_F9 => Some("F9"),
        VK_F10 => Some("F10"),
        _ => None,
    }
}

impl Default for Keys {
    /// Right Shift + F12 toggles, Right Shift + F11 cycles.
    fn default() -> Keys {
        Keys {
            toggle: Chord { modifier: Modifier::RightShift, key: VK_F12 },
            cycle: Chord { modifier: Modifier::RightShift, key: VK_F11 },
        }
    }
}

/// A key's virtual key by its name: `f1`..`f24`, `a`..`z`, `0`..`9`,
/// `insert`, `delete`, `home`, `end`, `pageup`, `pagedown`, `pause`,
/// `scrolllock`, `numpad0`..`numpad9`.
fn key_code(name: &str) -> Option<u8> {
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return (1..=24).contains(&n).then(|| 0x6F + n);
    }
    if let Some(n) = name.strip_prefix("numpad").and_then(|n| n.parse::<u8>().ok()) {
        return (n <= 9).then(|| 0x60 + n);
    }
    if name.len() == 1 {
        let c = name.as_bytes()[0];
        if c.is_ascii_lowercase() {
            return Some(c.to_ascii_uppercase());
        }
        if c.is_ascii_digit() {
            return Some(c);
        }
    }
    Some(match name {
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        _ => return None,
    })
}

fn parse_chord(text: &str) -> Result<Chord, String> {
    let t: String = text.trim().to_ascii_lowercase().chars().filter(|c| !matches!(c, ' ' | '-' | '_')).collect();
    let (modifier, key) = match t.rsplit_once('+') {
        Some((m, k)) => {
            let modifier = match m {
                "rshift" | "rightshift" => Modifier::RightShift,
                "lshift" | "leftshift" => Modifier::LeftShift,
                "rctrl" | "rightctrl" | "rcontrol" | "rightcontrol" => Modifier::RightCtrl,
                "lctrl" | "leftctrl" | "lcontrol" | "leftcontrol" => Modifier::LeftCtrl,
                "ralt" | "rightalt" => Modifier::RightAlt,
                "lalt" | "leftalt" => Modifier::LeftAlt,
                "shift" | "ctrl" | "control" | "alt" => {
                    return Err(format!("`{}`: name the side of the modifier (rshift, lshift, rctrl, ...)", text.trim()));
                }
                _ => return Err(format!("`{}`: `{m}` is not a modifier", text.trim())),
            };
            (modifier, k)
        }
        None => (Modifier::None, t.as_str()),
    };
    let key = key_code(key).ok_or_else(|| format!("`{}`: `{key}` is not a key", text.trim()))?;
    Ok(Chord { modifier, key })
}

/// Reads `LARP_OVERLAY_KEYS`'s value: the toggle's chord and the cycle's,
/// split by a comma, each `[modifier+]key` (`rshift+f12,rshift+f11`).
pub fn parse_keys(value: &str) -> Result<Keys, String> {
    let mut parts = value.split(',');
    let (Some(toggle), Some(cycle), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!("`{}`: two keys, the toggle's and the cycle's, split by a comma", value.trim()));
    };
    let keys = Keys { toggle: parse_chord(toggle)?, cycle: parse_chord(cycle)? };
    if keys.toggle == keys.cycle {
        return Err(format!("`{}`: the two keys are the same", value.trim()));
    }
    for chord in [keys.toggle, keys.cycle] {
        if let Some(name) = reserved_hotkey_name(chord.key) {
            return Err(format!("`{}`: {name} is reserved for NoHitch (F1, F9, F10)", value.trim()));
        }
    }
    Ok(keys)
}

// ---------------------------------------------------------------------
// Keys and levels
// ---------------------------------------------------------------------

/// What a key of the overlay's asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Cycle,
}

const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
/// A key's flags: it was already down (a repeat).
const REPEAT: isize = 1 << 30;

/// The keys a match took, held until they come up: their messages go no
/// further, and the polled keyboard leaves them out.
#[derive(Debug, Clone, Default)]
pub struct KeyFilter {
    taken: [u64; 4],
}

impl KeyFilter {
    pub fn taken(&self, vk: u8) -> bool {
        self.taken[usize::from(vk >> 6)] & 1 << (vk & 63) != 0
    }

    fn set(&mut self, vk: u8, on: bool) {
        let bit = 1 << (vk & 63);
        let word = &mut self.taken[usize::from(vk >> 6)];
        *word = if on { *word | bit } else { *word & !bit };
    }

    /// A window message: whether it is the overlay's (and goes no further),
    /// and the action a press asks for. `held(modifier)` says whether that
    /// modifier is down as the message is handled. A first press of a
    /// chord's key with its modifier held is taken and acts; its repeats
    /// are taken and do not act, and its release is taken with it. A repeat
    /// of a key pressed before its modifier (F12 held, then Right Shift) is
    /// no press: it neither acts nor is taken, and goes on as its press did.
    /// Focus lost forgets what was taken.
    pub fn message(
        &mut self,
        keys: &Keys,
        message: u32,
        wparam: usize,
        lparam: isize,
        held: impl Fn(Modifier) -> bool,
    ) -> (bool, Option<Action>) {
        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN if wparam < 256 => {
                let vk = wparam as u8;
                if lparam & REPEAT != 0 {
                    return (self.taken(vk), None);
                }
                for (chord, action) in [(keys.toggle, Action::Toggle), (keys.cycle, Action::Cycle)] {
                    if chord.key == vk && (chord.modifier == Modifier::None || held(chord.modifier)) {
                        self.set(vk, true);
                        return (true, Some(action));
                    }
                }
                (self.taken(vk), None)
            }
            WM_KEYUP | WM_SYSKEYUP if wparam < 256 => {
                let vk = wparam as u8;
                let was = self.taken(vk);
                self.set(vk, false);
                (was, None)
            }
            WM_KILLFOCUS => {
                self.taken = [0; 4];
                (false, None)
            }
            _ => (false, None),
        }
    }
}

/// The level after `level` on the cycle key: Off, FPS, Simple, Detailed,
/// then Custom where one is set, and Off again.
pub fn cycled(level: Level, custom_set: bool) -> Level {
    match level {
        Level::Off => Level::Fps,
        Level::Fps => Level::Simple,
        Level::Simple => Level::Detailed,
        Level::Detailed if custom_set => Level::Custom,
        Level::Detailed | Level::Custom => Level::Off,
    }
}

/// The level after `level` on the toggle key: off, or back to `last_on`
/// (the last level that was not off; FPS if there was none).
pub fn toggled(level: Level, last_on: Level) -> Level {
    match (level, last_on) {
        (Level::Off, Level::Off) => Level::Fps,
        (Level::Off, last) => last,
        _ => Level::Off,
    }
}

// ---------------------------------------------------------------------
// Figures
// ---------------------------------------------------------------------

/// The window of time the 1% low is over.
pub const LOW_WINDOW: Duration = Duration::from_secs(10);
/// The least frames a 1% low is given from.
pub const LOW_LEAST: usize = 100;

/// The 1% low of the frames' times (milliseconds), time-based: the
/// slowest frames taken in turn until they make up 1% of all the frames'
/// time, and the frame rate of the last one taken. None under
/// [`LOW_LEAST`] frames. The times are sorted where they are (slowest
/// first), with nothing allocated.
pub fn one_percent_low(times_ms: &mut [f32]) -> Option<f32> {
    if times_ms.len() < LOW_LEAST {
        return None;
    }
    let total: f64 = times_ms.iter().map(|&t| f64::from(t)).sum();
    times_ms.sort_unstable_by(|a, b| b.total_cmp(a));
    let mut sum = 0.0;
    for &t in times_ms.iter() {
        sum += f64::from(t);
        if sum >= total * 0.01 {
            return Some(1000.0 / t.max(0.001));
        }
    }
    None
}

/// How long the shaders' line stays after the queue is empty.
pub const SHADERS_HOLD: Duration = Duration::from_millis(1500);

/// When the pipelines' queue last had work, for [`ShaderLine::line`].
#[derive(Debug, Clone, Default)]
pub struct ShaderLine {
    busy_at: Option<Instant>,
}

impl ShaderLine {
    /// The line while `left` pipelines wait to be made (made at `rate` a
    /// second): shown while any do, and for [`SHADERS_HOLD`] after the
    /// queue is empty (from `emptied`, when the queue last emptied, where
    /// that is after the last look that saw it busy); none before any were.
    pub fn line(&mut self, left: u64, rate: f32, now: Instant, emptied: Option<Instant>) -> Option<(u64, f32)> {
        if left > 0 {
            self.busy_at = Some(now);
            return Some((left, rate));
        }
        let seen = self.busy_at?;
        let at = emptied.filter(|&e| e > seen && e <= now).unwrap_or(seen);
        if now.saturating_duration_since(at) < SHADERS_HOLD {
            Some((0, rate))
        } else {
            self.busy_at = None;
            None
        }
    }
}

/// The frame rate's colour against the target, by the rate as measured
/// (not as shown, to a whole frame): green at or above the target, amber
/// below, red under half of it (the Control Deck's `fpsTone`).
pub fn fps_colour(fps: f32, target: f32) -> [u8; 3] {
    if fps >= target {
        GREEN
    } else if fps >= target / 2.0 {
        AMBER
    } else {
        RED
    }
}

const GREEN: [u8; 3] = [104, 222, 124];
const AMBER: [u8; 3] = [240, 186, 64];
const RED: [u8; 3] = [244, 88, 88];
/// Frames in which a draw waited for its pipeline, in the graph.
const VIOLET: [u8; 3] = [196, 128, 255];
/// The frame generation's figures.
const GENERATED: [u8; 3] = [132, 204, 148];
const DIM_LINE: [u8; 3] = [92, 102, 120];
/// Labels: lighter than the other panels' dim tone, to read over a light
/// picture through the ground.
const LABEL: [u8; 3] = [178, 186, 198];
const GROUND: [u8; 3] = super::BACKGROUND;

/// What the stall was likely held by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Draws waiting for their pipeline.
    Shaders,
    /// Texture uploads read and detiled for a submission.
    Textures,
    /// The submitting thread waiting for the card.
    Card,
    /// None of the layer's: the title's own work.
    Game,
}

impl Cause {
    pub fn name(self) -> &'static str {
        match self {
            Cause::Shaders => "shader wait",
            Cause::Textures => "texture uploads",
            Cause::Card => "GPU wait",
            Cause::Game => "game",
        }
    }
}

/// Of a stall of `excess_ms` over the usual frame, the cause: the largest
/// of the layer's waits in it (shaders, textures, the card; microseconds)
/// if it makes up a quarter of the excess or more, else the game.
pub fn stall_cause(excess_ms: f32, shaders_us: u64, textures_us: u64, card_us: u64) -> Cause {
    let (cause, us) = [(Cause::Shaders, shaders_us), (Cause::Textures, textures_us), (Cause::Card, card_us)]
        .into_iter()
        .max_by_key(|&(_, us)| us)
        .unwrap_or((Cause::Game, 0));
    if us as f32 / 1000.0 >= excess_ms * 0.25 && us > 0 { cause } else { Cause::Game }
}

/// A frame counts as a stall when it is twice the usual frame and 20 ms
/// longer.
pub fn is_stall(ms: f32, usual_ms: f32) -> bool {
    ms >= 2.0 * usual_ms && ms - usual_ms >= 20.0
}

/// The figures one panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Figures {
    /// The title's frames a second and frame time (milliseconds), over the
    /// last second.
    pub fps: Option<f32>,
    pub frame_ms: Option<f32>,
    /// The frame-rate target the colours are against.
    pub target: f32,
    /// The 1% low (frames a second) over [`LOW_WINDOW`].
    pub low: Option<f32>,
    /// Pipelines left to make and made a second, while the line shows.
    pub shaders: Option<(u64, f32)>,
    /// Frame generation: its name, the rate shown, the multiple.
    pub generation: Option<(&'static str, f32, u32)>,
    /// The submitting thread's preparing and waiting for the card,
    /// milliseconds a frame.
    pub cpu: Option<[f32; 2]>,
    /// Top-3 end-to-end frame-timeline buckets (ms/frame), drawn as a
    /// compact sub-row under CPU when populated in live Detailed/Custom runs.
    pub cpu_top3: Option<String>,
    /// The card's time a frame (milliseconds) and busy share (percent).
    pub gpu: Option<(f32, f32)>,
    pub draws: Option<f32>,
    /// Pipelines made (and loaded), waiting, draws dropped a frame.
    pub pipelines: Option<(u64, u64, f32)>,
    /// The last stall: its length (ms), its cause, seconds since.
    pub stall: Option<(f32, Cause, u32)>,
    /// Video memory used and budget, bytes.
    pub vram: Option<(u64, u64)>,
    /// The upscaler as it shows ("DLSS K · Quality"), render and output size.
    pub upscaler: Option<(String, [u32; 2], [u32; 2])>,
    /// The overlay's cost a frame: the processor's, the card's (ms).
    pub cost: Option<(f32, Option<f32>)>,
    /// The level whose name shows (a change in the last second).
    pub flash: Option<Level>,
}

/// The widest the Simple level is laid out, in characters: an item whose
/// label and value do not fit on one row this wide has its value on a row
/// of its own under the label. 21 keeps "1% low 144 fps · 10 s" on one row.
/// The panel is then narrowed to its widest row ([`fit`]).
const SIMPLE_COLUMNS: u16 = 21;
/// The same for Detailed and Custom.
const DETAILED_COLUMNS: u16 = 32;
/// The frame-time graph's width, where no row of text is wider.
const GRAPH_COLUMNS: u16 = 20;
/// The least digits the rate is drawn as wide as ("00 fps"), a lone digit
/// at the right of them: the head changes width only when the rate gains
/// or loses a digit past two.
const RATE_DIGITS: u16 = 2;

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn right(columns: u16, text: impl Into<String>, tone: Tone) -> Span {
    let text = text.into();
    span(columns.saturating_sub(text.chars().count() as u16), text, tone)
}

/// An item's rows: its label at the left and its value at the right, or,
/// where the two do not fit on one row, the value on a row of its own
/// under the label.
fn item(rows: &mut Vec<Row>, columns: u16, label: &str, value: impl Into<String>, tone: Tone) {
    let value = value.into();
    let label_tone = if matches!(tone, Tone::Rgb(AMBER)) { tone } else { Tone::Rgb(LABEL) };
    if label.chars().count() + 1 + value.chars().count() <= usize::from(columns) {
        rows.push(Row { band: Band::Plain, spans: vec![span(0, label, label_tone), right(columns, value, tone)] });
    } else {
        rows.push(Row { band: Band::Plain, spans: vec![span(0, label, label_tone)] });
        rows.push(Row { band: Band::Plain, spans: vec![right(columns, value, tone)] });
    }
}

fn rate(fps: f32) -> String {
    format!("{:.0}", fps.clamp(0.0, 999.0))
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// The head row: the rate shown (frame generation's where it runs),
/// large (two columns a digit), in the colour of the title's own rate, at
/// least [`RATE_DIGITS`] wide with a lone digit at the right of them, "fps"
/// a column after it, and the frame time at the right (`frame_time`).
fn head(columns: u16, f: &Figures, frame_time: bool) -> Row {
    let shown = f.generation.map(|g| g.1).or(f.fps);
    let (text, tone, fps_tone) = match shown {
        Some(shown) => {
            let tone = f.fps.map_or(Tone::Value, |fps| Tone::Rgb(fps_colour(fps, f.target)));
            (rate(shown), tone, Tone::Rgb(LABEL))
        }
        None => ("-".to_owned(), Tone::Dim, Tone::Dim),
    };
    let digits = text.chars().count() as u16;
    let wide = digits.max(RATE_DIGITS);
    let mut spans = vec![span((wide - digits) * 2, text, tone), span(wide * 2 + 1, "fps", fps_tone)];
    if frame_time && let Some(ms) = f.frame_ms {
        spans.push(right(columns, format!("{ms:.1} ms"), Tone::Value));
    }
    Row { band: Band::Head, spans }
}

/// With frame generation on: the title's own rate and the multiple, under
/// the head ("72 base ×2 FG").
fn base(f: &Figures) -> Option<String> {
    let ((_, _, multiple), fps) = (f.generation?, f.fps?);
    Some(format!("{} base ×{multiple} FG", rate(fps)))
}

/// The panel for `level` (Custom's items `custom`) from `f`, and the index
/// of its graph's row (a hole the per-frame strip fills); None when off.
pub fn panel(level: Level, custom: Items, f: &Figures) -> Option<(Panel, Option<usize>)> {
    let items = match level {
        Level::Off => return None,
        Level::Fps => return Some((fps_panel(f), None)),
        Level::Simple => Items::SIMPLE,
        Level::Detailed => Items::ALL,
        Level::Custom => custom,
    };
    let columns = if level == Level::Simple { SIMPLE_COLUMNS } else { DETAILED_COLUMNS };
    let mut rows = Vec::new();
    let mut graph = None;
    if let Some(flash) = f.flash {
        rows.push(Row { band: Band::Title, spans: vec![span(0, flash.name(), Tone::Heading)] });
    }
    if items.has(Item::Fps) {
        rows.push(head(columns, f, items.has(Item::FrameTime)));
        // The base rate under the head, unless frame generation's own row says it.
        if !items.has(Item::FrameGen)
            && let Some(base) = base(f)
        {
            rows.push(Row { band: Band::Plain, spans: vec![right(columns, base, Tone::Rgb(GENERATED))] });
        }
    } else if items.has(Item::FrameTime) {
        let value = f.frame_ms.map_or("-".to_owned(), |ms| format!("{ms:.1} ms"));
        item(&mut rows, columns, label(Item::FrameTime), value, Tone::Value);
    }
    if items.has(Item::Low) {
        let window = LOW_WINDOW.as_secs();
        match f.low {
            Some(low) => {
                let tone = Tone::Rgb(fps_colour(low, f.target));
                item(&mut rows, columns, label(Item::Low), format!("{} fps · {window} s", rate(low)), tone);
            }
            None => item(&mut rows, columns, label(Item::Low), format!("- · {window} s"), Tone::Dim),
        }
    }
    if items.has(Item::Shaders)
        && let Some((left, per_second)) = f.shaders
    {
        let value = format!("{left} left · {per_second:.0}/s");
        item(&mut rows, columns, label(Item::Shaders), value, Tone::Rgb(AMBER));
    }
    if items.has(Item::Graph) {
        graph = Some(rows.len());
        rows.push(Row { band: Band::Bars(Vec::new()), spans: Vec::new() });
    }
    if items.has(Item::Cpu) {
        let value = f.cpu.map_or("-".to_owned(), |[prep, wait]| format!("prep {prep:.1} · wait {wait:.1} ms"));
        item(&mut rows, columns, label(Item::Cpu), value, Tone::Value);
        if let Some(top3) = &f.cpu_top3 {
            rows.push(Row { band: Band::Plain, spans: vec![right(columns, top3.clone(), Tone::Text)] });
        }
    }
    if items.has(Item::Gpu) {
        let value = f.gpu.map_or("-".to_owned(), |(ms, busy)| format!("{ms:.1} ms · {busy:.0}%"));
        item(&mut rows, columns, label(Item::Gpu), value, Tone::Value);
    }
    if items.has(Item::Draws) {
        let value = f.draws.map_or("-".to_owned(), |d| format!("{d:.0} per frame"));
        item(&mut rows, columns, label(Item::Draws), value, Tone::Value);
    }
    if items.has(Item::Pipelines) {
        match f.pipelines {
            Some((made, waiting, dropped)) => {
                let value = format!("{made} made · {waiting} wait · {dropped:.0} drop");
                let tone = if waiting > 0 || dropped >= 0.5 { Tone::Rgb(AMBER) } else { Tone::Value };
                item(&mut rows, columns, label(Item::Pipelines), value, tone);
            }
            None => item(&mut rows, columns, label(Item::Pipelines), "-", Tone::Dim),
        }
    }
    if items.has(Item::Stall) {
        match f.stall {
            Some((ms, cause, ago)) => {
                let value = format!("{ms:.0} ms · {} · {ago} s ago", cause.name());
                item(&mut rows, columns, label(Item::Stall), value, Tone::Rgb(AMBER));
            }
            None => item(&mut rows, columns, label(Item::Stall), "none", Tone::Dim),
        }
    }
    if items.has(Item::Vram) {
        let value = f.vram.map_or("-".to_owned(), |(used, budget)| format!("{:.1} / {:.1} GB", gb(used), gb(budget)));
        let over = f.vram.is_some_and(|(used, budget)| used > budget);
        item(&mut rows, columns, label(Item::Vram), value, if over { Tone::Rgb(AMBER) } else { Tone::Value });
    }
    if items.has(Item::Upscaler) {
        match &f.upscaler {
            Some((name, render, output)) => {
                item(&mut rows, columns, label(Item::Upscaler), name.clone(), Tone::Value);
                let sizes = format!("{}×{} → {}×{}", render[0], render[1], output[0], output[1]);
                rows.push(Row { band: Band::Plain, spans: vec![right(columns, sizes, Tone::Text)] });
            }
            None => item(&mut rows, columns, label(Item::Upscaler), "the game's own", Tone::Dim),
        }
    }
    if items.has(Item::FrameGen) {
        match (f.generation, f.fps) {
            (Some((name, shown, _)), Some(base)) => {
                let value = format!("{name} · {} → {} fps", rate(base), rate(shown));
                item(&mut rows, columns, label(Item::FrameGen), value, Tone::Rgb(GENERATED));
            }
            _ => item(&mut rows, columns, label(Item::FrameGen), "off", Tone::Dim),
        }
    }
    if items.has(Item::Cost) {
        let value = match f.cost {
            Some((cpu, Some(gpu))) => format!("{cpu:.2} ms · GPU {gpu:.2}"),
            Some((cpu, None)) => format!("{cpu:.2} ms"),
            None => "-".to_owned(),
        };
        item(&mut rows, columns, label(Item::Cost), value, Tone::Dim);
    }
    Some((fit(rows, columns), graph))
}

/// The FPS level's panel: the rate shown, large, in the title's rate's
/// colour; with frame generation, the title's rate and the multiple under it.
fn fps_panel(f: &Figures) -> Panel {
    let mut rows = Vec::new();
    if let Some(flash) = f.flash {
        rows.push(Row { band: Band::Title, spans: vec![span(0, flash.name(), Tone::Heading)] });
    }
    // Laid out on the widest grid; nothing in it is set at the right.
    rows.push(head(DETAILED_COLUMNS, f, false));
    if let Some(base) = base(f) {
        rows.push(Row { band: Band::Plain, spans: vec![span(0, base, Tone::Rgb(GENERATED))] });
    }
    fit(rows, DETAILED_COLUMNS)
}

/// A span's width in columns: a head row's first span's characters are
/// twice the size, two columns each.
fn span_columns(row: &Row, n: usize) -> u16 {
    let big = if row.band == Band::Head && n == 0 { 2 } else { 1 };
    row.spans[n].text.chars().count() as u16 * big
}

/// Of a row laid out `laid` columns wide, the span set at its right edge
/// ([`right`]): the last span, ending at the edge, after another span or
/// standing off the left edge. None where the row has none.
fn right_span(row: &Row, laid: u16) -> Option<usize> {
    let n = row.spans.len().checked_sub(1)?;
    let at_edge = row.spans[n].column + span_columns(row, n) == laid;
    (at_edge && (n > 0 || row.spans[n].column > 0)).then_some(n)
}

/// The columns a row needs: its spans from the left, then a column, then
/// the span set at the right, if any; a graph's row [`GRAPH_COLUMNS`].
fn row_needs(row: &Row, laid: u16) -> u16 {
    if matches!(row.band, Band::Bars(_)) {
        return GRAPH_COLUMNS;
    }
    let right = right_span(row, laid);
    let left = (0..row.spans.len())
        .filter(|&n| Some(n) != right)
        .map(|n| row.spans[n].column + span_columns(row, n))
        .max();
    match (left, right) {
        (Some(left), Some(n)) => left + 1 + span_columns(row, n),
        (None, Some(n)) => span_columns(row, n),
        (left, None) => left.unwrap_or(0),
    }
}

/// The panel of `rows`, laid out `laid` columns wide, made as wide as its
/// widest row needs ([`row_needs`]) and no wider: the spans set at the
/// right edge move to the new edge, the rest stay. Text no row could fit
/// on `laid` columns widens the panel instead of being cut.
fn fit(mut rows: Vec<Row>, laid: u16) -> Panel {
    let columns = rows.iter().map(|r| row_needs(r, laid)).max().unwrap_or(0).max(1);
    for row in &mut rows {
        if let Some(n) = right_span(row, laid) {
            row.spans[n].column = columns - span_columns(row, n);
        }
    }
    Panel { columns, rows }
}

// ---------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------

/// A picture of the overlay's: premultiplied RGBA, a texel each `u32`
/// (red the low byte), rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub texels: Vec<u32>,
}

impl Image {
    fn blank(width: u32, height: u32) -> Image {
        Image { width, height, texels: vec![0; (width * height) as usize] }
    }

    /// The bytes as a texture of `R8G8B8A8` holds them.
    pub fn bytes(&self) -> Vec<u8> {
        self.texels.iter().flat_map(|t| t.to_le_bytes()).collect()
    }
}

fn texel(colour: [u8; 3], alpha: u8) -> u32 {
    let p = |c: u8| (u32::from(c) * u32::from(alpha) + 127) / 255;
    p(colour[0]) | p(colour[1]) << 8 | p(colour[2]) << 16 | u32::from(alpha) << 24
}

/// Where in a panel's picture its graph's strip goes (x, y, width, height).
pub type Rect = (u32, u32, u32, u32);

/// A panel drawn: its picture, with the graph's row left clear, and where
/// that row is.
#[derive(Debug, Clone)]
pub struct Drawn {
    pub image: Image,
    pub graph: Option<Rect>,
}

/// Draws `panel` with the font's pixels `k` across (graph row `graph`, if
/// any, left clear for the strip), from nothing ([`Drawer::draw`]).
pub fn draw(panel: &Panel, graph: Option<usize>, k: u32) -> Drawn {
    draw_at_least(panel, graph, k, 0)
}

/// [`draw`], the picture `least` wide at least before scaling ([`width`]
/// gives a panel's own), the space past its text at the right.
pub fn draw_at_least(panel: &Panel, graph: Option<usize>, k: u32, least: u32) -> Drawn {
    let mut drawer = Drawer::default();
    let drawn = drawer.draw_at_least(panel, graph, k, least);
    drop(drawer);
    Arc::unwrap_or_clone(drawn)
}

/// A panel's own width before scaling (the font's pixels across at 2 are
/// the same number of the picture's): its text's ink and the margin on
/// either side.
pub fn width(panel: &Panel) -> u32 {
    super::frame(panel, &Look::hud(2, 0)).w
}

/// A glyph at one size, ready to lay: the runs of its pixels and of its
/// outline's, each (row, first column, past the last) from the glyph's top
/// left corner.
struct Tile {
    set: Vec<(i32, i32, i32)>,
    outline: Vec<(i32, i32, i32)>,
}

/// The runs of `w` x `h` pixels where `at` is true, each moved by `offset`.
fn runs(w: usize, h: usize, at: impl Fn(usize, usize) -> bool, offset: i32) -> Vec<(i32, i32, i32)> {
    let mut out = Vec::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !at(x, y) {
                x += 1;
                continue;
            }
            let from = x;
            while x < w && at(x, y) {
                x += 1;
            }
            out.push((y as i32 + offset, from as i32 + offset, x as i32 + offset));
        }
    }
    out
}

impl Tile {
    /// `c` with the font's pixels `size` across (`super::font::crisp`), and
    /// its outline: the pixels not of the glyph within `ring` of one that is.
    fn new(c: char, size: usize, ring: usize) -> Tile {
        let (w, h, set) = super::font::crisp(c, size);
        let r = ring as i64;
        let set_at = |x: i64, y: i64| {
            (0..w as i64).contains(&x) && (0..h as i64).contains(&y) && set[y as usize * w + x as usize]
        };
        let outline = runs(
            w + 2 * ring,
            h + 2 * ring,
            |x, y| {
                let (x, y) = (x as i64 - r, y as i64 - r);
                !set_at(x, y) && (-r..=r).any(|dy| (-r..=r).any(|dx| set_at(x + dx, y + dy)))
            },
            -(ring as i32),
        );
        Tile { set: runs(w, h, |x, y| set[y * w + x], 0), outline }
    }
}

/// Draws the overlay's panels, keeping from one to the next what need not
/// be drawn again: each glyph and its outline at each size it was drawn
/// at, and the last panel's picture, whose rows the next panel did not
/// change it keeps as they are. Its pictures are those
/// [`draw_plainly`] draws (a test holds it to that).
#[derive(Default)]
pub(crate) struct Drawer {
    /// By character, the font's pixels across (`k`) and the glyph's size
    /// (1, or 2 for a head row's first span).
    glyphs: std::collections::HashMap<(char, u32, u32), Tile>,
    /// The last panel, its graph's row, the font's pixels across, where it
    /// stood in its picture, and the picture.
    last: Option<(Panel, Option<usize>, u32, super::Frame, Arc<Drawn>)>,
    /// Rows drawn by the last [`Drawer::draw`] (the rest were kept).
    pub(crate) rows_drawn: usize,
}

impl Drawer {
    /// [`draw`]: `panel` at `k`; where the last panel had the same rows
    /// (bands) at the same size and place, only the rows whose text changed
    /// are drawn anew over a copy of its picture.
    pub(crate) fn draw(&mut self, panel: &Panel, graph: Option<usize>, k: u32) -> Arc<Drawn> {
        self.draw_at_least(panel, graph, k, 0)
    }

    /// [`Drawer::draw`], `least` wide at least ([`draw_at_least`]).
    pub(crate) fn draw_at_least(&mut self, panel: &Panel, graph: Option<usize>, k: u32, least: u32) -> Arc<Drawn> {
        let k = k.max(1);
        let look = Look::hud(k, least);
        let supported = |band: &Band| match band {
            Band::Plain | Band::Head | Band::Title => true,
            Band::Bars(bars) => bars.is_empty(),
            Band::Selected | Band::Rule | Band::Meter { .. } => false,
        };
        if !panel.rows.iter().all(|r| supported(&r.band)) {
            self.last = None;
            self.rows_drawn = panel.rows.len();
            return Arc::new(draw_plainly_at_least(panel, graph, k, least));
        }
        let frame = super::frame(panel, &look);
        let (width, height) = (look.px(frame.w).max(1), look.px(frame.h).max(1));
        let mut tops = Vec::with_capacity(panel.rows.len());
        let mut y = frame.y;
        for row in &panel.rows {
            tops.push(y);
            y += super::row_height(&row.band, &look);
        }
        let Drawer { glyphs, last, rows_drawn } = self;
        let kept = last.as_ref().filter(|(p, g, lk, lf, d)| {
            *lk == k
                && *g == graph
                && *lf == frame
                && p.columns == panel.columns
                && p.rows.len() == panel.rows.len()
                && p.rows.iter().zip(&panel.rows).all(|(a, b)| a.band == b.band)
                && (d.image.width, d.image.height) == (width, height)
        });
        let ground = texel(GROUND, GROUND_ALPHA);
        let (mut image, kept_rows) = match kept {
            Some((p, _, _, _, d)) => (d.image.clone(), Some(&p.rows)),
            None => {
                let mut image = Image::blank(width, height);
                image.texels.fill(ground);
                (image, None)
            }
        };
        let fill = |image: &mut Image, x0: u32, y0: u32, x1: u32, y1: u32, t: u32| {
            let (x0, x1) = (x0.min(width), x1.min(width));
            if x0 < x1 {
                for y in y0..y1.min(height) {
                    let at = (y * width) as usize;
                    image.texels[at + x0 as usize..at + x1 as usize].fill(t);
                }
            }
        };
        let lay = |image: &mut Image, x: i32, y: i32, runs: &[(i32, i32, i32)], t: u32| {
            for &(dy, a, b) in runs {
                let row = y + dy;
                if row < 0 || row >= height as i32 {
                    continue;
                }
                let (a, b) = ((x + a).clamp(0, width as i32), (x + b).clamp(0, width as i32));
                if a < b {
                    let at = (row as u32 * width) as usize;
                    image.texels[at + a as usize..at + b as usize].fill(t);
                }
            }
        };
        let ring = if k >= 4 { 2 } else { 1 };
        let one = look.px(1).max(1);
        *rows_drawn = 0;
        for (i, row) in panel.rows.iter().enumerate() {
            if kept_rows.is_some_and(|rows| rows[i] == *row) {
                continue;
            }
            *rows_drawn += 1;
            let rh = super::row_height(&row.band, &look);
            let (y0, y1) = (look.px(tops[i]), look.px(tops[i] + rh));
            if kept_rows.is_some() {
                fill(&mut image, 0, y0, width, y1, ground);
            }
            match row.band {
                Band::Title => fill(&mut image, one, y0, width - one, y1, texel(super::TITLE_BAND, 255)),
                Band::Head | Band::Plain => {}
                // The graph's row: left clear below.
                _ => continue,
            }
            // As `super::raster` places text: glyphs in the middle of their
            // row; in a head row the first span's twice the size and the
            // others on its baseline. Every outline of the row first, then
            // every glyph over them.
            let head = row.band == Band::Head;
            let first = tops[i] + rh.saturating_sub(super::GLYPH_H * if head { 2 } else { 1 }) / 2;
            let mut placed: Vec<(i32, i32, (char, u32, u32), u32)> = Vec::new();
            for (n, span) in row.spans.iter().enumerate() {
                let (big, at) = match (head, n) {
                    (true, 0) => (2, first),
                    (true, _) => (1, first + 14),
                    (false, _) => (1, first),
                };
                let colour = texel(super::tone(span.tone), 255);
                for (j, c) in span.text.chars().enumerate() {
                    let column = u32::from(span.column) + j as u32 * big;
                    if column + big > u32::from(panel.columns) {
                        break;
                    }
                    if c == ' ' {
                        continue;
                    }
                    let left = frame.x + column * super::CELL_W + big;
                    let key = (c, k, big);
                    glyphs.entry(key).or_insert_with(|| Tile::new(c, (k * big) as usize, ring));
                    placed.push((look.px(left) as i32, look.px(at) as i32, key, colour));
                }
            }
            for &(x, y, key, _) in &placed {
                lay(&mut image, x, y, &glyphs[&key].outline, texel([0, 0, 0], 255));
            }
            for &(x, y, key, colour) in &placed {
                lay(&mut image, x, y, &glyphs[&key].set, colour);
            }
        }
        let rect = graph.map(|index| {
            let rh = super::row_height(&panel.rows[index].band, &look);
            let (x0, x1) = (look.px(frame.left), look.px(frame.right));
            let (y0, y1) = (look.px(tops[index]), look.px(tops[index] + rh).min(height));
            (x0, y0, x1 - x0, y1 - y0)
        });
        if let Some((x, y, w, h)) = rect {
            fill(&mut image, x, y, x + w, y + h, 0);
        }
        let drawn = Arc::new(Drawn { image, graph: rect });
        *last = Some((panel.clone(), graph, k, frame, drawn.clone()));
        drawn
    }
}

/// Draws `panel` with the font's pixels `k` across, plainly: the overlay
/// module's raster at the overlay's look, every pixel made anew (what
/// [`Drawer`] must draw; it draws a panel with rows it does not know so).
pub(crate) fn draw_plainly(panel: &Panel, graph: Option<usize>, k: u32) -> Drawn {
    draw_plainly_at_least(panel, graph, k, 0)
}

/// [`draw_plainly`], `least` wide at least ([`draw_at_least`]).
pub(crate) fn draw_plainly_at_least(panel: &Panel, graph: Option<usize>, k: u32, least: u32) -> Drawn {
    let look = Look::hud(k, least);
    let picture = super::raster(panel, look);
    let mut image = Image::blank(picture.width, picture.height);
    for (i, (&c, &a)) in picture.pixels.iter().zip(&picture.alpha).enumerate() {
        image.texels[i] = texel(c, a);
    }
    let rect = graph.map(|index| {
        let frame = super::frame(panel, &look);
        let mut y = frame.y;
        for row in &panel.rows[..index] {
            y += super::row_height(&row.band, &look);
        }
        let h = super::row_height(&panel.rows[index].band, &look);
        let (x0, x1) = (look.px(frame.left), look.px(frame.right));
        let (y0, y1) = (look.px(y), look.px(y + h).min(picture.height));
        (x0, y0, x1 - x0, y1 - y0)
    });
    if let Some((x, y, w, h)) = rect {
        for row in y..y + h {
            let at = (row * image.width + x) as usize;
            image.texels[at..at + w as usize].fill(0);
        }
    }
    Drawn { image, graph: rect }
}

/// The graph's strip, `width` x `height`: a bar for each of the last
/// frames (`times`: milliseconds, and whether a draw waited for its
/// pipeline in it), the newest against the right edge, over the panel's
/// ground; the target frame time a dim line across. A bar is green to the
/// target (within 5%), amber to twice it, red past it, violet where a draw
/// waited for its pipeline. The scale's top is the longest of the frames
/// shown, twice the target, or 33.3 ms.
pub fn strip(times: &[(f32, bool)], target_fps: f32, width: u32, height: u32, k: u32) -> Image {
    let mut image = Image::blank(width, height);
    image.texels.fill(texel(GROUND, GROUND_ALPHA));
    let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, colour: [u8; 3]| {
        for y in y0.min(height)..y1.min(height) {
            let at = (y * width) as usize;
            image.texels[at + x0.min(width) as usize..at + x1.min(width) as usize].fill(texel(colour, 255));
        }
    };
    let k = k.max(1);
    let (bar, gap) = (k, (k / 2).max(1));
    let slot = bar + gap;
    let shown = times.len().min((width / slot) as usize);
    let target_ms = 1000.0 / target_fps.max(1.0);
    let top = times[times.len() - shown..].iter().map(|t| t.0).fold(2.0 * target_ms, f32::max).max(1000.0 / 30.0);
    let line = (k / 2).max(1);
    let usable = height.saturating_sub(line);
    // The target's line, under the bars.
    let at = height - line - ((target_ms / top) * usable as f32).round() as u32;
    fill(0, at.saturating_sub(line), width, at, DIM_LINE);
    let mut x = width - shown as u32 * slot + gap;
    for &(ms, waited) in &times[times.len() - shown..] {
        let colour = if waited {
            VIOLET
        } else if ms <= target_ms * 1.05 {
            GREEN
        } else if ms <= 2.0 * target_ms {
            AMBER
        } else {
            RED
        };
        let tall = ((ms / top).clamp(0.0, 1.0) * usable as f32).round().max(1.0) as u32;
        fill(x, height - line - tall, x + bar, height - line, colour);
        x += slot;
    }
    // The baseline.
    fill(0, height - line, width, height, DIM_LINE);
    image
}

/// `over` laid over `under` at (x, y), premultiplied.
pub fn compose(under: &Image, over: &Image, x: u32, y: u32) -> Image {
    let mut out = under.clone();
    for row in 0..over.height.min(under.height.saturating_sub(y)) {
        for column in 0..over.width.min(under.width.saturating_sub(x)) {
            let o = over.texels[(row * over.width + column) as usize];
            let at = ((y + row) * under.width + x + column) as usize;
            let u = out.texels[at];
            let keep = 255 - (o >> 24);
            out.texels[at] = (0..4).fold(0, |v, n| {
                let channel = |t: u32| (t >> (8 * n)) & 0xFF;
                v | (channel(o) + (channel(u) * keep + 127) / 255).min(255) << (8 * n)
            });
        }
    }
    out
}

/// Where the panel stands: its top left corner in an output of `output`,
/// for a picture of `size`, `inset` pixels from the corner's edges.
pub fn place(corner: Corner, size: (u32, u32), output: (u32, u32), inset: u32) -> Option<(u32, u32)> {
    let (w, h) = size;
    if w + 2 * inset > output.0 || h + 2 * inset > output.1 {
        return None;
    }
    Some(match corner {
        Corner::TopLeft => (inset, inset),
        Corner::TopRight => (output.0 - w - inset, inset),
        Corner::BottomLeft => (inset, output.1 - h - inset),
        Corner::BottomRight => (output.0 - w - inset, output.1 - h - inset),
    })
}

/// Between the panel and the output's edges, before scaling (as the
/// corner panel's).
const INSET: u32 = 16;

// ---------------------------------------------------------------------
// The running overlay
// ---------------------------------------------------------------------

/// The settings, read once.
struct Config {
    start: Setting,
    corner: Corner,
    scale: Option<u32>,
    keys: Keys,
}

fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let read = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let warn = |name: &str, e: String| tracing::warn!("performance overlay: {name} not taken: {e}");
        let start = read("LARP_OVERLAY")
            .and_then(|v| read_level(&v).map_err(|e| warn("LARP_OVERLAY", e)).ok())
            .map(|(setting, skipped)| {
                if let Some(skipped) = skipped {
                    tracing::warn!("performance overlay: LARP_OVERLAY: {skipped}");
                }
                setting
            })
            .unwrap_or(Setting { level: Level::Fps, custom: Items::NONE });
        let corner = read("LARP_OVERLAY_POS")
            .and_then(|v| parse_corner(&v).map_err(|e| warn("LARP_OVERLAY_POS", e)).ok())
            .unwrap_or(Corner::TopLeft);
        let scale =
            read("LARP_OVERLAY_SCALE").and_then(|v| parse_scale(&v).map_err(|e| warn("LARP_OVERLAY_SCALE", e)).ok().flatten());
        let keys = read("LARP_OVERLAY_KEYS")
            .and_then(|v| parse_keys(&v).map_err(|e| warn("LARP_OVERLAY_KEYS", e)).ok())
            .unwrap_or_default();
        tracing::info!(
            level = start.level.name(),
            corner = ?corner,
            scale = scale.map_or("auto: by the lines seen".to_owned(), |s| s.to_string()),
            "performance overlay: settings"
        );
        Config { start, corner, scale, keys }
    })
}

/// The level now ([`Level`] as a byte); [`UNREAD`] until the settings
/// were read.
static LEVEL: AtomicU8 = AtomicU8::new(UNREAD);
const UNREAD: u8 = u8::MAX;
/// The last level that was not off, for the toggle.
static LAST_ON: AtomicU8 = AtomicU8::new(Level::Fps as u8);

/// The level now.
pub fn level() -> Level {
    let l = LEVEL.load(Ordering::Acquire);
    if l != UNREAD {
        return Level::from_u8(l);
    }
    let start = config().start.level;
    let _ = LEVEL.compare_exchange(UNREAD, start as u8, Ordering::AcqRel, Ordering::Acquire);
    if start != Level::Off {
        LAST_ON.store(start as u8, Ordering::Relaxed);
    }
    Level::from_u8(LEVEL.load(Ordering::Acquire))
}

/// Whether the overlay shows: the one thing read while it is off.
pub(crate) fn on() -> bool {
    level() != Level::Off
}

/// Sets the level; a level that is not off shows its name for a second.
/// On again after Off, the frames are counted anew: the time it was off is
/// no frame (nor a stall), and the figures before it are gone.
pub fn set_level(new: Level) {
    let was = level();
    let restart = || {
        lock(&SAMPLER).restart();
        TURNED_ON.fetch_add(1, Ordering::AcqRel);
    };
    switch_level(was, new, restart, || LEVEL.store(new as u8, Ordering::Release));
    if new != Level::Off {
        LAST_ON.store(new as u8, Ordering::Relaxed);
    }
    if new != was {
        tracing::info!(level = new.name(), "performance overlay: level");
        if new != Level::Off {
            *lock(&FLASH) = Some((new, Instant::now() + FLASH_FOR));
        }
        wake();
    }
}

/// Times the overlay went on again after Off, for the panel's thread.
static TURNED_ON: AtomicU64 = AtomicU64::new(0);

/// Stores the level `new` (`store`), `was` the level before it; on again
/// after Off, the frames are counted anew (`restart`) first. A present
/// notes frames only once it sees the overlay on, so none is noted between
/// the two; were the level stored first, a present could see it on and
/// note a frame from the last before Off across the gap, a stall the
/// restart would keep.
fn switch_level(was: Level, new: Level, restart: impl FnOnce(), store: impl FnOnce()) {
    if new != Level::Off && was == Level::Off {
        restart();
    }
    store();
}

/// How long a new level's name shows.
const FLASH_FOR: Duration = Duration::from_secs(1);
static FLASH: Mutex<Option<(Level, Instant)>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static FILTER: Mutex<KeyFilter> = Mutex::new(KeyFilter { taken: [0; 4] });
/// The keys taken now, for the polled keyboard ([`taken_in_poll`]).
static TAKEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// For the procedure of the window the picture is shown in, before the
/// title or its input sees `message`: true if it is one of the overlay's
/// keys (which then goes no further).
pub fn key(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    if !matches!(message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_KILLFOCUS) {
        return false;
    }
    if !crate::host::is_shown_window(hwnd) {
        return false;
    }
    let keys = config().keys;
    let (taken, action) = {
        let mut filter = lock(&FILTER);
        let verdict = filter.message(&keys, message, wparam, lparam, |m| {
            use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
            // SAFETY: a plain query of this thread's key state.
            m.vk() != 0 && unsafe { GetKeyState(i32::from(m.vk())) } < 0
        });
        for (i, t) in TAKEN.iter().enumerate() {
            t.store(filter.taken[i], Ordering::Relaxed);
        }
        verdict
    };
    match action {
        Some(Action::Toggle) => set_level(toggled(level(), Level::from_u8(LAST_ON.load(Ordering::Relaxed)))),
        Some(Action::Cycle) => set_level(cycled(level(), !config().start.custom.is_empty())),
        None => {}
    }
    taken
}

/// For the polled keyboard: leaves out of `keys` (the keys held, each
/// key's virtual key by `vk`) those that are the overlay's, which the title
/// is not given: a key a match took and still held, or a chord's key held
/// with its modifier. Nothing is allocated: the keyboard is polled many
/// times a second, the overlay on or off.
pub fn leave_out_taken<T>(keys: &mut Vec<T>, vk: impl Fn(&T) -> u8) {
    // The keys held, a bit each.
    let mut down = [0u64; 4];
    for k in keys.iter() {
        let v = vk(k);
        down[usize::from(v >> 6)] |= 1 << (v & 63);
    }
    let held = |v: u8| down[usize::from(v >> 6)] & 1 << (v & 63) != 0;
    let chords = config().keys;
    keys.retain(|k| {
        let v = vk(k);
        TAKEN[usize::from(v >> 6)].load(Ordering::Relaxed) & 1 << (v & 63) == 0 && !chord_held(&chords, v, held)
    });
}

/// Whether `vk` is one of `keys`' chords' keys and that chord's modifier
/// is held (`held`, by its virtual key).
pub fn chord_held(keys: &Keys, vk: u8, held: impl Fn(u8) -> bool) -> bool {
    [keys.toggle, keys.cycle].iter().any(|c| c.key == vk && (c.modifier == Modifier::None || held(c.modifier.vk())))
}

/// The frame-rate target as f32 bits: the title's frame-rate cap, 60
/// until it is known.
static TARGET: AtomicU32 = AtomicU32::new(0x4270_0000); // 60.0

/// The title's frame-rate cap, as its settings take it.
pub fn set_target_fps(fps: f32) {
    if fps.is_finite() && fps > 0.0 {
        TARGET.store(fps.to_bits(), Ordering::Relaxed);
    }
}

fn target() -> f32 {
    f32::from_bits(TARGET.load(Ordering::Relaxed))
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the submitting thread's preparing and waiting (ms a frame),
/// the card's busy share (percent), the frame time, draws and draws
/// dropped for want of a pipeline a frame.
static SECOND: [AtomicU32; 6] = [const { AtomicU32::new(u32::MAX) }; 6];

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(prepare_ms: f64, wait_ms: f64, busy_percent: f64, frame_ms: f64, draws: f64, dropped: f64) {
    if !on() {
        return;
    }
    for (slot, v) in SECOND.iter().zip([prepare_ms, wait_ms, busy_percent, frame_ms, draws, dropped]) {
        slot.store((v as f32).to_bits(), Ordering::Relaxed);
    }
}

fn second_figure(i: usize) -> Option<f32> {
    Some(f32::from_bits(SECOND[i].load(Ordering::Relaxed))).filter(|v| !v.is_nan())
}

/// What the present notes of the title's frames, while the overlay shows.
struct Sampler {
    last: Option<Instant>,
    /// The frames of the last [`LOW_WINDOW`], oldest first: when each
    /// ended, its time (ms), and whether a draw waited for its pipeline.
    frames: VecDeque<(Instant, f32, bool)>,
    /// The usual frame time, smoothed.
    usual_ms: f32,
    /// The waits counted elsewhere as last read ([`crate::pipeline`]'s
    /// draws waiting for pipelines, the texture drains, the submitting
    /// thread's waits for the card; microseconds, each taken back to 0 by
    /// the frame line once a second).
    seen: [u64; 3],
    stall: Option<(Instant, f32, Cause)>,
}

static SAMPLER: Mutex<Sampler> = Mutex::new(Sampler::new());

/// Frames counted, and microseconds the overlay took on the present's
/// threads and on its own, since the start.
static FRAMES: AtomicU64 = AtomicU64::new(0);
pub(crate) static PRESENT_US: AtomicU64 = AtomicU64::new(0);
static OWN_US: AtomicU64 = AtomicU64::new(0);

/// One of the title's frames reached the present (`host`'s meter).
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let started = Instant::now();
    start_thread();
    let waits = [
        crate::pipeline::waited_us_now(),
        crate::texevents::drain_us_now(),
        crate::host::card_wait_us_now(),
    ];
    lock(&SAMPLER).note(started, waits);
    FRAMES.fetch_add(1, Ordering::Relaxed);
    PRESENT_US.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
}

impl Sampler {
    const fn new() -> Sampler {
        Sampler { last: None, frames: VecDeque::new(), usual_ms: 0.0, seen: [0; 3], stall: None }
    }

    /// Counts the frames anew, from the next: no last frame, none kept, no
    /// usual time. The last stall stays (it was one).
    fn restart(&mut self) {
        self.last = None;
        self.frames.clear();
        self.usual_ms = 0.0;
    }

    /// A frame ended at `now`, the waits counted elsewhere standing at
    /// `waits` ([`Sampler::seen`]).
    fn note(&mut self, now: Instant, waits: [u64; 3]) {
        let s = self;
        // A count taken back to 0 since it was read starts over.
        let mut delta = [0u64; 3];
        for i in 0..3 {
            delta[i] = if waits[i] >= s.seen[i] { waits[i] - s.seen[i] } else { waits[i] };
        }
        s.seen = waits;
        if let Some(last) = s.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            let waited = delta[0] >= 1000;
            s.frames.push_back((now, ms, waited));
            while s.frames.front().is_some_and(|f| now.duration_since(f.0) > LOW_WINDOW) || s.frames.len() > 20_000 {
                s.frames.pop_front();
            }
            if s.usual_ms > 0.0 && is_stall(ms, s.usual_ms) {
                let cause = stall_cause(ms - s.usual_ms, delta[0], delta[1], delta[2]);
                s.stall = Some((now, ms, cause));
            }
            // The usual time follows the frames slowly, a stall moving it
            // no more than a frame four times the usual would.
            s.usual_ms = if s.usual_ms == 0.0 {
                ms.min(100.0)
            } else {
                s.usual_ms + (ms.min(4.0 * s.usual_ms) - s.usual_ms) * 0.05
            };
        }
        s.last = Some(now);
    }
}

/// The last frames for the graph, at most `n`, oldest first.
pub(crate) fn graph_frames(n: usize) -> Vec<(f32, bool)> {
    let s = lock(&SAMPLER);
    let skip = s.frames.len().saturating_sub(n);
    s.frames.iter().skip(skip).map(|f| (f.1, f.2)).collect()
}

/// The panel drawn last by the overlay's thread, numbered.
pub(crate) struct Body {
    pub(crate) number: u64,
    pub(crate) drawn: Arc<Drawn>,
    /// The font's pixels across it was drawn at.
    pub(crate) k: u32,
}

static BODY: Mutex<Option<Arc<Body>>> = Mutex::new(None);

/// The panel to show, if one was drawn.
pub(crate) fn body() -> Option<Arc<Body>> {
    lock(&BODY).clone()
}

/// The output's size the present last drew into, packed (width << 32 |
/// height); 0 before the first.
static OUTPUT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_output(width: u32, height: u32) {
    OUTPUT.store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
}

/// The font's pixels across for the output now. `auto` reads the height
/// the picture is shown at: the window's client area in its monitor's
/// pixels (`crate::host::shown_dpi`), which is what the player sees when
/// Windows shrinks or stretches the swap chain into the window.
fn pixels_across() -> u32 {
    let height = (OUTPUT.load(Ordering::Relaxed) & 0xFFFF_FFFF) as u32;
    let height = if height == 0 { 1080 } else { height };
    if let Some(scale) = config().scale {
        return pixel_size(scale);
    }
    let seen = crate::host::shown_dpi().map_or(0, |(_, client_height)| client_height);
    let scale = auto_scale(height, seen);
    note_auto(height, seen, scale);
    pixel_size(scale)
}

/// The last auto size said in the log, packed (picture's lines, lines
/// seen, scale).
static AUTO_SAID: AtomicU64 = AtomicU64::new(0);

/// Says the auto size once each time it, or what it was picked from,
/// changes.
fn note_auto(height: u32, seen: u32, scale: u32) {
    let packed = u64::from(height) << 40 | u64::from(seen & 0xF_FFFF) << 16 | u64::from(scale);
    if AUTO_SAID.swap(packed, Ordering::Relaxed) != packed {
        let seen = if seen == 0 { "not known".to_owned() } else { seen.to_string() };
        tracing::info!(picture_lines = height, lines_seen = %seen, scale, "performance overlay: auto size");
    }
}

/// The panel's configured corner (`LARP_OVERLAY_POS`, default `TopLeft`).
pub fn corner() -> Corner {
    config().corner
}

/// The overlay's configured toggle and cycle keys (`LARP_OVERLAY_KEYS`).
pub fn keys() -> Keys {
    config().keys
}

/// The panel's corner and its inset in pixels, for the pass.
pub(crate) fn corner_and_inset(k: u32) -> (Corner, u32) {
    (config().corner, INSET * k / 2)
}

static WAKE: Condvar = Condvar::new();
static WAKE_LOCK: Mutex<bool> = Mutex::new(false);

fn wake() {
    *lock(&WAKE_LOCK) = true;
    WAKE.notify_all();
}

/// How often the text is made anew.
const REFRESH: Duration = Duration::from_millis(250);

/// Starts the overlay's thread, once; it sleeps while the overlay is off.
fn start_thread() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-overlay".into()).spawn(run);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "performance overlay: no thread of its own; nothing is shown");
        }
    });
}

fn run() {
    let mut maker = Maker::default();
    loop {
        {
            let mut woken = lock(&WAKE_LOCK);
            loop {
                if on() {
                    // Sleeps the refresh, or less if woken (a level changed).
                    let (w, _) = WAKE.wait_timeout(woken, REFRESH).unwrap_or_else(|e| e.into_inner());
                    woken = w;
                    *woken = false;
                    break;
                }
                woken = WAKE.wait(woken).unwrap_or_else(|e| e.into_inner());
                *woken = false;
            }
        }
        if !on() {
            *lock(&BODY) = None;
            continue;
        }
        let started = Instant::now();
        maker.make();
        OWN_US.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// How long a narrower panel must have fitted, at every refresh, before
/// the panel is drawn narrower.
pub const NARROWER_AFTER: Duration = Duration::from_secs(2);

/// The panel's width, held so that a figure that comes and goes across a
/// digit (a rate about 100) does not change it at every refresh: wider at
/// once, narrower only once the narrower width has fitted for
/// [`NARROWER_AFTER`] in a row. Another level starts anew.
#[derive(Debug, Default)]
pub struct Steady {
    level: Option<Level>,
    /// The widths of the refreshes before scaling, each with when it began
    /// (the refresh before had another), oldest first: a width goes once
    /// the one after it began [`NARROWER_AFTER`] ago.
    seen: VecDeque<(Instant, u32)>,
}

impl Steady {
    /// The width to draw at `now` a panel of `level` whose own width is
    /// `own`: the widest of the widths not yet gone, `own` among them.
    pub fn width(&mut self, level: Level, own: u32, now: Instant) -> u32 {
        if self.level != Some(level) {
            self.seen.clear();
            self.level = Some(level);
        }
        if self.seen.back().is_none_or(|&(_, w)| w != own) {
            self.seen.push_back((now, own));
        }
        while self.seen.len() > 1 && now.saturating_duration_since(self.seen[1].0) >= NARROWER_AFTER {
            self.seen.pop_front();
        }
        self.seen.iter().map(|&(_, w)| w).max().unwrap_or(own)
    }

    /// Forgets the widths seen (the overlay on again after Off).
    pub fn forget(&mut self) {
        self.seen.clear();
    }
}

/// What the overlay's thread keeps from one panel to the next.
#[derive(Default)]
struct Maker {
    number: u64,
    drawer: Drawer,
    steady: Steady,
    shaders: ShaderLine,
    /// Pipelines made so far, by when (the last second's), for their rate.
    made: VecDeque<(Instant, u64)>,
    /// Presents counted so far, by when, for the rate shown.
    presents: VecDeque<(Instant, u64)>,
    /// The cost's counts at the last refreshes (frames, present µs, own µs).
    cost: VecDeque<(u64, u64, u64)>,
    /// Whether frame generation ran at the last refresh.
    generating: bool,
    /// [`TURNED_ON`] as last read.
    turned_on: u64,
}

/// Keeps the samples of the last second (and one before it) in `q`.
fn keep_second<T>(q: &mut VecDeque<(Instant, T)>, now: Instant) {
    while q.len() > 2 && now.duration_since(q[1].0) >= Duration::from_secs(1) {
        q.pop_front();
    }
}

fn per_second(q: &VecDeque<(Instant, u64)>) -> Option<f32> {
    let (&(t0, c0), &(t1, c1)) = (q.front()?, q.back()?);
    let s = t1.duration_since(t0).as_secs_f32();
    (s > 0.1).then(|| c1.saturating_sub(c0) as f32 / s)
}

impl Maker {
    fn make(&mut self) {
        let level = level();
        let now = Instant::now();
        let f = self.figures(level, now);
        let Some((panel, graph)) = panel(level, config().start.custom, &f) else {
            *lock(&BODY) = None;
            return;
        };
        let k = pixels_across();
        let least = self.steady.width(level, width(&panel), now);
        let drawn = self.drawer.draw_at_least(&panel, graph, k, least);
        self.number += 1;
        *lock(&BODY) = Some(Arc::new(Body { number: self.number, drawn, k }));
    }

    fn figures(&mut self, level: Level, now: Instant) -> Figures {
        let items = match level {
            Level::Fps => Items::NONE.with(Item::Fps),
            Level::Simple => Items::SIMPLE,
            Level::Custom => config().start.custom,
            _ => Items::ALL,
        };
        self.turned_on(TURNED_ON.load(Ordering::Acquire));
        let mut f = Figures { target: target(), ..Figures::default() };
        // The 1% low's frame times, copied under the sampler's lock (which
        // the present takes each frame) and sorted in that copy after it is
        // let go.
        let mut times = Vec::new();
        {
            let s = lock(&SAMPLER);
            // The last second's frames.
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &(_, ms, _) in s.frames.iter().rev() {
                if sum >= 1000.0 {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            if n > 0 {
                f.fps = Some(n as f32 * 1000.0 / sum);
                f.frame_ms = Some(sum / n as f32);
            }
            if items.has(Item::Low) {
                times.extend(s.frames.iter().map(|x| x.1));
            }
            f.stall = s.stall.map(|(at, ms, cause)| (ms, cause, now.duration_since(at).as_secs() as u32));
        }
        if items.has(Item::Low) {
            f.low = one_percent_low(&mut times);
        }
        f.flash = lock(&FLASH).filter(|&(_, until)| now < until).map(|(l, _)| l);
        // Pipelines: those made a second over the last second, and the queue.
        let [made, loaded, _making, waiting] = crate::pipeline::host_counts();
        self.made.push_back((now, crate::pipeline::finished_total()));
        keep_second(&mut self.made, now);
        let made_rate = per_second(&self.made).unwrap_or(0.0);
        if items.has(Item::Shaders) {
            f.shaders = self.shaders.line(waiting, made_rate, now, crate::pipeline::emptied_at());
        }
        f.generation = self.generation(now, super::perf::presents(), crate::dlssfg::overlay_generation());
        if level == Level::Fps || level == Level::Simple {
            return f;
        }
        let ms = second_figure(3);
        if let (Some(prep), Some(wait)) = (second_figure(0), second_figure(1)) {
            f.cpu = Some([prep, wait]);
        }
        if items.has(Item::Cpu) {
            f.cpu_top3 = crate::frametime::overlay_top3();
        }
        if let (Some(busy), Some(ms)) = (second_figure(2), ms) {
            f.gpu = Some((busy / 100.0 * ms, busy));
        }
        f.draws = second_figure(4);
        f.pipelines = Some((made + loaded, waiting, second_figure(5).unwrap_or(0.0)));
        if items.has(Item::Vram)
            && let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups())
        {
            f.vram = Some((g[0][1], g[0][0]));
        }
        f.upscaler = crate::dlss::overlay_figures();
        // The cost a frame over the last refreshes: the present's share,
        // the overlay's thread, and the card's time for its pass.
        let counts = (FRAMES.load(Ordering::Relaxed), PRESENT_US.load(Ordering::Relaxed), OWN_US.load(Ordering::Relaxed));
        self.cost.push_back(counts);
        if self.cost.len() > 5 {
            self.cost.pop_front();
        }
        if let (Some(a), Some(b)) = (self.cost.front(), self.cost.back()) {
            let frames = b.0.saturating_sub(a.0);
            if frames > 0 {
                let us = b.1.saturating_sub(a.1) + b.2.saturating_sub(a.2);
                f.cost = Some((us as f32 / 1000.0 / frames as f32, pass::card_ms()));
            }
        }
        f
    }

    /// Frame generation's figures: the rate the swap chain shows, by the
    /// presents counted so far (`presents`, Streamline's own count of what
    /// it showed included), and the generator running and its multiple
    /// (`running`).
    fn generation(
        &mut self,
        now: Instant,
        presents: u64,
        running: Option<(crate::dlssfg::Generator, u32)>,
    ) -> Option<(&'static str, f32, u32)> {
        // Back after stepping aside (or first on): the presents before it
        // were not generated, so the rate counts anew, as the multiple does.
        if running.is_some() && !self.generating {
            self.presents.clear();
        }
        self.generating = running.is_some();
        self.presents.push_back((now, presents));
        keep_second(&mut self.presents, now);
        let (generator, multiple) = running?;
        Some((generator.name(), per_second(&self.presents)?, multiple))
    }

    /// [`TURNED_ON`] read as `count`: on again after Off since the last
    /// read, the rates' samples from before Off are forgotten, so they count
    /// from the next refresh, not across the time it was off.
    fn turned_on(&mut self, count: u64) {
        if count != self.turned_on {
            self.turned_on = count;
            self.made.clear();
            self.presents.clear();
            self.cost.clear();
            self.steady.forget();
        }
    }
}

#[cfg(test)]
mod tests;
