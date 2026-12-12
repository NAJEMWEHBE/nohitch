//! Virtual drives over host folders: on the console, title storage is a
//! drive of its own, and titles build paths on that assumption.
//!
//! Every title import that takes a path is bound here. A path on a virtual
//! drive (`X:\..`, `X:/..`, `X:`, `\\?\X:\..`) is rewritten to the host
//! folder behind it and handed to the host's own function; any other path
//! goes to the host unchanged. A rewritten narrow path goes to the host's
//! wide twin, so host folders outside the ANSI code page work; never to our
//! wide wrapper, which would rewrite the host path a second time when its
//! drive letter is mounted too. Letters are chosen among those the host
//! does not use, so no host drive is hidden.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::{CStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

use crate::{HleExport, HleModule, hle_export};

/// The host's own function: what the import would have been bound to.
macro_rules! host {
    ($dll:literal, $name:literal: $ty:ty) => {{
        static ADDRESS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let address = *ADDRESS.get_or_init(|| {
            crate::host::function($dll, $name)
                .unwrap_or_else(|| panic!("the host lacks {}!{}", $dll, $name))
        });
        // SAFETY: the host exports this function with this signature.
        unsafe { std::mem::transmute::<usize, $ty>(address) }
    }};
}
pub(crate) use host;

/// Mounted drives: upper-case letter and host root (UTF-16, no trailing
/// separator, no NUL).
static DRIVES: Mutex<Vec<(u16, Vec<u16>)>> = Mutex::new(Vec::new());

fn drives() -> MutexGuard<'static, Vec<(u16, Vec<u16>)>> {
    DRIVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Gives the host folder `root` a drive letter (the same one if it already
/// has one): the highest letter neither the host nor another mount uses.
pub fn mount(root: &Path) -> Option<char> {
    let wide = root_wide(root);
    let mut drives = drives();
    if let Some(&(letter, _)) = drives.iter().find(|(_, r)| *r == wide) {
        return char::from_u32(letter.into());
    }
    // SAFETY: no arguments.
    let host = unsafe { GetLogicalDrives() };
    let letter = (b'D'..=b'Z').rev().find(|&l| {
        host >> (l - b'A') & 1 == 0 && !drives.iter().any(|(m, _)| *m == u16::from(l))
    })?;
    tracing::debug!(drive = %char::from(letter), root = %root.display(), "virtual drive: mounted");
    drives.push((letter.into(), wide));
    Some(letter.into())
}

/// Gives the host folder `root` a drive letter the console fixes (titles
/// open their package as `G:\..` and temporary files as `T:\..`). A host
/// drive of that letter is hidden from the title.
pub fn mount_at(letter: char, root: &Path) {
    let letter = letter.to_ascii_uppercase();
    let Some(index) = u32::from(letter)
        .checked_sub(u32::from('A'))
        .filter(|i| *i < 26)
    else {
        return;
    };
    // SAFETY: no arguments.
    let hides_host_drive = unsafe { GetLogicalDrives() } >> index & 1 != 0;
    tracing::debug!(drive = %letter, root = %root.display(), hides_host_drive, "virtual drive: mounted");
    let mut drives = drives();
    drives.retain(|(l, _)| u32::from(*l) != u32::from(letter));
    drives.push((letter as u16, root_wide(root)));
}

/// `root` as UTF-16, absolute, without trailing separators (a drive root
/// keeps its own).
fn root_wide(root: &Path) -> Vec<u16> {
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
    let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    while wide.len() > 3 && wide.last().is_some_and(|c| SEPARATORS.contains(c)) {
        wide.pop();
    }
    wide
}

const SEPARATORS: [u16; 2] = [b'\\' as u16, b'/' as u16];
const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];

/// Host paths from this length on take the `\\?\` form, which lifts the
/// host's MAX_PATH limit (248 characters for a directory, 260 for a file).
const LONG: usize = 248;

/// `root` and the title's `tail` as a `\\?\` path. That form turns off the
/// host's own clean-up, so `/` becomes `\` and `.` and `..` are resolved
/// here (`..` stops at the root).
fn verbatim(root: &[u16], tail: &[u16]) -> Vec<u16> {
    let backslash = u16::from(b'\\');
    let out = if root.starts_with(&VERBATIM) {
        root.to_vec()
    } else if let Some(unc) = root.strip_prefix(&[backslash; 2][..]) {
        let mut out = VERBATIM.to_vec();
        out.extend("UNC\\".encode_utf16());
        out.extend_from_slice(unc);
        out
    } else {
        [&VERBATIM[..], root].concat()
    };
    clamped(out, tail)
}

/// `root` and `tail` joined with `\`, `.` and `..` resolved here (`..`
/// stops at the root). A drive root keeps its separator.
fn clamped(mut out: Vec<u16>, tail: &[u16]) -> Vec<u16> {
    let backslash = u16::from(b'\\');
    while out.last() == Some(&backslash) {
        out.pop();
    }
    let dot = u16::from(b'.');
    let mut parts: Vec<&[u16]> = Vec::new();
    for part in tail.split(|c| SEPARATORS.contains(c)) {
        match part {
            [] => {}
            [d] if *d == dot => {}
            [d, e] if [*d, *e] == [dot; 2] => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() && out.last() == Some(&u16::from(b':')) {
        out.push(backslash);
    }
    for part in parts {
        out.push(backslash);
        out.extend_from_slice(part);
    }
    out
}

/// Whether `tail` names a parent folder anywhere (`..` as a component).
fn climbs(tail: &[u16]) -> bool {
    let dot = u16::from(b'.');
    tail.split(|c| SEPARATORS.contains(c)).any(|part| part == [dot; 2])
}

/// The host path, NUL-terminated, for `path` (without its NUL) if it is on
/// a virtual drive.
pub(crate) fn translate(path: &[u16]) -> Option<Vec<u16>> {
    let (prefix, rest) = match path.strip_prefix(&VERBATIM[..]) {
        Some(rest) => (&VERBATIM[..], rest),
        None => (&[][..], path),
    };
    let &[letter, colon, ..] = rest else {
        return None;
    };
    if colon != u16::from(b':') {
        return None;
    }
    let letter = u8::try_from(letter).ok().filter(u8::is_ascii_alphabetic)?;
    let letter = u16::from(letter.to_ascii_uppercase());
    let drives = drives();
    let (_, root) = drives.iter().find(|(l, _)| *l == letter)?;
    let tail = &rest[2..];
    // The `\\?\` form asked for, or needed for the length: built from the
    // root's own form (a UNC root becomes `\\?\UNC\..`).
    if !prefix.is_empty() || root.len() + tail.len() >= LONG {
        let mut out = verbatim(root, tail);
        out.push(0);
        return Some(out);
    }
    // The host would resolve `..` above the root: resolved here instead.
    if climbs(tail) {
        let mut out = clamped(root.clone(), tail);
        out.push(0);
        return Some(out);
    }
    let mut out = root.clone();
    // `X:` and `X:name` are relative to the root.
    if !tail.first().is_some_and(|c| SEPARATORS.contains(c)) {
        out.push(b'\\'.into());
    }
    out.extend_from_slice(tail);
    out.push(0);
    Some(out)
}

/// A title's wide path: the host path when it is on a virtual drive, else
/// the title's own pointer.
struct Wide(*const u16, Option<Vec<u16>>);

impl Wide {
    fn ptr(&self) -> *const u16 {
        self.1.as_ref().map_or(self.0, |p| p.as_ptr())
    }
}

fn wide(path: *const u16) -> Wide {
    if path.is_null() {
        return Wide(path, None);
    }
    // SAFETY: the title passes a NUL-terminated path.
    let path_slice = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        std::slice::from_raw_parts(path, len)
    };
    let host = translate(path_slice);
    trace(path_slice, host.as_deref());
    Wide(path, host)
}

/// Every title path at trace level, with the host path if rewritten.
fn trace(path: &[u16], host: Option<&[u16]>) {
    tracing::trace!(
        path = %String::from_utf16_lossy(path),
        host = host.map(|h| String::from_utf16_lossy(&h[..h.len() - 1])),
        "title path: passed to the host"
    );
}

/// The host path, NUL-terminated, of a title's wide `path` if it is on a
/// virtual drive.
pub(crate) fn host_wide(path: *const u16) -> Option<Vec<u16>> {
    wide(path).1
}

/// A narrow path (ANSI code page, as the host decodes it) on a virtual
/// drive, as a wide host path.
pub(crate) fn narrow(path: *const c_char) -> Option<Vec<u16>> {
    if path.is_null() {
        return None;
    }
    // SAFETY: the title passes a NUL-terminated path.
    let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
    // The drive part is ASCII in every code page; decode only candidates.
    match bytes.strip_prefix(br"\\?\").unwrap_or(bytes) {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => {}
        _ => {
            tracing::trace!(path = %String::from_utf8_lossy(bytes), "title path: passed to the host");
            return None;
        }
    }
    let len = i32::try_from(bytes.len()).ok()?;
    // SAFETY: sizing call, then a call with room for `n` units.
    let wide = unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
        let mut wide = vec![0u16; usize::try_from(n).ok()?];
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), n);
        wide
    };
    let host = translate(&wide);
    trace(&wide, host.as_deref());
    host
}

/// An ASCII mode string (`"rb"`, `"w, ccs=UTF-8"`) for a wide CRT call.
fn widen(mode: *const c_char) -> Vec<u16> {
    if mode.is_null() {
        return vec![0];
    }
    // SAFETY: a NUL-terminated mode string.
    let bytes = unsafe { CStr::from_ptr(mode) }.to_bytes();
    bytes.iter().map(|&b| u16::from(b)).chain([0]).collect()
}

type Handle = *mut c_void;
type File = *mut c_void;

// kernel32 and its file API sets.

pub extern "system" fn CreateFileW(
    path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
        p.ptr(),
        access,
        share,
        security,
        disposition,
        flags,
        template,
    )
}

pub extern "system" fn CreateFileA(
    path: *const c_char,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                p.as_ptr(),
                access,
                share,
                security,
                disposition,
                flags,
                template,
            )
        }
        None => {
            host!("kernel32.dll", "CreateFileA": extern "system" fn(*const c_char, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                path,
                access,
                share,
                security,
                disposition,
                flags,
                template,
            )
        }
    }
}

/// Used by Bink.
pub extern "system" fn CreateFile2(
    path: *const u16,
    access: u32,
    share: u32,
    disposition: u32,
    params: *const c_void,
) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "CreateFile2": extern "system" fn(*const u16, u32, u32, u32, *const c_void) -> Handle)(
        p.ptr(),
        access,
        share,
        disposition,
        params,
    )
}

pub extern "system" fn DeleteFileA(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(p.as_ptr())
        }
        None => {
            host!("kernel32.dll", "DeleteFileA": extern "system" fn(*const c_char) -> i32)(path)
        }
    }
}

pub extern "system" fn DeleteFileW(path: *const u16) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(p.ptr())
}

pub extern "system" fn RemoveDirectoryW(path: *const u16) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "RemoveDirectoryW": extern "system" fn(*const u16) -> i32)(p.ptr())
}

pub extern "system" fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "SetFileAttributesW": extern "system" fn(*const u16, u32) -> i32)(
        p.ptr(),
        attributes,
    )
}

pub extern "system" fn GetFileAttributesA(path: *const c_char) -> u32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "GetFileAttributesA": extern "system" fn(*const c_char) -> u32)(
                path,
            )
        }
    }
}

pub extern "system" fn CreateDirectoryW(path: *const u16, security: *const c_void) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "CreateDirectoryW": extern "system" fn(*const u16, *const c_void) -> i32)(
        p.ptr(),
        security,
    )
}

pub extern "system" fn GetFileAttributesExW(
    path: *const u16,
    level: i32,
    info: *mut c_void,
) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "GetFileAttributesExW": extern "system" fn(*const u16, i32, *mut c_void) -> i32)(
        p.ptr(),
        level,
        info,
    )
}

pub extern "system" fn GetFileAttributesW(path: *const u16) -> u32 {
    let p = wide(path);
    host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(p.ptr())
}

pub extern "system" fn GetDiskFreeSpaceExW(
    path: *const u16,
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
) -> i32 {
    let p = wide(path);
    host!("kernel32.dll", "GetDiskFreeSpaceExW": extern "system" fn(*const u16, *mut u64, *mut u64, *mut u64) -> i32)(
        p.ptr(),
        available,
        total,
        free,
    )
}

/// Wants a volume root: a virtual drive answers for the host volume its
/// folder is on.
pub extern "system" fn GetDiskFreeSpaceW(
    root: *const u16,
    sectors_per_cluster: *mut u32,
    bytes_per_sector: *mut u32,
    free_clusters: *mut u32,
    clusters: *mut u32,
) -> i32 {
    let mut p = wide(root);
    if let Some(host) = &mut p.1
        && let [letter, colon, sep, ..] = host[..]
        && colon == u16::from(b':')
        && SEPARATORS.contains(&sep)
    {
        *host = vec![letter, colon, sep, 0];
    }
    host!("kernel32.dll", "GetDiskFreeSpaceW": extern "system" fn(*const u16, *mut u32, *mut u32, *mut u32, *mut u32) -> i32)(
        p.ptr(),
        sectors_per_cluster,
        bytes_per_sector,
        free_clusters,
        clusters,
    )
}

pub extern "system" fn FindFirstFileW(path: *const u16, data: *mut c_void) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "FindFirstFileW": extern "system" fn(*const u16, *mut c_void) -> Handle)(
        p.ptr(),
        data,
    )
}

pub extern "system" fn FindFirstFileExW(
    path: *const u16,
    level: i32,
    data: *mut c_void,
    search: i32,
    filter: *mut c_void,
    flags: u32,
) -> Handle {
    let p = wide(path);
    host!("kernel32.dll", "FindFirstFileExW": extern "system" fn(*const u16, i32, *mut c_void, i32, *mut c_void, u32) -> Handle)(
        p.ptr(),
        level,
        data,
        search,
        filter,
        flags,
    )
}

pub extern "system" fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32 {
    let (from, to) = (wide(from), wide(to));
    host!("kernel32.dll", "MoveFileExW": extern "system" fn(*const u16, *const u16, u32) -> i32)(
        from.ptr(),
        to.ptr(),
        flags,
    )
}

pub extern "system" fn SetCurrentDirectoryA(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("kernel32.dll", "SetCurrentDirectoryW": extern "system" fn(*const u16) -> i32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "SetCurrentDirectoryA": extern "system" fn(*const c_char) -> i32)(
                path,
            )
        }
    }
}

// The C runtime (ucrtbase, which the title's CRT imports bind to).

pub extern "C" fn _wfopen(path: *const u16, mode: *const u16) -> File {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(p.ptr(), mode)
}

pub extern "C" fn _wfopen_s(out: *mut File, path: *const u16, mode: *const u16) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
        out,
        p.ptr(),
        mode,
    )
}

pub extern "C" fn _wfsopen(path: *const u16, mode: *const u16, share: i32) -> File {
    let p = wide(path);
    host!("ucrtbase.dll", "_wfsopen": extern "C" fn(*const u16, *const u16, i32) -> File)(
        p.ptr(),
        mode,
        share,
    )
}

// Kernel reads into title memory. The GPU side leaves blocks of title GPU
// buffers read-only to see the title's next write, and the kernel's writes
// fail there instead of faulting into its handler; the title's
// synchronous reads (title+0x313fc0) read straight into 4 KiB-aligned
// destinations and retry a failed `ReadFile` forever. So the destination
// is opened first. A block guarded again before the kernel writes it (the
// guard over all the views of a page protects other views from other
// threads) fails that `ReadFile`, and the title's retry opens it again;
// `fread` has no such retry and reads beside instead (see there).

pub extern "system" fn ReadFile(
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    overlapped: *mut c_void,
) -> i32 {
    use windows_sys::Win32::Foundation::{
        ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_MORE_DATA, GetLastError, SetLastError,
    };
    // Said with its age by the stall report and a load that lasts too long.
    let _reading = larp_gpu::reading_file(u64::from(len));
    // Opened before the read; the consumers of the bytes are told once they
    // are in, whether the read succeeded or failed (part may be written).
    larp_gpu::kernel_write_begins(buffer as usize, len as usize);
    let (done, error) = {
        // The kernel's write into a page that is not mapped fails the read
        // with no fault a handler could wait out: no change of the runtime's
        // takes a view under these bytes away meanwhile (a view is taken
        // away whole and mapped again to change one page of it, `xmem.rs`).
        // A read that completes later (overlapped) is not held.
        let _held = larp_gpu::title_memory_reading(buffer as usize, len as usize);
        let done = host!("kernel32.dll", "ReadFile": extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32)(
            file, buffer, len, read, overlapped,
        );
        // SAFETY: plain call.
        (done, unsafe { GetLastError() })
    };
    // An overlapped read still under way gets its bytes later, and nothing
    // here sees it end: its consumers are told now, before the bytes are in.
    // The title's callers read synchronously, so any such read says that
    // premise is wrong (said with their count, at each power of two).
    if done == 0 && error == ERROR_IO_PENDING {
        static PENDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = PENDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(
                n,
                len,
                buffer = format_args!("{:#x}", buffer as usize),
                "ReadFile: an overlapped read into title memory completes later; its consumers are told before its bytes are in"
            );
        }
    }
    larp_gpu::kernel_wrote(buffer as usize, len as usize);
    let failed = (done == 0
        && !matches!(error, ERROR_IO_PENDING | ERROR_HANDLE_EOF | ERROR_MORE_DATA))
    .then_some(error);
    if let Some(in_a_row) = FAILURES.record(Instant::now(), file as usize, buffer as usize, len, failed) {
        tracing::warn!(
            in_a_row,
            len,
            buffer = format_args!("{:#x}", buffer as usize),
            error,
            "ReadFile: the same read into title memory failed again; the title retries its synchronous reads \
             without end, so a load can stand here (said at each power of two from 4)"
        );
    }
    // The title reads the read's own error, not one of the telling's.
    // SAFETY: plain call.
    unsafe { SetLastError(error) };
    done
}

/// Failed `ReadFile`s: for the warning when one read keeps failing (the
/// title's retry loop) and for a load that lasts too long.
struct Failures {
    total: u64,
    last_error: u32,
    last_at: Option<Instant>,
    /// Fixed slots of reads failing without a success between, each until it
    /// succeeds or has not failed for [`FORGET_AFTER`]; at most [`FOLLOWED`].
    /// Fixed slot indices keep [`FailureTracker::tags`] aligned without moving
    /// active entries under concurrent lock-free readers.
    failing: [Option<Failing>; FOLLOWED],
}

impl Default for Failures {
    fn default() -> Self {
        Self::new()
    }
}

/// One read (file handle, destination, length, error) failing again and again.
#[derive(Clone, Copy)]
struct Failing {
    file: usize,
    buffer: usize,
    len: u32,
    error: u32,
    in_a_row: u64,
    last: Instant,
}

/// A failed read not tried again for this long has moved on.
const FORGET_AFTER: Duration = Duration::from_secs(10);
/// Failing reads followed at once (a retry loop per thread).
const FOLLOWED: usize = 8;

/// Non-zero 64-bit tag for `(file, buffer, len)` used on the lock-free fast path.
fn read_tag(file: usize, buffer: usize, len: u32) -> u64 {
    let mut h = (file as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (buffer as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ u64::from(len).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    if h == 0 { 1 } else { h }
}

fn is_ignored_read_error(error: u32) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_MORE_DATA};
    matches!(error, ERROR_HANDLE_EOF | ERROR_MORE_DATA)
}

impl Failures {
    const fn new() -> Failures {
        Failures {
            total: 0,
            last_error: 0,
            last_at: None,
            failing: [None; FOLLOWED],
        }
    }

    /// A read of `len` bytes from `file` into `buffer` ended at `now`, with
    /// `failed`'s error if it failed. Returns how many times in a row this
    /// same `(file, buffer, len, error)` has failed when that is 4, 8, 16 and
    /// so on (a warning's worth). `ERROR_HANDLE_EOF` and `ERROR_MORE_DATA` are
    /// ignored.
    fn note(
        &mut self,
        now: Instant,
        file: usize,
        buffer: usize,
        len: u32,
        failed: Option<u32>,
    ) -> Option<u64> {
        if let Some(error) = failed
            && is_ignored_read_error(error)
        {
            return None;
        }
        for slot in &mut self.failing {
            if let Some(f) = *slot
                && now.saturating_duration_since(f.last) >= FORGET_AFTER
            {
                *slot = None;
            }
        }
        let Some(error) = failed else {
            for slot in &mut self.failing {
                if let Some(f) = *slot
                    && (f.file, f.buffer, f.len) == (file, buffer, len)
                {
                    *slot = None;
                }
            }
            return None;
        };
        self.total += 1;
        (self.last_error, self.last_at) = (error, Some(now));
        let existing = self.failing.iter().position(|slot| {
            slot.is_some_and(|f| (f.file, f.buffer, f.len, f.error) == (file, buffer, len, error))
        });
        let index = match existing {
            Some(i) => i,
            None => self
                .failing
                .iter()
                .position(Option::is_none)
                .unwrap_or_else(|| {
                    (0..FOLLOWED)
                        .min_by_key(|&i| self.failing[i].map_or(now, |f| f.last))
                        .unwrap_or(0)
                }),
        };
        let failing = match &mut self.failing[index] {
            Some(f) if (f.file, f.buffer, f.len, f.error) == (file, buffer, len, error) => {
                f.in_a_row += 1;
                f.last = now;
                *f
            }
            slot => {
                let fresh = Failing {
                    file,
                    buffer,
                    len,
                    error,
                    in_a_row: 1,
                    last: now,
                };
                *slot = Some(fresh);
                fresh
            }
        };
        (failing.in_a_row >= 4 && failing.in_a_row.is_power_of_two()).then_some(failing.in_a_row)
    }

    fn is_failing(&self) -> bool {
        self.failing.iter().any(Option::is_some)
    }

    fn lines(&self, now: Instant) -> Vec<String> {
        let Some(at) = self.last_at else {
            return vec!["file reads: no ReadFile has failed".to_owned()];
        };
        let mut line = format!(
            "file reads: {} ReadFile calls failed so far, the last {} s ago (error {})",
            self.total,
            now.saturating_duration_since(at).as_secs(),
            self.last_error
        );
        for f in self.failing.iter().flatten() {
            if now.saturating_duration_since(f.last) < FORGET_AFTER {
                line += &format!(
                    "; the read of {} bytes into {:#x} (handle {:#x}, error {}) has failed {} times in a row and not succeeded since",
                    f.len, f.buffer, f.file, f.error, f.in_a_row
                );
            }
        }
        vec![line]
    }
}

/// Lock-free fast-path over [`Failures`] so unrelated successful `ReadFile`
/// calls never take the mutex while an earlier failure is still tracked.
struct FailureTracker {
    state: Mutex<Failures>,
    failing: AtomicBool,
    tags: [AtomicU64; FOLLOWED],
}

impl FailureTracker {
    const fn new() -> FailureTracker {
        FailureTracker {
            state: Mutex::new(Failures::new()),
            failing: AtomicBool::new(false),
            tags: [const { AtomicU64::new(0) }; FOLLOWED],
        }
    }

    fn record(
        &self,
        now: Instant,
        file: usize,
        buffer: usize,
        len: u32,
        failed: Option<u32>,
    ) -> Option<u64> {
        if let Some(error) = failed
            && is_ignored_read_error(error)
        {
            return None;
        }
        if failed.is_none() {
            if !self.failing.load(Ordering::Acquire) {
                return None;
            }
            let tag = read_tag(file, buffer, len);
            if !self.tags.iter().any(|slot| slot.load(Ordering::Acquire) == tag) {
                return None;
            }
        }
        let mut failures = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let warn = failures.note(now, file, buffer, len, failed);
        for (slot, entry) in self.tags.iter().zip(&failures.failing) {
            let tag = entry.map_or(0, |f| read_tag(f.file, f.buffer, f.len));
            slot.store(tag, Ordering::Release);
        }
        self.failing.store(failures.is_failing(), Ordering::Release);
        warn
    }

    fn waiting_lines(&self, now: Instant) -> Vec<String> {
        match self.state.try_lock() {
            Ok(failures) => failures.lines(now),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().lines(now),
            Err(std::sync::TryLockError::WouldBlock) => {
                vec!["file reads: their lock is held by another thread; not looked at (that would wait)".to_owned()]
            }
        }
    }
}

static FAILURES: FailureTracker = FailureTracker::new();

/// What a load that lasts too long says of file reads (threads in a read
/// are in the stall report's lines, with their age). Never blocks on the lock.
pub(crate) fn waiting_lines() -> Vec<String> {
    FAILURES.waiting_lines(Instant::now())
}

/// The host CRT reads large requests straight into the caller's buffer
/// through the kernel, whose write fails on a guarded block instead of
/// faulting into the guard. So the bytes are read beside, a chunk at a time
/// (a caller may ask for far more than the file holds), and copied in from
/// user mode, where a guarded block faults into the guard like the title's
/// own writes. Returns the items read, as the CRT does; the bytes of a
/// partial last item are copied too, as the CRT leaves them.
pub extern "C" fn fread(buffer: *mut u8, size: usize, count: usize, stream: File) -> usize {
    let read = host!("ucrtbase.dll", "fread": extern "C" fn(*mut u8, usize, usize, File) -> usize);
    let total = size.saturating_mul(count);
    if buffer.is_null() || total == 0 {
        // The CRT's own checks and answer (EINVAL, or nothing to read).
        return read(buffer, size, count, stream);
    }
    const CHUNK: usize = 1 << 20;
    let mut beside = vec![0u8; total.min(CHUNK)];
    let mut done = 0;
    while done < total {
        let want = (total - done).min(CHUNK);
        let n = read(beside.as_mut_ptr(), 1, want, stream);
        if n > 0 {
            // Opened before the copy; the consumers are told once the bytes
            // are in.
            larp_gpu::kernel_write_begins(buffer as usize + done, n);
            // SAFETY: the caller's buffer holds `size * count` bytes, and
            // `done + n` is at most that.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), buffer.add(done), n) };
            larp_gpu::kernel_wrote(buffer as usize + done, n);
            done += n;
        }
        if n < want {
            break;
        }
    }
    done / size
}

pub extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> File {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(
            p.as_ptr(),
            widen(mode).as_ptr(),
        ),
        None => {
            host!("ucrtbase.dll", "fopen": extern "C" fn(*const c_char, *const c_char) -> File)(
                path, mode,
            )
        }
    }
}

pub extern "C" fn fopen_s(out: *mut File, path: *const c_char, mode: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
                out,
                p.as_ptr(),
                widen(mode).as_ptr(),
            )
        }
        None => {
            host!("ucrtbase.dll", "fopen_s": extern "C" fn(*mut File, *const c_char, *const c_char) -> i32)(
                out, path, mode,
            )
        }
    }
}

/// `_open(path, flags[, mode])` is variadic; on x64 the optional integer
/// travels in the same register either way, so it is passed on as is.
pub extern "C" fn _open(path: *const c_char, flags: i32, mode: i32) -> i32 {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
            p.as_ptr(),
            flags,
            mode,
        ),
        None => host!("ucrtbase.dll", "_open": extern "C" fn(*const c_char, i32, i32) -> i32)(
            path, flags, mode,
        ),
    }
}

/// See [`_open`]; used by libHttpClient.
pub extern "C" fn _wopen(path: *const u16, flags: i32, mode: i32) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
        p.ptr(),
        flags,
        mode,
    )
}

pub extern "C" fn _wstat64(path: *const u16, stat: *mut c_void) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wstat64": extern "C" fn(*const u16, *mut c_void) -> i32)(p.ptr(), stat)
}

pub extern "C" fn _stat64i32(path: *const c_char, stat: *mut c_void) -> i32 {
    match narrow(path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wstat64i32": extern "C" fn(*const u16, *mut c_void) -> i32)(
                p.as_ptr(),
                stat,
            )
        }
        None => {
            host!("ucrtbase.dll", "_stat64i32": extern "C" fn(*const c_char, *mut c_void) -> i32)(
                path, stat,
            )
        }
    }
}

pub extern "C" fn remove(path: *const c_char) -> i32 {
    match narrow(path) {
        Some(p) => host!("ucrtbase.dll", "_wremove": extern "C" fn(*const u16) -> i32)(p.as_ptr()),
        None => host!("ucrtbase.dll", "remove": extern "C" fn(*const c_char) -> i32)(path),
    }
}

pub extern "C" fn _wchmod(path: *const u16, mode: i32) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wchmod": extern "C" fn(*const u16, i32) -> i32)(p.ptr(), mode)
}

pub extern "C" fn _wutime64(path: *const u16, times: *mut c_void) -> i32 {
    let p = wide(path);
    host!("ucrtbase.dll", "_wutime64": extern "C" fn(*const u16, *mut c_void) -> i32)(
        p.ptr(),
        times,
    )
}

// The C++ library: `std::basic_filebuf::open` goes through `_Fiopen`.

const FIOPEN: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z";
const FIOPEN_WIDE: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z";

/// `_Fiopen(const wchar_t* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen_wide(path: *const u16, mode: i32, protection: i32) -> File {
    let p = wide(path);
    host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
        p.ptr(),
        mode,
        protection,
    )
}

/// `_Fiopen(const char* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen(path: *const c_char, mode: i32, protection: i32) -> File {
    match narrow(path) {
        Some(p) => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
                p.as_ptr(),
                mode,
                protection,
            )
        }
        None => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z": extern "C" fn(*const c_char, i32, i32) -> File)(
                path, mode, protection,
            )
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "files",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-file-*",
            "api-ms-win-core-processenvironment-*",
            "ucrtbase.dll",
            "api-ms-win-crt-stdio-*",
            "api-ms-win-crt-filesystem-*",
            "api-ms-win-crt-time-*",
            "msvcp140.dll",
        ],
        exports: vec![
            hle_export!(ReadFile),
            hle_export!(fread),
            hle_export!(CreateFileW),
            hle_export!(CreateFileA),
            hle_export!(CreateFile2),
            hle_export!(DeleteFileA),
            hle_export!(DeleteFileW),
            hle_export!(RemoveDirectoryW),
            hle_export!(SetFileAttributesW),
            hle_export!(GetFileAttributesA),
            hle_export!(CreateDirectoryW),
            hle_export!(GetFileAttributesW),
            hle_export!(GetFileAttributesExW),
            hle_export!(GetDiskFreeSpaceExW),
            hle_export!(GetDiskFreeSpaceW),
            hle_export!(FindFirstFileW),
            hle_export!(FindFirstFileExW),
            hle_export!(MoveFileExW),
            hle_export!(SetCurrentDirectoryA),
            hle_export!(_wfopen),
            hle_export!(_wfopen_s),
            hle_export!(_wfsopen),
            hle_export!(fopen),
            hle_export!(fopen_s),
            hle_export!(_open),
            hle_export!(_wopen),
            hle_export!(_wstat64),
            hle_export!(_stat64i32),
            hle_export!(remove),
            hle_export!(_wchmod),
            hle_export!(_wutime64),
            HleExport {
                name: FIOPEN,
                address: fiopen as *const () as usize,
            },
            HleExport {
                name: FIOPEN_WIDE,
                address: fiopen_wide as *const () as usize,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's synchronous reads retry a failed `ReadFile` forever: one
    /// read that keeps failing is counted in a row, warned of at 4, 8,
    /// 16..., and named in a load's report until it succeeds.
    #[test]
    fn one_read_failing_again_and_again_is_counted_in_a_row() {
        let mut f = Failures::default();
        let t = Instant::now();
        let said: Vec<u64> = (0..20).filter_map(|_| f.note(t, 0x100, 0x7000, 4096, Some(5))).collect();
        assert_eq!(said, [4, 8, 16]);
        let line = &f.lines(t)[0];
        assert!(line.starts_with("file reads: 20 ReadFile calls failed so far, the last 0 s ago (error 5)"), "{line}");
        assert!(line.contains("the read of 4096 bytes into 0x7000 (handle 0x100, error 5) has failed 20 times in a row"), "{line}");
        // Another read's success does not end the run; its own does.
        f.note(t, 0x100, 0x9000, 64, None);
        assert!(f.is_failing());
        f.note(t, 0x200, 0x7000, 4096, None);
        assert!(f.is_failing(), "different file handle does not clear this handle's failure");
        f.note(t, 0x100, 0x7000, 4096, None);
        assert!(!f.is_failing());
        assert!(!f.lines(t)[0].contains("in a row"));
    }

    #[test]
    fn failures_of_different_reads_are_not_in_a_row() {
        let mut f = Failures::default();
        let t = Instant::now();
        for i in 0..10 {
            assert_eq!(f.note(t, 0x100, 0x1000 * (i + 1), 512, Some(998)), None);
        }
        assert_eq!(Failures::default().lines(t), ["file reads: no ReadFile has failed"]);
    }

    /// Two threads' retry loops fail in turn: each read is followed on its own.
    #[test]
    fn two_reads_failing_in_turn_are_each_warned_of() {
        let mut f = Failures::default();
        let t = Instant::now();
        let said: Vec<u64> = (0..16u32)
            .filter_map(|i| f.note(t, 0x100, if i % 2 == 0 { 0x7000 } else { 0x9000 }, 4096, Some(5)))
            .collect();
        assert_eq!(said, [4, 4, 8, 8]);
        let line = &f.lines(t)[0];
        assert!(line.contains("into 0x7000 (handle 0x100, error 5) has failed 8 times in a row"), "{line}");
        assert!(line.contains("into 0x9000 (handle 0x100, error 5) has failed 8 times in a row"), "{line}");
    }

    /// One failure the title never retries is forgotten after 10 s, so
    /// the report stops naming it and it is cleared.
    #[test]
    fn a_failure_never_retried_is_forgotten() {
        let mut f = Failures::default();
        let t = Instant::now();
        f.note(t, 0x100, 0x7000, 4096, Some(5));
        f.note(t + Duration::from_secs(5), 0x100, 0x10000, 4096, None);
        assert!(f.is_failing(), "5 s on, still followed");
        f.note(t + Duration::from_secs(11), 0x100, 0x11000, 4096, None);
        assert!(!f.is_failing(), "11 s on, forgotten");
        let line = &f.lines(t + Duration::from_secs(11))[0];
        assert!(line.starts_with("file reads: 1 ReadFile calls failed so far, the last 11 s ago (error 5)"), "{line}");
        assert!(!line.contains("in a row"), "{line}");
    }

    /// `ERROR_HANDLE_EOF` and `ERROR_MORE_DATA` are normal outcomes, not retry livelocks.
    #[test]
    fn eof_and_more_data_are_not_counted_as_failures() {
        use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_MORE_DATA};
        let mut f = Failures::default();
        let t = Instant::now();
        for _ in 0..8 {
            assert_eq!(f.note(t, 0x100, 0x7000, 4096, Some(ERROR_HANDLE_EOF)), None);
            assert_eq!(f.note(t, 0x100, 0x8000, 4096, Some(ERROR_MORE_DATA)), None);
        }
        assert!(!f.is_failing());
        assert_eq!(f.lines(t), ["file reads: no ReadFile has failed"]);
    }

    /// Different file handles or error codes on the same buffer are tracked
    /// separately, not counted in a row together.
    #[test]
    fn different_errors_on_the_same_buffer_are_not_in_a_row() {
        let mut f = Failures::default();
        let t = Instant::now();
        for i in 0..6u32 {
            let err = if i % 2 == 0 { 5 } else { 998 };
            assert_eq!(f.note(t, 0x100, 0x7000, 4096, Some(err)), None, "each error only hit <= 3");
        }
        for i in 0..6u32 {
            let handle = if i % 2 == 0 { 0x200 } else { 0x300 };
            assert_eq!(f.note(t, handle, 0x7000, 4096, Some(5)), None, "each handle only hit <= 3");
        }
    }

    /// `waiting_lines` uses `try_lock` and never blocks when the lock is held.
    #[test]
    fn waiting_lines_does_not_block_when_lock_is_held() {
        let tracker = FailureTracker::new();
        let t = Instant::now();
        let _guard = tracker.state.lock().unwrap();
        let lines = tracker.waiting_lines(t);
        assert_eq!(
            lines,
            ["file reads: their lock is held by another thread; not looked at (that would wait)"]
        );
    }

    /// After a single failure, unrelated successful `ReadFile` calls skip the
    /// global mutex completely via the lock-free tag slots; a matching success
    /// clears `failing` once the map is empty.
    #[test]
    fn unrelated_successful_reads_do_not_lock_failures_mutex() {
        let tracker = FailureTracker::new();
        let t = Instant::now();
        tracker.record(t, 0x100, 0x7000, 4096, Some(5));
        assert!(tracker.failing.load(Ordering::Acquire));

        {
            // Hold the mutex: if an unrelated success tried to lock it, this would deadlock.
            let _guard = tracker.state.lock().unwrap();
            assert_eq!(tracker.record(t, 0x200, 0x9000, 65536, None), None);
            assert_eq!(tracker.record(t, 0x100, 0x7000, 2048, None), None);
        }

        // The matching read's success clears the tracked failure and resets `failing`.
        assert_eq!(tracker.record(t, 0x100, 0x7000, 4096, None), None);
        assert!(!tracker.failing.load(Ordering::Acquire));
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn host(path: &str) -> String {
        let out = translate(&w(path)).expect("a path on a mounted drive");
        assert_eq!(out.last(), Some(&0));
        String::from_utf16(&out[..out.len() - 1]).unwrap()
    }

    #[test]
    fn dotdot_stops_at_the_mount_root() {
        mount_at('Q', Path::new(r"C:\fake\mount"));
        assert_eq!(host(r"Q:\..\..\Windows\win.ini"), r"C:\fake\mount\Windows\win.ini");
        assert_eq!(host("Q:/a/../../b.txt"), r"C:\fake\mount\b.txt");
        assert_eq!(host(r"Q:..\x"), r"C:\fake\mount\x");
        // Paths without `..` are as before.
        assert_eq!(host(r"Q:\dir\file.bin"), r"C:\fake\mount\dir\file.bin");
        assert_eq!(host(r"Q:\dir\"), r"C:\fake\mount\dir\");
        assert_eq!(host("Q:name"), r"C:\fake\mount\name");
    }

    #[test]
    fn verbatim_drive_root_keeps_its_separator() {
        mount_at('S', Path::new(r"C:\"));
        let tail = r"\a\..".repeat(60);
        assert_eq!(host(&format!("S:{tail}")), r"\\?\C:\");
        assert_eq!(host(&format!(r"S:{tail}\x")), r"\\?\C:\x");
    }

    #[test]
    fn explicit_verbatim_on_a_unc_root() {
        mount_at('R', Path::new(r"\\server\share\pkg"));
        assert_eq!(host(r"\\?\R:\a.txt"), r"\\?\UNC\server\share\pkg\a.txt");
        mount_at('P', Path::new(r"\\?\C:\fake\long"));
        assert_eq!(host(r"\\?\P:\a/b.txt"), r"\\?\C:\fake\long\a\b.txt");
        mount_at('O', Path::new(r"C:\fake\plain"));
        assert_eq!(host(r"\\?\O:\a/b.txt"), r"\\?\C:\fake\plain\a\b.txt");
    }
}
