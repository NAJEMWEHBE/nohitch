use object::LittleEndian as LE;
use object::Object;
use object::pe::{self, ImageNtHeaders64};
use object::read::pe::{
    ExportTarget, ImageNtHeaders, ImageOptionalHeader, Import, ImportTable, ImportThunkList,
    PeFile64,
};

use crate::layout::{self, dir};
use crate::{MACHINE_AMD64, PeError};

/// Everything we need to know about a PE32+ image, extracted in one pass.
#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub machine: u16,
    /// `IMAGE_FILE_HEADER::Characteristics`.
    pub characteristics: u16,
    pub timestamp: u32,
    pub subsystem: u16,
    /// `IMAGE_OPTIONAL_HEADER64::DllCharacteristics`.
    pub dll_characteristics: u16,
    pub image_base: u64,
    pub size_of_image: u32,
    pub entry_rva: u32,
    pub stack_reserve: u64,
    pub stack_commit: u64,
    pub sections: Vec<SectionInfo>,
    pub imports: Vec<ImportModule>,
    pub delay_imports: Vec<ImportModule>,
    pub exports: Vec<ExportInfo>,
    pub tls: Option<TlsInfo>,
    pub has_relocations: bool,
    pub has_exception_table: bool,
    pub has_load_config: bool,
    pub codeview: Option<CodeViewInfo>,
}

#[derive(Debug, Clone)]
pub struct SectionInfo {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub characteristics: u32,
}

/// One imported DLL and the functions taken from it.
#[derive(Debug, Clone)]
pub struct ImportModule {
    /// DLL name exactly as written in the image (case preserved).
    pub dll: String,
    pub entries: Vec<ImportEntry>,
}

#[derive(Debug, Clone)]
pub struct ImportEntry {
    pub symbol: ImportSymbol,
    /// RVA of the 8-byte IAT slot the loader must fill in.
    pub iat_slot_rva: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ImportSymbol {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

impl std::fmt::Display for ImportSymbol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportSymbol::Name { name, .. } => f.write_str(name),
            ImportSymbol::Ordinal(o) => write!(f, "#{o}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportInfo {
    pub name: Option<String>,
    pub ordinal: u16,
    /// `None` for forwarded exports.
    pub rva: Option<u32>,
    /// `"dll.name"` or `"dll.#ordinal"` for forwarded exports.
    pub forward: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TlsInfo {
    /// RVA of `IMAGE_TLS_DIRECTORY64`.
    pub directory_rva: u32,
    /// VA (at the preferred base) of the callback array, 0 if none.
    pub callbacks_va: u64,
    /// Callback RVAs, in call order.
    pub callback_rvas: Vec<u32>,
}

/// CodeView (RSDS) record: identifies the exact build that produced an image.
#[derive(Debug, Clone)]
pub struct CodeViewInfo {
    pub pdb_path: String,
    pub guid: [u8; 16],
    pub age: u32,
}

impl CodeViewInfo {
    /// The key symbol servers use: GUID (Windows byte order) + age.
    pub fn symbol_key(&self) -> String {
        let g = &self.guid;
        let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
        let d2 = u16::from_le_bytes([g[4], g[5]]);
        let d3 = u16::from_le_bytes([g[6], g[7]]);
        let mut s = format!("{d1:08X}{d2:04X}{d3:04X}");
        for b in &g[8..] {
            s.push_str(&format!("{b:02X}"));
        }
        s.push_str(&format!("{:X}", self.age));
        s
    }
}

/// Upper bound on TLS callbacks we are willing to walk (defends against garbage).
const MAX_TLS_CALLBACKS: usize = 1024;

impl ImageInfo {
    /// Parses a complete PE32+ x86-64 image from its file bytes.
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let kind = object::FileKind::parse(data)?;
        if kind != object::FileKind::Pe64 {
            return Err(PeError::Unsupported(format!(
                "expected PE32+, found {kind:?}"
            )));
        }
        let file = PeFile64::parse(data)?;
        let nt = file.nt_headers();
        let fh = nt.file_header();
        let opt = nt.optional_header();

        let machine = fh.machine.get(LE).0;
        if machine != MACHINE_AMD64 {
            return Err(PeError::Unsupported(format!(
                "machine 0x{machine:04x} is not AMD64"
            )));
        }

        let sections = file
            .section_table()
            .iter()
            .map(|s| SectionInfo {
                name: String::from_utf8_lossy(s.raw_name()).into_owned(),
                rva: s.virtual_address.get(LE),
                virtual_size: s.virtual_size.get(LE),
                file_offset: s.pointer_to_raw_data.get(LE),
                file_size: s.size_of_raw_data.get(LE),
                characteristics: s.characteristics.get(LE).0,
            })
            .collect();

        let dir_present = |index: usize| {
            file.data_directory(index)
                .is_some_and(|d| d.virtual_address.get(LE) != 0 && d.size.get(LE) != 0)
        };

        let imports = match file.import_table()? {
            Some(table) => parse_imports(&table, opt.size_of_image())?,
            None => Vec::new(),
        };
        let delay_imports = parse_delay_imports(&file, opt.size_of_image())?;
        let exports = parse_exports(&file)?;
        let tls = parse_tls(&file, data, opt.image_base())?;
        let codeview = file.pdb_info()?.map(|cv| CodeViewInfo {
            pdb_path: String::from_utf8_lossy(cv.path()).into_owned(),
            guid: cv.guid(),
            age: cv.age(),
        });

        Ok(ImageInfo {
            machine,
            characteristics: fh.characteristics.get(LE).0,
            timestamp: fh.time_date_stamp.get(LE),
            subsystem: opt.subsystem().0,
            dll_characteristics: opt.dll_characteristics().0,
            image_base: opt.image_base(),
            size_of_image: opt.size_of_image(),
            entry_rva: opt.address_of_entry_point(),
            stack_reserve: opt.size_of_stack_reserve(),
            stack_commit: opt.size_of_stack_commit(),
            sections,
            imports,
            delay_imports,
            exports,
            tls,
            has_relocations: dir_present(dir::BASERELOC)
                && !has_flag(
                    fh.characteristics.get(LE).0,
                    layout::file_flags::RELOCS_STRIPPED,
                ),
            has_exception_table: dir_present(dir::EXCEPTION),
            has_load_config: dir_present(dir::LOAD_CONFIG),
            codeview,
        })
    }

    pub fn is_dll(&self) -> bool {
        has_flag(self.characteristics, layout::file_flags::DLL)
    }

    /// Maps an RVA to an offset in the file, if it is backed by file data.
    pub fn rva_to_file_offset(&self, rva: u32) -> Option<u32> {
        self.sections.iter().find_map(|s| {
            let delta = rva.checked_sub(s.rva)?;
            // Raw data may be padded past the virtual size; that padding is
            // not part of the section in memory.
            let backed = match s.virtual_size {
                0 => s.file_size,
                vs => vs.min(s.file_size),
            };
            // Header values are untrusted: an offset near 4 GiB overflows.
            (delta < backed).then(|| s.file_offset.checked_add(delta))?
        })
    }

    pub fn import_count(&self) -> usize {
        self.imports.iter().map(|m| m.entries.len()).sum()
    }

    pub fn subsystem_name(&self) -> &'static str {
        use layout::subsystem::*;
        match self.subsystem {
            WINDOWS_GUI => "windows-gui",
            WINDOWS_CUI => "windows-cui",
            XBOX => "xbox",
            XBOX_CODE_CATALOG => "xbox-code-catalog",
            _ => "other",
        }
    }
}

fn has_flag(value: u16, flag: u16) -> bool {
    value & flag != 0
}

fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn convert_import(import: Import<'_>) -> ImportSymbol {
    match import {
        Import::Ordinal(o) => ImportSymbol::Ordinal(o),
        Import::Name(hint, name) => ImportSymbol::Name {
            hint,
            name: utf8(name),
        },
    }
}

fn parse_imports(
    table: &ImportTable<'_>,
    size_of_image: u32,
) -> Result<Vec<ImportModule>, PeError> {
    let mut modules = Vec::new();
    let mut descriptors = table.descriptors()?;
    while let Some(desc) = descriptors.next()? {
        let iat_rva = desc.first_thunk.get(LE);
        // Prefer the unbound name table; fall back to the IAT for old linkers.
        let int_rva = match desc.original_first_thunk.get(LE) {
            0 => iat_rva,
            rva => rva,
        };
        modules.push(ImportModule {
            dll: utf8(table.name(desc.name.get(LE))?),
            entries: entries(table.thunks(int_rva)?, iat_rva, size_of_image, |t| {
                table.import::<ImageNtHeaders64>(t)
            })?,
        });
    }
    Ok(modules)
}

fn parse_delay_imports(
    file: &PeFile64<'_>,
    size_of_image: u32,
) -> Result<Vec<ImportModule>, PeError> {
    let Some(table) = file.delay_load_import_table()? else {
        return Ok(Vec::new());
    };
    let mut modules = Vec::new();
    let mut descriptors = table.descriptors()?;
    while let Some(desc) = descriptors.next()? {
        modules.push(ImportModule {
            dll: utf8(table.name(desc.dll_name_rva.get(LE))?),
            entries: entries(
                table.thunks(desc.import_name_table_rva.get(LE))?,
                desc.import_address_table_rva.get(LE),
                size_of_image,
                |t| table.import::<ImageNtHeaders64>(t),
            )?,
        });
    }
    Ok(modules)
}

/// Pairs each name-table entry with its IAT slot. The IAT RVA is not checked
/// by `object`, so every slot is checked to lie inside the image here.
fn entries<'data>(
    mut thunks: ImportThunkList<'data>,
    iat_rva: u32,
    size_of_image: u32,
    import: impl Fn(pe::ImageThunkData64) -> object::read::Result<Import<'data>>,
) -> Result<Vec<ImportEntry>, PeError> {
    let mut entries = Vec::new();
    while let Some(thunk) = thunks.next::<ImageNtHeaders64>()? {
        let iat_slot_rva = u32::try_from(entries.len() * 8)
            .ok()
            .and_then(|offset| iat_rva.checked_add(offset))
            .filter(|&rva| rva.checked_add(8).is_some_and(|end| end <= size_of_image))
            .ok_or_else(|| {
                PeError::Malformed(format!("IAT at {iat_rva:#x} runs outside the image"))
            })?;
        entries.push(ImportEntry {
            symbol: convert_import(import(thunk)?),
            iat_slot_rva,
        });
    }
    Ok(entries)
}

fn parse_exports(file: &PeFile64<'_>) -> Result<Vec<ExportInfo>, PeError> {
    let Some(table) = file.export_table()? else {
        return Ok(Vec::new());
    };
    Ok(table
        .exports()?
        .into_iter()
        // An address of 0 marks an unused slot in the address table (a gap
        // in the ordinals), not an export at the image base.
        .filter(|e| !matches!(e.target, ExportTarget::Address(0)))
        .map(|e| {
            let (rva, forward) = match e.target {
                ExportTarget::Address(rva) => (Some(rva), None),
                ExportTarget::ForwardByName(d, n) => {
                    (None, Some(format!("{}.{}", utf8(d), utf8(n))))
                }
                ExportTarget::ForwardByOrdinal(d, o) => {
                    (None, Some(format!("{}.#{}", utf8(d), o.0)))
                }
            };
            ExportInfo {
                name: e.name.map(utf8),
                ordinal: e.ordinal.0,
                rva,
                forward,
            }
        })
        .collect())
}

fn parse_tls(
    file: &PeFile64<'_>,
    data: &[u8],
    image_base: u64,
) -> Result<Option<TlsInfo>, PeError> {
    let Some(dd) = file.data_directory(pe::IMAGE_DIRECTORY_ENTRY_TLS) else {
        return Ok(None);
    };
    let directory_rva = dd.virtual_address.get(LE);
    if directory_rva == 0 {
        return Ok(None);
    }
    let sections = file.section_table();
    let tls = sections
        .pe_data_at(data, directory_rva)
        .ok_or_else(|| PeError::Malformed("TLS directory outside of sections".into()))?;
    let callbacks_va = layout::read_u64(tls, layout::TLS64_ADDRESS_OF_CALLBACKS)
        .ok_or_else(|| PeError::Malformed("truncated TLS directory".into()))?;

    let mut callback_rvas = Vec::new();
    if callbacks_va != 0 {
        let array_rva = va_to_rva(callbacks_va, image_base)?;
        let (backed, virtual_len) = section_virtual_tail(&sections, data, array_rva)?;
        callback_rvas = tls_callbacks(backed, virtual_len, image_base)?;
    }
    Ok(Some(TlsInfo {
        directory_rva,
        callbacks_va,
        callback_rvas,
    }))
}

/// Returns `(backed, virtual_len)` from `rva` to the end of its section's
/// virtual range; bytes in `backed.len()..virtual_len` are zero-filled.
fn section_virtual_tail<'a>(
    sections: &object::read::pe::SectionTable<'_>,
    data: &'a [u8],
    rva: u32,
) -> Result<(&'a [u8], usize), PeError> {
    let section = sections
        .iter()
        .find(|s| {
            let virtual_size = match s.virtual_size.get(LE) {
                0 => s.size_of_raw_data.get(LE),
                vs => vs,
            };
            rva.checked_sub(s.virtual_address.get(LE))
                .is_some_and(|offset| offset < virtual_size)
        })
        .ok_or_else(|| PeError::Malformed("TLS callback array outside of sections".into()))?;

    let offset = rva - section.virtual_address.get(LE);
    let raw_size = section.size_of_raw_data.get(LE);
    let virtual_size = match section.virtual_size.get(LE) {
        0 => raw_size,
        vs => vs,
    };
    let virtual_len = (virtual_size - offset) as usize;
    let backed_total = virtual_size.min(raw_size);
    let backed = if offset < backed_total {
        let file_start = section
            .pointer_to_raw_data
            .get(LE)
            .checked_add(offset)
            .ok_or_else(|| PeError::Malformed("TLS callback array offset overflows".into()))?
            as usize;
        let backed_len = (backed_total - offset) as usize;
        let file_end = file_start
            .checked_add(backed_len)
            .ok_or_else(|| PeError::Malformed("TLS callback array offset overflows".into()))?;
        data.get(file_start..file_end)
            .ok_or_else(|| PeError::Malformed("TLS callback array truncated in file".into()))?
    } else {
        &[]
    };
    Ok((backed, virtual_len))
}

/// The RVAs of a TLS callback array (`backed` is the file-backed prefix and
/// `virtual_len` runs from its start to the end of its section, with zero
/// bytes past `backed.len()`): the callbacks up to the zero that ends it.
/// An array without that zero, or longer than [`MAX_TLS_CALLBACKS`], is
/// malformed: the Windows loader would read on past it.
fn tls_callbacks(backed: &[u8], virtual_len: usize, image_base: u64) -> Result<Vec<u32>, PeError> {
    let mut rvas = Vec::new();
    let slots = virtual_len / 8;
    for i in 0..slots.min(MAX_TLS_CALLBACKS + 1) {
        let mut slot = [0u8; 8];
        let at = i * 8;
        if let Some(rest) = backed.get(at..) {
            let take = rest.len().min(8);
            slot[..take].copy_from_slice(&rest[..take]);
        }
        let va = u64::from_le_bytes(slot);
        if va == 0 {
            return Ok(rvas);
        }
        if rvas.len() == MAX_TLS_CALLBACKS {
            break;
        }
        rvas.push(va_to_rva(va, image_base)?);
    }
    Err(PeError::Malformed(format!(
        "TLS callback array has no terminating zero within {MAX_TLS_CALLBACKS} entries or its section"
    )))
}

fn va_to_rva(va: u64, image_base: u64) -> Result<u32, PeError> {
    va.checked_sub(image_base)
        .and_then(|rva| u32::try_from(rva).ok())
        .ok_or_else(|| PeError::Malformed(format!("VA 0x{va:x} is outside the image")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_4000_0000;

    fn array(vas: &[u64]) -> Vec<u8> {
        vas.iter().flat_map(|va| va.to_le_bytes()).collect()
    }

    #[test]
    fn tls_callbacks_end_at_their_zero() {
        let bytes = array(&[BASE + 0x1000, BASE + 0x2000, 0, BASE + 0x3000]);
        let rvas = tls_callbacks(&bytes, bytes.len(), BASE).unwrap();
        assert_eq!(rvas, [0x1000, 0x2000]);
        let zero = array(&[0]);
        assert!(tls_callbacks(&zero, zero.len(), BASE).unwrap().is_empty());
        // Null terminator straddling file-backed bytes and zero-filled tail.
        let mut straddle = array(&[BASE + 0x1000]);
        straddle.extend_from_slice(&[0u8; 4]);
        assert_eq!(tls_callbacks(&straddle, 16, BASE).unwrap(), [0x1000]);
    }

    #[test]
    fn tls_callbacks_without_their_zero_are_malformed() {
        // The section ends before the zero: no partial list.
        let two = array(&[BASE + 0x1000, BASE + 0x2000]);
        assert!(matches!(tls_callbacks(&two, two.len(), BASE), Err(PeError::Malformed(_))));
        assert!(matches!(tls_callbacks(&[], 0, BASE), Err(PeError::Malformed(_))));
        // More callbacks than the cap, then the zero: not cut short.
        let mut long = vec![BASE + 0x1000; MAX_TLS_CALLBACKS + 1];
        long.push(0);
        let long_bytes = array(&long);
        assert!(matches!(tls_callbacks(&long_bytes, long_bytes.len(), BASE), Err(PeError::Malformed(_))));
        // Exactly the cap, then the zero: fine.
        let mut full = vec![BASE + 0x1000; MAX_TLS_CALLBACKS];
        full.push(0);
        let full_bytes = array(&full);
        assert_eq!(tls_callbacks(&full_bytes, full_bytes.len(), BASE).unwrap().len(), MAX_TLS_CALLBACKS);
    }

    /// Builds a minimal PE32+ image with one `.data` section at RVA `0x1000`
    /// containing an `IMAGE_TLS_DIRECTORY64` at `+0x00` and `raw_tail` right
    /// after it, with `virtual_size` possibly larger than `SizeOfRawData`.
    fn minimal_pe_with_tls(callbacks_rva: u32, raw_tail: &[u8], virtual_size: u32) -> Vec<u8> {
        let mut pe = vec![0u8; 0x200 + 40 + raw_tail.len()];
        // DOS header
        pe[0..2].copy_from_slice(b"MZ");
        pe[layout::DOS_E_LFANEW..layout::DOS_E_LFANEW + 4].copy_from_slice(&0x40u32.to_le_bytes());
        // PE signature
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        // IMAGE_FILE_HEADER at 0x44 (20 bytes)
        pe[0x44..0x46].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        pe[0x46..0x48].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
        pe[0x54..0x56].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader
        pe[0x56..0x58].copy_from_slice(&0x0022u16.to_le_bytes()); // Characteristics
        // IMAGE_OPTIONAL_HEADER64 at 0x58 (240 bytes)
        let opt = 0x58;
        pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        pe[opt + 24..opt + 32].copy_from_slice(&BASE.to_le_bytes()); // ImageBase
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlignment
        pe[opt + 56..opt + 60].copy_from_slice(&0x3000u32.to_le_bytes()); // SizeOfImage
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfHeaders
        pe[opt + layout::OPT_NUMBER_OF_RVA_AND_SIZES..opt + layout::OPT_NUMBER_OF_RVA_AND_SIZES + 4]
            .copy_from_slice(&16u32.to_le_bytes());
        let tls_dd = opt + layout::OPT_DATA_DIRECTORY + pe::IMAGE_DIRECTORY_ENTRY_TLS * layout::DATA_DIRECTORY_SIZE;
        pe[tls_dd..tls_dd + 4].copy_from_slice(&0x1000u32.to_le_bytes()); // TLS RVA
        pe[tls_dd + 4..tls_dd + 8].copy_from_slice(&40u32.to_le_bytes()); // TLS size
        // IMAGE_SECTION_HEADER at 0x148 (40 bytes)
        let sec = opt + 240;
        pe[sec..sec + 5].copy_from_slice(b".data");
        pe[sec + 8..sec + 12].copy_from_slice(&virtual_size.to_le_bytes()); // VirtualSize
        pe[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        let raw_size = (40 + raw_tail.len()) as u32;
        pe[sec + 16..sec + 20].copy_from_slice(&raw_size.to_le_bytes()); // SizeOfRawData
        pe[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
        pe[sec + 36..sec + 40].copy_from_slice(&0xC000_0040u32.to_le_bytes()); // Characteristics
        // Section data at 0x200: IMAGE_TLS_DIRECTORY64 (40 bytes) + raw_tail
        let callbacks_va = BASE + u64::from(callbacks_rva);
        pe[0x200 + layout::TLS64_ADDRESS_OF_CALLBACKS..0x200 + layout::TLS64_ADDRESS_OF_CALLBACKS + 8]
            .copy_from_slice(&callbacks_va.to_le_bytes());
        pe[0x200 + 40..].copy_from_slice(raw_tail);
        pe
    }

    #[test]
    fn tls_callbacks_null_terminator_in_zero_filled_tail() {
        let callbacks = array(&[BASE + 0x1000, BASE + 0x2000]);
        // Raw data ends right after the two callbacks (40 + 16 = 56 bytes),
        // while VirtualSize extends 8 bytes further for the zero terminator.
        let pe = minimal_pe_with_tls(0x1028, &callbacks, 64);
        let info = ImageInfo::parse(&pe).unwrap();
        assert_eq!(info.tls.unwrap().callback_rvas, [0x1000, 0x2000]);

        // Only 4 zero bytes in the virtual tail is not a full 8-byte null terminator.
        let pe_short = minimal_pe_with_tls(0x1028, &callbacks, 60);
        assert!(matches!(ImageInfo::parse(&pe_short), Err(PeError::Malformed(_))));

        // No virtual tail and no null terminator in raw data: malformed.
        let pe_none = minimal_pe_with_tls(0x1028, &callbacks, 56);
        assert!(matches!(ImageInfo::parse(&pe_none), Err(PeError::Malformed(_))));

        // Callback array starting inside the zero-filled tail: empty callback list.
        let pe_zero_only = minimal_pe_with_tls(0x1038, &callbacks, 64);
        let info = ImageInfo::parse(&pe_zero_only).unwrap();
        assert!(info.tls.unwrap().callback_rvas.is_empty());
    }
}
