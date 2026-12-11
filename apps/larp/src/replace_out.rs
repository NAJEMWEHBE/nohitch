//! Shared by the build script (`build.rs`, through `#[path]`) and the
//! tests: where the compiled replacement shaders go, and the note the
//! build writes beside one whose source has NVIDIA's view heap slots
//! written in (`larp_gpu` `shader_replace::detect_hardcoded_nv_slots` reads
//! it at run time).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The folder the compiled replacements go to: `<CARGO_TARGET_DIR>\shader-replace`
/// when `target_dir` (that variable) is set and not empty, else
/// `<repo>\target\shader-replace`. A relative `CARGO_TARGET_DIR` is taken
/// from the repository's root (cargo takes it from where it was run, which
/// a build script cannot know; the root is where it is run from).
pub fn shader_replace_out(repo: &Path, target_dir: Option<&OsStr>) -> PathBuf {
    let target = match target_dir.filter(|d| !d.is_empty()).map(Path::new) {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        Some(dir) => repo.join(dir),
        None => repo.join("target"),
    };
    target.join("shader-replace")
}

// The host's view heap slots, from the one file that has them (`larp_gpu`
// `descriptor::layout` reads it too).
include!("../../../crates/larp-gpu/src/descriptor/slots.in.rs");

/// The host's view heap slots a replacement may have written in, by the
/// name `nohitch_slots.hlsli` ([`slots_header`]) gives each: the heap's own
/// view, the null slot that ends the host's slots and the title's null slot
/// before them. The same numbers on every host (`larp_gpu`
/// `descriptor::layout::HeapLayout`).
pub const SLOTS: [(&str, u32); 3] = [
    ("NOHITCH_HEAP_VIEW_SLOT", HEAP_VIEW_SLOT),
    ("NOHITCH_NULL_SLOT", NULL_SLOT),
    ("NOHITCH_TITLE_NULL_SLOT", TITLE_NULL_SLOT),
];

/// The include the replacement sources take the slots from
/// (`#include "nohitch_slots.hlsli"`), which the build writes into its
/// own folder and names to the compiler (`-I`).
pub const SLOTS_HEADER: &str = "nohitch_slots.hlsli";

/// The text of [`SLOTS_HEADER`]: each slot of [`SLOTS`] as `#define <name>
/// <number>u`, and the count of the host's own slots.
pub fn slots_header() -> String {
    let mut text = String::from(
        "// nohitch_slots.hlsli: the view heap slots the host keeps for itself, the same on every host. Written by\n\
         // apps/larp/build.rs from crates/larp-gpu/src/descriptor/slots.in.rs: change that file, not this one.\n\
         #ifndef NOHITCH_SLOTS_HLSLI\n\
         #define NOHITCH_SLOTS_HLSLI\n",
    );
    for (name, slot) in SLOTS {
        text.push_str(&format!("#define {name} {slot}u\n"));
    }
    text.push_str(&format!("#define NOHITCH_RESERVED_VIEW_SLOTS {RESERVED_VIEW_SLOTS}u\n#endif\n"));
    text
}

/// The `.slots` note for a replacement whose source (with its includes)
/// is `source`: the slots of [`SLOTS`] it has written in, as whole numbers
/// or by their names, one number a line; `None` when it has none.
pub fn nv_slot_note(source: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let whole = |text: &str, suffix_ok: bool| {
        source.match_indices(text).any(|(at, _)| {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(at + text.len()).copied();
            !before.is_some_and(word) && !after.is_some_and(|b| !(suffix_ok && (b == b'u' || b == b'U')) && word(b))
        })
    };
    let found: Vec<u32> = SLOTS
        .into_iter()
        .filter(|&(name, slot)| whole(&slot.to_string(), true) || whole(name, false))
        .map(|(_, slot)| slot)
        .collect();
    (!found.is_empty()).then(|| found.iter().map(|d| format!("{d}\n")).collect())
}

/// The build's own outputs among `outputs` (file names in the output folder)
/// whose source is no longer among `sources` (file names in
/// `shaders/replace`), in the order given: a `.dxil` or `.slots` without its
/// `.hlsl`, a `.views` or `.interface` without itself. The layer loads every
/// container in the folder, so a replacement taken out of the repository
/// must leave the folder too. Files not named `<16 hex digits>.<stage>.<kind>`
/// are not the build's and are left alone.
pub fn orphaned_outputs<'a>(outputs: &[&'a str], sources: &[&str]) -> Vec<&'a str> {
    outputs
        .iter()
        .copied()
        .filter(|name| {
            let mut parts = name.split('.');
            let (Some(hash), Some(stage), Some(kind), None) = (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            let ours = hash.len() == 16
                && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && matches!(stage, "compute" | "pixel" | "vertex" | "mesh");
            let source = match kind {
                "dxil" | "slots" => format!("{hash}.{stage}.hlsl"),
                "views" | "interface" => (*name).to_owned(),
                _ => return false,
            };
            ours && !sources.contains(&source.as_str())
        })
        .collect()
}

/// The files `source` includes by name (`#include "name"`), in order.
pub fn includes(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("#include"))
        .filter_map(|rest| rest.trim().strip_prefix('"').and_then(|r| r.split_once('"')).map(|(name, _)| name))
        .collect()
}

/// `source` followed by the text of every file it includes, directly or
/// through another include, each once (a cycle ends where it repeats);
/// `read` gives a file's text by its included name, `None` for one that is
/// not a source's (the slots header, which names every slot).
pub fn with_includes(source: &str, read: impl Fn(&str) -> Option<String>) -> String {
    let mut all = source.to_owned();
    let mut seen: Vec<String> = Vec::new();
    let mut queue: Vec<String> = includes(source).into_iter().map(str::to_owned).collect();
    while let Some(name) = queue.pop() {
        if seen.contains(&name) {
            continue;
        }
        if let Some(text) = read(&name) {
            queue.extend(includes(&text).into_iter().map(str::to_owned));
            all.push('\n');
            all.push_str(&text);
        }
        seen.push(name);
    }
    all
}

/// The files of the output folder (`outputs`, by name) the build made from
/// a source no longer in `sources` (the names in `shaders/replace`): the
/// layer would still load them. Only names the build gives, `<16 hex
/// digits>.<stage>.<dxil|slots|views|interface>`; anything else is left.
#[allow(dead_code)]
pub fn stale_outputs<'a>(sources: &[&str], outputs: &[&'a str]) -> Vec<&'a str> {
    orphaned_outputs(outputs, sources)
}

/// What the compiled outputs depend on besides their sources: the
/// compiler `dxc` (its path, and the size and time of it and of
/// `dxcompiler.dll` beside it, which does the compiling) and its `flags`.
/// When it changes every replacement is compiled again.
pub fn compiler_stamp(dxc: &Path, flags: &[&str]) -> String {
    let file = |path: &Path| match std::fs::metadata(path) {
        Ok(m) => {
            let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            format!("{} {} {:?}\n", path.display(), m.len(), time)
        }
        Err(_) => format!("{} -\n", path.display()),
    };
    let library = dxc.with_file_name("dxcompiler.dll");
    format!("{}{}flags {}\n", file(dxc), file(&library), flags.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_follows_cargo_target_dir() {
        let repo = Path::new(r"C:\src\kerosene");
        assert_eq!(shader_replace_out(repo, None), PathBuf::from(r"C:\src\kerosene\target\shader-replace"));
        assert_eq!(
            shader_replace_out(repo, Some(OsStr::new(""))),
            PathBuf::from(r"C:\src\kerosene\target\shader-replace")
        );
        assert_eq!(
            shader_replace_out(repo, Some(OsStr::new(r"D:\build\kerosene-target"))),
            PathBuf::from(r"D:\build\kerosene-target\shader-replace")
        );
        assert_eq!(
            shader_replace_out(repo, Some(OsStr::new("out"))),
            PathBuf::from(r"C:\src\kerosene\out\shader-replace")
        );
    }

    #[test]
    fn the_note_lists_the_nv_slots_found() {
        assert_eq!(nv_slot_note("a[606783u]; min(i, 999999u)").as_deref(), Some("606783\n999999\n"));
        assert_eq!(nv_slot_note("min(i, 999999u)").as_deref(), Some("999999\n"));
        assert_eq!(nv_slot_note("min(i, 2097151u); x = 1999999u; f = 0.999999;"), None);
        assert_eq!(nv_slot_note(""), None);
    }

    #[test]
    fn the_note_lists_the_slots_named() {
        assert_eq!(
            nv_slot_note("a[NOHITCH_HEAP_VIEW_SLOT]; min(min(i, NOHITCH_TITLE_NULL_SLOT), NOHITCH_NULL_SLOT)").as_deref(),
            Some("606783\n999999\n606782\n")
        );
        assert_eq!(nv_slot_note("min(i, NOHITCH_NULL_SLOT)").as_deref(), Some("999999\n"));
        assert_eq!(nv_slot_note("NOHITCH_NULL_SLOTS; X_NOHITCH_HEAP_VIEW_SLOT"), None);
    }

    #[test]
    fn the_header_defines_every_slot() {
        let header = slots_header();
        for (name, slot) in SLOTS {
            assert!(header.contains(&format!("\n#define {name} {slot}u\n")), "{name} in:\n{header}");
        }
        assert!(header.contains("#define NOHITCH_RESERVED_VIEW_SLOTS 393216u\n"));
        // Guarded: a source that takes it twice (itself and through an include) compiles.
        assert!(header.contains("#ifndef NOHITCH_SLOTS_HLSLI\n#define NOHITCH_SLOTS_HLSLI\n") && header.ends_with("#endif\n"));
        // And the header names itself.
        assert!(header.starts_with(&format!("// {SLOTS_HEADER}:")));
    }

    #[test]
    fn the_note_sees_slots_in_nested_includes() {
        let files = |name: &str| match name {
            "a.hlsli" => Some("#include \"b.hlsli\"\n".to_owned()),
            "b.hlsli" => Some("#include \"a.hlsli\"\nx = ResourceDescriptorHeap[NOHITCH_NULL_SLOT];\n".to_owned()),
            _ => None,
        };
        let all = with_includes("#include \"a.hlsli\"\n#include \"nohitch_slots.hlsli\"\n", files);
        assert_eq!(nv_slot_note(&all).as_deref(), Some("999999\n"));
        // Each file once, cycles included.
        assert_eq!(all.matches("ResourceDescriptorHeap").count(), 1);
    }

    #[test]
    fn outputs_without_their_source_are_stale() {
        let sources = ["0123456789abcdef.compute.hlsl", "0123456789abcdef.compute.views", "trace.hlsli", "README.md"];
        let outputs = [
            "0123456789abcdef.compute.dxil",
            "0123456789abcdef.compute.slots",
            "0123456789abcdef.compute.views",
            "0123456789abcdef.compute.interface",
            "fedcba9876543210.pixel.dxil",
            "fedcba9876543210.pixel.slots",
            "fedcba9876543210.pixel.views",
            "fedcba9876543210.pixel.dxil.123-0.part",
            "notes.txt",
            "FEDCBA9876543210.pixel.dxil",
        ];
        assert_eq!(
            stale_outputs(&sources, &outputs),
            [
                "0123456789abcdef.compute.interface",
                "fedcba9876543210.pixel.dxil",
                "fedcba9876543210.pixel.slots",
                "fedcba9876543210.pixel.views",
            ]
        );
    }

    #[test]
    fn outputs_whose_source_is_gone_are_orphans() {
        let sources = ["0123456789abcdef.compute.hlsl", "0123456789abcdef.compute.views", "1111111111111111.pixel.hlsl"];
        let outputs = [
            "0123456789abcdef.compute.dxil",
            "0123456789abcdef.compute.slots",
            "0123456789abcdef.compute.views",
            "1111111111111111.pixel.dxil",
            // Their sources were removed from the repository.
            "2222222222222222.compute.dxil",
            "2222222222222222.compute.slots",
            "2222222222222222.compute.views",
            "2222222222222222.compute.interface",
            "1111111111111111.pixel.views",
            // Not the build's: left alone.
            "notes.txt",
            "2222222222222222.compute.dxil.part",
            "nothex0000000000.compute.dxil",
        ];
        assert_eq!(
            orphaned_outputs(&outputs, &sources),
            [
                "2222222222222222.compute.dxil",
                "2222222222222222.compute.slots",
                "2222222222222222.compute.views",
                "2222222222222222.compute.interface",
                "1111111111111111.pixel.views",
            ]
        );
    }

    #[test]
    fn the_compiler_stamp_follows_the_compiler_and_its_flags() {
        let dir = std::env::temp_dir().join(format!("larp-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dxc = dir.join("dxc.exe");
        std::fs::write(&dxc, b"one").unwrap();
        let first = compiler_stamp(&dxc, &["-O3"]);
        assert_eq!(compiler_stamp(&dxc, &["-O3"]), first);
        assert_ne!(compiler_stamp(&dxc, &["-O2"]), first);
        std::fs::write(&dxc, b"other build").unwrap();
        assert_ne!(compiler_stamp(&dxc, &["-O3"]), first);
        // The compiler's library beside it counts too.
        let second = compiler_stamp(&dxc, &["-O3"]);
        std::fs::write(dir.join("dxcompiler.dll"), b"lib").unwrap();
        assert_ne!(compiler_stamp(&dxc, &["-O3"]), second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn includes_are_read_by_name() {
        let src = "#include \"trace_shadow_rays.hlsli\"\n  #include \"b.h\" // x\n#include <sys>\nint x;";
        assert_eq!(includes(src), ["trace_shadow_rays.hlsli", "b.h"]);
    }
}
