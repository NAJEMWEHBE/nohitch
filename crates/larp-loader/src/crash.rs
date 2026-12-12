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
    say(&text);
    append_to_log(&text);
}

/// Writes `text` to stderr as far as it goes: a console that cannot be
/// written (closed, full, read-only) must not panic a crash report or keep
/// it from the crash log.
fn say(text: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(text.as_bytes());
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
        // Only bytes inside the faulting instruction's page are read: the next
        // page may not be mapped. An instruction that runs on past them is
        // declined.
        let code = context.Rip as *const u8;
        let room = 0x1000 - (context.Rip as usize & 0xfff);
        let mut bytes = [0u8; 32];
        let n = room.min(bytes.len());
        std::ptr::copy_nonoverlapping(code, bytes.as_mut_ptr(), n);
        match &bytes[..n] {
            [0x0f, 0x01, 0xfc, ..] => {
                // `console_insn` zeroes every line that may be written; one
                // it declined is left to fault as on the console.
                let line = context.Rax & !63;
                if crate::console_insn::writable_end(line).is_none() {
                    return false;
                }
                (line as *mut u8).write_bytes(0, 64)
            }
            [0x0f, 0x01, 0xfa, ..] => {}
            [0x0f, 0x01, 0xfb, ..] => std::thread::yield_now(),
            _ => {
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
                if let Some(len) = clwb_len(&bytes[..n]) {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    context.Rip += len as u64;
                    return true;
                }
                let Some(len) = sse4a(&bytes[..n], &mut context.Anonymous.FltSave.XmmRegisters) else {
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
/// Ice Lake lack: its length, or `None` for any other instruction (or when
/// `code` ends before the instruction does).
fn clwb_len(code: &[u8]) -> Option<usize> {
    if *code.first()? != 0x66 {
        return None;
    }
    let at = if *code.get(1)? & 0xf0 == 0x40 { 2 } else { 1 };
    if code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut len = at + 3;
    let mut base = rm;
    if rm == 4 {
        base = *code.get(len)? & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    (len <= code.len()).then_some(len)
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
/// the saved XMM registers; returns the instruction's length. `None` too
/// when `code` ends before the instruction does.
fn sse4a(code: &[u8], xmm: &mut [M128A; 16]) -> Option<usize> {
    let b = |i: usize| code.get(i).copied();
    let prefix = b(0)?;
    if !matches!(prefix, 0x66 | 0xf2) {
        return None;
    }
    let (rex, at) = if b(1)? & 0xf0 == 0x40 {
        (b(1)?, 2)
    } else {
        (0, 1)
    };
    if b(at)? != 0x0f || !matches!(b(at + 1)?, 0x78 | 0x79) {
        return None;
    }
    let modrm = b(at + 2)?;
    if modrm >> 6 != 3 {
        return None;
    }
    let dst = usize::from((modrm >> 3) & 7 | (rex & 4) << 1);
    let src = usize::from(modrm & 7 | (rex & 1) << 3);
    let immediate = b(at + 1)? == 0x78;
    let (fields, len) = if immediate {
        ((b(at + 3)?, b(at + 4)?), at + 5)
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
        say(&format!("{l}\n"));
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
        say(&said);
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
        if rsp < low || !rsp.is_multiple_of(8) || rsp.checked_add(8).is_none_or(|end| end > high) {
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

/// Number of 16-bit `UNWIND_CODE` slots consumed by `(op, op_info)` in Windows x64
/// unwind info (matching `RtlVirtualUnwind`'s slot table for both v1 and v2).
fn unwind_op_slots(op: u8, op_info: u8) -> Option<usize> {
    match op {
        0 | 2 | 3 | 10 => Some(1),
        1 => match op_info {
            0 => Some(2),
            1 => Some(3),
            _ => None,
        },
        4 | 6 | 8 => Some(2),
        5 | 7 | 9 => Some(3),
        _ => None,
    }
}

/// Reports whether `codes` contains a `UWOP_SET_FPREG` opcode active at `prolog_offset`.
fn has_active_set_fpreg(codes: &[u16], prolog_offset: Option<u8>) -> bool {
    let mut idx = 0usize;
    while idx < codes.len() {
        let code = codes[idx];
        let code_off = (code & 0xFF) as u8;
        let op = ((code >> 8) & 0xF) as u8;
        let op_info = ((code >> 12) & 0xF) as u8;
        let Some(slots) = unwind_op_slots(op, op_info) else {
            return false;
        };
        if idx + slots > codes.len() {
            return false;
        }
        if op == 3 && prolog_offset.is_none_or(|p| code_off <= p) {
            return true;
        }
        idx += slots;
    }
    false
}

/// Resolves `rf` through indirect (`UnwindInfoAddress & 1`) and `UNW_FLAG_CHAININFO`
/// links to its primary `RUNTIME_FUNCTION` identity `(BeginAddress, EndAddress, UnwindInfoAddress)`.
fn primary_runtime_function(
    image: ImageView,
    mut rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
) -> Option<(u32, u32, u32)> {
    const UNW_FLAG_CHAININFO: u8 = 4;
    let mut seen_rvas = [0u32; 8];
    for hop in 0..8usize {
        // SAFETY: `UnwindInfoAddress` is the standard PE x64 union field.
        let mut unwind_rva = unsafe { rf.Anonymous.UnwindInfoAddress };
        let mut indirect_hops = 0u32;
        while unwind_rva & 1 != 0 {
            if indirect_hops >= 8 {
                return None;
            }
            indirect_hops += 1;
            rf = image.read_runtime_function(unwind_rva & !1)?;
            // SAFETY: as above.
            unwind_rva = unsafe { rf.Anonymous.UnwindInfoAddress };
        }
        if seen_rvas[..hop].contains(&unwind_rva) {
            return None;
        }
        seen_rvas[hop] = unwind_rva;

        let mut hdr = [0u8; 4];
        if !image.read_rva(unwind_rva, &mut hdr) {
            return None;
        }
        let version = hdr[0] & 7;
        let flags = hdr[0] >> 3;
        let count = hdr[2] as usize;
        if version != 1 && version != 2 {
            return None;
        }
        if flags & UNW_FLAG_CHAININFO == 0 {
            return Some((rf.BeginAddress, rf.EndAddress, unwind_rva));
        }
        if hop == 7 {
            return None;
        }
        let aligned_codes = (count + 1) & !1;
        let chained_rva = unwind_rva
            .checked_add(4)?
            .checked_add((aligned_codes * 2) as u32)?;
        rf = image.read_runtime_function(chained_rva)?;
    }
    None
}

/// Reports whether a relative branch `target` (RVA) stays inside the same function
/// as `rf` — either within `[rf.BeginAddress, rf.EndAddress)` or inside a sibling
/// chunk in the same image chained to the same primary `RUNTIME_FUNCTION` — excluding
/// jumps to the function's own primary `BeginAddress`, which `RtlVirtualUnwind` treats
/// as recursive tail calls.
fn is_same_function_target(
    image: ImageView,
    rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
    target: i64,
) -> bool {
    let cur_primary = primary_runtime_function(image, rf);
    if let Some(primary) = cur_primary
        && target == i64::from(primary.0)
    {
        return false;
    }
    if target >= i64::from(rf.BeginAddress) && target < i64::from(rf.EndAddress) {
        return true;
    }
    let Some(cur_primary) = cur_primary else {
        return false;
    };
    let Ok(target_off) = usize::try_from(target) else {
        return false;
    };
    if target_off >= image.size {
        return false;
    }
    let Some(target_addr) = image.base.checked_add(target_off) else {
        return false;
    };
    let mut target_image = 0u64;
    // SAFETY: `target_addr` lies inside `[image.base, image.base + image.size)`.
    let entry = unsafe { RtlLookupFunctionEntry(target_addr as u64, &mut target_image, null_mut()) };
    let Some(target_rf) = validated_runtime_function(image, target_image, entry) else {
        return false;
    };
    let Some(target_primary) = primary_runtime_function(image, target_rf) else {
        return false;
    };
    cur_primary == target_primary
}

/// Reports whether `code[i..]` starts with a REX.W indirect `jmp` (`48..=4f ff /4`)
/// whose complete encoding fits inside `code`.
fn is_rexw_indirect_jmp(code: &[u8], i: usize) -> bool {
    let Some(&rex) = code.get(i) else {
        return false;
    };
    if !(0x48..=0x4f).contains(&rex) || code.get(i + 1) != Some(&0xff) {
        return false;
    }
    let Some(&modrm) = code.get(i + 2) else {
        return false;
    };
    if (modrm >> 3) & 7 != 4 {
        return false;
    }
    let md = modrm >> 6;
    let rm = modrm & 7;
    let mut len = 3usize;
    if md != 3 {
        let mut base = rm;
        if rm == 4 {
            let Some(&sib) = code.get(i + len) else {
                return false;
            };
            base = sib & 7;
            len += 1;
        }
        len += match md {
            0 if rm == 5 || (rm == 4 && base == 5) => 4,
            1 => 1,
            2 => 4,
            _ => 0,
        };
    }
    i + len <= code.len()
}

/// If `ctx.Rip` lies inside a standard Windows x64 v1 epilog (`[add/lea rsp]; pop*; ret|tail-jmp`),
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
        Add(i64),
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
    let max_len = image.size.saturating_sub(rel).min(64);
    if max_len == 0 {
        return Ok(false);
    }
    let mut buf = [0u8; 64];
    let len = if image.read_rva(rip_rva, &mut buf[..max_len]) {
        max_len
    } else {
        let page_rem = 0x1000usize - (rip_usize & 0xfff);
        let fallback = max_len.min(page_rem);
        if fallback == 0 || !image.read_rva(rip_rva, &mut buf[..fallback]) {
            return Ok(false);
        }
        fallback
    };
    let code = &buf[..len];
    let mut i = 0usize;

    // Phase 1: parse the entire epilog sequence before touching `stack`, so a
    // non-epilog instruction sequence never fails early on stack bounds.
    // Matches `RtlVirtualUnwind`: `add rsp, imm8/imm32` (signed) or
    // `lea rsp, [frame_reg + disp8/disp32]` (mod 1/2 only, no SIB forms;
    // `mov rsp, frame_reg` is intentionally not recognised).
    let mut rsp_restore = RspRestore::None;
    if i + 4 <= code.len() && code[i] == 0x48 && code[i + 1] == 0x83 && code[i + 2] == 0xc4 {
        let imm = code[i + 3] as i8 as i64;
        rsp_restore = RspRestore::Add(imm);
        i += 4;
    } else if i + 7 <= code.len() && code[i] == 0x48 && code[i + 1] == 0x81 && code[i + 2] == 0xc4 {
        let imm = i32::from_le_bytes([code[i + 3], code[i + 4], code[i + 5], code[i + 6]]) as i64;
        rsp_restore = RspRestore::Add(imm);
        i += 7;
    } else if frame_reg != 0 && i + 3 <= code.len() {
        let lea_rex = if frame_reg < 8 { 0x48 } else { 0x49 };
        if code[i] == lea_rex && code[i + 1] == 0x8d {
            let modrm = code[i + 2];
            let md = modrm >> 6;
            let reg_field = (modrm >> 3) & 7;
            let rm = modrm & 7;
            if reg_field == 4 && rm == (frame_reg & 7) {
                // `RtlVirtualUnwind` recognises only mod 1 (`disp8`) and mod 2 (`disp32`)
                // without SIB decoding, so mod 0 (`lea rsp, [reg]`) and SIB encodings
                // (`lea rsp, [r12+disp]`) do not match as standard epilog restores.
                let cursor = i + 3;
                let disp = match md {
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

    // Zero or more `pop r64` (bare `58..=5f` or REX-prefixed `40..=4f 58..=5f`).
    let mut pops = [0u8; 16];
    let mut pop_count = 0usize;
    while i < code.len() && pop_count < pops.len() {
        let (reg, step_len) = if (0x58..=0x5f).contains(&code[i]) {
            (code[i] - 0x58, 1)
        } else if i + 2 <= code.len()
            && (0x40..=0x4f).contains(&code[i])
            && (0x58..=0x5f).contains(&code[i + 1])
        {
            (((code[i] & 1) << 3) | (code[i + 1] - 0x58), 2)
        } else {
            break;
        };
        pops[pop_count] = reg;
        pop_count += 1;
        i += step_len;
    }

    // Confirmed epilog terminator (`ret`, `rep ret`, `repne/bnd ret`, `ret imm16`,
    // or tail-call `jmp`). Only REX.W indirect jumps (`48..=4f ff /4`) and
    // RIP-relative `ff 25` mark a tail call; bare `ff e0..e7` / `41 ff e0..e7` are
    // switch-table jumps. `ret imm16` advances `Rsp` by 8 only, matching `RtlVirtualUnwind`.
    let is_epilog = if i + 2 <= code.len() && code[i] == 0xeb {
        let target = i64::from(rip_rva) + (i as i64) + 2 + i64::from(code[i + 1] as i8);
        !is_same_function_target(image, rf, target)
    } else if i + 5 <= code.len() && code[i] == 0xe9 {
        let disp = i32::from_le_bytes([code[i + 1], code[i + 2], code[i + 3], code[i + 4]]);
        let target = i64::from(rip_rva) + (i as i64) + 5 + i64::from(disp);
        !is_same_function_target(image, rf, target)
    } else {
        (i < code.len() && code[i] == 0xc3)
            || (i + 3 <= code.len() && code[i] == 0xc2)
            || (i + 2 <= code.len()
                && (code[i] == 0xf3 || code[i] == 0xf2)
                && code[i + 1] == 0xc3)
            || (i + 6 <= code.len() && code[i] == 0xff && code[i + 1] == 0x25)
            || is_rexw_indirect_jmp(code, i)
    };

    if !is_epilog {
        return Ok(false);
    }

    // Phase 2: apply the confirmed epilog strictly against `stack`.
    let mut next = *ctx;
    match rsp_restore {
        RspRestore::None => {}
        RspRestore::Add(imm) => {
            next.Rsp = next.Rsp.checked_add_signed(imm).ok_or(())?;
        }
        RspRestore::FromFrame(disp) => {
            next.Rsp = gpr_at(&next, frame_reg).checked_add_signed(disp).ok_or(())?;
        }
    }
    for &reg in &pops[..pop_count] {
        let val = stack.read_u64(next.Rsp).ok_or(())?;
        if let Some(dst) = gpr_mut(&mut next, reg) {
            *dst = val;
        }
        next.Rsp = next.Rsp.checked_add(8).ok_or(())?;
    }
    let ret_rip = stack.read_u64(next.Rsp).ok_or(())?;
    next.Rsp = next.Rsp.checked_add(8).ok_or(())?;
    next.Rip = ret_rip;
    *ctx = next;
    Ok(true)
}

/// For version 2 unwind info starting with `UWOP_EPILOG` (op 6), returns the byte
/// offset of `rip` inside the matching declared epilog range, or `None` when `rip`
/// lies outside every declared epilog range (or when no `UWOP_EPILOG` header is present).
fn v2_epilog_offset(
    image: ImageView,
    rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
    rip: u64,
    codes: &[u16],
) -> Option<u32> {
    if codes.len() < 2 || ((codes[0] >> 8) & 0xF) != 6 {
        return None;
    }
    let rip_usize = usize::try_from(rip).ok()?;
    let rip_rva = u32::try_from(rip_usize.checked_sub(image.base)?).ok()?;
    if rip_rva < rf.BeginAddress || rip_rva >= rf.EndAddress {
        return None;
    }
    let epilog_size = u32::from(codes[0] & 0xFF);
    if epilog_size == 0 {
        return None;
    }
    let at_end = ((codes[0] >> 12) & 1) != 0;
    if at_end
        && let Some(start) = rf.EndAddress.checked_sub(epilog_size)
        && rip_rva >= start
        && rip_rva < rf.EndAddress
    {
        return Some(rip_rva - start);
    }
    for &code in &codes[1..] {
        if ((code >> 8) & 0xF) != 6 {
            break;
        }
        let off = u32::from(code & 0xFF) | (u32::from((code >> 12) & 0xF) << 8);
        if off == 0 {
            continue;
        }
        if let Some(start) = rf.EndAddress.checked_sub(off)
            && let Some(end) = start.checked_add(epilog_size)
            && rip_rva >= start
            && rip_rva < end
        {
            return Some(rip_rva - start);
        }
    }
    None
}

struct UnwindHop {
    unwind_rva: u32,
    version: u8,
    flags: u8,
    prolog_size: u8,
    count: usize,
    frame_reg: u8,
    frame_off: u64,
    codes: [u16; 255],
    indirect_hops: u32,
}

impl UnwindHop {
    fn read(image: ImageView, rf: IMAGE_RUNTIME_FUNCTION_ENTRY) -> Option<Self> {
        // SAFETY: `UnwindInfoAddress` is the standard PE x64 union field.
        let mut unwind_rva = unsafe { rf.Anonymous.UnwindInfoAddress };
        let mut indirect_hops = 0u32;
        while unwind_rva & 1 != 0 {
            if indirect_hops >= 8 {
                return None;
            }
            indirect_hops += 1;
            let target = image.read_runtime_function(unwind_rva & !1)?;
            // SAFETY: as above.
            unwind_rva = unsafe { target.Anonymous.UnwindInfoAddress };
        }
        let mut hdr = [0u8; 4];
        if !image.read_rva(unwind_rva, &mut hdr) {
            return None;
        }
        let version = hdr[0] & 7;
        let flags = hdr[0] >> 3;
        let prolog_size = hdr[1];
        let count = hdr[2] as usize;
        let frame_reg = hdr[3] & 0xF;
        let frame_off = u64::from(hdr[3] >> 4) * 16;
        if version != 1 && version != 2 {
            return None;
        }
        let codes_rva = unwind_rva.checked_add(4)?;
        let mut code_bytes = [0u8; 510];
        if !image.read_rva(codes_rva, &mut code_bytes[..count * 2]) {
            return None;
        }
        let mut codes = [0u16; 255];
        for i in 0..count {
            codes[i] = u16::from_le_bytes([code_bytes[i * 2], code_bytes[i * 2 + 1]]);
        }
        Some(UnwindHop {
            unwind_rva,
            version,
            flags,
            prolog_size,
            count,
            frame_reg,
            frame_off,
            codes,
            indirect_hops,
        })
    }

    fn codes(&self) -> &[u16] {
        &self.codes[..self.count]
    }

    fn chained_rf(&self, image: ImageView) -> Option<IMAGE_RUNTIME_FUNCTION_ENTRY> {
        let aligned_codes = (self.count + 1) & !1;
        let chained_rva = self
            .unwind_rva
            .checked_add(4)?
            .checked_add((aligned_codes * 2) as u32)?;
        image.read_runtime_function(chained_rva)
    }
}

/// Unwinds a version 2 `UWOP_EPILOG` frame starting `epilog_off` bytes into the
/// declared epilog, popping remaining `UWOP_PUSH_NONVOL` registers and unwinding
/// `UWOP_PUSH_MACHFRAME` (or the return address) from `stack` to match `RtlVirtualUnwind`.
fn unwind_v2_epilog(
    image: ImageView,
    mut rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
    epilog_off: u32,
    ctx: &mut CONTEXT,
    stack: &CopyStack<'_>,
) -> bool {
    const UNW_FLAG_CHAININFO: u8 = 4;
    let mut next = *ctx;
    let mut seen_rvas = [0u32; 8];
    let mut cursor = 0u32;
    let mut seen_push = false;
    let mut used_machframe = false;

    for chain_hop in 0..8usize {
        let Some(hop) = UnwindHop::read(image, rf) else {
            return false;
        };
        if seen_rvas[..chain_hop].contains(&hop.unwind_rva) {
            return false;
        }
        seen_rvas[chain_hop] = hop.unwind_rva;

        let codes = hop.codes();
        let mut idx = 0usize;
        while idx < codes.len() {
            let code = codes[idx];
            let op = ((code >> 8) & 0xF) as u8;
            let op_info = ((code >> 12) & 0xF) as u8;
            let Some(slots) = unwind_op_slots(op, op_info) else {
                return false;
            };
            if idx + slots > codes.len() {
                return false;
            }
            if op == 0 {
                seen_push = true;
                if epilog_off <= cursor {
                    let Some(val) = stack.read_u64(next.Rsp) else {
                        return false;
                    };
                    let Some(dst) = gpr_mut(&mut next, op_info) else {
                        return false;
                    };
                    *dst = val;
                    let Some(next_rsp) = next.Rsp.checked_add(8) else {
                        return false;
                    };
                    next.Rsp = next_rsp;
                }
                cursor += if op_info >= 8 { 2 } else { 1 };
            } else if op == 10 {
                // In a v2 `UWOP_EPILOG`, the error code (if `op_info != 0`) has already
                // been removed before entering the epilog, so `RtlVirtualUnwind` reads
                // `Rip` from `[Rsp + 0]` and `Rsp` from `[Rsp + 0x18]` for both `op_info`
                // 0 and 1.
                let Some(rsp_addr) = next.Rsp.checked_add(24) else {
                    return false;
                };
                let Some(new_rip) = stack.read_u64(next.Rsp) else {
                    return false;
                };
                let Some(new_rsp) = stack.read_u64(rsp_addr) else {
                    return false;
                };
                next.Rip = new_rip;
                next.Rsp = new_rsp;
                used_machframe = true;
                break;
            } else if seen_push {
                break;
            }
            idx += slots;
        }

        if used_machframe || hop.flags & UNW_FLAG_CHAININFO == 0 {
            break;
        }
        if chain_hop == 7 {
            return false;
        }
        let Some(next_rf) = hop.chained_rf(image) else {
            return false;
        };
        rf = next_rf;
    }

    if !used_machframe {
        let Some(ret_rip) = stack.read_u64(next.Rsp) else {
            return false;
        };
        let Some(next_rsp) = next.Rsp.checked_add(8) else {
            return false;
        };
        next.Rip = ret_rip;
        next.Rsp = next_rsp;
    }
    *ctx = next;
    true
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
    let mut save_base: Option<u64> = None;

    for chain_hop in 0..8usize {
        let Some(hop) = UnwindHop::read(image, rf) else {
            return false;
        };
        if seen_rvas[..chain_hop].contains(&hop.unwind_rva) {
            return false;
        }
        seen_rvas[chain_hop] = hop.unwind_rva;
        let codes = hop.codes();
        let count = codes.len();

        let prolog_offset = if first && hop.indirect_hops == 0 {
            let Some(func_begin) = (image_base as u64).checked_add(u64::from(rf.BeginAddress)) else {
                return false;
            };
            let Some(rel) = ctx.Rip.checked_sub(func_begin) else {
                return false;
            };
            (rel < u64::from(hop.prolog_size)).then_some(rel as u8)
        } else {
            None
        };

        if first {
            if hop.version == 2 {
                if let Some(epilog_off) = v2_epilog_offset(image, rf, ctx.Rip, codes) {
                    if unwind_v2_epilog(image, rf, epilog_off, &mut ctx, &stack) {
                        *context = ctx;
                        return true;
                    }
                    return false;
                }
            } else {
                match try_unwind_epilog(image, rf, hop.frame_reg, &mut ctx, &stack) {
                    Ok(true) => {
                        *context = ctx;
                        return true;
                    }
                    Err(()) => return false,
                    Ok(false) => {}
                }
            }
        }

        // Establisher frame base for `UWOP_SAVE_NONVOL` / `_FAR` / `SAVE_XMM128` / `_FAR`,
        // computed once at hop 0 to match Windows x64 `RtlVirtualUnwind`: chained parents
        // resolve save offsets against the entry frame's establisher frame rather than the
        // mutated `ctx.Rsp`, while `UWOP_SET_FPREG` in any hop still sets `ctx.Rsp` from
        // that hop's frame register minus offset.
        let hop_save_base = if let Some(base) = save_base {
            base
        } else {
            let fpreg_active = hop.frame_reg != 0
                && (prolog_offset.is_none()
                    || (hop.flags & UNW_FLAG_CHAININFO) != 0
                    || has_active_set_fpreg(codes, prolog_offset));
            let base = if fpreg_active {
                let Some(b) = gpr_at(&ctx, hop.frame_reg).checked_sub(hop.frame_off) else {
                    return false;
                };
                b
            } else {
                ctx.Rsp
            };
            save_base = Some(base);
            base
        };

        let mut idx = 0usize;
        while idx < count {
            let code = codes[idx];
            let code_off = (code & 0xFF) as u8;
            let op = ((code >> 8) & 0xF) as u8;
            let op_info = ((code >> 12) & 0xF) as u8;
            let Some(slots) = unwind_op_slots(op, op_info) else {
                return false;
            };
            if idx + slots > count {
                return false;
            }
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
                }
                // UWOP_ALLOC_LARGE
                1 => {
                    let size = if op_info == 0 {
                        u64::from(codes[idx + 1]) * 8
                    } else {
                        u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16)
                    };
                    if active {
                        let Some(next_rsp) = ctx.Rsp.checked_add(size) else {
                            return false;
                        };
                        ctx.Rsp = next_rsp;
                    }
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
                }
                // UWOP_SET_FPREG
                3 => {
                    if active && hop.frame_reg != 0 {
                        let Some(fp_rsp) = gpr_at(&ctx, hop.frame_reg).checked_sub(hop.frame_off)
                        else {
                            return false;
                        };
                        ctx.Rsp = fp_rsp;
                    }
                }
                // UWOP_SAVE_NONVOL
                4 => {
                    if active {
                        let off = u64::from(codes[idx + 1]) * 8;
                        let Some(addr) = hop_save_base.checked_add(off) else {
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
                }
                // UWOP_SAVE_NONVOL_FAR
                5 => {
                    if active {
                        let off = u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16);
                        let Some(addr) = hop_save_base.checked_add(off) else {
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
                }
                // UWOP_EPILOG (v2) / legacy SAVE_XMM (v1): 2 slots; UWOP_SPARE_CODE (v2) / legacy SAVE_XMM_FAR (v1): 3 slots.
                6 | 7 => {}
                // UWOP_SAVE_XMM128
                8 => {
                    if active {
                        let off = u64::from(codes[idx + 1]) * 16;
                        let Some(addr) = hop_save_base.checked_add(off) else {
                            return false;
                        };
                        if !stack.in_range(addr, 16) {
                            return false;
                        }
                    }
                }
                // UWOP_SAVE_XMM128_FAR
                9 => {
                    if active {
                        let off = u64::from(codes[idx + 1]) | (u64::from(codes[idx + 2]) << 16);
                        let Some(addr) = hop_save_base.checked_add(off) else {
                            return false;
                        };
                        if !stack.in_range(addr, 16) {
                            return false;
                        }
                    }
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
                }
                _ => return false,
            }
            idx += slots;
        }

        first = false;
        if hop.flags & UNW_FLAG_CHAININFO == 0 {
            break;
        }
        if chain_hop == 7 {
            return false;
        }
        let Some(next_rf) = hop.chained_rf(image) else {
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
    use crate::detour::tests::Pages;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_RECORD, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0,
        RtlAddFunctionTable, RtlCaptureContext, RtlDeleteFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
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

    fn write_unwind_info_version(
        image: &mut [u8],
        rva: usize,
        version: u8,
        spec: UnwindSpec,
        codes: &[u16],
        chained: Option<IMAGE_RUNTIME_FUNCTION_ENTRY>,
    ) {
        image[rva] = (version & 7) | ((spec.flags & 0x1F) << 3);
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

    fn write_unwind_info(
        image: &mut [u8],
        rva: usize,
        spec: UnwindSpec,
        codes: &[u16],
        chained: Option<IMAGE_RUNTIME_FUNCTION_ENTRY>,
    ) {
        write_unwind_info_version(image, rva, 1, spec, codes, chained);
    }

    /// Calls Windows `RtlVirtualUnwind` directly on a synthetic image and live stack
    /// buffer as the differential oracle for `unwind_entry_from_copy`.
    fn oracle_virtual_unwind(
        image: &[u8],
        rf: &IMAGE_RUNTIME_FUNCTION_ENTRY,
        initial: CONTEXT,
    ) -> CONTEXT {
        let mut aligned = Aligned16(initial);
        let mut handler_data = null_mut();
        let mut establisher = 0u64;
        // SAFETY: `image` holds valid synthetic code and unwind data, `rf` describes
        // a function within `image`, and `aligned.0.Rsp` points into a live test stack buffer.
        unsafe {
            RtlVirtualUnwind(
                UNW_FLAG_NHANDLER,
                image.as_ptr() as u64,
                aligned.0.Rip,
                rf,
                &mut aligned.0,
                &mut handler_data,
                &mut establisher,
                null_mut(),
            );
        }
        aligned.0
    }

    fn assert_matches_oracle(
        label: &str,
        image: &[u8],
        rf: IMAGE_RUNTIME_FUNCTION_ENTRY,
        initial: CONTEXT,
        stack: &[u8],
    ) -> CONTEXT {
        let expected = oracle_virtual_unwind(image, &rf, initial);
        let mut actual = Aligned16(initial);
        let ok = unwind_entry_from_copy(
            image.as_ptr() as usize,
            image.len(),
            rf,
            &mut actual.0,
            stack.as_ptr() as usize,
            stack,
        );
        assert!(ok, "{label}: unwind_entry_from_copy unexpectedly returned false");
        assert_eq!(
            actual.0.Rip, expected.Rip,
            "{label}: Rip mismatch (actual={:#x}, oracle={:#x})",
            actual.0.Rip, expected.Rip
        );
        assert_eq!(
            actual.0.Rsp, expected.Rsp,
            "{label}: Rsp mismatch (actual={:#x}, oracle={:#x})",
            actual.0.Rsp, expected.Rsp
        );
        for (name, got, want) in [
            ("Rbx", actual.0.Rbx, expected.Rbx),
            ("Rbp", actual.0.Rbp, expected.Rbp),
            ("Rsi", actual.0.Rsi, expected.Rsi),
            ("Rdi", actual.0.Rdi, expected.Rdi),
            ("R12", actual.0.R12, expected.R12),
            ("R13", actual.0.R13, expected.R13),
            ("R14", actual.0.R14, expected.R14),
            ("R15", actual.0.R15, expected.R15),
        ] {
            assert_eq!(
                got, want,
                "{label}: {name} mismatch (actual={got:#x}, oracle={want:#x})"
            );
        }
        actual.0
    }

    /// 16-byte aligned synthetic stack buffer filled with distinct recognizable qwords.
    struct TestStack {
        storage: Vec<u128>,
    }

    impl TestStack {
        fn new(qwords: usize) -> Self {
            let mut storage = vec![0u128; qwords.div_ceil(2)];
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    storage.as_mut_ptr().cast::<u8>(),
                    storage.len() * 16,
                )
            };
            for i in 0..(bytes.len() / 8) {
                let val = 0xAA00_0000_0000_0100u64 + (i as u64) * 8;
                bytes[i * 8..i * 8 + 8].copy_from_slice(&val.to_le_bytes());
            }
            TestStack { storage }
        }

        fn as_slice(&self) -> &[u8] {
            // SAFETY: `storage` is initialized and contiguous.
            unsafe {
                std::slice::from_raw_parts(
                    self.storage.as_ptr().cast::<u8>(),
                    self.storage.len() * 16,
                )
            }
        }

        fn as_mut_slice(&mut self) -> &mut [u8] {
            // SAFETY: `storage` is initialized and contiguous.
            unsafe {
                std::slice::from_raw_parts_mut(
                    self.storage.as_mut_ptr().cast::<u8>(),
                    self.storage.len() * 16,
                )
            }
        }

        fn base(&self) -> u64 {
            self.storage.as_ptr() as u64
        }
    }

    /// RAII guard for a dynamic function table stored inside a synthetic image buffer.
    struct RegisteredTable {
        ptr: *mut IMAGE_RUNTIME_FUNCTION_ENTRY,
    }

    impl RegisteredTable {
        fn install(image: &mut [u8], table_rva: usize, entries: &[IMAGE_RUNTIME_FUNCTION_ENTRY]) -> Self {
            assert!(table_rva.is_multiple_of(4));
            let byte_len = std::mem::size_of_val(entries);
            assert!(table_rva + byte_len <= image.len());
            let base = image.as_ptr() as u64;
            // SAFETY: aligned enough for `write_unaligned` and within `image`; kept alive
            // for the lifetime of `RegisteredTable` (caller must drop guard before `image`).
            let ptr = unsafe { image.as_mut_ptr().add(table_rva).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>() };
            for (idx, &entry) in entries.iter().enumerate() {
                unsafe { ptr.add(idx).write_unaligned(entry) };
            }
            // SAFETY: `entries` live in `image` for the guard's lifetime.
            let ok = unsafe { RtlAddFunctionTable(ptr, entries.len() as u32, base) };
            assert!(ok, "RtlAddFunctionTable failed");
            RegisteredTable { ptr }
        }
    }

    impl Drop for RegisteredTable {
        fn drop(&mut self) {
            // SAFETY: balances `RtlAddFunctionTable` in `RegisteredTable::install`.
            unsafe { RtlDeleteFunctionTable(self.ptr) };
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
        run_in_child(
            "crash::tests::n4_rsp_near_u64_max_does_not_panic_or_wrap",
            "LARP_TEST_N4_CHILD",
            || {
                let copied = [0u8; 16];
                for (copy_start, rsp) in [
                    (usize::MAX - 15, u64::MAX - 3),
                    (usize::MAX - 15, u64::MAX),
                    (0usize, u64::MAX - 3),
                    (0usize, u64::MAX),
                ] {
                    let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                    ctx.0.Rip =
                        n4_rsp_near_u64_max_does_not_panic_or_wrap as *const () as usize as u64;
                    ctx.0.Rsp = rsp;
                    let mut frames = Vec::new();
                    unwind_from_copy(ctx.0, copy_start, &copied, &mut frames);
                    assert_eq!(frames, vec![ctx.0.Rip], "copy_start={copy_start:#x} rsp={rsp:#x}");
                }
            },
        );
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
        run_in_child(
            "crash::tests::n2_mismatched_pinned_base_and_oob_entry_are_rejected",
            "LARP_TEST_N2_BASE_CHILD",
            || {
                let mut fake_image = vec![0u8; 0x200];
                let rf = rf_entry(0x10, 0x80, 0x100);
                let entry_ptr = unsafe {
                    fake_image.as_mut_ptr().add(0x40).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>()
                };
                unsafe { entry_ptr.write(rf) };

                let view = ImageView {
                    base: fake_image.as_ptr() as usize,
                    size: fake_image.len(),
                };
                // Matching base + in-bounds entry succeeds.
                assert!(validated_runtime_function(view, view.base as u64, entry_ptr).is_some());
                // Mismatched `image` base (e.g. DLL unload/reload race) is rejected.
                assert!(
                    validated_runtime_function(view, (view.base + 0x1000) as u64, entry_ptr)
                        .is_none()
                );
                // Entry pointer outside `[base, base + size)` is rejected.
                let oob_ptr = (view.base + view.size) as *const IMAGE_RUNTIME_FUNCTION_ENTRY;
                assert!(validated_runtime_function(view, view.base as u64, oob_ptr).is_none());
                // Null entry is rejected.
                assert!(validated_runtime_function(view, view.base as u64, null_mut()).is_none());
            },
        );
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

    /// R1: Bare indirect register jumps (`ff e0..e7`, `41 ff e0..e7`) are switch-table
    /// branches, not epilog tail calls; only REX.W indirect jumps (`48/49 ff e0..e7`,
    /// `48/49 ff /4` memory forms, and `ff 25` RIP-relative) terminate an epilog.
    #[test]
    fn r1_epilog_indirect_reg_jump_requires_rex_w_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let cases: &[(&str, &[u8], bool)] = &[
            ("bare jmp rax (switch jump)", &[0xff, 0xe0], false),
            ("bare jmp rdi (switch jump)", &[0xff, 0xe7], false),
            ("rex.b jmp r8 (switch jump)", &[0x41, 0xff, 0xe0], false),
            ("rex.b jmp r15 (switch jump)", &[0x41, 0xff, 0xe7], false),
            ("bare jmp [rax] (not tail call)", &[0xff, 0x20], false),
            ("rex.b jmp [rip+0] (not tail call)", &[0x41, 0xff, 0x25, 0, 0, 0, 0], false),
            ("rex.w call rax (not jmp)", &[0x48, 0xff, 0xd0], false),
            ("rex.w jmp rax (tail call)", &[0x48, 0xff, 0xe0], true),
            ("rex.w jmp rdi (tail call)", &[0x48, 0xff, 0xe7], true),
            ("rex.wb jmp r8 (tail call)", &[0x49, 0xff, 0xe0], true),
            ("rex.wb jmp r15 (tail call)", &[0x49, 0xff, 0xe7], true),
            ("rip-relative jmp [rip+0] (tail call)", &[0xff, 0x25, 0, 0, 0, 0], true),
            ("rex.w jmp [rip+0] (tail call)", &[0x48, 0xff, 0x25, 0, 0, 0, 0], true),
            ("rex.w jmp [rax] (tail call)", &[0x48, 0xff, 0x20], true),
            ("rex.w jmp [rax+8] (tail call)", &[0x48, 0xff, 0x60, 0x08], true),
            ("rex.wb jmp [r8] (tail call)", &[0x49, 0xff, 0x20], true),
        ];

        for &(label, bytes, expect_epilog) in cases {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            // Prolog allocates 0x40 so epilog unwind yields Rsp = sp0 + 8 while prolog unwind
            // yields Rsp = sp0 + 0x48.
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 0x08,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(4, 2, 7)],
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;

            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            let expected_rsp = if expect_epilog { sp0 + 8 } else { sp0 + 0x48 };
            assert_eq!(out.Rsp, expected_rsp, "{label}: unexpected epilog/prolog classification");
        }
    }

    /// R2: Slot widths for op 6 (2 slots) and op 7 (3 slots) with bounds checks, and
    /// version 2 `UWOP_EPILOG` range-gated epilog unwinding matching `RtlVirtualUnwind`.
    #[test]
    fn r2_slot_widths_and_v2_uwop_epilog_match_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();

        // Part A: op 6 takes 2 slots and op 7 takes 3 slots in both `set_fpreg_state` and
        // `unwind_entry_from_copy`. Place a fake `UWOP_SET_FPREG` (`0x0304`) inside slot 1
        // of op 6 and slot 2 of op 7: a 1-slot / 2-slot bug misreads it as an active SET_FPREG.
        {
            let mut image = vec![0x90u8; 0x300];
            let fake_set_fpreg = unwind_code(4, 3, 0);
            let codes_op6 = [
                unwind_code(8, 6, 0),
                fake_set_fpreg,
                unwind_code(6, 4, 3), // SAVE_NONVOL rbx, 0x20
                4,
                unwind_code(4, 2, 1), // ALLOC_SMALL 0x10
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
                &codes_op6,
                None,
            );
            let rf6 = rf_entry(0x10, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x16; // inside prolog (+6)
            ctx.0.Rsp = sp0;
            ctx.0.Rbp = sp0 + 0x50;
            assert_matches_oracle("v1 op6 (2 slots) fake SET_FPREG in slot 1", &image, rf6, ctx.0, stack.as_slice());

            let codes_op7 = [
                unwind_code(8, 7, 0),
                0,
                fake_set_fpreg,
                unwind_code(6, 4, 3), // SAVE_NONVOL rbx, 0x20
                4,
                unwind_code(4, 2, 1), // ALLOC_SMALL 0x10
            ];
            write_unwind_info(
                &mut image,
                0x140,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 0x10,
                    frame_reg: 5,
                    frame_off_scaled: 1,
                },
                &codes_op7,
                None,
            );
            let rf7 = rf_entry(0x10, 0x80, 0x140);
            assert_matches_oracle("v1 op7 (3 slots) fake SET_FPREG in slot 2", &image, rf7, ctx.0, stack.as_slice());
        }

        // Part B: Version 2 `UWOP_EPILOG` with end-of-function epilog + mid-function epilog
        // (including offset > 0xFF using op_info high nibble), plus undeclared epilog-looking bytes.
        {
            let mut image = vec![0x90u8; 0x500];
            // Function [0x10, 0x280). Prolog: push rbx, push r12, sub rsp, 0x40.
            // Real epilog bytes (`add rsp, 0x40; pop r12; pop rbx; ret`) at three places:
            //   1) 0x060..0x068: UNDECLARED (must unwind prolog!)
            //   2) 0x14c..0x154: mid-function epilog declared at 0x150..0x154 (End - 0x130, size 4)
            //   3) 0x278..0x280: end-of-function epilog declared at 0x27c..0x280 (End - 4, size 4)
            let ep = [0x48u8, 0x83, 0xc4, 0x40, 0x41, 0x5c, 0x5b, 0xc3];
            image[0x060..0x068].copy_from_slice(&ep);
            image[0x14c..0x154].copy_from_slice(&ep);
            image[0x278..0x280].copy_from_slice(&ep);
            let codes_v2 = [
                unwind_code(4, 6, 1),    // UWOP_EPILOG: size 4, epilog at end (0x27c..0x280)
                unwind_code(0x30, 6, 1), // UWOP_EPILOG: offset 0x130 from EndAddress (0x150..0x154)
                unwind_code(7, 2, 7),    // ALLOC_SMALL 0x40
                unwind_code(3, 0, 12),   // PUSH_NONVOL r12
                unwind_code(1, 0, 3),    // PUSH_NONVOL rbx
            ];
            write_unwind_info_version(
                &mut image,
                0x300,
                2,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 7,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &codes_v2,
                None,
            );
            let rf = rf_entry(0x10, 0x280, 0x300);
            for (label, rip_rva) in [
                ("v2 body", 0x030u32),
                ("v2 undeclared add+pop+ret", 0x060),
                ("v2 undeclared pop+ret", 0x064),
                ("v2 undeclared ret", 0x067),
                ("v2 before mid epilog (add rsp)", 0x14c),
                ("v2 mid epilog start (pop r12)", 0x150),
                ("v2 mid epilog pop rbx", 0x152),
                ("v2 mid epilog ret", 0x153),
                ("v2 after mid epilog", 0x154),
                ("v2 before end epilog (add rsp)", 0x278),
                ("v2 end epilog start (pop r12)", 0x27c),
                ("v2 end epilog pop rbx", 0x27e),
                ("v2 end epilog ret", 0x27f),
            ] {
                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = image.as_ptr() as u64 + u64::from(rip_rva);
                ctx.0.Rsp = sp0;
                assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            }

            // Version 2 WITHOUT leading UWOP_EPILOG: must unwind prolog even on epilog-looking bytes.
            write_unwind_info_version(
                &mut image,
                0x340,
                2,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 7,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(7, 2, 7)],
                None,
            );
            let rf_no_ep = rf_entry(0x10, 0x280, 0x340);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x278;
            ctx.0.Rsp = sp0;
            assert_matches_oracle("v2 without UWOP_EPILOG unwinds prolog", &image, rf_no_ep, ctx.0, stack.as_slice());

            // Version 2 UWOP_EPILOG chained to a parent containing the pushes.
            const UNW_FLAG_CHAININFO: u8 = 4;
            write_unwind_info(
                &mut image,
                0x380,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 8,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(7, 2, 7), unwind_code(3, 0, 12), unwind_code(1, 0, 3)],
                None,
            );
            let parent_rf = rf_entry(0x10, 0x100, 0x380);
            write_unwind_info_version(
                &mut image,
                0x3c0,
                2,
                UnwindSpec {
                    flags: UNW_FLAG_CHAININFO,
                    prolog_size: 0,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(4, 6, 1), unwind_code(0, 6, 0)],
                Some(parent_rf),
            );
            let child_rf = rf_entry(0x100, 0x280, 0x3c0);
            for rip_rva in [0x27b, 0x27c, 0x27e, 0x27f] {
                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = image.as_ptr() as u64 + rip_rva;
                ctx.0.Rsp = sp0;
                assert_matches_oracle("v2 chained UWOP_EPILOG", &image, child_rf, ctx.0, stack.as_slice());
            }
        }

        // Part C: Bounds checks on truncated op 6 (< 2 slots), truncated op 7 (< 3 slots),
        // and cyclic `UNW_FLAG_CHAININFO` in v2 `UWOP_EPILOG`.
        for (label, version, codes) in [
            ("truncated v1 op 6 (1 slot)", 1u8, &[unwind_code(4, 6, 0)][..]),
            ("truncated v2 UWOP_EPILOG (1 slot)", 2, &[unwind_code(4, 6, 1)][..]),
            ("truncated op 7 (1 slot)", 1, &[unwind_code(4, 7, 0)][..]),
            ("truncated op 7 (2 slots)", 1, &[unwind_code(4, 7, 0), 0][..]),
        ] {
            let mut image = vec![0x90u8; 0x200];
            write_unwind_info_version(
                &mut image,
                0x100,
                version,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 4,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                codes,
                None,
            );
            let rf = rf_entry(0x10, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x7c;
            ctx.0.Rsp = sp0;
            assert!(
                !unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    rf,
                    &mut ctx.0,
                    sp0 as usize,
                    stack.as_slice(),
                ),
                "{label}: truncated unwind code must be rejected cleanly"
            );
        }
        {
            const UNW_FLAG_CHAININFO: u8 = 4;
            let mut image = vec![0x90u8; 0x200];
            let self_rf = rf_entry(0x10, 0x80, 0x100);
            write_unwind_info_version(
                &mut image,
                0x100,
                2,
                UnwindSpec {
                    flags: UNW_FLAG_CHAININFO,
                    prolog_size: 0,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(4, 6, 1), unwind_code(0, 6, 0)],
                Some(self_rf),
            );
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x7c;
            ctx.0.Rsp = sp0;
            assert!(
                !unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    self_rf,
                    &mut ctx.0,
                    sp0 as usize,
                    stack.as_slice(),
                ),
                "cyclic v2 UWOP_EPILOG chain must terminate cleanly"
            );
        }
    }

    /// R3: A `jmp rel8` or `jmp rel32` targeting a sibling chunk chained via
    /// `UNW_FLAG_CHAININFO` to the same primary `RUNTIME_FUNCTION` is an
    /// intra-function branch, not a tail call.
    #[test]
    fn r3_epilog_rel_jmp_to_chained_sibling_chunk_is_not_tail_call() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let mut image = vec![0x90u8; 0x500];

        // Primary P: [0x10, 0x40), ALLOC_SMALL 0x40
        // Sibling C1: [0x40, 0x70), ALLOC_SMALL 0x10, CHAININFO -> P
        // Sibling C2: [0x70, 0xa0), ALLOC_SMALL 0x08, CHAININFO -> C1 (2-hop chain to P)
        // Unrelated G: [0xa0, 0xd0), ALLOC_SMALL 0x20
        let rf_p = rf_entry(0x10, 0x40, 0x100);
        let rf_c1 = rf_entry(0x40, 0x70, 0x120);
        let rf_c2 = rf_entry(0x70, 0xa0, 0x150);
        let rf_g = rf_entry(0xa0, 0xd0, 0x180);

        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 7)],
            None,
        );
        write_unwind_info(
            &mut image,
            0x120,
            UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 1)],
            Some(rf_p),
        );
        write_unwind_info(
            &mut image,
            0x150,
            UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 0)],
            Some(rf_c1),
        );
        write_unwind_info(
            &mut image,
            0x180,
            UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 3)],
            None,
        );

        // P+0x18 (0x28): jmp rel8 -> 0x40 (C1), disp = +0x16
        image[0x28..0x2a].copy_from_slice(&[0xeb, 0x16]);
        // P+0x20 (0x30): jmp rel32 -> 0x70 (C2), disp = +0x3b
        image[0x30..0x35].copy_from_slice(&[0xe9, 0x3b, 0, 0, 0]);
        // C1+0x10 (0x50): jmp rel8 -> 0x70 (C2), disp = +0x1e
        image[0x50..0x52].copy_from_slice(&[0xeb, 0x1e]);
        // C1+0x18 (0x58): jmp rel32 -> 0x20 (P), disp = -0x3d
        let disp_to_p = (-0x3di32).to_le_bytes();
        image[0x58] = 0xe9;
        image[0x59..0x5d].copy_from_slice(&disp_to_p);
        // C2+0x10 (0x80): jmp rel8 -> 0xa0 (G, unrelated function), disp = +0x1e
        image[0x80..0x82].copy_from_slice(&[0xeb, 0x1e]);
        // C2+0x18 (0x88): jmp rel32 -> 0xa0 (G, unrelated function), disp = +0x13
        image[0x88..0x8d].copy_from_slice(&[0xe9, 0x13, 0, 0, 0]);

        let _table = RegisteredTable::install(&mut image, 0x300, &[rf_p, rf_c1, rf_c2, rf_g]);

        for (label, rf, rip_rva, expect_tail_call) in [
            ("P -> C1 (jmp rel8 sibling)", rf_p, 0x28u32, false),
            ("P -> C2 (jmp rel32 2-hop sibling)", rf_p, 0x30, false),
            ("C1 -> C2 (jmp rel8 sibling)", rf_c1, 0x50, false),
            ("C1 -> P (jmp rel32 primary)", rf_c1, 0x58, false),
            ("C2 -> G (jmp rel8 other fn)", rf_c2, 0x80, true),
            ("C2 -> G (jmp rel32 other fn)", rf_c2, 0x88, true),
        ] {
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + u64::from(rip_rva);
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            if expect_tail_call {
                assert_eq!(out.Rsp, sp0 + 8, "{label}: should be recognized as tail call");
            } else {
                assert_ne!(out.Rsp, sp0 + 8, "{label}: sibling jump must not match epilog");
            }
        }
    }

    /// R4: Across `UNW_FLAG_CHAININFO` hops, `SAVE_NONVOL(_FAR)` and `SAVE_XMM128(_FAR)`
    /// in chained parents resolve against the entry frame's establisher frame computed
    /// once at hop 0, while `UWOP_SET_FPREG` in any hop still sets `Rsp` from that hop's
    /// frame register minus offset (preserving N3).
    #[test]
    fn r4_chained_save_nonvol_and_xmm_use_entry_establisher_frame() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let mut stack = TestStack::new(64);
        let sp0 = stack.base();

        // Case A: hop 0 allocates 0x10 (mutating ctx.Rsp), then chains to hop 1 containing
        // SAVE_NONVOL, SAVE_NONVOL_FAR, SAVE_XMM128, SAVE_XMM128_FAR, and ALLOC_SMALL 0x20.
        {
            let mut image = vec![0x90u8; 0x300];
            let parent_codes = [
                unwind_code(0x0c, 4, 3), // SAVE_NONVOL rbx, 0x20 (scaled 4)
                4,
                unwind_code(0x0a, 5, 6), // SAVE_NONVOL_FAR rsi, 0x28
                0x28,
                0,
                unwind_code(0x08, 8, 6), // SAVE_XMM128 xmm6, 0x30 (scaled 3)
                3,
                unwind_code(0x06, 9, 7), // SAVE_XMM128_FAR xmm7, 0x40
                0x40,
                0,
                unwind_code(0x04, 2, 3), // ALLOC_SMALL 0x20
            ];
            write_unwind_info(
                &mut image,
                0x140,
                UnwindSpec { flags: 0, prolog_size: 0x0e, frame_reg: 0, frame_off_scaled: 0 },
                &parent_codes,
                None,
            );
            let parent_rf = rf_entry(0x10, 0x40, 0x140);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 1)], // ALLOC_SMALL 0x10
                Some(parent_rf),
            );
            let child_rf = rf_entry(0x40, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x50;
            ctx.0.Rsp = sp0;
            assert_matches_oracle(
                "chained SAVE_NONVOL(_FAR) + SAVE_XMM128(_FAR) after hop0 ALLOC",
                &image,
                child_rf,
                ctx.0,
                stack.as_slice(),
            );

            // Bounds-check XMM save offset specifically against entry establisher (sp0 + 0x40..0x50)
            // rather than mutated Rsp (sp0 + 0x10 + 0x40..0x60): truncate copy to 0x50 bytes.
            // Return address is at sp0 + 0x30..0x38, XMM7 is at sp0 + 0x40..0x50 (in bounds),
            // whereas mutated Rsp + 0x40 = sp0 + 0x50..0x60 would fail bounds check!
            let mut bounded_ctx = Aligned16(ctx.0);
            assert!(
                unwind_entry_from_copy(
                    image.as_ptr() as usize,
                    image.len(),
                    child_rf,
                    &mut bounded_ctx.0,
                    sp0 as usize,
                    &stack.as_slice()[..0x50],
                ),
                "SAVE_XMM128_FAR at entry_rsp + 0x40 must succeed inside 0x50-byte copy"
            );
        }

        // Case B: hop 0 (`frame_reg = 0`) pops `rbp`, chaining to hop 1 (`frame_reg = 5`,
        // `frame_off = 0x10`) with `SAVE_NONVOL rbx, 0x20` and `UWOP_SET_FPREG` + `ALLOC 0x10`.
        // `SAVE_NONVOL` must use hop 0's establisher (`sp0`), while `SET_FPREG` still sets
        // `Rsp = restored_rbp - 0x10` (preserving N3).
        {
            let mut image = vec![0x90u8; 0x300];
            let saved_rbp = sp0 + 0x60;
            stack.as_mut_slice()[0..8].copy_from_slice(&saved_rbp.to_le_bytes());

            let parent_codes = [
                unwind_code(0x0a, 4, 3), // SAVE_NONVOL rbx, 0x20
                4,
                unwind_code(0x08, 3, 0), // SET_FPREG (rbp - 0x10)
                unwind_code(0x04, 2, 1), // ALLOC_SMALL 0x10
            ];
            write_unwind_info(
                &mut image,
                0x140,
                UnwindSpec { flags: 0, prolog_size: 0x0c, frame_reg: 5, frame_off_scaled: 1 },
                &parent_codes,
                None,
            );
            let parent_rf = rf_entry(0x10, 0x40, 0x140);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(2, 0, 5)], // PUSH_NONVOL rbp
                Some(parent_rf),
            );
            let child_rf = rf_entry(0x40, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x50;
            ctx.0.Rsp = sp0;
            ctx.0.Rbp = sp0 + 0x40;
            assert_matches_oracle(
                "chained hop0 PUSH rbp -> hop1 SAVE_NONVOL + SET_FPREG",
                &image,
                child_rf,
                ctx.0,
                stack.as_slice(),
            );
        }

        // Case C: hop 0 (`frame_reg = 5`, `frame_off = 0x10`) allocates 0x10 and chains to
        // hop 1 (`frame_reg = 5`, `frame_off = 0x10`) with `SAVE_NONVOL` + `SET_FPREG`.
        {
            let mut image = vec![0x90u8; 0x300];
            let parent_codes = [
                unwind_code(0x0a, 4, 3), // SAVE_NONVOL rbx, 0x20
                4,
                unwind_code(0x08, 3, 0), // SET_FPREG
                unwind_code(0x04, 2, 3), // ALLOC_SMALL 0x20
            ];
            write_unwind_info(
                &mut image,
                0x140,
                UnwindSpec { flags: 0, prolog_size: 0x0c, frame_reg: 5, frame_off_scaled: 1 },
                &parent_codes,
                None,
            );
            let parent_rf = rf_entry(0x10, 0x40, 0x140);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 5, frame_off_scaled: 1 },
                &[unwind_code(4, 2, 1)], // ALLOC_SMALL 0x10
                Some(parent_rf),
            );
            let child_rf = rf_entry(0x40, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x50;
            ctx.0.Rsp = sp0;
            ctx.0.Rbp = sp0 + 0x50;
            assert_matches_oracle(
                "chained hop0 fpreg=rbp-0x10 -> hop1 SAVE_NONVOL + SET_FPREG",
                &image,
                child_rf,
                ctx.0,
                stack.as_slice(),
            );
        }
    }

    /// R5: Epilog pop loop accepts REX.W pops (`48 58..5f`, `49 58..5f`) and rejects
    /// `mov rsp, frame_reg` to match `RtlVirtualUnwind`.
    #[test]
    fn r5_epilog_rex_w_pops_and_mov_rsp_match_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let cases: &[(&str, u8, &[u8], bool)] = &[
            ("rex.w pop rbx; ret", 0, &[0x48, 0x5b, 0xc3], true),
            ("rex.wb pop r12; ret", 0, &[0x49, 0x5c, 0xc3], true),
            ("rex.w pop rsi; rex.wb pop r13; ret", 0, &[0x48, 0x5e, 0x49, 0x5d, 0xc3], true),
            ("rex pop rbx; ret", 0, &[0x40, 0x5b, 0xc3], true),
            ("rex.b pop r12; ret", 0, &[0x41, 0x5c, 0xc3], true),
            ("mov rsp, rbp; pop rbp; ret (not epilog)", 5, &[0x48, 0x89, 0xec, 0x5d, 0xc3], false),
            ("mov rsp, r12; pop r12; ret (not epilog)", 12, &[0x4c, 0x89, 0xe4, 0x41, 0x5c, 0xc3], false),
            ("lea rsp, [rbp+0]; pop rbp; ret (epilog)", 5, &[0x48, 0x8d, 0x65, 0x00, 0x5d, 0xc3], true),
        ];

        for &(label, frame_reg, bytes, expect_epilog) in cases {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            let codes: Vec<u16> = if frame_reg != 0 {
                vec![unwind_code(8, 3, 0), unwind_code(4, 2, 7)] // SET_FPREG + ALLOC 0x40
            } else {
                vec![unwind_code(4, 2, 7)] // ALLOC 0x40
            };
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 8,
                    frame_reg,
                    frame_off_scaled: u8::from(frame_reg != 0),
                },
                &codes,
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            ctx.0.Rbp = sp0 + 0x20;
            ctx.0.R12 = sp0 + 0x20;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            let prolog_rsp = if frame_reg != 0 { sp0 + 0x58 } else { sp0 + 0x48 };
            if expect_epilog {
                assert_ne!(out.Rsp, prolog_rsp, "{label}: expected epilog unwind");
            } else {
                assert_eq!(out.Rsp, prolog_rsp, "{label}: expected prolog unwind");
            }
        }
    }

    /// F1: v1 epilogs inside `[BeginAddress, BeginAddress + SizeOfProlog)` (shrink-wrapped
    /// early returns) are recognised before prolog unwinding, matching `RtlVirtualUnwind`.
    #[test]
    fn f1_v1_epilog_inside_prolog_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();

        // Case A: `ret` at rel_off 0 (with active prolog op at offset 0) and at rel_off 4
        // (with active prolog op at offset 4), both inside `prolog_size = 0x10`.
        {
            let mut image = vec![0x90u8; 0x300];
            image[0x10] = 0xc3; // rel_off 0: ret
            image[0x14] = 0xc3; // rel_off 4: ret
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 0x10,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[
                    unwind_code(4, 2, 7), // ALLOC_SMALL 0x40 at offset 4
                    unwind_code(0, 2, 3), // ALLOC_SMALL 0x20 at offset 0
                ],
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            for (label, rel_off) in [("ret at rel_off 0", 0u64), ("ret at rel_off 4", 4u64)] {
                let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
                ctx.0.Rip = image.as_ptr() as u64 + 0x10 + rel_off;
                ctx.0.Rsp = sp0;
                let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
                assert_eq!(out.Rsp, sp0 + 8, "{label}: must unwind as epilog");
            }
        }

        // Case B: `add rsp, 0x20; ret` at rel_off 0 inside `prolog_size = 0x10`.
        {
            let mut image = vec![0x90u8; 0x300];
            image[0x10..0x15].copy_from_slice(&[0x48, 0x83, 0xc4, 0x20, 0xc3]);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 0x10,
                    frame_reg: 0,
                    frame_off_scaled: 0,
                },
                &[unwind_code(8, 2, 7)], // ALLOC_SMALL 0x40 at offset 8
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x10;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(
                "add rsp, 0x20; ret at rel_off 0",
                &image,
                rf,
                ctx.0,
                stack.as_slice(),
            );
            assert_eq!(out.Rsp, sp0 + 0x28);
        }
    }

    /// F2: Chained (or split) chunks can end right before their terminating `ret`; the v1
    /// epilog byte scan must be bounded by the image size (min 64), not `rf.EndAddress`.
    #[test]
    fn f2_v1_epilog_past_chunk_end_address_matches_rtl_virtual_unwind() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let mut image = vec![0x90u8; 0x300];

        // Primary P: [0x10, 0x40), ALLOC_SMALL 0x40.
        // Chained chunk C: [0x40, 0x45), ALLOC_SMALL 0x10, CHAININFO -> P.
        // Epilog `add rsp, 0x20; pop rbx; ret` sits at 0x40..0x46 so `ret` is at 0x45 == C.EndAddress.
        image[0x40..0x46].copy_from_slice(&[0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 7)],
            None,
        );
        let rf_p = rf_entry(0x10, 0x40, 0x100);
        write_unwind_info(
            &mut image,
            0x120,
            UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 0, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(0, 2, 1)],
            Some(rf_p),
        );
        let rf_c = rf_entry(0x40, 0x45, 0x120);

        for (label, rip_rva, expect_rsp) in [
            ("chunk epilog start before EndAddress", 0x40u64, sp0 + 0x30),
            ("chunk epilog pop right before EndAddress", 0x44u64, sp0 + 0x10),
        ] {
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + rip_rva;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf_c, ctx.0, stack.as_slice());
            assert_eq!(out.Rsp, expect_rsp);
        }

        // Epilog ending right at a `PAGE_NOACCESS` boundary inside `image_size`:
        // the 64-byte read falls back to the remaining readable bytes of the page
        // without faulting and still unwinds the epilog.
        let mut guard = GuardedPage::new();
        let page = guard.tail_mut(PAGE);
        page.fill(0x90);
        // Place `add rsp, 0x20; pop rbx; ret` ending at the last byte of the readable page.
        let ep_rva = PAGE - 6;
        page[ep_rva..PAGE].copy_from_slice(&[0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
        write_unwind_info(
            page,
            0x100,
            UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 7)],
            None,
        );
        // EndAddress ends right before the terminating `ret` at `PAGE - 1`.
        let rf_edge = rf_entry(ep_rva as u32, (PAGE - 1) as u32, 0x100);
        let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
        ctx.0.Rip = page.as_ptr() as u64 + ep_rva as u64;
        ctx.0.Rsp = sp0;
        let expected = oracle_virtual_unwind(page, &rf_edge, ctx.0);
        let ok = unwind_entry_from_copy(
            page.as_ptr() as usize,
            PAGE * 2,
            rf_edge,
            &mut ctx.0,
            sp0 as usize,
            stack.as_slice(),
        );
        assert!(ok, "epilog ending at PAGE_NOACCESS boundary must unwind via page-clamped read");
        assert_eq!(ctx.0.Rip, expected.Rip);
        assert_eq!(ctx.0.Rsp, expected.Rsp);
        assert_eq!(ctx.0.Rbx, expected.Rbx);
    }

    /// F3: Version 2 `UWOP_EPILOG` with `UWOP_PUSH_MACHFRAME` (op 10, `op_info` 0 and 1)
    /// restores `Rip` and `Rsp` from the machine frame, matching `RtlVirtualUnwind`.
    #[test]
    fn f3_v2_epilog_with_push_machframe_matches_rtl_virtual_unwind() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let stack = TestStack::new(64);
        let sp0 = stack.base();

        for (label, op_info) in [("v2 epilog machframe op_info=0", 0u8), ("v2 epilog machframe op_info=1", 1u8)] {
            let mut image = vec![0x90u8; 0x300];
            // Case 1: UWOP_EPILOG + ALLOC_SMALL + UWOP_PUSH_MACHFRAME
            let codes = [
                unwind_code(2, 6, 1),       // UWOP_EPILOG size 2 at EndAddress (0x7e..0x80)
                unwind_code(0, 6, 0),
                unwind_code(4, 2, 3),       // ALLOC_SMALL 0x20
                unwind_code(0, 10, op_info), // UWOP_PUSH_MACHFRAME
            ];
            write_unwind_info_version(
                &mut image,
                0x100,
                2,
                UnwindSpec { flags: 0, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
                &codes,
                None,
            );
            let rf = rf_entry(0x10, 0x80, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x7e;
            ctx.0.Rsp = sp0;
            assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());

            // Case 2: UWOP_EPILOG + ALLOC_SMALL + PUSH_NONVOL rbx + UWOP_PUSH_MACHFRAME
            let codes_with_push = [
                unwind_code(3, 6, 1),        // UWOP_EPILOG size 3 at EndAddress (0x7d..0x80)
                unwind_code(0, 6, 0),
                unwind_code(6, 2, 3),        // ALLOC_SMALL 0x20
                unwind_code(2, 0, 3),        // PUSH_NONVOL rbx (1 byte pop)
                unwind_code(0, 10, op_info), // UWOP_PUSH_MACHFRAME
            ];
            write_unwind_info_version(
                &mut image,
                0x140,
                2,
                UnwindSpec { flags: 0, prolog_size: 6, frame_reg: 0, frame_off_scaled: 0 },
                &codes_with_push,
                None,
            );
            let rf_push = rf_entry(0x10, 0x80, 0x140);
            for (sub, rva) in [("before pop", 0x7du64), ("after pop", 0x7eu64)] {
                let mut ctx2 = Aligned16(unsafe { std::mem::zeroed() });
                ctx2.0.Rip = image.as_ptr() as u64 + rva;
                ctx2.0.Rsp = sp0;
                assert_matches_oracle(
                    &format!("{label} with push ({sub})"),
                    &image,
                    rf_push,
                    ctx2.0,
                    stack.as_slice(),
                );
            }

            // Case 3: Chained v2 UWOP_EPILOG -> parent with UWOP_PUSH_MACHFRAME
            write_unwind_info(
                &mut image,
                0x180,
                UnwindSpec { flags: 0, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 3), unwind_code(0, 10, op_info)],
                None,
            );
            let parent_rf = rf_entry(0x10, 0x40, 0x180);
            write_unwind_info_version(
                &mut image,
                0x1c0,
                2,
                UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 0, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(2, 6, 1), unwind_code(0, 6, 0)],
                Some(parent_rf),
            );
            let child_rf = rf_entry(0x40, 0x80, 0x1c0);
            let mut ctx3 = Aligned16(unsafe { std::mem::zeroed() });
            ctx3.0.Rip = image.as_ptr() as u64 + 0x7e;
            ctx3.0.Rsp = sp0;
            assert_matches_oracle(
                &format!("{label} chained"),
                &image,
                child_rf,
                ctx3.0,
                stack.as_slice(),
            );
        }
    }

    /// F4: `ret imm16` (`c2 iw`) in a v1 epilog advances `Rsp` by 8 only (ignoring `imm16`),
    /// matching `RtlVirtualUnwind`.
    #[test]
    fn f4_v1_epilog_ret_imm16_pops_only_8_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let cases: &[(&str, &[u8], u64)] = &[
            ("ret 0x10", &[0xc2, 0x10, 0x00], sp0 + 8),
            ("add rsp, 0x20; ret 0x18", &[0x48, 0x83, 0xc4, 0x20, 0xc2, 0x18, 0x00], sp0 + 0x28),
            ("pop rbx; ret 0x20", &[0x5b, 0xc2, 0x20, 0x00], sp0 + 0x10),
        ];

        for &(label, bytes, expect_rsp) in cases {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 7)], // ALLOC_SMALL 0x40
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            assert_eq!(out.Rsp, expect_rsp);
        }
    }

    /// F5: A `jmp rel8`/`jmp rel32` targeting the function's own primary `BeginAddress`
    /// (including from a chained sibling chunk) is a tail call, while `BeginAddress + 1`
    /// or later stays intra-function, matching `RtlVirtualUnwind`.
    #[test]
    fn f5_v1_epilog_jmp_to_primary_begin_is_tail_call_matches_rtl_virtual_unwind() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let mut image = vec![0x90u8; 0x500];

        let rf_p = rf_entry(0x10, 0x40, 0x100);
        let rf_c1 = rf_entry(0x40, 0x70, 0x120);

        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 7)], // ALLOC_SMALL 0x40
            None,
        );
        write_unwind_info(
            &mut image,
            0x120,
            UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 4, frame_reg: 0, frame_off_scaled: 0 },
            &[unwind_code(4, 2, 1)], // ALLOC_SMALL 0x10
            Some(rf_p),
        );

        // P at 0x20: jmp rel8 -> 0x10 (P.BeginAddress), disp = 0x10 - 0x22 = -0x12
        image[0x20..0x22].copy_from_slice(&[0xeb, (-0x12i8) as u8]);
        // P at 0x24: jmp rel8 -> 0x11 (P.BeginAddress + 1), disp = 0x11 - 0x26 = -0x15
        image[0x24..0x26].copy_from_slice(&[0xeb, (-0x15i8) as u8]);
        // P at 0x28: jmp rel32 -> 0x10 (P.BeginAddress), disp = 0x10 - 0x2d = -0x1d
        image[0x28] = 0xe9;
        image[0x29..0x2d].copy_from_slice(&(-0x1di32).to_le_bytes());
        // P at 0x30: jmp rel32 -> 0x11 (P.BeginAddress + 1), disp = 0x11 - 0x35 = -0x24
        image[0x30] = 0xe9;
        image[0x31..0x35].copy_from_slice(&(-0x24i32).to_le_bytes());

        // C1 at 0x50: jmp rel8 -> 0x10 (P.BeginAddress), disp = 0x10 - 0x52 = -0x42
        image[0x50..0x52].copy_from_slice(&[0xeb, (-0x42i8) as u8]);
        // C1 at 0x54: jmp rel32 -> 0x10 (P.BeginAddress), disp = 0x10 - 0x59 = -0x49
        image[0x54] = 0xe9;
        image[0x55..0x59].copy_from_slice(&(-0x49i32).to_le_bytes());
        // C1 at 0x5c: jmp rel32 -> 0x11 (P.BeginAddress + 1), disp = 0x11 - 0x61 = -0x50
        image[0x5c] = 0xe9;
        image[0x5d..0x61].copy_from_slice(&(-0x50i32).to_le_bytes());
        // C1 at 0x64: jmp rel8 -> 0x40 (C1.BeginAddress), disp = 0x40 - 0x66 = -0x26
        image[0x64..0x66].copy_from_slice(&[0xeb, (-0x26i8) as u8]);

        let _table = RegisteredTable::install(&mut image, 0x300, &[rf_p, rf_c1]);

        for (label, rf, rip_rva, expect_tail_call) in [
            ("P -> P.Begin (rel8)", rf_p, 0x20u32, true),
            ("P -> P.Begin+1 (rel8)", rf_p, 0x24, false),
            ("P -> P.Begin (rel32)", rf_p, 0x28, true),
            ("P -> P.Begin+1 (rel32)", rf_p, 0x30, false),
            ("C1 -> P.Begin (rel8)", rf_c1, 0x50, true),
            ("C1 -> P.Begin (rel32)", rf_c1, 0x54, true),
            ("C1 -> P.Begin+1 (rel32)", rf_c1, 0x5c, false),
            ("C1 -> C1.Begin (rel8)", rf_c1, 0x64, false),
        ] {
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + u64::from(rip_rva);
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            if expect_tail_call {
                assert_eq!(out.Rsp, sp0 + 8, "{label}: expected tail call");
            } else {
                assert_ne!(out.Rsp, sp0 + 8, "{label}: expected same-function branch");
            }
        }
    }

    /// N1 (round 4): `pop rsp` in a v1 epilog writes the popped value to `Rsp` before
    /// adding 8, matching `RtlVirtualUnwind` (`5c c3` yields `Rsp = slot0 + 0x10`).
    #[test]
    fn n1_r4_v1_epilog_pop_rsp_writes_before_add_8_matches_rtl_virtual_unwind() {
        let mut stack = TestStack::new(64);
        let sp0 = stack.base();
        let slot0 = sp0 + 0x40;
        stack.as_mut_slice()[0..8].copy_from_slice(&slot0.to_le_bytes());

        for (label, bytes) in [
            ("pop rsp; ret (5c c3)", &[0x5cu8, 0xc3][..]),
            ("rex.w pop rsp; ret (48 5c c3)", &[0x48, 0x5c, 0xc3][..]),
        ] {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 7)],
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            assert_eq!(out.Rsp, slot0 + 0x10);
        }
    }

    /// N2 (round 4): `lea rsp, [reg]` with mod 0 and `lea rsp, [r12+disp]` (SIB forms)
    /// are rejected as epilog stack restores, matching `RtlVirtualUnwind`.
    #[test]
    fn n2_r4_v1_epilog_lea_rsp_rejects_mod0_and_sib_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let cases: &[(&str, u8, &[u8], bool)] = &[
            ("lea rsp, [rbx]; ret (mod 0)", 3, &[0x48, 0x8d, 0x23, 0xc3], false),
            ("lea rsp, [rsi]; ret (mod 0)", 6, &[0x48, 0x8d, 0x26, 0xc3], false),
            ("lea rsp, [r15]; ret (mod 0)", 15, &[0x49, 0x8d, 0x27, 0xc3], false),
            ("lea rsp, [r12]; ret (mod 0 SIB)", 12, &[0x49, 0x8d, 0x24, 0x24, 0xc3], false),
            ("lea rsp, [r12+0x10]; ret (mod 1 SIB)", 12, &[0x49, 0x8d, 0x64, 0x24, 0x10, 0xc3], false),
            ("lea rsp, [r12+0x10]; ret (mod 2 SIB)", 12, &[0x49, 0x8d, 0xa4, 0x24, 0x10, 0, 0, 0, 0xc3], false),
            ("lea rsp, [r12+SIB-byte-as-disp8]; ret (49 8d 64 24 c3)", 12, &[0x49, 0x8d, 0x64, 0x24, 0xc3], true),
            ("lea rsp, [rbp+0x10]; ret (mod 1 valid)", 5, &[0x48, 0x8d, 0x65, 0x10, 0xc3], true),
            ("lea rsp, [rbp+0x10]; ret (mod 2 valid)", 5, &[0x48, 0x8d, 0xa5, 0x10, 0, 0, 0, 0xc3], true),
            ("lea rsp, [r13+0x10]; ret (mod 1 valid)", 13, &[0x49, 0x8d, 0x65, 0x10, 0xc3], true),
        ];

        for &(label, frame_reg, bytes, expect_epilog) in cases {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec {
                    flags: 0,
                    prolog_size: 8,
                    frame_reg,
                    frame_off_scaled: 1,
                },
                &[unwind_code(8, 3, 0), unwind_code(4, 2, 7)], // SET_FPREG + ALLOC 0x40
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            ctx.0.Rbx = sp0 + 0x20;
            ctx.0.Rbp = sp0 + 0x20;
            ctx.0.Rsi = sp0 + 0x20;
            ctx.0.R12 = sp0 + 0x20;
            ctx.0.R13 = sp0 + 0x20;
            ctx.0.R15 = sp0 + 0x20;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            let prolog_rsp = sp0 + 0x58; // (sp0 + 0x20 - 0x10) + 0x40 + 8
            if expect_epilog {
                assert_ne!(out.Rsp, prolog_rsp, "{label}: expected epilog");
            } else {
                assert_eq!(out.Rsp, prolog_rsp, "{label}: expected prolog unwind");
            }
        }
    }

    /// N3 (round 4): `f2 c3` (`repne`/`bnd ret`) terminates a v1 epilog, matching
    /// `RtlVirtualUnwind`.
    #[test]
    fn n3_r4_v1_epilog_repne_ret_f2_c3_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        for (label, bytes, expect_rsp) in [
            ("f2 c3", &[0xf2u8, 0xc3][..], sp0 + 8),
            ("add rsp, 0x20; pop rbx; f2 c3", &[0x48, 0x83, 0xc4, 0x20, 0x5b, 0xf2, 0xc3][..], sp0 + 0x30),
        ] {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 7)], // ALLOC_SMALL 0x40
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            assert_eq!(out.Rsp, expect_rsp);
        }
    }

    /// N4 (round 4): `add rsp, imm8` / `add rsp, imm32` with negative immediates in a v1
    /// epilog are accepted with signed semantics, matching `RtlVirtualUnwind`.
    #[test]
    fn n4_r4_v1_epilog_add_rsp_negative_imm_matches_rtl_virtual_unwind() {
        let stack = TestStack::new(128);
        let sp0 = stack.base() + 0x40;
        for (label, bytes) in [
            ("add rsp, -0x10 (imm8); ret", &[0x48u8, 0x83, 0xc4, 0xf0, 0xc3][..]),
            ("add rsp, -0x10 (imm32); ret", &[0x48, 0x81, 0xc4, 0xf0, 0xff, 0xff, 0xff, 0xc3][..]),
            ("add rsp, -0x10 (imm8); pop rbx; ret", &[0x48, 0x83, 0xc4, 0xf0, 0x5b, 0xc3][..]),
        ] {
            let mut image = vec![0x90u8; 0x300];
            image[0x40..0x40 + bytes.len()].copy_from_slice(bytes);
            write_unwind_info(
                &mut image,
                0x100,
                UnwindSpec { flags: 0, prolog_size: 8, frame_reg: 0, frame_off_scaled: 0 },
                &[unwind_code(4, 2, 7)], // ALLOC_SMALL 0x40
                None,
            );
            let rf = rf_entry(0x10, 0x60, 0x100);
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x40;
            ctx.0.Rsp = sp0;
            let out = assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
            assert_ne!(out.Rsp, sp0 + 0x48, "{label}: must unwind as epilog");
        }
    }

    /// N5 (round 4): Chained hop 0 with `frame_reg != 0` and an inactive `UWOP_SET_FPREG`
    /// still uses `frame_reg - frame_off` as its establisher frame, while an unchained
    /// frame with an inactive `UWOP_SET_FPREG` still uses `Rsp`, matching `RtlVirtualUnwind`.
    #[test]
    fn n5_r4_chained_hop0_inactive_set_fpreg_uses_frame_reg_matches_rtl_virtual_unwind() {
        const UNW_FLAG_CHAININFO: u8 = 4;
        let stack = TestStack::new(64);
        let sp0 = stack.base();
        let mut image = vec![0x90u8; 0x300];

        // Parent hop 1: SAVE_NONVOL rsi (off 0x18), ALLOC_SMALL 0x20.
        write_unwind_info(
            &mut image,
            0x140,
            UnwindSpec { flags: 0, prolog_size: 0x0c, frame_reg: 5, frame_off_scaled: 1 },
            &[
                unwind_code(0x08, 4, 6), // SAVE_NONVOL rsi, 0x18 (scaled 3)
                3,
                unwind_code(0x04, 2, 3), // ALLOC_SMALL 0x20
            ],
            None,
        );
        let parent_rf = rf_entry(0x10, 0x40, 0x140);

        // Chained hop 0: frame_reg = 5, frame_off = 0x10, prolog_size = 0x10.
        // SET_FPREG at code_off 0x0c (inactive at rel_off 6), SAVE_NONVOL rbx at 0x04 (active).
        write_unwind_info(
            &mut image,
            0x100,
            UnwindSpec { flags: UNW_FLAG_CHAININFO, prolog_size: 0x10, frame_reg: 5, frame_off_scaled: 1 },
            &[
                unwind_code(0x0c, 3, 0), // inactive SET_FPREG
                unwind_code(0x04, 4, 3), // active SAVE_NONVOL rbx, 0x10 (scaled 2)
                2,
            ],
            Some(parent_rf),
        );
        let child_rf = rf_entry(0x40, 0x80, 0x100);

        // Unchained counterpart with identical hop 0 codes (inactive SET_FPREG must use Rsp).
        write_unwind_info(
            &mut image,
            0x180,
            UnwindSpec { flags: 0, prolog_size: 0x10, frame_reg: 5, frame_off_scaled: 1 },
            &[
                unwind_code(0x0c, 3, 0), // inactive SET_FPREG
                unwind_code(0x04, 4, 3), // active SAVE_NONVOL rbx, 0x10 (scaled 2)
                2,
            ],
            None,
        );
        let unchained_rf = rf_entry(0x40, 0x80, 0x180);

        for (label, rf) in [
            ("chained hop0 inactive SET_FPREG", child_rf),
            ("unchained hop0 inactive SET_FPREG", unchained_rf),
        ] {
            let mut ctx = Aligned16(unsafe { std::mem::zeroed() });
            ctx.0.Rip = image.as_ptr() as u64 + 0x46; // rel_off 6 inside prolog_size 0x10
            ctx.0.Rsp = sp0;
            ctx.0.Rbp = sp0 + 0x50; // establisher = sp0 + 0x40 != sp0
            assert_matches_oracle(label, &image, rf, ctx.0, stack.as_slice());
        }
    }

    /// `emulate_amd_only` on an illegal-instruction exception at `rip`.
    fn emulate_at(rip: usize, rax: u64) -> (bool, CONTEXT) {
        // SAFETY: zeroed is a valid record and context.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ILLEGAL_INSTRUCTION;
        // SAFETY: as above.
        let mut context = Aligned16(unsafe { std::mem::zeroed() });
        context.0.Rip = rip as u64;
        context.0.Rax = rax;
        let mut info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context.0 };
        // SAFETY: a record and context of ours; the code at `rip` is ours.
        let done = unsafe { emulate_amd_only(&mut info) };
        (done, context.0)
    }

    /// `clzero` on a line that may not be written is left to fault as on the
    /// console, not written from inside the exception handler.
    #[test]
    fn clzero_fallback_writes_only_writable_lines() {
        let pages = Pages::new(2);
        let (code, data) = (pages.0, pages.0 + 0x1000);
        // SAFETY: our pages, writable now.
        unsafe {
            std::ptr::copy_nonoverlapping([0x0fu8, 0x01, 0xfc].as_ptr(), code as *mut u8, 3);
            std::ptr::write_bytes(data as *mut u8, 0xAB, 0x1000);
        }
        // A read-only line: declined, unchanged. (First: a thread remembers
        // a region it found writable, `console_insn::Regions`.)
        pages.protect(1, PAGE_READONLY);
        let (done, _) = emulate_at(code, data as u64 + 0x80);
        assert!(!done);
        // SAFETY: our page, readable.
        let line = unsafe { std::slice::from_raw_parts((data + 0x80) as *const u8, 64) };
        assert!(line.iter().all(|&b| b == 0xAB));
        // A writable line: zeroed, the instruction stepped over.
        pages.protect(1, windows_sys::Win32::System::Memory::PAGE_READWRITE);
        let (done, context) = emulate_at(code, data as u64 + 0x45);
        assert!(done);
        assert_eq!(context.Rip, code as u64 + 3);
        // SAFETY: our page.
        let line = unsafe { std::slice::from_raw_parts((data + 0x40) as *const u8, 64) };
        assert!(line.iter().all(|&b| b == 0));
    }

    /// An instruction at the end of a page before one that may not be read
    /// is decoded from the bytes of its own page alone, or declined.
    #[test]
    fn fallback_decoding_reads_nothing_past_the_page() {
        let pages = Pages::new(2);
        let last = pages.0 + 0xFFF;
        for byte in [0x66u8, 0x0f] {
            // SAFETY: our page.
            unsafe { (last as *mut u8).write(byte) };
            pages.protect(0, PAGE_EXECUTE_READ);
            pages.protect(1, PAGE_NOACCESS);
            let (done, _) = emulate_at(last, 0);
            assert!(!done, "{byte:#x}");
            pages.protect(0, windows_sys::Win32::System::Memory::PAGE_READWRITE);
        }
    }

    /// A `clwb` instruction inside the last 14 bytes of a page (before an
    /// inaccessible page) is still emulated when its full encoding fits in
    /// the page, and declined if its displacement would run past the page.
    #[test]
    fn clwb_near_page_end_is_emulated_without_reading_past_the_page() {
        let pages = Pages::new(2);
        let at = pages.0 + 0xFFA; // 6 bytes left in page 0.
        pages.protect(1, PAGE_NOACCESS);

        // 4-byte `clwb [rax]`: fits completely in 0xFFA..0x1000.
        // SAFETY: page 0 is read-write.
        unsafe { std::ptr::copy_nonoverlapping([0x66u8, 0x0f, 0xae, 0x30].as_ptr(), at as *mut u8, 4) };
        pages.protect(0, PAGE_EXECUTE_READ);
        let (done, context) = emulate_at(at, 0);
        assert!(done);
        assert_eq!(context.Rip, (at + 4) as u64);

        // 6-byte `clwb [rsp + 0x10]`: fills 0xFFA..0x1000 exactly.
        pages.protect(0, windows_sys::Win32::System::Memory::PAGE_READWRITE);
        // SAFETY: page 0 is read-write.
        unsafe {
            std::ptr::copy_nonoverlapping([0x66u8, 0x0f, 0xae, 0x74, 0x24, 0x10].as_ptr(), at as *mut u8, 6);
        }
        pages.protect(0, PAGE_EXECUTE_READ);
        let (done, context) = emulate_at(at, 0);
        assert!(done);
        assert_eq!(context.Rip, (at + 6) as u64);

        // Truncated 8-byte `clwb [rax + disp32]`: needs 8 bytes, only 6 in page.
        pages.protect(0, windows_sys::Win32::System::Memory::PAGE_READWRITE);
        // SAFETY: page 0 is read-write.
        unsafe {
            std::ptr::copy_nonoverlapping([0x66u8, 0x0f, 0xae, 0xb0, 0x00, 0x00].as_ptr(), at as *mut u8, 6);
        }
        pages.protect(0, PAGE_EXECUTE_READ);
        let (done, _) = emulate_at(at, 0);
        assert!(!done);
    }

    /// The walk stops at a stack pointer whose read would end past the stack
    /// (or past the address space) or that is not aligned for it.
    #[test]
    fn unwinding_stops_at_a_stack_pointer_it_cannot_read() {
        let stack = [0u64; 4];
        let low = stack.as_ptr() as usize;
        for (rsp, high) in [
            (usize::MAX - 7, usize::MAX),
            (low + 1, low + 32),
            (low + 32, low + 32),
        ] {
            // SAFETY: zeroed is a valid context.
            let mut context: CONTEXT = unsafe { std::mem::zeroed() };
            // No function table covers this address: the walk reads at rsp.
            context.Rip = 0x10;
            context.Rsp = rsp as u64;
            let mut frames = Vec::with_capacity(MAX_FRAMES);
            unwind_into(context, low, high, &mut frames);
            assert_eq!(frames, [0x10], "{rsp:#x}");
        }
        // The last aligned slot is still read.
        let stack = [0u64, 0x20];
        let low = stack.as_ptr() as usize;
        // SAFETY: as above.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        context.Rip = 0x10;
        context.Rsp = (low + 8) as u64;
        let mut frames = Vec::with_capacity(MAX_FRAMES);
        unwind_into(context, low, low + 16, &mut frames);
        assert_eq!(frames, [0x10, 0x20]);
    }

    /// A console that cannot be written (here a read-only file) neither
    /// panics the report nor keeps it from the crash log. Runs in a child
    /// process so stderr, the panic hook and `LOG` stay untouched here.
    #[test]
    fn a_failing_stderr_does_not_stop_the_crash_log() {
        const CHILD_ENV: &str = "LARP_CRASH_TEST_FAILING_STDERR";
        const LOG_ENV: &str = "LARP_CRASH_LOG";

        if std::env::var_os(CHILD_ENV).is_some() {
            let log = std::path::PathBuf::from(std::env::var_os(LOG_ENV).unwrap());
            log_crashes_to(log);
            log_crash("larp: a test failure");
            return;
        }

        let dir = std::env::temp_dir().join(format!("larp-loader-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("crash.log");
        let console = dir.join("console.txt");
        std::fs::write(&console, "").unwrap();
        let read_only = std::fs::File::open(&console).unwrap();

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crash::tests::a_failing_stderr_does_not_stop_the_crash_log",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(LOG_ENV, &log)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(read_only))
            .status()
            .unwrap();

        assert!(status.success(), "child exited with {status}");
        assert!(std::fs::read_to_string(&log).unwrap().contains("larp: a test failure"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
