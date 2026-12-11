//! Pipeline Packs: compiled host pipelines kept in a few append-only shard
//! files per hardware/driver fingerprint, in place of one small file each
//! (`super::blobs`, decision 0005).
//!
//! 60,000 to 95,000 files of a few hundred KB each cost a create, a rename
//! and a stat apiece; on Windows the file system's metadata and the
//! antivirus scan of every new file stall the writer and, through its
//! queue, the pipeline workers. Here the writer appends to one open file.
//!
//! - A folder per hardware/driver fingerprint, `packs-<key>` beside the
//!   legacy `blobs/` ([`hw_key_from`]; `pix` under the GPU capture library,
//!   vkd3d-proton's host key under Wine, `default` when the adapter does not
//!   say). Folders of other fingerprints are deleted oldest first when all of
//!   them together pass the cache cap ([`prune`], [`cache_cap_bytes`]); the
//!   active one never is.
//! - In it, shards `pack-0000.vpk`, `pack-0001.vpk`, ... each up to
//!   [`SHARD_LIMIT`]. A record is a 64-byte header ([`MAGIC`], version,
//!   flags, the pipeline's 16-byte key, the payload's length, a 64-bit
//!   checksum of it: the first 8 bytes of its BLAKE3), the host's blob, and
//!   [`TRAILER`]. The checksum is worked out by the thread that made the
//!   pipeline ([`checksum`]), so the writer only copies bytes; it is checked
//!   when a record is read.
//! - Beside each shard a `.idx` of 32-byte entries (key, the record's
//!   offset, the payload's length), appended with the shard, read whole at
//!   the start into the in-memory index. An `.idx` that is missing, cut
//!   short, damaged or behind its shard is put right from the shard's
//!   headers, and a record the end of a run cut short is cut off the shard.
//!   A key written twice (its first blob refused by the host) is found at
//!   its last record.
//! - Records reach the index only once flushed to the file ([`PipelinePack::flush`]),
//!   so a lookup never finds bytes still in the writer's buffer; until then
//!   the blobs' queue holds them (`super::blobs`).
//! - The warm index ([`WarmIndex`], `warm-index.bin` in the same folder):
//!   the keys of title pipelines whose blob is kept, under the build stamp
//!   they were noted with (the translator's build and every Shader
//!   Replacement), 48 bytes each. Only the keys of the current stamp are
//!   loaded; entries of another stamp are dropped from the file at the
//!   start.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

/// A record's first and last 8 bytes.
pub(crate) const MAGIC: &[u8; 8] = b"NOHPK1\0\0";
pub(crate) const TRAILER: &[u8; 8] = b"ENDPK1\0\0";
pub(crate) const VERSION: u32 = 1;
pub(crate) const HEADER_LEN: u64 = 64;
pub(crate) const TRAILER_LEN: u64 = 8;
/// A `.idx` entry: key, offset, length.
pub(crate) const IDX_ENTRY: usize = 32;
/// The most bytes a shard holds before the next is begun.
pub(crate) const SHARD_LIMIT: u64 = 256 << 20;
/// The warm index's file and its entries: pending key (16), blob key (16), build stamp (32).
pub(crate) const WARM_FILE: &str = "warm-index-v2.bin";
const WARM_ENTRY: usize = 64;
/// The cache cap without `LARP_PIPELINE_CACHE_CAP_GB`, and its range.
const DEFAULT_CAP_GB: u64 = 10;

/// A pipeline's key: its name's 32 hex digits as bytes.
pub(crate) type Key = [u8; 16];

/// Keys are BLAKE3 output already: hashed again only by folding their words.
#[derive(Default, Clone, Copy)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = self.0.rotate_left(29) ^ u64::from_le_bytes(word);
        }
    }

    fn write_usize(&mut self, _: usize) {}
}

pub(crate) type KeyMap<V> = HashMap<Key, V, BuildHasherDefault<KeyHasher>>;

/// Where a record is: its shard, the record's offset and its payload's length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PackLoc {
    pub(crate) shard: u32,
    pub(crate) offset: u64,
    pub(crate) len: u64,
}

/// What [`PipelinePack::read`] found.
#[derive(Debug)]
pub(crate) enum PackRead {
    Blob(Arc<[u8]>),
    /// Not in the pack.
    Absent,
    /// Indexed, but its record does not read back whole or its checksum does
    /// not match.
    Damaged,
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGH: u64 = 0x8080_8080_8080_8080;

/// 8 hex digits, the first in the highest byte of `x`, as a number; `None`
/// if any byte is not one. Every byte at once: the warm start's 60,000
/// lookups decode their keys quickly even unoptimised.
fn hex8(x: u64) -> Option<u32> {
    if x & HIGH != 0 {
        return None;
    }
    // Every byte is below 0x80, so these sums carry into no other byte:
    // each byte's high bit says whether it is at least the bound.
    let digit = (x + ONES * (0x80 - b'0' as u64)) & !(x + ONES * (0x80 - (b'9' as u64 + 1))) & HIGH;
    let lower = x | (ONES * 0x20);
    let letter = (lower + ONES * (0x80 - b'a' as u64)) & !(lower + ONES * (0x80 - (b'f' as u64 + 1))) & HIGH;
    if digit | letter != HIGH {
        return None;
    }
    // A digit's low four bits are its value; a letter's are 1 to 6, and its
    // bit 6 (set for letters only) adds 9.
    let mut v = (x & (ONES * 0x0f)) + ((x >> 6) & ONES) * 9;
    v = (v | (v >> 4)) & 0x00ff_00ff_00ff_00ff;
    v = (v | (v >> 8)) & 0x0000_ffff_0000_ffff;
    v = (v | (v >> 16)) & 0x0000_0000_ffff_ffff;
    Some(v as u32)
}

/// 32 hex digits as a number, the first digit highest; `None` for any
/// other text.
fn hex_u128(b: &[u8]) -> Option<u128> {
    let c: &[u8; 32] = b.try_into().ok()?;
    let mut acc = 0u128;
    let mut i = 0;
    while i < 32 {
        let x = u64::from_be_bytes([c[i], c[i + 1], c[i + 2], c[i + 3], c[i + 4], c[i + 5], c[i + 6], c[i + 7]]);
        acc = (acc << 32) | u128::from(hex8(x)?);
        i += 8;
    }
    Some(acc)
}

/// The key of a pipeline named `name`: its 32 hex digits as 16 bytes
/// (`super::blobs::name`, `super::make::key_of`), or for any other text
/// the first 16 bytes of its BLAKE3. No allocation.
pub(crate) fn key_of(name: &str) -> Key {
    if let Some(n) = hex_u128(name.as_bytes()) {
        return n.to_be_bytes();
    }
    let mut key = [0u8; 16];
    key.copy_from_slice(&blake3::hash(name.as_bytes()).as_bytes()[..16]);
    key
}

/// A set of keys as numbers, open-addressed with linear probing: the warm
/// index's lookups, 60,000 at a warm start. Keys are BLAKE3 output, so
/// their low bits place them; 0 marks an empty slot (the key 0 is held
/// apart).
#[derive(Default)]
pub(crate) struct KeyTable {
    slots: Vec<u128>,
    len: usize,
    zero: bool,
}

impl KeyTable {
    fn place(key: u128, mask: usize) -> usize {
        ((key as u64) ^ ((key >> 64) as u64)) as usize & mask
    }

    pub(crate) fn contains(&self, key: u128) -> bool {
        if key == 0 {
            return self.zero;
        }
        let slots: &[u128] = &self.slots;
        if slots.is_empty() {
            return false;
        }
        let mask = slots.len() - 1;
        let mut i = Self::place(key, mask);
        loop {
            let v = slots[i];
            if v == key {
                return true;
            }
            if v == 0 {
                return false;
            }
            i = (i + 1) & mask;
        }
    }

    /// Adds `key`; whether it is new.
    pub(crate) fn insert(&mut self, key: u128) -> bool {
        if key == 0 {
            return !std::mem::replace(&mut self.zero, true);
        }
        if (self.len + 1) * 2 > self.slots.len() {
            let room = (self.slots.len() * 2).max(64);
            let old = std::mem::replace(&mut self.slots, vec![0; room]);
            self.len = 0;
            for k in old.into_iter().filter(|&k| k != 0) {
                self.insert(k);
            }
        }
        let mask = self.slots.len() - 1;
        let mut i = Self::place(key, mask);
        loop {
            let v = self.slots[i];
            if v == key {
                return false;
            }
            if v == 0 {
                self.slots[i] = key;
                self.len += 1;
                return true;
            }
            i = (i + 1) & mask;
        }
    }
}

/// A blob's checksum as a record holds it: the first 8 bytes of its
/// BLAKE3. Worked out by the thread that made the pipeline.
pub(crate) fn checksum(blob: &[u8]) -> u64 {
    let hash = blake3::hash(blob);
    let mut word = [0u8; 8];
    word.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(word)
}

/// The folder name's key for an adapter and its driver (DXGI's vendor,
/// device, subsystem and revision ids and the user-mode driver's version):
/// 16 hex digits of their FNV-1a. A driver update gives a folder of its
/// own, whose blobs the new driver takes.
pub(crate) fn hw_key_from(vendor: u32, device: u32, subsys: u32, revision: u32, driver: u64) -> String {
    let mut bytes = Vec::with_capacity(24);
    for word in [vendor, device, subsys, revision] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&driver.to_le_bytes());
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// The cache cap `LARP_PIPELINE_CACHE_CAP_GB` asks for, given its `value`:
/// whole GiB held to 1 to 64; 10 GiB when unset or not a whole number.
pub(crate) fn cache_cap_bytes(value: Option<&str>) -> u64 {
    let gb = value.and_then(|v| v.trim().parse::<u64>().ok()).map_or(DEFAULT_CAP_GB, |gb| gb.clamp(1, 64));
    gb << 30
}

/// A folder's bytes and its newest file's modification time (files
/// directly in it: a pack folder holds no other).
fn folder_stats(dir: &Path) -> (u64, std::time::SystemTime) {
    let mut bytes = 0;
    let mut newest = std::time::SystemTime::UNIX_EPOCH;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() {
                bytes += meta.len();
                if let Ok(modified) = meta.modified() {
                    newest = newest.max(modified);
                }
            }
        }
    }
    if newest == std::time::SystemTime::UNIX_EPOCH
        && let Ok(modified) = std::fs::metadata(dir).and_then(|m| m.modified())
    {
        newest = modified;
    }
    (bytes, newest)
}

/// Deletes the `packs-*` folders in `root` other than `active`, least
/// recently written first, while all of them together hold more than `cap`
/// bytes; the folders deleted.
pub(crate) fn prune(root: &Path, active: &Path, cap: u64) -> Vec<PathBuf> {
    let active_name = active.file_name();
    let mut total = 0;
    let mut others = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("packs-") || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let (bytes, newest) = folder_stats(&entry.path());
        total += bytes;
        if Some(name.as_os_str()) != active_name {
            others.push((newest, bytes, entry.path()));
        }
    }
    others.sort();
    let mut removed = Vec::new();
    for (_, bytes, path) in others {
        if total <= cap {
            break;
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {
                total -= bytes;
                removed.push(path);
            }
            Err(e) => tracing::warn!(error = %e, "pipeline packs: an old hardware/driver folder was not deleted"),
        }
    }
    removed
}

fn shard_path(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("pack-{n:04}.vpk"))
}

fn idx_path(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("pack-{n:04}.idx"))
}

/// A record's header.
fn record_header(key: &Key, len: u64, checksum: u64) -> [u8; HEADER_LEN as usize] {
    let mut h = [0u8; HEADER_LEN as usize];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[16..32].copy_from_slice(key);
    h[32..40].copy_from_slice(&len.to_le_bytes());
    h[40..48].copy_from_slice(&checksum.to_le_bytes());
    h
}

/// A `.idx` entry.
fn idx_entry(key: &Key, offset: u64, len: u64) -> [u8; IDX_ENTRY] {
    let mut e = [0u8; IDX_ENTRY];
    e[..16].copy_from_slice(key);
    e[16..24].copy_from_slice(&offset.to_le_bytes());
    e[24..].copy_from_slice(&len.to_le_bytes());
    e
}

fn word(bytes: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(w)
}

/// Reads `buf.len()` bytes at `offset` without moving a shared position.
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// The records of shard `n` from `from` on, read by their headers and
/// trailers (payloads skipped), and where the last whole one ends.
fn scan(file: &mut File, n: u32, from: u64, shard_len: u64) -> io::Result<(Vec<(Key, PackLoc)>, u64)> {
    file.seek(SeekFrom::Start(from))?;
    let mut reader = BufReader::with_capacity(1 << 16, file);
    let mut found = Vec::new();
    let mut at = from;
    loop {
        if at + HEADER_LEN + TRAILER_LEN > shard_len {
            break;
        }
        let mut header = [0u8; HEADER_LEN as usize];
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        let len = word(&header, 32);
        if &header[..8] != MAGIC || header[8..12] != VERSION.to_le_bytes() {
            break;
        }
        let Some(end) = at.checked_add(HEADER_LEN).and_then(|e| e.checked_add(len)).and_then(|e| e.checked_add(TRAILER_LEN))
        else {
            break;
        };
        if end > shard_len {
            break;
        }
        let Ok(skip) = i64::try_from(len) else { break };
        reader.seek_relative(skip)?;
        let mut trailer = [0u8; TRAILER_LEN as usize];
        if reader.read_exact(&mut trailer).is_err() || &trailer != TRAILER {
            break;
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(&header[16..32]);
        found.push((key, PackLoc { shard: n, offset: at, len }));
        at = end;
    }
    Ok((found, at))
}

/// Loads shard `n` of `dir` into `index`: its `.idx` as far as it agrees
/// with the shard, the rest from the shard's headers (the `.idx` then
/// completed), and a torn last record cut off. The shard's length then.
fn load_shard(dir: &Path, n: u32, index: &mut KeyMap<PackLoc>) -> io::Result<u64> {
    let mut shard = OpenOptions::new().read(true).write(true).open(shard_path(dir, n))?;
    let shard_len = shard.metadata()?.len();
    let idx_bytes = std::fs::read(idx_path(dir, n)).unwrap_or_default();
    let mut listed = Vec::new();
    let mut at = 0u64;
    for e in idx_bytes.chunks_exact(IDX_ENTRY) {
        let (offset, len) = (word(e, 16), word(e, 24));
        let end = offset.checked_add(HEADER_LEN).and_then(|x| x.checked_add(len)).and_then(|x| x.checked_add(TRAILER_LEN));
        match end {
            Some(end) if offset == at && end <= shard_len => {
                let mut key = [0u8; 16];
                key.copy_from_slice(&e[..16]);
                listed.push((key, PackLoc { shard: n, offset, len }));
                at = end;
            }
            _ => break,
        }
    }
    // The last listed record must end in a trailer; else the .idx is of
    // another shard and is read anew.
    if at > 0 {
        let mut trailer = [0u8; TRAILER_LEN as usize];
        if read_exact_at(&shard, &mut trailer, at - TRAILER_LEN).is_err() || &trailer != TRAILER {
            listed.clear();
            at = 0;
        }
    }
    let kept_idx = (listed.len() * IDX_ENTRY) as u64;
    let (scanned, whole) = if at < shard_len { scan(&mut shard, n, at, shard_len)? } else { (Vec::new(), at) };
    if whole < shard_len {
        shard.set_len(whole)?;
        tracing::info!(shard = n, cut = shard_len - whole, "pipeline packs: a record cut short by the end of a run is cut off");
    }
    if kept_idx != idx_bytes.len() as u64 || !scanned.is_empty() {
        let mut idx = OpenOptions::new().create(true).truncate(false).write(true).open(idx_path(dir, n))?;
        idx.set_len(kept_idx)?;
        idx.seek(SeekFrom::End(0))?;
        let mut out = Vec::with_capacity(scanned.len() * IDX_ENTRY);
        for (key, loc) in &scanned {
            out.extend_from_slice(&idx_entry(key, loc.offset, loc.len));
        }
        idx.write_all(&out)?;
    }
    // Later records win: a key written again was refused or damaged before.
    for (key, loc) in listed.into_iter().chain(scanned) {
        index.insert(key, loc);
    }
    Ok(whole)
}

/// The writer's side: the active shard and its `.idx`, both buffered, and
/// the records written to them and not yet flushed.
struct Writer {
    shard: u32,
    vpk: BufWriter<File>,
    idx: BufWriter<File>,
    len: u64,
    pending: Vec<(Key, PackLoc)>,
}

/// The writer's buffer: records go to the file a few at a time.
const WRITE_BUFFER: usize = 1 << 20;

fn open_for_append(path: &Path, len: u64) -> io::Result<BufWriter<File>> {
    let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(len)?;
    file.seek(SeekFrom::End(0))?;
    Ok(BufWriter::with_capacity(WRITE_BUFFER, file))
}

/// A hardware/driver folder's Pipeline Pack: the index of every record in
/// its shards, readers of the shards, and the writer of the last.
pub(crate) struct PipelinePack {
    dir: PathBuf,
    limit: u64,
    index: RwLock<KeyMap<PackLoc>>,
    readers: RwLock<HashMap<u32, Arc<File>>>,
    /// `None` once a write failed: the file's end is then unknown and
    /// nothing more is appended this run (the next run cuts the tail).
    writer: Mutex<Option<Writer>>,
}

impl PipelinePack {
    /// Opens the pack in `dir` (made if missing), its shards held to
    /// `limit` bytes each, and loads its index.
    pub(crate) fn open(dir: &Path, limit: u64) -> io::Result<PipelinePack> {
        std::fs::create_dir_all(dir)?;
        let mut shards: Vec<u32> = std::fs::read_dir(dir)?
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let name = name.to_str()?;
                name.strip_prefix("pack-")?.strip_suffix(".vpk")?.parse().ok()
            })
            .collect();
        shards.sort_unstable();
        let mut index = KeyMap::default();
        let mut last = (0, 0);
        for &n in &shards {
            last = (n, load_shard(dir, n, &mut index)?);
        }
        let (shard, len) = last;
        let writer = Writer {
            shard,
            vpk: open_for_append(&shard_path(dir, shard), len)?,
            // The .idx was put right with its shard: appended at its end.
            idx: open_for_append(
                &idx_path(dir, shard),
                std::fs::metadata(idx_path(dir, shard)).map_or(0, |m| m.len()),
            )?,
            len,
            pending: Vec::new(),
        };
        Ok(PipelinePack {
            dir: dir.to_owned(),
            limit,
            index: RwLock::new(index),
            readers: RwLock::new(HashMap::new()),
            writer: Mutex::new(Some(writer)),
        })
    }

    /// The pack's folder.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a record of `key` is in the pack (flushed).
    pub(crate) fn contains(&self, key: &Key) -> bool {
        self.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(key)
    }

    /// The keys indexed.
    pub(crate) fn len(&self) -> usize {
        self.index.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn reader(&self, shard: u32) -> io::Result<Arc<File>> {
        if let Some(file) = self.readers.read().unwrap_or_else(|e| e.into_inner()).get(&shard) {
            return Ok(file.clone());
        }
        let file = Arc::new(File::open(shard_path(&self.dir, shard))?);
        Ok(self.readers.write().unwrap_or_else(|e| e.into_inner()).entry(shard).or_insert(file).clone())
    }

    /// The blob of `key`, its record checked whole and against its checksum.
    pub(crate) fn read(&self, key: &Key) -> PackRead {
        let Some(loc) = self.index.read().unwrap_or_else(|e| e.into_inner()).get(key).copied() else {
            return PackRead::Absent;
        };
        let Ok(total) = usize::try_from(HEADER_LEN + loc.len + TRAILER_LEN) else { return PackRead::Damaged };
        let mut bytes = vec![0u8; total];
        if self.reader(loc.shard).and_then(|f| read_exact_at(&f, &mut bytes, loc.offset)).is_err() {
            return PackRead::Damaged;
        }
        let payload = &bytes[HEADER_LEN as usize..total - TRAILER_LEN as usize];
        let whole = &bytes[..8] == MAGIC
            && bytes[8..12] == VERSION.to_le_bytes()
            && bytes[16..32] == *key
            && word(&bytes, 32) == loc.len
            && &bytes[total - TRAILER_LEN as usize..] == TRAILER
            && word(&bytes, 40) == checksum(payload);
        if whole { PackRead::Blob(Arc::from(payload)) } else { PackRead::Damaged }
    }

    /// Appends a record of `blob` under `key`, with the `checksum` its
    /// maker worked out ([`checksum`]); found once [`Self::flush`]ed. A
    /// shard that would pass the limit is closed first (a record larger
    /// than the limit has a shard of its own). The record's bytes.
    pub(crate) fn append(&self, key: Key, blob: &[u8], checksum: u64) -> io::Result<u64> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let w = guard.as_mut().ok_or_else(|| io::Error::other("the pack's writer failed earlier this run"))?;
        let len = blob.len() as u64;
        let record = HEADER_LEN + len + TRAILER_LEN;
        let written = (|| {
            if w.len > 0 && w.len + record > self.limit {
                self.publish(w)?;
                let next = w.shard + 1;
                w.vpk = open_for_append(&shard_path(&self.dir, next), 0)?;
                w.idx = open_for_append(&idx_path(&self.dir, next), 0)?;
                w.shard = next;
                w.len = 0;
            }
            w.vpk.write_all(&record_header(&key, len, checksum))?;
            w.vpk.write_all(blob)?;
            w.vpk.write_all(TRAILER)?;
            w.idx.write_all(&idx_entry(&key, w.len, len))?;
            w.pending.push((key, PackLoc { shard: w.shard, offset: w.len, len }));
            w.len += record;
            Ok(record)
        })();
        if written.is_err() {
            *guard = None;
        }
        written
    }

    /// Writes the shard's buffered records, then their `.idx` entries, and
    /// indexes them. How many were indexed.
    fn publish(&self, w: &mut Writer) -> io::Result<usize> {
        w.vpk.flush()?;
        w.idx.flush()?;
        let n = w.pending.len();
        if n > 0 {
            let mut index = self.index.write().unwrap_or_else(|e| e.into_inner());
            for (key, loc) in w.pending.drain(..) {
                index.insert(key, loc);
            }
        }
        Ok(n)
    }

    /// Writes what is buffered to the files and indexes it: records are
    /// found from now on. How many were.
    pub(crate) fn flush(&self) -> io::Result<usize> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = guard.as_mut() else { return Ok(0) };
        let published = self.publish(w);
        if published.is_err() {
            *guard = None;
        }
        published
    }
}

/// Pending disk state for [`WarmIndex`]: never auto-flushes before [`WarmIndex::flush`].
struct WarmDisk {
    file: Option<File>,
    pending: Vec<(Key, Key)>,
}

/// The warm index: keys of title pipelines whose blob is confirmed on disk,
/// under one build stamp, in memory and flushed explicitly after pack flush.
pub(crate) struct WarmIndex {
    stamp: [u8; 32],
    keys: RwLock<KeyTable>,
    disk: Mutex<WarmDisk>,
}

impl WarmIndex {
    /// Loads the keys of `stamp` from `path` whose blob is still present (`is_present`).
    /// Entries of another stamp, entries whose blob is missing from the pack/legacy store,
    /// and torn trailing records are dropped cleanly.
    pub(crate) fn open_verified(path: &Path, stamp: [u8; 32], is_present: impl Fn(&Key) -> bool) -> WarmIndex {
        let bytes = std::fs::read(path).unwrap_or_default();
        let whole = bytes.len() / WARM_ENTRY * WARM_ENTRY;
        let mut keys = KeyTable::default();
        let mut kept = Vec::new();
        let mut stale = whole != bytes.len();
        for e in bytes[..whole].chunks_exact(WARM_ENTRY) {
            let mut pending_key = [0u8; 16];
            let mut blob_key = [0u8; 16];
            pending_key.copy_from_slice(&e[..16]);
            blob_key.copy_from_slice(&e[16..32]);
            if e[32..] == stamp && is_present(&blob_key) {
                if keys.insert(u128::from_be_bytes(pending_key)) {
                    kept.extend_from_slice(e);
                } else {
                    stale = true;
                }
            } else {
                stale = true;
            }
        }
        if stale && !bytes.is_empty() {
            // Rewritten atomically with only verified entries of this stamp.
            let tmp = path.with_extension("tmp");
            let rewritten = std::fs::write(&tmp, &kept).and_then(|()| std::fs::rename(&tmp, path));
            if let Err(e) = rewritten {
                let _ = std::fs::remove_file(&tmp);
                tracing::warn!(error = %e, "warm index: stale entries were not pruned");
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .and_then(|mut file| {
                let len = if stale && !bytes.is_empty() { kept.len() as u64 } else { whole as u64 };
                file.set_len(len)?;
                file.seek(SeekFrom::End(0))?;
                Ok(file)
            })
            .map_err(|e| tracing::warn!(error = %e, "warm index: its file is not kept, this run's keys stay in memory"))
            .ok();
        WarmIndex {
            stamp,
            keys: RwLock::new(keys),
            disk: Mutex::new(WarmDisk { file, pending: Vec::new() }),
        }
    }

    /// Loads the keys of `stamp` from `path` without filtering by pack contents (tests).
    #[cfg(test)]
    pub(crate) fn open(path: &Path, stamp: [u8; 32]) -> WarmIndex {
        Self::open_verified(path, stamp, |_| true)
    }

    /// The build stamp its keys are of.
    pub(crate) fn stamp(&self) -> &[u8; 32] {
        &self.stamp
    }

    /// Whether `key` is warm.
    pub(crate) fn has(&self, key: &Key) -> bool {
        self.keys.read().unwrap_or_else(|e| e.into_inner()).contains(u128::from_be_bytes(*key))
    }

    /// Notes `(pending_key, blob_key)` warm in memory; buffered until [`WarmIndex::flush`]
    /// so entries never hit disk ahead of the pack flush. Returns whether `pending_key` is new.
    pub(crate) fn note_pair(&self, pending_key: Key, blob_key: Key) -> bool {
        if self.has(&pending_key)
            || !self.keys.write().unwrap_or_else(|e| e.into_inner()).insert(u128::from_be_bytes(pending_key))
        {
            return false;
        }
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if disk.file.is_some() {
            disk.pending.push((pending_key, blob_key));
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn note(&self, key: Key) -> bool {
        self.note_pair(key, key)
    }

    /// Writes and flushes all buffered warm entries to disk. Must be called only after
    /// the Pipeline Pack has flushed its corresponding blob records.
    pub(crate) fn flush(&self) -> io::Result<()> {
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if disk.pending.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::with_capacity(disk.pending.len() * WARM_ENTRY);
        for (pending_key, blob_key) in &disk.pending {
            buf.extend_from_slice(pending_key);
            buf.extend_from_slice(blob_key);
            buf.extend_from_slice(&self.stamp);
        }
        let res = match disk.file.as_mut() {
            Some(f) => f.write_all(&buf).and_then(|()| f.flush()),
            None => Ok(()),
        };
        match res {
            Ok(()) => {
                disk.pending.clear();
                Ok(())
            }
            Err(e) => {
                disk.file = None;
                disk.pending.clear();
                Err(e)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A fresh scratch folder under the system's temporary folder.
    pub(crate) fn scratch(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nohitch-test-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn key(i: u32) -> Key {
        let mut k = [0u8; 16];
        k.copy_from_slice(&blake3::hash(&i.to_le_bytes()).as_bytes()[..16]);
        k
    }

    fn blob(i: u32, len: usize) -> Vec<u8> {
        (0..len).map(|b| (b as u32).wrapping_mul(31).wrapping_add(i) as u8).collect()
    }

    fn put(pack: &PipelinePack, i: u32, len: usize) {
        let b = blob(i, len);
        pack.append(key(i), &b, checksum(&b)).unwrap();
    }

    fn blob_of(pack: &PipelinePack, i: u32) -> Option<Vec<u8>> {
        match pack.read(&key(i)) {
            PackRead::Blob(b) => Some(b.to_vec()),
            _ => None,
        }
    }

    fn record_len(payload: usize) -> u64 {
        HEADER_LEN + payload as u64 + TRAILER_LEN
    }

    #[test]
    fn key_of_reads_hex_names_and_hashes_others() {
        let name = "00112233445566778899aabbccddeeff";
        assert_eq!(key_of(name), [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        assert_eq!(key_of("00112233445566778899AABBCCDDEEFF"), key_of(name));
        // Not 32 hex digits: a hash of the text, the same every time.
        assert_eq!(key_of("not-a-key"), key_of("not-a-key"));
        assert_ne!(key_of("not-a-key"), key_of("not-a-kez"));
        assert_ne!(key_of("zz112233445566778899aabbccddeeff"), key_of(name));
        // Every digit and letter decodes, in every one of the 32 places.
        for (i, c) in "0123456789abcdefABCDEF".chars().enumerate() {
            let place = i % 32;
            let mut text: Vec<u8> = name.bytes().collect();
            text[place] = c as u8;
            let text = String::from_utf8(text).unwrap();
            let want = u128::from_str_radix(&text, 16).unwrap().to_be_bytes();
            assert_eq!(key_of(&text), want, "{text}");
        }
        for place in [0, 7, 8, 15, 16, 31] {
            let mut text: Vec<u8> = name.bytes().collect();
            text[place] = b'F';
            let text = String::from_utf8(text).unwrap();
            assert_eq!(key_of(&text), u128::from_str_radix(&text, 16).unwrap().to_be_bytes(), "{text}");
        }
        // A byte next to a digit's or a letter's range, anywhere: hashed.
        for bad in [b'/', b':', b'@', b'G', b'`', b'g', b' ', 0x7f, b'\0'] {
            for place in [0, 3, 8, 13, 16, 24, 31] {
                let mut text: Vec<u8> = name.bytes().collect();
                text[place] = bad;
                let text = String::from_utf8(text).unwrap();
                let hashed: Key = blake3::hash(text.as_bytes()).as_bytes()[..16].try_into().unwrap();
                assert_eq!(key_of(&text), hashed, "{text:?} decoded as hex");
            }
        }
        // Non-ASCII, and the wrong length.
        let accented = "é0112233445566778899aabbccddeef";
        assert_eq!(accented.len(), 32);
        let hashed: Key = blake3::hash(accented.as_bytes()).as_bytes()[..16].try_into().unwrap();
        assert_eq!(key_of(accented), hashed);
        let short = &name[..31];
        let hashed: Key = blake3::hash(short.as_bytes()).as_bytes()[..16].try_into().unwrap();
        assert_eq!(key_of(short), hashed);
    }

    #[test]
    fn checksum_is_the_first_eight_bytes_of_blake3() {
        let b = blob(1, 1000);
        let want = u64::from_le_bytes(blake3::hash(&b).as_bytes()[..8].try_into().unwrap());
        assert_eq!(checksum(&b), want);
    }

    #[test]
    fn a_record_is_header_payload_trailer() {
        let dir = scratch("layout");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        let b = blob(7, 100);
        pack.append(key(7), &b, checksum(&b)).unwrap();
        pack.flush().unwrap();
        let bytes = std::fs::read(dir.join("pack-0000.vpk")).unwrap();
        assert_eq!(bytes.len() as u64, record_len(100));
        assert_eq!(&bytes[..8], MAGIC);
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), VERSION);
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 0);
        assert_eq!(bytes[16..32], key(7));
        assert_eq!(u64::from_le_bytes(bytes[32..40].try_into().unwrap()), 100);
        assert_eq!(u64::from_le_bytes(bytes[40..48].try_into().unwrap()), checksum(&b));
        assert_eq!(bytes[48..64], [0u8; 16]);
        assert_eq!(&bytes[64..164], b.as_slice());
        assert_eq!(&bytes[164..], TRAILER);
        let idx = std::fs::read(dir.join("pack-0000.idx")).unwrap();
        assert_eq!(idx.len(), IDX_ENTRY);
        assert_eq!(idx[..16], key(7));
        assert_eq!(u64::from_le_bytes(idx[16..24].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(idx[24..32].try_into().unwrap()), 100);
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn records_are_found_only_once_flushed() {
        let dir = scratch("flush");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        put(&pack, 1, 64);
        assert!(!pack.contains(&key(1)), "a record still in the writer's buffer was indexed");
        assert!(matches!(pack.read(&key(1)), PackRead::Absent));
        assert_eq!(pack.flush().unwrap(), 1);
        assert!(pack.contains(&key(1)));
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 64)));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn round_trip_across_shard_rotation_and_reopen() {
        let dir = scratch("rotate");
        // Room for three 1000-byte records a shard.
        let limit = 3 * record_len(1000);
        let pack = PipelinePack::open(&dir, limit).unwrap();
        for i in 0..10 {
            put(&pack, i, 1000);
        }
        pack.flush().unwrap();
        for i in 0..10 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 1000)), "record {i} before reopening");
        }
        drop(pack);
        for n in 0..4 {
            let shard = dir.join(format!("pack-{n:04}.vpk"));
            assert!(shard.is_file(), "shard {n} missing");
            assert!(std::fs::metadata(&shard).unwrap().len() <= limit);
        }
        assert!(!dir.join("pack-0004.vpk").exists());
        let pack = PipelinePack::open(&dir, limit).unwrap();
        assert_eq!(pack.len(), 10);
        for i in 0..10 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 1000)), "record {i} after reopening");
        }
        // Appends go on in the last shard (one record in it), then a new one.
        put(&pack, 10, 1000);
        put(&pack, 11, 1000);
        pack.flush().unwrap();
        assert!(!dir.join("pack-0004.vpk").exists(), "a shard with room was left");
        put(&pack, 12, 1000);
        pack.flush().unwrap();
        assert!(dir.join("pack-0004.vpk").is_file());
        assert_eq!(std::fs::metadata(dir.join("pack-0003.vpk")).unwrap().len(), limit);
        for i in 10..13 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 1000)));
        }
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_oversized_record_gets_a_shard_of_its_own() {
        let dir = scratch("oversized");
        let pack = PipelinePack::open(&dir, 1000).unwrap();
        put(&pack, 1, 5000);
        put(&pack, 2, 10);
        pack.flush().unwrap();
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 5000)));
        assert_eq!(blob_of(&pack, 2), Some(blob(2, 10)));
        assert_eq!(std::fs::metadata(dir.join("pack-0000.vpk")).unwrap().len(), record_len(5000));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_torn_tail_is_cut_off_and_appends_go_on() {
        let dir = scratch("torn");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        put(&pack, 1, 500);
        put(&pack, 2, 500);
        pack.flush().unwrap();
        drop(pack);
        // A kill midway through a third record: its header and part of its
        // payload reached the shard, its `.idx` entry did not.
        let shard = dir.join("pack-0000.vpk");
        let whole = std::fs::metadata(&shard).unwrap().len();
        {
            let b = blob(3, 500);
            let mut f = OpenOptions::new().append(true).open(&shard).unwrap();
            let mut header = [0u8; 64];
            header[..8].copy_from_slice(MAGIC);
            header[8..12].copy_from_slice(&VERSION.to_le_bytes());
            header[16..32].copy_from_slice(&key(3));
            header[32..40].copy_from_slice(&500u64.to_le_bytes());
            header[40..48].copy_from_slice(&checksum(&b).to_le_bytes());
            f.write_all(&header).unwrap();
            f.write_all(&b[..200]).unwrap();
        }
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(std::fs::metadata(&shard).unwrap().len(), whole, "the torn record was not cut off");
        assert_eq!(pack.len(), 2);
        assert!(matches!(pack.read(&key(3)), PackRead::Absent));
        put(&pack, 4, 300);
        pack.flush().unwrap();
        drop(pack);
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 500)));
        assert_eq!(blob_of(&pack, 2), Some(blob(2, 500)));
        assert_eq!(blob_of(&pack, 4), Some(blob(4, 300)));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_tail_with_a_bad_trailer_is_cut_off() {
        let dir = scratch("trailer");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        put(&pack, 1, 100);
        pack.flush().unwrap();
        drop(pack);
        let shard = dir.join("pack-0000.vpk");
        let idx = dir.join("pack-0000.idx");
        let whole = std::fs::metadata(&shard).unwrap().len();
        // A whole-length record whose trailer is wrong, with no `.idx` entry.
        let mut bytes = std::fs::read(&shard).unwrap();
        let mut second = bytes.clone();
        let n = second.len();
        second[n - 1] ^= 0xff;
        bytes.extend_from_slice(&second);
        std::fs::write(&shard, &bytes).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(std::fs::metadata(&shard).unwrap().len(), whole);
        assert_eq!(std::fs::metadata(&idx).unwrap().len(), IDX_ENTRY as u64);
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 100)));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_idx_is_rebuilt_from_the_shard() {
        let dir = scratch("idx-missing");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        for i in 0..5 {
            put(&pack, i, 200 + i as usize);
        }
        pack.flush().unwrap();
        drop(pack);
        let idx = dir.join("pack-0000.idx");
        let before = std::fs::read(&idx).unwrap();
        std::fs::remove_file(&idx).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(pack.len(), 5);
        for i in 0..5 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 200 + i as usize)));
        }
        assert_eq!(std::fs::read(&idx).unwrap(), before, "the rebuilt .idx differs");
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_short_or_behind_idx_is_completed_from_the_shard() {
        let dir = scratch("idx-behind");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        for i in 0..6 {
            put(&pack, i, 300);
        }
        pack.flush().unwrap();
        drop(pack);
        let idx = dir.join("pack-0000.idx");
        let before = std::fs::read(&idx).unwrap();
        // Two whole entries and part of a third: behind the shard and cut short.
        std::fs::write(&idx, &before[..2 * IDX_ENTRY + 11]).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(pack.len(), 6);
        for i in 0..6 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 300)));
        }
        assert_eq!(std::fs::read(&idx).unwrap(), before);
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_garbage_idx_is_rebuilt() {
        let dir = scratch("idx-garbage");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        for i in 0..4 {
            put(&pack, i, 128);
        }
        pack.flush().unwrap();
        drop(pack);
        let idx = dir.join("pack-0000.idx");
        let before = std::fs::read(&idx).unwrap();
        // Entries that point past the shard.
        let garbage: Vec<u8> = (0..4 * IDX_ENTRY).map(|i| (i * 7 + 3) as u8).collect();
        std::fs::write(&idx, &garbage).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(pack.len(), 4);
        for i in 0..4 {
            assert_eq!(blob_of(&pack, i), Some(blob(i, 128)));
        }
        assert_eq!(std::fs::read(&idx).unwrap(), before);
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_idx_ahead_of_its_shard_is_cut_back() {
        let dir = scratch("idx-ahead");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        for i in 0..3 {
            put(&pack, i, 100);
        }
        pack.flush().unwrap();
        drop(pack);
        // The shard lost its last record (cut short), the .idx did not.
        let shard = dir.join("pack-0000.vpk");
        let len = std::fs::metadata(&shard).unwrap().len();
        OpenOptions::new().write(true).open(&shard).unwrap().set_len(len - record_len(100) + 10).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(pack.len(), 2);
        assert_eq!(std::fs::metadata(&shard).unwrap().len(), 2 * record_len(100));
        assert_eq!(std::fs::metadata(dir.join("pack-0000.idx")).unwrap().len(), 2 * IDX_ENTRY as u64);
        assert!(matches!(pack.read(&key(2)), PackRead::Absent));
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 100)));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_corrupted_payload_is_refused_by_its_checksum() {
        let dir = scratch("checksum");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        put(&pack, 1, 400);
        put(&pack, 2, 400);
        pack.flush().unwrap();
        drop(pack);
        let shard = dir.join("pack-0000.vpk");
        let mut bytes = std::fs::read(&shard).unwrap();
        // A flipped bit in the first record's payload.
        bytes[HEADER_LEN as usize + 17] ^= 0x10;
        std::fs::write(&shard, &bytes).unwrap();
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert!(matches!(pack.read(&key(1)), PackRead::Damaged));
        assert_eq!(blob_of(&pack, 2), Some(blob(2, 400)));
        // Written again: the later record is the one found, now and after reopening.
        put(&pack, 1, 400);
        pack.flush().unwrap();
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 400)));
        drop(pack);
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        assert_eq!(blob_of(&pack, 1), Some(blob(1, 400)));
        assert_eq!(pack.len(), 2);
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_checksum_given_wrong_by_the_worker_is_refused_on_read() {
        let dir = scratch("checksum-worker");
        let pack = PipelinePack::open(&dir, SHARD_LIMIT).unwrap();
        let b = blob(5, 256);
        pack.append(key(5), &b, checksum(&b) ^ 1).unwrap();
        pack.flush().unwrap();
        assert!(matches!(pack.read(&key(5)), PackRead::Damaged));
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hw_keys_differ_by_adapter_and_driver() {
        let a = hw_key_from(0x10de, 0x2782, 0x1, 0xa1, 0x0020_0000_000e_1234);
        assert_eq!(a, hw_key_from(0x10de, 0x2782, 0x1, 0xa1, 0x0020_0000_000e_1234));
        assert_eq!(a.len(), 16);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, hw_key_from(0x10de, 0x2782, 0x1, 0xa1, 0x0020_0000_000e_1235), "a driver update kept the key");
        assert_ne!(a, hw_key_from(0x1002, 0x2782, 0x1, 0xa1, 0x0020_0000_000e_1234), "another vendor kept the key");
        assert_ne!(a, hw_key_from(0x10de, 0x2783, 0x1, 0xa1, 0x0020_0000_000e_1234), "another device kept the key");
    }

    #[test]
    fn cache_cap_reads_whole_gigabytes_from_1_to_64() {
        const GIB: u64 = 1 << 30;
        assert_eq!(cache_cap_bytes(None), 10 * GIB);
        assert_eq!(cache_cap_bytes(Some("")), 10 * GIB);
        assert_eq!(cache_cap_bytes(Some("abc")), 10 * GIB);
        assert_eq!(cache_cap_bytes(Some("2.5")), 10 * GIB);
        assert_eq!(cache_cap_bytes(Some("1")), GIB);
        assert_eq!(cache_cap_bytes(Some(" 20 ")), 20 * GIB);
        assert_eq!(cache_cap_bytes(Some("64")), 64 * GIB);
        assert_eq!(cache_cap_bytes(Some("0")), GIB);
        assert_eq!(cache_cap_bytes(Some("65")), 64 * GIB);
        assert_eq!(cache_cap_bytes(Some("-3")), 10 * GIB);
    }

    #[test]
    fn prune_deletes_the_oldest_other_folders_until_under_the_cap() {
        let root = scratch("prune");
        let make = |name: &str, bytes: usize| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("pack-0000.vpk"), vec![0u8; bytes]).unwrap();
            // Distinct modification times, oldest first.
            std::thread::sleep(Duration::from_millis(30));
            d
        };
        let oldest = make("packs-0000000000000001", 4000);
        let older = make("packs-0000000000000002", 4000);
        let newer = make("packs-0000000000000003", 4000);
        // Older still, but the active one.
        let active = root.join("packs-aaaaaaaaaaaaaaaa");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::write(active.join("pack-0000.vpk"), vec![0u8; 4000]).unwrap();
        let filetime_old = std::time::SystemTime::now() - Duration::from_secs(3600);
        File::options()
            .write(true)
            .open(active.join("pack-0000.vpk"))
            .unwrap()
            .set_modified(filetime_old)
            .unwrap();
        // Not a pack folder: never touched.
        let legacy = root.join("blobs");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("x"), vec![0u8; 50_000]).unwrap();
        // 16,000 bytes of packs, a cap of 9,000: the two oldest others go.
        let removed = prune(&root, &active, 9000);
        assert_eq!(removed, vec![oldest.clone(), older.clone()]);
        assert!(!oldest.exists() && !older.exists());
        assert!(newer.exists() && active.exists() && legacy.exists());
        // Under the cap: nothing more.
        assert!(prune(&root, &active, 9000).is_empty());
        // A cap below the active folder alone: every other goes, never the active.
        assert_eq!(prune(&root, &active, 1), vec![newer.clone()]);
        assert!(active.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn warm_index_round_trips_its_keys() {
        let dir = scratch("warm");
        let path = dir.join(WARM_FILE);
        let stamp = [1u8; 32];
        let warm = WarmIndex::open(&path, stamp);
        assert!(!warm.has(&key(1)));
        assert!(warm.note(key(1)));
        assert!(!warm.note(key(1)), "a key noted twice");
        assert!(warm.note(key(2)));
        assert!(warm.has(&key(1)) && warm.has(&key(2)));
        warm.flush().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 * WARM_ENTRY as u64);
        drop(warm);
        let warm = WarmIndex::open(&path, stamp);
        assert_eq!(warm.stamp(), &stamp);
        assert!(warm.has(&key(1)) && warm.has(&key(2)) && !warm.has(&key(3)));
        drop(warm);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn warm_index_forgets_keys_of_another_build_stamp() {
        let dir = scratch("warm-stamp");
        let path = dir.join(WARM_FILE);
        let old = [1u8; 32];
        let new = [2u8; 32];
        let warm = WarmIndex::open(&path, old);
        warm.note(key(1));
        warm.note(key(2));
        warm.flush().unwrap();
        drop(warm);
        // A new translator build or Shader Replacement: nothing is warm.
        let warm = WarmIndex::open(&path, new);
        assert!(!warm.has(&key(1)) && !warm.has(&key(2)));
        assert_eq!(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0), 0, "stale entries kept");
        warm.note(key(3));
        warm.flush().unwrap();
        drop(warm);
        let warm = WarmIndex::open(&path, new);
        assert!(warm.has(&key(3)) && !warm.has(&key(1)));
        drop(warm);
        // And back: the old stamp's keys are gone for good.
        let warm = WarmIndex::open(&path, old);
        assert!(!warm.has(&key(1)) && !warm.has(&key(3)));
        drop(warm);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn warm_index_drops_a_torn_entry() {
        let dir = scratch("warm-torn");
        let path = dir.join(WARM_FILE);
        let stamp = [9u8; 32];
        let warm = WarmIndex::open(&path, stamp);
        warm.note(key(1));
        warm.flush().unwrap();
        drop(warm);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&key(2)[..10]).unwrap();
        drop(f);
        let warm = WarmIndex::open(&path, stamp);
        assert!(warm.has(&key(1)) && !warm.has(&key(2)));
        warm.note(key(3));
        warm.flush().unwrap();
        drop(warm);
        let warm = WarmIndex::open(&path, stamp);
        assert!(warm.has(&key(1)) && warm.has(&key(3)));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 * WARM_ENTRY as u64);
        drop(warm);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn key_table_grows_and_answers_like_a_set() {
        let mut table = KeyTable::default();
        let mut set = std::collections::HashSet::new();
        assert!(!table.contains(0) && !table.contains(5));
        for i in 0..10_000u32 {
            let k = u128::from_be_bytes(key(i % 7_000));
            assert_eq!(table.insert(k), set.insert(k), "insert {i}");
        }
        // The key 0 is held apart from the empty slots' mark.
        assert!(!table.contains(0));
        assert!(table.insert(0));
        assert!(!table.insert(0));
        assert!(table.contains(0));
        for i in 0..8_000u32 {
            let k = u128::from_be_bytes(key(i));
            assert_eq!(table.contains(k), set.contains(&k), "lookup {i}");
        }
        // Keys alike in their low bits all stay apart.
        let mut close = KeyTable::default();
        for i in 1..200u128 {
            assert!(close.insert(i << 100));
        }
        assert!((1..200u128).all(|i| close.contains(i << 100)));
        assert!(!close.contains(200u128 << 100));
    }

    #[test]
    fn sixty_thousand_warm_lookups_take_under_50_ms() {
        let dir = scratch("warm-bench");
        let warm = WarmIndex::open(&dir.join(WARM_FILE), [3u8; 32]);
        let names: Vec<String> =
            (0..60_000u32).map(|i| blake3::hash(&i.to_le_bytes()).to_hex()[..32].to_owned()).collect();
        for name in names.iter().step_by(2) {
            warm.note(key_of(name));
        }
        let mut best = Duration::MAX;
        let mut hits = 0;
        // Best of 10: the test build is unoptimised and shares the PC with
        // other builds; the threshold stays.
        for _ in 0..10 {
            let began = Instant::now();
            hits = names.iter().filter(|n| warm.has(&key_of(n))).count();
            best = best.min(began.elapsed());
        }
        assert_eq!(hits, 30_000);
        eprintln!("60,000 warm lookups: best of 10 {best:?}");
        assert!(best < Duration::from_millis(50), "60,000 warm lookups took {best:?}");
        drop(warm);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn warm_keys_never_hit_disk_before_flush_and_unbacked_keys_are_dropped_on_reopen() {
        let dir = scratch("warm-durability");
        let stamp = [7u8; 32];
        let pack_dir = dir.join("packs-test");
        let pack = PipelinePack::open(&pack_dir, SHARD_LIMIT).unwrap();
        let warm = WarmIndex::open_verified(&pack_dir.join(WARM_FILE), stamp, |k| pack.contains(k));
        for i in 0..2000u32 {
            warm.note_pair(key(i), key(i + 10_000));
        }
        // Before flush(), zero bytes reach disk so a process kill cannot leave stale keys.
        let on_disk = std::fs::metadata(pack_dir.join(WARM_FILE)).unwrap().len();
        assert_eq!(on_disk, 0, "warm index wrote {on_disk} bytes before flush");
        std::mem::forget(warm);
        drop(pack);

        let pack = PipelinePack::open(&pack_dir, SHARD_LIMIT).unwrap();
        let warm = WarmIndex::open_verified(&pack_dir.join(WARM_FILE), stamp, |k| pack.contains(k));
        let stale = (0..2000u32).filter(|&i| warm.has(&key(i))).count();
        assert_eq!(stale, 0, "{stale} warm keys survived a kill before flush");

        // Even if warm-index-v2.bin was flushed with one backed key and one unbacked key,
        // open_verified keeps only the key whose blob actually exists in the pack.
        let b = blob(1, 256);
        pack.append(key(101), &b, checksum(&b)).unwrap();
        pack.flush().unwrap();
        warm.note_pair(key(1), key(101)); // backed
        warm.note_pair(key(2), key(202)); // unbacked (blob missing from pack)
        warm.flush().unwrap();
        drop(warm);
        drop(pack);

        let pack = PipelinePack::open(&pack_dir, SHARD_LIMIT).unwrap();
        let warm = WarmIndex::open_verified(&pack_dir.join(WARM_FILE), stamp, |k| pack.contains(k));
        assert!(warm.has(&key(1)), "backed key was dropped");
        assert!(!warm.has(&key(2)), "unbacked warm key was not pruned on reopen");
        drop(warm);
        drop(pack);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
