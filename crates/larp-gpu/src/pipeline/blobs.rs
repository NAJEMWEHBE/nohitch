//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept under a name
//! that is a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
//!
//! Since v1.2.0 the blobs are records of the Pipeline Pack of the PC's
//! hardware and driver (`super::pack`, decision 0005): appended to a few
//! shard files instead of a file each, found by an in-memory index, their
//! checksum worked out by the thread that made the pipeline
//! ([`queue`]). The writer flushes the pack when its queue runs dry and
//! every few MiB, and lets a blob go from the queue only once flushed. The
//! legacy entries below are still read when the pack lacks a pipeline, so
//! a cache of an earlier version is not compiled again, and written only
//! when the pack cannot be. The lists of the title's creations, the Played
//! Set and the warm index (`warm_has_key`) are saved by a thread of their
//! own, `larp-pipeline-meta`, never by the blobs' writer.
//!
//! The host's pipeline library, which this replaced, is written whole at
//! every save: 5.35 GB with the pipelines of earlier translations in it,
//! over 79 s under Proton, and a run that ended before a save did lost all
//! it had compiled (two runs compiled the same 2,500 one after
//! the other).
//!
//! - An entry is `blobs/<first two hex digits>/<the rest>` beside the
//!   library's file: a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by one writer thread below normal priority
//!   (normal while pipelines are made in bulk with the title waiting,
//!   `make::bulk_building`), to a temporary name and renamed when
//!   complete: a file under an entry's name is always whole. The one lock
//!   shared with creation is the map of blobs still queued, held for a
//!   lookup, an insert or a removal and never over a disk call. What the
//!   queue holds when the process is killed is lost and compiled again by
//!   the next run.
//! - The writer's queue is held to a number of bytes ([`ByteGate`],
//!   [`blob_queue_limit_bytes`]: an eighth of the PC's commit headroom, 16
//!   to 256 MiB). A pipeline worker whose blob does not fit waits for room;
//!   a title thread lets its blob go (it is compiled again by the next run)
//!   rather than stall a frame.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`): vkd3d-proton's `d3d12_cached_pipeline_state_validate`.
//!   The pipeline is then created without it, the code counted, and the
//!   entry replaced.
//!   Under vkd3d-proton each such host has a folder of its own
//!   ([`vkd3d_host`]), so only a blob it finds damaged is refused there.
//! - Under vkd3d-proton a pipeline made without a library has a
//!   `VkPipelineCache` of its own, and its blob holds that cache's data and
//!   the pipeline's SPIR-V, while vkd3d-proton keeps no cache of its own
//!   ([`prepare_host`]); with its own cache a blob holds no driver data.
//! - The list of the title's creations (`created`) is appended to by the
//!   metadata flusher (at most every 20 s, from the sweep), and at the end.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use super::pack::{Key, KeyTable, PackRead, PipelinePack, SHARD_LIMIT, WARM_FILE, WarmIndex, key_of};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// The cache's folder for pipelines: the entries in `blobs/` under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The entries' folder: one of its own with the GPU capture library in
/// the process, which the host takes no other run's pipelines with
/// (`crate::pix`), and under vkd3d-proton one for each host the blobs are
/// made for ([`vkd3d_host`]).
fn entries() -> Option<&'static Path> {
    static ENTRIES: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get()?;
    Some(ENTRIES.get_or_init(|| {
        if crate::pix::capturing() {
            dir.join("blobs-pix")
        } else if let Some(host) = vkd3d_host() {
            dir.join(format!("blobs-{host}"))
        } else {
            dir.join("blobs")
        }
    }))
}

/// The legacy entries' folder to read from: with a pack, only if it was
/// there at the start (a cache made by the packs pays no stat of a file
/// per pipeline); without one, the folder the writer then fills.
fn legacy() -> Option<&'static Path> {
    static THERE: OnceLock<bool> = OnceLock::new();
    let dir = entries()?;
    if pack().is_none() {
        return Some(dir);
    }
    THERE.get_or_init(|| dir.is_dir()).then_some(dir)
}

/// The Pipeline Pack of this run's hardware and driver
/// (`packs-<`[`hw_key`]`>` in the cache's folder), opened on first use;
/// `None` without a cache folder or if it cannot be opened (the legacy
/// entries are then read and written as before).
static PACK: OnceLock<Option<PipelinePack>> = OnceLock::new();

fn pack() -> Option<&'static PipelinePack> {
    let dir = DIR.get()?;
    let pack = PACK
        .get_or_init(|| {
            let folder = format!("packs-{}", hw_key());
            match PipelinePack::open(&dir.join(&folder), SHARD_LIMIT) {
                Ok(pack) => {
                    tracing::info!(folder, pipelines = pack.len(), "pipeline packs: this hardware and driver's pack");
                    PRUNE_DUE.store(true, Relaxed);
                    Some(pack)
                }
                Err(e) => {
                    tracing::warn!(error = %e, folder, "pipeline packs: not opened, pipelines are kept in legacy entries");
                    None
                }
            }
        })
        .as_ref();
    // Once opened: the cache cap is applied by the metadata flusher.
    if PRUNE_DUE.load(Relaxed) && !PRUNE_ASKED.swap(true, Relaxed) {
        meta_kick();
    }
    pack
}

/// The pack folder's key: `pix` with the GPU capture library in the
/// process, vkd3d-proton's host under Wine ([`vkd3d_host`]), else the
/// adapter and its driver ([`adapter_key`]), or `default` when they are not
/// to be had.
fn hw_key() -> String {
    if crate::pix::capturing() {
        return "pix".to_owned();
    }
    if let Some(host) = vkd3d_host() {
        return host.to_owned();
    }
    adapter_key().unwrap_or_else(|| {
        tracing::warn!("pipeline packs: the adapter and driver are not known, the pack is `packs-default`");
        "default".to_owned()
    })
}

/// Whether this process only reads the pack (the offline status): the cache cap is not
/// applied and legacy blobs are not migrated into the pack.
static READ_ONLY: AtomicBool = AtomicBool::new(false);

/// This process only reads the pack (the offline status): the cache cap is not
/// applied, so no pack of other hardware is deleted by looking, and legacy blobs
/// are not migrated.
pub(crate) fn read_only() {
    READ_ONLY.store(true, Relaxed);
    PRUNE_ASKED.store(true, Relaxed);
}

/// Writes what the offline pre-compile has finished: waits up to `wait` for
/// the writer's queue to be on disk, then flushes the pack, the warm index and
/// the Played Set.
pub(crate) fn flush_offline(wait: Duration) {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(20));
    }
    flush_metadata();
}

/// The host device's adapter and user-mode driver version as a folder key
/// (`pack::hw_key_from`).
fn adapter_key() -> Option<String> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIDevice, IDXGIFactory4,
    };
    use windows::core::Interface;
    let device = &crate::host::host()?.device;
    // SAFETY: plain queries of the live device's adapter.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
        let desc = adapter.GetDesc().ok()?;
        let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).map_or(0, |v| v as u64);
        Some(super::pack::hw_key_from(desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision, driver))
    }
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
///
/// The entries of each such host are in a folder of their own, so a run
/// of one neither is refused the other's nor writes its own over them:
/// the interface key differs by `VKD3D_CONFIG` (`fault`,
/// `descriptor_qa_checks`) and by the extensions left to vkd3d-proton
/// (`VKD3D_DISABLE_EXTENSIONS`), the UUID by driver version. In one folder,
/// 818 compute pipelines of one run were refused the blobs an earlier run
/// of another interface key had written under their names, and compiled
/// for 5 s each at the load.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let bytes =
                unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        // FNV-1a, 64 bits.
        let hash = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), and says so.
pub(crate) fn save_created() {
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
///
/// vkd3d-proton keeps a shader cache of its own (`vkd3d-proton.cache` in
/// the working folder) and then gives the application a library of names
/// only: it enforces `global_pipeline_cache` (`device_workarounds.c`,
/// "shader_cache is used, global_pipeline_cache is enforced"), with which
/// `CreatePipelineLibrary` stores neither the SPIR-V nor the driver's
/// compiled pipeline (`d3d12_device_CreatePipelineLibrary`). Its own cache
/// on an NVIDIA card holds shader module identifiers only (2,407 entries of
/// 200 bytes in one), which answer only while the driver's cache
/// still has the pipeline; else the DXIL is converted and compiled again.
/// Measured offline under Proton on the RTX 5090 with the driver's cache
/// off, 11 compute pipelines, made by one process and loaded by the next:
/// as before, a library of 1,816 bytes and every load as slow as a compile
/// (1.7-2.6 s for the 300 KB programs); with this option, 4.2 MB and each
/// load 1-23 ms. A pipeline made without a library then has a
/// `VkPipelineCache` of its own, and its cached blob holds that cache's
/// data and the pipeline's SPIR-V (`vkd3d_serialize_pipeline_state`).
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    if config.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return;
    }
    let config = if config.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{config},{APP_CACHE}") };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64, #[allow(dead_code)] larp_tracy::Zone);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = larp_tracy::Zone::at(match what {
        "load" => larp_tracy::location!("pipeline: load"),
        _ => larp_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

/// A pipeline's name on disk: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name`], 32 hex
/// digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
    /// The title pipeline's `Pending::key` currently being built on this thread, so
    /// [`pipeline`] / the writer thread records a warm-index entry ONLY when the blob is
    /// confirmed persisted on disk.
    static PENDING_KEY: std::cell::Cell<Option<Key>> = const { std::cell::Cell::new(None) };
    /// Serialized blob length of the last pipeline loaded or compiled on this thread,
    /// used by `make.rs` to account for exact bytes released by the commit safety valve.
    static LAST_BLOB_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Cache lookup / compile outcome of the most recent [`pipeline`] call on this thread,
    /// used by `make.rs` to classify slow title-thread `PipelineMake` calls.
    static LAST_BLOB_OUTCOME: std::cell::Cell<BlobOutcome> = const { std::cell::Cell::new(BlobOutcome::None) };
}

/// Outcome of the most recent [`pipeline`] cache lookup or compile on the current thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlobOutcome {
    None,
    Pack,
    Legacy,
    Queued,
    CompiledAbsent,
    CompiledRefused,
    CompiledDamaged,
}

impl BlobOutcome {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pack => "pack",
            Self::Legacy => "legacy",
            Self::Queued => "queued",
            Self::CompiledAbsent => "compiled_absent",
            Self::CompiledRefused => "compiled_refused",
            Self::CompiledDamaged => "compiled_damaged",
        }
    }
}

fn outcome_from_source(source: BlobSource) -> BlobOutcome {
    match source {
        BlobSource::Pack => BlobOutcome::Pack,
        BlobSource::Legacy => BlobOutcome::Legacy,
        BlobSource::Queued => BlobOutcome::Queued,
    }
}

fn outcome_from_need_compile(refused: bool, damaged: bool, absent: bool) -> BlobOutcome {
    if refused {
        BlobOutcome::CompiledRefused
    } else if damaged {
        BlobOutcome::CompiledDamaged
    } else if absent {
        BlobOutcome::CompiledAbsent
    } else {
        BlobOutcome::None
    }
}

/// Clears the per-thread blob byte count and outcome before a timed `make_here` call.
pub(crate) fn reset_last_blob_info() {
    LAST_BLOB_BYTES.set(0);
    LAST_BLOB_OUTCOME.set(BlobOutcome::None);
}

/// Returns the cached blob byte length of the most recent [`pipeline`] call on this thread.
pub(crate) fn last_blob_bytes() -> u64 {
    LAST_BLOB_BYTES.get()
}

/// Returns the cache lookup / compile outcome of the most recent [`pipeline`] call on this thread.
pub(crate) fn last_blob_outcome() -> BlobOutcome {
    LAST_BLOB_OUTCOME.get()
}

/// Runs `f` with `pending_key` bound as the active title pipeline key on this thread.
pub(crate) fn with_pending_key<T>(pending_key: &str, f: impl FnOnce() -> T) -> T {
    let prev = PENDING_KEY.replace(Some(key_of(pending_key)));
    struct Reset(Option<Key>);
    impl Drop for Reset {
        fn drop(&mut self) {
            PENDING_KEY.set(self.0);
        }
    }
    let _reset = Reset(prev);
    f()
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// graphics or mesh pipeline [`pipeline`] is asked for on this thread
/// meanwhile is not created if its entry is on disk or queued for the
/// writer ([`on_disk`]); `make` then sees the creation fail, and says
/// nothing of it ([`passed_over`]). For a pipeline made at the menu for
/// its blob alone (`super::make`): at a start after the first, every one.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    WARMING.set((warming, false));
    let made = make();
    let (_, passed) = WARMING.replace((false, false));
    (made, passed)
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

/// Whether the entry named `name` is queued for the writer, in the pack, or
/// a legacy entry at its full header's length (a damaged one is found when
/// it is read).
fn on_disk(name: &str) -> bool {
    if QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.contains_key(name)) {
        return true;
    }
    on_disk_in(pack(), legacy(), name)
}

/// Where a cached blob returned by [`read`] / [`read_in`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlobSource {
    /// Still queued in memory waiting for the writer thread to flush to the pack.
    Queued,
    /// Already stored in the active hardware-keyed Pipeline Pack.
    Pack,
    /// Read from a legacy `blobs/<2>/<30>` file written by an earlier build.
    Legacy,
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob, and where it was read from.
    Blob(Arc<[u8]>, BlobSource),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, in the pack, or a
/// legacy entry.
fn read(name: &str) -> Found {
    if let Some(blob) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|q| q.get(name)) {
        return Found::Blob(blob.clone(), BlobSource::Queued);
    }
    let (pack, legacy) = (pack(), legacy());
    if pack.is_none() && legacy.is_none() {
        return Found::Absent;
    }
    let _zone = larp_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let found = read_in(pack, legacy, name);
    COUNTS.read.add(began.elapsed());
    found
}

/// Whether the entry named `name` is in `pack` (flushed), or else at its
/// full header's length among the `legacy` entries.
fn on_disk_in(pack: Option<&PipelinePack>, legacy: Option<&Path>, name: &str) -> bool {
    pack.is_some_and(|p| p.contains(&key_of(name)))
        || legacy.is_some_and(|dir| std::fs::metadata(path_of(dir, name)).is_ok_and(|m| m.len() > HEADER as u64))
}

/// The entry named `name`: in `pack`, else among the `legacy` entries a
/// run before the packs wrote. A damaged pack record is damaged (its
/// pipeline is made again and a new record appended), not looked for
/// among the legacy entries.
fn read_in(pack: Option<&PipelinePack>, legacy: Option<&Path>, name: &str) -> Found {
    if let Some(pack) = pack {
        match pack.read(&key_of(name)) {
            PackRead::Blob(blob) => return Found::Blob(blob, BlobSource::Pack),
            PackRead::Damaged => return Found::Damaged,
            PackRead::Absent => {}
        }
    }
    let Some(dir) = legacy else { return Found::Absent };
    match std::fs::read(path_of(dir, name)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::Damaged,
        Ok(bytes) => {
            let whole = bytes.len() >= HEADER
                && &bytes[..8] == TAG
                && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
                && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
            if whole { Found::Blob(Arc::from(&bytes[HEADER..]), BlobSource::Legacy) } else { Found::Damaged }
        }
    }
}

/// What [`store`] did with an entry.
#[derive(Debug, PartialEq, Eq)]
enum Stored {
    /// Appended to the pack's writer: the record's bytes. Found once the
    /// pack is flushed.
    Appended(u64),
    /// The pack has it already.
    Skipped,
    /// Written as a legacy entry (no pack, or the pack's writer failed).
    Legacy,
    /// A legacy entry of the name is there already.
    LegacyThere,
    Failed,
}

/// Stores the entry named `name` (the writer's thread): appended to `pack`
/// unless it has one already (or over it, `replace`: the one there was
/// refused or damaged), with the `checksum` its maker worked out. Without
/// a pack, or if its writer fails, as a legacy entry in `legacy`.
fn store(
    pack: Option<&PipelinePack>,
    legacy: Option<&Path>,
    name: &str,
    blob: &[u8],
    checksum: u64,
    replace: bool,
) -> Stored {
    if let Some(pack) = pack {
        let key = key_of(name);
        if !replace && pack.contains(&key) {
            return Stored::Skipped;
        }
        match pack.append(key, blob, checksum) {
            Ok(bytes) => return Stored::Appended(bytes),
            Err(e) => {
                if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                    tracing::warn!(error = %e, "pipeline packs: a record was not written, the run goes on in legacy entries");
                }
            }
        }
    }
    let Some(dir) = legacy else { return Stored::Failed };
    match write_legacy(dir, name, blob, replace) {
        Ok(true) => Stored::Legacy,
        Ok(false) => Stored::LegacyThere,
        Err(e) => {
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: an entry was not written");
            }
            Stored::Failed
        }
    }
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    /// The most bytes queued and being written at once; blobs a title
    /// thread let go for want of room; times a worker waited for room.
    queue_bytes_peak: AtomicU64,
    dropped: AtomicU64,
    waited: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    queue_bytes_peak: AtomicU64::new(0),
    dropped: AtomicU64::new(0),
    waited: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// Total bytes of graphics and mesh pipeline blobs loaded from cache in this run
/// (real measured size of hydrated graphics/mesh PSOs).
pub(crate) fn loaded_graphics_blob_bytes() -> u64 {
    COUNTS.blob_bytes[1].load(Relaxed) + COUNTS.blob_bytes[2].load(Relaxed)
}

/// Blobs handed to the writer and not on disk yet, by name: a second
/// pipeline of the same name meanwhile is given this one.
static QUEUED: Mutex<Option<HashMap<String, Arc<[u8]>>>> = Mutex::new(None);

/// Verified legacy blobs queued once for migration into the active Pipeline Pack.
static MIGRATED: AtomicU64 = AtomicU64::new(0);

/// Whether a verified cached blob loaded from `source` should be copied once into
/// the active Pipeline Pack (legacy files are kept untouched and never deleted).
fn should_migrate_legacy_blob(source: BlobSource, has_pack: bool, read_only: bool) -> bool {
    source == BlobSource::Legacy && has_pack && !read_only
}

/// Outcome of attempting to construct a host pipeline from an on-disk cached blob.
enum CachedLoad<T, E> {
    Loaded(T, Arc<[u8]>, BlobSource),
    /// Cached blob was absent, damaged, or refused by the host (`replace` indicates whether
    /// an existing on-disk entry should be overwritten after full compile).
    NeedCompile {
        reason: String,
        replace: bool,
        absent: bool,
        damaged: bool,
        refused: Option<E>,
    },
}

/// Attempts to create a host pipeline from `found` via `create_from_blob` (`create(Some(&blob))`).
/// When a valid cached blob is present and accepted by the host, returns `CachedLoad::Loaded`
/// directly so the caller never invokes a full compile (`create(None)`).
fn try_load_cached_blob<T, E: std::fmt::Display>(
    found: Found,
    mut create_from_blob: impl FnMut(&[u8]) -> Result<T, E>,
) -> CachedLoad<T, E> {
    match found {
        Found::Blob(blob, source) => match create_from_blob(&blob) {
            Ok(pso) => CachedLoad::Loaded(pso, blob, source),
            Err(e) => CachedLoad::NeedCompile {
                reason: format!("its blob refused: {e}"),
                replace: true,
                absent: false,
                damaged: false,
                refused: Some(e),
            },
        },
        Found::Absent => CachedLoad::NeedCompile {
            reason: "no blob".to_owned(),
            replace: false,
            absent: true,
            damaged: false,
            refused: None,
        },
        Found::Damaged => CachedLoad::NeedCompile {
            reason: "its blob damaged".to_owned(),
            replace: true,
            absent: false,
            damaged: true,
            refused: None,
        },
    }
}

/// Whether a pipeline created from a cached blob on disk should record its
/// `(pending_key, blob_key)` pair in `WarmIndex`: true for every pipeline kind
/// (graphics, mesh, and compute) whenever the backing blob is persisted on disk.
fn should_note_warm_on_cached_load(on_disk: bool) -> bool {
    on_disk
}

/// Whether a completed non-`Appended` writer [`Stored`] result already has its blob
/// persisted on disk and should immediately record `(pending_key, blob_key)` in `WarmIndex`.
/// (`Stored::Appended` is noted by `settle()` strictly after `pack.flush()`.)
fn should_note_warm_on_store(stored: Stored) -> bool {
    matches!(stored, Stored::Legacy | Stored::Skipped | Stored::LegacyThere)
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case.
pub(crate) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    LAST_BLOB_BYTES.set(0);
    LAST_BLOB_OUTCOME.set(BlobOutcome::None);
    if WARMING.get().0 && on_disk(name) {
        // Only note warm immediately if the blob is already persisted on disk (not merely
        // queued); queued entries will be noted by `settle()` once the pack flushes.
        if let Some(pending_key) = PENDING_KEY.get()
            && on_disk_in(pack(), legacy(), name)
        {
            note_warm_pair(pending_key, key_of(name), crate::shader_cache::build_stamp());
        }
        WARMING.set((true, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let mut load_elapsed = Duration::ZERO;
    let (found, replace) = match try_load_cached_blob(read(name), |blob| {
        let created = Instant::now();
        let _call = call("load", name);
        let made = create(Some(blob));
        load_elapsed = created.elapsed();
        made
    }) {
        CachedLoad::Loaded(pso, blob, source) => {
            let blob_len = blob.len() as u64;
            LAST_BLOB_BYTES.set(blob_len);
            LAST_BLOB_OUTCOME.set(outcome_from_source(source));
            COUNTS.with_blob[kind].add(load_elapsed);
            COUNTS.blob_bytes[kind].fetch_add(blob_len, Relaxed);
            LOADED.fetch_add(1, Relaxed);
            // Any pipeline (graphics, mesh, or compute) created from a persisted blob
            // records its `(pending_key, blob_key)` in `WarmIndex` so future warm starts
            // never re-classify already-packed Played pipelines as cold essentials.
            if should_note_warm_on_cached_load(on_disk_in(pack(), legacy(), name))
                && let Some(pending_key) = PENDING_KEY.get()
            {
                note_warm_pair(pending_key, key_of(name), crate::shader_cache::build_stamp());
            }
            // Migrate a verified legacy blob once into the active Pipeline Pack so future
            // runs read sequentially from the pack instead of opening individual legacy files.
            // `store()` skips duplicates if already packed, and legacy files are never deleted.
            if should_migrate_legacy_blob(source, pack().is_some(), READ_ONLY.load(Relaxed)) {
                if MIGRATED.fetch_add(1, Relaxed) == 0 {
                    tracing::info!(
                        "pipeline packs: migrating verified legacy blobs into the active pack once (legacy files kept)"
                    );
                }
                let warm_target = PENDING_KEY.get().map(|pk| (pk, *crate::shader_cache::build_stamp()));
                queue(name, blob, false, warm_target);
            }
            crate::host::trail(|| {
                format!(
                    "pipeline blobs: created {} from its blob in {:.1} ms",
                    label_now(),
                    began.elapsed().as_secs_f64() * 1e3
                )
            });
            return Ok(pso);
        }
        CachedLoad::NeedCompile { reason, replace, absent, damaged, refused } => {
            LAST_BLOB_OUTCOME.set(outcome_from_need_compile(refused.is_some(), damaged, absent));
            if absent {
                COUNTS.absent.fetch_add(1, Relaxed);
            }
            if damaged {
                COUNTS.damaged.fetch_add(1, Relaxed);
            }
            if let Some(e) = refused {
                let first = {
                    let mut refused_map = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                    let first = refused_map.is_empty();
                    *refused_map.entry(e.code().0).or_default() += 1;
                    first
                };
                if first {
                    tracing::warn!(
                        error = %e,
                        "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                         build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                         counts line has them by code"
                    );
                }
            }
            (reason, replace)
        }
    };
    let created = Instant::now();
    let pso = {
        let _call = call("make", name);
        create(None)?
    };
    COUNTS.without[kind].add(created.elapsed());
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    if DIR.get().is_none() {
        return Ok(pso);
    }
    let asked = Instant::now();
    let getting = larp_tracy::zone!("pipeline blob: get from the host");
    // SAFETY: a live pipeline; the blob is copied out before it is let go.
    let blob = unsafe { pso.GetCachedBlob() }.map(|blob| {
        // SAFETY: the blob's own bytes, alive until it is released.
        let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        Arc::<[u8]>::from(bytes)
    });
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => {
            LAST_BLOB_BYTES.set(blob.len() as u64);
            // Compute pipelines too: the title still makes each at every start
            // (`make::can_pre_skip_warm`), but the offline pre-compile and its
            // status count the ones whose blob is on disk by the warm index.
            let warm_target = PENDING_KEY.get().map(|pk| (pk, *crate::shader_cache::build_stamp()));
            queue(name, blob, replace, warm_target);
        }
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(pso)
}

/// An entry for the writer: written unless one is there already, or over
/// it (`replace`: the one there was refused or damaged).
struct Entry {
    name: String,
    blob: Arc<[u8]>,
    replace: bool,
    /// The blob's checksum (`pack::checksum`), worked out by the thread
    /// that made the pipeline so the writer does no hashing.
    checksum: u64,
    /// `(pending_key, build_stamp)` to record in `WarmIndex` ONLY after the blob is
    /// flushed to disk (never if dropped, failed, or killed before pack flush).
    warm_target: Option<(Key, [u8; 32])>,
}

/// What the writer takes next from a [`ByteGate`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next<T> {
    /// The list of the title's creations, and the counts' line after it:
    /// taken before any queued entry.
    Created,
    /// An entry, and the bytes it holds (given back with [`ByteGate::done`]).
    Entry(T, u64),
}

/// The writer's queue, held to a number of bytes: those queued and those
/// being written. A producer whose item does not fit waits for room or
/// gives the item back ([`ByteGate::push`]). An item larger than the limit
/// goes in when nothing else is queued or being written, so no item waits
/// forever. A save of the list of the title's creations, asked for any
/// number of times, is taken once, before any queued item.
pub(crate) struct ByteGate<T> {
    state: Mutex<GateState<T>>,
    /// The writer waits here for work, producers for room.
    work: Condvar,
    room: Condvar,
}

struct GateState<T> {
    queue: VecDeque<(T, u64)>,
    /// Bytes queued and being written.
    bytes: u64,
    created: bool,
    /// Producers waiting for room (tests: a waiter is known to wait).
    #[cfg(test)]
    waiting: usize,
}

impl<T> ByteGate<T> {
    pub(crate) const fn new() -> ByteGate<T> {
        ByteGate {
            state: Mutex::new(GateState {
                queue: VecDeque::new(),
                bytes: 0,
                created: false,
                #[cfg(test)]
                waiting: 0,
            }),
            work: Condvar::new(),
            room: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Producers waiting for room now.
    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.lock().waiting
    }

    /// Queues `item` of `bytes` when it fits under `limit` with what is
    /// queued and being written (or nothing is). Else, with `may_wait`, waits
    /// for room; without, gives `item` back. `Ok(waited)` when queued.
    pub(crate) fn push(&self, item: T, bytes: u64, limit: u64, may_wait: bool) -> Result<bool, T> {
        let mut s = self.lock();
        let mut waited = false;
        while s.bytes != 0 && s.bytes.saturating_add(bytes) > limit {
            if !may_wait {
                return Err(item);
            }
            waited = true;
            #[cfg(test)]
            {
                s.waiting += 1;
            }
            s = self.room.wait(s).unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            {
                s.waiting -= 1;
            }
        }
        s.bytes += bytes;
        s.queue.push_back((item, bytes));
        self.work.notify_one();
        Ok(waited)
    }

    /// Asks for a save of the list of the title's creations.
    pub(crate) fn ask_created(&self) {
        self.lock().created = true;
        self.work.notify_one();
    }

    /// The writer's next job, waiting for one.
    pub(crate) fn next(&self) -> Next<T> {
        let mut s = self.lock();
        loop {
            if let Some(next) = Self::take(&mut s) {
                return next;
            }
            s = self.work.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The writer's next job if there is one now.
    pub(crate) fn try_next(&self) -> Option<Next<T>> {
        Self::take(&mut self.lock())
    }

    fn take(s: &mut GateState<T>) -> Option<Next<T>> {
        if std::mem::take(&mut s.created) {
            return Some(Next::Created);
        }
        s.queue.pop_front().map(|(item, bytes)| Next::Entry(item, bytes))
    }

    /// An entry of `bytes` is written: its room is free again.
    pub(crate) fn done(&self, bytes: u64) {
        let mut s = self.lock();
        s.bytes = s.bytes.saturating_sub(bytes);
        self.room.notify_all();
    }

    /// Bytes queued and being written now.
    pub(crate) fn bytes(&self) -> u64 {
        self.lock().bytes
    }
}

/// The most bytes the writer's queue holds with `avail_commit_bytes` of
/// commit headroom: an eighth of it, at most 256 MiB, at least 16 MiB.
pub(crate) fn blob_queue_limit_bytes(avail_commit_bytes: u64) -> u64 {
    const LEAST: u64 = 16 << 20;
    const MOST: u64 = 256 << 20;
    (avail_commit_bytes / 8).clamp(LEAST, MOST)
}

/// The writer's priority: normal while pipelines are made in bulk with the
/// title waiting for them (its menu, its render phases: the writer keeps up
/// with 15 to 24 workers), below normal in play.
fn writer_priority(bulk: bool) -> windows::Win32::System::Threading::THREAD_PRIORITY {
    use windows::Win32::System::Threading::{THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
    if bulk { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL }
}

/// The writer's queue.
static GATE: ByteGate<Entry> = ByteGate::new();

/// Hands `blob` to the writer. A pipeline worker waits for room in its
/// queue; any other thread (a title thread making a pipeline it waits for)
/// lets the blob go when there is none, counted, rather than stall.
fn queue(name: &str, blob: Arc<[u8]>, replace: bool, warm_target: Option<(Key, [u8; 32])>) {
    if !writer() {
        return;
    }
    // On this thread, before the queue: the writer only copies bytes.
    let checksum = super::pack::checksum(&blob);
    let before = mark_queued(&mut QUEUED.lock().unwrap_or_else(|e| e.into_inner()), name, &blob);
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    let bytes = blob.len() as u64;
    let limit = blob_queue_limit_bytes(super::make::available_commit_bytes().unwrap_or(u64::MAX));
    match GATE.push(
        Entry { name: name.to_owned(), blob, replace, checksum, warm_target },
        bytes,
        limit,
        super::make::on_worker(),
    ) {
        Ok(waited) => {
            if waited {
                COUNTS.waited.fetch_add(1, Relaxed);
            }
            COUNTS.queue_bytes_peak.fetch_max(GATE.bytes(), Relaxed);
        }
        Err(Entry { blob, .. }) => {
            unmark_refused(&mut QUEUED.lock().unwrap_or_else(|e| e.into_inner()), name, &blob, before);
            COUNTS.queue.fetch_sub(1, Relaxed);
            if COUNTS.dropped.fetch_add(1, Relaxed) == 0 {
                tracing::debug!(
                    limit_mb = limit >> 20,
                    "pipeline blobs: the writer's queue is full, a blob made on a title thread is not kept (the next \
                     run compiles it again)"
                );
            }
        }
    }
}

/// Lists `blob` under `name` among those queued for the writer ([`QUEUED`]),
/// for [`read`] and [`on_disk`] to find; what was listed under `name` before
/// (a blob of the same name a worker queued, still in the writer's queue).
fn mark_queued(
    queued: &mut Option<HashMap<String, Arc<[u8]>>>,
    name: &str,
    blob: &Arc<[u8]>,
) -> Option<Arc<[u8]>> {
    queued.get_or_insert_with(HashMap::new).insert(name.to_owned(), blob.clone())
}

/// Undoes [`mark_queued`] for a `blob` the writer's queue refused (a title
/// thread's, the queue full): `name` leaves the list only if that call put
/// it there. A blob listed before (`before`, a worker's still in the
/// writer's queue) is listed again, so its pipeline is found queued until it
/// is written; and a listing made since by another thread is left as it is.
fn unmark_refused(
    queued: &mut Option<HashMap<String, Arc<[u8]>>>,
    name: &str,
    blob: &Arc<[u8]>,
    before: Option<Arc<[u8]>>,
) {
    let Some(queued) = queued.as_mut() else { return };
    if !queued.get(name).is_some_and(|listed| Arc::ptr_eq(listed, blob)) {
        return;
    }
    match before {
        Some(before) => {
            queued.insert(name.to_owned(), before);
        }
        None => {
            queued.remove(name);
        }
    }
}

/// The entry named `name` is no longer in the queue.
fn forget(name: &str) {
    if let Some(queued) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        queued.remove(name);
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
}

/// Starts the writer on first use; whether it runs.
fn writer() -> bool {
    static WRITER: OnceLock<bool> = OnceLock::new();
    *WRITER.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("larp-pipeline-blobs".into()).spawn(|| {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            // Below the title's threads and ours that it waits for, but at
            // normal while the title waits for pipelines made in bulk.
            let mut bulk = None;
            // Appended to the pack and not yet flushed: still found in the
            // queue ([`QUEUED`]) until they are.
            let mut unflushed: Vec<(String, u64, Option<(Key, [u8; 32])>)> = Vec::new();
            let mut unflushed_bytes = 0;
            loop {
                let now = super::make::bulk_building();
                if bulk != Some(now) {
                    bulk = Some(now);
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), writer_priority(now));
                    }
                }
                // Flushed whenever the queue runs dry, and every few MiB.
                let next = match GATE.try_next() {
                    Some(next) => next,
                    None => {
                        settle(&mut unflushed);
                        unflushed_bytes = 0;
                        GATE.next()
                    }
                };
                match next {
                    Next::Entry(Entry { name, blob, replace, checksum, warm_target }, bytes) => {
                        let _zone = larp_tracy::zone!("pipeline blob: write");
                        let began = Instant::now();
                        let stored = store(pack(), entries(), &name, &blob, checksum, replace);
                        COUNTS.write.add(began.elapsed());
                        drop(blob);
                        match stored {
                            Stored::Appended(record) => {
                                COUNTS.written.fetch_add(1, Relaxed);
                                COUNTS.written_bytes.fetch_add(record, Relaxed);
                                unflushed.push((name, bytes, warm_target));
                                unflushed_bytes += record;
                                if unflushed_bytes >= FLUSH_AT {
                                    settle(&mut unflushed);
                                    unflushed_bytes = 0;
                                }
                            }
                            other => {
                                if other == Stored::Legacy {
                                    COUNTS.written.fetch_add(1, Relaxed);
                                    COUNTS.written_bytes.fetch_add((HEADER as u64) + bytes, Relaxed);
                                }
                                if should_note_warm_on_store(other)
                                    && let Some((pk, stamp)) = warm_target
                                {
                                    note_warm_pair(pk, key_of(&name), &stamp);
                                }
                                forget(&name);
                                GATE.done(bytes);
                            }
                        }
                    }
                    // The lists are the metadata flusher's: never a blob's wait.
                    Next::Created => meta_kick(),
                }
            }
        });
        match spawned {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "pipeline blobs: no thread to write them, pipelines are not kept");
                false
            }
        }
    })
}

/// The bytes appended to the pack between flushes at most, while the
/// writer's queue does not run dry.
const FLUSH_AT: u64 = 4 << 20;

/// Flushes the pack, so the records appended are found in it, records their warm
/// entries ONLY if the pack flush succeeded, and then releases them from the queue.
fn settle(unflushed: &mut Vec<(String, u64, Option<(Key, [u8; 32])>)>) {
    if unflushed.is_empty() {
        return;
    }
    let flushed_ok = match pack().map(PipelinePack::flush) {
        Some(Ok(_)) => true,
        Some(Err(e)) => {
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline packs: records were not written, they are compiled again by the next run");
            }
            false
        }
        None => false,
    };
    for (name, bytes, warm_target) in unflushed.drain(..) {
        if flushed_ok && let Some((pk, stamp)) = warm_target {
            note_warm_pair(pk, key_of(&name), &stamp);
        }
        forget(&name);
        GATE.done(bytes);
    }
}

/// Writes the legacy entry named `name` in `dir`: to a temporary name
/// beside it, renamed over it when whole. `Ok(false)` when one is there and
/// not to be replaced.
fn write_legacy(dir: &Path, name: &str, blob: &[u8], replace: bool) -> std::io::Result<bool> {
    let path = path_of(dir, name);
    if !replace && path.is_file() {
        return Ok(false);
    }
    let tmp = path.with_extension("tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&header(blob))?;
            file.write_all(blob)
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| true)
}

/// The metadata flusher's wake-ups: a save of the lists asked for any
/// number of times is one save.
static META: ByteGate<()> = ByteGate::new();

/// The cache cap is to be applied: once, after the pack is opened; and
/// whether the metadata flusher was woken for it.
static PRUNE_DUE: AtomicBool = AtomicBool::new(false);
static PRUNE_ASKED: AtomicBool = AtomicBool::new(false);

/// Wakes the metadata flusher ([`meta_thread`]), started on first use.
fn meta_kick() {
    if meta_thread() {
        META.ask_created();
    }
}

/// Starts the metadata flusher, `larp-pipeline-meta`, on first use;
/// whether it runs. It saves the lists of the title's creations
/// (`super::created::save`), the Played Set and the warm index, and applies
/// the cache cap: on a thread of its own, below normal priority, so that
/// none of it waits behind a blob or holds one up.
fn meta_thread() -> bool {
    static META_THREAD: OnceLock<bool> = OnceLock::new();
    *META_THREAD.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("larp-pipeline-meta".into()).spawn(|| {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: a plain call on our own thread.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            loop {
                if let Next::Created = META.next() {
                    meta_flush();
                }
            }
        });
        match spawned {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "pipeline lists: no thread to save them, they are saved at the end");
                false
            }
        }
    })
}

/// One round of the metadata flusher.
fn meta_flush() {
    // Once the pack is open (the flag is left set until then).
    if let (Some(dir), Some(Some(pack))) = (DIR.get(), PACK.get())
        && PRUNE_DUE.swap(false, Relaxed)
    {
        let cap = super::pack::cache_cap_bytes(std::env::var("LARP_PIPELINE_CACHE_CAP_GB").ok().as_deref());
        let removed = super::pack::prune(dir, pack.dir(), cap);
        if !removed.is_empty() {
            tracing::info!(
                folders = removed.len(),
                cap_gb = cap >> 30,
                "pipeline packs: packs of other hardware or drivers deleted, oldest first, under the cache cap"
            );
        }
    }
    save_created();
    flush_metadata();
    say("a save of the list");
}

/// Flushes the pack's appended records, then writes the warm index's
/// buffered keys and, if it changed, the Played Set. On the calling thread:
/// the metadata flusher, and the end. A key is noted warm only after its
/// blob is confirmed flushed to the pack (or legacy file), and `WarmIndex::flush`
/// runs strictly after `pack.flush()` so warm keys never outpace persisted blobs.
pub(crate) fn flush_metadata() {
    // `PACK.get()`, not `pack()`: the end never opens a pack.
    if let Some(Some(pack)) = PACK.get()
        && let Err(e) = pack.flush()
    {
        tracing::warn!(error = %e, "pipeline packs: records were not written, they are compiled again by the next run");
    }
    let warm = WARM.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(Err(e)) = warm.map(|w| w.flush()) {
        tracing::warn!(error = %e, "warm index: not written, its keys are found again by the next run");
    }
    if let Some(dir) = DIR.get() {
        super::played::save_if_dirty(dir);
    }
}

/// The warm index of this run's build stamp: in the pack's folder, opened
/// on first use and again if the stamp changes.
static WARM: RwLock<Option<Arc<WarmIndex>>> = RwLock::new(None);

/// Keys noted warm since the start, for [`save_soon`].
static WARM_NOTED: AtomicU64 = AtomicU64::new(0);

/// Scans the 256 `blobs/<xx>/` legacy subdirectories once with `read_dir` instead of
/// issuing tens of thousands of per-key `std::fs::metadata` syscalls at startup.
/// On Windows, `DirEntry::metadata()` reads `WIN32_FIND_DATAW` directly from the
/// directory enumeration buffer (zero extra stat syscalls) while preserving exact
/// verification (`is_file() && len() > HEADER as u64`, exact 32-hex key, ignoring `.tmp`).
fn scan_legacy_keys(dir: &Path) -> KeyTable {
    let mut keys = KeyTable::default();
    let Ok(buckets) = std::fs::read_dir(dir) else {
        return keys;
    };
    let mut hex = String::with_capacity(32);
    for bucket in buckets.flatten() {
        let bucket_name = bucket.file_name();
        let Some(prefix) = bucket_name.to_str() else { continue };
        if prefix.len() != 2 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(bucket.path()) else { continue };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(rest) = file_name.to_str() else { continue };
            if rest.len() != 30 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            if !entry.metadata().is_ok_and(|m| m.is_file() && m.len() > HEADER as u64) {
                continue;
            }
            hex.clear();
            hex.push_str(prefix);
            hex.push_str(rest);
            let key = key_of(&hex);
            keys.insert(u128::from_be_bytes(key));
        }
    }
    keys
}

fn warm(stamp: &[u8; 32]) -> Option<Arc<WarmIndex>> {
    if let Some(warm) = WARM.read().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|w| w.stamp() == stamp) {
        return Some(warm.clone());
    }
    let pack = pack()?;
    let mut slot = WARM.write().unwrap_or_else(|e| e.into_inner());
    if let Some(warm) = slot.as_ref() {
        if warm.stamp() == stamp {
            return Some(warm.clone());
        }
        let _ = warm.flush();
    }
    let legacy_dir = legacy();
    let legacy_keys: std::cell::OnceCell<KeyTable> = std::cell::OnceCell::new();
    let warm = Arc::new(WarmIndex::open_verified(&pack.dir().join(WARM_FILE), *stamp, |blob_key| {
        pack.contains(blob_key)
            || legacy_dir.is_some_and(|dir| {
                legacy_keys
                    .get_or_init(|| scan_legacy_keys(dir))
                    .contains(u128::from_be_bytes(*blob_key))
            })
    }));
    *slot = Some(warm.clone());
    Some(warm)
}

/// Whether the title pipeline with `pending_key` (`make::key_of`) has its
/// blob confirmed on disk under `build_stamp` (the translator's build, every Shader
/// Replacement, and `pipeline/host.rs`): a warm start then passes it over without a
/// Commit Budget slot, a shader decoded or a root signature made.
pub(crate) fn warm_has_key(pending_key: &str, build_stamp: &[u8; 32]) -> bool {
    let key = key_of(pending_key);
    if let Some(warm) = WARM.read().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|w| w.stamp() == build_stamp) {
        return warm.has(&key);
    }
    warm(build_stamp).is_some_and(|w| w.has(&key))
}

/// Notes `(pending_key, blob_key)` warm under `build_stamp` after its blob is confirmed
/// persisted on disk; flushed to `warm-index-v2.bin` strictly after `pack.flush()`.
fn note_warm_pair(pending_key: Key, blob_key: Key, build_stamp: &[u8; 32]) {
    if warm(build_stamp).is_some_and(|w| w.note_pair(pending_key, blob_key)) {
        WARM_NOTED.fetch_add(1, Relaxed);
    }
}

/// Called once a second by the host's sweep: at most every 20 s, when the
/// title created pipelines the list lacks, entries were written, keys were
/// noted warm or played since the last time, the metadata flusher saves
/// the lists and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    static NOTED: AtomicU64 = AtomicU64::new(0);
    // Nothing is kept without a cache folder: no save to wake for.
    if DIR.get().is_none() {
        return;
    }
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    let noted = WARM_NOTED.load(Relaxed);
    if !super::created::waiting()
        && !super::played::dirty()
        && WRITTEN.load(Relaxed) == written
        && NOTED.load(Relaxed) == noted
    {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    NOTED.store(noted, Relaxed);
    meta_kick();
}

/// At the end (`end_title`): waits up to 2 s for the writer's queue to be
/// written (the pack flushed), writes the warm index and the Played Set,
/// then says the counts. The lists of the title's creations are saved
/// next, on this thread (`save_created`).
pub(crate) fn end() {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    flush_metadata();
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS.iter().zip(timed).map(|(kind, t)| format!("{kind} {}", t.text())).collect::<Vec<_>>().join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        migrated_from_legacy = MIGRATED.load(Relaxed),
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        queue_peak_mb = format_args!("{:.1}", COUNTS.queue_bytes_peak.load(Relaxed) as f64 / 1e6),
        not_kept_queue_full = COUNTS.dropped.load(Relaxed),
        workers_waited_for_room = COUNTS.waited.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn blob_queue_limit_follows_commit_headroom() {
        // An eighth of the headroom...
        assert_eq!(blob_queue_limit_bytes(512 * MIB), 64 * MIB);
        assert_eq!(blob_queue_limit_bytes(GIB), 128 * MIB);
        // ...at most 256 MiB...
        assert_eq!(blob_queue_limit_bytes(2 * GIB), 256 * MIB);
        assert_eq!(blob_queue_limit_bytes(32 * GIB), 256 * MIB);
        assert_eq!(blob_queue_limit_bytes(u64::MAX), 256 * MIB);
        // ...at least 16 MiB.
        assert_eq!(blob_queue_limit_bytes(100 * MIB), 16 * MIB);
        assert_eq!(blob_queue_limit_bytes(0), 16 * MIB);
    }

    #[test]
    fn byte_gate_queues_in_order_and_frees_room() {
        let gate = ByteGate::<u32>::new();
        assert_eq!(gate.push(1, 40, 100, false), Ok(false));
        assert_eq!(gate.push(2, 60, 100, false), Ok(false));
        assert_eq!(gate.bytes(), 100);
        // Full: a title thread gets its item back.
        assert_eq!(gate.push(3, 1, 100, false), Err(3));
        assert_eq!(gate.try_next(), Some(Next::Entry(1, 40)));
        // Taken but not written yet: still counted.
        assert_eq!(gate.push(3, 1, 100, false), Err(3));
        gate.done(40);
        assert_eq!(gate.push(3, 40, 100, false), Ok(false));
        assert_eq!(gate.try_next(), Some(Next::Entry(2, 60)));
        assert_eq!(gate.try_next(), Some(Next::Entry(3, 40)));
        assert_eq!(gate.try_next(), None);
        gate.done(60);
        gate.done(40);
        assert_eq!(gate.bytes(), 0);
    }

    #[test]
    fn byte_gate_holds_a_worker_until_there_is_room() {
        let gate = ByteGate::<u32>::new();
        assert_eq!(gate.push(1, 90, 100, true), Ok(false));
        let queued = AtomicBool::new(false);
        std::thread::scope(|s| {
            let worker = s.spawn(|| {
                let waited = gate.push(2, 20, 100, true);
                queued.store(true, SeqCst);
                waited
            });
            // Until the worker waits for room (a fixed sleep let a late
            // worker find the room already made, and not wait).
            while gate.waiting() == 0 {
                assert!(!queued.load(SeqCst), "a worker queued past the limit");
                std::thread::yield_now();
            }
            assert!(!queued.load(SeqCst), "a worker queued past the limit");
            // The writer takes and writes the first: room for the second.
            assert_eq!(gate.next(), Next::Entry(1, 90));
            gate.done(90);
            assert_eq!(worker.join().unwrap(), Ok(true));
        });
        assert!(queued.load(SeqCst));
        assert_eq!(gate.try_next(), Some(Next::Entry(2, 20)));
    }

    #[test]
    fn byte_gate_takes_an_oversized_blob_when_empty() {
        let gate = ByteGate::<u32>::new();
        // Larger than the limit with nothing queued: in, or it would wait forever.
        assert_eq!(gate.push(1, 500, 100, true), Ok(false));
        assert_eq!(gate.bytes(), 500);
        // Behind it, even a small one waits.
        assert_eq!(gate.push(2, 1, 100, false), Err(2));
        assert_eq!(gate.next(), Next::Entry(1, 500));
        gate.done(500);
        // A worker with an oversized blob behind another waits, then goes in alone.
        assert_eq!(gate.push(3, 10, 100, true), Ok(false));
        std::thread::scope(|s| {
            let worker = s.spawn(|| gate.push(4, 1_000, 100, true));
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(gate.next(), Next::Entry(3, 10));
            gate.done(10);
            assert!(worker.join().unwrap().is_ok());
        });
        assert_eq!(gate.try_next(), Some(Next::Entry(4, 1_000)));
    }

    #[test]
    fn byte_gate_saves_the_list_before_queued_blobs() {
        let gate = ByteGate::<u32>::new();
        for k in 0..5 {
            gate.push(k, 1, 100, false).unwrap();
        }
        gate.ask_created();
        // Asked twice before the writer looks: one save.
        gate.ask_created();
        assert_eq!(gate.try_next(), Some(Next::Created));
        assert_eq!(gate.try_next(), Some(Next::Entry(0, 1)));
        gate.ask_created();
        assert_eq!(gate.try_next(), Some(Next::Created));
        for k in 1..5 {
            assert_eq!(gate.try_next(), Some(Next::Entry(k, 1)));
        }
        assert_eq!(gate.try_next(), None);
    }

    #[test]
    fn byte_gate_wakes_the_writer() {
        let gate = ByteGate::<u32>::new();
        std::thread::scope(|s| {
            let writer = s.spawn(|| gate.next());
            std::thread::sleep(Duration::from_millis(50));
            gate.ask_created();
            assert_eq!(writer.join().unwrap(), Next::Created);
            let writer = s.spawn(|| gate.next());
            std::thread::sleep(Duration::from_millis(50));
            gate.push(7, 3, 100, false).unwrap();
            assert_eq!(writer.join().unwrap(), Next::Entry(7, 3));
        });
    }

    #[test]
    fn a_refused_title_blob_leaves_a_workers_listing_of_the_same_name() {
        let blob = |b: u8| -> Arc<[u8]> { Arc::from([b; 4].as_slice()) };
        let mut queued = None;
        // A worker's blob is listed, and in the writer's queue.
        let worker = blob(1);
        assert!(mark_queued(&mut queued, "p", &worker).is_none());
        // A title thread makes the same pipeline; the writer's queue is full.
        let title = blob(2);
        let before = mark_queued(&mut queued, "p", &title);
        assert!(before.as_ref().is_some_and(|b| Arc::ptr_eq(b, &worker)));
        unmark_refused(&mut queued, "p", &title, before);
        // The worker's blob is still found until the writer has written it.
        let listed = queued.as_ref().and_then(|q| q.get("p"));
        assert!(listed.is_some_and(|b| Arc::ptr_eq(b, &worker)), "the worker's queued blob was unlisted");
        // A title thread's blob that was first under its name leaves with its refusal.
        let alone = blob(3);
        let before = mark_queued(&mut queued, "q", &alone);
        assert!(before.is_none());
        unmark_refused(&mut queued, "q", &alone, before);
        assert!(!queued.as_ref().is_some_and(|q| q.contains_key("q")));
        // Listed since by another thread: left as it is.
        let refused = blob(4);
        let before = mark_queued(&mut queued, "r", &refused);
        let newer = blob(5);
        mark_queued(&mut queued, "r", &newer);
        unmark_refused(&mut queued, "r", &refused, before);
        assert!(queued.as_ref().and_then(|q| q.get("r")).is_some_and(|b| Arc::ptr_eq(b, &newer)));
    }

    use super::super::pack::{PipelinePack, SHARD_LIMIT, checksum, key_of, tests::scratch};

    /// A legacy entry as v1.1.0 wrote it: `blobs/<2 hex>/<30 hex>`.
    fn legacy_entry(dir: &Path, name: &str, blob: &[u8]) {
        let path = path_of(dir, name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = header(blob).to_vec();
        bytes.extend_from_slice(blob);
        std::fs::write(path, bytes).unwrap();
    }

    fn found(f: Found) -> Option<Vec<u8>> {
        match f {
            Found::Blob(b, _) => Some(b.to_vec()),
            _ => None,
        }
    }

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn legacy_entries_are_read_when_the_pack_lacks_them() {
        let root = scratch("blobs-legacy");
        let legacy = root.join("blobs");
        legacy_entry(&legacy, A, b"legacy blob A");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();
        assert_eq!(found(read_in(Some(&pack), Some(&legacy), A)), Some(b"legacy blob A".to_vec()));
        assert!(on_disk_in(Some(&pack), Some(&legacy), A));
        assert!(matches!(read_in(Some(&pack), Some(&legacy), B), Found::Absent));
        assert!(!on_disk_in(Some(&pack), Some(&legacy), B));
        // No pack at all (it could not be opened): the legacy entries still serve.
        assert_eq!(found(read_in(None, Some(&legacy), A)), Some(b"legacy blob A".to_vec()));
        // A damaged legacy entry is damaged, as before.
        let path = path_of(&legacy, B);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0u8; HEADER + 4]).unwrap();
        assert!(matches!(read_in(Some(&pack), Some(&legacy), B), Found::Damaged));
        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_pack_is_read_before_legacy_entries() {
        let root = scratch("blobs-pack-first");
        let legacy = root.join("blobs");
        legacy_entry(&legacy, A, b"old");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();
        let blob = b"new from the pack";
        pack.append(key_of(A), blob, checksum(blob)).unwrap();
        pack.flush().unwrap();
        assert_eq!(found(read_in(Some(&pack), Some(&legacy), A)), Some(blob.to_vec()));
        // In the pack only, with no legacy folder at all.
        assert_eq!(found(read_in(Some(&pack), None, A)), Some(blob.to_vec()));
        assert!(on_disk_in(Some(&pack), None, A));
        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_damaged_pack_record_is_damaged_not_a_legacy_fallback() {
        let root = scratch("blobs-pack-damaged");
        let legacy = root.join("blobs");
        legacy_entry(&legacy, A, b"legacy");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();
        pack.append(key_of(A), b"payload", checksum(b"payload") ^ 1).unwrap();
        pack.flush().unwrap();
        // The pipeline is then made again and its record replaced.
        assert!(matches!(read_in(Some(&pack), Some(&legacy), A), Found::Damaged));
        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_writer_appends_to_the_pack_and_skips_what_it_has() {
        let root = scratch("blobs-store");
        let legacy = root.join("blobs");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();
        let record = |payload: u64| super::super::pack::HEADER_LEN + payload + super::super::pack::TRAILER_LEN;
        let blob = b"first";
        assert_eq!(store(Some(&pack), Some(&legacy), A, blob, checksum(blob), false), Stored::Appended(record(5)));
        pack.flush().unwrap();
        // Written once: a second without `replace` is passed over.
        assert_eq!(store(Some(&pack), Some(&legacy), A, b"again", checksum(b"again"), false), Stored::Skipped);
        // A refused or damaged one is replaced: appended, and found from then on.
        assert_eq!(
            store(Some(&pack), Some(&legacy), A, b"replaced", checksum(b"replaced"), true),
            Stored::Appended(record(8))
        );
        pack.flush().unwrap();
        assert_eq!(found(read_in(Some(&pack), Some(&legacy), A)), Some(b"replaced".to_vec()));
        // No file per pipeline is made beside the pack.
        assert!(!legacy.exists());
        drop(pack);
        // Without a pack the writer keeps the legacy layout.
        assert_eq!(store(None, Some(&legacy), B, b"legacy", checksum(b"legacy"), false), Stored::Legacy);
        assert_eq!(found(read_in(None, Some(&legacy), B)), Some(b"legacy".to_vec()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_metadata_flusher_has_its_own_gate() {
        // A save of the lists asked of the metadata gate never enters the
        // blob writer's queue, so it never runs ahead of a queued blob.
        let blobs = ByteGate::<u32>::new();
        let meta = ByteGate::<()>::new();
        blobs.push(1, 10, 100, false).unwrap();
        meta.ask_created();
        assert_eq!(blobs.try_next(), Some(Next::Entry(1, 10)));
        assert_eq!(blobs.try_next(), None);
        assert_eq!(meta.try_next(), Some(Next::Created));
    }

    #[test]
    fn writer_runs_at_normal_only_in_bulk() {
        use windows::Win32::System::Threading::{THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
        assert_eq!(writer_priority(true), THREAD_PRIORITY_NORMAL);
        assert_eq!(writer_priority(false), THREAD_PRIORITY_BELOW_NORMAL);
    }

    #[test]
    fn warm_compute_blob_load_never_falls_back_to_full_compile() {
        let root = scratch("blobs-warm-compute-load");
        let legacy = root.join("blobs");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();

        // Case 1: warm compute blob in the active Pipeline Pack loads directly via create(Some(&blob)).
        let pack_blob = b"cached-compute-pso-pack";
        pack.append(key_of(A), pack_blob, checksum(pack_blob)).unwrap();
        pack.flush().unwrap();
        let mut pack_seen = Vec::new();
        let res = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), A), |blob| {
            pack_seen.extend_from_slice(blob);
            Ok::<&str, &str>("pso-from-pack")
        });
        assert!(matches!(res, CachedLoad::Loaded("pso-from-pack", ref b, BlobSource::Pack) if b.as_ref() == pack_blob));
        assert_eq!(pack_seen, pack_blob);

        // Case 2: warm compute blob in legacy blobs/ loads directly via create(Some(&blob)).
        let legacy_blob = b"cached-compute-pso-legacy";
        legacy_entry(&legacy, B, legacy_blob);
        let res = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), B), |blob| {
            assert_eq!(blob, legacy_blob);
            Ok::<&str, &str>("pso-from-legacy")
        });
        assert!(matches!(res, CachedLoad::Loaded("pso-from-legacy", ref b, BlobSource::Legacy) if b.as_ref() == legacy_blob));

        // Case 3: refused blob falls back to NeedCompile with replace=true; absent falls back with replace=false.
        let refused = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), A), |_| {
            Err::<&str, &str>("driver mismatch")
        });
        assert!(matches!(refused, CachedLoad::NeedCompile { replace: true, refused: Some("driver mismatch"), .. }));
        let absent = try_load_cached_blob(read_in(None, None, B), |_| -> Result<&str, &str> {
            panic!("create(Some) must not run when blob is absent")
        });
        assert!(matches!(absent, CachedLoad::NeedCompile { replace: false, absent: true, .. }));

        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn legacy_blob_migrates_once_into_pack_and_keeps_legacy_file() {
        let root = scratch("blobs-legacy-migrate-once");
        let legacy = root.join("blobs");
        let pack = PipelinePack::open(&root.join("packs-test"), SHARD_LIMIT).unwrap();
        let legacy_blob = b"verified-legacy-pso-bytes";
        legacy_entry(&legacy, A, legacy_blob);
        let legacy_path = path_of(&legacy, A);
        let original_file = std::fs::read(&legacy_path).unwrap();

        // First read comes from Legacy and qualifies for one-time migration (unless read-only or no pack).
        assert!(!should_migrate_legacy_blob(BlobSource::Legacy, false, false));
        assert!(!should_migrate_legacy_blob(BlobSource::Legacy, true, true));
        assert!(!should_migrate_legacy_blob(BlobSource::Pack, true, false));
        assert!(!should_migrate_legacy_blob(BlobSource::Queued, true, false));
        let first = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), A), |blob| {
            Ok::<usize, &str>(blob.len())
        });
        let CachedLoad::Loaded(len, blob, source) = first else {
            panic!("expected legacy blob load");
        };
        assert_eq!(len, legacy_blob.len());
        assert_eq!(source, BlobSource::Legacy);
        assert!(should_migrate_legacy_blob(source, true, false));

        // Migration appends once into the pack; legacy file stays completely untouched on disk.
        let stored = store(Some(&pack), Some(&legacy), A, &blob, checksum(&blob), false);
        assert!(matches!(stored, Stored::Appended(_)));
        pack.flush().unwrap();
        assert_eq!(std::fs::read(&legacy_path).unwrap(), original_file, "legacy file must be kept untouched");

        // Second read now comes from the Pack -> no further migration, and duplicate store is skipped.
        let second = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), A), |b| {
            Ok::<usize, &str>(b.len())
        });
        assert!(matches!(second, CachedLoad::Loaded(_, _, BlobSource::Pack)));
        assert!(!should_migrate_legacy_blob(BlobSource::Pack, true, false));
        assert_eq!(store(Some(&pack), Some(&legacy), A, &blob, checksum(&blob), false), Stored::Skipped);

        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn graphics_pack_load_and_skipped_store_both_record_in_warm_index() {
        let root = scratch("blobs-warm-pack-gfx-and-skipped");
        let legacy = root.join("blobs");
        let pack_dir = root.join("packs-test");
        let pack = PipelinePack::open(&pack_dir, SHARD_LIMIT).unwrap();
        let stamp = [0x42u8; 32];
        let warm_path = pack_dir.join(WARM_FILE);
        let warm = WarmIndex::open_verified(&warm_path, stamp, |k| pack.contains(k));

        // Pre-populate pack with blob `A`.
        let pack_blob = b"packed-graphics-pso";
        pack.append(key_of(A), pack_blob, checksum(pack_blob)).unwrap();
        pack.flush().unwrap();

        // Bug A: a graphics pipeline loaded from the active Pipeline Pack must qualify to record
        // its `(pending_key, blob_key)` in `WarmIndex` (not only compute pipelines).
        let loaded = try_load_cached_blob(read_in(Some(&pack), Some(&legacy), A), |b| {
            Ok::<usize, &str>(b.len())
        });
        assert!(matches!(loaded, CachedLoad::Loaded(_, _, BlobSource::Pack)));
        let pending_gfx_from_pack = key_of("11111111111111111111111111111111");
        assert!(should_note_warm_on_cached_load(on_disk_in(Some(&pack), Some(&legacy), A)));
        assert!(!should_note_warm_on_cached_load(false));
        assert!(warm.note_pair(pending_gfx_from_pack, key_of(A)));

        // Bug B: a duplicate writer `store()` returning `Stored::Skipped` (blob already in pack
        // under another `pending_key`) must also record `(pending_key, blob_key)` in `WarmIndex`.
        let stored = store(Some(&pack), Some(&legacy), A, pack_blob, checksum(pack_blob), false);
        assert_eq!(stored, Stored::Skipped);
        assert!(should_note_warm_on_store(Stored::Skipped));
        assert!(should_note_warm_on_store(Stored::Legacy));
        assert!(should_note_warm_on_store(Stored::LegacyThere));
        assert!(!should_note_warm_on_store(Stored::Failed));
        let pending_from_skipped = key_of("22222222222222222222222222222222");
        assert!(warm.note_pair(pending_from_skipped, key_of(A)));

        warm.flush().unwrap();
        drop(warm);

        // Reopen verified: both pending keys survive as warm because blob `A` is in the pack.
        let reopened = WarmIndex::open_verified(&warm_path, stamp, |k| pack.contains(k));
        assert!(reopened.has(&pending_gfx_from_pack));
        assert!(reopened.has(&pending_from_skipped));

        drop(reopened);
        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn open_verified_with_legacy_read_dir_scan_is_exact_and_drops_missing_or_short_files() {
        let root = scratch("blobs-open-verified-read-dir");
        let legacy = root.join("blobs");
        let pack_dir = root.join("packs-test");
        let pack = PipelinePack::open(&pack_dir, SHARD_LIMIT).unwrap();
        let stamp = [0x77u8; 32];
        let warm_path = pack_dir.join(WARM_FILE);

        const PACK_ONLY: &str = "10000000000000000000000000000001";
        const LEGACY_OK: &str = "20000000000000000000000000000002";
        const LEGACY_MISSING: &str = "30000000000000000000000000000003";
        const LEGACY_SHORT: &str = "40000000000000000000000000000004";
        const LEGACY_TMP: &str = "50000000000000000000000000000005";

        let pack_blob = b"pack-backed-blob";
        pack.append(key_of(PACK_ONLY), pack_blob, checksum(pack_blob)).unwrap();
        pack.flush().unwrap();

        // Valid legacy file (`len > HEADER`).
        legacy_entry(&legacy, LEGACY_OK, b"valid-legacy-blob");
        // Truncated legacy file (`len <= HEADER`) — must be treated as missing.
        let short_path = path_of(&legacy, LEGACY_SHORT);
        std::fs::create_dir_all(short_path.parent().unwrap()).unwrap();
        std::fs::write(&short_path, vec![0u8; HEADER]).unwrap();
        // `.tmp` file beside a valid hex stem — must be ignored.
        let tmp_path = path_of(&legacy, LEGACY_TMP).with_extension("tmp");
        std::fs::create_dir_all(tmp_path.parent().unwrap()).unwrap();
        std::fs::write(&tmp_path, vec![0u8; HEADER + 32]).unwrap();

        // Seed warm-index-v2.bin with all five entries before reopening with verification.
        let seed = WarmIndex::open_verified(&warm_path, stamp, |_| true);
        for name in [PACK_ONLY, LEGACY_OK, LEGACY_MISSING, LEGACY_SHORT, LEGACY_TMP] {
            let k = key_of(name);
            seed.note_pair(k, k);
        }
        seed.flush().unwrap();
        drop(seed);

        let legacy_keys: std::cell::OnceCell<KeyTable> = std::cell::OnceCell::new();
        let verified = WarmIndex::open_verified(&warm_path, stamp, |blob_key| {
            pack.contains(blob_key)
                || legacy_keys
                    .get_or_init(|| scan_legacy_keys(&legacy))
                    .contains(u128::from_be_bytes(*blob_key))
        });
        assert!(verified.has(&key_of(PACK_ONLY)), "pack-backed key must remain warm");
        assert!(verified.has(&key_of(LEGACY_OK)), "valid legacy file must remain warm");
        assert!(!verified.has(&key_of(LEGACY_MISSING)), "missing legacy file must read as missing");
        assert!(!verified.has(&key_of(LEGACY_SHORT)), "header-only legacy file must read as missing");
        assert!(!verified.has(&key_of(LEGACY_TMP)), ".tmp file must not verify as warm");

        drop(verified);
        drop(pack);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn blob_outcome_classifies_all_sources_and_compile_reasons_and_resets_cleanly() {
        assert_eq!(outcome_from_source(BlobSource::Pack), BlobOutcome::Pack);
        assert_eq!(outcome_from_source(BlobSource::Pack).as_str(), "pack");
        assert_eq!(outcome_from_source(BlobSource::Legacy), BlobOutcome::Legacy);
        assert_eq!(outcome_from_source(BlobSource::Legacy).as_str(), "legacy");
        assert_eq!(outcome_from_source(BlobSource::Queued), BlobOutcome::Queued);
        assert_eq!(outcome_from_source(BlobSource::Queued).as_str(), "queued");

        assert_eq!(outcome_from_need_compile(true, false, false), BlobOutcome::CompiledRefused);
        assert_eq!(BlobOutcome::CompiledRefused.as_str(), "compiled_refused");
        assert_eq!(outcome_from_need_compile(false, true, false), BlobOutcome::CompiledDamaged);
        assert_eq!(BlobOutcome::CompiledDamaged.as_str(), "compiled_damaged");
        assert_eq!(outcome_from_need_compile(false, false, true), BlobOutcome::CompiledAbsent);
        assert_eq!(BlobOutcome::CompiledAbsent.as_str(), "compiled_absent");
        assert_eq!(outcome_from_need_compile(false, false, false), BlobOutcome::None);
        assert_eq!(BlobOutcome::None.as_str(), "none");

        LAST_BLOB_BYTES.set(4096);
        LAST_BLOB_OUTCOME.set(BlobOutcome::CompiledRefused);
        assert_eq!(last_blob_bytes(), 4096);
        assert_eq!(last_blob_outcome(), BlobOutcome::CompiledRefused);
        reset_last_blob_info();
        assert_eq!(last_blob_bytes(), 0);
        assert_eq!(last_blob_outcome(), BlobOutcome::None);
    }
}
