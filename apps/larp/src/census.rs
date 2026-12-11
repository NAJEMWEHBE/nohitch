//! Which imports do titles need, and which do we cover?

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use larp_hle::{HleResolver, HostPolicy};
use larp_loader::Provenance;
use larp_pe::{ImageInfo, ImportSymbol};

#[derive(Default)]
struct DllStats {
    functions: BTreeSet<Function>,
    hle: usize,
    host: usize,
    missing: usize,
    images: BTreeSet<PathBuf>,
}

/// An imported function by name or ordinal; the hint, which differs from
/// image to image, is not part of it.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Function {
    Name(String),
    Ordinal(u16),
}

impl DllStats {
    /// Counts the dll's function `symbol`, classed `class`, once across
    /// all images.
    fn count(&mut self, symbol: &ImportSymbol, class: Option<Provenance>) {
        let function = match symbol {
            ImportSymbol::Name { name, .. } => Function::Name(name.clone()),
            ImportSymbol::Ordinal(o) => Function::Ordinal(*o),
        };
        if self.functions.insert(function) {
            match class {
                Some(Provenance::Hle) => self.hle += 1,
                Some(Provenance::Host) => self.host += 1,
                Some(Provenance::Title) => unreachable!("census maps no title DLLs"),
                None => self.missing += 1,
            }
        }
    }
}

pub fn run(paths: Vec<PathBuf>, strict: bool, list_missing: bool) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });

    let mut images = 0usize;
    let mut failed = Vec::new();
    let mut dlls: BTreeMap<String, DllStats> = BTreeMap::new();
    let mut missing: BTreeMap<(String, String), BTreeSet<PathBuf>> = BTreeMap::new();

    for root in &paths {
        let walk = crate::walk::files(root)?;
        failed.extend(walk.unread);
        for entry in walk.files {
            let path = entry.path();
            match looks_like_pe(path) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    failed.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            }
            let info = match std::fs::read(path)
                .map_err(anyhow::Error::from)
                .and_then(|d| ImageInfo::parse(&d).map_err(anyhow::Error::from))
            {
                Ok(info) => info,
                Err(e) => {
                    failed.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            };
            images += 1;
            for module in info.imports.iter().chain(&info.delay_imports) {
                let key = module.dll.to_ascii_lowercase();
                let stats = dlls.entry(key.clone()).or_default();
                stats.images.insert(path.to_path_buf());
                for e in &module.entries {
                    let class = resolver.classify(&module.dll, &e.symbol);
                    if class.is_none() {
                        missing
                            .entry((key.clone(), e.symbol.to_string()))
                            .or_default()
                            .insert(path.to_path_buf());
                    }
                    stats.count(&e.symbol, class);
                }
            }
        }
    }

    println!("{images} images scanned, {} unreadable", failed.len());
    for (p, e) in &failed {
        println!("  skipped {}: {e}", p.display());
    }
    println!(
        "\n{:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
        "dll", "funcs", "hle", "host", "missing", "images"
    );
    let (mut f, mut h, mut o, mut m) = (0, 0, 0, 0);
    for (dll, s) in &dlls {
        println!(
            "{dll:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
            s.functions.len(),
            s.hle,
            s.host,
            s.missing,
            s.images.len()
        );
        f += s.functions.len();
        h += s.hle;
        o += s.host;
        m += s.missing;
    }
    println!("{:<56} {f:>6} {h:>6} {o:>6} {m:>8}", "TOTAL");

    if list_missing {
        let mut rows: Vec<_> = missing.into_iter().collect();
        rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        println!("\nmissing (by number of images using it)");
        for ((dll, sym), users) in rows {
            println!("  {:>4}  {dll}!{sym}", users.len());
        }
    }
    Ok(())
}

/// Cheap pre-filter: an `MZ` header, regardless of extension (console
/// packages do not always use .exe/.dll). A file under two bytes is no
/// match; one that cannot be opened or read is an error.
fn looks_like_pe(path: &Path) -> std::io::Result<bool> {
    let mut magic = [0u8; 2];
    match std::fs::File::open(path)?.read_exact(&mut magic) {
        Ok(()) => Ok(&magic == b"MZ"),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_function_is_counted_once_whatever_its_hint() {
        let mut stats = DllStats::default();
        let named = |hint| ImportSymbol::Name { hint, name: "Sleep".to_owned() };
        stats.count(&named(1), None);
        stats.count(&named(7), None);
        stats.count(&ImportSymbol::Ordinal(7), Some(Provenance::Host));
        assert_eq!((stats.functions.len(), stats.missing, stats.host), (2, 1, 1));
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_no_non_match() {
        let dir = std::env::temp_dir().join(format!("larp-census-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes, pe) in [("pe.bin", &b"MZ\x90\0"[..], true), ("short.bin", b"M", false), ("other.bin", b"ELF", false)] {
            std::fs::write(dir.join(name), bytes).unwrap();
            assert_eq!(looks_like_pe(&dir.join(name)).unwrap(), pe, "{name}");
        }
        assert!(looks_like_pe(&dir.join("missing.bin")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_root_that_cannot_be_read_fails_the_census() {
        let missing = std::env::temp_dir().join(format!("larp-census-missing-{}", std::process::id()));
        assert!(run(vec![missing], false, false).is_err());
    }
}
