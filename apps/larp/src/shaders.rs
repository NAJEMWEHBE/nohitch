//! Tests of the replacement shaders' sources against the host's view heap
//! layout: the header the build script writes for them
//! (`$OUT_DIR/hlsl/nohitch_slots.hlsli`) names the slots the layer uses,
//! and no source writes those slots in as numbers.

use std::path::{Path, PathBuf};

use larp_hle::heap_layout::{HEAP_VIEW_SLOT, HeapLayout, NULL_SLOT, PORTABLE_VIEWS, TITLE_NULL_SLOT, UNCAPPED_VIEWS};

fn replace_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace")
}

/// The sources of the replacements and their shared includes.
fn sources() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(replace_dir())
        .expect("shaders/replace")
        .flatten()
        .map(|e| e.path())
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("hlsl" | "hlsli")))
        .collect();
    files.sort();
    files
}

#[test]
fn header_matches_rust_consts() {
    let path = Path::new(env!("OUT_DIR")).join("hlsl").join("nohitch_slots.hlsli");
    let header = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    for (name, value) in [
        ("NOHITCH_HEAP_VIEW_SLOT", HEAP_VIEW_SLOT),
        ("NOHITCH_NULL_SLOT", NULL_SLOT),
        ("NOHITCH_TITLE_NULL_SLOT", TITLE_NULL_SLOT),
    ] {
        let line = format!("#define {name} {value}u");
        assert_eq!(header.lines().filter(|l| l.trim_end() == line).count(), 1, "{line} in:\n{header}");
    }
    // And the layer lays both kinds of heap out with those slots.
    for capacity in [PORTABLE_VIEWS, UNCAPPED_VIEWS] {
        let layout = HeapLayout::for_capacity(capacity).unwrap();
        assert_eq!(
            [layout.heap_view_slot(), layout.null_slot(), layout.title_null()],
            [HEAP_VIEW_SLOT, NULL_SLOT, TITLE_NULL_SLOT]
        );
    }
}

/// `text` with its comments (`//` to the line's end, `/* */`) blanked.
fn code_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("//") {
            let end = after.find('\n').unwrap_or(after.len());
            rest = &after[end..];
            out.push(' ');
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |end| &after[end + 2..]);
            out.push(' ');
        } else {
            let c = rest.chars().next().expect("not empty");
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Whole-number occurrences of `digits` in the code of `text`, bare or with
/// a `u` or `U` suffix (`606783`, `606783u`; not `1606783u`, `x606783u`,
/// `606783ul`, `0.606783` or a comment's).
fn literals(text: &str, digits: &str) -> usize {
    let code = code_only(text);
    let bytes = code.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    code.match_indices(digits)
        .filter(|&(at, _)| {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let mut end = at + digits.len();
            if matches!(bytes.get(end), Some(b'u' | b'U')) {
                end += 1;
            }
            !before.is_some_and(word) && !bytes.get(end).is_some_and(|&b| word(b))
        })
        .count()
}

/// Whether `text` includes the slots header (`#include "nohitch_slots.hlsli"`,
/// a comment after it or not).
fn includes_slots_header(text: &str) -> bool {
    crate::replace_out::includes(text).contains(&crate::replace_out::SLOTS_HEADER)
}

#[test]
fn no_magic_slot_literals() {
    let files = sources();
    assert!(files.len() > 1, "no replacement sources found");
    let mut found = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for slot in [HEAP_VIEW_SLOT, NULL_SLOT, TITLE_NULL_SLOT] {
            let n = literals(&text, &slot.to_string());
            if n > 0 {
                found.push(format!("{}: {n} x {slot}u", path.file_name().unwrap().to_string_lossy()));
            }
        }
    }
    assert!(found.is_empty(), "slot numbers written in (use the NOHITCH_* names):\n{}", found.join("\n"));
}

#[test]
fn every_replacement_includes_the_slots_header() {
    for path in sources().iter().filter(|p| p.extension().is_some_and(|e| e == "hlsl")) {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(
            includes_slots_header(&text),
            "{} does not include nohitch_slots.hlsli",
            path.display()
        );
    }
}

#[test]
fn the_literal_finder_sees_whole_numbers_in_code() {
    assert_eq!(literals("a[606783u]; min(i, 999999U); min(j, 999999u)", "999999"), 2);
    // Without the suffix the heap takes it the same.
    assert_eq!(literals("z = 999999; a[999999]", "999999"), 2);
    assert_eq!(literals("x = 1999999u; y = 9999990u; f = 0.999999; g = 999999.0f; w = 999999ul; h = 0x999999", "999999"), 0);
    assert_eq!(literals("// the null slot 999999 ends\n/* 999999u\n 999999 */ x", "999999"), 0);
    assert_eq!(literals("x = 1; // 999999\ny = 999999u;", "999999"), 1);
}

#[test]
fn the_include_is_found_by_its_name() {
    assert!(includes_slots_header("#include \"nohitch_slots.hlsli\" // the slots\n"));
    assert!(includes_slots_header("  #include  \"nohitch_slots.hlsli\"\r\n"));
    assert!(!includes_slots_header("// #include \"nohitch_slots.hlsli\" is wanted\n#include \"other.hlsli\"\n"));
}
