//! Offline shader pre-compile (`nohitch-runtime prewarm`), driven from the Control Deck.
//!
//! The Runtime can make the host pipelines of earlier runs with no title running, so the
//! next start finds them on disk (`larp prewarm`, one JSON object per line on stdout:
//! `status`, `progress`, `done`, `error`). This module starts it, reads its lines into one
//! [`PrewarmStatus`] the UI polls, and stops it.
//!
//! - **Status.** [`PrewarmManager::check_status`] runs `prewarm --status-only` to refresh the
//!   counts while nothing is running.
//! - **Start.** The pre-compile runs in a Windows Job Object that kills it when the Deck
//!   closes (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), with no window. Nothing is lost by that:
//!   the Runtime writes its pipeline pack and warm index every couple of seconds, so every
//!   shader finished before the kill is kept. It is refused while a game runs: the two would
//!   compile against the same cache and the same GPU.
//! - **Stop.** Ends the job's processes at once; the state goes back to `idle` with the
//!   count of what was done kept.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::launcher::job::Job;

/// The most compile workers a start asks the Runtime for (`LARP_PIPELINE_WORKERS`' own cap).
pub const MAX_WORKERS: u32 = 24;
/// The most commit headroom, in GiB, a start asks the Runtime to keep free
/// (`LARP_COMMIT_RESERVE_GB`'s own cap).
pub const MAX_RESERVE_GB: u32 = 32;
/// Why a start is refused while the Runtime plays a title.
pub const GAME_RUNNING: &str = "Close the running game before pre-compiling shaders.";
/// Why a game launch is refused while a shader pre-compile is running.
pub const PREWARM_RUNNING_LAUNCH: &str = "Stop the shader pre-compile before launching the game.";
/// Why clearing the shader cache is refused while a shader pre-compile is running.
pub const PREWARM_RUNNING_CLEAR: &str = "Stop the shader pre-compile before clearing the shader cache.";
/// What a status says while a game runs and the counts cannot be refreshed.
pub const GAME_RUNNING_NOTE: &str = "A game is running: the shader count refreshes after it closes.";
/// What the state says after Stop.
pub const STOPPED: &str = "Stopped — completed shaders are saved.";
/// How long a `--status-only` run may take before it is ended.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(120);
/// The exit code Stop gives the processes it ends.
const STOP_EXIT_CODE: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrewarmState {
    #[default]
    Idle,
    Running,
    Stopping,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrewarmStage {
    #[default]
    Idle,
    Compute,
    Graphics,
}

/// What the UI shows of the pre-compile: the shader counts of the cache, and, while it runs
/// or after, how far it got.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PrewarmStatus {
    pub state: PrewarmState,
    /// Every shader pipeline the Runtime's Smart pre-warm makes.
    pub total: u64,
    /// Of them, those already compiled and on disk.
    pub warm: u64,
    pub remaining: u64,
    /// Of the remaining, the compute pipelines (the Runtime makes them first).
    pub compute_remaining: u64,
    /// Made so far by the current or last run.
    pub done: u64,
    pub rate_per_sec: f64,
    pub stage: PrewarmStage,
    /// Of the last run, those the GPU driver compiled.
    pub compiled: u64,
    /// Of the last run, those the host refused.
    pub failed: u64,
    pub elapsed_ms: u64,
    /// What to tell the user (an error, or that a run was stopped); `None` when there is nothing.
    pub message: Option<String>,
}

/// The counts a `--status-only` run gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub total: u64,
    pub warm: u64,
    pub remaining: u64,
    pub compute_remaining: u64,
}

/// One line of the Runtime's stdout.
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeEvent {
    Status(Counts),
    Progress {
        done: u64,
        total: u64,
        remaining: u64,
        rate_per_sec: f64,
        stage: PrewarmStage,
    },
    Done {
        compiled: u64,
        skipped: u64,
        failed: u64,
        elapsed_ms: u64,
    },
    Error(String),
}

fn number(v: &serde_json::Value, key: &str) -> Option<u64> {
    v.get(key)?.as_u64()
}

/// One stdout line of the Runtime as an event; `None` for anything else (a log line, a
/// half-written line, a kind this Deck does not know).
pub fn parse_line(line: &str) -> Option<RuntimeEvent> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    match v.get("kind")?.as_str()? {
        "status" => Some(RuntimeEvent::Status(Counts {
            total: number(&v, "total")?,
            warm: number(&v, "warm")?,
            remaining: number(&v, "remaining")?,
            compute_remaining: number(&v, "compute_remaining")?,
        })),
        "progress" => Some(RuntimeEvent::Progress {
            done: number(&v, "done")?,
            total: number(&v, "total")?,
            remaining: number(&v, "remaining")?,
            rate_per_sec: v.get("rate_per_sec")?.as_f64()?,
            stage: match v.get("stage")?.as_str()? {
                "compute" => PrewarmStage::Compute,
                "graphics" => PrewarmStage::Graphics,
                _ => return None,
            },
        }),
        "done" => Some(RuntimeEvent::Done {
            compiled: number(&v, "compiled")?,
            skipped: number(&v, "skipped")?,
            failed: number(&v, "failed")?,
            elapsed_ms: number(&v, "elapsed_ms")?,
        }),
        "error" => Some(RuntimeEvent::Error(v.get("message")?.as_str()?.to_owned())),
        _ => None,
    }
}

impl PrewarmStatus {
    /// Takes one of the Runtime's events into the status.
    pub fn apply(&mut self, event: RuntimeEvent) {
        match event {
            RuntimeEvent::Status(c) => {
                // A new count: nothing of an earlier run stays.
                *self = PrewarmStatus {
                    total: c.total,
                    warm: c.warm,
                    remaining: c.remaining,
                    compute_remaining: c.compute_remaining,
                    ..PrewarmStatus::default()
                };
            }
            RuntimeEvent::Progress { done, total, remaining, rate_per_sec, stage } => {
                if self.state != PrewarmState::Stopping {
                    self.state = PrewarmState::Running;
                }
                // The Runtime's total is what this run makes; the status' is every pipeline.
                self.total = self.total.max(total);
                self.done = done;
                self.remaining = remaining;
                self.warm = self.total.saturating_sub(remaining);
                if stage == PrewarmStage::Graphics {
                    self.compute_remaining = 0;
                }
                self.rate_per_sec = rate_per_sec;
                self.stage = stage;
                self.message = None;
            }
            RuntimeEvent::Done { compiled, failed, elapsed_ms, .. } => {
                self.state = PrewarmState::Done;
                self.compiled = compiled;
                self.failed = failed;
                self.elapsed_ms = elapsed_ms;
                self.remaining = failed;
                self.warm = self.total.saturating_sub(failed);
                if failed == 0 {
                    self.compute_remaining = 0;
                }
                self.rate_per_sec = 0.0;
                self.stage = PrewarmStage::Idle;
                self.message = (failed > 0).then(|| format!("{failed} shaders could not be compiled."));
            }
            RuntimeEvent::Error(message) => {
                self.state = PrewarmState::Error;
                self.rate_per_sec = 0.0;
                self.stage = PrewarmStage::Idle;
                self.message = Some(message);
            }
        }
    }
}

/// The compile workers a start asks for: 1 to [`MAX_WORKERS`].
pub fn clamp_workers(n: u32) -> u32 {
    n.clamp(1, MAX_WORKERS)
}

/// The commit headroom a start asks to keep free, in GiB: 1 to [`MAX_RESERVE_GB`].
pub fn clamp_reserve_gb(n: u32) -> u32 {
    n.clamp(1, MAX_RESERVE_GB)
}

/// The Runtime's arguments for a pre-compile.
pub fn prewarm_args(workers: u32, commit_reserve_gb: u32) -> Vec<String> {
    vec![
        "prewarm".into(),
        "--workers".into(),
        clamp_workers(workers).to_string(),
        "--commit-reserve-gb".into(),
        clamp_reserve_gb(commit_reserve_gb).to_string(),
    ]
}

/// The Runtime's arguments for the counts alone.
pub fn status_args() -> Vec<String> {
    vec!["prewarm".into(), "--status-only".into()]
}

/// A start is refused while the Runtime plays a title.
pub fn refuse_while_game_runs(game_running: bool) -> Result<(), String> {
    if game_running {
        Err(GAME_RUNNING.to_owned())
    } else {
        Ok(())
    }
}

/// The Runtime as a child to read: no window, no input, its lines piped to the Deck, its log
/// (stderr) dropped; the Runtime's own folder as its working one, as a launch has.
pub fn runtime_command(runtime: &Path, args: &[String], state_dir: &Path) -> Result<Command, String> {
    if !runtime.is_file() {
        return Err(format!(
            "{} not found next to the Control Deck ({}).",
            crate::launcher::RUNTIME_EXE_NAME,
            runtime.display()
        ));
    }
    let mut cmd = Command::new(runtime);
    cmd.args(args)
        .env("NOHITCH_STATE_DIR", state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = runtime.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(cmd)
}

/// Waits for a spawned `prewarm --status-only` child to finish and reads its counts. A run
/// that outlasts `timeout` is ended.
fn wait_status_child(mut child: Child, timeout: Duration) -> Result<Counts, String> {
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("The Runtime gave no output channel.".to_owned());
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(event) = parse_line(&line) {
                let _ = tx.send(event);
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Counting shaders took too long and was stopped.".to_owned());
            }
        }
    };
    let mut counts = None;
    let mut error = None;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(2)) {
        match event {
            RuntimeEvent::Status(c) => counts = Some(c),
            RuntimeEvent::Error(message) => error = Some(message),
            _ => {}
        }
    }
    match (counts, error) {
        (Some(c), _) => Ok(c),
        (None, Some(message)) => Err(message),
        (None, None) => Err(format!("The Runtime gave no shader count (exit code {code:?}).")),
    }
}

/// Runs `cmd` (a `prewarm --status-only`) to its end and reads its counts. A run that
/// outlasts `timeout` is ended.
pub fn run_status_command(mut cmd: Command, timeout: Duration) -> Result<Counts, String> {
    let child = cmd
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start the Runtime to count shaders: {e}"))?;
    wait_status_child(child, timeout)
}

struct Running {
    job: Job,
    child: Child,
}

#[derive(Default)]
struct Shared {
    status: PrewarmStatus,
    running: Option<Running>,
    /// PID of an active `--status-only` child, cleared only after it exits so the game
    /// launcher never mistakes it for a running game.
    status_pid: Option<u32>,
    /// Counts up at each start and each stop, so a reader of a run that was stopped or
    /// replaced leaves the status alone.
    generation: u64,
    /// A `--status-only` run is going.
    checking: bool,
}

/// Clears `checking` and `status_pid` if a status check unwinds unexpectedly.
struct StatusCheckGuard<'a> {
    shared: &'a Mutex<Shared>,
    armed: bool,
}

impl Drop for StatusCheckGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut s = lock(self.shared);
            s.status_pid = None;
            s.checking = false;
        }
    }
}

/// The Deck's one pre-compile: its process, and the status the UI polls.
#[derive(Clone, Default)]
pub struct PrewarmManager {
    shared: Arc<Mutex<Shared>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl PrewarmManager {
    /// The status as it stands.
    pub fn snapshot(&self) -> PrewarmStatus {
        lock(&self.shared).status.clone()
    }

    /// The status as it stands, with `note` as its message when it has none.
    pub fn snapshot_with_note(&self, note: &str) -> PrewarmStatus {
        let mut status = self.snapshot();
        status.message.get_or_insert_with(|| note.to_owned());
        status
    }

    /// Whether a pre-compile is running.
    pub fn is_running(&self) -> bool {
        lock(&self.shared).running.is_some()
    }

    /// PIDs of every live Runtime process owned by prewarm (an active pre-compile or a
    /// `--status-only` probe), so the game launcher never adopts them as a running game.
    pub fn active_pids(&self) -> Vec<u32> {
        let s = lock(&self.shared);
        let mut pids = Vec::with_capacity(2);
        if let Some(running) = s.running.as_ref() {
            pids.push(running.child.id());
        }
        if let Some(pid) = s.status_pid {
            pids.push(pid);
        }
        pids
    }

    /// Refreshes the counts with `count` (a `--status-only` run) unless a pre-compile or
    /// another count is going; the status either way.
    pub fn check_status(&self, count: impl FnOnce() -> Result<Counts, String>) -> PrewarmStatus {
        {
            let mut s = lock(&self.shared);
            if s.running.is_some() || s.checking {
                return s.status.clone();
            }
            s.checking = true;
        }
        let mut guard = StatusCheckGuard { shared: &self.shared, armed: true };
        let result = count();
        let mut s = lock(&self.shared);
        s.checking = false;
        guard.armed = false;
        if s.running.is_none() {
            s.status.apply(match result {
                Ok(counts) => RuntimeEvent::Status(counts),
                Err(message) => RuntimeEvent::Error(message),
            });
        }
        s.status.clone()
    }

    /// Spawns `build_cmd` (`prewarm --status-only`) while recording its PID under the lock so
    /// [`Self::active_pids`] sees it before any process scan can adopt it, waits up to `timeout`,
    /// and updates the status.
    pub fn check_status_command(
        &self,
        build_cmd: impl FnOnce() -> Result<Command, String>,
        timeout: Duration,
    ) -> PrewarmStatus {
        let child = {
            let mut s = lock(&self.shared);
            if s.running.is_some() || s.checking {
                return s.status.clone();
            }
            s.checking = true;
            match build_cmd().and_then(|mut cmd| {
                cmd.stdout(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("Could not start the Runtime to count shaders: {e}"))
            }) {
                Ok(child) => {
                    s.status_pid = Some(child.id());
                    child
                }
                Err(message) => {
                    s.checking = false;
                    s.status.apply(RuntimeEvent::Error(message));
                    return s.status.clone();
                }
            }
        };
        let mut guard = StatusCheckGuard { shared: &self.shared, armed: true };
        let result = wait_status_child(child, timeout);
        let mut s = lock(&self.shared);
        s.status_pid = None;
        s.checking = false;
        guard.armed = false;
        if s.running.is_none() {
            s.status.apply(match result {
                Ok(counts) => RuntimeEvent::Status(counts),
                Err(message) => RuntimeEvent::Error(message),
            });
        }
        s.status.clone()
    }

    /// Starts `cmd` (a `prewarm`) in a job that ends with the Deck, and reads its lines. One
    /// already running is left as it is. The status at the start.
    pub fn start(&self, mut cmd: Command) -> Result<PrewarmStatus, String> {
        let mut s = lock(&self.shared);
        if s.running.is_some() {
            return Ok(s.status.clone());
        }
        let job = Job::new().map_err(|e| format!("Could not set up the pre-compile: {e}"))?;
        job.kill_on_close().map_err(|e| format!("Could not set up the pre-compile: {e}"))?;
        let mut child = cmd
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start the pre-compile: {e}"))?;
        // At once, before it gets far: what it starts later is born inside the job.
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not track the pre-compile: {e}"));
        }
        let Some(stdout) = child.stdout.take() else {
            job.terminate(STOP_EXIT_CODE);
            let _ = child.wait();
            return Err("The pre-compile gave no output channel.".to_owned());
        };
        s.generation += 1;
        let generation = s.generation;
        let before = s.status.clone();
        s.status = PrewarmStatus {
            state: PrewarmState::Running,
            total: before.total,
            warm: before.warm,
            remaining: before.remaining,
            compute_remaining: before.compute_remaining,
            stage: if before.compute_remaining > 0 { PrewarmStage::Compute } else { PrewarmStage::Graphics },
            ..PrewarmStatus::default()
        };
        s.running = Some(Running { job, child });
        let status = s.status.clone();
        drop(s);
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || read_events(&shared, generation, stdout));
        Ok(status)
    }

    /// Ends the pre-compile if one runs, and everything it started; what it finished is on
    /// disk already. The status then.
    pub fn stop(&self) -> PrewarmStatus {
        let mut s = lock(&self.shared);
        let Some(mut running) = s.running.take() else {
            return s.status.clone();
        };
        s.status.state = PrewarmState::Stopping;
        running.job.terminate(STOP_EXIT_CODE);
        let _ = running.child.kill();
        let _ = running.child.wait();
        // The reader of this run finds a newer generation and leaves the status alone.
        s.generation += 1;
        s.status.state = PrewarmState::Idle;
        s.status.stage = PrewarmStage::Idle;
        s.status.rate_per_sec = 0.0;
        s.status.message = Some(STOPPED.to_owned());
        s.status.clone()
    }
}

/// Reads the pre-compile's lines into the status until its output ends, then settles how it
/// ended: the Runtime's `done` or `error` line stands; none means it was cut off.
fn read_events(shared: &Mutex<Shared>, generation: u64, stdout: std::process::ChildStdout) {
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Some(event) = parse_line(&line) else { continue };
        let mut s = lock(shared);
        if s.generation != generation {
            return;
        }
        s.status.apply(event);
    }
    let mut s = lock(shared);
    if s.generation != generation {
        return;
    }
    let Some(mut running) = s.running.take() else { return };
    let code = running.child.wait().ok().and_then(|status| status.code());
    if matches!(s.status.state, PrewarmState::Running | PrewarmState::Stopping) {
        s.status.state = PrewarmState::Error;
        s.status.stage = PrewarmStage::Idle;
        s.status.rate_per_sec = 0.0;
        s.status.message = Some(match code {
            Some(code) => format!("The pre-compile ended early (exit code {code}). What it finished is saved."),
            None => "The pre-compile ended early. What it finished is saved.".to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(total: u64, warm: u64, compute_remaining: u64) -> Counts {
        Counts { total, warm, remaining: total - warm, compute_remaining }
    }

    #[test]
    fn a_status_line_is_read() {
        let line = r#"{"kind":"status","total":83530,"warm":81200,"remaining":2330,"compute_remaining":140}"#;
        assert_eq!(parse_line(line), Some(RuntimeEvent::Status(counts(83530, 81200, 140))));
    }

    #[test]
    fn a_progress_line_is_read() {
        let line = r#"{"kind":"progress","done":10,"total":40,"remaining":30,"rate_per_sec":12.5,"stage":"compute"}"#;
        assert_eq!(
            parse_line(line),
            Some(RuntimeEvent::Progress {
                done: 10,
                total: 40,
                remaining: 30,
                rate_per_sec: 12.5,
                stage: PrewarmStage::Compute
            })
        );
        let graphics = r#"{"kind":"progress","done":0,"total":1,"remaining":1,"rate_per_sec":0.0,"stage":"graphics"}"#;
        assert!(matches!(
            parse_line(graphics),
            Some(RuntimeEvent::Progress { stage: PrewarmStage::Graphics, .. })
        ));
    }

    #[test]
    fn a_done_line_and_an_error_line_are_read() {
        let done = r#"{"kind":"done","compiled":5,"skipped":7,"failed":1,"elapsed_ms":1234}"#;
        assert_eq!(
            parse_line(done),
            Some(RuntimeEvent::Done { compiled: 5, skipped: 7, failed: 1, elapsed_ms: 1234 })
        );
        let error = r#"{"kind":"error","message":"no \"device\""}"#;
        assert_eq!(parse_line(error), Some(RuntimeEvent::Error("no \"device\"".into())));
    }

    #[test]
    fn a_malformed_line_is_ignored() {
        for line in [
            "",
            "not json",
            "2026-12-11 INFO pipelines: queued",
            r#"{"kind":"status","total":1"#,
            r#"{"kind":"status","total":"many","warm":0,"remaining":0,"compute_remaining":0}"#,
            r#"{"kind":"status","total":1}"#,
            r#"{"kind":"progress","done":1,"total":1,"remaining":0,"rate_per_sec":1.0,"stage":"sleeping"}"#,
            r#"{"kind":"nonsense"}"#,
            r#"{"no_kind":1}"#,
            r#"[1,2,3]"#,
        ] {
            assert_eq!(parse_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn progress_moves_the_status_and_keeps_the_total_of_every_pipeline() {
        let mut status = PrewarmStatus::default();
        status.apply(RuntimeEvent::Status(counts(1000, 900, 20)));
        assert_eq!((status.total, status.warm, status.remaining, status.state), (1000, 900, 100, PrewarmState::Idle));
        status.apply(RuntimeEvent::Progress {
            done: 30,
            total: 100,
            remaining: 70,
            rate_per_sec: 9.5,
            stage: PrewarmStage::Compute,
        });
        assert_eq!(status.state, PrewarmState::Running);
        assert_eq!((status.total, status.warm, status.remaining, status.done), (1000, 930, 70, 30));
        assert_eq!((status.rate_per_sec, status.stage, status.compute_remaining), (9.5, PrewarmStage::Compute, 20));
        status.apply(RuntimeEvent::Progress {
            done: 90,
            total: 100,
            remaining: 10,
            rate_per_sec: 20.0,
            stage: PrewarmStage::Graphics,
        });
        assert_eq!((status.stage, status.compute_remaining, status.warm), (PrewarmStage::Graphics, 0, 990));
    }

    #[test]
    fn done_settles_the_status_and_says_what_failed() {
        let mut status = PrewarmStatus::default();
        status.apply(RuntimeEvent::Status(counts(1000, 900, 0)));
        status.apply(RuntimeEvent::Done { compiled: 95, skipped: 903, failed: 2, elapsed_ms: 4_000 });
        assert_eq!(status.state, PrewarmState::Done);
        assert_eq!((status.compiled, status.failed, status.elapsed_ms), (95, 2, 4_000));
        assert_eq!((status.remaining, status.warm, status.stage, status.rate_per_sec), (2, 998, PrewarmStage::Idle, 0.0));
        assert_eq!(status.message.as_deref(), Some("2 shaders could not be compiled."));
        status.apply(RuntimeEvent::Done { compiled: 3, skipped: 0, failed: 0, elapsed_ms: 1 });
        assert_eq!((status.remaining, status.message), (0, None));
    }

    #[test]
    fn an_error_line_is_the_error_state() {
        let mut status = PrewarmStatus::default();
        status.apply(RuntimeEvent::Error("no D3D12 device".into()));
        assert_eq!(status.state, PrewarmState::Error);
        assert_eq!(status.message.as_deref(), Some("no D3D12 device"));
    }

    #[test]
    fn a_new_count_clears_an_earlier_run() {
        let mut status = PrewarmStatus::default();
        status.apply(RuntimeEvent::Done { compiled: 5, skipped: 0, failed: 1, elapsed_ms: 10 });
        status.apply(RuntimeEvent::Status(counts(10, 4, 1)));
        assert_eq!(
            status,
            PrewarmStatus { total: 10, warm: 4, remaining: 6, compute_remaining: 1, ..PrewarmStatus::default() }
        );
    }

    #[test]
    fn workers_and_reserve_are_held_to_their_ranges() {
        assert_eq!([0, 1, 8, 24, 25, 4_000].map(clamp_workers), [1, 1, 8, 24, 24, 24]);
        assert_eq!([0, 1, 8, 32, 33, 4_000].map(clamp_reserve_gb), [1, 1, 8, 32, 32, 32]);
        assert_eq!(
            prewarm_args(100, 0),
            ["prewarm", "--workers", "24", "--commit-reserve-gb", "1"].map(String::from)
        );
        assert_eq!(
            prewarm_args(6, 8),
            ["prewarm", "--workers", "6", "--commit-reserve-gb", "8"].map(String::from)
        );
        assert_eq!(status_args(), ["prewarm", "--status-only"].map(String::from));
    }

    #[test]
    fn a_start_is_refused_while_a_game_runs() {
        assert_eq!(refuse_while_game_runs(true), Err("Close the running game before pre-compiling shaders.".into()));
        assert_eq!(refuse_while_game_runs(false), Ok(()));
    }

    #[test]
    fn a_missing_runtime_is_said_in_the_start() {
        let missing = std::env::temp_dir().join("nohitch-prewarm-no-such-runtime.exe");
        let err = runtime_command(&missing, &status_args(), Path::new("state")).unwrap_err();
        assert!(err.contains("not found next to the Control Deck"), "{err}");
    }

    #[test]
    fn the_status_is_the_documented_json() {
        let status = PrewarmStatus {
            total: 83530,
            warm: 81200,
            remaining: 2330,
            compute_remaining: 140,
            ..PrewarmStatus::default()
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "state": "idle", "total": 83530, "warm": 81200, "remaining": 2330, "compute_remaining": 140,
                "done": 0, "rate_per_sec": 0.0, "stage": "idle", "compiled": 0, "failed": 0,
                "elapsed_ms": 0, "message": null
            })
        );
        let back: PrewarmStatus = serde_json::from_value(json).unwrap();
        assert_eq!(back, status);
        for (state, name) in [
            (PrewarmState::Idle, "idle"),
            (PrewarmState::Running, "running"),
            (PrewarmState::Stopping, "stopping"),
            (PrewarmState::Done, "done"),
            (PrewarmState::Error, "error"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), name);
        }
    }

    #[test]
    fn a_check_does_not_run_over_a_check_or_a_precompile() {
        let manager = PrewarmManager::default();
        let seen = manager.check_status(|| {
            // A second check while this one is going counts nothing.
            let second = manager.check_status(|| panic!("a second count started"));
            assert_eq!(second.total, 0);
            Ok(counts(10, 4, 1))
        });
        assert_eq!((seen.total, seen.warm), (10, 4));
        let failed = manager.check_status(|| Err("no device".into()));
        assert_eq!((failed.state, failed.message.as_deref()), (PrewarmState::Error, Some("no device")));
    }

    #[cfg(windows)]
    mod processes {
        use super::*;
        use std::path::PathBuf;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };

        fn system32(name: &str) -> PathBuf {
            PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
                .join("System32")
                .join(name)
        }

        /// A command that runs for a minute and prints no JSON line.
        fn long_runner() -> Command {
            runtime_command(
                &system32("PING.EXE"),
                &["-n".to_owned(), "60".to_owned(), "127.0.0.1".to_owned()],
                &std::env::temp_dir(),
            )
            .unwrap()
        }

        fn alive(pid: u32) -> bool {
            // SAFETY: plain handle calls; the handle is closed here.
            unsafe {
                let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                if handle.is_null() {
                    return false;
                }
                let waiting = WaitForSingleObject(handle, 0);
                CloseHandle(handle);
                waiting != 0
            }
        }

        fn poll(limit_ms: u64, mut done: impl FnMut() -> bool) -> bool {
            let end = Instant::now() + Duration::from_millis(limit_ms);
            while Instant::now() < end {
                if done() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            done()
        }

        fn pid_of(manager: &PrewarmManager) -> u32 {
            lock(&manager.shared).running.as_ref().expect("running").child.id()
        }

        #[test]
        fn stop_ends_the_job_and_keeps_what_was_done() {
            let manager = PrewarmManager::default();
            manager.check_status(|| Ok(counts(100, 60, 0)));
            let started = manager.start(long_runner()).unwrap();
            assert_eq!(started.state, PrewarmState::Running);
            assert_eq!((started.total, started.warm), (100, 60), "the counts stand while it runs");
            assert!(manager.is_running());
            let pid = pid_of(&manager);
            assert!(alive(pid));

            // Lines of the Runtime move the status while it runs.
            {
                let mut s = lock(&manager.shared);
                s.status.apply(RuntimeEvent::Progress {
                    done: 7,
                    total: 40,
                    remaining: 33,
                    rate_per_sec: 3.0,
                    stage: PrewarmStage::Graphics,
                });
            }
            let stopped = manager.stop();
            assert_eq!(stopped.state, PrewarmState::Idle);
            assert_eq!(stopped.message.as_deref(), Some(STOPPED));
            assert_eq!(stopped.done, 7, "the count of what was done is kept");
            assert!(!manager.is_running());
            assert!(poll(3_000, || !alive(pid)), "the pre-compile survived Stop");
            // Stop again: nothing runs, the status stands.
            assert_eq!(manager.stop(), stopped);
        }

        #[test]
        fn a_second_start_leaves_the_first_running() {
            let manager = PrewarmManager::default();
            manager.start(long_runner()).unwrap();
            let pid = pid_of(&manager);
            manager.start(long_runner()).unwrap();
            assert_eq!(pid_of(&manager), pid);
            manager.stop();
            assert!(poll(3_000, || !alive(pid)));
        }

        #[test]
        fn closing_the_deck_ends_the_precompile() {
            let manager = PrewarmManager::default();
            manager.start(long_runner()).unwrap();
            let pid = pid_of(&manager);
            assert!(alive(pid));
            // The job handle closing is what the Deck exiting does.
            let running = lock(&manager.shared).running.take().expect("running");
            let Running { job, mut child } = running;
            drop(job);
            assert!(poll(3_000, || !alive(pid)), "KILL_ON_JOB_CLOSE did not end the pre-compile");
            let _ = child.wait();
        }

        #[test]
        fn output_that_ends_without_a_done_line_is_an_error_that_says_so() {
            let manager = PrewarmManager::default();
            // A program that prints a log line and exits: no `done`, no `error`.
            let cmd = runtime_command(&system32("HOSTNAME.EXE"), &[], &std::env::temp_dir()).unwrap();
            manager.start(cmd).unwrap();
            assert!(poll(5_000, || !manager.is_running()));
            let s = manager.snapshot();
            assert_eq!(s.state, PrewarmState::Error);
            assert!(s.message.as_deref().unwrap_or("").contains("ended early"), "{s:?}");
        }

        #[test]
        fn a_done_line_read_from_a_real_child_settles_the_status() {
            use std::os::windows::process::CommandExt;
            let manager = PrewarmManager::default();
            let mut cmd = runtime_command(&system32("cmd.exe"), &[], &std::env::temp_dir()).unwrap();
            cmd.raw_arg(r#"/c echo {"kind":"progress","done":1,"total":2,"remaining":1,"rate_per_sec":1.5,"stage":"compute"}& echo {"kind":"done","compiled":2,"skipped":0,"failed":0,"elapsed_ms":9}"#);
            manager.start(cmd).unwrap();
            assert!(poll(5_000, || !manager.is_running()));
            let s = manager.snapshot();
            assert_eq!(s.state, PrewarmState::Done, "{s:?}");
            assert_eq!((s.compiled, s.failed, s.elapsed_ms), (2, 0, 9));
        }

        #[test]
        fn a_status_run_reads_its_counts_and_a_silent_one_is_an_error() {
            use std::os::windows::process::CommandExt;
            let mut cmd = runtime_command(&system32("cmd.exe"), &[], &std::env::temp_dir()).unwrap();
            cmd.raw_arg(r#"/c echo noise& echo {"kind":"status","total":9,"warm":4,"remaining":5,"compute_remaining":2}"#);
            assert_eq!(run_status_command(cmd, Duration::from_secs(20)), Ok(counts(9, 4, 2)));

            let silent = runtime_command(&system32("HOSTNAME.EXE"), &[], &std::env::temp_dir()).unwrap();
            let err = run_status_command(silent, Duration::from_secs(20)).unwrap_err();
            assert!(err.contains("no shader count"), "{err}");

            let mut failing = runtime_command(&system32("cmd.exe"), &[], &std::env::temp_dir()).unwrap();
            failing.raw_arg(r#"/c echo {"kind":"error","message":"no D3D12 device"}& exit 1"#);
            assert_eq!(run_status_command(failing, Duration::from_secs(20)), Err("no D3D12 device".into()));
        }

        #[test]
        fn a_status_run_that_never_ends_is_ended() {
            let started = Instant::now();
            let err = run_status_command(long_runner(), Duration::from_millis(300)).unwrap_err();
            assert!(err.contains("too long"), "{err}");
            assert!(started.elapsed() < Duration::from_secs(10));
        }

        #[test]
        fn active_pids_tracks_running_prewarm_and_status_probe() {
            let manager = PrewarmManager::default();
            assert!(manager.active_pids().is_empty());

            manager.start(long_runner()).unwrap();
            let run_pid = pid_of(&manager);
            assert_eq!(manager.active_pids(), vec![run_pid]);
            manager.stop();
            assert!(manager.active_pids().is_empty());

            let checker = manager.clone();
            let probe = std::thread::spawn(move || {
                checker.check_status_command(|| Ok(long_runner()), Duration::from_millis(600))
            });
            let saw_status_pid = poll(3_000, || !manager.active_pids().is_empty());
            assert!(saw_status_pid, "status probe PID was never published in active_pids");
            let st = probe.join().unwrap();
            assert_eq!(st.state, PrewarmState::Error);
            assert!(manager.active_pids().is_empty(), "status probe PID leaked after exit");
        }
    }
}
