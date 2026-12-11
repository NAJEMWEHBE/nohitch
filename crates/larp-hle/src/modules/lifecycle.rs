//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first suspends it (its suspend
//! routines run, and it has a second to save) and then ends the process.
//! Closing the title's window does the same here; a new launch then starts
//! `larp` again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

type Routine = extern "system" fn(quiesced: u8, context: *mut c_void);

/// Registration id, routine and context of each suspend routine.
static ROUTINES: Mutex<Vec<(usize, Routine, usize)>> = Mutex::new(Vec::new());

fn routines() -> MutexGuard<'static, Vec<(usize, Routine, usize)>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    routines().push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    routines().retain(|&(id, ..)| id != registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("larp.wndproc");

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches).
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let fitted = fit_into(&area, width, height);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::debug!(width, height, to = ?fitted, "title window: fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
    }
}

/// What the title window's procedure does with a closing message
/// ([`close_action`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    /// A close: the title is suspended and ended ([`end_title`]); the
    /// message goes no further (a console title never sees one).
    End,
    /// The window the picture is shown in is being destroyed: the title's
    /// procedure sees it, the thread's message loop is told to end
    /// (`PostQuitMessage(0)`) and the title is ended, so nothing sleeps on
    /// in a frame loop for a window that is no more.
    QuitAndEnd,
    /// Not a close: on to the rest of the procedure.
    Pass,
}

/// The [`Close`] for `message` to a window that is (or is not) the one the
/// picture is shown in: a user close (close button, Alt+F4, window or
/// taskbar menu: `WM_SYSCOMMAND`/`SC_CLOSE`) or a direct `WM_CLOSE` (sent
/// by another program, or by the default procedure) of the shown window
/// ends the title; a `WM_DESTROY` of it quits too. Another window's close or
/// destruction (a splash window, a child) is the title's own business.
fn close_action(message: u32, wparam: usize, shown: bool) -> Close {
    match message {
        wm::WM_SYSCOMMAND if shown && wparam & 0xFFF0 == wm::SC_CLOSE as usize => Close::End,
        wm::WM_CLOSE if shown => Close::End,
        wm::WM_DESTROY if shown => Close::QuitAndEnd,
        _ => Close::Pass,
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match close_action(message, wparam, larp_gpu::is_shown_window(hwnd)) {
        Close::End => {
            end_title("window closed", Box::new(|| {}));
            return 0;
        }
        Close::QuitAndEnd => {
            // SAFETY: the procedure `hook` stored sees its window's end as
            // the system would send it.
            let result = unsafe { call_title(hwnd, message, wparam, lparam) };
            // SAFETY: posts WM_QUIT to this (the window's) thread.
            unsafe { wm::PostQuitMessage(0) };
            end_title("window destroyed", Box::new(|| {}));
            return result;
        }
        Close::Pass => {}
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // Alt+Enter is the layer's (a console title has no such key): the
    // window the picture is shown in becomes a borderless one over its
    // monitor, or goes back. The performance overlay's keys (Right Shift +
    // F12, + F11) are the layer's too: a press that matched goes no
    // further, to the title or its input. Then mouse and keyboard
    // (`gameinput::mnk`): buttons, the wheel, the cursor.
    if let Some(result) = larp_gpu::before_title(hwnd, message, wparam, lparam) {
        return result;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    unsafe { call_title(hwnd, message, wparam, lparam) }
}

/// The title's own procedure for `message`, the one `hook` stored.
///
/// # Safety
/// `hwnd` is a window `hook` hooked, on its own thread.
unsafe fn call_title(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: as the caller promises; the stored procedure is called the way
    // the system would.
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    }
}

/// A present found the window it shows in gone (destroyed some way no
/// message of ours saw): the title is ended as on a close.
fn window_gone() {
    end_title("the window is gone", Box::new(|| {}));
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let suspend = routines().clone();
    tracing::info!(routines = suspend.len(), "title: suspending ({why})");
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("title: ending ({how})");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        larp_tracy::thread_name("larp: title suspend routines");
        super::placement::title_thread();
        for (_, routine, context) in suspend {
            routine(1, context as *mut c_void);
        }
        finish("suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("did not finish suspending in time");
    });
}

/// Set in the environment of a relaunched `larp`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "LARP_RELAUNCHED_FROM";

/// Starts `larp` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunch: started"),
        Err(e) => tracing::warn!(%e, "relaunch: failed, the title just ends"),
    }
}

/// In a relaunched `larp`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // Session-wide frame timeline breakdown and GPU pass summary at exit.
    larp_gpu::frametime::log_exit_summary();
    // Compiled host pipelines kept for the next run.
    larp_gpu::pipeline::save_pipeline_cache();
    // The live telemetry's last samples written, its thread joined.
    larp_gpu::livetelemetry::shutdown();
    // The audio summary: late refills, underruns, decode times.
    super::audio::exit_summary();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    larp_gpu::on_window_gone(window_gone);
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_and_direct_closes_end_the_title() {
        let sc_close = wm::SC_CLOSE as usize;
        assert_eq!(close_action(wm::WM_SYSCOMMAND, sc_close, true), Close::End);
        // The low four bits of SC_* are the system's own.
        assert_eq!(close_action(wm::WM_SYSCOMMAND, sc_close | 0x3, true), Close::End);
        // A WM_CLOSE sent directly (another program, the default procedure).
        assert_eq!(close_action(wm::WM_CLOSE, 0, true), Close::End);
    }

    #[test]
    fn closing_another_window_of_the_title_does_not_end_it() {
        // A splash window or a child closed: the title's own business.
        assert_eq!(close_action(wm::WM_CLOSE, 0, false), Close::Pass);
        assert_eq!(close_action(wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize, false), Close::Pass);
    }

    #[test]
    fn destroying_the_shown_window_quits_and_ends() {
        assert_eq!(close_action(wm::WM_DESTROY, 0, true), Close::QuitAndEnd);
        // Another window of the title's (a splash window, a child) is its
        // own business.
        assert_eq!(close_action(wm::WM_DESTROY, 0, false), Close::Pass);
    }

    #[test]
    fn other_messages_pass() {
        assert_eq!(close_action(wm::WM_SYSCOMMAND, wm::SC_KEYMENU as usize, true), Close::Pass);
        assert_eq!(close_action(wm::WM_SYSCOMMAND, wm::SC_MINIMIZE as usize, true), Close::Pass);
        assert_eq!(close_action(wm::WM_NCDESTROY, 0, true), Close::Pass);
        assert_eq!(close_action(wm::WM_PAINT, 0, true), Close::Pass);
        assert_eq!(close_action(wm::WM_QUIT, 0, true), Close::Pass);
    }

    #[test]
    fn a_large_window_is_fitted_keeping_its_shape() {
        let area = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(fit_into(&area, wm::CW_USEDEFAULT, 720), (wm::CW_USEDEFAULT, 720));
    }
}
