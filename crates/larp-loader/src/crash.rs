//! Names the faulting code when title code crashes.
//!
//! A vectored handler sees every exception first, so it only prints the
//! kinds that end a process (access violations and the like, and
//! breakpoints: titles assert with `int3`, fatal without a debugger) as
//! first-chance, since a handler may still take them (ntdll's loader does
//! with its own probes). What nobody handles, of any kind (an uncaught C++
//! exception too), is reported from the unhandled-exception filter
//! (`report_unhandled`, which the runtime calls ahead of the title's own)
//! and appended to the crash log, with the title's last debug output, which
//! often states the reason. Panics of ours go to the crash log too.

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};

use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, IMAGE_RUNTIME_FUNCTION_ENTRY,
    IMAGE_RUNTIME_FUNCTION_ENTRY_0, M128A, ReadProcessMemory, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadStackLimits};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// The file crash reports are appended to, besides being printed.
static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: std::path::PathBuf) {
    if LOG.set(file).is_ok() {
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            print(info);
            append_to_log(&format!(
                "larp: panic on thread {:?}: {info}\n{}",
                std::thread::current().name().unwrap_or("?"),
                title_output()
            ));
        }));
    }
}

/// Appends a failure that is not an exception (the host GPU's) to the crash
/// log, with the title's last debug output, and prints it.
pub fn log_crash(text: &str) {
    let text = format!("{text}
{}", title_output());
    eprint!("{text}");
    append_to_log(&text);
}

fn append_to_log(text: &str) {
    use std::io::Write;
    let Some(file) = LOG.get() else { return };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(file);
    if let Ok(mut f) = opened {
        let _ = write!(f, "unix time {now}, process {}\n{text}\n", std::process::id());
    }
}

/// The title's last lines of debug output, kept for crash reports.
static SAID: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const SAID_LINES: usize = 8;

/// Keeps a line of the title's debug output for the next crash report.
pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

/// The kept lines, one per report line; nothing if another thread holds
/// them (it may be the one that faulted).
fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter().map(|l| format!("  title said: {l}\n")).collect()
}

/// Installs the handlers; call once before running title code.
pub fn report_crashes() {
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        unsafe { report_unhandled(info) };
        EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: registers handlers that only read the exception they are
    // given; the title's own filter, once it sets one, takes the place of
    // ours and calls `report_unhandled` first.
    unsafe {
        AddVectoredExceptionHandler(0, Some(handler));
        SetUnhandledExceptionFilter(Some(filter));
    }
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

/// What the vectored handler reports as it happens.
const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

/// Console CPUs are Zen 2: titles use AMD-only instructions Intel CPUs
/// lack. Does their job instead: `clzero` (`0f 01 fc`) zeroes the 64-byte
/// line at `rax`; `monitorx`/`mwaitx` (`0f 01 fa`/`fb`) are wait hints, so
/// a spin loop around them works with mwaitx as a yield.
unsafe fn emulate_amd_only(info: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers; the faulting
    // instruction's bytes are readable, as the CPU just fetched them.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        let context = &mut *(*info).ContextRecord;
        if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
            return false;
        }
        let code = context.Rip as *const u8;
        match code.cast::<[u8; 3]>().read_unaligned() {
            [0x0f, 0x01, 0xfc] => ((context.Rax & !63) as *mut u8).write_bytes(0, 64),
            [0x0f, 0x01, 0xfa] => {}
            [0x0f, 0x01, 0xfb] => std::thread::yield_now(),
            _ => {
                // Only bytes inside the faulting instruction's page are read: the next page may
                // not be mapped.
                let room = 0x1000 - (context.Rip as usize & 0xfff);
                let mut bytes = [0u8; 32];
                let n = room.min(bytes.len());
                std::ptr::copy_nonoverlapping(code, bytes.as_mut_ptr(), n);
                if let Some(pass) = clwb_loop(&bytes[..n]) {
                    // A whole write-back loop in one exception (see `clwb_loop`).
                    let limit = *gpr(context, pass.limit);
                    let base = gpr(context, pass.base);
                    *base = if *base <= limit {
                        base.wrapping_add(((limit - *base) / 64 + 1) * 64)
                    } else {
                        base.wrapping_add(64)
                    };
                    let flags = cmp_flags(*base, limit);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flags;
                    context.Rip += pass.len as u64;
                    return true;
                }
                if n >= 15
                    && let Some(len) = clwb_len(bytes[..15].try_into().unwrap_or([0; 15]))
                {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    context.Rip += len as u64;
                    return true;
                }
                let Some(len) = sse4a(code, &mut context.Anonymous.FltSave.XmmRegisters) else {
                    return false;
                };
                context.Rip += len as u64;
                return true;
            }
        }
        context.Rip += 3;
    }
    true
}

/// `clwb m8` (`66 [rex] 0f ae /6`, a memory operand), which Intel CPUs before
/// Ice Lake lack: its length, or `None` for any other instruction.
fn clwb_len(code: [u8; 15]) -> Option<usize> {
    let at = if code[1] & 0xf0 == 0x40 { 2 } else { 1 };
    if code[0] != 0x66 || code[at] != 0x0f || code[at + 1] != 0xae {
        return None;
    }
    let modrm = code[at + 2];
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut len = at + 3;
    let mut base = rm;
    if rm == 4 {
        base = code[len] & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    Some(len)
}

/// A `clwb` write-back loop as the title's compilers build it, one cache line a
/// pass (`base` and `limit` any registers):
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit
///      jbe  top
/// ```
///
/// An exception costs about a microsecond and the title writes back whole
/// buffers this way while it loads, so the loop is done in one: `clwb` has
/// nothing to do on the PC, `base` ends past `limit` as the last pass leaves it.
struct ClwbLoop {
    base: u8,
    limit: u8,
    /// Bytes from `clwb` to the instruction after `jbe`.
    len: usize,
}

fn clwb_loop(code: &[u8]) -> Option<ClwbLoop> {
    // clwb [base]: 66 [40|41] 0f ae, ModRM mod 00, reg 6, no SIB or displacement.
    let (rex, at) = match code.get(1)? {
        0x40 | 0x41 => (code[1], 2),
        _ => (0, 1),
    };
    if *code.first()? != 0x66 || code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let rm = modrm & 7;
    if modrm >> 6 != 0 || (modrm >> 3) & 7 != 6 || rm == 4 || rm == 5 {
        return None;
    }
    let base = rm | (rex & 1) << 3;
    // add base, 0x40: REX.W(+B) 83 /0 ib.
    let add = at + 3;
    if *code.get(add..add + 4)? != [0x48 | base >> 3, 0x83, 0xc0 | (base & 7), 0x40] {
        return None;
    }
    // cmp base, limit: REX.W 39 /r with base in r/m.
    let cmp = add + 4;
    let &[cmp_rex @ 0x48..=0x4f, 0x39, cmp_modrm] = code.get(cmp..cmp + 3)? else {
        return None;
    };
    if cmp_modrm >> 6 != 3 || (cmp_modrm & 7 | (cmp_rex & 1) << 3) != base {
        return None;
    }
    let limit = (cmp_modrm >> 3) & 7 | (cmp_rex & 4) << 1;
    // jbe top.
    let jump = cmp + 3;
    let len = jump + 2;
    if *code.get(jump)? != 0x76 || i64::from(*code.get(jump + 1)? as i8) != -(len as i64) {
        return None;
    }
    (limit != base).then_some(ClwbLoop { base, limit, len })
}

/// The general register numbered `n` as instructions encode it.
fn gpr(context: &mut CONTEXT, n: u8) -> &mut u64 {
    match n & 15 {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        _ => &mut context.R15,
    }
}

/// The status flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF) as `EFLAGS` bits.
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    u32::from(a < b)
        | u32::from((r as u8).count_ones().is_multiple_of(2)) << 2
        | (((a ^ b ^ r) >> 4) as u32 & 1) << 4
        | u32::from(r == 0) << 6
        | ((r >> 63) as u32) << 7
        | ((((a ^ b) & (a ^ r)) >> 63) as u32) << 11
}
const CMP_FLAGS: u32 = 0x8d5;

/// SSE4a's `extrq`/`insertq` (register forms, the only ones there are) on
/// the saved XMM registers; returns the instruction's length.
unsafe fn sse4a(code: *const u8, xmm: &mut [M128A; 16]) -> Option<usize> {
    // SAFETY: the caller's code bytes are readable up to the instruction's end.
    let b = |i: usize| unsafe { code.add(i).read() };
    let prefix = b(0);
    let (rex, at) = if b(1) & 0xf0 == 0x40 {
        (b(1), 2)
    } else {
        (0, 1)
    };
    if !matches!(prefix, 0x66 | 0xf2) || b(at) != 0x0f || !matches!(b(at + 1), 0x78 | 0x79) {
        return None;
    }
    let modrm = b(at + 2);
    if modrm >> 6 != 3 {
        return None;
    }
    let dst = usize::from((modrm >> 3) & 7 | (rex & 4) << 1);
    let src = usize::from(modrm & 7 | (rex & 1) << 3);
    let immediate = b(at + 1) == 0x78;
    let (fields, len) = if immediate {
        ((b(at + 3), b(at + 4)), at + 5)
    } else {
        // extrq reads its fields from src's low half, insertq from its high.
        let f = if prefix == 0x66 { xmm[src].Low } else { xmm[src].High as u64 };
        ((f as u8, (f >> 8) as u8), at + 3)
    };
    let (n, at_bit) = (u32::from(fields.0 & 63), u32::from(fields.1 & 63));
    let bits = if n == 0 { 64 } else { n };
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    if prefix == 0x66 {
        // extrq: register form takes its fields from src, works on dst.
        if immediate && (modrm >> 3) & 7 != 0 {
            return None;
        }
        let target = if immediate { src } else { dst };
        xmm[target].Low = (xmm[target].Low >> at_bit) & mask;
    } else {
        let value = (xmm[src].Low & mask) << at_bit;
        xmm[dst].Low = xmm[dst].Low & !(mask << at_bit) | value;
    }
    Some(len)
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passes valid exception pointers.
    if unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let r = unsafe { crate::console_insn::emulate(&mut *(*info).ContextRecord) };
        if r != 0 {
            return r;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(info) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    if FATAL.contains(&unsafe { (*(*info).ExceptionRecord).ExceptionCode }) {
        // SAFETY: as above.
        unsafe { report("first-chance exception", info, false) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// For an unhandled-exception filter: reports the exception that is about
/// to end the process, and appends it to the crash log.
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
pub unsafe fn report_unhandled(info: *const EXCEPTION_POINTERS) {
    // SAFETY: forwarded from the caller.
    unsafe { report("unhandled exception", info, true) };
}

/// The bytes at `at` as hex, as many as the longest x86 instruction (15),
/// but none past the end of `at`'s page: the next page may not be mapped.
/// For an instruction the CPU refused, they name it (`0f 01 fd` is
/// `rdpru`), which the address alone does not.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(at: usize) -> String {
    let n = (0x1000 - (at & 0xfff)).min(15);
    // SAFETY: `n` bytes from `at` stay inside its page, which the caller
    // says is readable.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, n) };
    let hex: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    hex.join(" ")
}

/// MSVC's code for a C++ `throw`, and its magic first parameter.
const CPP_EXCEPTION: i32 = 0xE06D_7363_u32 as i32;
const CPP_MAGIC: usize = 0x1993_0520;

/// What a C++ throw threw: the decorated name of its type, then its value
/// where that names the cause (an integer, e.g. an HRESULT; a standard
/// exception's message).
///
/// # Safety
/// `p` are the parameters of a live MSVC throw (`p[0]` the magic).
unsafe fn thrown(p: &[usize]) -> String {
    // SAFETY: the throw's ThrowInfo, its RVAs relative to `p[3]`: catchable
    // type array at +12 (count, then type RVAs), each type's descriptor at
    // +4, whose decorated name starts at +16; the object is at `p[1]`.
    unsafe {
        let rva = |at: usize| (at as *const u32).read_unaligned() as usize;
        let types = p[3] + rva(p[2] + 12);
        let name = |i: usize| {
            let descriptor = p[3] + rva(p[3] + rva(types + 4 + 4 * i) + 4);
            std::ffi::CStr::from_ptr((descriptor + 16) as *const std::ffi::c_char)
                .to_string_lossy()
        };
        let first = name(0);
        let value = match &*first {
            // int, unsigned, long (HRESULT), unsigned long
            ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
                format!(" = {:#010x}", (p[1] as *const u32).read_unaligned())
            }
            // std::exception keeps its message after the table pointer.
            _ if (0..rva(types)).any(|i| name(i) == ".?AVexception@std@@") => {
                let message = (p[1] as *const *const std::ffi::c_char).add(1).read();
                if message.is_null() {
                    String::new()
                } else {
                    format!(": {}", std::ffi::CStr::from_ptr(message).to_string_lossy())
                }
            }
            _ => String::new(),
        };
        format!("{first}{value}")
    }
}

/// # Safety
/// See [`report_unhandled`].
unsafe fn report(what: &str, info: *const EXCEPTION_POINTERS, to_file: bool) {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
        let kind = match p[0] {
            0 => "read",
            1 => "write",
            _ => "execute",
        };
        format!(" ({kind} {:#x}: {})", p[1], memory_at(p[1]))
    } else if code == CPP_EXCEPTION && record.NumberParameters >= 4 && p[0] == CPP_MAGIC {
        // SAFETY: a live MSVC throw.
        format!(" (C++ {} thrown)", unsafe { thrown(&p) })
    } else if code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION {
        // SAFETY: the CPU refused the instruction at `at`, so it fetched it.
        format!(" (code {})", unsafe { instruction_bytes(at) })
    } else {
        String::new()
    };
    // Printed line by line (a fault while unwinding must not lose the
    // lines before it), and kept for the file.
    let mut text = String::new();
    let mut line = |l: String| {
        eprintln!("{l}");
        text.push_str(&l);
        text.push('\n');
    };
    line(format!(
        "larp: {what} {:#010x} at {}{detail}",
        code as u32,
        locate(at)
    ));
    line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (i, pc) in unwind(*context).into_iter().enumerate() {
        line(format!("  #{i:<2} {}", locate(pc as usize)));
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003 {
        if let Some(index) = crate::tls::title_tls_index() {
            let array: usize;
            // SAFETY: the thread's TLS array pointer, a plain load.
            unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
            // SAFETY: the array has the title's slot; its block, if the
            // thread has one, is larger than the words read.
            let block = if array == 0 { 0 } else { unsafe { ((array + index as usize * 8) as *const usize).read() } };
            if block != 0 {
                // SAFETY: as above.
                let words: Vec<String> =
                    (0x180..0x1D0).step_by(8).map(|at| format!("{:#x}", unsafe { ((block + at) as *const u64).read() })).collect();
                line(format!("  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}", words.join(" ")));
                #[cfg(feature = "diagnostics")]
                line(crate::tls_watch::at_assertion(block));
            }
        }
    }
    if to_file {
        let said = title_output();
        eprint!("{said}");
        text.push_str(&said);
        append_to_log(&text);
    }
}

/// Return addresses of the faulting thread's frames, from the faulting
/// instruction up, by the unwind data of each image (the Windows loader
/// registered it for title images too). Code without unwind data (our
/// thunks, leaf functions) is taken to have its return address at `rsp`.
pub(crate) fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// A `CONTEXT` at the 16-byte alignment the unwind and capture functions need.
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// [`unwind`] for any thread of the process, its stack being `low..high`;
/// pushes no more than `MAX_FRAMES`, so it does not allocate when `frames`
/// has that capacity (another thread may be suspended holding the heap).
pub(crate) fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // `RtlVirtualUnwind` writes the context with 16-byte aligned stores, and
    // windows-sys declares `CONTEXT` without that alignment: a by-value copy on
    // the stack can land 8 bytes off and fault (seen in a debug build).
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        // Stop where reading the stack would fault inside this handler.
        let rsp = context.Rsp as usize;
        if rsp < low || rsp.checked_add(8).is_none_or(|end| end > high) {
            break;
        }
        let mut image = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            // SAFETY: `rsp` is inside this thread's stack.
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// Reads `dst.len()` bytes from `addr` in the current process using
/// `ReadProcessMemory`, returning `false` cleanly instead of faulting on
/// unmapped, guard, or unreadable pages.
fn read_process_mem(addr: usize, dst: &mut [u8]) -> bool {
    if dst.is_empty() {
        return true;
    }
    let mut read = 0usize;
    // SAFETY: kernel-checked read from our own process into our initialized buffer.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const std::ffi::c_void,
            dst.as_mut_ptr().cast(),
            dst.len(),
            &mut read,
        )
    };
    ok != 0 && read == dst.len()
}

/// Reads a PE32+ image's `SizeOfImage` from its headers at `base` via `ReadProcessMemory`.
fn pe_image_size(base: usize) -> Option<usize> {
    let mut dos = [0u8; 64];
    if !read_process_mem(base, &mut dos) || &dos[0..2] != b"MZ" {
        return None;
    }
    let lfanew = u32::from_le_bytes(dos[60..64].try_into().ok()?) as usize;
    if !(0x40..=0x10_000).contains(&lfanew) {
        return None;
    }
    // `PE\0\0` (4) + COFF header (20) + Optional header through `SizeOfImage` at +56 (60) = 84 bytes.
    let mut nt = [0u8; 84];
    let nt_addr = base.checked_add(lfanew)?;
    if !read_process_mem(nt_addr, &mut nt) || &nt[0..4] != b"PE\0\0" {
        return None;
    }
    if u16::from_le_bytes([nt[24], nt[25]]) != 0x020b {
        return None;
    }
    let size = u32::from_le_bytes(nt[80..84].try_into().ok()?) as usize;
    (size >= 0x1000 && base.checked_add(size).is_some()).then_some(size)
}

/// Pins a loaded module by an address inside it so its `.pdata`/`.xdata`
/// cannot be unmapped while we inspect it.
struct PinnedModule {
    module: HMODULE,
    base: usize,
    size: usize,
}

impl PinnedModule {
    fn pin(address: usize) -> Option<PinnedModule> {
        let mut module: HMODULE = std::ptr::null_mut();
        // SAFETY: increments the module's reference count when `address`
        // falls inside a loaded image; balanced by `FreeLibrary` on drop.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                address as *const u16,
                &mut module,
            )
        };
        if ok == 0 || module.is_null() {
            return None;
        }
        // Construct immediately so any early return still balances the refcount on drop.
        let mut pinned = PinnedModule {
            module,
            base: module as usize,
            size: 0,
        };
        let size = pe_image_size(pinned.base)?;
        if address < pinned.base || address >= pinned.base.checked_add(size)? {
            return None;
        }
        pinned.size = size;
        Some(pinned)
    }

    fn base(&self) -> usize {
        self.base
    }

    fn size(&self) -> usize {
        self.size
    }

    fn view(&self) -> ImageView {
        ImageView {
            base: self.base,
            size: self.size,
        }
    }
}

impl Drop for PinnedModule {
    fn drop(&mut self) {
        // SAFETY: balances the reference acquired in `PinnedModule::pin`.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.module) };
    }
}

/// Bounded, fault-safe read-only view over a pinned PE image (or test buffer).
#[derive(Clone, Copy)]
struct ImageView {
    base: usize,
    size: usize,
}

impl ImageView {
    fn read_rva(&self, rva: u32, dst: &mut [u8]) -> bool {
        let off = rva as usize;
        let Some(end_off) = off.checked_add(dst.len()) else {
            return false;
        };
        if end_off > self.size {
            return false;
        }
        let Some(addr) = self.base.checked_add(off) else {
            return false;
        };
        read_process_mem(addr, dst)
    }

    fn read_runtime_function(&self, rva: u32) -> Option<IMAGE_RUNTIME_FUNCTION_ENTRY> {
        let mut buf = [0u8; 12];
        if !self.read_rva(rva, &mut buf) {
            return None;
        }
        Some(IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: u32::from_le_bytes(buf[0..4].try_into().ok()?),
            EndAddress: u32::from_le_bytes(buf[4..8].try_into().ok()?),
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindInfoAddress: u32::from_le_bytes(buf[8..12].try_into().ok()?),
            },
        })
    }
}

/// Validates that a `RtlLookupFunctionEntry` result belongs to the pinned
/// module (`image == pinned.base()` and `entry` lies inside `[base, base + size)`)
/// and reads the entry via `ReadProcessMemory`.
fn validated_runtime_function(
    view: ImageView,
    image: u64,
    entry: *const IMAGE_RUNTIME_FUNCTION_ENTRY,
) -> Option<IMAGE_RUNTIME_FUNCTION_ENTRY> {
    if entry.is_null() || image as usize != view.base {
        return None;
    }
    let entry_rva = u32::try_from((entry as usize).checked_sub(view.base)?).ok()?;
    view.read_runtime_function(entry_rva)
}

/// Safe reader over a copied snapshot of a thread's stack (`[start, start + bytes.len())`).
/// Every stack read indexes `bytes` with checked arithmetic and never touches
/// the original thread's live stack.
struct CopyStack<'a> {
    start: usize,
    bytes: &'a [u8],
}

impl CopyStack<'_> {
    fn in_range(&self, addr: u64, len: usize) -> bool {
        let Ok(addr) = usize::try_from(addr) else {
            return false;
        };
        let Some(off) = addr.checked_sub(self.start) else {
            return false;
        };
        off.checked_add(len).is_some_and(|end| end <= self.bytes.len())
    }

    fn read_u64(&self, addr: u64) -> Option<u64> {
        let addr = usize::try_from(addr).ok()?;
        let off = addr.checked_sub(self.start)?;
        let end = off.checked_add(8)?;
        let slice = self.bytes.get(off..end)?;
        Some(u64::from_le_bytes(slice.try_into().ok()?))
    }
}

fn gpr_at(context: &CONTEXT, reg: u8) -> u64 {
    match reg {
        0 => context.Rax,
        1 => context.Rcx,
        2 => context.Rdx,
        3 => context.Rbx,
        4 => context.Rsp,
        5 => context.Rbp,
        6 => context.Rsi,
        7 => context.Rdi,
        8 => context.R8,
        9 => context.R9,
        10 => context.R10,
        11 => context.R11,
        12 => context.R12,
        13 => context.R13,
        14 => context.R14,
        15 => context.R15,
        _ => 0,
    }
}

fn gpr_mut(context: &mut CONTEXT, reg: u8) -> Option<&mut u64> {
    match reg {
        0 => Some(&mut context.Rax),
        1 => Some(&mut context.Rcx),
        2 => Some(&mut context.Rdx),
        3 => Some(&mut context.Rbx),
        4 => Some(&mut context.Rsp),
        5 => Some(&mut context.Rbp),
        6 => Some(&mut context.Rsi),
        7 => Some(&mut context.Rdi),
        8 => Some(&mut context.R8),
        9 => Some(&mut context.R9),
        10 => Some(&mut context.R10),
        11 => Some(&mut context.R11),
        12 => Some(&mut context.R12),
        13 => Some(&mut context.R13),
        14 => Some(&mut context.R14),
        15 => Some(&mut context.R15),
        _ => None,
    }
}

/// Reports whether `codes` contains any `UWOP_SET_FPREG` opcode, and whether
/// one is active at `prolog_offset`.
fn set_fpreg_state(codes: &[u16], prolog_offset: Option<u8>) -> (bool, bool) {
    let mut has_any = false;
    let mut active = false;
    let mut idx = 0usize;
    while idx < codes.len() {
        let code = codes[idx];
        let code_off = (code & 0xFF) as u8;
        let op = ((code >> 8) & 0xF) as u8;
        let op_info = ((code >> 12) & 0xF) as u8;
        let slots = match op {
            0 | 2 | 3 | 6 | 10 => 1,
            1 => match op_info {
                0 => 2,
                1 => 3,
                _ => return (false, false),
            },
            4 | 7 | 8 => 2,
            5 | 9 => 3,
            _ => return (false, false),
        };
        if idx + slots > codes.len() {
            return (false, false);
        }
        if op == 3 {
            has_any = true;
            if prolog_offset.is_none_or(|p| code_off <= p) {
                active = true;
            }
        }
        idx += slots;
    }
    (has_any, active)
}

/// If `ctx.Rip` lies inside a standard Windows x64 epilog (`[add/lea/mov rsp]; pop*; ret|tail-jmp`),
/// simulates it against `stack` and returns `Ok(true)`. Returns `Ok(false)` when `Rip` is not
/// in an epilog, and `Err(())` when `Rip` is in a confirmed epilog whose stack reads fall outside `stack`.
fn try_unwind_epilog(
    image: ImageView,
    rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
    frame_reg: u8,
    ctx: &mut CONTEXT,
    stack: &CopyStack<'_>,
) -> Result<bool, ()> {
    enum RspRestore {
        None,
        Add(u64),
        FromFrame(i64),
    }

    let Ok(rip_usize) = usize::try_from(ctx.Rip) else {
        return Ok(false);
    };
    let Some(rel) = rip_usize.checked_sub(image.base) else {
        return Ok(false);
    };
    let Ok(rip_rva) = u32::try_from(rel) else {
        return Ok(false);
    };
    if rip_rva < rf.BeginAddress || rip_rva >= rf.EndAddress {
        return Ok(false);
    }
    let max_len = ((rf.EndAddress - rip_rva) as usize).min(64);
    let mut buf = [0u8; 64];
    if !image.read_rva(rip_rva, &mut buf[..max_len]) {
        return Ok(false);
    }
    let code = &buf[..max_len];
    let mut i = 0usize;

    // Phase 1: parse the entire epilog sequence before touching `stack`, so a
    // non-epilog instruction sequence never fails early on stack bounds.
    let mut rsp_restore = RspRestore::None;
    if i + 4 <= code.len() && code[i] == 0x48 && code[i + 1] == 0x83 && code[i + 2] == 0xc4 {
        let imm = code[i + 3] as i8 as i64;
        if imm >= 0 {
            rsp_restore = RspRestore::Add(imm as u64);
            i += 4;
        }
    } else if i + 7 <= code.len() && code[i] == 0x48 && code[i + 1] == 0x81 && code[i + 2] == 0xc4 {
        let imm = i32::from_le_bytes([code[i + 3], code[i + 4], code[i + 5], code[i + 6]]) as i64;
        if imm >= 0 {
            rsp_restore = RspRestore::Add(imm as u64);
            i += 7;
        }
    } else if frame_reg != 0 && i + 3 <= code.len() {
        let mov_rex = if frame_reg < 8 { 0x48 } else { 0x4c };
        let lea_rex = if frame_reg < 8 { 0x48 } else { 0x49 };
        let mov_modrm = 0xc0 | ((frame_reg & 7) << 3) | 4;
        if code[i] == mov_rex && code[i + 1] == 0x89 && code[i + 2] == mov_modrm {
            rsp_restore = RspRestore::FromFrame(0);
            i += 3;
        } else if code[i] == lea_rex && code[i + 1] == 0x8d {
            let modrm = code[i + 2];
            let md = modrm >> 6;
            let reg_field = (modrm >> 3) & 7;
            let rm = modrm & 7;
            if reg_field == 4 && rm == (frame_reg & 7) && md != 3 {
                let mut cursor = i + 3;
                let sib_ok = if rm == 4 {
                    if cursor < code.len() && code[cursor] == 0x24 {
                        cursor += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                };
                if sib_ok {
                    let disp = match md {
                        0 if rm != 5 => Some((0i64, cursor)),
                        1 if cursor < code.len() => Some((code[cursor] as i8 as i64, cursor + 1)),
                        2 if cursor + 4 <= code.len() => Some((
                            i32::from_le_bytes([
                                code[cursor],
                                code[cursor + 1],
                                code[cursor + 2],
                                code[cursor + 3],
                            ]) as i64,
                            cursor + 4,
                        )),
                        _ => None,
                    };
                    if let Some((disp, after)) = disp {
                        rsp_restore = RspRestore::FromFrame(disp);
                        i = after;
                    }
                }
            }
        }
    }

    // Zero or more `pop r64`.
    let mut pops = [0u8; 16];
    let mut pop_count = 0usize;
    while i < code.len() && pop_count < pops.len() {
        let (reg, step_len) = if (0x58..=0x5f).contains(&code[i]) {
            (code[i] - 0x58, 1)
        } else if i + 2 <= code.len() && code[i] == 0x41 && (0x58..=0x5f).contains(&code[i + 1]) {
            (8 + (code[i + 1] - 0x58), 2)
        } else {
            break;
        };
        pops[pop_count] = reg;
        pop_count += 1;
        i += step_len;
    }

    // Confirmed epilog terminator (`ret`, `rep ret`, `ret imm16`, or tail-call `jmp`).
    let extra_pop = if i + 3 <= code.len() && code[i] == 0xc2 {
        Some(u64::from(u16::from_le_bytes([code[i + 1], code[i + 2]])))
    } else if i + 2 <= code.len() && code[i] == 0xeb {
        let target = i64::from(rip_rva) + (i as i64) + 2 + i64::from(code[i + 1] as i8);
        (target < i64::from(rf.BeginAddress) || target >= i64::from(rf.EndAddress)).then_some(0u64)
    } else if i + 5 <= code.len() && code[i] == 0xe9 {
        let disp = i32::from_le_bytes([code[i + 1], code[i + 2], code[i + 3], code[i + 4]]);
        let target = i64::from(rip_rva) + (i as i64) + 5 + i64::from(disp);
        (target < i64::from(rf.BeginAddress) || target >= i64::from(rf.EndAddress)).then_some(0u64)
    } else if (i < code.len() && code[i] == 0xc3)
        || (i + 2 <= code.len() && code[i] == 0xf3 && code[i + 1] == 0xc3)
        || (i + 6 <= code.len() && code[i] == 0xff && code[i + 1] == 0x25)
        || (i + 7 <= code.len() && code[i] == 0x48 && code[i + 1] == 0xff && code[i + 2] == 0x25)
        || (i + 2 <= code.len() && code[i] == 0xff && (0xe0..=0xe7).contains(&code[i + 1]))
        || (i + 3 <= code.len()
            && code[i] == 0x41
            && code[i + 1] == 0xff
            && (0xe0..=0xe7).contains(&code[i + 2]))
    {
        Some(0u64)
    } else {
        None
    };

    let Some(extra_pop) = extra_pop else {
        return Ok(false);
    };

    // Phase 2: apply the confirmed epilog strictly against `stack`.
    let mut next = *ctx;
    match rsp_restore {
        RspRestore::None => {}
        RspRestore::Add(imm) => {
            next.Rsp = next.Rsp.checked_add(imm).ok_or(())?;
        }
        RspRestore::FromFrame(disp) => {
            next.Rsp = gpr_at(&next, frame_reg).checked_add_signed(disp).ok_or(())?;
        }
    }
    for &reg in &pops[..pop_count] {
        let val = stack.read_u64(next.Rsp).ok_or(())?;
        next.Rsp = next.Rsp.checked_add(8).ok_or(())?;
        if let Some(dst) = gpr_mut(&mut next, reg) {
            *dst = val;
        }
    }
    let ret_rip = stack.read_u64(next.Rsp).ok_or(())?;
    next.Rsp = next.Rsp.checked_add(8).and_then(|s| s.checked_add(extra_pop)).ok_or(())?;
    next.Rip = ret_rip;
    *ctx = next;
    Ok(true)
}

/// Unwinds one x64 frame described by `rf` inside `[image_base, image_base + image_size)`
/// purely in Rust against `copied` (representing `[copy_start, copy_start + copied.len())`).
///
/// Never calls `RtlVirtualUnwind` against copied stack data and never dereferences
/// raw pointers: all image reads go through `ReadProcessMemory` within `image_size`,
/// and all stack reads go through checked slice indexing on `copied`.
fn unwind_entry_from_copy(
    image_base: usize,
    image_size: usize,
    mut rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
    context: &mut CONTEXT,
    copy_start: usize,
    copied: &[u8],
) -> bool {
    const UNW_FLAG_CHAININFO: u8 = 4;
    let image = ImageView {
        base: image_base,
        size: image_size,
    };
    let stack = CopyStack {
        start: copy_start,
        bytes: copied,
    };
    let mut ctx = *context;
    let mut first = true;
    let mut used_machframe = false;
    let mut seen_rvas = [0u32; 8];

    for chain_hop in 0..8usize {
        // SAFETY: `UnwindInfoAddress` is the standard PE x64 union field.
        let mut unwind_rva = unsafe { rf.Anonymous.UnwindInfoAddress };
        let mut indirect_hops = 0u32;
        while unwind_rva & 1 != 0 {
            if indirect_hops >= 8 {
                return false;
            }
            indirect_hops += 1;
            let Some(target) = image.read_runtime_function(unwind_rva & !1) else {
                return false;
            };
            // SAFETY: as above.
            unwind_rva = unsafe { target.Anonymous.UnwindInfoAddress };
        }
        if seen_rvas[..chain_hop].contains(&unwind_rva) {
            return false;
        }
        seen_rvas[chain_hop] = unwind_rva;

        let mut hdr = [0u8; 4];
        if !image.read_rva(unwind_rva, &mut hdr) {
            return false;
        }
        let version = hdr[0] & 7;
        let flags = hdr[0] >> 3;
        let prolog_size = hdr[1];
        let count = hdr[2] as usize;
        let frame_reg = hdr[3] & 0xF;
        let frame_off = u64::from(hdr[3] >> 4) * 16;
        if version != 1 && version != 2 {
            return false;
        }

        let Some(codes_rva) = unwind_rva.checked_add(4) else {
            return false;
        };
        let mut code_bytes = [0u8; 510];
        if !image.read_rva(codes_rva, &mut code_bytes[..count * 2]) {
            return false;
        }
        let mut codes = [0u16; 255];
        for i in 0..count {
            codes[i] = u16::from_le_bytes([code_bytes[i * 2], code_bytes[i * 2 + 1]]);
        }
        let codes = &codes[..count];

        let prolog_offset = if first && indirect_hops == 0 {
            let Some(func_begin) = (image_base as u64).checked_add(u64::from(rf.BeginAddress)) else {
                return false;
            };
            let Some(rel) = ctx.Rip.checked_sub(func_begin) else {
                return false;
            };
            (rel < u64::from(prolog_size)).then_some(rel as u8)
        } else {
            None
        };

        if first && prolog_offset.is_none() {
            match try_unwind_epilog(image, rf, frame_reg, &mut ctx, &stack) {
                Ok(true) => {
                    *context = ctx;
                    return true;
                }
                Err(()) => return false,
                Ok(false) => {}
            }
        }

        // Establisher frame base for `UWOP_SAVE_NONVOL` / `_FAR` / `SAVE_XMM128` / `_FAR`
        // (and `UWOP_SET_FPREG`), matching Windows x64 `RtlVirtualUnwind`: when
        // `FrameRegister != 0` with an active `SET_FPREG`, all save offsets resolve
        // against `FrameReg - FrameOffset` even if the save opcode precedes `SET_FPREG`
        // in the unwind-code array.
        let (has_set_fpreg, active_set_fpreg) = set_fpreg_state(codes, prolog_offset);
        let fpreg_active = frame_reg != 0
            && (prolog_offset.is_none()
                || active_set_fpreg
                || (!has_set_fpreg && (flags & UNW_FLAG_CHAININFO) != 0));
        let save_base = if fpreg_active {
            let Some(base) = gpr_at(&ctx, frame_reg).checked_sub(frame_off) else {
                return false;
            };
            base
        } else {
            ctx.Rsp
        };

        let mut idx = 0usize;
        while idx < count {
            let code = codes[idx];
            let code_off = (code & 0xFF) as u8;
            let op = ((code >> 8) & 0xF) as u8;
            let op_info = ((code >> 12) & 0xF) as u8;
            let active = prolog_offset.is_none_or(|p| code_off <= p);
            match op {
                // UWOP_PUSH_NONVOL
                0 => {
                    if active {
                        let Some(val) = stack.read_u64(ctx.Rsp) else {
                            return false;
                        };
                        let Some(next_rsp) = ctx.Rsp.checked_add(8) else {
                            return false;
                        };
                        ctx.Rsp = next_rsp;
                        let Some(dst) = gpr_mut(&mut ctx, op_info) else {
                            return false;
                        };
                        *dst = val;
                    }
                    idx += 1;
                }
                // UWOP_ALLOC_LARGE
                1 => {
                    let (slots, size) = if op_info == 0 {
                        if idx + 1 >= count {
                            return false;
                        }
                        (2, u64::from(codes[idx + 1]) * 8)
                    } else if op_info == 1 {
                        if idx + 2 >= count {
                            return false;
                        }
                        (3, u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16))
                    } else {
                        return false;
                    };
                    if active {
                        let Some(next_rsp) = ctx.Rsp.checked_add(size) else {
                            return false;
                        };
                        ctx.Rsp = next_rsp;
                    }
                    idx += slots;
                }
                // UWOP_ALLOC_SMALL
                2 => {
                    let size = (u64::from(op_info) + 1) * 8;
                    if active {
                        let Some(next_rsp) = ctx.Rsp.checked_add(size) else {
                            return false;
                        };
                        ctx.Rsp = next_rsp;
                    }
                    idx += 1;
                }
                // UWOP_SET_FPREG
                3 => {
                    if active && frame_reg != 0 {
                        ctx.Rsp = save_base;
                    }
                    idx += 1;
                }
                // UWOP_SAVE_NONVOL
                4 => {
                    if idx + 1 >= count {
                        return false;
                    }
                    if active {
                        let off = u64::from(codes[idx + 1]) * 8;
                        let Some(addr) = save_base.checked_add(off) else {
                            return false;
                        };
                        let Some(val) = stack.read_u64(addr) else {
                            return false;
                        };
                        let Some(dst) = gpr_mut(&mut ctx, op_info) else {
                            return false;
                        };
                        *dst = val;
                    }
                    idx += 2;
                }
                // UWOP_SAVE_NONVOL_FAR
                5 => {
                    if idx + 2 >= count {
                        return false;
                    }
                    if active {
                        let off = u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16);
                        let Some(addr) = save_base.checked_add(off) else {
                            return false;
                        };
                        let Some(val) = stack.read_u64(addr) else {
                            return false;
                        };
                        let Some(dst) = gpr_mut(&mut ctx, op_info) else {
                            return false;
                        };
                        *dst = val;
                    }
                    idx += 3;
                }
                // UWOP_EPILOG (v2)
                6 => idx += 1,
                // UWOP_SPARE_CODE (v2)
                7 => {
                    if idx + 1 >= count {
                        return false;
                    }
                    idx += 2;
                }
                // UWOP_SAVE_XMM128
                8 => {
                    if idx + 1 >= count {
                        return false;
                    }
                    if active {
                        let off = u64::from(codes[idx + 1]) * 16;
                        let Some(addr) = save_base.checked_add(off) else {
                            return false;
                        };
                        if !stack.in_range(addr, 16) {
                            return false;
                        }
                    }
                    idx += 2;
                }
                // UWOP_SAVE_XMM128_FAR
                9 => {
                    if idx + 2 >= count {
                        return false;
                    }
                    if active {
                        let off = u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16);
                        let Some(addr) = save_base.checked_add(off) else {
                            return false;
                        };
                        if !stack.in_range(addr, 16) {
                            return false;
                        }
                    }
                    idx += 3;
                }
                // UWOP_PUSH_MACHFRAME
                10 => {
                    if active {
                        let err_shift = if op_info == 0 { 0u64 } else { 8u64 };
                        let Some(rip_addr) = ctx.Rsp.checked_add(err_shift) else {
                            return false;
                        };
                        let Some(rsp_addr) = ctx.Rsp.checked_add(err_shift + 24) else {
                            return false;
                        };
                        let Some(new_rip) = stack.read_u64(rip_addr) else {
                            return false;
                        };
                        let Some(new_rsp) = stack.read_u64(rsp_addr) else {
                            return false;
                        };
                        ctx.Rip = new_rip;
                        ctx.Rsp = new_rsp;
                        used_machframe = true;
                    }
                    idx += 1;
                }
                _ => return false,
            }
        }

        first = false;
        if flags & UNW_FLAG_CHAININFO == 0 {
            break;
        }
        if chain_hop == 7 {
            return false;
        }
        let aligned_codes = (count + 1) & !1;
        let Some(chained_rva) = codes_rva.checked_add((aligned_codes * 2) as u32) else {
            return false;
        };
        let Some(next_rf) = image.read_runtime_function(chained_rva) else {
            return false;
        };
        rf = next_rf;
    }

    if !used_machframe {
        let Some(ret_rip) = stack.read_u64(ctx.Rsp) else {
            return false;
        };
        let Some(next_rsp) = ctx.Rsp.checked_add(8) else {
            return false;
        };
        ctx.Rip = ret_rip;
        ctx.Rsp = next_rsp;
    }
    *context = ctx;
    true
}

/// Unwinds `context` against a copied snapshot of another thread's stack
/// (`copied` holds the bytes that were at `[copy_start, copy_start + copied.len())`
/// while that thread was suspended).
///
/// Called after the target thread has been resumed, so `RtlLookupFunctionEntry`
/// never runs while a thread is suspended, and all stack unwinding executes
/// purely in Rust against `copied` without calling `RtlVirtualUnwind` or
/// touching the resumed thread's live stack.
pub(crate) fn unwind_from_copy(
    context: CONTEXT,
    copy_start: usize,
    copied: &[u8],
    frames: &mut Vec<u64>,
) {
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    if copied.len() < 8 {
        return;
    }
    let stack = CopyStack {
        start: copy_start,
        bytes: copied,
    };
    while frames.len() < MAX_FRAMES {
        if !stack.in_range(context.Rsp, 8) {
            break;
        }
        let prev_rsp = context.Rsp;
        // Require a pinned loaded PE module before touching any unwind entry;
        // dynamic function tables (no module) and unloaded images stop the walk.
        let Some(pinned) = PinnedModule::pin(context.Rip as usize) else {
            break;
        };
        let mut image = 0u64;
        // SAFETY: looks up the function table entry covering `Rip`, while `pinned`
        // keeps its loaded module mapped.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            let Some(ret_rip) = stack.read_u64(context.Rsp) else {
                break;
            };
            let Some(next_rsp) = context.Rsp.checked_add(8) else {
                break;
            };
            context.Rip = ret_rip;
            context.Rsp = next_rsp;
        } else {
            let Some(rf) = validated_runtime_function(pinned.view(), image, entry) else {
                break;
            };
            if !unwind_entry_from_copy(pinned.base(), pinned.size(), rf, context, copy_start, copied)
            {
                break;
            }
        }
        if context.Rip == 0 || context.Rsp <= prev_rsp {
            break;
        }
        frames.push(context.Rip);
    }
}

/// `module+rva`, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: looks up the module containing `address`; no reference taken.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `module` is a loaded module; the buffer length is passed.
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some(format!("{name}+{:#x}", address - module as usize))
}

/// What is at `address`, for an access violation there: nothing, memory
/// reserved but never committed, a guard page, or the protection the access
/// broke (with the module, for an image's pages). Each points at a different
/// cause: a wild pointer, an allocation whose commit failed, a stack
/// overrun, a write to code or constants.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    if n == 0 {
        // Above the process's address space: Windows reports a
        // non-canonical address as all ones.
        return "outside the address space".into();
    }
    let protect = match info.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, never committed".into(),
        _ if info.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match info.Protect & 0xff {
            PAGE_NOACCESS => "no access".into(),
            PAGE_READONLY => "read-only".into(),
            PAGE_READWRITE => "read-write".into(),
            PAGE_WRITECOPY => "copy-on-write".into(),
            PAGE_EXECUTE => "execute-only".into(),
            PAGE_EXECUTE_READ => "read-execute".into(),
            PAGE_EXECUTE_READWRITE => "read-write-execute".into(),
            PAGE_EXECUTE_WRITECOPY => "copy-on-write, executable".into(),
            _ => format!("protection {:#x}", info.Protect),
        },
    };
    match module_of(address) {
        Some(module) if info.Type == MEM_IMAGE => format!("{protect}, in {module}"),
        _ => protect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0, RtlAddFunctionTable,
        RtlCaptureContext, RtlDeleteFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    const PAGE: usize = 4096;

    /// Runs `body` inside an isolated child test process so an access violation
    /// (`0xC0000005`) fails the test cleanly instead of aborting the test runner.
    fn run_in_child(test_name: &str, env_var: &str, body: impl FnOnce()) {
        if std::env::var_os(env_var).is_some() {
            body();
            return;
        }
        let exe = std::env::current_exe().expect("current test executable");
        let output = std::process::Command::new(exe)
            .args(["--exact", test_name])
            .env(env_var, "1")
            .output()
            .expect("spawn child test process");
        assert!(
            output.status.success(),
            "child test `{test_name}` failed with status {} (code {:?})\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.status.code().map(|c| format!("{:#x}", c as u32)),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    /// One readable/writable page followed immediately by a `PAGE_NOACCESS` guard page.
    struct GuardedPage {
        base: *mut u8,
    }

    impl GuardedPage {
        fn new() -> Self {
            // SAFETY: allocates two contiguous pages in this process.
            let base = unsafe {
                VirtualAlloc(null_mut(), PAGE * 2, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
            } as *mut u8;
            assert!(!base.is_null(), "VirtualAlloc failed");
            let mut old = 0u32;
            // SAFETY: second page belongs to our allocation above.
            let ok = unsafe { VirtualProtect(base.add(PAGE).cast(), PAGE, PAGE_NOACCESS, &mut old) };
            assert_ne!(ok, 0, "VirtualProtect(PAGE_NOACCESS) failed");
            GuardedPage { base }
        }

        /// Returns a mutable slice of `len` bytes ending right at the guard-page boundary.
        fn tail_mut(&mut self, len: usize) -> &mut [u8] {
            assert!(len <= PAGE);
            // SAFETY: lies entirely within the first writable page.
            unsafe { std::slice::from_raw_parts_mut(self.base.add(PAGE - len), len) }
        }
    }

    impl Drop for GuardedPage {
        fn drop(&mut self) {
            // SAFETY: releases the region allocated in `GuardedPage::new`.
            unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        }
    }

    /// A committed `PAGE_NOACCESS` virtual address range: any read or write faults with 0xC0000005.
    struct NoAccessRange {
        base: *mut u8,
    }

    impl NoAccessRange {
        fn new(len: usize) -> Self {
            let len = len.max(PAGE);
            // SAFETY: allocates a `PAGE_NOACCESS` region in this process.
            let base = unsafe {
                VirtualAlloc(null_mut(), len, MEM_RESERVE | MEM_COMMIT, PAGE_NOACCESS)
            } as *mut u8;
            assert!(!base.is_null(), "VirtualAlloc(PAGE_NOACCESS) failed");
            NoAccessRange { base }
        }

        fn start(&self) -> usize {
            self.base as usize
        }
    }

    fn gprs_mut(context: &mut CONTEXT) -> [&mut u64; 16] {
        [
            &mut context.Rax,
            &mut context.Rcx,
            &mut context.Rdx,
            &mut context.Rbx,
            &mut context.Rsp,
            &mut context.Rbp,
            &mut context.Rsi,
            &mut context.Rdi,
            &mut context.R8,
            &mut context.R9,
            &mut context.R10,
            &mut context.R11,
            &mut context.R12,
            &mut context.R13,
            &mut context.R14,
            &mut context.R15,
        ]
    }

    impl Drop for NoAccessRange {
        fn drop(&mut self) {
            // SAFETY: releases the region allocated in `NoAccessRange::new`.
            unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        }
    }

    fn rf_entry(begin: u32, end: u32, unwind: u32) -> IMAGE_RUNTIME_FUNCTION_ENTRY {
        IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: begin,
            EndAddress: end,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindInfoAddress: unwind,
            },
        }
    }

    fn unwind_code(code_off: u8, op: u8, op_info: u8) -> u16 {
        u16::from(code_off) | (u16::from(op & 0xF) << 8) | (u16::from(op_info & 0xF) << 12)
    }

    struct UnwindSpec {
        flags: u8,
        prolog_size: u8,
        frame_reg: u8,
        frame_off_scaled: u8,
    }

    fn write_unwind_info(
        image: &mut [u8],
        rva: usize,
        spec: UnwindSpec,
        codes: &[u16],
        chained: Option<IMAGE_RUNTIME_FUNCTION_ENTRY>,
    ) {
        image[rva] = 1 | ((spec.flags & 0x1F) << 3);
        image[rva + 1] = spec.prolog_size;
        image[rva + 2] = codes.len() as u8;
        image[rva + 3] = (spec.frame_reg & 0xF) | ((spec.frame_off_scaled & 0xF) << 4);
        for (i, &c) in codes.iter().enumerate() {
            let off = rva + 4 + i * 2;
            image[off..off + 2].copy_from_slice(&c.to_le_bytes());
        }
        if let Some(ch) = chained {
            let aligned_codes = (codes.len() + 1) & !1;
            let off = rva + 4 + aligned_codes * 2;
            image[off..off + 4].copy_from_slice(&ch.BeginAddress.to_le_bytes());
            image[off + 4..off + 8].copy_from_slice(&ch.EndAddress.to_le_bytes());
            // SAFETY: reading `UnwindInfoAddress` from the struct we just constructed.
            let u = unsafe { ch.Anonymous.UnwindInfoAddress };
            image[off + 8..off + 12].copy_from_slice(&u.to_le_bytes());
        }
    }

    /// N1: `UWOP_SAVE_NONVOL`, `_FAR`, `SAVE_XMM128`, and `_FAR` resolve against
    /// `FrameReg - FrameOffset` when `FrameRegister != 0` with `UWOP_SET_FPREG`,
    /// even when the save opcode comes before `SET_FPREG` in the unwind-code array.
    #[test]
    fn n1_save_nonvol_and_xmm_with_fpreg_does_not_read_past_copy_end() {
        run_in_child(
            "crash::tests::n1_save_nonvol_and_xmm_with_fpreg_does_not_read_past_copy_end",
            "LARP_TEST_N1_CHILD",
            || {
                let mut guard = GuardedPage::new();
                // 0x40 bytes ending immediately before the `PAGE_NOACCESS` guard page.
                let copied = guard.tail_mut(0x40);
                copied.fill(0);
                let copy_start = copied.as_ptr() as usize;

                // Four cases: SAVE_NONVOL, SAVE_NONVOL_FAR, SAVE_XMM128, SAVE_XMM128_FAR,
                // each placed BEFORE `UWOP_SET_FPREG` in the unwind-code array.
                // `Rsp = copy_start`, so `Rsp + 0x20` lies inside `[copy_start, copy_start + 0x40)`.
                // `Rbp = copy_start + 0x38`, `FrameOffset = 0x10`, so `establisher = copy_start + 0x28`,
                // and `establisher + 0x20 = copy_start + 0x48` lands inside the guard page!
                let cases: [(&str, Vec<u16>); 4] = [
                    (
                        "UWOP_SAVE_NONVOL",
                        vec![
                            unwind_code(0x0c, 4, 3), // SAVE_NONVOL rbx, scaled*8 = 0x20
                            4,
                            unwind_code(0x08, 3, 0), // SET_FPREG
                            unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
                        ],
                    ),
                    (
                        "UWOP_SAVE_NONVOL_FAR",
                        vec![
                            unwind_code(0x0c, 5, 3), // SAVE_NONVOL_FAR rbx, off = 0x20
                            0x20,
                            0,
                            unwind_code(0x08, 3, 0), // SET_FPREG
                            unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
                        ],
                    ),
                    (
                        "UWOP_SAVE_XMM128",
                        vec![
                            unwind_code(0x0c, 8, 6), // SAVE_XMM128 xmm6, scaled*16 = 0x20
                            2,
                            unwind_code(0x08, 3, 0), // SET_FPREG
                            unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
                        ],
                    ),
                    (
                        "UWOP_SAVE_XMM128_FAR",
                        vec![
                            unwind_code(0x0c, 9, 6), // SAVE_XMM128_FAR xmm6, off = 0x20
                            0x20,
                            0,
                            unwind_code(0x08, 3, 0), // SET_FPREG
                            unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
                        ],
                    ),
                ];

                for (name, codes) in &cases {
                    let mut image = vec![0x90u8; 0x400]; // NOPs so Rip is not in an epilog
                    let spec = UnwindSpec {
                        flags: 0,
                        prolog_size: 0x10,
                        frame_reg: 5,
                        frame_off_scaled: 1,
                    };
                    write_unwind_info(&mut image, 0x100, spec, codes, None);
                    let rf = rf_entry(0x10, 0x80, 0x100);
                    let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                    ctx.0.Rip = image.as_ptr() as u64 + 0x20;
                    ctx.0.Rsp = copy_start as u64;
                    ctx.0.Rbp = (copy_start + 0x38) as u64;

                    let ok = unwind_entry_from_copy(
                        image.as_ptr() as usize,
                        image.len(),
                        rf,
                        &mut ctx.0,
                        copy_start,
                        copied,
                    );
                    assert!(
                        !ok,
                        "{name}: save past copy_end via establisher frame must be rejected"
                    );
                }

                // Positive N1 check: when `establisher + 0x10` IS in bounds (and differs from
                // `Rsp + 0x10`), the saved register must be loaded from `establisher + 0x10`.
                let mut image = vec![0x90u8; 0x400];
                let codes = [
                    unwind_code(0x0c, 4, 3), // SAVE_NONVOL rbx, off = 0x10 (scaled 2)
                    2,
                    unwind_code(0x08, 3, 0), // SET_FPREG (Rbp - 0x10)
                    unwind_code(0x04, 2, 2), // ALLOC_SMALL 0x18
                ];
                write_unwind_info(
                    &mut image,
                    0x100,
                    UnwindSpec {
                        flags: 0,
                        prolog_size: 0x10,
                        frame_reg: 5,
                        frame_off_scaled: 1,
                    },
                    &codes,
                    None,
                );
                let rf = rf_entry(0x10, 0x80, 0x100);
                // Rsp = copy_start; Rbp = copy_start + 0x28 => establisher = copy_start + 0x18.
                // establisher + 0x10 = copy_start + 0x28; return address at establisher + 0x18 = copy_start + 0x30.
                let wrong_rbx = 0xDEAD_BEEF_0000_0001u64;
                let right_rbx = 0x1234_5678_9ABC_DEF0u64;
                let ret_rip = 0x0000_7FF7_1122_3344u64;
                copied[0x10..0x18].copy_from_slice(&wrong_rbx.to_le_bytes());
                copied[0x28..0x30].copy_from_slice(&right_rbx.to_le_bytes());
                copied[0x30..0x38].copy_from_slice(&ret_rip.to_le_bytes());

                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = image.as_ptr() as u64 + 0x20;
                ctx.0.Rsp = copy_start as u64;
                ctx.0.Rbp = (copy_start + 0x28) as u64;
                let ok = unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    rf,
                    &mut ctx.0,
                    copy_start,
                    copied,
                );
                assert!(ok, "in-bounds establisher-relative SAVE_NONVOL must unwind");
                assert_eq!(
                    ctx.0.Rbx, right_rbx,
                    "SAVE_NONVOL must read from establisher + off, not Rsp + off"
                );
                assert_eq!(ctx.0.Rip, ret_rip);
                assert_eq!(ctx.0.Rsp, (copy_start + 0x38) as u64);
            },
        );
    }

    /// N2: Dynamic function tables (not backed by a pinned loaded module) must
    /// stop the walk before touching the entry or its unwind info.
    #[test]
    fn n2_dynamic_function_table_stops_walk() {
        run_in_child(
            "crash::tests::n2_dynamic_function_table_stops_walk",
            "LARP_TEST_N2_CHILD",
            || {
                // Allocate a non-module page so `PinnedModule::pin` returns `None`, while
                // `RtlLookupFunctionEntry` finds the registered dynamic table entry.
                // SAFETY: allocates one read/write page in this process.
                let dyn_mem = unsafe {
                    VirtualAlloc(null_mut(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
                } as *mut u8;
                assert!(!dyn_mem.is_null(), "VirtualAlloc failed");
                let dyn_slice = unsafe { std::slice::from_raw_parts_mut(dyn_mem, PAGE) };
                dyn_slice.fill(0x90);
                // Valid unwind info at RVA 0x100 (ALLOC_SMALL 0x10) so an unfixed unwinder
                // would walk past it and push `fake_caller`.
                write_unwind_info(
                    dyn_slice,
                    0x100,
                    UnwindSpec {
                        flags: 0,
                        prolog_size: 4,
                        frame_reg: 0,
                        frame_off_scaled: 0,
                    },
                    &[unwind_code(4, 2, 1)],
                    None,
                );

                let table_ptr = unsafe { dyn_mem.add(0x200).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>() };
                unsafe { table_ptr.write(rf_entry(0x10, 0x80, 0x100)) };
                // SAFETY: registers a valid 1-entry table for `[dyn_mem, dyn_mem + PAGE)`.
                let added = unsafe { RtlAddFunctionTable(table_ptr, 1, dyn_mem as u64) };
                assert!(added, "RtlAddFunctionTable failed");

                let mut copied = [0u8; 64];
                let fake_caller = 0x1122_3344_5566_7788u64;
                copied[0x10..0x18].copy_from_slice(&fake_caller.to_le_bytes());

                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = dyn_mem as u64 + 0x20;
                ctx.0.Rsp = copied.as_ptr() as u64;

                let mut frames = Vec::new();
                unwind_from_copy(ctx.0, copied.as_ptr() as usize, &copied, &mut frames);

                // Clean up table and allocation before asserting.
                unsafe {
                    RtlDeleteFunctionTable(table_ptr);
                    VirtualFree(dyn_mem.cast(), 0, MEM_RELEASE);
                }

                assert_eq!(
                    frames,
                    vec![ctx.0.Rip],
                    "dynamic function table without a pinned module must stop the walk"
                );
            },
        );
    }

    /// N3: With `UNW_FLAG_CHAININFO`, a register restored from the copy holds an
    /// original-stack address. When the chained `UNWIND_INFO` uses `UWOP_SET_FPREG`
    /// on that register, unwinding must read exclusively from `copied` and never
    /// dereference the live stack.
    #[test]
    fn n3_chained_unwind_info_restored_fpreg_never_reads_live_stack() {
        run_in_child(
            "crash::tests::n3_chained_unwind_info_restored_fpreg_never_reads_live_stack",
            "LARP_TEST_N3_CHILD",
            || {
                const UNW_FLAG_CHAININFO: u8 = 4;
                let noaccess = NoAccessRange::new(PAGE);
                let orig_start = noaccess.start();

                let mut image = vec![0x90u8; 0x400];
                // Chained parent at RVA 0x140: SET_FPREG (Rbp - 0x10), ALLOC_SMALL 0x10.
                let parent_codes = [
                    unwind_code(0x08, 3, 0), // SET_FPREG
                    unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
                ];
                write_unwind_info(
                    &mut image,
                    0x140,
                    UnwindSpec {
                        flags: 0,
                        prolog_size: 0x08,
                        frame_reg: 5,
                        frame_off_scaled: 1,
                    },
                    &parent_codes,
                    None,
                );
                let chained_rf = rf_entry(0x10, 0x40, 0x140);

                // Primary child at RVA 0x100: PUSH_NONVOL rbp + UNW_FLAG_CHAININFO -> chained_rf.
                let child_codes = [unwind_code(0x02, 0, 5)]; // PUSH_NONVOL rbp
                write_unwind_info(
                    &mut image,
                    0x100,
                    UnwindSpec {
                        flags: UNW_FLAG_CHAININFO,
                        prolog_size: 0x04,
                        frame_reg: 0,
                        frame_off_scaled: 0,
                    },
                    &child_codes,
                    Some(chained_rf),
                );
                let primary_rf = rf_entry(0x40, 0x80, 0x100);

                // Case A: restored `rbp` points inside `[orig_start, orig_start + 0x80)`
                // (which is `PAGE_NOACCESS` in the process's live address space!).
                let mut copied = vec![0u8; 0x80];
                let saved_rbp = (orig_start + 0x40) as u64;
                let caller_rip = 0x5555_6666_7777_8888u64;
                copied[0x00..0x08].copy_from_slice(&saved_rbp.to_le_bytes());
                // After chained SET_FPREG (`rbp - 0x10`) + ALLOC_SMALL (`+ 0x10`),
                // return address is at `saved_rbp` = offset 0x40 in `copied`.
                copied[0x40..0x48].copy_from_slice(&caller_rip.to_le_bytes());

                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = image.as_ptr() as u64 + 0x50;
                ctx.0.Rsp = orig_start as u64;
                // Give an initially in-range Rbp so a naive pre-check passes before child pops!
                ctx.0.Rbp = (orig_start + 0x20) as u64;

                let ok = unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    primary_rf,
                    &mut ctx.0,
                    orig_start,
                    &copied,
                );
                assert!(ok, "in-bounds chained SET_FPREG must unwind from copy without faulting");
                assert_eq!(ctx.0.Rip, caller_rip);
                assert_eq!(ctx.0.Rsp, (orig_start + 0x48) as u64);

                // Case B: restored `rbp` points OUTSIDE `[orig_start, orig_start + 0x80)`
                // (still inside `PAGE_NOACCESS`): must return `false` cleanly without faulting.
                let oob_rbp = (orig_start + 0x200) as u64;
                copied[0x00..0x08].copy_from_slice(&oob_rbp.to_le_bytes());
                ctx.0.Rip = image.as_ptr() as u64 + 0x50;
                ctx.0.Rsp = orig_start as u64;
                ctx.0.Rbp = (orig_start + 0x20) as u64;

                let ok = unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    primary_rf,
                    &mut ctx.0,
                    orig_start,
                    &copied,
                );
                assert!(!ok, "out-of-bounds chained restored frame register must stop cleanly");
            },
        );
    }

    /// N4: `Rsp` near `u64::MAX` must not panic or wrap in `unwind_from_copy`.
    #[test]
    fn n4_rsp_near_u64_max_does_not_panic_or_wrap() {
        let copied = [0u8; 16];
        for (copy_start, rsp) in [
            (usize::MAX - 15, u64::MAX - 3),
            (usize::MAX - 15, u64::MAX),
            (0usize, u64::MAX - 3),
            (0usize, u64::MAX),
        ] {
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = n4_rsp_near_u64_max_does_not_panic_or_wrap as *const () as usize as u64;
            ctx.0.Rsp = rsp;
            let mut frames = Vec::new();
            unwind_from_copy(ctx.0, copy_start, &copied, &mut frames);
            assert_eq!(frames, vec![ctx.0.Rip], "copy_start={copy_start:#x} rsp={rsp:#x}");
        }
    }

    struct CapturedStack {
        context: CONTEXT,
        orig_rsp: usize,
        copied: Vec<u8>,
        expected_frames: Vec<u64>,
    }

    #[inline(never)]
    fn n5_capture_leaf(tag: u64) -> CapturedStack {
        let mut pad = std::hint::black_box([tag; 8]);
        let mut aligned = Aligned16(unsafe { std::mem::zeroed() });
        // SAFETY: `aligned.0` is 16-byte aligned.
        unsafe { RtlCaptureContext(&mut aligned.0) };
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: queries current thread's stack bounds.
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        let orig_rsp = aligned.0.Rsp as usize;
        assert!(orig_rsp >= low && orig_rsp < high);
        let len = (high - orig_rsp).min(16 * 1024);
        // SAFETY: `[orig_rsp, orig_rsp + len)` lies inside this thread's live stack.
        let copied = unsafe { std::slice::from_raw_parts(orig_rsp as *const u8, len) }.to_vec();
        let expected_frames = unwind(aligned.0);
        std::hint::black_box(&mut pad);
        CapturedStack {
            context: aligned.0,
            orig_rsp,
            copied,
            expected_frames,
        }
    }

    #[inline(never)]
    fn n5_inner(tag: u64) -> CapturedStack {
        let mut local = std::hint::black_box([tag.wrapping_add(1); 12]);
        let out = n5_capture_leaf(local[0]);
        std::hint::black_box(&mut local);
        out
    }

    #[inline(never)]
    fn n5_middle(tag: u64) -> CapturedStack {
        let mut local = std::hint::black_box([tag.wrapping_add(2); 16]);
        let out = n5_inner(local[0]);
        std::hint::black_box(&mut local);
        out
    }

    #[inline(never)]
    fn n5_outer(tag: u64) -> CapturedStack {
        let mut local = std::hint::black_box([tag.wrapping_add(3); 20]);
        let out = n5_middle(local[0]);
        std::hint::black_box(&mut local);
        out
    }

    /// N5: Direct `unwind_from_copy` test whose original stack range is mapped
    /// `PAGE_NOACCESS`, so any read against the original stack immediately faults
    /// with `0xC0000005`.
    #[test]
    fn n5_unwind_from_copy_never_reads_original_stack_range() {
        run_in_child(
            "crash::tests::n5_unwind_from_copy_never_reads_original_stack_range",
            "LARP_TEST_N5_CHILD",
            || {
                let captured = n5_outer(std::hint::black_box(0xA5A5_5A5A));
                assert!(
                    captured.expected_frames.len() >= 4,
                    "expected >= 4 reference frames, got {}",
                    captured.expected_frames.len()
                );

                // Map an inaccessible region for the original stack coordinates and shift
                // every stack pointer in `context` and `copied` into that `PAGE_NOACCESS` range.
                let noaccess = NoAccessRange::new(captured.copied.len() + PAGE);
                let align_off = captured.orig_rsp & 15;
                let noaccess_start = noaccess.start() + align_off;
                let shift = noaccess_start.wrapping_sub(captured.orig_rsp);
                let orig_end = captured.orig_rsp + captured.copied.len();

                let mut shifted_ctx = captured.context;
                for reg in gprs_mut(&mut shifted_ctx) {
                    let v = *reg as usize;
                    if v >= captured.orig_rsp && v <= orig_end {
                        *reg = v.wrapping_add(shift) as u64;
                    }
                }
                let mut copied_aligned = vec![0u128; (captured.copied.len() + 32) / 16];
                let buf_bytes = unsafe {
                    std::slice::from_raw_parts_mut(
                        copied_aligned.as_mut_ptr().cast::<u8>(),
                        copied_aligned.len() * 16,
                    )
                };
                let dst = &mut buf_bytes[align_off..align_off + captured.copied.len()];
                dst.copy_from_slice(&captured.copied);
                for chunk in dst.chunks_exact_mut(8) {
                    let v = u64::from_le_bytes(chunk.try_into().unwrap()) as usize;
                    if v >= captured.orig_rsp && v <= orig_end {
                        let moved = v.wrapping_add(shift) as u64;
                        chunk.copy_from_slice(&moved.to_le_bytes());
                    }
                }

                let mut frames = Vec::with_capacity(MAX_FRAMES);
                unwind_from_copy(shifted_ctx, noaccess_start, dst, &mut frames);

                assert!(
                    frames.len() >= 4,
                    "expected >= 4 frames unwound from copied stack, got {}: {frames:#x?}",
                    frames.len()
                );
                assert_eq!(
                    &frames[..4],
                    &captured.expected_frames[..4],
                    "copied-stack unwind must match live unwind frames"
                );
                drop(noaccess);
            },
        );
    }

    /// N2 (base validation): `validated_runtime_function` must reject an `image`
    /// base that differs from the pinned module's base, or an `entry` pointer
    /// outside `[base, base + size)`.
    #[test]
    fn n2_mismatched_pinned_base_and_oob_entry_are_rejected() {
        let mut fake_image = vec![0u8; 0x200];
        let rf = rf_entry(0x10, 0x80, 0x100);
        let entry_ptr = unsafe { fake_image.as_mut_ptr().add(0x40).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>() };
        unsafe { entry_ptr.write(rf) };

        let view = ImageView {
            base: fake_image.as_ptr() as usize,
            size: fake_image.len(),
        };
        // Matching base + in-bounds entry succeeds.
        assert!(validated_runtime_function(view, view.base as u64, entry_ptr).is_some());
        // Mismatched `image` base (e.g. DLL unload/reload race) is rejected.
        assert!(validated_runtime_function(view, (view.base + 0x1000) as u64, entry_ptr).is_none());
        // Entry pointer outside `[base, base + size)` is rejected.
        let oob_ptr = (view.base + view.size) as *const IMAGE_RUNTIME_FUNCTION_ENTRY;
        assert!(validated_runtime_function(view, view.base as u64, oob_ptr).is_none());
        // Null entry is rejected.
        assert!(validated_runtime_function(view, view.base as u64, null_mut()).is_none());
    }

    /// Epilog simulation (`add rsp, imm; pop reg; ret`) reads exclusively from
    /// `copied` and rejects out-of-bounds pops without faulting.
    #[test]
    fn epilog_unwind_reads_copied_stack_and_bounds_checks() {
        let noaccess = NoAccessRange::new(PAGE);
        let orig_start = noaccess.start();

        let mut image = vec![0x90u8; 0x200];
        // Epilog at RVA 0x40: `add rsp, 0x10; pop rbx; ret`
        image[0x40..0x46].copy_from_slice(&[0x48, 0x83, 0xc4, 0x10, 0x5b, 0xc3]);
        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec {
                flags: 0,
                prolog_size: 0x08,
                frame_reg: 0,
                frame_off_scaled: 0,
            },
            &[unwind_code(4, 2, 1)],
            None,
        );
        let rf = rf_entry(0x10, 0x50, 0x100);

        let mut copied = vec![0u8; 0x30];
        let saved_rbx = 0xCAFE_BABE_1234_5678u64;
        let caller_rip = 0x0000_7FF6_ABCD_EF00u64;
        copied[0x10..0x18].copy_from_slice(&saved_rbx.to_le_bytes());
        copied[0x18..0x20].copy_from_slice(&caller_rip.to_le_bytes());

        let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
        ctx.0.Rip = image.as_ptr() as u64 + 0x40;
        ctx.0.Rsp = orig_start as u64;

        assert!(unwind_entry_from_copy(
            image.as_ptr() as usize,
            image.len(),
            rf,
            &mut ctx.0,
            orig_start,
            &copied
        ));
        assert_eq!(ctx.0.Rbx, saved_rbx);
        assert_eq!(ctx.0.Rip, caller_rip);
        assert_eq!(ctx.0.Rsp, (orig_start + 0x20) as u64);

        // Truncated copy (only 0x18 bytes: pop rbx fits, ret address does not): returns false cleanly.
        ctx.0.Rip = image.as_ptr() as u64 + 0x40;
        ctx.0.Rsp = orig_start as u64;
        assert!(!unwind_entry_from_copy(
            image.as_ptr() as usize,
            image.len(),
            rf,
            &mut ctx.0,
            orig_start,
            &copied[..0x18]
        ));
    }

    /// Chained `UNWIND_INFO` cycles terminate cleanly instead of looping.
    #[test]
    fn chained_unwind_cycle_terminates_cleanly() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let mut image = vec![0x90u8; 0x300];
        let self_rf = rf_entry(0x10, 0x80, 0x100);
        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec {
                flags: UNW_FLAG_CHAININFO,
                prolog_size: 0x04,
                frame_reg: 0,
                frame_off_scaled: 0,
            },
            &[unwind_code(4, 2, 0)],
            Some(self_rf),
        );
        let copied = [0u8; 0x40];
        let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
        ctx.0.Rip = image.as_ptr() as u64 + 0x20;
        ctx.0.Rsp = copied.as_ptr() as u64;
        assert!(!unwind_entry_from_copy(
            image.as_ptr() as usize,
            image.len(),
            self_rf,
            &mut ctx.0,
            copied.as_ptr() as usize,
            &copied
        ));
    }
}
