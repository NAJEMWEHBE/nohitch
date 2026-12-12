//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Four files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`INDEX_FILE`]: where each of them lies in that file (`ShaderStore`: a
//! start reads only this small index, and a container only when a pipeline
//! needs compiling; the file of containers, hundreds of MB, is not read
//! whole). [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the pipelines' metadata flusher, `larp-pipeline-meta`, and the
//! end). A run's first save reads the files whole and works out every
//! record's key, on the saving thread: never the blobs' writer, so a save
//! (its reads, its `sync_data`) holds up no blob. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::PCSTR;

use super::Shader;
use super::host::GraphicsState;

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// Where each container of [`SHADERS_FILE`] lies: [`INDEX_TAG`], then one
/// [`INDEX_ENTRY`] of 20 bytes for each container, in the order they were
/// appended: its hash (the first 8 bytes of its BLAKE3, `u64`), the file offset of its
/// bytes (after its 4-byte length, `u64`) and their length (`u32`), all little endian.
const INDEX_FILE: &str = "created-shaders.idx";
const INDEX_TAG: &[u8; 8] = b"VICSIDX1";
const INDEX_ENTRY: usize = 20;
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record { shaders: Vec::new(), count: 0, state: stream.then(Vec::new) }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (STAGES.iter().position(|&n| n == s.stage), u64::from_str_radix(&s.hash, 16))
        else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        let mut data = Vec::new();
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements = std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(at.add(4), size.saturating_sub(4)) });
        }
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&(data.len() as u32).to_le_bytes());
        state.extend_from_slice(&data);
    }

    fn body(&self) -> Vec<u8> {
        let mut body = vec![self.count];
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<(String, Vec<u8>)>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.keys.insert(key.to_owned()) {
        noted.fresh.push((key.to_owned(), record.body()));
        for s in shaders {
            if noted.shaders.insert(s.hash.clone()) {
                noted.fresh_shaders.push((s.hash.clone(), s.container.clone()));
            }
        }
    }
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key.to_owned()) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| !n.fresh.is_empty() || !n.fresh_shaders.is_empty() || !n.fresh_quads.is_empty())
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, and the pipelines with a quad mask variant.
struct Disk {
    keys: HashSet<String>,
    whole: u64,
    shaders: HashSet<String>,
    /// The containers' file and its index, as far as whole.
    shader_files: ShaderFiles,
    quads: HashSet<String>,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

/// The bytes of the file at `path`; none if there is no file there. Any
/// other failure to read it is an error.
fn read_or_empty(path: &Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    }
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append(path: &Path, whole: u64, tag: &[u8; 8], bodies: &[(String, Vec<u8>)]) -> std::io::Result<u64> {
    let mut out = Vec::new();
    if whole == 0 {
        out.extend_from_slice(tag);
    }
    for (_, body) in bodies {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(&out)?;
    file.sync_data()?;
    Ok(whole + out.len() as u64)
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<std::io::Result<(usize, usize)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    let (fresh, fresh_shaders, fresh_quads) = {
        let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let noted = noted.as_mut()?;
        (
            std::mem::take(&mut noted.fresh),
            std::mem::take(&mut noted.fresh_shaders),
            std::mem::take(&mut noted.fresh_quads),
        )
    };
    if fresh.is_empty() && fresh_shaders.is_empty() && fresh_quads.is_empty() {
        return None;
    }
    // The files as they are, read once a run. A file that could not be read
    // (not one that is not there) is not taken as empty: the first append
    // would cut it to nothing. Nothing is consumed then; the next save tries
    // again.
    if disk.is_none() {
        let read = read_or_empty(&dir.join(FILE)).and_then(|list| Ok((list, ShaderStore::try_open_in(dir)?)));
        match read {
            Ok((list, store)) => {
                let (records, whole) = parse(&list);
                *disk = Some(Disk {
                    keys: records.iter().map(Listed::key).collect(),
                    whole,
                    shaders: store.hashes().map(str::to_owned).collect(),
                    shader_files: store.files(),
                    quads: quads(),
                });
            }
            Err(e) => {
                if let Some(noted) = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    noted.fresh_shaders.extend(fresh_shaders);
                    noted.fresh.extend(fresh);
                    noted.fresh_quads.extend(fresh_quads);
                }
                return Some(Err(e));
            }
        }
    }
    let disk = disk.as_mut()?;
    let new_shaders: Vec<_> = fresh_shaders.into_iter().filter(|(hash, _)| !disk.shaders.contains(hash)).collect();
    let new: Vec<_> = fresh.into_iter().filter(|(key, _)| !disk.keys.contains(key)).collect();
    let new_quads: Vec<_> = fresh_quads.into_iter().filter(|key| !disk.quads.contains(key)).collect();
    let put_back = |new_shaders, new, new_quads: Vec<String>| {
        if let Some(noted) = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            noted.fresh_shaders.extend::<Vec<_>>(new_shaders);
            noted.fresh.extend::<Vec<_>>(new);
            noted.fresh_quads.extend(new_quads);
        }
    };
    if !new_shaders.is_empty() {
        match append_shaders(dir, &mut disk.shader_files, &new_shaders) {
            Ok(()) => {
                disk.shaders.extend(new_shaders.into_iter().map(|(hash, _)| hash));
            }
            Err(e) => {
                put_back(new_shaders, new, new_quads);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(&dir.join(FILE), disk.whole, TAG, &new) {
            Ok(whole) => disk.whole = whole,
            Err(e) => {
                put_back(Vec::new(), new, new_quads);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    disk.keys.extend(new.into_iter().map(|(key, _)| key));
    if !new_quads.is_empty() {
        let written = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(QUADS_FILE)).and_then(|mut file| {
            file.write_all(new_quads.iter().map(|key| format!("{key}\n")).collect::<String>().as_bytes())
        });
        match written {
            Ok(()) => disk.quads.extend(new_quads),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), new_quads);
                return Some(Err(e));
            }
        }
    }
    Some(Ok((count, disk.keys.len())))
}

/// How far the containers' file and its index are whole, as a save
/// appends to them: the file's length up to its last whole container, and
/// the index's up to its last whole entry (`None`: the index is not kept
/// up with the file, as one that could not be written; the next start
/// scans the file back into a new one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShaderFiles {
    whole: u64,
    index_len: Option<u64>,
}

impl Default for ShaderFiles {
    fn default() -> Self {
        ShaderFiles { whole: 0, index_len: Some(0) }
    }
}

/// The index's bytes for `bodies` appended to the containers' file at
/// offset `at` (after the tag in a new file), or `None` if a hash does not
/// read.
fn index_entries(mut at: u64, bodies: &[(String, Vec<u8>)]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bodies.len() * INDEX_ENTRY);
    for (hash, body) in bodies {
        out.extend_from_slice(&u64::from_str_radix(hash, 16).ok()?.to_le_bytes());
        out.extend_from_slice(&(at + 4).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        at += 4 + body.len() as u64;
    }
    Some(out)
}

/// Appends `entries` at `whole` of the index at `path` (behind its tag in
/// a new file); the index's length then.
fn append_index(path: &Path, whole: u64, entries: &[u8]) -> std::io::Result<u64> {
    let mut out = Vec::with_capacity(INDEX_TAG.len() + entries.len());
    if whole == 0 {
        out.extend_from_slice(INDEX_TAG);
    }
    out.extend_from_slice(entries);
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(&out)?;
    Ok(whole + out.len() as u64)
}

/// Writes a whole index of `entries` to a temporary name beside `path`
/// and renames it over: a reader never sees half of one.
fn write_index(path: &Path, entries: &[u8]) -> std::io::Result<u64> {
    let tmp = path.with_extension("idx.tmp");
    let written = std::fs::write(&tmp, [INDEX_TAG.as_slice(), entries].concat()).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| (INDEX_TAG.len() + entries.len()) as u64)
}

/// Appends containers to the file and then their entries to the index (the
/// file first and synced: the index is never ahead of it). `files` is
/// updated; a failed index write only stops the index being kept, which the
/// next start scans back.
fn append_shaders(dir: &Path, files: &mut ShaderFiles, bodies: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    // A file started afresh starts its index afresh.
    let index_from = if files.whole == 0 { Some(0) } else { files.index_len };
    let entries = index_entries(if files.whole == 0 { SHADERS_TAG.len() as u64 } else { files.whole }, bodies);
    files.whole = append(&dir.join(SHADERS_FILE), files.whole, SHADERS_TAG, bodies)?;
    files.index_len = match (index_from, entries) {
        (Some(from), Some(entries)) => match append_index(&dir.join(INDEX_FILE), from, &entries) {
            Ok(len) => Some(len),
            Err(e) => {
                tracing::warn!(error = %e, "pipeline creations: the shader index is not written, the next start scans for it");
                None
            }
        },
        _ => None,
    };
    Ok(())
}

/// The containers of the shaders the listed creations name, kept on disk and
/// found by the index: only the index is in memory, a container is read when
/// asked for ([`ShaderStore::read`]). The index is made again from the
/// containers' file, once, when it is not there, does not fit the file
/// (corrupt, or past its end) or is behind it (its entries are then
/// scanned in from where it ends); a torn end of it is cut.
pub(crate) struct ShaderStore {
    dir: Option<PathBuf>,
    /// Hash as logged (16 hex digits) to offset and length of the container.
    index: HashMap<String, (u64, u32)>,
    /// The file and the index as far as whole, for the saves.
    files: ShaderFiles,
    /// The file, opened by the first read.
    file: OnceLock<Option<std::fs::File>>,
    /// Bytes of containers read since open; of the file scanned by open.
    #[cfg_attr(not(test), allow(dead_code))]
    read_bytes: AtomicU64,
    #[cfg_attr(not(test), allow(dead_code))]
    scanned: u64,
}

impl ShaderStore {
    /// The store of the cache folder; empty without one.
    pub(crate) fn open() -> ShaderStore {
        match super::blobs::dir() {
            Some(dir) => ShaderStore::open_in(dir),
            None => ShaderStore::empty(None),
        }
    }

    fn empty(dir: Option<&Path>) -> ShaderStore {
        ShaderStore {
            dir: dir.map(Path::to_owned),
            index: HashMap::new(),
            files: ShaderFiles::default(),
            file: OnceLock::new(),
            read_bytes: AtomicU64::new(0),
            scanned: 0,
        }
    }

    /// The store of the files in `dir`.
    pub(crate) fn open_in(dir: &Path) -> ShaderStore {
        ShaderStore::try_open_in(dir).unwrap_or_else(|_| ShaderStore::empty(Some(dir)))
    }

    /// The store of the files in `dir`, returning an I/O error if `SHADERS_FILE`
    /// exists but cannot be opened or read (so a save will not treat it as empty
    /// and truncate it).
    fn try_open_in(dir: &Path) -> std::io::Result<ShaderStore> {
        let mut file = match std::fs::File::open(dir.join(SHADERS_FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ShaderStore::empty(Some(dir))),
            Err(e) => return Err(e),
        };
        let file_len = file.metadata()?.len();
        ShaderStore::try_open_with_reader(dir, &mut file, file_len)
    }

    fn try_open_with_reader<R: Read + Seek>(dir: &Path, file: &mut R, file_len: u64) -> std::io::Result<ShaderStore> {
        let mut store = ShaderStore::empty(Some(dir));
        let mut tag = [0u8; 8];
        match file.read_exact(&mut tag) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(store),
            Err(e) => return Err(e),
        }
        if &tag != SHADERS_TAG {
            return Ok(store);
        }
        let path = dir.join(INDEX_FILE);
        let kept = match std::fs::read(&path) {
            Ok(bytes) => kept_index(&bytes, file, file_len)?,
            Err(_) => None,
        };
        let (entries, covered, index_whole, rebuild) = match kept {
            Some((entries, covered, index_whole)) => (entries, covered, index_whole, false),
            None => (Vec::new(), SHADERS_TAG.len() as u64, 0, true),
        };
        let mut index: Vec<(u64, u64, u32)> = entries;
        let mut whole = covered;
        let mut written = Some(index_whole);
        if covered < file_len {
            let (found, end, scanned) = scan(file, covered, file_len)?;
            store.scanned = scanned;
            whole = end;
            let new: Vec<u8> = found.iter().flat_map(|e| entry_bytes(*e)).collect();
            index.extend(found);
            if rebuild {
                written = write_index(&path, &new).map_err(|e| warn_index(&e)).ok();
            } else if !new.is_empty() {
                written = append_index(&path, index_whole, &new).map_err(|e| warn_index(&e)).ok();
            } else if let Some(len) = written {
                written = cut_index(&path, len);
            }
        } else if rebuild {
            // An empty file of containers: an empty index.
            written = write_index(&path, &[]).map_err(|e| warn_index(&e)).ok();
        } else {
            written = cut_index(&path, index_whole);
        }
        store.index = index.into_iter().map(|(hash, offset, len)| (format!("{hash:016x}"), (offset, len))).collect();
        store.files = ShaderFiles { whole, index_len: written };
        Ok(store)
    }

    /// Whether a container with `hash` is stored.
    pub(crate) fn contains(&self, hash: &str) -> bool {
        self.index.contains_key(hash)
    }

    /// The container with `hash`: only its bytes are read, and checked against the hash.
    pub(crate) fn read(&self, hash: &str) -> Option<Vec<u8>> {
        let &(offset, len) = self.index.get(hash)?;
        let file = self
            .file
            .get_or_init(|| self.dir.as_ref().and_then(|dir| std::fs::File::open(dir.join(SHADERS_FILE)).ok()))
            .as_ref()?;
        let mut bytes = vec![0u8; len as usize];
        let mut done = 0;
        while done < bytes.len() {
            match file.seek_read(&mut bytes[done..], offset + done as u64) {
                Ok(0) | Err(_) => return None,
                Ok(n) => done += n,
            }
        }
        self.read_bytes.fetch_add(u64::from(len), Ordering::Relaxed);
        (blake3::hash(&bytes).to_hex()[..16] == *hash).then_some(bytes)
    }

    /// The hashes stored, as logged.
    fn hashes(&self) -> impl Iterator<Item = &str> {
        self.index.keys().map(String::as_str)
    }

    /// The files' state for the saves that follow.
    fn files(&self) -> ShaderFiles {
        self.files
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.index.len()
    }

    #[cfg(test)]
    fn whole(&self) -> u64 {
        self.files.whole
    }

    #[cfg(test)]
    fn bytes_read(&self) -> u64 {
        self.read_bytes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn scanned(&self) -> u64 {
        self.scanned
    }
}

fn warn_index(e: &std::io::Error) {
    tracing::warn!(error = %e, "pipeline creations: the shader index is not written, the next start scans for it");
}

/// An index entry's 20 bytes.
fn entry_bytes((hash, offset, len): (u64, u64, u32)) -> [u8; INDEX_ENTRY] {
    let mut out = [0u8; INDEX_ENTRY];
    out[..8].copy_from_slice(&hash.to_le_bytes());
    out[8..16].copy_from_slice(&offset.to_le_bytes());
    out[16..].copy_from_slice(&len.to_le_bytes());
    out
}

/// Cuts the index at `path` to `whole`, if it is longer (a torn end);
/// its length then, `None` if that failed.
fn cut_index(path: &Path, whole: u64) -> Option<u64> {
    let len = std::fs::metadata(path).ok()?.len();
    if len == whole {
        return Some(whole);
    }
    std::fs::OpenOptions::new().write(true).open(path).and_then(|f| f.set_len(whole)).map_err(|e| warn_index(&e)).ok()?;
    Some(whole)
}

/// The entries of an index's `bytes` that fit the containers' `file` of
/// `file_len` bytes, where they end in it and the index's length up to its
/// last whole entry; `Ok(None)` for an index to be made again (another tag,
/// an entry outside the file, or an end that is not where a container ends).
/// Any non-EOF I/O error reading `file` propagates as `Err`.
fn kept_index<R: Read + Seek>(
    bytes: &[u8],
    file: &mut R,
    file_len: u64,
) -> std::io::Result<Option<(Vec<(u64, u64, u32)>, u64, u64)>> {
    let Some(body) = bytes.strip_prefix(INDEX_TAG.as_slice()) else {
        return Ok(None);
    };
    let mut entries = Vec::with_capacity(body.len() / INDEX_ENTRY);
    for e in body.chunks_exact(INDEX_ENTRY) {
        let hash = u64::from_le_bytes(e[..8].try_into().unwrap());
        let offset = u64::from_le_bytes(e[8..16].try_into().unwrap());
        let len = u32::from_le_bytes(e[16..].try_into().unwrap());
        let Some(end) = offset.checked_add(u64::from(len)) else {
            return Ok(None);
        };
        if offset < (SHADERS_TAG.len() + 4) as u64 || end > file_len {
            return Ok(None);
        }
        entries.push((hash, offset, len));
    }
    let covered = match entries.last() {
        None => SHADERS_TAG.len() as u64,
        Some(&(_, offset, len)) => {
            // The container's own length stands before its bytes.
            file.seek(SeekFrom::Start(offset - 4))?;
            let mut before = [0u8; 4];
            match file.read_exact(&mut before) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            }
            if u32::from_le_bytes(before) != len {
                return Ok(None);
            }
            offset + u64::from(len)
        }
    };
    let whole = (INDEX_TAG.len() + entries.len() * INDEX_ENTRY) as u64;
    Ok(Some((entries, covered, whole)))
}

/// The containers whole in `file` from offset `from` (a container's start)
/// to `file_len`: hash, offset and length of each, where the last whole one
/// ends, and the bytes read. Only a real EOF (`UnexpectedEof` or a length
/// past `file_len`) ends the scan as a torn tail; any other I/O error
/// propagates as `Err`.
fn scan<R: Read + Seek>(
    file: &mut R,
    from: u64,
    file_len: u64,
) -> std::io::Result<(Vec<(u64, u64, u32)>, u64, u64)> {
    let mut found = Vec::new();
    let mut at = from;
    let mut scanned = 0;
    file.seek(SeekFrom::Start(from))?;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, file);
    let mut container = Vec::new();
    while at < file_len {
        let mut len = [0u8; 4];
        match reader.read_exact(&mut len) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        let len = u32::from_le_bytes(len);
        let Some(end) = at.checked_add(4).and_then(|v| v.checked_add(u64::from(len))) else {
            break;
        };
        if end > file_len {
            break;
        }
        container.resize(len as usize, 0);
        match reader.read_exact(&mut container) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        scanned += 4 + u64::from(len);
        let hash = u64::from_be_bytes(blake3::hash(&container).as_bytes()[..8].try_into().unwrap_or_default());
        found.push((hash, at + 4, len));
        at = end;
    }
    Ok((found, at, scanned))
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    let Some(dir) = super::blobs::dir() else { return HashSet::new() };
    let listed = std::fs::read_to_string(dir.join(QUADS_FILE)).unwrap_or_default();
    listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// One creation read back from the file.
pub(crate) struct Listed {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    /// A stream's subobjects, type and data; `None` if it was no stream.
    state: Option<Vec<(u32, Vec<u8>)>>,
}

impl Listed {
    /// The graphics state the title's call made of these subobjects.
    pub(crate) fn graphics(&self) -> Option<Box<GraphicsState>> {
        let mut graphics = Box::new(GraphicsState::default());
        for (kind, data) in self.state.as_ref()? {
            if *kind == INPUT_LAYOUT {
                let Some((names, elements)) = input_layout(data) else { continue };
                let layout =
                    D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: elements.len() as u32 };
                let mut subobject = [0u64; 3];
                subobject[0] = u64::from(*kind);
                // SAFETY: the layout fits at +8 of the 24 bytes; the state
                // copies the elements and their names (`names` and
                // `elements` live until after the call).
                unsafe {
                    subobject.as_mut_ptr().cast::<u8>().add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(layout);
                    graphics.read(*kind, subobject.as_ptr().cast());
                }
                drop(names);
            } else {
                // The type, then the data as the title had it at +4; the
                // room of the largest subobject, so a short record reads
                // zeros.
                let mut subobject = [0u8; 4 + 336];
                subobject[..4].copy_from_slice(&kind.to_le_bytes());
                let len = data.len().min(336);
                subobject[4..4 + len].copy_from_slice(&data[..len]);
                // SAFETY: a whole subobject of any type the state reads.
                unsafe { graphics.read(*kind, subobject.as_ptr()) };
            }
        }
        Some(graphics)
    }

    /// The key the title pipeline has across runs (`make::key_of`).
    pub(crate) fn key(&self) -> String {
        super::make::key_of(self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())), self.graphics().as_deref())
    }
}

/// An input layout's names and elements from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<D3D12_INPUT_ELEMENT_DESC>)> {
    let mut at = Reader(data);
    let count = at.u32()?;
    let mut names = Vec::new();
    let mut fields = Vec::new();
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?]);
    }
    let elements = names
        .iter()
        .zip(fields)
        .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: f[0],
            Format: DXGI_FORMAT(f[1] as i32),
            InputSlot: f[2],
            AlignedByteOffset: f[3],
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
            InstanceDataStepRate: f[5],
        })
        .collect();
    Some((names, elements))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
}

/// One record's body.
fn listed(body: &[u8]) -> Option<Listed> {
    let mut at = Reader(body);
    let mut shaders = Vec::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, format!("{:016x}", at.u64()?)));
    }
    let state = match at.u8()? {
        0 => None,
        _ => {
            let mut state = Vec::new();
            while !at.0.is_empty() {
                let kind = at.u32()?;
                let len = at.u32()? as usize;
                state.push((kind, at.bytes(len)?.to_vec()));
            }
            Some(state)
        }
    };
    Some(Listed { shaders, state })
}

/// The records of a file's bytes, and the length up to the last whole one
/// (0 for a file of another tag, or none).
fn parse(bytes: &[u8]) -> (Vec<Listed>, u64) {
    let mut records = Vec::new();
    if !bytes.starts_with(TAG) {
        return (records, 0);
    }
    let mut at = Reader(&bytes[TAG.len()..]);
    let mut whole = TAG.len();
    while let Some(record) = at.u32().and_then(|len| Some((len, at.bytes(len as usize)?))).and_then(|(len, body)| {
        listed(body).map(|l| (len, l))
    }) {
        whole += 4 + record.0 as usize;
        records.push(record.1);
    }
    (records, whole as u64)
}

/// Every creation the file holds; empty with no cache
/// folder or no file.
pub(crate) fn list() -> Vec<Listed> {
    let Some(dir) = super::blobs::dir() else { return Vec::new() };
    parse(&std::fs::read(dir.join(FILE)).unwrap_or_default()).0
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod read_or_empty_tests {
    use super::read_or_empty;

    #[test]
    fn only_a_missing_file_reads_as_empty() {
        let dir = std::env::temp_dir().join(format!("larp-created-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_or_empty(&dir.join("not-there.bin")).unwrap(), Vec::<u8>::new());
        std::fs::write(dir.join("there.bin"), b"abc").unwrap();
        assert_eq!(read_or_empty(&dir.join("there.bin")).unwrap(), b"abc");
        // A folder cannot be read as a file: an error, not an empty list.
        assert!(read_or_empty(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
