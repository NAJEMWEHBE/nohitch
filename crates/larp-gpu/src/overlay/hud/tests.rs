//! The performance overlay's tests: its settings (and the Control Deck's
//! contract for them), its keys, its levels, its figures, and its panel
//! for each level drawn from fixed figures and compared byte for byte
//! with the reference hashes in `refs.txt`.
//!
//! The references change only on purpose: run
//! `LARP_BLESS_OVERLAY=1 cargo test -p larp-gpu overlay::hud` (1 exactly;
//! refused where `CI` is set) to write `refs.txt` anew (and PNGs of every
//! panel, alone and over a light and a dark ground, into
//! `target/overlay-hud/` to look at); that run fails on purpose. Run again
//! without it to check them, then commit.

use super::*;

// ---- Settings ----

#[test]
fn the_levels_are_read_as_named() {
    for (value, level) in [
        ("off", Level::Off),
        ("fps", Level::Fps),
        ("simple", Level::Simple),
        ("detailed", Level::Detailed),
        (" Detailed ", Level::Detailed),
    ] {
        assert_eq!(parse_level(value).map(|s| s.level), Ok(level), "{value}");
    }
    assert!(parse_level("pro").is_err());
    assert!(parse_level("").is_err());
}

#[test]
fn a_custom_level_takes_the_items_named_in_any_order() {
    let s = parse_level("custom:vram,fps,gpu,cost").expect("custom");
    assert_eq!(s.level, Level::Custom);
    for item in [Item::Fps, Item::Gpu, Item::Vram, Item::Cost] {
        assert!(s.custom.has(item), "{item:?}");
    }
    assert!(!s.custom.has(Item::Low));
    let every: Vec<&str> = ITEMS.iter().map(|i| i.1).collect();
    assert_eq!(parse_level(&format!("custom:{}", every.join(","))).map(|s| s.custom), Ok(Items::ALL));
    assert!(parse_level("custom:").is_err());
    // The Deck's id is low1, not low: a list of no id the Runtime knows is
    // not taken (the level then falls back to FPS).
    assert!(parse_level("custom:low").unwrap_err().contains("low"));
    assert!(parse_level("custom:low1").unwrap().custom.has(Item::Low));
}

/// An id the Runtime does not know (a newer Deck's) is skipped, the rest
/// kept, with one warning naming every id skipped.
#[test]
fn an_unknown_custom_id_is_skipped_with_one_warning() {
    let (s, warning) = read_level("custom:fps,temperature,gpu,fan").expect("the known ids are kept");
    assert_eq!(s.level, Level::Custom);
    assert_eq!(s.custom, Items::NONE.with(Item::Fps).with(Item::Gpu));
    let warning = warning.expect("one warning");
    assert!(warning.contains("`temperature`") && warning.contains("`fan`"), "{warning}");
    assert_eq!(read_level("custom:fps,gpu").map(|(_, w)| w), Ok(None), "no warning when every id is known");
    assert_eq!(parse_level("custom:fps,temperature").map(|s| s.custom), Ok(Items::NONE.with(Item::Fps)));
    assert!(parse_level("custom:temperature").unwrap_err().contains("temperature"));
}

#[test]
fn corners_and_scales_are_read_as_named() {
    assert_eq!(parse_corner("top-left"), Ok(Corner::TopLeft));
    assert_eq!(parse_corner("top-right"), Ok(Corner::TopRight));
    assert_eq!(parse_corner("bottom-left"), Ok(Corner::BottomLeft));
    assert_eq!(parse_corner("bottom-right"), Ok(Corner::BottomRight));
    assert!(parse_corner("middle").is_err());
    assert_eq!(parse_scale("auto"), Ok(None));
    for s in SCALES {
        assert_eq!(parse_scale(&s.to_string()), Ok(Some(s)));
    }
    assert_eq!(parse_scale("150%"), Ok(Some(150)));
    assert!(parse_scale("300").is_err());
    assert!(parse_scale("90").is_err());
}

#[test]
fn the_scale_by_the_output_and_its_whole_pixels() {
    assert_eq!(default_scale(1080), 100);
    assert_eq!(default_scale(1440), 150);
    assert_eq!(default_scale(2160), 200);
    assert_eq!(default_scale(720), 100);
    assert_eq!([100, 125, 150, 200].map(pixel_size), [2, 3, 3, 4]);
}

/// `auto` sizes by the lines the player sees (the window's client area),
/// not by the swap chain's: a 4K picture shown in a 1440-line window is
/// drawn at 150, not 200. Every row: the picture's height, the height it is
/// shown at, the old auto size, the new one.
const AUTO_TABLE: [(u32, u32, u32, u32); 14] = [
    // Shown at the picture's own size: as before.
    (720, 720, 100, 100),
    (1080, 1080, 100, 100),
    (1440, 1440, 150, 150),
    (1600, 1600, 150, 150),
    (1800, 1800, 200, 200),
    (2160, 2160, 200, 200),
    // Shrunk into the window: by the lines seen, a font pixel at least a
    // pixel and a half on the screen.
    (2160, 1440, 200, 150),
    (2160, 1600, 200, 150),
    (2160, 1080, 200, 150),
    (1440, 1080, 150, 100),
    (2160, 720, 200, 200),
    // Stretched into a larger window: the picture's lines, as before (the
    // stretch already makes the panel larger on the screen).
    (1080, 1440, 100, 100),
    (1080, 2160, 100, 100),
    (1440, 2160, 150, 150),
];

#[test]
fn auto_sizes_by_the_height_the_player_sees() {
    // A 4K picture in a 1440p window: a 3840x2160 swap chain in a 2560x1440 one.
    assert_eq!(auto_scale(2160, 1440), 150);
    for (buffer, seen, old, new) in AUTO_TABLE {
        assert_eq!(default_scale(buffer), old, "the old auto for {buffer} lines");
        assert_eq!(auto_scale(buffer, seen), new, "{buffer} lines shown at {seen}");
        assert!(new <= old || seen < buffer, "{buffer} shown at {seen}: never larger than before unless shrunk");
        // On the screen a font pixel is never under a pixel and a half,
        // unless the size is already the largest.
        let on_screen = pixel_size(new) as f32 * seen as f32 / buffer as f32;
        assert!(on_screen >= 1.5 || new == 200, "{buffer} shown at {seen}: {on_screen} pixels on the screen");
    }
    // Unknown window (none yet): by the picture's lines, as before.
    assert_eq!(auto_scale(2160, 0), 200);
    assert_eq!(auto_scale(0, 0), 100);
    // A fixed size is never auto's business: 100/125/150/200 keep their pixels.
    assert_eq!(SCALES.map(pixel_size), [2, 3, 3, 4]);
}

#[test]
fn the_keys_are_right_shift_f12_and_f11_unless_named() {
    let keys = Keys::default();
    assert_eq!(keys.toggle, Chord { modifier: Modifier::RightShift, key: 0x7B });
    assert_eq!(keys.cycle, Chord { modifier: Modifier::RightShift, key: 0x7A });
    assert_eq!(parse_keys("rshift+f12,rshift+f11"), Ok(keys));
    let other = parse_keys("rctrl+home, f6").expect("keys");
    assert_eq!(other.toggle, Chord { modifier: Modifier::RightCtrl, key: 0x24 });
    assert_eq!(other.cycle, Chord { modifier: Modifier::None, key: 0x75 });
    assert!(parse_keys("shift+f12,rshift+f11").unwrap_err().contains("side"));
    assert!(parse_keys("rshift+f12").is_err());
    assert!(parse_keys("rshift+f12,rshift+f12").is_err());
    assert!(parse_keys("rshift+f25,rshift+f11").is_err());
    for bad in ["f1,rshift+f11", "rshift+f12,f9", "rshift+f10,rshift+f11", "rctrl+f1,rshift+f11", "rshift+f9,rshift+f11"] {
        assert!(parse_keys(bad).unwrap_err().contains("reserved"), "{bad} must be refused");
    }
}

/// Whether the Control Deck's contract files must be there. The Deck's side
/// is in the base, so a missing file fails the parity tests instead of
/// skipping them.
const DECK_FILES_REQUIRED: bool = true;

/// The Control Deck's contract `file` (from the repository's root): its
/// text, or, while [`DECK_FILES_REQUIRED`] is false, None where it is not
/// there (said on the test's output). A missing file fails the test once
/// it is required.
fn deck_file(file: &str) -> Option<String> {
    deck_file_in(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), file, DECK_FILES_REQUIRED)
}

fn deck_file_in(root: &std::path::Path, file: &str, required: bool) -> Option<String> {
    match std::fs::read_to_string(root.join(file)) {
        Ok(text) => Some(text),
        Err(e) if required => panic!("{file}: {e}: the Control Deck's contract must be there for the parity tests"),
        Err(e) => {
            eprintln!("NOT CHECKED: {file}: {e} (the Deck's side is not in this base yet)");
            None
        }
    }
}

#[test]
fn a_missing_deck_file_fails_once_required() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(deck_file_in(root, "Cargo.toml", true).is_some());
    assert_eq!(deck_file_in(root, "no-such-contract.ts", false), None);
    let required = std::panic::catch_unwind(|| deck_file_in(root, "no-such-contract.ts", true));
    assert!(required.is_err(), "a required file missing fails");
}

/// The Control Deck's contract (`app/src/contracts/overlay.ts`) says the
/// keys do what the Runtime's do: Right Shift+F11 steps the levels in the
/// Runtime's cycle (Custom after Detailed, where one is set), and Right
/// Shift+F12 hides the panel and shows it again at the level it had (FPS
/// where there was none).
#[test]
fn the_control_deck_says_the_keys_do_what_they_do() {
    let Some(contract) = deck_file("app/src/contracts/overlay.ts") else { return };
    check_keys_in_contract(&contract).unwrap_or_else(|e| panic!("app/src/contracts/overlay.ts: {e}"));
}

/// The levels from Off back to Off on the cycle key.
fn cycle_from_off(custom_set: bool) -> Vec<&'static str> {
    let mut names = vec![Level::Off.name()];
    let mut level = cycled(Level::Off, custom_set);
    while level != Level::Off {
        names.push(level.name());
        level = cycled(level, custom_set);
    }
    names.push(Level::Off.name());
    names
}

/// The contract's key lines checked against [`cycled`] and [`toggled`].
fn check_keys_in_contract(contract: &str) -> Result<(), String> {
    // A bullet's text: from its key to the next bullet (or the block's end).
    let bullet = |key: &str| -> Result<String, String> {
        let at = contract.find(key).ok_or_else(|| format!("no `{key}` line"))?;
        let rest = &contract[at + key.len()..];
        let end = [rest.find("\n * -"), rest.find("\n *\n"), rest.find("*/")].into_iter().flatten().min();
        Ok(rest[..end.unwrap_or(rest.len())].split_whitespace().filter(|w| *w != "*").collect::<Vec<_>>().join(" "))
    };
    // F11: the first chain of levels, "Off -> FPS -> ... -> Off".
    let f11 = bullet("Right Shift+F11:")?;
    let pieces: Vec<&str> = f11.split("->").collect();
    if pieces.len() < 2 {
        return Err(format!("Right Shift+F11 names no cycle (`A -> B -> ...`): {f11}"));
    }
    let word = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
    let mut chain = vec![word(pieces[0].split_whitespace().last().unwrap_or_default())];
    for piece in &pieces[1..] {
        let mut words = piece.split_whitespace();
        chain.push(word(words.next().unwrap_or_default()));
        if words.next().is_some() {
            break;
        }
    }
    let with_custom = cycle_from_off(true);
    if chain != with_custom {
        return Err(format!(
            "Right Shift+F11's cycle is {}; the Runtime's is {} (Custom only where LARP_OVERLAY set one, else {}): {f11}",
            chain.join(" -> "),
            with_custom.join(" -> "),
            cycle_from_off(false).join(" -> ")
        ));
    }
    // F12: off, and back to the level it had; FPS where there was none.
    let f12 = bullet("Right Shift+F12:")?;
    let (back, none) = (toggled(Level::Off, Level::Detailed), toggled(Level::Off, Level::Off));
    if back != Level::Detailed || toggled(Level::Simple, Level::Simple) != Level::Off {
        return Err("the Runtime's toggle is not off-and-back".to_owned());
    }
    if !(f12.contains("the level it had") && f12.contains(none.name())) {
        return Err(format!(
            "Right Shift+F12 should say it shows the panel again at the level it had, and {} where there was none: {f12}",
            none.name()
        ));
    }
    Ok(())
}

#[test]
fn the_key_lines_are_checked_against_the_runtime() {
    let line = |f12: &str, f11: &str| format!("/*\n * - Right Shift+F12: {f12}\n * - Right Shift+F11: {f11}\n *\n */");
    let good = line(
        "hide the panel, or show it again at the level it had (FPS if it\n *   was never on).",
        "the next level in the cycle Off -> FPS -> Simple -> Detailed -> Custom -> Off; Custom only\n *   when LARP_OVERLAY set one (else Detailed -> Off).",
    );
    assert_eq!(check_keys_in_contract(&good), Ok(()));
    // Custom left out of the cycle, as the Deck first had it.
    let no_custom = line(
        "hide the panel, or show it again at the level it had. At Off it shows FPS.",
        "the next level in the cycle Off -> FPS -> Simple -> Detailed -> Off.",
    );
    assert!(check_keys_in_contract(&no_custom).unwrap_err().contains("Custom"));
    let reordered = line("show it again at the level it had, FPS where none", "Off -> Simple -> FPS -> Detailed -> Custom -> Off");
    assert!(check_keys_in_contract(&reordered).is_err());
    let no_fps = line("hide the panel, or show it again at the level it had.", "Off -> FPS -> Simple -> Detailed -> Custom -> Off");
    assert!(check_keys_in_contract(&no_fps).unwrap_err().contains("F12"));
}

/// Every value the Control Deck sends (its shared cases,
/// `app/tests/fixtures/overlay-env-cases.json`, and the same values written
/// here) is one the Runtime takes; and its item ids are the Runtime's, in
/// the Runtime's order.
#[test]
fn every_value_the_control_deck_sends_is_taken() {
    let mut sent: Vec<(String, String)> = [
        ("LARP_OVERLAY", "off"),
        ("LARP_OVERLAY", "simple"),
        ("LARP_OVERLAY", "detailed"),
        ("LARP_OVERLAY", "custom:fps,gpu,vram,cost"),
        ("LARP_OVERLAY", "custom:fps,frametime,low1,shaders,graph,cpu,gpu,draws,pipelines,stall,vram,upscaler,framegen,cost"),
        ("LARP_OVERLAY", "custom:fps"),
        ("LARP_OVERLAY_POS", "bottom-right"),
        ("LARP_OVERLAY_POS", "top-right"),
        ("LARP_OVERLAY_POS", "bottom-left"),
        ("LARP_OVERLAY_SCALE", "150"),
        ("LARP_OVERLAY_SCALE", "200"),
        ("LARP_OVERLAY_SCALE", "100"),
        ("LARP_OVERLAY_SCALE", "125"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    if let Some(cases) = deck_file("app/tests/fixtures/overlay-env-cases.json") {
        let pairs = sent_pairs(&cases);
        assert!(!pairs.is_empty(), "app/tests/fixtures/overlay-env-cases.json: no pair read from the Deck's cases");
        sent.extend(pairs);
    }
    for (name, value) in &sent {
        assert_eq!(taken(name, value), Ok(()), "{name}={value}");
    }
    if let Some(contract) = deck_file("app/src/contracts/overlay.ts") {
        let list = contract.split("OVERLAY_ITEM_IDS = [").nth(1).and_then(|s| s.split(']').next()).expect("the ids");
        let ids: Vec<&str> = list.split(',').map(|s| s.trim().trim_matches('\'')).filter(|s| !s.is_empty()).collect();
        assert_eq!(ids, ITEMS.iter().map(|i| i.1).collect::<Vec<_>>());
    }
}

/// Whether the Runtime takes `value` for the variable `name`, by the parser
/// it reads that variable with ([`config`]).
fn taken(name: &str, value: &str) -> Result<(), String> {
    match name {
        "LARP_OVERLAY" => parse_level(value).map(drop),
        "LARP_OVERLAY_POS" => parse_corner(value).map(drop),
        "LARP_OVERLAY_SCALE" => parse_scale(value).map(drop),
        "LARP_OVERLAY_KEYS" => parse_keys(value).map(drop),
        other => Err(format!("{other} is not a variable the Runtime reads")),
    }
}

/// Every variable the Runtime reads is checked by its own parser; the keys
/// too, which the Deck may send.
#[test]
fn each_variable_is_checked_by_the_runtimes_parser() {
    assert_eq!(taken("LARP_OVERLAY_KEYS", "rshift+f12,rshift+f11"), Ok(()));
    assert_eq!(taken("LARP_OVERLAY_KEYS", "rctrl+home, f6"), Ok(()));
    assert!(taken("LARP_OVERLAY_KEYS", "rctrl+home, f9").is_err(), "F9 is reserved");
    assert!(taken("LARP_OVERLAY_KEYS", "f1, rshift+f11").is_err(), "F1 is reserved");
    assert!(taken("LARP_OVERLAY_KEYS", "rshift+f10, rshift+f11").is_err(), "F10 is reserved");
    assert!(taken("LARP_OVERLAY_KEYS", "rshift+f12").is_err(), "one key is not two");
    assert!(taken("LARP_OVERLAY_KEYS", "shift+f12,rshift+f11").is_err(), "a modifier with no side");
    assert_eq!(taken("LARP_OVERLAY", "custom:fps"), Ok(()));
    assert!(taken("LARP_OVERLAY_POS", "middle").is_err());
    assert!(taken("LARP_OVERLAY_SCALE", "300").is_err());
    assert!(taken("LARP_OVERLAY_COLOUR", "red").unwrap_err().contains("not a variable"));
}

/// The pairs the Deck's shared cases say are sent, each written
/// `["LARP_OVERLAY...", "value"]`: a variable's name (capitals and
/// underscores), then a comma. A string that only starts with one (a
/// warning) is passed over.
fn sent_pairs(cases: &str) -> Vec<(String, String)> {
    let mut sent = Vec::new();
    let mut rest = cases;
    while let Some(at) = rest.find("[\"LARP_OVERLAY") {
        rest = &rest[at + 2..];
        let name_end = rest.find('"').expect("a name's end");
        let name = &rest[..name_end];
        let after = &rest[name_end + 1..];
        if !name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') || !after.trim_start().starts_with(',') {
            continue;
        }
        let open = after.find('"').expect("a value");
        let value_end = after[open + 1..].find('"').expect("a value's end");
        sent.push((name.to_owned(), after[open + 1..open + 1 + value_end].to_owned()));
    }
    sent
}

/// A warning that starts with a variable's name is no pair sent.
#[test]
fn the_cases_pairs_are_read_and_their_warnings_are_not() {
    let cases = r#"{ "env": [["LARP_OVERLAY", "off"], ["LARP_OVERLAY_POS", "top-right"]],
        "warnings": ["LARP_OVERLAY is already set", "LARP_OVERLAY_SCALE was dropped"] }"#;
    let pairs: Vec<(&str, &str)> = [("LARP_OVERLAY", "off"), ("LARP_OVERLAY_POS", "top-right")].to_vec();
    assert_eq!(sent_pairs(cases), pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>());
}

// ---- Keys and levels ----

const DOWN: u32 = 0x0100;
const UP: u32 = 0x0101;
const REPEATED: isize = 1 << 30;

#[test]
fn only_right_shift_makes_the_keys_match() {
    let keys = Keys::default();
    let right = |m: Modifier| m == Modifier::RightShift;
    let left = |m: Modifier| m == Modifier::LeftShift;
    let mut f = KeyFilter::default();
    assert_eq!(f.message(&keys, DOWN, 0x7B, 0, right), (true, Some(Action::Toggle)));
    assert_eq!(f.message(&keys, DOWN, 0x7B, REPEATED, right), (true, None), "a repeat does not act again");
    assert!(f.taken(0x7B));
    assert_eq!(f.message(&keys, UP, 0x7B, 0, right), (true, None), "its release is taken with it");
    assert!(!f.taken(0x7B));
    assert_eq!(f.message(&keys, UP, 0x7B, 0, right), (false, None));
    assert_eq!(f.message(&keys, DOWN, 0x7A, 0, right), (true, Some(Action::Cycle)));
    let mut f = KeyFilter::default();
    assert_eq!(f.message(&keys, DOWN, 0x7B, 0, left), (false, None), "left shift is not right shift");
    assert_eq!(f.message(&keys, DOWN, 0x7B, 0, |_| false), (false, None));
    assert_eq!(f.message(&keys, DOWN, 0x41, 0, right), (false, None));
}

/// F12 held alone, then Right Shift pressed: the key's repeats are not a
/// press, so they do not toggle and go on to the title, as its press and
/// its release do. Only a first press with Right Shift held acts.
#[test]
fn a_repeat_of_a_key_held_before_the_shift_does_not_act() {
    let keys = Keys::default();
    let right = |m: Modifier| m == Modifier::RightShift;
    let mut f = KeyFilter::default();
    assert_eq!(f.message(&keys, DOWN, 0x7B, 0, |_| false), (false, None), "F12 alone is the title's");
    assert_eq!(f.message(&keys, DOWN, 0x7B, REPEATED, right), (false, None), "its repeat with the shift now held");
    assert_eq!(f.message(&keys, DOWN, 0x7A, REPEATED, right), (false, None), "the cycle's key alike");
    assert!(!f.taken(0x7B));
    assert_eq!(f.message(&keys, UP, 0x7B, 0, right), (false, None), "its release goes on as its press did");
    assert_eq!(f.message(&keys, DOWN, 0x7B, 0, right), (true, Some(Action::Toggle)), "a first press acts");
    assert_eq!(f.message(&keys, DOWN, 0x7B, REPEATED, right), (true, None), "and its own repeats are taken");
}

#[test]
fn focus_lost_forgets_the_keys_taken() {
    let keys = Keys::default();
    let mut f = KeyFilter::default();
    f.message(&keys, DOWN, 0x7B, 0, |m| m == Modifier::RightShift);
    assert!(f.taken(0x7B));
    assert_eq!(f.message(&keys, 0x0008, 0, 0, |_| false), (false, None));
    assert!(!f.taken(0x7B));
}

#[test]
fn the_polled_keyboard_leaves_out_a_chord_held() {
    let keys = Keys::default();
    let down = |vks: &'static [u8]| move |vk| vks.contains(&vk);
    assert!(chord_held(&keys, 0x7B, down(&[0xA1, 0x7B])));
    assert!(chord_held(&keys, 0x7A, down(&[0xA1, 0x7A])));
    assert!(!chord_held(&keys, 0x7B, down(&[0xA0, 0x7B])), "left shift");
    assert!(!chord_held(&keys, 0x7B, down(&[0x7B])));
    assert!(!chord_held(&keys, 0xA1, down(&[0xA1, 0x7B])), "the shift itself goes to the title");
}

/// The keyboard is polled many times a second, the overlay on or off: its
/// filter allocates nothing, and leaves out only a chord's key held with
/// its modifier. (Not counted in diagnostics builds, whose own allocator
/// counts every block.)
#[cfg(not(feature = "diagnostics"))]
#[test]
fn the_polled_keyboard_filter_allocates_nothing() {
    let _ = config();
    let mut keys: Vec<u8> = Vec::with_capacity(8);
    keys.extend([0x41, 0xA1, 0x7B, 0x57]);
    let made = allocations::counted(|| leave_out_taken(&mut keys, |&k| k));
    assert_eq!(keys, [0x41, 0xA1, 0x57], "Right Shift + F12 held: F12 left out");
    keys.extend([0x7A, 0xA0]);
    keys.retain(|&k| k != 0xA1);
    let made = made + allocations::counted(|| leave_out_taken(&mut keys, |&k| k));
    assert_eq!(keys, [0x41, 0x57, 0x7A, 0xA0], "Left Shift + F11: kept");
    assert_eq!(made, 0, "allocations in two polls");
}

/// The test binary's allocator: the system's, with each thread's
/// allocations counted.
#[cfg(not(feature = "diagnostics"))]
mod allocations {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static MADE: Cell<usize> = const { Cell::new(0) };
    }

    struct Counting;

    // SAFETY: every call goes to the system's allocator unchanged; only a
    // count is kept beside it.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = MADE.try_with(|n| n.set(n.get() + 1));
            // SAFETY: the caller's contract, passed on.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
            // SAFETY: the caller's contract, passed on.
            unsafe { System.dealloc(at, layout) }
        }

        unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let _ = MADE.try_with(|n| n.set(n.get() + 1));
            // SAFETY: the caller's contract, passed on.
            unsafe { System.realloc(at, layout, size) }
        }
    }

    #[global_allocator]
    static HEAP: Counting = Counting;

    /// The allocations this thread made in `f`.
    pub(super) fn counted(f: impl FnOnce()) -> usize {
        let before = MADE.with(Cell::get);
        f();
        MADE.with(Cell::get) - before
    }
}

#[test]
fn the_cycle_and_the_toggle_step_the_levels() {
    assert_eq!(cycled(Level::Off, false), Level::Fps);
    assert_eq!(cycled(Level::Fps, false), Level::Simple);
    assert_eq!(cycled(Level::Simple, false), Level::Detailed);
    assert_eq!(cycled(Level::Detailed, false), Level::Off);
    assert_eq!(cycled(Level::Detailed, true), Level::Custom);
    assert_eq!(cycled(Level::Custom, true), Level::Off);
    assert_eq!(toggled(Level::Detailed, Level::Detailed), Level::Off);
    assert_eq!(toggled(Level::Off, Level::Detailed), Level::Detailed);
    assert_eq!(toggled(Level::Off, Level::Off), Level::Fps);
}

// ---- Figures ----

#[test]
fn the_one_percent_low_is_time_based() {
    // 998 frames of 10 ms and 2 of 100 ms: 1% of the 10.18 s is 101.8 ms,
    // reached at the second 100 ms frame: 10 fps. (Counted by frames, the
    // slowest ten's mean, it would be 35.7.)
    let mut times = vec![10.0f32; 998];
    times.extend([100.0, 100.0]);
    let low = one_percent_low(&mut times).expect("a low");
    assert!((low - 10.0).abs() < 0.01, "{low}");
    // Even frames: their own rate.
    let even = one_percent_low(&mut [1000.0 / 60.0; 300]).expect("a low");
    assert!((even - 60.0).abs() < 0.01, "{even}");
    // Too few frames: none.
    assert_eq!(one_percent_low(&mut [10.0; LOW_LEAST - 1]), None);
}

/// The 1% low sorts the times it is given (a copy already, taken under
/// the sampler's lock), not another copy of them.
#[cfg(not(feature = "diagnostics"))]
#[test]
fn the_one_percent_low_sorts_its_times_in_place() {
    let mut times: Vec<f32> = (0..600).map(|i| 10.0 + (i % 7) as f32).collect();
    let mut low = None;
    let made = allocations::counted(|| low = one_percent_low(&mut times));
    assert_eq!(made, 0, "allocations for the 1% low");
    assert!(low.is_some_and(|l| (l - 1000.0 / 16.0).abs() < 0.01), "{low:?}");
}

#[test]
fn the_shader_line_shows_while_building_and_leaves_after_its_hold() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut line = ShaderLine::default();
    assert_eq!(line.line(0, 0.0, at(0), None), None, "nothing was being built");
    assert_eq!(line.line(312, 46.0, at(100), None), Some((312, 46.0)));
    assert_eq!(line.line(1, 40.0, at(200), None), Some((1, 40.0)));
    // Built: "0 left" for the hold, then gone.
    assert_eq!(line.line(0, 38.0, at(300), None), Some((0, 38.0)));
    assert_eq!(line.line(0, 0.0, at(1699), None), Some((0, 0.0)));
    assert_eq!(line.line(0, 0.0, at(1700), None), None);
    assert_eq!(line.line(0, 0.0, at(1800), None), None);
    // A new batch brings it back.
    assert_eq!(line.line(5, 9.0, at(5000), None), Some((5, 9.0)));
}

/// The hold counts from when the queue emptied, not from the last of the
/// four-a-second looks that saw it busy.
#[test]
fn the_shader_line_holds_from_when_the_queue_emptied() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut line = ShaderLine::default();
    assert_eq!(line.line(3, 46.0, at(100), None), Some((3, 46.0)), "seen busy at 100");
    // It emptied at 340, between that look and the next.
    let emptied = Some(at(340));
    assert_eq!(line.line(0, 38.0, at(350), emptied), Some((0, 38.0)));
    assert_eq!(line.line(0, 0.0, at(1650), emptied), Some((0, 0.0)), "1.5 s from 340, not from 100");
    assert_eq!(line.line(0, 0.0, at(1839), emptied), Some((0, 0.0)));
    assert_eq!(line.line(0, 0.0, at(1840), emptied), None);
    // An emptying long before the look that saw it busy does not cut the hold short.
    let mut line = ShaderLine::default();
    assert_eq!(line.line(3, 46.0, at(100), Some(at(20))), Some((3, 46.0)));
    assert_eq!(line.line(0, 0.0, at(1599), Some(at(20))), Some((0, 0.0)));
}

/// As the Control Deck's `fpsTone`: the rate as measured, not as shown
/// rounded, against the target.
#[test]
fn the_fps_colour_is_against_the_target() {
    assert_eq!(fps_colour(60.0, 60.0), GREEN);
    assert_eq!(fps_colour(59.6, 60.0), AMBER, "under the target, though shown as 60");
    assert_eq!(fps_colour(59.4, 60.0), AMBER);
    assert_eq!(fps_colour(30.0, 60.0), AMBER);
    assert_eq!(fps_colour(29.9, 60.0), RED, "under half, though shown as 30");
    assert_eq!(fps_colour(29.4, 60.0), RED);
    assert_eq!(fps_colour(40.0, 40.0), GREEN);
}

/// Tests that change the running overlay's state (its level, its sampler)
/// take this first.
static RUNNING_STATE: Mutex<()> = Mutex::new(());

/// On, off for a while, on again: the time it was off is no frame, so no
/// stall is said, and the figures start over from the next frames.
#[test]
fn off_and_on_again_counts_no_frame_across_the_gap() {
    let _state = lock(&RUNNING_STATE);
    let frame = Duration::from_micros(16_667);
    set_level(Level::Fps);
    let t0 = Instant::now();
    {
        let mut s = lock(&SAMPLER);
        s.stall = None;
        for i in 0..200 {
            s.note(t0 + frame * i, [0; 3]);
        }
        assert!(s.usual_ms > 16.0 && s.usual_ms < 17.5, "{}", s.usual_ms);
    }
    set_level(Level::Off);
    set_level(Level::Fps);
    let back = t0 + frame * 200 + Duration::from_secs(5);
    let mut s = lock(&SAMPLER);
    for i in 0..3 {
        s.note(back + frame * i, [0; 3]);
    }
    assert_eq!(s.stall, None, "no stall across the gap");
    assert!(s.frames.iter().all(|f| f.1 < 20.0), "no frame spans the gap: {:?}", s.frames.iter().map(|f| f.1).collect::<Vec<_>>());
    assert_eq!(s.frames.len(), 2, "the frames before Off are gone");
}

/// On again after Off, the frames are counted anew before the level is
/// stored: a present that sees the overlay on at once, between the two
/// steps, notes no frame across the gap (so no stall).
#[test]
fn on_again_the_frames_restart_before_the_level_shows() {
    let frame = Duration::from_micros(16_667);
    let t0 = Instant::now();
    let sampler = std::cell::RefCell::new(Sampler::new());
    for i in 0..200 {
        sampler.borrow_mut().note(t0 + frame * i, [0; 3]);
    }
    let level = std::cell::Cell::new(Level::Off);
    let back = t0 + frame * 200 + Duration::from_secs(5);
    switch_level(
        Level::Off,
        Level::Fps,
        || sampler.borrow_mut().restart(),
        || {
            level.set(Level::Fps);
            // A present that passes `on()` now notes its frame.
            if level.get() != Level::Off {
                sampler.borrow_mut().note(back, [0; 3]);
            }
        },
    );
    let s = sampler.borrow();
    assert_eq!(s.stall, None, "no stall across the gap");
    assert!(s.frames.is_empty(), "no frame spans the gap: {:?}", s.frames.iter().map(|f| f.1).collect::<Vec<_>>());
    assert_eq!(s.last, Some(back), "the frames count from the one after the gap");
}

/// The level stored, and the frames restarted only from Off to on.
#[test]
fn only_on_again_after_off_restarts_the_frames() {
    for (was, new, restarts) in [
        (Level::Off, Level::Fps, true),
        (Level::Off, Level::Detailed, true),
        (Level::Off, Level::Off, false),
        (Level::Fps, Level::Simple, false),
        (Level::Simple, Level::Off, false),
    ] {
        let (restarted, stored) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
        switch_level(was, new, || restarted.set(true), || stored.set(true));
        assert_eq!((restarted.get(), stored.get()), (restarts, true), "{was:?} -> {new:?}");
    }
}

/// Each time the overlay goes on again after Off, the panel's thread is
/// told ([`TURNED_ON`]), and forgets its rates' samples from before.
#[test]
fn on_again_after_off_is_counted_for_the_panels_thread() {
    let _state = lock(&RUNNING_STATE);
    set_level(Level::Fps);
    let before = TURNED_ON.load(Ordering::Acquire);
    set_level(Level::Simple);
    assert_eq!(TURNED_ON.load(Ordering::Acquire), before, "a level to a level is no turn on");
    set_level(Level::Off);
    set_level(Level::Fps);
    assert_eq!(TURNED_ON.load(Ordering::Acquire), before + 1);
}

/// 60 presents a second without generation (stepped aside), then
/// generation back at ×2 and 120 a second: the rate shown is counted from
/// when it came back, not averaged with the presents before it.
#[test]
fn frame_generation_back_counts_its_rate_anew() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut m = Maker::default();
    for i in 0..8 {
        assert_eq!(m.generation(at(250 * i), 15 * i, None), None, "none while stepped aside");
    }
    let dlss = Some((crate::dlssfg::Generator::Dlss, 2));
    // Back between 1750 and 2000: 120 a second since.
    assert_eq!(m.generation(at(2000), 135, dlss), None, "no rate yet from one sample");
    let (name, shown, multiple) = m.generation(at(2250), 165, dlss).expect("a rate");
    assert_eq!((name, multiple), ("DLSS", 2));
    assert!((shown - 120.0).abs() < 0.5, "the rate since it came back: {shown}");
    let (_, shown, _) = m.generation(at(2500), 195, dlss).expect("a rate");
    assert!((shown - 120.0).abs() < 0.5, "{shown}");
}

/// Off for a while and on again: the rates count from the next refresh,
/// not from the samples before Off.
#[test]
fn on_again_after_off_the_rates_count_anew() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let dlss = Some((crate::dlssfg::Generator::Dlss, 2));
    let mut m = Maker::default();
    let count = TURNED_ON.load(Ordering::Acquire);
    m.turned_on(count);
    for i in 0..5 {
        m.generation(at(250 * i), 30 * i, dlss);
        m.made.push_back((at(250 * i), 10 * i));
        m.cost.push_back((15 * i, 100 * i, 50 * i));
    }
    // Off at 1000 (no refreshes, no presents), on again at 6000.
    m.turned_on(count + 1);
    assert!(m.made.is_empty() && m.presents.is_empty() && m.cost.is_empty(), "the samples before Off are gone");
    assert_eq!(m.generation(at(6000), 120, dlss), None, "no rate from across the gap");
    let (_, shown, _) = m.generation(at(6250), 150, dlss).expect("a rate");
    assert!((shown - 120.0).abs() < 0.5, "{shown}");
    // The same count again is no new turn on.
    m.made.push_back((at(6250), 50));
    m.turned_on(count + 1);
    assert_eq!(m.made.len(), 1);
}

#[test]
fn a_stall_and_its_cause() {
    assert!(is_stall(84.0, 16.7));
    assert!(!is_stall(30.0, 16.7), "under twenty ms over");
    assert!(!is_stall(50.0, 33.3), "under twice");
    assert_eq!(stall_cause(67.0, 40_000, 2_000, 0), Cause::Shaders);
    assert_eq!(stall_cause(67.0, 0, 30_000, 1_000), Cause::Textures);
    assert_eq!(stall_cause(67.0, 0, 0, 20_000), Cause::Card);
    assert_eq!(stall_cause(67.0, 5_000, 0, 0), Cause::Game, "a wait of under a quarter of the excess");
}

#[test]
fn the_panel_stands_in_its_corner() {
    let (size, out) = ((100, 50), (1920, 1080));
    assert_eq!(place(Corner::TopLeft, size, out, 16), Some((16, 16)));
    assert_eq!(place(Corner::TopRight, size, out, 16), Some((1804, 16)));
    assert_eq!(place(Corner::BottomLeft, size, out, 16), Some((16, 1014)));
    assert_eq!(place(Corner::BottomRight, size, out, 16), Some((1804, 1014)));
    assert_eq!(place(Corner::TopLeft, (1900, 50), out, 16), None, "too wide");
}

#[test]
fn off_has_no_panel() {
    assert!(panel(Level::Off, Items::ALL, &sample()).is_none());
}

#[test]
fn the_shader_line_is_in_the_panel_only_while_it_shows() {
    let has = |f: &Figures| {
        let (p, _) = panel(Level::Simple, Items::NONE, f).expect("a panel");
        p.rows.iter().any(|r| r.spans.iter().any(|s| s.text.contains("Building shaders")))
    };
    let mut f = sample();
    assert!(has(&f));
    f.shaders = None;
    assert!(!has(&f));
}

#[test]
fn frame_generation_shows_the_rate_shown_and_the_base() {
    let f = Figures { generation: Some(("DLSS", 117.4, 2)), ..sample() };
    let text = |level| -> Vec<String> {
        let (p, _) = panel(level, Items::NONE, &f).expect("a panel");
        p.rows.iter().flat_map(|r| r.spans.iter().map(|s| s.text.clone())).collect()
    };
    let fps = text(Level::Fps);
    assert_eq!(fps[0], "117", "the rate shown, large");
    assert!(fps.iter().any(|t| t == "59 base ×2 FG"), "{fps:?}");
    let simple = text(Level::Simple);
    assert!(simple.iter().any(|t| t == "59 base ×2 FG"), "{simple:?}");
    let detailed = text(Level::Detailed);
    assert!(detailed.iter().any(|t| t == "DLSS · 59 → 117 fps"), "{detailed:?}");
    assert!(!detailed.iter().any(|t| t.contains("base")), "said once, in its own row");
}

/// The upscaler's sizes are written with the times sign (the font has
/// it), as the Deck's preview writes them.
#[test]
fn the_upscalers_sizes_are_written_with_the_times_sign() {
    let (p, _) = panel(Level::Detailed, Items::NONE, &sample()).expect("a panel");
    let text: Vec<&str> = p.rows.iter().flat_map(|r| r.spans.iter().map(|s| s.text.as_str())).collect();
    assert!(text.contains(&"1712×960 → 2560×1440"), "{text:?}");
    assert_ne!(super::super::font::crisp('×', 2), super::super::font::crisp('?', 2), "the font draws ×, not the box");
}

#[test]
fn detailed_panel_shows_top3_frame_timeline_buckets_under_cpu_without_breaking_item_contract() {
    let f = Figures {
        cpu_top3: Some("unk 16.3 · sub 8.6 · rec 6.2".to_owned()),
        ..sample()
    };
    let (p, _) = panel(Level::Detailed, Items::NONE, &f).expect("a panel");
    let text: Vec<&str> = p.rows.iter().flat_map(|r| r.spans.iter().map(|s| s.text.as_str())).collect();
    assert!(text.contains(&"unk 16.3 · sub 8.6 · rec 6.2"), "{text:?}");
    assert!(p.columns <= DETAILED_COLUMNS, "columns {} > {}", p.columns, DETAILED_COLUMNS);
    assert_fitted(&p, "detailed cpu_top3");
}

// ---- Fitted panels ----

/// A span's width in columns: a head row's first span is drawn at twice
/// the size.
fn span_width(row: &Row, n: usize) -> u16 {
    let big = if row.band == Band::Head && n == 0 { 2 } else { 1 };
    row.spans[n].text.chars().count() as u16 * big
}

/// Where a row's text ends, in columns (0 for a row with none).
fn row_end(row: &Row) -> u16 {
    (0..row.spans.len()).map(|n| row.spans[n].column + span_width(row, n)).max().unwrap_or(0)
}

/// The panel's width is its content's: its widest row reaches the right
/// edge (a graph row needs [`GRAPH_COLUMNS`]), none goes past it, and no
/// two spans of a row touch or overlap.
fn assert_fitted(p: &Panel, what: &str) {
    let widest = p.rows.iter().map(|r| if matches!(r.band, Band::Bars(_)) { GRAPH_COLUMNS } else { row_end(r) }).max();
    assert_eq!(Some(p.columns), widest, "{what}: the panel is as wide as its widest row");
    for row in &p.rows {
        assert!(row_end(row) <= p.columns, "{what}: {row:?} is past the edge");
        for n in 1..row.spans.len() {
            assert!(
                row.spans[n].column > row.spans[n - 1].column + span_width(row, n - 1),
                "{what}: {row:?}: spans {} and {n} touch",
                n - 1
            );
        }
    }
}

fn fps_at(fps: Option<f32>) -> Figures {
    Figures { fps, ..sample() }
}

/// The FPS level's panel hugs its number: one, two and three digits, with
/// frame generation, and with the level's name showing.
#[test]
fn the_fps_panel_is_as_wide_as_its_number() {
    let columns = |f: &Figures| {
        let (p, graph) = panel(Level::Fps, Items::NONE, f).expect("a panel");
        assert!(graph.is_none());
        assert_fitted(&p, &format!("{f:?}"));
        p.columns
    };
    // "00 fps": two big digits (four columns), a space, "fps".
    assert_eq!(columns(&fps_at(Some(5.2))), 8, "one digit keeps the two-digit width");
    assert_eq!(columns(&fps_at(Some(60.0))), 8);
    assert_eq!(columns(&fps_at(Some(144.0))), 10);
    assert_eq!(columns(&fps_at(None)), 8, "no rate yet");
    // Frame generation: "117 fps" over "59 base ×2 FG", the wider of the two.
    let generated = Figures { generation: Some(("DLSS", 117.4, 2)), ..sample() };
    assert_eq!(columns(&generated), 13);
    let generated = Figures { fps: Some(120.0), generation: Some(("DLSS", 240.0, 2)), ..sample() };
    assert_eq!(columns(&generated), 14, "120 base ×2 FG");
    // The level's name for a second: "FPS" is narrower than the number.
    assert_eq!(columns(&Figures { flash: Some(Level::Fps), ..fps_at(Some(60.0)) }), 8);
    assert_eq!(columns(&Figures { flash: Some(Level::Fps), ..fps_at(Some(144.0)) }), 10);
    // In pixels: the margin on each side of the text's ink. Across, eight
    // columns, not thirteen, less the two pixels before the big "6" and the
    // one after the "s"; down, the digits' top to the "p"'s foot (32).
    let (p, graph) = panel(Level::Fps, Items::NONE, &fps_at(Some(60.0))).expect("a panel");
    let drawn = draw(&p, graph, 2);
    assert_eq!((drawn.image.width, drawn.image.height), (8 + (8 * 12 - 2 - 1) + 8, 8 + 32 + 8));
}

/// Of a drawn panel, how far its ink (every pixel not the bare ground: the
/// text, its outline, the graph's strip) is from each edge, in pixels:
/// left, right, top, bottom.
fn ink_margins(image: &Image) -> [u32; 4] {
    let ground = texel(GROUND, GROUND_ALPHA);
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..image.height {
        for x in 0..image.width {
            if image.texels[(y * image.width + x) as usize] != ground {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    assert!(x0 < x1, "the panel has ink");
    [x0, image.width - x1, y0, image.height - y1]
}

/// The FPS level's ground is the same distance from its drawn text on all
/// four sides, within a pixel, at 100, 150 and 200: two and three digits, a
/// leading "1", and frame generation's base row under the rate.
#[test]
fn the_fps_panels_margin_is_the_same_on_all_four_sides() {
    let generated = |shown: f32, base: f32| Figures { fps: Some(base), generation: Some(("DLSS", shown, 2)), ..sample() };
    let mut cases: Vec<(String, Figures)> =
        [58.7, 60.0, 99.4, 100.0, 117.0, 144.0, 240.0, 999.0].iter().map(|&r| (format!("{r} fps"), fps_at(Some(r)))).collect();
    for (shown, base) in [(117.4, 58.7), (198.0, 99.0), (200.0, 100.0), (240.0, 120.0)] {
        cases.push((format!("{shown} from {base}"), generated(shown, base)));
    }
    for (k, scale) in [(2, 100), (3, 150), (4, 200)] {
        for (what, f) in &cases {
            let (p, graph) = panel(Level::Fps, Items::NONE, f).expect("a panel");
            let m = ink_margins(&draw(&p, graph, k).image);
            let (least, most) = (m.iter().min().unwrap(), m.iter().max().unwrap());
            assert!(most - least <= 1, "{what} at {scale}: left, right, top, bottom {m:?}");
        }
    }
}

/// Where the widest row ends in a glyph whose ink stops short of its cell
/// ("1", "l", ")"), the right margin is still measured from that ink, so it
/// matches the other sides within a pixel.
#[test]
fn a_row_ending_in_a_narrow_glyph_keeps_the_right_margin() {
    let custom = |items: &str| parse_level(&format!("custom:{items}")).expect("custom").custom;
    let ends_in_one = Figures { cost: Some((0.05, Some(0.01))), ..sample() };
    let cases = [("Custom cost", custom("cost")), ("Custom fps,cost", custom("fps,cost"))];
    for (k, scale) in [(2, 100), (3, 150), (4, 200)] {
        for (what, items) in &cases {
            let (p, graph) = panel(Level::Custom, *items, &ends_in_one).expect("a panel");
            let m = ink_margins(&draw(&p, graph, k).image);
            let (least, most) = (m.iter().min().unwrap(), m.iter().max().unwrap());
            assert!(most - least <= 1, "{what} at {scale}: left, right, top, bottom {m:?}");
        }
    }
}

/// Where the head row is an edge of a Simple, Detailed or Custom panel (its
/// top, and its foot where it is the last row), its ink is as far from the
/// edge as the other sides' is, within a pixel.
#[test]
fn the_head_row_keeps_the_panels_margin_where_it_is_an_edge() {
    let quiet = Figures { shaders: None, stall: None, upscaler: None, cost: Some((0.04, None)), ..sample() };
    let fast = Figures { fps: Some(144.0), frame_ms: Some(6.9), low: Some(127.0), target: 144.0, ..sample() };
    let custom = |items: &str| parse_level(&format!("custom:{items}")).expect("custom").custom;
    let cases = [
        ("Simple", Level::Simple, Items::NONE, sample()),
        ("Simple, quiet", Level::Simple, Items::NONE, quiet.clone()),
        ("Simple, fast", Level::Simple, Items::NONE, fast.clone()),
        ("Detailed", Level::Detailed, Items::NONE, sample()),
        ("Detailed, fast", Level::Detailed, Items::NONE, fast),
        ("Custom fps,gpu,vram,cost", Level::Custom, custom("fps,gpu,vram,cost"), sample()),
        ("Custom fps", Level::Custom, custom("fps"), sample()),
        ("Custom fps,frametime", Level::Custom, custom("fps,frametime"), quiet),
    ];
    for (k, scale) in [(2, 100), (3, 150), (4, 200)] {
        for (what, level, items, f) in &cases {
            let (p, graph) = panel(*level, *items, f).expect("a panel");
            assert_eq!(p.rows[0].band, Band::Head, "{what}: the head row is the top");
            let m = ink_margins(&draw(&p, graph, k).image);
            let (least, most) = (m.iter().min().unwrap(), m.iter().max().unwrap());
            assert!(most - least <= 1, "{what} at {scale}: left, right, top, bottom {m:?}");
        }
    }
}

/// A rate about 100 does not change the panel's width at every refresh:
/// wider at once, narrower once the narrower width has fitted for two
/// seconds in a row; the same for frame generation's base row about 100.
#[test]
fn the_panel_grows_at_once_and_narrows_after_two_seconds() {
    let own = |f: &Figures| width(&panel(Level::Fps, Items::NONE, f).expect("a panel").0);
    let generated = |base: f32| Figures { fps: Some(base), generation: Some(("FSR", 2.0 * base, 2)), ..sample() };
    for (what, narrow, wide) in [
        ("the rate", own(&fps_at(Some(99.0))), own(&fps_at(Some(100.0)))),
        ("the base row", own(&generated(99.0)), own(&generated(100.0))),
    ] {
        assert!(wide > narrow, "{what}: {wide} is wider than {narrow}");
        let t0 = Instant::now();
        let at = |quarters: u32| t0 + Duration::from_millis(250) * quarters;
        let mut held = Steady::default();
        assert_eq!(held.width(Level::Fps, narrow, at(0)), narrow, "{what}: its own width at first");
        assert_eq!(held.width(Level::Fps, wide, at(1)), wide, "{what}: wider at once");
        // About 100 for five seconds, a refresh each quarter: never narrower.
        for q in 2..22 {
            let w = if q % 2 == 0 { narrow } else { wide };
            assert_eq!(held.width(Level::Fps, w, at(q)), wide, "{what}: quarter {q}");
        }
        // Then 99 from quarter 22: held until two seconds have gone by.
        for q in 22..30 {
            assert_eq!(held.width(Level::Fps, narrow, at(q)), wide, "{what}: {} ms narrower", (q - 22) * 250);
        }
        assert_eq!(held.width(Level::Fps, narrow, at(30)), narrow, "{what}: narrower after two seconds");
        assert_eq!(held.width(Level::Fps, wide, at(31)), wide, "{what}: and wider again at once");
        // Another level starts from its own width.
        assert_eq!(held.width(Level::Simple, narrow, at(32)), narrow, "{what}: another level");
        held.forget();
        assert_eq!(held.width(Level::Simple, narrow - 1, at(33)), narrow - 1, "{what}: forgotten");
    }
    // Held wider, the picture is as wide as the wider panel's and the text
    // stands where it stood: the space is at the right.
    let (p99, _) = panel(Level::Fps, Items::NONE, &fps_at(Some(99.0))).expect("a panel");
    let (p100, _) = panel(Level::Fps, Items::NONE, &fps_at(Some(100.0))).expect("a panel");
    for k in [2, 3, 4] {
        let held = draw_at_least(&p99, None, k, width(&p100));
        let own = draw(&p99, None, k);
        assert_eq!(held.image.width, draw(&p100, None, k).image.width, "at {k}");
        assert_eq!(held.image.height, own.image.height, "at {k}");
        let (hm, om) = (ink_margins(&held.image), ink_margins(&own.image));
        assert_eq!([hm[0], hm[2], hm[3]], [om[0], om[2], om[3]], "at {k}: left, top and bottom as they were");
        assert!(hm[1] > om[1], "at {k}: the space at the right");
    }
}

/// The rate's width moves only with its count of digits, and never below
/// two: 59, 60 and 99 are drawn the same width, 100 one digit wider, and
/// "fps" stands still from one digit to two.
#[test]
fn the_fps_panel_changes_width_only_with_a_digit() {
    let laid = |fps: f32| panel(Level::Fps, Items::NONE, &fps_at(Some(fps))).expect("a panel").0;
    let widths: Vec<u16> = [0.4, 7.0, 59.4, 60.0, 99.4, 100.0, 999.0, 1500.0].iter().map(|&r| laid(r).columns).collect();
    assert_eq!(widths, [8, 8, 8, 8, 8, 10, 10, 10]);
    let fps_column = |fps: f32| laid(fps).rows[0].spans[1].column;
    assert_eq!(fps_column(7.0), fps_column(60.0));
    // One digit: in the units' place, under where a second digit's would be.
    assert_eq!(laid(7.0).rows[0].spans[0].column, 2);
}

/// Simple, Detailed and Custom keep their labels at the left and values at
/// the right, but are no wider than their longest row.
#[test]
fn the_label_and_value_levels_are_no_wider_than_their_longest_row() {
    let custom = parse_level("custom:fps,gpu,vram,cost").expect("custom").custom;
    let quiet = Figures { shaders: None, stall: None, upscaler: None, cost: Some((0.04, None)), ..sample() };
    let generated = Figures { generation: Some(("DLSS", 117.4, 2)), ..sample() };
    let flash = Figures { flash: Some(Level::Detailed), ..sample() };
    let fast = Figures { fps: Some(144.0), frame_ms: Some(6.9), low: Some(127.0), target: 144.0, ..sample() };
    for (level, items, f) in [
        (Level::Simple, Items::NONE, sample()),
        (Level::Simple, Items::NONE, quiet.clone()),
        (Level::Simple, Items::NONE, generated.clone()),
        (Level::Simple, Items::NONE, fast.clone()),
        (Level::Detailed, Items::NONE, sample()),
        (Level::Detailed, Items::NONE, quiet.clone()),
        (Level::Detailed, Items::NONE, generated.clone()),
        (Level::Detailed, Items::NONE, flash.clone()),
        (Level::Custom, custom, sample()),
        (Level::Custom, Items::NONE.with(Item::Graph), sample()),
    ] {
        let (p, _) = panel(level, items, &f).expect("a panel");
        let what = format!("{level:?} {f:?}");
        assert_fitted(&p, &what);
        // A value set at the right ends at the panel's edge: the label and
        // value layout is kept.
        for row in p.rows.iter().filter(|r| r.band == Band::Plain && r.spans.len() == 2) {
            assert_eq!(row_end(row), p.columns, "{what}: {row:?}");
        }
    }
    // The 1% low with three digits is one row in Simple, not two.
    let (p, _) = panel(Level::Simple, Items::NONE, &fast).expect("a panel");
    assert_eq!(p.columns, 21);
    assert!(p.rows.iter().any(|r| r.spans.len() == 2 && r.spans[1].text == "127 fps · 10 s"), "{p:?}");
    // The graph alone is drawn at the graph's width: its columns as a row of
    // text's ink spans them (a pixel in from either side of the cells).
    let (p, graph) = panel(Level::Custom, Items::NONE.with(Item::Graph), &sample()).expect("a panel");
    assert_eq!(p.columns, GRAPH_COLUMNS);
    let drawn = draw(&p, graph, 2);
    assert_eq!(drawn.graph.map(|g| g.2), Some(u32::from(GRAPH_COLUMNS) * 12 - 2));
}

/// The level's name, a second after a change, never makes the panel wider
/// than its rows need.
#[test]
fn the_level_name_does_not_widen_the_panel() {
    for level in [Level::Fps, Level::Simple, Level::Detailed] {
        let plain = panel(level, Items::NONE, &sample()).expect("a panel").0;
        let flashed = panel(level, Items::NONE, &Figures { flash: Some(level), ..sample() }).expect("a panel").0;
        assert_eq!(flashed.columns, plain.columns, "{level:?}");
    }
}

/// The panels of the shared cases (`app/tests/fixtures/overlay-panel-cases.txt`),
/// which the Control Deck's preview lays out the same way.
#[test]
fn the_deck_lays_out_the_same_panels() {
    let Some(cases) = deck_file("app/tests/fixtures/overlay-panel-cases.txt") else { return };
    let cases = panel_cases(&cases);
    assert!(cases.len() >= 10, "the shared cases are read");
    for (name, figures, expected) in cases {
        let (level, items, f) = case_figures(&figures);
        let (p, _) = panel(level, items, &f).unwrap_or_else(|| panic!("{name}: no panel"));
        assert_eq!(laid_out(&p), expected, "{name}");
    }
}

/// The cases: each its name, its figures' line and the panel's lines.
fn panel_cases(text: &str) -> Vec<(String, String, Vec<String>)> {
    let mut cases: Vec<(String, String, Vec<String>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix("case ") {
            cases.push((name.to_owned(), String::new(), Vec::new()));
            continue;
        }
        let case = cases.last_mut().expect("a line inside a case");
        if case.1.is_empty() {
            case.1 = line.to_owned();
        } else {
            case.2.push(line.to_owned());
        }
    }
    cases
}

/// A case's figures line: the level, Custom's items and the figures.
fn case_figures(line: &str) -> (Level, Items, Figures) {
    let mut f = Figures { target: 60.0, ..Figures::default() };
    let mut setting = Setting { level: Level::Fps, custom: Items::NONE };
    for pair in line.split_whitespace() {
        let (key, value) = pair.split_once('=').unwrap_or_else(|| panic!("`{pair}` is not key=value"));
        let number = |v: &str| v.parse::<f32>().unwrap_or_else(|_| panic!("`{v}` is not a number"));
        let parts: Vec<&str> = value.split('/').collect();
        match key {
            "level" => setting = parse_level(value).expect("a level"),
            "fps" => f.fps = Some(number(value)),
            "ms" => f.frame_ms = Some(number(value)),
            "low" => f.low = Some(number(value)),
            "target" => f.target = number(value),
            "shaders" => f.shaders = Some((parts[0].parse().expect("left"), number(parts[1]))),
            "gen" => {
                let name: &'static str = Box::leak(parts[0].to_owned().into_boxed_str());
                f.generation = Some((name, number(parts[1]), parts[2].parse().expect("multiple")));
            }
            "cpu" => f.cpu = Some([number(parts[0]), number(parts[1])]),
            "cputop" => {
                let items: Vec<String> = value
                    .split(',')
                    .map(|entry| {
                        let (label, ms) = entry.split_once('/').unwrap_or_else(|| panic!("`{entry}` is not label/ms"));
                        format!("{label} {:.1}", number(ms))
                    })
                    .collect();
                f.cpu_top3 = Some(items.join(" · "));
            }
            "flash" => {
                let levels = [Level::Fps, Level::Simple, Level::Detailed, Level::Custom];
                f.flash = Some(*levels.iter().find(|l| l.name().eq_ignore_ascii_case(value)).expect("a level's name"));
            }
            other => panic!("`{other}` is not a figure"),
        }
    }
    (setting.level, setting.custom, f)
}

/// A panel as the shared cases write it.
fn laid_out(p: &Panel) -> Vec<String> {
    let mut lines = vec![format!("columns {}", p.columns)];
    for row in &p.rows {
        let band = match row.band {
            Band::Title => "title",
            Band::Head => "head",
            Band::Bars(_) => "graph",
            _ => "plain",
        };
        let spans: Vec<String> = row.spans.iter().map(|s| format!(" [{}]{}", s.column, s.text)).collect();
        lines.push(format!("{band}{}", spans.concat()));
    }
    lines
}

/// The Deck's preview lays its panels out with the Runtime's widths: the
/// widest Simple and Detailed rows, the graph's width and the rate's least
/// digits are the same numbers on both sides.
#[test]
fn the_deck_uses_the_runtimes_panel_widths() {
    let Some(contract) = deck_file("app/src/contracts/overlay.ts") else { return };
    let constant = |name: &str| -> u16 {
        let at = contract.find(&format!("export const {name} = ")).unwrap_or_else(|| panic!("no {name} in overlay.ts"));
        let rest = &contract[at..];
        let value = rest.split('=').nth(1).and_then(|v| v.split(';').next()).expect("a value");
        value.trim().parse().unwrap_or_else(|_| panic!("{name}: `{}` is not a number", value.trim()))
    };
    assert_eq!(constant("OVERLAY_SIMPLE_COLUMNS"), SIMPLE_COLUMNS);
    assert_eq!(constant("OVERLAY_DETAILED_COLUMNS"), DETAILED_COLUMNS);
    assert_eq!(constant("OVERLAY_GRAPH_COLUMNS"), GRAPH_COLUMNS);
    assert_eq!(constant("OVERLAY_RATE_DIGITS"), RATE_DIGITS);
}

// ---- Reference pictures ----

fn sample() -> Figures {
    Figures {
        fps: Some(58.7),
        frame_ms: Some(17.0),
        target: 60.0,
        low: Some(41.2),
        shaders: Some((312, 46.0)),
        generation: None,
        cpu: Some([3.1, 0.8]),
        cpu_top3: None,
        gpu: Some((12.4, 73.0)),
        draws: Some(4812.0),
        pipelines: Some((1204, 3, 0.0)),
        stall: Some((84.0, Cause::Shaders, 12)),
        vram: Some((6_657_199_308, 10_522_669_875)),
        upscaler: Some(("DLSS K · Quality".to_owned(), [1712, 960], [2560, 1440])),
        cost: Some((0.05, Some(0.01))),
        flash: None,
    }
}

/// 150 frames: even ones at the target with a small wobble, a hitch, a
/// frame that waited for its pipeline, and a slow patch.
fn sample_frames() -> Vec<(f32, bool)> {
    (0..150)
        .map(|i| match i {
            40 => (52.0, false),
            90 => (71.0, true),
            110..=116 => (24.0, false),
            _ => (16.7 + ((i * 7) % 5) as f32 * 0.3 - 0.6, false),
        })
        .collect()
}

/// The panel for `level` with `f` and the graph's strip, at `k`, as shown.
fn shown(level: Level, custom: Items, f: &Figures, k: u32) -> Image {
    let (p, graph) = panel(level, custom, f).expect("a panel");
    let drawn = draw(&p, graph, k);
    match drawn.graph {
        Some((x, y, w, h)) => compose(&drawn.image, &strip(&sample_frames(), f.target, w, h, k), x, y),
        None => drawn.image,
    }
}

fn cases() -> Vec<(&'static str, Image)> {
    let f = sample();
    let generated = Figures { generation: Some(("DLSS", 117.4, 2)), ..sample() };
    let flash = Figures { flash: Some(Level::Detailed), ..sample() };
    let quiet = Figures { shaders: None, stall: None, upscaler: None, cost: Some((0.04, None)), ..sample() };
    let custom = parse_level("custom:fps,gpu,vram,cost").expect("custom").custom;
    vec![
        ("fps-100", shown(Level::Fps, Items::NONE, &f, 2)),
        ("fps-generated-100", shown(Level::Fps, Items::NONE, &generated, 2)),
        ("fps-150", shown(Level::Fps, Items::NONE, &f, 3)),
        ("simple-100", shown(Level::Simple, Items::NONE, &f, 2)),
        ("simple-quiet-100", shown(Level::Simple, Items::NONE, &quiet, 2)),
        ("detailed-100", shown(Level::Detailed, Items::NONE, &f, 2)),
        ("detailed-flash-100", shown(Level::Detailed, Items::NONE, &flash, 2)),
        ("detailed-generated-quiet-150", shown(Level::Detailed, Items::NONE, &Figures { generation: generated.generation, ..quiet }, 3)),
        ("detailed-200", shown(Level::Detailed, Items::NONE, &f, 4)),
        ("custom-100", shown(Level::Custom, custom, &f, 2)),
    ]
}

/// Figures as the next refresh might give them: most values moved, the
/// labels and the rows' kinds as they were.
fn moved(f: &Figures, step: u32) -> Figures {
    let s = step as f32;
    Figures {
        fps: f.fps.map(|v| v + 0.7 * s),
        frame_ms: f.frame_ms.map(|v| v - 0.1 * s),
        low: f.low.map(|v| v + s),
        shaders: f.shaders.map(|(left, rate)| (left.saturating_sub(u64::from(step) * 9), rate + s)),
        cpu: f.cpu.map(|[a, b]| [a + 0.1 * s, b]),
        gpu: f.gpu.map(|(ms, busy)| (ms + 0.2 * s, busy + s)),
        draws: f.draws.map(|d| d + 17.0 * s),
        stall: f.stall.map(|(ms, cause, ago)| (ms, cause, ago + step)),
        cost: f.cost.map(|(cpu, gpu)| (cpu + 0.01 * s, gpu)),
        ..f.clone()
    }
}

/// The drawer, keeping glyphs and unchanged rows from panel to panel, draws
/// every panel byte for byte as the plain drawing does, whatever came
/// before it (another level, another size, a flash, figures moved).
#[test]
fn the_drawer_draws_what_the_plain_drawing_does() {
    let f = sample();
    let custom = parse_level("custom:fps,gpu,vram,cost").expect("custom").custom;
    let quiet = Figures { shaders: None, stall: None, upscaler: None, cost: Some((0.04, None)), ..sample() };
    let flash = Figures { flash: Some(Level::Detailed), ..sample() };
    let generated = Figures { generation: Some(("FSR", 117.4, 2)), ..sample() };
    let mut steps: Vec<(Level, Items, Figures, u32)> = Vec::new();
    for k in [2, 3, 4] {
        for level in [Level::Fps, Level::Simple, Level::Detailed, Level::Custom] {
            for (n, figures) in [&f, &quiet, &flash, &generated].into_iter().enumerate() {
                for step in 0..3 {
                    steps.push((level, custom, moved(figures, step + n as u32), k));
                }
            }
        }
    }
    let mut drawer = Drawer::default();
    for (n, (level, custom, figures, k)) in steps.iter().enumerate() {
        let (p, graph) = panel(*level, *custom, figures).expect("a panel");
        // Every third panel held wider than its own (a rate about 100).
        let least = if n % 3 == 1 { width(&p) + 24 } else { 0 };
        let fast = drawer.draw_at_least(&p, graph, *k, least);
        let plain = draw_plainly_at_least(&p, graph, *k, least);
        assert_eq!(fast.graph, plain.graph, "step {n}: {level:?} at {k}");
        assert!(fast.image == plain.image, "step {n}: {level:?} at {k}: the pictures differ");
    }
}

/// Of the next refresh's panel, only the rows whose text changed are drawn;
/// the same panel again draws none.
#[test]
fn the_drawer_draws_only_the_rows_that_changed() {
    let f = sample();
    let mut drawer = Drawer::default();
    let (p, graph) = panel(Level::Detailed, Items::NONE, &f).expect("a panel");
    drawer.draw(&p, graph, 4);
    assert_eq!(drawer.rows_drawn, p.rows.len(), "the first, whole");
    drawer.draw(&p, graph, 4);
    assert_eq!(drawer.rows_drawn, 0, "the same again");
    let draws = Figures { draws: Some(5000.0), ..sample() };
    let (q, graph) = panel(Level::Detailed, Items::NONE, &draws).expect("a panel");
    drawer.draw(&q, graph, 4);
    assert_eq!(drawer.rows_drawn, 1, "the draws' row");
    drawer.draw(&q, graph, 3);
    assert_eq!(drawer.rows_drawn, q.rows.len(), "another size: whole");
}

fn hash(image: &Image) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&image.width.to_le_bytes());
    h.update(&image.height.to_le_bytes());
    h.update(&image.bytes());
    h.finalize().to_hex().to_string()
}

const REFS: &str = include_str!("refs.txt");

/// Whether this run writes the references anew, from `LARP_BLESS_OVERLAY`
/// (`value`) and whether the `CI` variable is set: only for `1` exactly,
/// and never under CI (refused, not skipped). Err: why the test fails.
fn bless(value: Option<&str>, ci: bool) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some("1") if ci => Err("LARP_BLESS_OVERLAY=1 under CI: the references are written on purpose, by hand, never in CI".to_owned()),
        Some("1") => Ok(true),
        Some(other) => Err(format!("LARP_BLESS_OVERLAY is `{other}`: 1 writes the references anew; unset it to check them")),
    }
}

#[test]
fn only_one_exactly_and_never_under_ci_writes_the_references() {
    assert_eq!(bless(None, false), Ok(false));
    assert_eq!(bless(None, true), Ok(false), "CI checks");
    assert_eq!(bless(Some("1"), false), Ok(true));
    for other in ["", "0", "true", "yes", " 1", "1 "] {
        assert!(bless(Some(other), false).is_err(), "`{other}` is not 1");
    }
    assert!(bless(Some("1"), true).unwrap_err().contains("CI"), "refused under CI, not skipped");
}

#[test]
fn each_level_draws_its_reference_picture() {
    let lines: Vec<String> = cases()
        .iter()
        .map(|(name, image)| format!("{name} {}x{} {}", image.width, image.height, hash(image)))
        .collect();
    let value = std::env::var("LARP_BLESS_OVERLAY").ok();
    if bless(value.as_deref(), std::env::var_os("CI").is_some()).unwrap_or_else(|e| panic!("{e}")) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/overlay/hud");
        std::fs::write(dir.join("refs.txt"), lines.join("\n") + "\n").expect("refs written");
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/overlay-hud");
        std::fs::create_dir_all(&out).expect("a folder for the pictures");
        for (name, image) in cases() {
            png(&out.join(format!("{name}.png")), &image);
            png(&out.join(format!("{name}-over.png")), &over_grounds(&image));
        }
        // A run that wrote them checked nothing: it never passes.
        panic!("refs.txt written anew (and the pictures in target/overlay-hud); run again without LARP_BLESS_OVERLAY to check them");
    }
    let refs: Vec<&str> = REFS.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut wrong = Vec::new();
    for line in &lines {
        let name = line.split(' ').next().unwrap_or_default();
        match refs.iter().find(|r| r.split(' ').next() == Some(name)) {
            Some(r) if r == line => {}
            Some(r) => wrong.push(format!("{name}: drew {line}, the reference is {r}")),
            None => wrong.push(format!("{name}: no reference (drew {line})")),
        }
    }
    assert!(
        wrong.is_empty(),
        "the overlay's pictures differ from refs.txt (LARP_BLESS_OVERLAY=1 writes them anew, on purpose):\n{}",
        wrong.join("\n")
    );
}

/// The processor's share of the overlay, timed (not a check: run with
/// `cargo test --release -p larp-gpu --lib overlay::hud::tests::cost -- --ignored --nocapture`):
/// what each present does (the graph's strip and its copy) and what the
/// overlay's thread does four times a second (the panel drawn: from
/// nothing, once; and a refresh, its figures moved, by the drawer that
/// drew the one before), and the two together a frame at 60 frames a
/// second.
#[test]
#[ignore = "a timing, not a check"]
fn cost_of_the_processor_side() {
    let f = sample();
    let frames = sample_frames();
    for k in [2, 3, 4] {
        let (p, graph) = panel(Level::Detailed, Items::NONE, &f).expect("a panel");
        let n = 40;
        let started = Instant::now();
        let mut drawn = draw_plainly(&p, graph, k);
        for _ in 1..n {
            drawn = draw_plainly(&p, graph, k);
        }
        let plain_ms = started.elapsed().as_secs_f64() * 1000.0 / f64::from(n);
        let started = Instant::now();
        for _ in 0..n {
            std::hint::black_box(draw(&p, graph, k));
        }
        let whole_ms = started.elapsed().as_secs_f64() * 1000.0 / f64::from(n);
        // Refreshes: each panel's figures moved from the last's, by one
        // drawer, as the overlay's thread draws them.
        let panels: Vec<_> = (0..8).map(|step| panel(Level::Detailed, Items::NONE, &moved(&f, step)).expect("a panel")).collect();
        let mut drawer = Drawer::default();
        drawer.draw(&p, graph, k);
        let m = 400;
        let started = Instant::now();
        for i in 0..m {
            let (q, g) = &panels[i % panels.len()];
            std::hint::black_box(drawer.draw(q, *g, k));
        }
        let refresh_ms = started.elapsed().as_secs_f64() * 1000.0 / m as f64;
        let (_, _, w, h) = drawn.graph.expect("a graph");
        let mut out = vec![0u32; (w * h) as usize];
        let m = 2000;
        let started = Instant::now();
        for _ in 0..m {
            let s = strip(&frames, f.target, w, h, k);
            out.copy_from_slice(&s.texels);
        }
        let strip_ms = started.elapsed().as_secs_f64() * 1000.0 / f64::from(m);
        println!(
            "k {k}: Detailed panel {}x{}: plain {plain_ms:.3} ms, drawer from nothing {whole_ms:.3} ms, refresh \
             {refresh_ms:.3} ms (four times a second, on the overlay's thread); strip {w}x{h} drawn and copied in \
             {strip_ms:.4} ms (each present); a frame at 60 fps: {:.4} ms",
            drawn.image.width,
            drawn.image.height,
            refresh_ms * 4.0 / 60.0 + strip_ms
        );
        std::hint::black_box(&out);
    }
}

/// `image` over a ground half light, half dark (a look at its legibility).
fn over_grounds(image: &Image) -> Image {
    let (w, h) = (image.width + 40, image.height + 40);
    let mut ground = Image::blank(w, h);
    for y in 0..h {
        for x in 0..w {
            let light = if x < w / 2 { [236, 232, 220] } else { [28, 44, 36] };
            ground.texels[(y * w + x) as usize] = texel(light, 255);
        }
    }
    compose(&ground, image, 20, 20)
}

/// Writes `image` as an RGBA PNG (its texels made straight again).
fn png(path: &std::path::Path, image: &Image) {
    let mut raw = Vec::new();
    for y in 0..image.height {
        raw.push(0u8);
        for x in 0..image.width {
            let t = image.texels[(y * image.width + x) as usize];
            let a = t >> 24;
            let straight = |c: u32| (c * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
            raw.extend([straight(t & 0xFF), straight(t >> 8 & 0xFF), straight(t >> 16 & 0xFF), a as u8]);
        }
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(kind);
        out.extend(data);
        let mut crc = !0u32;
        for &b in &out[start..] {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
        }
        out.extend((!crc).to_be_bytes());
    };
    let mut header = Vec::new();
    header.extend(image.width.to_be_bytes());
    header.extend(image.height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, _) = zlib_rs::compress_slice(&mut compressed, &raw, zlib_rs::DeflateConfig::new(6));
    chunk(&mut out, b"IDAT", idat);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out).expect("a picture written");
}
