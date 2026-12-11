//! Detours: our code in place of a title function, which stays callable.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! original:  <the instructions the jump displaced>
//!            jmp [rip+0]; <function + their length>
//! ```
//!
//! The relay and the copy lie in a page of ours within reach of a 32-bit
//! jump of the function (as the TLS thunks do, `crate::tls`); the hook may
//! lie anywhere. Calling `original` runs the function as it was: no
//! register is touched on either way, and from the end of the displaced
//! instructions on the function's frame and unwind data are its own (a
//! stack walk from inside it passes through the hook's frame to the
//! title's caller). The copy itself has no unwind data: a walk of a thread
//! caught in those few instructions reads it as a leaf.
//!
//! shortcut: there is no instruction decoder here. The caller names the
//! displaced bytes (whole instructions, five bytes or more, from the
//! disassembly of the one build the hook is for), and they are compared
//! with the image before anything is written, so another build is refused
//! and not broken. A moved instruction needs one thing changed, a
//! RIP-relative displacement, and the caller says where those lie.
//! Relative branches and calls cannot be displaced, nor can instructions
//! another branch of the function jumps to.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, followed by the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes a detour displaces: a five-byte jump can end inside an
/// instruction of up to fifteen.
const MAX_DISPLACED: usize = 19;
/// One detour's room in a page: the relay, the copy and the jump back.
const SLOT: usize = (JUMP_LEN + MAX_DISPLACED + JUMP_LEN).next_multiple_of(16);
const PAGE: usize = 0x1000;
/// How far from a function a page of an earlier detour may lie to serve it
/// too. A new page lies within 1 GiB (`crate::tls::near`), and a 32-bit
/// displacement reaches 2 GiB: the rest is for what the displaced
/// instructions address, elsewhere in the function's image.
const REACH: usize = 0x6000_0000;

/// Our pages and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error("a detour displaces 5 to {MAX_DISPLACED} bytes and a patch as many as it replaces, not {0}")]
    Length(usize),
    #[error("a displacement at {0} is not inside the displaced bytes")]
    Displacement(usize),
    #[error("the code at {0:#x} is not the code the hook was written for")]
    OtherCode(usize),
    #[error("no free page near {0:#x}")]
    NoRoom(usize),
    #[error("{0:#x} is out of reach of a 32-bit displacement")]
    Reach(usize),
    #[error("the code at {0:#x} cannot be made writable")]
    Protect(usize),
}

/// Puts `hook` in place of the function at `target`, whose first bytes are
/// `displaced`, and stores in `original` what to call for the function as
/// it was (same signature), before the first call can reach the hook.
/// `rip_relative` holds the offsets in `displaced` of the 32-bit
/// displacements of RIP-relative operands. On an error the function is as
/// it was.
///
/// # Safety
/// `target` is the start of a function in mapped code whose first
/// `displaced.len()` bytes are whole instructions that no branch targets and
/// that hold no relative branch; `hook` has the function's signature and
/// lives as long as the process; no thread is executing those bytes (the
/// write over them is not atomic: detours go in before the title runs).
pub unsafe fn detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    let len = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    // `len` is 5 or more here, so `len - 4` does not wrap.
    if let Some(&at) = rip_relative.iter().find(|&&at| at > len - 4) {
        return Err(DetourError::Displacement(at));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != displaced {
        return Err(DetourError::OtherCode(target));
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let copy = relay + JUMP_LEN;

    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &at in rip_relative {
        // The operand is where it was; the instruction is not.
        let field = JUMP_LEN + at;
        let old = i32::from_le_bytes(code[field..field + 4].try_into().expect("four bytes"));
        let aimed = (target + at + 4).wrapping_add_signed(old as isize);
        let new = i32::try_from(aimed as i64 - (copy + at + 4) as i64)
            .map_err(|_| DetourError::Reach(aimed))?;
        code[field..field + 4].copy_from_slice(&new.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + len) as u64).to_le_bytes());
    let jump = i32::try_from(relay as i64 - (target + 5) as i64)
        .map_err(|_| DetourError::Reach(relay))?;

    // SAFETY: our page, executable whenever a detour in it can run (other
    // slots of it may be running now); then the function's first bytes, by
    // contract, made writable for the jump and given their protection back.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
        let prior = original.load(Ordering::Acquire);
        pages[index].1 = used + SLOT;
        original.store(copy, Ordering::Release);

        // The jump, and traps over what is left of the last instruction.
        if let Err(err) = write_code(target, &jump_over(jump, len)) {
            original.store(prior, Ordering::Release);
            pages[index].1 = used;
            return Err(err);
        }
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        relay = format_args!("{relay:#x}"),
        hook = format_args!("{hook:#x}"),
        "detour: placed"
    );
    Ok(())
}

/// The 32-bit displacement that takes a five-byte jump or call at `target`
/// to `hook`: to the hook itself where it is in reach, else to a relay
/// (`jmp [rip+0]; <hook>`) in a page of ours near `target`.
fn reach(target: usize, hook: usize) -> Result<i32, DetourError> {
    let aim = |to: usize| i32::try_from(to as i64 - (target + 5) as i64).ok();
    if let Some(jump) = aim(hook) {
        return Ok(jump);
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let jump = aim(relay).ok_or(DetourError::Reach(relay))?;
    let mut code = Vec::with_capacity(JUMP_LEN);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: our page, executable whenever a detour in it can run.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
    }
    pages[index].1 = used + SLOT;
    Ok(jump)
}

/// Puts `hook` in place of the function at `target` for good: the
/// function's entry jumps to the hook (directly, or through a relay in a
/// page of ours when the hook is out of a 32-bit jump's reach) and nothing
/// that can run the function as it was is kept. `entry` names the
/// function's first bytes, compared with the image before anything is
/// written, so another build is refused and not broken. On an error the
/// function is as it was.
///
/// The bytes the jump covers are never run again, so unlike [`detour`]'s
/// they may hold a relative call or branch, or a RIP-relative operand. What
/// is still required: `entry` is whole instructions of five bytes or more
/// (the jump's five, with traps over the rest of the last), no thread is
/// inside them while they are written, and the function is at least as long
/// as the jump.
///
/// # Safety
/// `target` is the start of a function in mapped code, at least five bytes
/// long, whose first bytes are `entry`; `hook` has the function's signature
/// and does all the function did that its callers rely on, and lives as long
/// as the process; no thread is executing those bytes (replacements go in
/// before the title runs).
pub unsafe fn replace(target: usize, entry: &[u8], hook: usize) -> Result<(), DetourError> {
    let len = entry.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != entry {
        return Err(DetourError::OtherCode(target));
    }
    let jump = reach(target, hook)?;
    // SAFETY: the function's first bytes, by contract.
    unsafe { write_code(target, &jump_over(jump, len))? };
    tracing::trace!(
        target = format_args!("{target:#x}"),
        hook = format_args!("{hook:#x}"),
        "replacement: placed"
    );
    Ok(())
}

/// Makes the call at `target` (the five bytes `old`: `E8` and a 32-bit
/// displacement) call `hook` in place of the function it named; the
/// arguments and the return are the instruction's own, so `hook` has the
/// signature of the function it stands in for at this one site. On an error
/// the code is as it was.
///
/// # Safety
/// `target` is a direct call in mapped code whose bytes are `old`; `hook`
/// may be called there and lives as long as the process; no thread is
/// executing those bytes (they go in before the title runs).
pub unsafe fn call_site(target: usize, old: &[u8; 5], hook: usize) -> Result<(), DetourError> {
    if old[0] != 0xE8 {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let to = reach(target, hook)?;
    let mut new = [0xE8u8; 5];
    new[1..].copy_from_slice(&to.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, old, &new) }
}

/// `len` zeroed, writable bytes of ours that a 32-bit displacement in code
/// near `target` reaches, for a table of the title's moved out of its
/// image ([`patch`] then aims the instructions that address it). Never
/// freed.
pub fn near_data(target: usize, len: usize) -> Result<usize, DetourError> {
    crate::tls::near_block(target, 0, len).map(|p| p as usize).map_err(|_| DetourError::NoRoom(target))
}

/// Writes `new` over the bytes `old` of title code at `target` (whole
/// instructions of the same length). On an error the code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions, and
/// `new` is code that may stand there; no thread is executing those bytes
/// (patches go in before the title runs).
pub unsafe fn patch(target: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
    let len = old.len();
    if len == 0 || new.len() != len {
        return Err(DetourError::Length(new.len()));
    }
    // SAFETY: mapped code, by contract.
    unsafe {
        if std::slice::from_raw_parts(target as *const u8, len) != old {
            return Err(DetourError::OtherCode(target));
        }
        write_code(target, new)
    }
}

/// A five-byte `jmp rel32` with traps over the rest of `len` bytes.
fn jump_over(jump: i32, len: usize) -> Vec<u8> {
    let mut bytes = vec![0xCC; len];
    bytes[0] = 0xE9;
    bytes[1..5].copy_from_slice(&jump.to_le_bytes());
    bytes
}

/// Writes `bytes` over code at `at`. Each page of the range is made
/// writable for the write and given its own protection back: the range
/// can span pages of different protections. On an error nothing is written.
///
/// # Safety
/// `at..at + bytes.len()` is mapped code no thread is running.
pub(crate) unsafe fn write_code(at: usize, bytes: &[u8]) -> Result<(), DetourError> {
    let end = at + bytes.len();
    let mut changed: Vec<(usize, usize, u32)> = Vec::with_capacity(2);
    // SAFETY: pages of the caller's range: made writable one by one, and
    // each given back the protection it had.
    unsafe {
        let give_back = |changed: &[(usize, usize, u32)]| {
            for &(from, len, protection) in changed {
                let mut was = 0u32;
                if VirtualProtect(from as *const _, len, protection, &mut was) == 0 {
                    tracing::warn!(
                        address = format_args!("{from:#x}"),
                        protection = format_args!("{protection:#x}"),
                        error = %std::io::Error::last_os_error(),
                        "write_code: VirtualProtect restore failed"
                    );
                }
            }
        };
        let mut from = at;
        while from < end {
            let to = ((from & !(PAGE - 1)) + PAGE).min(end);
            let mut protection = 0u32;
            if VirtualProtect(from as *const _, to - from, PAGE_EXECUTE_READWRITE, &mut protection) == 0 {
                give_back(&changed);
                return Err(DetourError::Protect(at));
            }
            changed.push((from, to - from, protection));
            from = to;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        give_back(&changed);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
    }
    Ok(())
}

/// Puts `stub` (position-independent code that ends in `ret` and leaves
/// every register the title's code at `target` still needs) in a page of
/// ours near `target` and writes a call to it over the instructions `old`
/// there (whole instructions, five bytes or more; what is left of them
/// becomes no-ops). The stub does what `old` did, and more. On an error the
/// code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions that no
/// branch enters but at their first; `stub` may run in their place; no
/// thread is executing those bytes (stubs go in before the title runs).
pub unsafe fn call_stub(target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    if !(5..=MAX_DISPLACED).contains(&old.len()) {
        return Err(DetourError::Length(old.len()));
    }
    if stub.len() > SLOT {
        return Err(DetourError::Length(stub.len()));
    }
    // Another build's code takes no slot of a page of ours.
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, old.len()) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let at = {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
        let index = match pages.iter().position(serves) {
            Some(index) => index,
            None => {
                let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
                pages.push((page as usize, 0));
                pages.len() - 1
            }
        };
        let (page, used) = pages[index];
        // SAFETY: our page, executable whenever code in it can run.
        unsafe {
            let mut was = 0u32;
            if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut was) == 0 {
                return Err(DetourError::Protect(page));
            }
            std::ptr::copy_nonoverlapping(stub.as_ptr(), (page + used) as *mut u8, stub.len());
            VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut was);
            FlushInstructionCache(GetCurrentProcess(), (page + used) as *const _, stub.len());
        }
        pages[index].1 = used + SLOT;
        page + used
    };
    let to = i32::try_from(at as i64 - (target + 5) as i64).map_err(|_| DetourError::Reach(at))?;
    let mut new = vec![0x90u8; old.len()];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&to.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, old, &new) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualQuery,
    };

    /// Tests that take pages from [`PAGES`] hold this, so that one can
    /// compare it before and after.
    pub(crate) static PAGES_LOCK: Mutex<()> = Mutex::new(());

    /// `pages` fresh read-write pages of ours, released on drop.
    pub(crate) struct Pages(pub(crate) usize);
    impl Pages {
        pub(crate) fn new(pages: usize) -> Pages {
            // SAFETY: a fresh allocation.
            let at = unsafe { VirtualAlloc(std::ptr::null(), pages * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
            assert!(!at.is_null());
            Pages(at as usize)
        }
        pub(crate) fn protect(&self, page: usize, protection: u32) {
            let mut old = 0;
            // SAFETY: a page of ours.
            assert_ne!(unsafe { VirtualProtect((self.0 + page * PAGE) as *const _, PAGE, protection, &mut old) }, 0);
        }
        pub(crate) fn protection(&self, page: usize) -> u32 {
            // SAFETY: plain data, filled by VirtualQuery.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a query of our own page.
            unsafe { VirtualQuery((self.0 + page * PAGE) as *const _, &mut info, size_of_val(&info)) };
            info.Protect
        }
    }
    impl Drop for Pages {
        fn drop(&mut self) {
            // SAFETY: our allocation.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_displacement_offset_near_the_top_is_refused_not_overflowed() {
        let original = AtomicUsize::new(0);
        // SAFETY: refused before anything is read or written.
        let placed = unsafe { detour(0x1000, &[0x90; 5], &[usize::MAX - 1], 0, &original) };
        assert!(matches!(placed, Err(DetourError::Displacement(_))));
        // The last field that fits is still checked against the code, not refused.
        // SAFETY: as above, refused at the code comparison on our own bytes.
        let code = [0x90u8; 8];
        let placed = unsafe { detour(code.as_ptr() as usize, &[0xCC; 8], &[4], 0, &original) };
        assert!(matches!(placed, Err(DetourError::OtherCode(_))));
    }

    /// A patch across two pages gives each page its own protection back.
    #[test]
    fn a_patch_across_pages_keeps_each_pages_protection() {
        let pages = Pages::new(2);
        let target = pages.0 + PAGE - 3;
        // SAFETY: our pages, writable now.
        unsafe { std::ptr::copy_nonoverlapping([1u8, 2, 3, 4, 5, 6].as_ptr(), target as *mut u8, 6) };
        pages.protect(0, PAGE_EXECUTE_READ);
        pages.protect(1, PAGE_READONLY);
        // SAFETY: our pages, which nothing runs.
        unsafe { patch(target, &[1, 2, 3, 4, 5, 6], &[7, 8, 9, 10, 11, 12]) }.unwrap();
        // SAFETY: readable pages of ours.
        assert_eq!(unsafe { std::slice::from_raw_parts(target as *const u8, 6) }, [7, 8, 9, 10, 11, 12]);
        assert_eq!(pages.protection(0), PAGE_EXECUTE_READ);
        assert_eq!(pages.protection(1), PAGE_READONLY);
    }

    /// Code that is not the expected code takes no slot of a page of ours.
    #[test]
    fn a_refused_call_stub_takes_no_slot() {
        let _lock = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pages = Pages::new(1);
        // SAFETY: our page.
        unsafe { std::ptr::copy_nonoverlapping([1u8, 2, 3, 4, 5].as_ptr(), pages.0 as *mut u8, 5) };
        let before = PAGES.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // SAFETY: our page, which nothing runs; refused.
        let placed = unsafe { call_stub(pages.0, &[9, 9, 9, 9, 9], &[0xC3]) };
        assert!(matches!(placed, Err(DetourError::OtherCode(_))));
        assert_eq!(*PAGES.lock().unwrap_or_else(|e| e.into_inner()), before);
    }

    /// A failed code write leaves `original` and the relay page's used offset
    /// as they were.
    #[test]
    fn a_failed_write_in_detour_restores_original_and_slot() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, UnmapViewOfFile,
        };

        let _lock = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: anonymous read-only view; VirtualProtect to RWX fails with ACCESS_DENIED.
        let (mapping, view) = unsafe {
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE as u32,
                std::ptr::null(),
            );
            assert!(!mapping.is_null());
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, PAGE);
            assert!(!view.Value.is_null());
            (mapping, view)
        };
        let used_before: usize = PAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|&(_, used)| used)
            .sum();
        let original = AtomicUsize::new(0x1234);
        // SAFETY: readable view; write_code fails at VirtualProtect before writing.
        let placed = unsafe { detour(view.Value as usize, &[0u8; 5], &[], 0x5678, &original) };
        let used_after: usize = PAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|&(_, used)| used)
            .sum();
        // SAFETY: unmaps our view and closes our mapping handle.
        unsafe {
            UnmapViewOfFile(view);
            CloseHandle(mapping);
        }
        assert!(matches!(placed, Err(DetourError::Protect(_))));
        assert_eq!(original.load(Ordering::Acquire), 0x1234);
        assert_eq!(used_after, used_before);
    }
}
