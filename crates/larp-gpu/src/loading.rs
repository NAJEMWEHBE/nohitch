//! "Loading too long": what our side waits on when a load does not end.
//!
//! The stall report ([`crate::stall`]) speaks when frames stop. A load that
//! never ends can keep them coming: one run's load of a save drew a
//! near-empty frame (8-10 draws) at 60 fps for 3 min 26 s, until the
//! window was closed, and nothing was said. So a load request
//! ([`requested`]: a game save read, the title's wait for its render
//! phases' pipelines) arms a watch, and the stall thread looks at the
//! frame and draw counts every 100 ms ([`tick`], a window a second). When
//! every window since the request has shown frames with fewer than
//! [`LOW_DRAWS`] draws each on average for [`AFTER`], it says once, as
//! warnings: how long, the pipelines queued and being made, what each of
//! the waiters registered by the system layer reports ([`on_waiting`]:
//! storage requests and file reads with their age, async calls, the last
//! save read), what every thread of ours noted it waits for (the stall
//! report's lines), and every thread's stack. It changes nothing.
//!
//! A window whose draws reach [`LOW_DRAWS`] a frame starts the 30 s again
//! (frames still in flight when the load was asked for are full ones);
//! five such windows in a row end the watch (the world draws). A window
//! without frames changes nothing (frames that stop are the stall
//! report's). Needs the stall thread (`LARP_STALL_S` not 0).

use std::sync::Mutex;
use std::time::Duration;

/// Fewer draws a frame than this, on average over a window, is a loading
/// frame.
pub(crate) const LOW_DRAWS: u64 = 50;
/// Loading frames for this long after a request are said.
pub(crate) const AFTER: Duration = Duration::from_secs(30);
const WINDOW_MS: u64 = 1000;
/// Full windows in a row that end the watch: the world is drawn.
const WORLD_WINDOWS: u32 = 5;

/// What the watch found, said once per request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) why: &'static str,
    /// Since the request.
    pub(crate) since_request_ms: u64,
    /// Of loading frames, without a break.
    pub(crate) low_ms: u64,
    pub(crate) frames: u64,
    pub(crate) draws: u64,
}

struct Armed {
    why: &'static str,
    at_ms: u64,
    low_since_ms: Option<u64>,
    frames: u64,
    draws: u64,
    said: bool,
    /// Full windows in a row.
    full_windows: u32,
}

/// The watch: a request, and windows of the frame and draw counts.
pub(crate) struct Watch {
    armed: Option<Armed>,
    /// The current window's start: time, frame count, draws.
    window: Option<(u64, u64, u64)>,
}

impl Watch {
    pub(crate) const fn new() -> Watch {
        Watch { armed: None, window: None }
    }

    /// A load was requested at `now_ms`. A request while one is watched
    /// and not said yet keeps its time (a load that asks again is still
    /// the same wait).
    pub(crate) fn arm(&mut self, why: &'static str, now_ms: u64) {
        match &mut self.armed {
            Some(armed) if !armed.said => armed.why = why,
            _ => {
                // The frames before the request are not the load's.
                self.window = None;
                self.armed = Some(Armed {
                    why,
                    at_ms: now_ms,
                    low_since_ms: None,
                    frames: 0,
                    draws: 0,
                    said: false,
                    full_windows: 0,
                })
            }
        }
    }

    pub(crate) fn armed_by(&self) -> Option<&'static str> {
        self.armed.as_ref().map(|a| a.why)
    }

    /// One look at the counts (frames begun, draws run, both since the
    /// start); the verdict the first time loading frames have lasted
    /// [`AFTER`] since the request.
    pub(crate) fn sample(&mut self, now_ms: u64, frame: u64, drawn: u64) -> Option<Verdict> {
        let (start, frame0, drawn0) = *self.window.get_or_insert((now_ms, frame, drawn));
        if now_ms.saturating_sub(start) < WINDOW_MS {
            return None;
        }
        self.window = Some((now_ms, frame, drawn));
        let armed = self.armed.as_mut()?;
        let (frames, draws) = (frame.saturating_sub(frame0), drawn.saturating_sub(drawn0));
        if frames == 0 {
            // Frames that stop are the stall report's; a short gap inside a
            // load is still the load.
            return None;
        }
        if draws >= LOW_DRAWS * frames {
            // A full window: the world, or the frames still in flight when
            // the load was asked for. The loading run begins again, and
            // only the world drawn for WORLD_WINDOWS in a row ends the watch.
            (armed.low_since_ms, armed.frames, armed.draws) = (None, 0, 0);
            armed.full_windows += 1;
            if armed.full_windows >= WORLD_WINDOWS {
                self.armed = None;
            }
            return None;
        }
        armed.full_windows = 0;
        let since = *armed.low_since_ms.get_or_insert(start.max(armed.at_ms));
        armed.frames += frames;
        armed.draws += draws;
        let low_ms = now_ms.saturating_sub(since);
        if armed.said || low_ms < AFTER.as_millis() as u64 {
            return None;
        }
        armed.said = true;
        Some(Verdict {
            why: armed.why,
            since_request_ms: now_ms.saturating_sub(armed.at_ms),
            low_ms,
            frames: armed.frames,
            draws: armed.draws,
        })
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());

fn watch() -> std::sync::MutexGuard<'static, Watch> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// The title asked for a load (`why`, said in the report): watch the
/// frames that follow.
pub fn requested(why: &'static str) {
    watch().arm(why, now_ms());
}

/// What armed the watch, if it is armed (for the system layer's tests).
pub fn armed_by() -> Option<&'static str> {
    watch().armed_by()
}

/// What the system layer reports it waits on, each a few lines.
static WAITERS: Mutex<Vec<fn() -> Vec<String>>> = Mutex::new(Vec::new());

/// Adds a waiter's report to what a load that lasts too long says.
pub fn on_waiting(report: fn() -> Vec<String>) {
    let mut waiters = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
    if !waiters.contains(&report) {
        waiters.push(report);
    }
}

/// From the stall thread, every 100 ms.
pub(crate) fn tick() {
    let verdict = watch().sample(now_ms(), crate::frame::current(), crate::draw::drawn());
    if let Some(verdict) = verdict {
        for line in report_lines(&verdict) {
            tracing::warn!("{line}");
        }
        crate::stall::say("loading too long");
        crate::stall::stacks_for_load();
    }
}

/// The report's lines before the threads' notes: the verdict, the
/// pipelines, and every waiter's lines.
pub(crate) fn report_lines(v: &Verdict) -> Vec<String> {
    let per_frame = v.draws as f64 / v.frames.max(1) as f64;
    let fps = v.frames as f64 * 1000.0 / v.low_ms.max(1) as f64;
    let mut lines = vec![format!(
        "loading too long: {} s of frames with under {LOW_DRAWS} draws ({per_frame:.1} draws a frame, {fps:.0} fps) \
         since {} {} s ago; what our side waits on follows (said once for this load; nothing is changed)",
        v.low_ms / 1000,
        v.why,
        v.since_request_ms / 1000
    )];
    lines.push(format!("  loading: {}", crate::pipeline::loading_line()));
    let waiters = WAITERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for waiter in waiters {
        lines.extend(waiter().into_iter().map(|l| format!("  loading: {l}")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1000;

    /// Windows a second apart from `t0` s: `fps` frames each, `draws` draws a frame.
    fn run(watch: &mut Watch, t0: u64, seconds: u64, fps: u64, draws: u64, frame: &mut u64, drawn: &mut u64) -> Vec<Verdict> {
        let mut said = Vec::new();
        for s in t0..t0 + seconds {
            for tenth in 0..10 {
                *frame += fps / 10;
                *drawn += fps / 10 * draws;
                said.extend(watch.sample(s * S + tenth * 100, *frame, *drawn));
            }
        }
        said
    }

    #[test]
    fn a_load_of_near_empty_frames_after_a_save_read_is_said_once_after_30_s() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        run(&mut w, 0, 5, 60, 400, &mut frame, &mut drawn);
        w.arm("a game save was read", 5 * S);
        let said = run(&mut w, 5, 29, 60, 9, &mut frame, &mut drawn);
        assert!(said.is_empty(), "under 30 s: nothing yet");
        let said = run(&mut w, 34, 200, 60, 9, &mut frame, &mut drawn);
        assert_eq!(said.len(), 1, "said once: {said:?}");
        let v = &said[0];
        assert_eq!(v.why, "a game save was read");
        assert!((30 * S..32 * S).contains(&v.low_ms), "{v:?}");
        assert!((30 * S..32 * S).contains(&v.since_request_ms), "{v:?}");
        assert!(v.draws < LOW_DRAWS * v.frames);
    }

    #[test]
    fn a_load_that_reaches_the_world_says_nothing() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        w.arm("a game save was read", 0);
        run(&mut w, 0, 20, 60, 9, &mut frame, &mut drawn);
        run(&mut w, 20, 5, 60, 900, &mut frame, &mut drawn);
        assert_eq!(w.armed_by(), None, "the world drew for 5 s: the watch ends");
        assert!(run(&mut w, 25, 60, 60, 9, &mut frame, &mut drawn).is_empty());
    }

    #[test]
    fn full_frames_still_in_flight_after_the_request_do_not_end_the_watch() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        w.arm("a game save was read", 0);
        // The world's last frames, then the load's.
        assert!(run(&mut w, 0, 1, 60, 400, &mut frame, &mut drawn).is_empty());
        let said = run(&mut w, 1, 300, 60, 9, &mut frame, &mut drawn);
        assert_eq!(said.len(), 1, "said once: {said:?}");
        assert!((30 * S..32 * S).contains(&said[0].low_ms), "the 30 s run from the first loading frame: {:?}", said[0]);
    }

    #[test]
    fn a_full_second_inside_a_load_starts_the_30_s_again() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        w.arm("a game save was read", 0);
        assert!(run(&mut w, 0, 20, 60, 9, &mut frame, &mut drawn).is_empty());
        assert!(run(&mut w, 20, 1, 60, 900, &mut frame, &mut drawn).is_empty());
        assert_eq!(w.armed_by(), Some("a game save was read"), "one full second is not the world");
        assert!(run(&mut w, 21, 29, 60, 9, &mut frame, &mut drawn).is_empty(), "the 30 s began again");
        assert_eq!(run(&mut w, 50, 10, 60, 9, &mut frame, &mut drawn).len(), 1);
    }

    #[test]
    fn near_empty_frames_without_a_request_say_nothing() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        assert!(run(&mut w, 0, 120, 60, 9, &mut frame, &mut drawn).is_empty());
    }

    #[test]
    fn short_gaps_without_frames_do_not_hide_a_stuck_load() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        w.arm("the title's render phases were built", 0);
        let mut said = Vec::new();
        for round in 0..20 {
            let t = round * 30;
            said.extend(run(&mut w, t, 28, 60, 9, &mut frame, &mut drawn));
            said.extend(run(&mut w, t + 28, 2, 0, 0, &mut frame, &mut drawn));
        }
        assert_eq!(said.len(), 1, "a load of 600 s with 2 s gaps is said once: {said:?}");
    }

    #[test]
    fn a_new_request_after_the_report_can_be_said_again() {
        let mut w = Watch::new();
        let (mut frame, mut drawn) = (0, 0);
        w.arm("a game save was read", 0);
        assert_eq!(run(&mut w, 0, 40, 60, 9, &mut frame, &mut drawn).len(), 1);
        w.arm("a game save was read", 40 * S);
        assert_eq!(run(&mut w, 40, 40, 60, 9, &mut frame, &mut drawn).len(), 1);
    }

    #[test]
    fn the_report_names_the_load_and_every_waiter() {
        fn waiter() -> Vec<String> {
            vec!["storage: 3 reads waiting (oldest 200 s)".to_owned()]
        }
        on_waiting(waiter);
        on_waiting(waiter);
        let lines = report_lines(&Verdict {
            why: "a game save was read",
            since_request_ms: 206_000,
            low_ms: 30_500,
            frames: 1830,
            draws: 16_470,
        });
        assert!(
            lines[0].starts_with("loading too long: 30 s of frames with under 50 draws (9.0 draws a frame, 60 fps) since a game save was read 206 s ago"),
            "{}",
            lines[0]
        );
        assert!(lines[1].starts_with("  loading: pipelines: "), "{}", lines[1]);
        assert_eq!(
            lines.iter().filter(|l| l.as_str() == "  loading: storage: 3 reads waiting (oldest 200 s)").count(),
            1,
            "each waiter once: {lines:?}"
        );
    }
}
