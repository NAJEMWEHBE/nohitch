//! COFF import libraries (`.lib`).
//!
//! An umbrella import library tells us which DLL provides each API that a
//! console title may link against. That is the map the runtime needs to
//! decide which of our implementations answers which import.

use object::read::archive::ArchiveFile;
use object::read::coff::{ImportFile, ImportName, ImportType};

use crate::{ImportSymbol, PeError};

/// One `dll!export` pair described by an import library.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibImport {
    pub dll: String,
    pub export: ImportSymbol,
    pub kind: LibImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LibImportKind {
    Code,
    Data,
    Const,
}

/// Result of reading an import library.
#[derive(Debug, Default)]
pub struct ImportLibrary {
    pub imports: Vec<LibImport>,
    /// Members that are not short-format import objects (regular objects,
    /// long-format import descriptors). Reported so nothing is silently lost.
    pub other_members: usize,
}

impl ImportLibrary {
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let archive = ArchiveFile::parse(data)?;
        let mut lib = ImportLibrary::default();
        for member in archive.members() {
            let member = member?;
            let bytes = member.data(data)?;
            match ImportFile::parse(bytes) {
                Ok(import) => lib.imports.push(LibImport {
                    dll: String::from_utf8_lossy(import.dll()).into_owned(),
                    export: match import.import() {
                        ImportName::Name(name) => ImportSymbol::Name {
                            hint: 0,
                            name: String::from_utf8_lossy(name).into_owned(),
                        },
                        ImportName::Ordinal(o) => ImportSymbol::Ordinal(o),
                    },
                    kind: match import.import_type() {
                        ImportType::Code => LibImportKind::Code,
                        ImportType::Data => LibImportKind::Data,
                        ImportType::Const => LibImportKind::Const,
                    },
                }),
                // The short-import signature (Sig1 0, Sig2 0xFFFF, Version
                // 0; anonymous objects share the first two and have a
                // later version): an import that is broken, not another
                // kind of member.
                Err(e) if bytes.starts_with(&[0, 0, 0xFF, 0xFF, 0, 0]) => {
                    return Err(PeError::Malformed(format!("short import object: {e}")));
                }
                Err(_) => lib.other_members += 1,
            }
        }
        lib.imports.sort();
        lib.imports.dedup();
        Ok(lib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `!<arch>` archive of `members` (name, bytes).
    fn archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        for (name, data) in members {
            let header = format!("{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", format!("{name}/"), 0, 0, 0, 644, data.len());
            assert_eq!(header.len(), 60);
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        out
    }

    /// A short-format import object: the 20-byte header, then the symbol
    /// and DLL names.
    fn short_import(symbol: &str, dll: &str) -> Vec<u8> {
        let names = format!("{symbol}\0{dll}\0");
        let mut out = vec![0, 0, 0xFF, 0xFF, 0, 0, 0x64, 0x86, 0, 0, 0, 0];
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // hint
        out.extend_from_slice(&(1u16 << 2).to_le_bytes()); // code, by name
        out.extend_from_slice(names.as_bytes());
        out
    }

    #[test]
    fn short_imports_are_read_and_other_members_counted() {
        let good = short_import("Func", "lib.dll");
        let lib = ImportLibrary::parse(&archive(&[("a.obj", &good), ("b.obj", &[0x64, 0x86, 0, 0])])).unwrap();
        assert_eq!(lib.imports.len(), 1);
        assert_eq!(lib.imports[0].dll, "lib.dll");
        assert_eq!(lib.other_members, 1);
    }

    /// A member with the short-import signature that does not parse is a
    /// broken import, not "some other member": refused, not lost.
    #[test]
    fn a_broken_short_import_is_malformed() {
        let mut broken = short_import("Func", "lib.dll");
        broken.truncate(16);
        assert!(matches!(ImportLibrary::parse(&archive(&[("a.obj", &broken)])), Err(PeError::Malformed(_))));
    }
}
