//! Survey shader containers: bitcode, console additions and native code.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use larp_game::sgd5;
use larp_shader::gfx10::{self, Instruction};
use larp_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, native_programs};

/// Files above this size are skipped (read whole into memory for now).
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub(crate) enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub(crate) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data, .. } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Source::Raw { offset, .. } => format!("@{offset:#x}"),
            Source::Packed(r) => format!("@{:#x} {}", r.offset, r.name.unwrap_or("?")),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
pub(crate) fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    // A record's deflate stream (`n - 12` bytes from 12 past its marker,
    // `n` the u32 before the marker: `larp_game::sgd5`) may keep its
    // container in a stored block, as is: found there, it is the record's,
    // already listed.
    let packed: Vec<std::ops::Range<usize>> = out
        .iter()
        .filter_map(|s| match s {
            Source::Packed(r) => {
                let n = data.get(r.offset.checked_sub(4)?..r.offset)?;
                Some(r.offset + 12..r.offset + u32::from_le_bytes(n.try_into().ok()?) as usize)
            }
            Source::Raw { .. } => None,
        })
        .collect();
    // Exactly the bytes the parser checked: what follows a container is not
    // part of it (nor of its hash).
    let raw = memchr::memmem::find_iter(data, b"DXBC").filter(|at| !packed.iter().any(|r| r.contains(at))).filter_map(|offset| {
        let size = Container::parse(&data[offset..]).ok()?.size;
        Some(Source::Raw {
            offset,
            data: &data[offset..offset + size],
        })
    });
    out.extend(raw);
    out
}

#[derive(Default)]
struct Totals {
    containers: usize,
    with_dxil_part: usize,
    with_bitcode: usize,
    standard_layout: usize,
    xdat: usize,
    xbop: usize,
    kinds: BTreeMap<String, usize>,
    with_native: usize,
    native_stages: BTreeMap<HwStage, usize>,
    native_errors: BTreeMap<String, usize>,
    decoded: usize,
    instructions: usize,
    unnamed: BTreeMap<String, usize>,
    decode_errors: BTreeMap<&'static str, usize>,
    files_with_shaders: usize,
}

pub fn run(paths: Vec<PathBuf>, verbose: bool, disasm: bool) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let mut t = Totals::default();
    let mut unread = Vec::new();
    for root in &paths {
        let walk = crate::walk::files(root)?;
        unread.extend(walk.unread);
        for entry in walk.files {
            let path = entry.path();
            if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_FILE {
                eprintln!("skipping large file {}", path.display());
                continue;
            }
            let data = match std::fs::read(path) {
                Ok(data) => data,
                Err(e) => {
                    unread.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            };
            let mut found_here = 0;
            for source in sources(&data) {
                let Some(bytes) = source.bytes() else {
                    eprintln!("corrupt record {}{}", path.display(), source.label());
                    continue;
                };
                let Ok(container) = Container::parse(&bytes) else {
                    continue;
                };
                found_here += 1;
                t.containers += 1;
                let dxil = container.part(FourCC::DXIL);
                t.with_dxil_part += usize::from(dxil.is_some());
                let program = dxil.and_then(|p| DxilProgram::parse(p.data).ok());
                let mut listing = Vec::new();
                // Independent of the bitcode: titles may strip it.
                let native = match dxil.map(|p| native_programs(p.data)) {
                    Some(Ok(programs)) if !programs.is_empty() => {
                        t.with_native += 1;
                        let mut list = Vec::new();
                        for n in &programs {
                            *t.native_stages.entry(n.stage).or_default() += 1;
                            list.push(format!("{:?} {} B", n.stage, n.code.len()));
                            match gfx10::decode(&n.code) {
                                Ok(insts) => {
                                    t.decoded += 1;
                                    t.instructions += insts.len();
                                    for i in insts.iter().filter(|i| i.name().is_none()) {
                                        let key = format!("{:?} {:#x}", i.encoding, i.opcode);
                                        *t.unnamed.entry(key).or_default() += 1;
                                    }
                                    if disasm {
                                        // What a rule that replaces code is keyed by.
                                        listing.push(format!(
                                            "    code {} B, FNV-1a {:#018x}",
                                            n.code.len(),
                                            larp_shader::emit::code_key(&n.code)
                                        ));
                                        listing
                                            .extend(n.layout.iter().map(|p| format!("    {p:?}")));
                                        listing.extend(n.used.iter().map(|u| format!("    {u:?}")));
                                        listing.extend(
                                            insts.iter().map(|i| format_instruction(i, n.wave64)),
                                        );
                                    }
                                }
                                Err(e) => {
                                    let reason = match e {
                                        ShaderError::Isa { reason, .. } => reason,
                                        _ => "other",
                                    };
                                    *t.decode_errors.entry(reason).or_default() += 1;
                                    list.push(format!("({e})"));
                                }
                            }
                        }
                        format!(", native {}", list.join(" "))
                    }
                    Some(Err(e)) => {
                        *t.native_errors.entry(e.to_string()).or_default() += 1;
                        format!(", native: {e}")
                    }
                    _ => String::new(),
                };
                let line = match &program {
                    Some(p) => {
                        t.with_bitcode += 1;
                        let x = p.xbox_extras();
                        t.standard_layout += usize::from(p.is_standard_layout());
                        t.xdat += usize::from(x.xdat);
                        t.xbop += usize::from(x.xbop);
                        *t.kinds.entry(format!("{:?}", p.kind)).or_default() += 1;
                        format!(
                            "{:?} sm{}.{} bitcode {} B, xdat {}, xbop {}",
                            p.kind,
                            p.shader_model.0,
                            p.shader_model.1,
                            p.bitcode.len(),
                            x.xdat,
                            x.xbop
                        )
                    }
                    None => "no parsable DXIL program".to_owned(),
                } + &native;
                if verbose {
                    println!("{}{}: {line}", path.display(), source.label());
                    for l in &listing {
                        println!("{l}");
                    }
                }
            }
            t.files_with_shaders += usize::from(found_here > 0);
        }
    }
    println!(
        "containers found       {} (in {} files)",
        t.containers, t.files_with_shaders
    );
    println!("  with DXIL part       {}", t.with_dxil_part);
    println!("  with LLVM bitcode    {}", t.with_bitcode);
    println!("  PC-standard layout   {}", t.standard_layout);
    println!("  XDAT prefix          {}", t.xdat);
    println!("  xbop trailer         {}", t.xbop);
    for (k, n) in &t.kinds {
        println!("  {k:<20} {n}");
    }
    println!("  with native code     {}", t.with_native);
    for (stage, n) in &t.native_stages {
        println!("    {:<18} {n}", format!("{stage:?}"));
    }
    for (e, n) in &t.native_errors {
        println!("  native unreadable    {n}: {e}");
    }
    if t.with_native > 0 {
        println!(
            "  decoded programs     {} ({} instructions)",
            t.decoded, t.instructions
        );
        for (e, n) in &t.decode_errors {
            println!("  decode failed        {n}: {e}");
        }
        let mut unnamed: Vec<_> = t.unnamed.iter().collect();
        unnamed.sort_by_key(|&(_, n)| std::cmp::Reverse(*n));
        for (op, n) in unnamed.iter().take(10) {
            println!("  opcode not in table  {op} x{n}");
        }
    }
    if t.containers == 0 {
        println!("(none found: shaders may sit in compressed or encrypted archives)");
    }
    crate::walk::report_unread(&unread);
    Ok(())
}

fn format_instruction(i: &Instruction, wave64: bool) -> String {
    let words: Vec<_> = i.words.iter().map(|w| format!("{w:08X}")).collect();
    let text = match i.name() {
        Some(_) => i.text(wave64),
        None => format!("<{:?} {:#x}>", i.encoding, i.opcode),
    };
    format!("    {:06x}: {:<44} {text}", i.offset, words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty container: the header alone, no parts.
    fn container() -> Vec<u8> {
        let mut c = b"DXBC".to_vec();
        c.extend([0u8; 16]);
        c.extend(1u16.to_le_bytes());
        c.extend(0u16.to_le_bytes());
        c.extend(32u32.to_le_bytes());
        c.extend(0u32.to_le_bytes());
        c
    }

    /// An SGD5 file of one record whose deflate stream keeps `content` in
    /// a stored (uncompressed) block, so its bytes lie in the file as they are.
    fn sgd5_stored(content: &[u8]) -> Vec<u8> {
        let len = content.len() as u16;
        let mut deflate = vec![0x01];
        deflate.extend(len.to_le_bytes());
        deflate.extend((!len).to_le_bytes());
        deflate.extend(content);
        let n = (deflate.len() + 12) as u32;
        let mut file = b"SGD5".to_vec();
        file.push(5);
        file.extend(b"name\0");
        file.push(0x32);
        file.extend(n.to_le_bytes());
        file.extend(0x000D_DCE7_u32.to_le_bytes());
        file.extend(n.to_le_bytes());
        file.extend((content.len() as u32).to_le_bytes());
        file.extend(deflate);
        file
    }

    #[test]
    fn a_container_in_a_stored_record_is_found_once() {
        let mut file = sgd5_stored(&container());
        let found = sources(&file);
        assert_eq!(found.len(), 1, "{:?}", found.iter().map(Source::label).collect::<Vec<_>>());
        assert!(matches!(found[0], Source::Packed(_)));
        assert_eq!(found[0].bytes().unwrap().as_ref(), container());
        // One stored as is outside any record is still found.
        file.extend(container());
        assert_eq!(sources(&file).len(), 2);
    }

    #[test]
    fn a_survey_of_a_root_that_cannot_be_read_fails() {
        let missing = std::env::temp_dir().join(format!("larp-survey-missing-{}", std::process::id()));
        assert!(run(vec![missing], false, false).is_err());
    }
}
