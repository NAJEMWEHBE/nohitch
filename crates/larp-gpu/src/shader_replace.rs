//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `LARP_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout), `..\shader-replace` and
//! `..\..\shader-replace` from it (the build tree: the executable is
//! `<target>\<profile>\larp.exe` or `<target>\<triple>\<profile>\larp.exe`,
//! and the build compiles the replacements into `<target>\shader-replace`,
//! `CARGO_TARGET_DIR` when set, [`candidate_folders`]).
//!
//! A replacement whose source has NVIDIA's view heap slots written in (the
//! build notes them in `<hash>.<stage>.slots`) is refused on a host whose
//! view heap is laid out otherwise ([`check_heap_slot_compatibility`]).
//! `larp run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock, RwLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use larp_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use larp_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Its `.slots` file: the host's view heap slots its source has
    /// written in, one number a line ([`detect_hardcoded_nv_slots`]); it
    /// runs only where the host's view heap keeps them
    /// ([`check_heap_slot_compatibility`]). None: no such file.
    slots_note: Option<String>,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
}

struct Loaded {
    files: HashMap<(String, &'static str), File>,
    stamp: [u8; 32],
    interfaces: HashSet<String>,
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<Loaded, String>> = OnceLock::new();

static ZERO_STAMP: [u8; 32] = [0u8; 32];

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: LazyLock<RwLock<HashSet<String>>> = LazyLock::new(|| RwLock::new(HashSet::new()));

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    files()?.get(&(hash.to_owned(), stage))
}

/// Reads the folder, once. Called at the start of `larp run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            folder().and_then(|dir| read(&dir)).map(|files| {
                let stamp = compute_stamp(&files);
                let interfaces = interface_hashes_from(&files);
                Loaded { files, stamp, interfaces }
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// The usable files, read by [`open`] at the start (or `None` if `open` has
/// not been called, e.g. in unit tests).
fn files() -> Option<&'static HashMap<(String, &'static str), File>> {
    FOLDER.get().and_then(|f| f.as_ref().ok()).map(|l| &l.files)
}

/// BLAKE3 digest of all loaded shader replacement hashes, `.dxil` bytes,
/// `.views`, `.slots`, and `.interface` files (or zero hash when no
/// replacements are loaded).
#[allow(dead_code)]
pub(crate) fn stamp() -> &'static [u8; 32] {
    FOLDER
        .get()
        .and_then(|f| f.as_ref().ok())
        .map(|loaded| &loaded.stamp)
        .unwrap_or(&ZERO_STAMP)
}

/// Whether program `hash` has a loaded `.interface` replacement file.
pub fn has_interface(hash: &str) -> bool {
    FOLDER
        .get()
        .and_then(|f| f.as_ref().ok())
        .is_some_and(|loaded| loaded.interfaces.contains(hash))
}

fn compute_stamp(files: &HashMap<(String, &'static str), File>) -> [u8; 32] {
    if files.is_empty() {
        return [0u8; 32];
    }
    let mut entries: Vec<(&(String, &'static str), &File)> = files.iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut h = blake3::Hasher::new();
    h.update(&(entries.len() as u64).to_le_bytes());
    for ((hash, stage), file) in entries {
        h.update(&(hash.len() as u64).to_le_bytes());
        h.update(hash.as_bytes());
        h.update(&(stage.len() as u64).to_le_bytes());
        h.update(stage.as_bytes());
        h.update(&(file.bytes.len() as u64).to_le_bytes());
        h.update(&file.bytes);
        h.update(&(file.views.len() as u64).to_le_bytes());
        for v in &file.views {
            h.update(&[v.k, v.slot, u8::from(v.positions)]);
            h.update(&v.dword.to_le_bytes());
        }
        h.update(&[u8::from(file.heap)]);
        match &file.slots_note {
            None => {
                h.update(&[0]);
            }
            Some(note) => {
                h.update(&[1]);
                h.update(&(note.len() as u64).to_le_bytes());
                h.update(note.as_bytes());
            }
        }
        match &file.interface {
            None => {
                h.update(&[0]);
            }
            Some(iface) => {
                h.update(&[1]);
                match iface.group_base {
                    None => {
                        h.update(&[0]);
                    }
                    Some(gb) => {
                        h.update(&[1]);
                        h.update(&gb.to_le_bytes());
                    }
                }
                h.update(&[u8::from(iface.strides)]);
                h.update(&(iface.samplers.len() as u64).to_le_bytes());
                for &(words, compare) in &iface.samplers {
                    for w in words {
                        h.update(&w.to_le_bytes());
                    }
                    h.update(&[u8::from(compare)]);
                }
            }
        }
    }
    *h.finalize().as_bytes()
}

fn interface_hashes_from(files: &HashMap<(String, &'static str), File>) -> HashSet<String> {
    files
        .iter()
        .filter(|(_, f)| f.interface.is_some())
        .map(|((hash, _), _)| hash.clone())
        .collect()
}

/// The replacements' folder: `LARP_SHADER_REPLACE` when set, else the
/// first that exists of [`candidate_folders`].
fn folder() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("LARP_SHADER_REPLACE") {
        return Ok(PathBuf::from(dir));
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let looked = candidate_folders(exe.parent().unwrap_or(Path::new(".")));
    looked.iter().find(|d| d.is_dir()).cloned().ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
        format!(
            "no replacement shaders: none of these folders exists: {} (LARP_SHADER_REPLACE=<folder> names another)",
            looked.join(", ")
        )
    })
}

/// Where the replacements may be beside the executable in `at`, in order:
/// `<at>\shader-replace` (a distribution's layout); `<at>\..\shader-replace`
/// (a build tree without a target triple, `<target>\<profile>\larp.exe`,
/// which is also where the build writes them under a `CARGO_TARGET_DIR`);
/// `<at>\..\..\shader-replace` (a build tree with one,
/// `<target>\<triple>\<profile>\larp.exe`).
fn candidate_folders(at: &Path) -> Vec<PathBuf> {
    let up = at.parent();
    [Some(at), up, up.and_then(Path::parent)].into_iter().flatten().map(|d| d.join("shader-replace")).collect()
}

fn read(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    let (slot_notes, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "slots"));
    for path in paths {
        match load(&path) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    // `<hash>.<stage>.slots`: the build found the host's view heap slots in
    // the replacement's source ([`detect_hardcoded_nv_slots`]), and names
    // them. One that cannot be read is taken as naming a slot no layout
    // keeps: the replacement is refused at its first use.
    for path in slot_notes {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if let Some((hash, stage, _)) = key(name, ".slots")
            && let Some(file) = files.get_mut(&(hash, stage))
        {
            file.slots_note = Some(std::fs::read_to_string(&path).unwrap_or_else(|e| format!("unreadable: {e}")));
        }
    }
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        refused,
        "shader replacements: folder read"
    );
    Ok(files)
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = larp_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        slots_note: None,
        interface: None,
    };
    Ok(((hash, stage), file))
}

/// The slot of the heap's own view and the null slot that ends the host's
/// slots (`crate::descriptor::layout`), the same on every host: NVIDIA's
/// heap of 1,000,000 views and the 2^21 of AMD and Intel keep the host's
/// slots in one window, `[606_783, 1_000_000)`. The replacements' sources
/// have them, and the title's null slot before the window, written in
/// through `nohitch_slots.hlsli` (`NOHITCH_HEAP_VIEW_SLOT`,
/// `NOHITCH_NULL_SLOT`, `NOHITCH_TITLE_NULL_SLOT`), which `apps/larp/build.rs`
/// writes from the same numbers. (The names are kept from when only
/// NVIDIA's heap was laid out so.)
pub const NV_HEAP_VIEW_SLOT: u32 = crate::descriptor::layout::HEAP_VIEW_SLOT;
pub const NV_NULL_SLOT: u32 = crate::descriptor::layout::NULL_SLOT;

/// The names `nohitch_slots.hlsli` gives the slots a replacement may have
/// written in, with their numbers.
pub const SLOT_NAMES: [(&str, u32); 3] = [
    ("NOHITCH_HEAP_VIEW_SLOT", crate::descriptor::layout::HEAP_VIEW_SLOT),
    ("NOHITCH_NULL_SLOT", crate::descriptor::layout::NULL_SLOT),
    ("NOHITCH_TITLE_NULL_SLOT", crate::descriptor::layout::TITLE_NULL_SLOT),
];

/// Whether HLSL source, or a replacement's `.slots` file (the numbers the
/// build found in its source, `apps/larp/build.rs`), has the host's view
/// heap slots written in ([`SLOT_NAMES`]): as whole numbers (`606783`,
/// `606783u`, `999999U`; not as part of a longer number) or by their names
/// in `nohitch_slots.hlsli`.
pub fn detect_hardcoded_nv_slots(hlsl_or_meta: &str) -> bool {
    let bytes = hlsl_or_meta.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let whole = |text: &str, suffix_ok: bool| {
        hlsl_or_meta.match_indices(text).any(|(at, _)| {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(at + text.len()).copied();
            !before.is_some_and(word) && !after.is_some_and(|b| !(suffix_ok && (b == b'u' || b == b'U')) && word(b))
        })
    };
    SLOT_NAMES.iter().any(|&(name, slot)| whole(&slot.to_string(), true) || whole(name, false))
}

/// Whether a replacement's `.slots` note (its slots written in, one number
/// a line) names only slots that heap `layout` keeps where the
/// replacement has them: the heap view, the null slots. A note with any
/// other number (a replacement made for another layout) is refused with
/// why: run, it would read a live title view.
pub fn check_slots_note(note: &str, layout: &crate::descriptor::layout::HeapLayout) -> Result<(), String> {
    let kept = [layout.heap_view_slot(), layout.null_slot(), layout.title_null()];
    for line in note.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let slot: u32 = line.parse().map_err(|_| format!("its .slots note has {line:?}, not a view heap slot"))?;
        if !kept.contains(&slot) {
            return Err(format!(
                "it has view heap slot {slot} written in, which this host's view heap (heap view {}, null slots {} \
                 and {}) does not keep for it: run there it would read a live title view",
                kept[0], kept[1], kept[2]
            ));
        }
    }
    Ok(())
}

/// Whether a replacement may run on this host: one with the host's view
/// heap slots written in (its `.slots` note, `slots_note`) only where the
/// view heap (its null slot `view_heap_limit`,
/// `larp_shader::emit::view_heap_limit`; 0: no heap probed, as offline,
/// taken as NVIDIA's 1,000,000) is laid out by
/// [`crate::descriptor::layout::HeapLayout`] and keeps every slot the note
/// names ([`check_slots_note`]): NVIDIA's heap and AMD's and Intel's
/// larger ones alike. Else the error says why, and the replacement is
/// refused loudly rather than read live title views.
pub fn check_heap_slot_compatibility(view_heap_limit: u32, slots_note: Option<&str>) -> Result<(), String> {
    use crate::descriptor::layout::{HeapLayout, PORTABLE_VIEWS};
    let Some(note) = slots_note else {
        return Ok(());
    };
    let capacity = if view_heap_limit == 0 { PORTABLE_VIEWS } else { view_heap_limit.saturating_add(1) };
    let layout = HeapLayout::for_capacity(capacity).map_err(|e| {
        format!(
            "it has view heap slots written in ({}), and this host's view heap is not laid out with them ({e}): run \
             there it would read live title views",
            note.split_whitespace().collect::<Vec<_>>().join(", ")
        )
    })?;
    check_slots_note(note, &layout)
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

/// Whether `file`'s view heap slots fit this host
/// ([`check_heap_slot_compatibility`]); one that does not is refused,
/// counted, and said as an error.
fn slots_fit(hash: &str, stage: &str, file: &File) -> bool {
    match check_heap_slot_compatibility(larp_shader::emit::view_heap_limit(), file.slots_note.as_deref()) {
        Ok(()) => true,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::error!(
                hash,
                stage,
                file = %file.path.display(),
                null_slot = larp_shader::emit::view_heap_limit(),
                "shader replacement refused: {why}"
            );
            false
        }
    }
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let file = file(hash, stage)?;
    if !slots_fit(hash, stage, file) {
        return None;
    }
    let with = match with_views(host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it
    // (`larp_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, larp_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        record_heap_structure(hash);
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if !slots_fit(hash, stage, file) {
        return None;
    }
    if larp_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        wave64_form: larp_shader::emit::Wave64Form::NotApplicable,
        wave64_rule_fell_through: false,
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let s = StaticSampler::from_words(words);
        let s = if compare { s.with_comparison() } else { s };
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

fn record_heap_structure(hash: &str) {
    if !HEAP.read().unwrap_or_else(|e| e.into_inner()).contains(hash) {
        HEAP.write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(hash.to_owned());
    }
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    HEAP.read().unwrap_or_else(|e| e.into_inner()).contains(hash)
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NVIDIA's capped heap and an uncapped AMD or Intel one, as
    /// `descriptor/host.rs` sets their null slots (`views - 1`).
    const NV_LIMIT: u32 = 1_000_000 - 1;
    const UNCAPPED_LIMIT: u32 = (1 << 21) - 1;

    #[test]
    fn nv_slots_match_the_portable_heap() {
        assert_eq!(NV_NULL_SLOT, NV_LIMIT);
        assert_eq!(NV_HEAP_VIEW_SLOT, 606_783);
    }

    #[test]
    fn hardcoded_nv_slots_are_found_in_hlsl() {
        // As SPIRV-Cross writes them in the replacements' sources.
        assert!(detect_hardcoded_nv_slots("uint _42 = min(idx, 999999u);"));
        assert!(detect_hardcoded_nv_slots("ResourceDescriptorHeap[606783u]"));
        assert!(detect_hardcoded_nv_slots("#define HEAP_VIEW 606783U\n"));
        assert!(detect_hardcoded_nv_slots("x = 999999;"));
        // A `.slots` note: the numbers alone, one a line.
        assert!(detect_hardcoded_nv_slots("606783\n999999\n"));
    }

    #[test]
    fn other_numbers_are_not_nv_slots() {
        assert!(!detect_hardcoded_nv_slots(""));
        assert!(!detect_hardcoded_nv_slots("ResourceDescriptorHeap[NonUniformResourceIndex(idx)]"));
        // Part of a longer number or name.
        assert!(!detect_hardcoded_nv_slots("x = 1999999u; y = 6067830u;"));
        assert!(!detect_hardcoded_nv_slots("_999999 = 0; slot606783_ok"));
        assert!(!detect_hardcoded_nv_slots("float f = 0.999999;"));
        assert!(!detect_hardcoded_nv_slots("uint big = 2097151u; uint t = 1703935u;"));
    }

    /// The note the build writes for a replacement with the slots written in.
    const NOTE: &str = "606783\n999999\n606782\n";

    #[test]
    fn slot_shaders_run_on_nvidia_and_uncapped_heaps() {
        // Before the unified layout this was refused on AMD's and Intel's
        // heap of 2^21 (its host slots then began at 1,703,935); both now
        // keep the same window, so a shader with them runs on both, and
        // offline (no heap probed).
        assert_eq!(check_heap_slot_compatibility(NV_LIMIT, Some(NOTE)), Ok(()));
        assert_eq!(check_heap_slot_compatibility(UNCAPPED_LIMIT, Some(NOTE)), Ok(()));
        assert_eq!(check_heap_slot_compatibility(0, Some(NOTE)), Ok(()));
        assert_eq!(check_heap_slot_compatibility(UNCAPPED_LIMIT, Some("606783\n999999\n")), Ok(()));
        // Refused, loudly, on a heap too small for the window.
        let small = check_heap_slot_compatibility(NV_LIMIT - 1, Some(NOTE)).unwrap_err();
        assert!(small.contains("606783, 999999, 606782"), "{small}");
        // A shader without them runs anywhere.
        for limit in [0, NV_LIMIT - 1, NV_LIMIT, UNCAPPED_LIMIT] {
            assert_eq!(check_heap_slot_compatibility(limit, None), Ok(()));
        }
    }

    #[test]
    fn rogue_slot_notes_are_refused_on_every_heap() {
        // A replacement made for the old uncapped layout (heap view 1,703,935,
        // null 2,097,151), or with anything but slot numbers in its note.
        for note in ["1703935\n2097151\n", "606783\n2097151\n", "606784\n", "heap\n", "unreadable: denied"] {
            for limit in [0, NV_LIMIT, UNCAPPED_LIMIT] {
                assert!(check_heap_slot_compatibility(limit, Some(note)).is_err(), "{note:?} on {limit}");
            }
        }
        let why = check_heap_slot_compatibility(UNCAPPED_LIMIT, Some("1703935\n")).unwrap_err();
        assert!(why.contains("1703935") && why.contains("live title view"), "{why}");
        // An empty note names nothing.
        assert_eq!(check_heap_slot_compatibility(UNCAPPED_LIMIT, Some("\n")), Ok(()));
    }

    #[test]
    fn slot_names_are_found_in_hlsl() {
        assert!(detect_hardcoded_nv_slots("ByteAddressBuffer b = ResourceDescriptorHeap[NOHITCH_HEAP_VIEW_SLOT];"));
        assert!(detect_hardcoded_nv_slots("min(i, NOHITCH_NULL_SLOT)"));
        assert!(detect_hardcoded_nv_slots("min(i, NOHITCH_TITLE_NULL_SLOT)"));
        assert!(detect_hardcoded_nv_slots("min(i, 606782u)"));
        assert!(!detect_hardcoded_nv_slots("#define NOHITCH_NULL_SLOT_X 1"));
        assert!(!detect_hardcoded_nv_slots("MY_NOHITCH_NULL_SLOT"));
    }

    #[test]
    fn slots_notes_are_named_as_their_shaders() {
        assert_eq!(
            key("0123456789abcdef.compute.slots", ".slots").map(|(h, s, _)| (h, s)),
            Some(("0123456789abcdef".to_owned(), "compute"))
        );
        assert_eq!(key("0123456789abcdef.compute.dxil", ".slots"), None);
    }

    #[test]
    fn replacements_are_looked_for_beside_and_above_the_executable() {
        let at = Path::new(r"C:\t\debug");
        assert_eq!(
            candidate_folders(at),
            [
                PathBuf::from(r"C:\t\debug\shader-replace"),
                PathBuf::from(r"C:\t\shader-replace"),
                PathBuf::from(r"C:\shader-replace"),
            ]
        );
    }

    #[test]
    fn the_repos_replacements_have_the_nv_slots() {
        // Every replacement in the repository names the heap's slots: the detector must
        // see them in each. None ships today (the folder keeps its README for future
        // hand-written ones), so the loop may see none.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        assert!(dir.join("README.md").is_file(), "{} keeps its README", dir.display());
        for entry in std::fs::read_dir(&dir).expect("the repository's replacement folder") {
            let path = entry.expect("a replacement").path();
            if path.extension().is_some_and(|e| e == "hlsl") {
                let text = std::fs::read_to_string(&path).expect("a replacement's text");
                assert!(detect_hardcoded_nv_slots(&text), "{}", path.display());
            }
        }
    }

    #[test]
    fn an_empty_folder_is_read_as_no_replacements() {
        // The state NoHitch ships in: `larp run` and `translate` open the folder, find no
        // replacement and go on with every program as translated.
        let dir = std::env::temp_dir().join(format!("nohitch-replace-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        let read = read(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        let files = read.expect("an empty folder reads");
        assert!(files.is_empty());
    }

    #[test]
    fn a_missing_folder_is_still_refused() {
        let dir = std::env::temp_dir().join(format!("nohitch-replace-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let Err(why) = read(&dir) else { panic!("a folder that is not there was read") };
        assert!(why.contains("cannot be read"), "{why}");
    }

    fn dummy_file(bytes: &[u8]) -> File {
        File {
            path: PathBuf::from("dummy.dxil"),
            bytes: bytes.to_vec(),
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            slots_note: None,
            interface: None,
        }
    }

    #[test]
    fn stamp_is_zero_when_empty_and_sensitive_to_every_replacement_input() {
        assert_eq!(compute_stamp(&HashMap::new()), [0u8; 32]);
        if FOLDER.get().is_none() {
            assert_eq!(stamp(), &[0u8; 32]);
        }

        let mut map_a = HashMap::new();
        map_a.insert(("0000000000000001".to_owned(), "compute"), dummy_file(b"dxil-1"));
        map_a.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));

        let mut map_b = HashMap::new();
        map_b.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        map_b.insert(("0000000000000001".to_owned(), "compute"), dummy_file(b"dxil-1"));

        let base = compute_stamp(&map_a);
        assert_ne!(base, [0u8; 32]);
        assert_eq!(base, compute_stamp(&map_b), "stamp must be insertion-order independent");

        // Mutating hash changes stamp.
        let mut diff_hash = HashMap::new();
        diff_hash.insert(("0000000000000003".to_owned(), "compute"), dummy_file(b"dxil-1"));
        diff_hash.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        assert_ne!(base, compute_stamp(&diff_hash), "hash change");

        // Mutating stage changes stamp.
        let mut diff_stage = HashMap::new();
        diff_stage.insert(("0000000000000001".to_owned(), "vertex"), dummy_file(b"dxil-1"));
        diff_stage.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        assert_ne!(base, compute_stamp(&diff_stage), "stage change");

        // Mutating .dxil bytes changes stamp.
        let mut diff_dxil = HashMap::new();
        diff_dxil.insert(("0000000000000001".to_owned(), "compute"), dummy_file(b"dxil-1-modified"));
        diff_dxil.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        assert_ne!(base, compute_stamp(&diff_dxil), "dxil bytes change");

        // Adding .views entry changes stamp.
        let mut with_views = HashMap::new();
        let mut f = dummy_file(b"dxil-1");
        f.views.push(View { k: 0, slot: 2, dword: 16, positions: false });
        with_views.insert(("0000000000000001".to_owned(), "compute"), f);
        with_views.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        let views_stamp = compute_stamp(&with_views);
        assert_ne!(base, views_stamp, "views added");

        // Flipping positions/heap changes stamp.
        with_views.get_mut(&("0000000000000001".to_owned(), "compute")).unwrap().views[0].positions = true;
        let pos_stamp = compute_stamp(&with_views);
        assert_ne!(views_stamp, pos_stamp, "views positions change");

        with_views.get_mut(&("0000000000000001".to_owned(), "compute")).unwrap().heap = true;
        assert_ne!(pos_stamp, compute_stamp(&with_views), "heap flag change");

        // Adding .interface changes stamp, and mutating interface fields changes stamp.
        let mut with_iface = HashMap::new();
        let mut f = dummy_file(b"dxil-1");
        f.interface = Some(Interface {
            group_base: Some(4),
            strides: true,
            samplers: vec![([1, 2, 3, 4], false)],
        });
        with_iface.insert(("0000000000000001".to_owned(), "compute"), f);
        with_iface.insert(("0000000000000002".to_owned(), "pixel"), dummy_file(b"dxil-2"));
        let iface_stamp = compute_stamp(&with_iface);
        assert_ne!(base, iface_stamp, "interface added");

        with_iface
            .get_mut(&("0000000000000001".to_owned(), "compute"))
            .unwrap()
            .interface
            .as_mut()
            .unwrap()
            .samplers[0]
            .1 = true;
        assert_ne!(iface_stamp, compute_stamp(&with_iface), "interface sampler compare change");
    }

    #[test]
    fn interface_hashes_extracts_only_entries_with_interface_files() {
        let mut files = HashMap::new();
        let mut with_iface = dummy_file(b"a");
        with_iface.interface = Some(Interface::default());
        files.insert(("002e93a6cc2aa355".to_owned(), "compute"), with_iface);
        files.insert(("1111111111111111".to_owned(), "pixel"), dummy_file(b"b"));

        let set = interface_hashes_from(&files);
        assert!(set.contains("002e93a6cc2aa355"));
        assert!(!set.contains("1111111111111111"));
        assert!(!has_interface("ffffffffffffffff"));
    }

    #[test]
    fn heap_structures_uses_concurrent_hash_set() {
        let h = "fedcba9876543210";
        assert!(!heap_structures(h));
        record_heap_structure(h);
        record_heap_structure(h);
        assert!(heap_structures(h));
    }
}
