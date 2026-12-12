//! Where every thread is: `LARP_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_from_copy};

/// Reads `LARP_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("LARP_STACKS") else {
        return;
    };
    let times = delays(&list);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for at in times {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// The times of a `LARP_STACKS` list, sorted; a negative one is now. One
/// that is no number, or too large for a `Duration` (`inf`, `1e300`), is
/// said and left out.
fn delays(list: &str) -> Vec<std::time::Duration> {
    let mut times: Vec<_> = list
        .split(',')
        .filter_map(|t| {
            let at = t.trim().parse::<f64>().ok().filter(|s| !s.is_nan());
            let at = at.and_then(|s| std::time::Duration::try_from_secs_f64(s.max(0.0)).ok());
            if at.is_none() {
                tracing::warn!(time = t.trim(), "LARP_STACKS: not a time in seconds, left out");
            }
            at
        })
        .collect();
    times.sort();
    times
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// Maximum bytes copied from a suspended thread's stack (allocated once
/// before suspending any thread).
const MAX_STACK_COPY: usize = 512 * 1024;

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Ensures a suspended thread is always resumed as soon as the guard drops.
struct Suspended(HANDLE);

impl Suspended {
    fn suspend(thread: HANDLE) -> Option<Suspended> {
        // SAFETY: `thread` is an open handle for another thread of this process.
        let prev = unsafe { SuspendThread(thread) };
        (prev != u32::MAX).then_some(Suspended(thread))
    }
}

impl Drop for Suspended {
    fn drop(&mut self) {
        // SAFETY: pairs with `SuspendThread` in `Suspended::suspend`.
        unsafe { ResumeThread(self.0) };
    }
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context and a bounded copy of its stack are read into a
/// pre-allocated buffer; unwinding, symbol lookup and logging all run after
/// `ResumeThread`.
pub fn dump_stacks() {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, current_process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            GetCurrentProcess(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    // 16-byte aligned pre-allocated buffer (+16 bytes to preserve `rsp & 15`).
    let mut stack_buf = vec![0u128; (MAX_STACK_COPY + 16) / 16];
    eprintln!("larp: stacks of {} threads", ids.len());
    for id in ids {
        // Still a thread of this process: the id may have ended and gone to
        // another process's thread since the snapshot.
        let Some(thread) = crate::threads::open_own_thread(
            id,
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
        ) else {
            continue;
        };
        let (frames, (priority, base)) = frames_of(thread, current_process, &mut stack_buf);
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{i:<2} {}", locate(pc as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
fn frames_of(thread: HANDLE, current_process: HANDLE, stack_buf: &mut [u128]) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: `stack_buf` is valid for `stack_buf.len() * 16` contiguous bytes.
    let buf_bytes = unsafe {
        std::slice::from_raw_parts_mut(stack_buf.as_mut_ptr().cast::<u8>(), stack_buf.len() * 16)
    };
    let mut got_context = false;
    let mut copy_start = 0usize;
    let mut copy_len = 0usize;
    let mut align_off = 0usize;
    {
        // Only `ReadProcessMemory` and `GetThreadContext` run while the thread
        // is suspended: no allocations, no loader/unwinder locks, no logging.
        let Some(_suspended) = Suspended::suspend(thread) else {
            return (frames, (info.priority, info.base_priority));
        };
        let mut bounds = [0usize; 2];
        let mut bounds_read = 0usize;
        // SAFETY: reads `NT_TIB.StackBase` (+8) and `NT_TIB.StackLimit` (+0x10)
        // via `ReadProcessMemory` so an unmapped/exiting TEB returns an error
        // instead of faulting.
        let got_bounds = unsafe {
            ReadProcessMemory(
                current_process,
                info.teb.add(1).cast(),
                bounds.as_mut_ptr().cast(),
                size_of_val(&bounds),
                &mut bounds_read,
            ) != 0
                && bounds_read == size_of_val(&bounds)
        };
        // SAFETY: `thread` is suspended; `context.0` is 16-byte aligned.
        if unsafe { GetThreadContext(thread, &mut context.0) } != 0 {
            got_context = true;
            if got_bounds {
                let [high, low] = bounds;
                let rsp = context.0.Rsp as usize;
                if rsp >= low && rsp < high {
                    align_off = rsp & 15;
                    let want = (high - rsp).min(buf_bytes.len() - align_off).min(MAX_STACK_COPY);
                    let mut read = 0usize;
                    // SAFETY: copies at most `want` bytes from `rsp` into
                    // `buf_bytes[align_off..align_off + want]`; a bad page
                    // fails cleanly instead of faulting.
                    let ok = unsafe {
                        ReadProcessMemory(
                            current_process,
                            rsp as *const c_void,
                            buf_bytes.as_mut_ptr().add(align_off).cast(),
                            want,
                            &mut read,
                        )
                    };
                    if ok != 0 && read > 0 {
                        copy_start = rsp;
                        copy_len = read;
                    }
                }
            }
        }
    }
    if got_context {
        unwind_from_copy(
            context.0,
            copy_start,
            &buf_bytes[align_off..align_off + copy_len],
            &mut frames,
        );
    }
    (frames, (info.priority, info.base_priority))
}

fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::System::Threading::OpenThread;

    /// Calling `dump_stacks` repeatedly while another thread loops
    /// `LoadLibraryW("version.dll")` / `FreeLibrary` must not deadlock on
    /// the Windows loader lock or the inverted function table lock.
    ///
    /// Runs in a child process under a watchdog so a deadlock fails the
    /// test instead of hanging the test runner.
    #[test]
    fn dump_stacks_under_loader_lock_does_not_deadlock() {
        const CHILD_ENV: &str = "LARP_TEST_DUMP_STACKS_DEADLOCK_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            use std::sync::{
                Arc, Barrier,
                atomic::{AtomicBool, Ordering},
            };
            use windows_sys::Win32::Foundation::FreeLibrary;
            use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

            let stop = Arc::new(AtomicBool::new(false));
            let ready = Arc::new(Barrier::new(3));
            let mut workers = Vec::new();
            for _ in 0..2 {
                let stop = Arc::clone(&stop);
                let ready = Arc::clone(&ready);
                workers.push(std::thread::spawn(move || {
                    let dll: Vec<u16> = "version.dll\0".encode_utf16().collect();
                    ready.wait();
                    while !stop.load(Ordering::Relaxed) {
                        // SAFETY: NUL-terminated system DLL name; freed immediately if loaded.
                        let module = unsafe { LoadLibraryW(dll.as_ptr()) };
                        if !module.is_null() {
                            // SAFETY: module handle returned by LoadLibraryW above.
                            unsafe { FreeLibrary(module) };
                        }
                    }
                }));
            }
            ready.wait();
            for _ in 0..50 {
                dump_stacks();
            }
            stop.store(true, Ordering::Relaxed);
            for w in workers {
                w.join().expect("loader worker panicked");
            }
            return;
        }

        let exe = std::env::current_exe().expect("current test executable");
        let mut child = std::process::Command::new(exe)
            .args([
                "--exact",
                "stacks::tests::dump_stacks_under_loader_lock_does_not_deadlock",
            ])
            .env(CHILD_ENV, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child test process");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match child.try_wait().expect("poll child") {
                Some(status) => {
                    assert!(status.success(), "child process failed: {status}");
                    return;
                }
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("dump_stacks deadlocked under concurrent LoadLibraryW/FreeLibrary");
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    /// `frames_of` unwinds a live helper thread's stack from the copied
    /// snapshot after resuming it.
    #[test]
    fn frames_of_unwinds_from_copied_stack() {
        use std::sync::{Arc, Condvar, Mutex};

        let gate = Arc::new((Mutex::new((0u32, false)), Condvar::new()));
        let g = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            let (lock, cvar) = &*g;
            let mut state = lock.lock().unwrap();
            state.0 = tid;
            cvar.notify_all();
            while !state.1 {
                state = cvar.wait(state).unwrap();
            }
        });

        let tid = {
            let (lock, cvar) = &*gate;
            let mut state = lock.lock().unwrap();
            while state.0 == 0 {
                state = cvar.wait(state).unwrap();
            }
            state.0
        };
        // Give the helper a moment to enter the wait syscall.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let mut stack_buf = vec![0u128; (MAX_STACK_COPY + 16) / 16];
        // SAFETY: opens our own helper thread and closes the handle before returning.
        let (frames, _) = unsafe {
            let thread = OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                tid,
            );
            assert!(!thread.is_null(), "OpenThread failed");
            let out = frames_of(thread, GetCurrentProcess(), &mut stack_buf);
            CloseHandle(thread);
            out
        };

        {
            let (lock, cvar) = &*gate;
            let mut state = lock.lock().unwrap();
            state.1 = true;
            cvar.notify_all();
        }
        handle.join().expect("helper thread exited cleanly");

        assert!(
            frames.len() >= 3,
            "expected unwound call chain from copied stack, got {} frames: {frames:#x?}",
            frames.len()
        );
    }

    /// Times no `Duration` holds are left out (and said), not panicked on
    /// in the dumping thread; the rest are kept, in order.
    #[test]
    fn delays_skip_what_no_duration_holds() {
        assert_eq!(
            delays("2, inf, 1e300, x, -1, NaN, 0.5"),
            [Duration::ZERO, Duration::from_millis(500), Duration::from_secs(2)]
        );
    }
}
