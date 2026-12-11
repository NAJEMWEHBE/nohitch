//! The offline pre-compile: the pipelines of the title's creations in earlier
//! runs ([`super::created`]) made with no title running, so the next start
//! finds their blobs on disk (`super::blobs`) and holds its menu for nothing.
//!
//! It counts and makes exactly the pipelines Smart Pre-warm would
//! ([`super::make::PrewarmMode::Smart`]): each listed pipeline whose shaders
//! are stored, and the quad mask variants a draw asked for
//! (`quad-pipelines.txt`) or the Played Set holds, with no fan-out over
//! target sets.
//!
//! - [`status`] compiles nothing, submits nothing and writes nothing: it reads
//!   the lists, the index of the stored containers and the warm index, and
//!   says how many are warm and how many are left. It does make the bare host
//!   device (no window, no swap chain, no command submitted), but only when
//!   the list has creations: the pack's folder is keyed by the device's
//!   adapter and driver, and the warm index by a build stamp that holds what
//!   the device says (the view heap's clamp and the width of its waves,
//!   `shader_cache::build_stamp`), so a status with no device would call
//!   every pipeline unmade. An empty list asks for no device at all.
//! - [`run`] makes the host device, queues what is left through the workers
//!   and the Commit Budget as the title's own start does (compute first, then
//!   graphics, each grouped by shader), and says its progress as it goes. What
//!   is made is on disk as the writer finishes it, and the pack and the warm
//!   index are flushed every [`FLUSH_EVERY`], so ending the process keeps all
//!   that was finished.
//!
//! Both tell the caller in [`Event`]s, one JSON object a line ([`Event::to_json`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::created::{self, ShaderStore};
use super::make::{self, Offline, Pending, key_of, quad_key, should_prewarm_quad_variant};
use super::{PrewarmMode, blobs};

/// How often the pack and the warm index are written while pipelines are made.
const FLUSH_EVERY: Duration = Duration::from_secs(2);
/// How often progress is said.
const SAY_EVERY: Duration = Duration::from_secs(1);
/// How often the workers' progress is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// The most the end waits for the writer's queue to be on disk.
const END_WAIT: Duration = Duration::from_secs(120);
/// The span the rate of pipelines made is taken over, in ms.
const RATE_WINDOW_MS: u64 = 10_000;

/// What a pre-compile is on: the pipelines counted by Smart Pre-warm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    /// Every pipeline Smart Pre-warm makes: listed ones and drawn quad variants.
    pub total: u64,
    /// Of them, those whose blob is on disk (the warm index).
    pub warm: u64,
    /// Those still to be made.
    pub remaining: u64,
    /// Of the remaining, the compute pipelines.
    pub compute_remaining: u64,
}

/// Which pipelines the workers are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Compute,
    Graphics,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Compute => "compute",
            Stage::Graphics => "graphics",
        }
    }
}

/// Progress of a run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub remaining: u64,
    pub rate_per_sec: f64,
    pub stage: Stage,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    /// Made by the host driver's compile.
    pub compiled: u64,
    /// Already warm, or made from a blob that was on disk.
    pub skipped: u64,
    /// Refused by the host, or whose shaders do not translate.
    pub failed: u64,
    pub elapsed_ms: u64,
}

/// What the pre-compile tells its caller.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Status(Status),
    Progress(Progress),
    Done(Summary),
    Error(String),
}

impl Event {
    /// The event as one line of JSON (no newline).
    pub fn to_json(&self) -> String {
        match self {
            Event::Status(s) => format!(
                r#"{{"kind":"status","total":{},"warm":{},"remaining":{},"compute_remaining":{}}}"#,
                s.total, s.warm, s.remaining, s.compute_remaining
            ),
            Event::Progress(p) => format!(
                r#"{{"kind":"progress","done":{},"total":{},"remaining":{},"rate_per_sec":{},"stage":"{}"}}"#,
                p.done,
                p.total,
                p.remaining,
                json_rate(p.rate_per_sec),
                p.stage.name()
            ),
            Event::Done(d) => format!(
                r#"{{"kind":"done","compiled":{},"skipped":{},"failed":{},"elapsed_ms":{}}}"#,
                d.compiled, d.skipped, d.failed, d.elapsed_ms
            ),
            Event::Error(message) => {
                format!(r#"{{"kind":"error","message":{}}}"#, json_string(message))
            }
        }
    }
}

/// A rate as a JSON number: one decimal; 0.0 for what is no finite, positive number.
fn json_rate(rate: f64) -> String {
    format!(
        "{:.1}",
        if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            0.0
        }
    )
}

/// `text` as a JSON string.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What `larp prewarm` was asked for beyond the defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Pipeline workers (`LARP_PIPELINE_WORKERS`: 1 to 24).
    pub workers: Option<usize>,
    /// Commit headroom kept free, in GiB (`LARP_COMMIT_RESERVE_GB`: 1 to 32).
    pub commit_reserve_gb: Option<u64>,
}

/// One pipeline Smart Pre-warm makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Planned {
    key: String,
    compute: bool,
    warm: bool,
    /// Its first two shaders' hashes: what a batch is grouped by.
    group: (String, String),
    /// The creation in the list it comes from, and whether this is its quad mask variant.
    listed: usize,
    quad: bool,
}

/// What a listed creation is, for [`plan_entry`].
pub(crate) struct Facts<'a> {
    pub(crate) index: usize,
    pub(crate) base_key: &'a str,
    pub(crate) compute: bool,
    pub(crate) graphics: bool,
    pub(crate) group: (&'a str, &'a str),
    pub(crate) base_in_quads: bool,
}

/// The pipelines Smart Pre-warm makes of one listed creation: itself, and,
/// for a graphics pipeline, its quad mask variant when a draw asked for it
/// (`base_in_quads`) or the Played Set holds it (`is_played`).
pub(crate) fn plan_entry(
    facts: &Facts<'_>,
    is_warm: &dyn Fn(&str) -> bool,
    is_played: &dyn Fn(&str) -> bool,
) -> Vec<Planned> {
    let group = (facts.group.0.to_owned(), facts.group.1.to_owned());
    let mut planned = vec![Planned {
        key: facts.base_key.to_owned(),
        compute: facts.compute,
        warm: is_warm(facts.base_key),
        group: group.clone(),
        listed: facts.index,
        quad: false,
    }];
    if facts.graphics {
        let quad = quad_key(facts.base_key);
        if should_prewarm_quad_variant(
            PrewarmMode::Smart,
            facts.base_in_quads,
            is_played(&quad),
            false,
        ) {
            planned.push(Planned {
                warm: is_warm(&quad),
                key: quad,
                compute: false,
                group,
                listed: facts.index,
                quad: true,
            });
        }
    }
    planned
}

/// The counts of a plan.
pub(crate) fn status_of(items: &[Planned]) -> Status {
    let warm = items.iter().filter(|p| p.warm).count() as u64;
    Status {
        total: items.len() as u64,
        warm,
        remaining: items.len() as u64 - warm,
        compute_remaining: items.iter().filter(|p| !p.warm && p.compute).count() as u64,
    }
}

/// The items still to be made, in the order to make them: compute first,
/// then graphics, each grouped by shader so the driver compiles related
/// permutations one after another.
pub(crate) fn work_order(items: &[Planned]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..items.len()).filter(|&i| !items[i].warm).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&items[a], &items[b]);
        (!a.compute)
            .cmp(&!b.compute)
            .then_with(|| a.group.cmp(&b.group))
            .then_with(|| a.key.cmp(&b.key))
    });
    order
}

/// Which pipelines the workers are on, given how many compute pipelines of
/// the run are made so far and in all.
pub(crate) fn stage_of(compute_done: u64, compute_total: u64) -> Stage {
    if compute_done < compute_total {
        Stage::Compute
    } else {
        Stage::Graphics
    }
}

/// Pipelines made per second over the last [`RATE_WINDOW_MS`].
#[derive(Default)]
pub(crate) struct Rate {
    samples: VecDeque<(u64, u64)>,
}

impl Rate {
    /// Notes that `done` pipelines are made `ms` after the start.
    pub(crate) fn push(&mut self, ms: u64, done: u64) {
        self.samples.push_back((ms, done));
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|&(t, _)| ms.saturating_sub(t) >= RATE_WINDOW_MS)
        {
            self.samples.pop_front();
        }
    }

    pub(crate) fn per_sec(&self) -> f64 {
        let (Some(&(t0, d0)), Some(&(t1, d1))) = (self.samples.front(), self.samples.back()) else {
            return 0.0;
        };
        if t1 <= t0 {
            return 0.0;
        }
        d1.saturating_sub(d0) as f64 * 1000.0 / (t1 - t0) as f64
    }
}

/// The plan of a start: what Smart Pre-warm makes, and where it comes from.
struct Plan {
    items: Vec<Planned>,
    list: Vec<created::Listed>,
    store: ShaderStore,
}

/// Reads the lists, the stored containers' index and the warm index (no D3D12 device).
fn build_plan() -> Result<Plan, String> {
    if blobs::dir().is_none() {
        return Err("no pipeline cache folder".to_owned());
    }
    make::ensure_played_loaded();
    let list = created::list();
    if !list.is_empty() && crate::host::host().is_none() {
        // The warm index is of a build stamp that holds what the device says
        // (the view heap's clamp, the width of its waves): without one, every
        // pipeline would look unmade.
        return Err(
            "no D3D12 device: the warm index cannot be read without the host GPU's build stamp"
                .to_owned(),
        );
    }
    let store = ShaderStore::open();
    let with_variant = created::quads();
    let is_warm = |key: &str| blobs::warm_has_key(key, crate::shader_cache::build_stamp());
    let is_played = |key: &str| super::played::is_played(key);
    let mut items = Vec::new();
    for (index, listed) in list.iter().enumerate() {
        if !listed.shaders.iter().all(|(_, hash)| store.contains(hash)) {
            continue;
        }
        let graphics = listed.graphics();
        let base_key = key_of(
            listed
                .shaders
                .iter()
                .map(|(stage, hash)| (*stage, hash.as_str())),
            graphics.as_deref(),
        );
        let facts = Facts {
            index,
            compute: matches!(listed.shaders.as_slice(), [("compute", _)]),
            graphics: graphics.is_some(),
            group: (
                listed.shaders.first().map_or("", |(_, hash)| hash.as_str()),
                listed.shaders.get(1).map_or("", |(_, hash)| hash.as_str()),
            ),
            base_in_quads: with_variant.contains(&base_key),
            base_key: &base_key,
        };
        items.extend(plan_entry(&facts, &is_warm, &is_played));
    }
    Ok(Plan { items, list, store })
}

/// How many pipelines Smart Pre-warm makes, and how many are warm already.
/// Nothing is written and nothing is compiled; the host device is made only
/// when there are creations to look up (see the module's note).
pub fn status() -> Result<Status, String> {
    blobs::read_only();
    Ok(status_of(&build_plan()?.items))
}

/// Sets `name` for the pipeline workers, which read it once at their start.
fn set_env(name: &str, value: &str) {
    // SAFETY: on Windows the standard library sets the variable under its own
    // lock with SetEnvironmentVariableW; no worker is started yet and nothing
    // holds a pointer into the environment.
    unsafe { std::env::set_var(name, value) };
}

/// Makes every pipeline Smart Pre-warm makes that is not warm yet, saying each
/// step to `emit`. The summary also goes to `emit` as the last event.
pub fn run(options: &Options, mut emit: impl FnMut(&Event)) -> Result<Summary, String> {
    let began = Instant::now();
    if let Some(workers) = options
        .workers
        .and_then(|n| make::workers_override(Some(&n.to_string())))
    {
        set_env("LARP_PIPELINE_WORKERS", &workers.to_string());
    }
    if let Some(gb) = options
        .commit_reserve_gb
        .and_then(|n| make::commit_reserve_override(Some(&n.to_string())))
    {
        set_env("LARP_COMMIT_RESERVE_GB", &gb.to_string());
    }
    make::set_offline();
    let plan = build_plan()?;
    let all = status_of(&plan.items);
    let order = work_order(&plan.items);
    if order.is_empty() {
        let summary = Summary {
            skipped: all.total,
            elapsed_ms: began.elapsed().as_millis() as u64,
            ..Summary::default()
        };
        emit(&Event::Done(summary));
        return Ok(summary);
    }
    // Only now a device: a run with nothing to make asks for none.
    if crate::host::host().is_none() {
        return Err("no D3D12 device".to_owned());
    }
    let mut tracked: Vec<(Arc<Pending>, bool)> = Vec::with_capacity(order.len());
    let mut seen = HashSet::new();
    let mut bases: HashMap<usize, Arc<Pending>> = HashMap::new();
    let mut unreadable = 0u64;
    for &i in &order {
        let item = &plan.items[i];
        let listed = &plan.list[item.listed];
        let shaders: Option<Vec<_>> = listed
            .shaders
            .iter()
            .map(|(stage, hash)| {
                plan.store
                    .read(hash)
                    .map(|container| super::shader(stage, &container))
            })
            .collect();
        let Some(shaders) = shaders else {
            unreadable += 1;
            continue;
        };
        let base = bases
            .entry(item.listed)
            .or_insert_with(|| make::shared(Pending::new(shaders, listed.graphics())))
            .clone();
        let p = if item.quad {
            make::shared(Pending::quad_of(&base))
        } else {
            base
        };
        if seen.insert(p.key().to_owned()) {
            tracked.push((p, item.compute));
        }
    }
    drop(bases);
    let made_before = blobs::MADE.load(Ordering::Relaxed);
    let mut untracked = unreadable;
    // In order: the workers take them in the order they were handed.
    tracked.retain(|(p, _)| {
        let taken = make::queue_offline(p);
        untracked += u64::from(!taken);
        taken
    });
    let total = tracked.len() as u64;
    let compute_total = tracked.iter().filter(|(_, compute)| *compute).count() as u64;
    let mut rate = Rate::default();
    let (mut last_say, mut last_flush) = (Instant::now() - SAY_EVERY, Instant::now());
    let (mut done, mut failed);
    loop {
        (done, failed) = (0, 0);
        let mut compute_done = 0;
        for (p, compute) in &tracked {
            match make::offline_state(p) {
                Offline::Waiting => {}
                state => {
                    done += 1;
                    compute_done += u64::from(*compute);
                    failed += u64::from(state == Offline::Failed);
                }
            }
        }
        rate.push(began.elapsed().as_millis() as u64, done);
        if last_say.elapsed() >= SAY_EVERY || done == total {
            last_say = Instant::now();
            emit(&Event::Progress(Progress {
                done,
                total,
                remaining: total - done,
                rate_per_sec: rate.per_sec(),
                stage: stage_of(compute_done, compute_total),
            }));
        }
        if done == total {
            break;
        }
        if last_flush.elapsed() >= FLUSH_EVERY {
            last_flush = Instant::now();
            blobs::flush_offline(Duration::ZERO);
        }
        std::thread::sleep(LOOK_EVERY);
    }
    blobs::flush_offline(END_WAIT);
    let compiled = (blobs::MADE
        .load(Ordering::Relaxed)
        .saturating_sub(made_before))
    .min(done - failed);
    let summary = Summary {
        compiled,
        skipped: (all.total - all.remaining) + untracked + (done - failed - compiled),
        failed,
        elapsed_ms: began.elapsed().as_millis() as u64,
    };
    emit(&Event::Done(summary));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(index: usize, key: &'a str, compute: bool, in_quads: bool) -> Facts<'a> {
        Facts {
            index,
            base_key: key,
            compute,
            graphics: !compute,
            group: ("aa", "bb"),
            base_in_quads: in_quads,
        }
    }

    #[test]
    fn a_compute_creation_is_one_pipeline_and_never_has_a_quad_variant() {
        let planned = plan_entry(&facts(0, "k0", true, true), &|_| false, &|_| true);
        assert_eq!(planned.len(), 1);
        assert!(planned[0].compute && !planned[0].quad && !planned[0].warm);
    }

    #[test]
    fn a_graphics_creation_has_a_quad_variant_only_when_drawn_or_played() {
        let none = plan_entry(&facts(0, "k0", false, false), &|_| false, &|_| false);
        assert_eq!(
            none.len(),
            1,
            "no target-set fan-out: an undrawn pipeline has no quad variant"
        );
        let drawn = plan_entry(&facts(0, "k0", false, true), &|_| false, &|_| false);
        assert_eq!(drawn.len(), 2);
        assert!(drawn[1].quad && drawn[1].key == quad_key("k0"));
        let played = plan_entry(&facts(0, "k0", false, false), &|_| false, &|key| {
            key == quad_key("k0")
        });
        assert_eq!(played.len(), 2, "a quad key in the Played Set is made too");
    }

    #[test]
    fn warmth_is_asked_of_each_pipeline_by_its_own_key() {
        let quad = quad_key("k0");
        let planned = plan_entry(&facts(3, "k0", false, true), &|key| key == "k0", &|_| false);
        assert!(planned[0].warm);
        assert!(
            !planned[1].warm,
            "the variant {quad} is not warm because its base is"
        );
        assert!(planned.iter().all(|p| p.listed == 3));
    }

    fn item(key: &str, compute: bool, warm: bool, group: &str) -> Planned {
        Planned {
            key: key.to_owned(),
            compute,
            warm,
            group: (group.to_owned(), String::new()),
            listed: 0,
            quad: false,
        }
    }

    #[test]
    fn status_counts_total_warm_remaining_and_compute_remaining() {
        let items = [
            item("a", true, true, "g1"),
            item("b", true, false, "g1"),
            item("c", false, false, "g2"),
            item("d", false, true, "g2"),
        ];
        assert_eq!(
            status_of(&items),
            Status {
                total: 4,
                warm: 2,
                remaining: 2,
                compute_remaining: 1
            }
        );
        assert_eq!(status_of(&[]), Status::default());
    }

    #[test]
    fn work_order_skips_the_warm_and_makes_compute_first_grouped_by_shader() {
        let items = [
            item("g-late", false, false, "zz"),
            item("c-b", true, false, "m2"),
            item("warm", true, true, "a0"),
            item("g-early", false, false, "aa"),
            item("c-a", true, false, "m1"),
            item("g-early-2", false, false, "aa"),
        ];
        let order: Vec<&str> = work_order(&items)
            .into_iter()
            .map(|i| items[i].key.as_str())
            .collect();
        assert_eq!(order, ["c-a", "c-b", "g-early", "g-early-2", "g-late"]);
    }

    #[test]
    fn the_stage_is_compute_until_every_compute_pipeline_is_made() {
        assert_eq!(stage_of(0, 5), Stage::Compute);
        assert_eq!(stage_of(4, 5), Stage::Compute);
        assert_eq!(stage_of(5, 5), Stage::Graphics);
        assert_eq!(stage_of(0, 0), Stage::Graphics);
    }

    #[test]
    fn status_line_is_the_documented_json() {
        let line = Event::Status(Status {
            total: 83530,
            warm: 81200,
            remaining: 2330,
            compute_remaining: 140,
        })
        .to_json();
        assert_eq!(
            line,
            r#"{"kind":"status","total":83530,"warm":81200,"remaining":2330,"compute_remaining":140}"#
        );
    }

    #[test]
    fn progress_line_is_the_documented_json() {
        let line = Event::Progress(Progress {
            done: 10,
            total: 40,
            remaining: 30,
            rate_per_sec: 12.34,
            stage: Stage::Compute,
        })
        .to_json();
        assert_eq!(
            line,
            r#"{"kind":"progress","done":10,"total":40,"remaining":30,"rate_per_sec":12.3,"stage":"compute"}"#
        );
        let graphics = Event::Progress(Progress {
            done: 0,
            total: 1,
            remaining: 1,
            rate_per_sec: 0.0,
            stage: Stage::Graphics,
        })
        .to_json();
        assert!(graphics.ends_with(r#""rate_per_sec":0.0,"stage":"graphics"}"#));
    }

    #[test]
    fn a_rate_that_is_no_number_is_zero() {
        for rate in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -3.0] {
            let line = Event::Progress(Progress {
                done: 0,
                total: 0,
                remaining: 0,
                rate_per_sec: rate,
                stage: Stage::Graphics,
            })
            .to_json();
            assert!(line.contains(r#""rate_per_sec":0.0,"#), "{line}");
        }
    }

    #[test]
    fn done_line_is_the_documented_json() {
        let line = Event::Done(Summary {
            compiled: 5,
            skipped: 7,
            failed: 1,
            elapsed_ms: 1234,
        })
        .to_json();
        assert_eq!(
            line,
            r#"{"kind":"done","compiled":5,"skipped":7,"failed":1,"elapsed_ms":1234}"#
        );
    }

    #[test]
    fn error_line_escapes_its_message() {
        let line = Event::Error("no \"device\"\\\n\u{1}".to_owned()).to_json();
        assert_eq!(
            line,
            r#"{"kind":"error","message":"no \"device\"\\\n\u0001"}"#
        );
    }

    #[test]
    fn every_line_is_one_line() {
        for event in [
            Event::Status(Status::default()),
            Event::Progress(Progress {
                done: 1,
                total: 2,
                remaining: 1,
                rate_per_sec: 1.0,
                stage: Stage::Graphics,
            }),
            Event::Done(Summary::default()),
            Event::Error("a\nb".to_owned()),
        ] {
            assert!(!event.to_json().contains('\n'));
        }
    }

    #[test]
    fn the_rate_is_made_over_the_window() {
        let mut rate = Rate::default();
        assert_eq!(rate.per_sec(), 0.0);
        rate.push(0, 0);
        assert_eq!(rate.per_sec(), 0.0, "one sample has no span");
        rate.push(1_000, 100);
        rate.push(2_000, 200);
        assert!((rate.per_sec() - 100.0).abs() < 1e-9);
        // Nothing is made for a long while: the early samples leave the window, the rate is 0.
        rate.push(20_000, 200);
        assert_eq!(rate.per_sec(), 0.0);
    }
}
