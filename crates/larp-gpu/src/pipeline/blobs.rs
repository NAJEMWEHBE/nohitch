//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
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
//!   rather than stall a frame. A save of the list of the title's creations
//!   is taken before any queued blob.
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
//!   writer (at most every 20 s, from the sweep), and at the end.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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
fn entries() -> Option<PathBuf> {
    static ENTRIES: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get()?;
    Some(
        ENTRIES
            .get_or_init(|| {
                if crate::pix::capturing() {
                    dir.join("blobs-pix")
                } else if let Some(host) = vkd3d_host() {
                    dir.join(format!("blobs-{host}"))
                } else {
                    dir.join("blobs")
                }
            })
            .clone(),
    )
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

/// Whether the entry named `name` is queued for the writer or on disk at
/// its full header's length (a damaged one is found when it is read).
fn on_disk(name: &str) -> bool {
    if QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.contains_key(name)) {
        return true;
    }
    entries().is_some_and(|dir| std::fs::metadata(path_of(&dir, name)).is_ok_and(|m| m.len() > HEADER as u64))
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob.
    Blob(Arc<[u8]>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(name: &str) -> Found {
    if let Some(blob) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|q| q.get(name)) {
        return Found::Blob(blob.clone());
    }
    let Some(dir) = entries() else { return Found::Absent };
    let _zone = larp_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let bytes = std::fs::read(path_of(&dir, name));
    let found = match bytes {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::Damaged,
        Ok(bytes) => {
            let whole = bytes.len() >= HEADER
                && &bytes[..8] == TAG
                && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
                && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
            if whole { Found::Blob(Arc::from(&bytes[HEADER..])) } else { Found::Damaged }
        }
    };
    COUNTS.read.add(began.elapsed());
    found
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

/// Blobs handed to the writer and not on disk yet, by name: a second
/// pipeline of the same name meanwhile is given this one.
static QUEUED: Mutex<Option<HashMap<String, Arc<[u8]>>>> = Mutex::new(None);

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case.
pub(crate) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    if WARMING.get().0 && kind != "compute" && on_disk(name) {
        WARMING.set((true, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let (found, replace) = match read(name) {
        Found::Blob(blob) => {
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(&blob))
            };
            match made {
                Ok(pso) => {
                    COUNTS.with_blob[kind].add(created.elapsed());
                    COUNTS.blob_bytes[kind].fetch_add(blob.len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pso);
                }
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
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
        Ok(blob) if !blob.is_empty() => queue(name, blob, replace),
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
    #[cfg(test)]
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
fn queue(name: &str, blob: Arc<[u8]>, replace: bool) {
    if !writer() {
        return;
    }
    let before = mark_queued(&mut QUEUED.lock().unwrap_or_else(|e| e.into_inner()), name, &blob);
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    let bytes = blob.len() as u64;
    let limit = blob_queue_limit_bytes(super::make::available_commit_bytes().unwrap_or(u64::MAX));
    match GATE.push(Entry { name: name.to_owned(), blob, replace }, bytes, limit, super::make::on_worker()) {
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
            loop {
                let now = super::make::bulk_building();
                if bulk != Some(now) {
                    bulk = Some(now);
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), writer_priority(now));
                    }
                }
                match GATE.next() {
                    Next::Entry(Entry { name, blob, replace }, bytes) => {
                        write(&name, &blob, replace);
                        forget(&name);
                        drop(blob);
                        GATE.done(bytes);
                    }
                    Next::Created => {
                        save_created();
                        say("a save of the list");
                    }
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

/// Writes the entry named `name` (the writer's thread): to a temporary
/// name beside it, renamed over it when whole.
fn write(name: &str, blob: &[u8], replace: bool) {
    let Some(dir) = entries() else { return };
    let _zone = larp_tracy::zone!("pipeline blob: write");
    let path = path_of(&dir, name);
    if !replace && path.is_file() {
        return;
    }
    let began = Instant::now();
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
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + blob.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
        }
    }
}

/// Called once a second by the host's sweep: at most
/// every 20 s, when the title created pipelines the list lacks or
/// entries were written since the last time, the writer appends to the
/// list and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting() && WRITTEN.load(Relaxed) == written {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    if writer() {
        GATE.ask_created();
    }
}

/// At the end (`end_title`): waits up to 2 s for the
/// writer's queue to be written, then says the counts.
pub(crate) fn end() {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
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

    #[test]
    fn writer_runs_at_normal_only_in_bulk() {
        use windows::Win32::System::Threading::{THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
        assert_eq!(writer_priority(true), THREAD_PRIORITY_NORMAL);
        assert_eq!(writer_priority(false), THREAD_PRIORITY_BELOW_NORMAL);
    }
}
