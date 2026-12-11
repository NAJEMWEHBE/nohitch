//! Real Runtime launcher for the Control Deck.
//!
//! Starts `nohitch-runtime.exe run <title exe> --execute` as a child process (no shell),
//! with only the environment the Runtime actually reads, writes its output to a log in
//! the state folder, and reports the child's real state and exit code.
//!
//! The title exe is always a file the user picked; nothing here knows any title by name.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// File name of the Runtime binary, expected beside the Control Deck exe.
pub const RUNTIME_EXE_NAME: &str = "nohitch-runtime.exe";
/// Override for the Runtime binary path (development builds).
pub const RUNTIME_EXE_VAR: &str = "NOHITCH_RUNTIME_EXE";
/// Log file the child's stdout and stderr go to, inside the state folder.
pub const LAUNCH_LOG_NAME: &str = "runtime-launch.log";
/// Lines of log returned with each status.
const LOG_TAIL_LINES: usize = 12;
/// Bytes read from the end of the log to find the tail.
const LOG_TAIL_BYTES: u64 = 16 * 1024;
/// Upper bound for the compile-worker setting passed to the Runtime.
const MAX_PIPELINE_WORKERS: u32 = 256;

/// Settings sent with a launch: only ones the Runtime reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSettings {
    /// `LARP_PIPELINE_WORKERS`.
    pub pipeline_workers: Option<u32>,
    /// `NOHITCH_TELEMETRY` (`1` or `0`).
    pub telemetry: bool,
}

/// Everything needed to start the child, decided before spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub log_path: PathBuf,
}

/// The child's state as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProcessStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub log_tail: Vec<String>,
    pub log_path: String,
}

/// Where the Runtime binary is: `NOHITCH_RUNTIME_EXE` if set, else beside `deck_exe`.
pub fn resolve_runtime_exe(deck_exe: &Path, override_var: Option<OsString>) -> PathBuf {
    if let Some(v) = override_var.filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    deck_exe
        .parent()
        .map(|d| d.join(RUNTIME_EXE_NAME))
        .unwrap_or_else(|| PathBuf::from(RUNTIME_EXE_NAME))
}

/// Checks the inputs and builds the plan. Nothing is started here.
pub fn build_launch_plan(
    runtime_exe: &Path,
    title_exe: &Path,
    settings: &LaunchSettings,
    state_dir: &Path,
) -> Result<LaunchPlan, String> {
    if !title_exe.is_absolute() {
        return Err("Use the full path to the title .exe.".into());
    }
    let is_exe = title_exe
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return Err("The title must be a .exe file.".into());
    }
    if !title_exe.is_file() {
        return Err(format!("Title not found: {}", title_exe.display()));
    }
    if !runtime_exe.is_file() {
        return Err(format!(
            "{RUNTIME_EXE_NAME} not found next to the Control Deck ({}).",
            runtime_exe.display()
        ));
    }

    let mut env = vec![
        ("NOHITCH_STATE_DIR".to_string(), state_dir.to_string_lossy().into_owned()),
        ("NOHITCH_TELEMETRY".to_string(), if settings.telemetry { "1" } else { "0" }.to_string()),
    ];
    if let Some(n) = settings.pipeline_workers {
        let n = n.clamp(1, MAX_PIPELINE_WORKERS);
        env.push(("LARP_PIPELINE_WORKERS".to_string(), n.to_string()));
    }

    let cwd = runtime_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    Ok(LaunchPlan {
        program: runtime_exe.to_path_buf(),
        args: vec![
            OsString::from("run"),
            title_exe.as_os_str().to_os_string(),
            OsString::from("--execute"),
        ],
        env,
        cwd,
        log_path: state_dir.join(LAUNCH_LOG_NAME),
    })
}

/// Last `LOG_TAIL_LINES` non-empty lines of the log (lossy UTF-8).
pub fn read_log_tail(path: &Path) -> Vec<String> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = strip_ansi(&String::from_utf8_lossy(&buf));
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let skip = lines.len().saturating_sub(LOG_TAIL_LINES);
    lines.into_iter().skip(skip).collect()
}

/// Removes terminal colour sequences (`ESC [ ... letter`) the Runtime's logger writes.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

struct Tracked {
    child: Child,
    pid: u32,
    exit_code: Option<i32>,
    exited: bool,
    log_path: PathBuf,
}

/// Holds at most one Runtime child.
#[derive(Default)]
pub struct Launcher {
    inner: Mutex<Option<Tracked>>,
}

impl Launcher {
    /// Starts the plan. Refuses while a previous child is still running.
    pub fn start(&self, plan: &LaunchPlan) -> Result<RuntimeProcessStatus, String> {
        let mut guard = self.inner.lock().map_err(|_| "launcher state poisoned".to_string())?;
        if let Some(t) = guard.as_mut() {
            refresh(t);
            if !t.exited {
                return Err(format!("The Runtime is already running (process {}).", t.pid));
            }
        }

        if let Some(dir) = plan.log_path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("Cannot create state folder: {e}"))?;
        }
        let log = File::create(&plan.log_path).map_err(|e| format!("Cannot create launch log: {e}"))?;
        let log_err = log.try_clone().map_err(|e| format!("Cannot open launch log: {e}"))?;

        let mut cmd = Command::new(&plan.program);
        cmd.args(&plan.args)
            .current_dir(&plan.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        for (k, v) in &plan.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd.spawn().map_err(|e| format!("Could not start the Runtime: {e}"))?;
        let pid = child.id();
        *guard = Some(Tracked {
            child,
            pid,
            exit_code: None,
            exited: false,
            log_path: plan.log_path.clone(),
        });
        Ok(status_of(guard.as_mut()))
    }

    /// The child's current state, reaping it if it has exited.
    pub fn status(&self) -> RuntimeProcessStatus {
        match self.inner.lock() {
            Ok(mut guard) => status_of(guard.as_mut()),
            Err(_) => status_of(None),
        }
    }

    /// Ends the child if it is running, then reports its state.
    pub fn stop(&self) -> RuntimeProcessStatus {
        let Ok(mut guard) = self.inner.lock() else {
            return status_of(None);
        };
        if let Some(t) = guard.as_mut() {
            refresh(t);
            if !t.exited {
                let _ = t.child.kill();
                if let Ok(st) = t.child.wait() {
                    t.exited = true;
                    t.exit_code = st.code();
                }
            }
        }
        status_of(guard.as_mut())
    }
}

fn refresh(t: &mut Tracked) {
    if t.exited {
        return;
    }
    if let Ok(Some(st)) = t.child.try_wait() {
        t.exited = true;
        t.exit_code = st.code();
    }
}

fn status_of(t: Option<&mut Tracked>) -> RuntimeProcessStatus {
    match t {
        None => RuntimeProcessStatus {
            running: false,
            pid: None,
            exit_code: None,
            log_tail: Vec::new(),
            log_path: String::new(),
        },
        Some(t) => {
            refresh(t);
            RuntimeProcessStatus {
                running: !t.exited,
                pid: Some(t.pid),
                exit_code: t.exit_code,
                log_tail: read_log_tail(&t.log_path),
                log_path: t.log_path.to_string_lossy().into_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A temp folder removed when the test ends.
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("nohitch-launcher-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    fn system32(name: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root).join("System32").join(name)
    }

    fn wait_exit(l: &Launcher) -> RuntimeProcessStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let s = l.status();
            if !s.running || Instant::now() > deadline {
                return s;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn runtime_resolves_beside_the_deck_or_from_override() {
        let deck = Path::new(r"D:\Apps\NoHitch\NoHitch-Control-Deck.exe");
        assert_eq!(
            resolve_runtime_exe(deck, None),
            PathBuf::from(r"D:\Apps\NoHitch\nohitch-runtime.exe")
        );
        assert_eq!(
            resolve_runtime_exe(deck, Some(OsString::from(r"E:\dev\larp.exe"))),
            PathBuf::from(r"E:\dev\larp.exe")
        );
        assert_eq!(
            resolve_runtime_exe(deck, Some(OsString::new())),
            PathBuf::from(r"D:\Apps\NoHitch\nohitch-runtime.exe")
        );
    }

    #[test]
    fn plan_rejects_bad_inputs() {
        let state = temp_dir("reject");
        let runtime = system32("where.exe");
        let s = LaunchSettings { pipeline_workers: Some(4), telemetry: true };
        assert!(build_launch_plan(&runtime, Path::new("title.exe"), &s, &state)
            .unwrap_err()
            .contains("full path"));
        assert!(build_launch_plan(&runtime, &system32("drivers\\etc\\hosts"), &s, &state)
            .unwrap_err()
            .contains(".exe"));
        assert!(build_launch_plan(&runtime, &state.join("missing.exe"), &s, &state)
            .unwrap_err()
            .contains("not found"));
        assert!(build_launch_plan(&state.join("no-runtime.exe"), &runtime, &s, &state)
            .unwrap_err()
            .contains(RUNTIME_EXE_NAME));
    }

    #[test]
    fn plan_runs_the_title_with_only_real_settings() {
        let state = temp_dir("plan");
        let runtime = system32("where.exe");
        let title = system32("hostname.exe");
        let s = LaunchSettings { pipeline_workers: Some(9999), telemetry: false };
        let plan = build_launch_plan(&runtime, &title, &s, &state).unwrap();
        assert_eq!(plan.program, runtime);
        assert_eq!(
            plan.args,
            vec![OsString::from("run"), title.as_os_str().to_os_string(), OsString::from("--execute")]
        );
        assert_eq!(plan.cwd, runtime.parent().unwrap());
        assert_eq!(plan.log_path, state.join(LAUNCH_LOG_NAME));
        let keys: Vec<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["NOHITCH_STATE_DIR", "NOHITCH_TELEMETRY", "LARP_PIPELINE_WORKERS"]);
        assert!(plan.env.contains(&("NOHITCH_TELEMETRY".into(), "0".into())));
        assert!(plan.env.contains(&("LARP_PIPELINE_WORKERS".into(), "256".into())));
    }

    #[test]
    fn a_failing_runtime_reports_its_real_exit_code_and_output() {
        let state = temp_dir("fail");
        // where.exe rejects `run <path> --execute` with exit code 2 and an error line:
        // a stand-in Runtime that fails the way a real one can.
        let plan = build_launch_plan(
            &system32("where.exe"),
            &system32("hostname.exe"),
            &LaunchSettings { pipeline_workers: None, telemetry: true },
            &state,
        )
        .unwrap();
        let l = Launcher::default();
        let started = l.start(&plan).unwrap();
        assert!(started.pid.is_some());
        let done = wait_exit(&l);
        assert!(!done.running);
        assert_eq!(done.exit_code, Some(2));
        assert!(done.log_tail.iter().any(|line| line.contains("ERROR")), "{:?}", done.log_tail);
    }

    #[test]
    fn only_one_runtime_at_a_time_and_stop_ends_it() {
        let state = temp_dir("busy");
        let plan = LaunchPlan {
            program: system32("PING.EXE"),
            args: vec!["-n".into(), "30".into(), "127.0.0.1".into()],
            env: vec![],
            cwd: state.to_path_buf(),
            log_path: state.join(LAUNCH_LOG_NAME),
        };
        let l = Launcher::default();
        let first = l.start(&plan).unwrap();
        assert!(first.running);
        let err = l.start(&plan).unwrap_err();
        assert!(err.contains("already running"), "{err}");
        let stopped = l.stop();
        assert!(!stopped.running);
        assert_eq!(stopped.pid, first.pid);
        // After it ended, a new start is allowed.
        let again = l.start(&plan).unwrap();
        assert!(again.running);
        l.stop();
    }

    #[test]
    fn log_tail_strips_terminal_colour_codes() {
        let state = temp_dir("ansi");
        let log = state.join(LAUNCH_LOG_NAME);
        fs::write(
            &log,
            "\x1b[2m2026-12-11T09:47:01Z\x1b[0m \x1b[33m WARN\x1b[0m hook: none\nError: no table for this build\n",
        )
        .unwrap();
        assert_eq!(
            read_log_tail(&log),
            vec!["2026-12-11T09:47:01Z  WARN hook: none".to_string(), "Error: no table for this build".to_string()]
        );
    }

    #[test]
    fn status_before_any_launch_is_empty() {
        let s = Launcher::default().status();
        assert!(!s.running);
        assert_eq!(s.pid, None);
        assert!(s.log_tail.is_empty());
    }
}
