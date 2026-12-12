//! What the log says about audio, in every build: a line every 5 s while
//! a context had a late refill or an underrun in that time, and a summary
//! when the title ends.
//!
//! - An underrun: the title's read command found a context's ring empty
//!   while the context still had input (counted only when the title sends
//!   such a read; a title that skips the command when it sees nothing
//!   leaves this at 0).
//! - A late refill: the title's read emptied a ring that still had input,
//!   and the decoder's next block for it came more than one block's play
//!   time later (128 samples a block: 2.7 ms mono, 1.3 ms stereo at
//!   48 kHz). The title takes everything decoded at each read, so the
//!   decoder must be back within that time to stay ahead of it.
//! - The XMA decode time of each output block: its largest and its 99th
//!   percentile (a quarter-octave histogram: the percentile is the top of
//!   its bucket, at most 12.5% above the true value).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A context's counts since the last line.
pub(super) struct Counts {
    underruns: AtomicU32,
    late: AtomicU32,
    worst_late_us: AtomicU64,
}

impl Counts {
    pub(super) const fn new() -> Counts {
        Counts {
            underruns: AtomicU32::new(0),
            late: AtomicU32::new(0),
            worst_late_us: AtomicU64::new(0),
        }
    }

    pub(super) fn underrun(&self) {
        self.underruns.fetch_add(1, Relaxed);
    }

    /// The decoder wrote a block into a ring the title had emptied
    /// `empty_for` ago; late when longer than `block`'s play time.
    pub(super) fn refilled(&self, empty_for: Duration, block: Duration) {
        if empty_for > block {
            self.late.fetch_add(1, Relaxed);
            self.worst_late_us.fetch_max(empty_for.as_micros() as u64, Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn peek(&self) -> (u32, u32) {
        (self.underruns.load(Relaxed), self.late.load(Relaxed))
    }

    fn take(&self) -> ContextCounts {
        ContextCounts {
            underruns: self.underruns.swap(0, Relaxed),
            late: self.late.swap(0, Relaxed),
            worst_late_us: self.worst_late_us.swap(0, Relaxed),
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct ContextCounts {
    pub(super) underruns: u32,
    pub(super) late: u32,
    pub(super) worst_late_us: u64,
}

impl ContextCounts {
    fn add(&mut self, o: ContextCounts) {
        self.underruns += o.underruns;
        self.late += o.late;
        self.worst_late_us = self.worst_late_us.max(o.worst_late_us);
    }

    fn any(&self) -> bool {
        self.underruns + self.late > 0
    }
}

// The decode-time histogram.

/// Exact below 16 us, then 8 buckets an octave up to 2^40 us.
const BUCKETS: usize = 16 + 8 * 37;

fn bucket(us: u64) -> usize {
    if us < 16 {
        return us as usize;
    }
    let octave = 63 - us.leading_zeros() as usize;
    let sub = ((us >> (octave - 3)) & 7) as usize;
    (16 + (octave - 4) * 8 + sub).min(BUCKETS - 1)
}

/// The largest value in bucket `b`.
fn top(b: usize) -> u64 {
    if b < 16 {
        return b as u64;
    }
    let octave = (b - 16) / 8 + 4;
    let sub = ((b - 16) % 8) as u64;
    ((9 + sub) << (octave - 3)) - 1
}

pub(super) struct Histogram {
    counts: [AtomicU64; BUCKETS],
    max: AtomicU64,
    /// Values recorded since the start, never taken.
    #[cfg(test)]
    recorded: AtomicU64,
}

impl Histogram {
    pub(super) const fn new() -> Histogram {
        Histogram {
            counts: [const { AtomicU64::new(0) }; BUCKETS],
            max: AtomicU64::new(0),
            #[cfg(test)]
            recorded: AtomicU64::new(0),
        }
    }

    pub(super) fn record(&self, us: u64) {
        self.counts[bucket(us)].fetch_add(1, Relaxed);
        self.max.fetch_max(us, Relaxed);
        #[cfg(test)]
        self.recorded.fetch_add(1, Relaxed);
    }

    #[cfg(test)]
    pub(super) fn blocks_so_far(&self) -> u64 {
        self.recorded.load(Relaxed)
    }

    fn take(&self) -> Snapshot {
        Snapshot {
            counts: self.counts.iter().map(|c| c.swap(0, Relaxed)).collect(),
            max: self.max.swap(0, Relaxed),
        }
    }
}

#[derive(Clone, Default, Debug)]
pub(super) struct Snapshot {
    counts: Vec<u64>,
    max: u64,
}

impl Snapshot {
    fn add(&mut self, o: &Snapshot) {
        if self.counts.len() < o.counts.len() {
            self.counts.resize(o.counts.len(), 0);
        }
        for (a, b) in self.counts.iter_mut().zip(&o.counts) {
            *a += b;
        }
        self.max = self.max.max(o.max);
    }

    pub(super) fn blocks(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// The 99th percentile's bucket top, in microseconds (0 with none).
    pub(super) fn p99(&self) -> u64 {
        let n = self.blocks();
        if n == 0 {
            return 0;
        }
        let want = n - n / 100;
        let mut seen = 0;
        for (b, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= want {
                return top(b).min(self.max);
            }
        }
        self.max
    }

    fn text(&self) -> String {
        format!(
            "XMA decode per block: max {}, p99 {} over {} blocks",
            ms(self.max),
            ms(self.p99()),
            self.blocks()
        )
    }
}

fn ms(us: u64) -> String {
    format!("{:.2} ms", us as f64 / 1000.0)
}

/// Every context's output block decode times.
pub(super) static DECODE: Histogram = Histogram::new();
/// The decoder's longest pass over the contexts since the last line.
pub(super) static PASS_US: AtomicU64 = AtomicU64::new(0);

// Overlap hand-overs between consecutive contexts of one stream
// (`super::Handoffs`), for the summary.

/// A context's decoder state carried on into the context that continues
/// its stream.
pub(super) static CONTINUED: AtomicU64 = AtomicU64::new(0);
/// A context whose overlap buffer named one of ours, whose state was not
/// there (not yet kept, or kept too long ago).
pub(super) static NOT_READY: AtomicU64 = AtomicU64::new(0);
/// A context enabled with an overlap buffer that names none of ours (a
/// new stream).
pub(super) static FRESH: AtomicU64 = AtomicU64::new(0);
/// A context enabled without an overlap buffer we can use.
pub(super) static NO_BUFFER: AtomicU64 = AtomicU64::new(0);

/// The decoder thread's priority, as set at its start.
pub(super) static PRIORITY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// What one 5 s line covers.
#[derive(Default, Debug)]
pub(super) struct Window {
    /// Contexts with an underrun or a late refill, by index.
    pub(super) contexts: Vec<(u32, ContextCounts)>,
    pub(super) decode: Snapshot,
    pub(super) pass_us: u64,
}

impl Window {
    /// Takes every context's counts and the decode times since the last
    /// time.
    pub(super) fn take<'a>(contexts: impl Iterator<Item = (u32, &'a Counts)>) -> Window {
        Window {
            contexts: contexts.map(|(i, c)| (i, c.take())).filter(|(_, c)| c.any()).collect(),
            decode: DECODE.take(),
            pass_us: PASS_US.swap(0, Relaxed),
        }
    }

    fn sum(&self) -> ContextCounts {
        let mut all = ContextCounts::default();
        for (_, c) in &self.contexts {
            all.add(*c);
        }
        all
    }

    /// The 5 s line: none when no context had an underrun or a late refill.
    pub(super) fn line(&self, seconds: u64) -> Option<String> {
        let all = self.sum();
        if !all.any() {
            return None;
        }
        Some(format!(
            "audio: last {seconds} s: {}; {}; the decoder's longest pass {}",
            counts_text(all, &self.contexts),
            self.decode.text(),
            ms(self.pass_us)
        ))
    }
}

/// "N late refills (worst X ms), M underruns; contexts: #i (late a, underruns b), ..."
fn counts_text(all: ContextCounts, contexts: &[(u32, ContextCounts)]) -> String {
    let mut worst: Vec<&(u32, ContextCounts)> = contexts.iter().filter(|(_, c)| c.any()).collect();
    worst.sort_by_key(|(i, c)| (std::cmp::Reverse(c.late + c.underruns), *i));
    let named: Vec<String> = worst
        .iter()
        .take(4)
        .map(|(i, c)| format!("#{i} (late {}, underruns {})", c.late, c.underruns))
        .collect();
    let more = worst.len().saturating_sub(named.len());
    format!(
        "{} late refills (worst {}), {} underruns; contexts {}{}",
        all.late,
        ms(all.worst_late_us),
        all.underruns,
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        if more > 0 { format!(" and {more} more") } else { String::new() }
    )
}

/// Everything since the start, for the summary.
#[derive(Default)]
struct Totals {
    contexts: std::collections::BTreeMap<u32, ContextCounts>,
    decode: Snapshot,
    pass_us: u64,
}

struct Reporter {
    started: Option<Instant>,
    last: Option<Instant>,
    totals: Totals,
}

static REPORTER: Mutex<Reporter> = Mutex::new(Reporter {
    started: None,
    last: None,
    totals: Totals {
        contexts: std::collections::BTreeMap::new(),
        decode: Snapshot { counts: Vec::new(), max: 0 },
        pass_us: 0,
    },
});

fn reporter() -> std::sync::MutexGuard<'static, Reporter> {
    REPORTER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Length of each periodic audio telemetry window.
pub(super) const WINDOW: Duration = Duration::from_secs(5);

impl Reporter {
    /// The decoder's thread started at `now`: the first window runs from here.
    fn begin(&mut self, now: Instant) {
        self.started.get_or_insert(now);
        self.last.get_or_insert(now);
    }

    /// The single 5 s gate: when [`WINDOW`] has passed since `last`, takes the
    /// window, folds it into totals, advances `last` and returns the formatted
    /// line (if non-quiet) along with [`WINDOW`] as the next sleep. Before
    /// [`WINDOW`] elapses, returns `None` and the exact remaining wait without
    /// advancing `last`, so an early wakeup never skips a window.
    fn tick_or_wait<'a>(
        &mut self,
        now: Instant,
        contexts: impl Iterator<Item = (u32, &'a Counts)>,
    ) -> (Option<String>, Duration) {
        self.begin(now);
        let last = self.last.unwrap_or(now);
        let elapsed = now.saturating_duration_since(last);
        if elapsed < WINDOW {
            return (None, WINDOW - elapsed);
        }
        self.last = Some(now);
        let window = Window::take(contexts);
        fold(&mut self.totals, &window);
        (window.line(elapsed.as_secs_f64().round() as u64), WINDOW)
    }

    #[cfg(test)]
    fn tick<'a>(&mut self, now: Instant, contexts: impl Iterator<Item = (u32, &'a Counts)>) -> Option<String> {
        self.tick_or_wait(now, contexts).0
    }
}

/// From the audio log thread as it starts, before its first [`tick_or_wait`].
pub(super) fn begin() {
    reporter().begin(Instant::now());
}

/// Single 5 s gate called from the non-realtime audio log thread. Returns the
/// line to log (if a non-quiet window just closed) and how long to sleep until
/// the next window boundary; `REPORTER` is released before returning so logging
/// never runs under any lock.
pub(super) fn tick_or_wait<'a>(
    contexts: impl Iterator<Item = (u32, &'a Counts)>,
) -> (Option<String>, Duration) {
    reporter().tick_or_wait(Instant::now(), contexts)
}

fn fold(totals: &mut Totals, window: &Window) {
    for (i, c) in &window.contexts {
        totals.contexts.entry(*i).or_default().add(*c);
    }
    totals.decode.add(&window.decode);
    totals.pass_us = totals.pass_us.max(window.pass_us);
}

/// The summary line, said once when the title ends; `contexts` as for
/// [`tick`] (what came since the last line is counted too).
pub(super) fn summary<'a>(contexts: impl Iterator<Item = (u32, &'a Counts)>) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Relaxed) {
        return;
    }
    let window = Window::take(contexts);
    let mut r = reporter();
    fold(&mut r.totals, &window);
    let seconds = r.started.map_or(0, |s| s.elapsed().as_secs());
    let line = summary_line(&r.totals, seconds);
    drop(r);
    tracing::info!("{line}");
}

fn summary_line(totals: &Totals, seconds: u64) -> String {
    let mut all = ContextCounts::default();
    let contexts: Vec<(u32, ContextCounts)> = totals.contexts.iter().map(|(i, c)| (*i, *c)).collect();
    for (_, c) in &contexts {
        all.add(*c);
    }
    format!(
        "audio: summary of the run ({seconds} s of decoding): {}; {}; the decoder's longest pass {}; \
         overlap hand-overs: {} contexts continued another's stream, {} found its state not kept, {} began a stream, \
         {} had no overlap buffer to use; the decoder thread's priority: {}",
        counts_text(all, &contexts),
        totals.decode.text(),
        ms(totals.pass_us),
        CONTINUED.load(Relaxed),
        NOT_READY.load(Relaxed),
        FRESH.load(Relaxed),
        NO_BUFFER.load(Relaxed),
        PRIORITY.get().map_or("not set (the decoder never started)", |p| p.as_str())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_hold_their_values_and_tops_bound_them() {
        for us in [0, 1, 15, 16, 17, 18, 31, 32, 35, 36, 100, 999, 1000, 4096, 123_456, 10_000_000] {
            let b = bucket(us);
            assert!(top(b) >= us, "{us} us: bucket {b} tops at {}", top(b));
            if b > 0 {
                assert!(top(b - 1) < us, "{us} us belongs in an earlier bucket than {b}");
            }
            // A quarter octave at most above.
            assert!(top(b) as f64 <= (us as f64 * 1.125).max(us as f64 + 1.0), "{us} us: top {}", top(b));
        }
    }

    #[test]
    fn decode_times_give_their_max_and_99th_percentile() {
        let h = Histogram::new();
        for _ in 0..990 {
            h.record(100);
        }
        for _ in 0..10 {
            h.record(5_000);
        }
        let s = h.take();
        assert_eq!(s.blocks(), 1000);
        assert_eq!(s.max, 5_000);
        // 99% of the blocks took 100 us: the percentile is that bucket's top.
        assert!((100..=112).contains(&s.p99()), "p99 {}", s.p99());
        // Taken: the next window starts empty.
        assert_eq!(h.take().blocks(), 0);
    }

    #[test]
    fn a_quiet_window_says_nothing() {
        let counts = [Counts::new(), Counts::new()];
        counts[0].refilled(Duration::from_micros(500), Duration::from_micros(2_667));
        let window = Window::take(counts.iter().enumerate().map(|(i, c)| (i as u32, c)));
        assert!(window.contexts.is_empty());
        assert_eq!(window.line(5), None);
    }

    #[test]
    fn the_line_names_the_counts_and_the_worst_contexts() {
        let counts = [Counts::new(), Counts::new(), Counts::new()];
        let block = Duration::from_micros(2_667);
        counts[2].refilled(Duration::from_millis(14), block);
        counts[2].refilled(Duration::from_millis(3), block);
        counts[1].underrun();
        let window = Window::take(counts.iter().enumerate().map(|(i, c)| (i as u32, c)));
        let line = window.line(5).expect("a line");
        assert!(line.starts_with("audio: last 5 s: 2 late refills (worst 14.00 ms), 1 underruns;"), "{line}");
        assert!(line.contains("contexts #2 (late 2, underruns 0), #1 (late 0, underruns 1)"), "{line}");
        assert!(line.contains("XMA decode per block: max"), "{line}");
        // Taken: nothing left for the next window.
        assert_eq!(counts[2].peek(), (0, 0));
    }

    /// The first line can come at the first tick, 5 s after the decoder's
    /// thread began, and covers those 5 s.
    #[test]
    fn the_first_tick_after_the_start_says_its_window() {
        let mut r = Reporter { started: None, last: None, totals: Totals::default() };
        let t = Instant::now();
        r.begin(t);
        let counts = [Counts::new()];
        counts[0].refilled(Duration::from_millis(14), Duration::from_micros(2_667));
        assert_eq!(r.tick(t + Duration::from_secs(4), counts.iter().map(|c| (0, c))), None, "under 5 s");
        let line = r.tick(t + Duration::from_secs(5), counts.iter().map(|c| (0, c)));
        let line = line.expect("the first window's line");
        assert!(line.starts_with("audio: last 5 s: 1 late refills"), "{line}");
        assert_eq!(counts[0].peek(), (0, 0), "taken");
    }

    /// A single 5 s gate never skips a window even when woken up slightly
    /// before the boundary (replaces the old dual-clock `lined` + `last` pair).
    #[test]
    fn single_five_second_gate_never_skips_windows_on_early_wakeup() {
        let mut r = Reporter { started: None, last: None, totals: Totals::default() };
        let t0 = Instant::now();
        r.begin(t0);
        let counts = [Counts::new()];
        let mut now = t0;
        for window in 1..=3u64 {
            counts[0].underrun();
            // Wake 1 ms early: must not consume counts, must ask for the 1 ms remainder.
            let early = now + WINDOW - Duration::from_millis(1);
            let (line, wait) = r.tick_or_wait(early, counts.iter().map(|c| (0, c)));
            assert_eq!(line, None, "window {window} early wakeup must not emit");
            assert_eq!(wait, Duration::from_millis(1), "window {window} must wait only the remainder");
            assert_eq!(counts[0].peek(), (1, 0), "counts kept until the boundary");

            // Wake right after the remainder: window emits cleanly without skipping 5 s.
            now = early + wait;
            let (line, wait) = r.tick_or_wait(now, counts.iter().map(|c| (0, c)));
            let line = line.unwrap_or_else(|| panic!("window {window} must emit on time"));
            assert!(line.starts_with("audio: last 5 s: 0 late refills (worst 0.00 ms), 1 underruns;"), "{line}");
            assert_eq!(wait, WINDOW);
            assert_eq!(counts[0].peek(), (0, 0), "counts taken");
        }
    }

    #[test]
    fn the_summary_counts_every_window() {
        let mut totals = Totals::default();
        let counts = [Counts::new()];
        counts[0].refilled(Duration::from_millis(9), Duration::from_micros(2_667));
        fold(&mut totals, &Window::take(counts.iter().map(|c| (7, c))));
        counts[0].refilled(Duration::from_millis(30), Duration::from_micros(2_667));
        fold(&mut totals, &Window::take(counts.iter().map(|c| (7, c))));
        let line = summary_line(&totals, 60);
        assert!(line.starts_with("audio: summary of the run (60 s of decoding): 2 late refills (worst 30.00 ms)"), "{line}");
        assert!(line.contains("#7 (late 2, underruns 0)"), "{line}");
        assert!(line.contains("overlap hand-overs:"), "{line}");
    }
}
