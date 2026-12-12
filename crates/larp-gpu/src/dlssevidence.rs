//! What DLSS is fed, as evidence for a picture that looks wrong (soft
//! areas, a halo or flicker around moving things): every value of a DLSS
//! evaluation the vendors' documents set a convention for, said in the log
//! at the first evaluation and again whenever one of them changes
//! ([`Fed`], [`evaluated`]); the jitter the title passes checked against
//! the jitter it was answered ([`relate`], said once after
//! [`JITTER_CHECKED`] evaluations); and, on request, one frame's motion
//! vectors read back and summed up ([`capture_at`], `LARP_DLSS_CAPTURE_MV`).
//!
//! The log only: no picture, no buffer, nothing of the title's is written
//! to a file. Lines start with "DLSS evidence:".
//!
//! # The one-shot motion-vector capture
//!
//! `LARP_DLSS_CAPTURE_MV=<n>` (or `on`: the 600th) reads the title's
//! motion vectors at the n-th DLSS evaluation, before DLSS reads them, and
//! logs per axis their least, greatest and mean value as stored and in
//! render pixels (times the scale passed), the texels that are not numbers
//! and those past 64 pixels. Then the jitter check ([`MvStats::verdict`]):
//! with the camera and the scene still, a pixel's vector is 0 where the
//! vectors carry no jitter, and the jitter's change, the previous frame's
//! less this one's, where they do (FSR's own jitter cancellation,
//! `ffx_fsr3upscaler.cpp`: `(previousJitterOffset - jitterOffset)`); the
//! share of texels near each says which the title's vectors are, against
//! the MVJittered flag DLSS is given. With the camera moving, no share is a
//! majority and the line says so.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};

// DLSS's creation flags (`nvsdk_ngx_defs.h`), as `crate::dlss` sets them.
const IS_HDR: i32 = 1 << 0;
const MV_LOW_RES: i32 = 1 << 1;
const MV_JITTERED: i32 = 1 << 2;
const DEPTH_INVERTED: i32 = 1 << 3;
const AUTO_EXPOSURE: i32 = 1 << 6;

/// Where DLSS's exposure comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exposure {
    /// DLSS finds it (AutoExposure): the title's FidelityFX context asks
    /// for automatic exposure.
    AutoAsked,
    /// DLSS finds it: the dispatch gives no exposure texture.
    AutoNoTexture,
    /// DLSS finds it: `LARP_DLSS_AUTO_EXPOSURE=on`.
    AutoForced,
    /// DLSS finds it: the feature was made with it at an earlier dispatch
    /// (without a texture) and fits this one, which gives a texture.
    AutoKept,
    /// The title's 1x1 exposure texture.
    Texture,
    /// The title's texture: `LARP_DLSS_AUTO_EXPOSURE=off`.
    TextureForced,
    /// None at all: `LARP_DLSS_AUTO_EXPOSURE=off` and no texture given.
    NoneForced,
}

impl Exposure {
    /// The source for a FidelityFX context's flags, whether the dispatch
    /// gives a texture, and the run's switch (`LARP_DLSS_AUTO_EXPOSURE`):
    /// the same choice as `crate::dlss::wants_auto_exposure`.
    pub(crate) fn of(ffx_auto: bool, texture: bool, forced: Option<bool>) -> Exposure {
        match forced {
            Some(true) => Exposure::AutoForced,
            Some(false) if texture => Exposure::TextureForced,
            Some(false) => Exposure::NoneForced,
            None if ffx_auto => Exposure::AutoAsked,
            None if !texture => Exposure::AutoNoTexture,
            None => Exposure::Texture,
        }
    }

    pub(crate) fn auto(self) -> bool {
        matches!(self, Exposure::AutoAsked | Exposure::AutoNoTexture | Exposure::AutoForced | Exposure::AutoKept)
    }

    fn says(self) -> &'static str {
        match self {
            Exposure::AutoAsked => "DLSS AutoExposure (the title's FidelityFX context asks for automatic exposure)",
            Exposure::AutoNoTexture => "DLSS AutoExposure (the dispatch gives no exposure texture)",
            Exposure::AutoForced => "DLSS AutoExposure (LARP_DLSS_AUTO_EXPOSURE=on)",
            Exposure::AutoKept => {
                "DLSS AutoExposure (the feature was made with it at an earlier dispatch; this one gives a texture)"
            }
            Exposure::Texture => "the title's 1x1 exposure texture",
            Exposure::TextureForced => "the title's 1x1 exposure texture (LARP_DLSS_AUTO_EXPOSURE=off)",
            Exposure::NoneForced => "none (LARP_DLSS_AUTO_EXPOSURE=off and no texture given)",
        }
    }
}

/// What a DLSS evaluation is fed that stays the same from frame to frame
/// (the jitter's value, the pre-exposure and a reset change every frame
/// and are said with each line, not compared).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fed {
    /// This dispatch's render and output size, and the render size the
    /// feature was made for (the rest is a subrectangle of it).
    pub(crate) render: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) feature_render: [u32; 2],
    /// `NVSDK_NGX_PerfQuality_Value` and the preset hinted for it.
    pub(crate) perf_quality: i32,
    pub(crate) preset: u32,
    /// The factor on the title's jitter (`LARP_DLSS_JITTER_SIGN`, 1 by
    /// default) and the phase count last answered to the title (0: none).
    pub(crate) jitter_factor: [f32; 2],
    pub(crate) phases: i32,
    /// The title's motion-vector scale and the one DLSS gets.
    pub(crate) mv_scale_title: [f32; 2],
    pub(crate) mv_scale_passed: [f32; 2],
    /// The feature's creation flags (`NVSDK_NGX_DLSS_Feature_Flags`).
    pub(crate) flags: i32,
    pub(crate) exposure: Exposure,
    /// Whether the title's history resets reach DLSS (`LARP_DLSS_RESET`).
    pub(crate) resets_passed: bool,
    /// Whether the title gives FidelityFX's reactive and its transparency
    /// and composition masks (neither reaches DLSS).
    pub(crate) reactive: bool,
    pub(crate) composition: bool,
    /// The NVIDIA Image Scaling sharpening after DLSS, 0 (off) to 1.
    pub(crate) sharpen: f32,
    /// The title's samplers' global mip bias, where it is known.
    pub(crate) mip_bias: Option<f32>,
}

fn on(flags: i32, bit: i32) -> &'static str {
    if flags & bit != 0 { "on" } else { "off" }
}

impl Fed {
    /// The names of the parts that differ from `before`.
    pub(crate) fn changed(&self, before: &Fed) -> Vec<&'static str> {
        let mut said = Vec::new();
        let mut differ = |different: bool, name| {
            if different {
                said.push(name);
            }
        };
        // Floats by their bits: a value read from title memory that is not
        // a number would otherwise differ from itself every frame.
        let bits = |v: [f32; 2]| v.map(f32::to_bits);
        differ(self.render != before.render, "render size");
        differ(self.output != before.output, "output size");
        differ(self.feature_render != before.feature_render, "feature");
        differ(self.perf_quality != before.perf_quality || self.preset != before.preset, "mode or preset");
        differ(bits(self.jitter_factor) != bits(before.jitter_factor), "jitter factor");
        differ(self.phases != before.phases, "phase count");
        differ(
            bits(self.mv_scale_title) != bits(before.mv_scale_title)
                || bits(self.mv_scale_passed) != bits(before.mv_scale_passed),
            "MV scale",
        );
        differ(self.flags != before.flags, "feature flags");
        differ(self.exposure != before.exposure, "exposure source");
        differ(self.resets_passed != before.resets_passed, "reset passing");
        differ(self.reactive != before.reactive || self.composition != before.composition, "masks");
        differ(self.sharpen.to_bits() != before.sharpen.to_bits(), "sharpening");
        differ(self.mip_bias.map(f32::to_bits) != before.mip_bias.map(f32::to_bits), "mip bias");
        said
    }

    /// Every part, as the log says it.
    pub(crate) fn describe(&self) -> String {
        let [rw, rh] = self.render;
        let [ow, oh] = self.output;
        let [fw, fh] = self.feature_render;
        let phases = if self.phases > 0 {
            let r = ow as f32 / rw.max(1) as f32;
            format!("{} phases answered (NVIDIA's minimum 8 x {r:.3}^2 = {:.2})", self.phases, 8.0 * r * r)
        } else {
            "no phase count answered yet".to_owned()
        };
        let mip = match self.mip_bias {
            Some(b) => format!(
                "the title's mip bias {b:.2} (NVIDIA recommends {:.2} for this ratio)",
                crate::sampler::recommended_mip_bias(rw as f32 / ow.max(1) as f32)
            ),
            None => "the title's mip bias not read".to_owned(),
        };
        format!(
            "render {rw}x{rh} of a feature made for {fw}x{fh}, output {ow}x{oh}, perf quality {} preset {}; jitter in \
             render pixels, x right and y down, the title's times {},{}, {phases}; MV scale passed {},{} (the title's \
             {},{}), MVLowRes {}, MVJittered {}; exposure: {}, AutoExposure flag {}; DepthInverted {} ({}); IsHDR {}; \
             the title's resets {}; \
             reactive mask {}, transparency and composition mask {} (neither passed to DLSS); NIS sharpening {}; {mip}",
            self.perf_quality,
            crate::dlss::preset_name(self.preset),
            self.jitter_factor[0],
            self.jitter_factor[1],
            self.mv_scale_passed[0],
            self.mv_scale_passed[1],
            self.mv_scale_title[0],
            self.mv_scale_title[1],
            on(self.flags, MV_LOW_RES),
            on(self.flags, MV_JITTERED),
            self.exposure.says(),
            on(self.flags, AUTO_EXPOSURE),
            on(self.flags, DEPTH_INVERTED),
            if self.flags & DEPTH_INVERTED != 0 { "near 1, far 0" } else { "near 0, far 1" },
            on(self.flags, IS_HDR),
            if self.resets_passed { "passed" } else { "not passed (LARP_DLSS_RESET=off)" },
            if self.reactive { "given" } else { "none" },
            if self.composition { "given" } else { "none" },
            if self.sharpen > 0.0 { format!("{:.2}", self.sharpen) } else { "off".to_owned() },
        )
    }
}

/// What changes every frame, said with each line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ThisFrame {
    /// The title's jitter, and what DLSS gets.
    pub(crate) jitter_title: [f32; 2],
    pub(crate) jitter_passed: [f32; 2],
    pub(crate) pre_exposure: f32,
    pub(crate) reset: bool,
}

/// Lines said as they come; past them ([`Budget`]) a line at most every
/// [`SPACING`] evaluations.
const CHANGE_LINES: u64 = 32;
const SPACING: u64 = 600;

/// How many change lines are said: the first [`CHANGE_LINES`] as they
/// come, then one every [`SPACING`] evaluations with the changes not said
/// counted in it; and once the changes stop, the state they left, so the
/// log always ends with what DLSS is fed (a render size that moves every
/// frame cannot hide a later change of a flag).
#[derive(Debug)]
pub(crate) struct Budget {
    said: u64,
    last_at: u64,
    unsaid: u64,
}

impl Budget {
    pub(crate) const fn new() -> Budget {
        Budget { said: 0, last_at: 0, unsaid: 0 }
    }

    /// At evaluation `evaluation`, with a change or without: the changes
    /// not said before, where a line is to be said now.
    pub(crate) fn take(&mut self, evaluation: u64, changed: bool) -> Option<u64> {
        let due = self.said < CHANGE_LINES || evaluation >= self.last_at + SPACING;
        if (changed || self.unsaid > 0) && due {
            self.said += 1;
            self.last_at = evaluation;
            let unsaid = std::mem::take(&mut self.unsaid);
            return Some(unsaid);
        }
        self.unsaid += u64::from(changed);
        None
    }
}

/// The line for the state changes not said left ([`Budget`]).
pub(crate) fn settled_line(now: &Fed, frame: &ThisFrame, unsaid: u64) -> String {
    format!(
        "DLSS evidence: now, after {unsaid} change{} not said: {}; this frame: jitter {:.4},{:.4} px passed, reset {}",
        if unsaid == 1 { "" } else { "s" },
        now.describe(),
        frame.jitter_passed[0],
        frame.jitter_passed[1],
        frame.reset,
    )
}

/// Resets said one by one; past them counted (the report's line).
const RESET_LINES: u64 = 16;

/// The line for the title's `k`-th history reset, at `evaluation`.
pub(crate) fn reset_line(k: u64, evaluation: u64) -> Option<String> {
    match k {
        k if k <= RESET_LINES => {
            Some(format!("DLSS evidence: the title asked a history reset at evaluation {evaluation}, its reset {k}"))
        }
        k if k == RESET_LINES + 1 => Some(format!(
            "DLSS evidence: more than {RESET_LINES} history resets; counted only from here on (the upscaler report's \
             resets)"
        )),
        _ => None,
    }
}

/// The last [`Fed`] seen, the change lines' budget, and the resets passed.
static LAST: Mutex<Option<Fed>> = Mutex::new(None);
static BUDGET: Mutex<Budget> = Mutex::new(Budget::new());
static RESETS: AtomicU64 = AtomicU64::new(0);

/// The line for an evaluation fed `now` after `before`: none if nothing
/// changed.
pub(crate) fn line(before: Option<&Fed>, now: &Fed, frame: &ThisFrame) -> Option<String> {
    let head = match before {
        None => "first evaluation".to_owned(),
        Some(b) => {
            let changed = now.changed(b);
            if changed.is_empty() {
                return None;
            }
            format!("changed ({})", changed.join(", "))
        }
    };
    Some(format!(
        "DLSS evidence: {head}: {}; this frame: jitter {:.4},{:.4} px passed (the title's {:.4},{:.4}), pre-exposure \
         {}, reset {}",
        now.describe(),
        frame.jitter_passed[0],
        frame.jitter_passed[1],
        frame.jitter_title[0],
        frame.jitter_title[1],
        frame.pre_exposure,
        frame.reset,
    ))
}

/// A DLSS evaluation, fed `now`: said at the first, and when something
/// changed ([`Budget`]); a reset passed ([`reset_line`]); and the jitter's
/// check.
pub(crate) fn evaluated(now: Fed, frame: ThisFrame) {
    let evaluation = EVALUATIONS.load(Relaxed);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let said = line(last.as_ref(), &now, &frame);
        let mut budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        match (budget.take(evaluation, said.is_some()), said) {
            (Some(0), Some(said)) => tracing::info!("{said}"),
            (Some(unsaid), Some(said)) => tracing::info!("{said} ({unsaid} changes before it not said)"),
            (Some(unsaid), None) => tracing::info!("{}", settled_line(&now, &frame, unsaid)),
            (None, _) => {}
        }
        *last = Some(now);
    }
    if frame.reset
        && let Some(said) = reset_line(RESETS.fetch_add(1, Relaxed) + 1, evaluation)
    {
        tracing::info!("{said}");
    }
    jitter_seen(frame.jitter_title);
}

/// The phase count last answered to the title (`crate::dlss::query`).
static PHASES: AtomicI32 = AtomicI32::new(0);
/// The jitter last answered to the title, x and y.
static ANSWERED: Mutex<Option<[f32; 2]>> = Mutex::new(None);

pub(crate) fn phases_answered(count: i32) {
    PHASES.store(count, Relaxed);
}

pub(crate) fn phases() -> i32 {
    PHASES.load(Relaxed)
}

pub(crate) fn jitter_answered(x: f32, y: f32) {
    *ANSWERED.lock().unwrap_or_else(|e| e.into_inner()) = Some([x, y]);
}

/// How the jitter a title passes stands to the jitter it was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relation {
    Same,
    Negated,
    NegatedX,
    NegatedY,
    Swapped,
    Other,
    /// The answer cannot tell (an axis near 0, or both axes of one size).
    Undecided,
}

const RELATIONS: [Relation; 7] = [
    Relation::Same,
    Relation::Negated,
    Relation::NegatedX,
    Relation::NegatedY,
    Relation::Swapped,
    Relation::Other,
    Relation::Undecided,
];

impl Relation {
    fn says(self) -> &'static str {
        match self {
            Relation::Same => "the same",
            Relation::Negated => "negated",
            Relation::NegatedX => "x negated",
            Relation::NegatedY => "y negated",
            Relation::Swapped => "x and y swapped",
            Relation::Other => "none of these",
            Relation::Undecided => "undecided",
        }
    }
}

/// `passed` against `answered`.
pub(crate) fn relate(passed: [f32; 2], answered: [f32; 2]) -> Relation {
    const EPS: f32 = 1e-4;
    let near = |a: f32, b: f32| (a - b).abs() <= EPS;
    let [ax, ay] = answered;
    if ax.abs() < 0.01 || ay.abs() < 0.01 || near(ax.abs(), ay.abs()) {
        return Relation::Undecided;
    }
    let [px, py] = passed;
    match (near(px, ax), near(py, ay), near(px, -ax), near(py, -ay)) {
        (true, true, ..) => Relation::Same,
        (_, _, true, true) => Relation::Negated,
        (_, true, true, _) => Relation::NegatedX,
        (true, _, _, true) => Relation::NegatedY,
        _ if near(px, ay) && near(py, ax) => Relation::Swapped,
        _ => Relation::Other,
    }
}

/// Evaluations whose jitter is checked before the check is said.
pub(crate) const JITTER_CHECKED: u64 = 64;

/// The jitter check so far: evaluations by [`Relation`] (in [`RELATIONS`]'
/// order), with no answer to check against, the jitter's range (x least,
/// most, y least, most) and the evaluations seen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct JitterTally {
    pub(crate) by: [u64; 7],
    pub(crate) unanswered: u64,
    pub(crate) range: [f32; 4],
    pub(crate) seen: u64,
}

impl JitterTally {
    pub(crate) const fn new() -> JitterTally {
        JitterTally { by: [0; 7], unanswered: 0, range: [f32::MAX, f32::MIN, f32::MAX, f32::MIN], seen: 0 }
    }

    pub(crate) fn add(&mut self, passed: [f32; 2], answered: Option<[f32; 2]>) {
        self.seen += 1;
        let r = &mut self.range;
        *r = [r[0].min(passed[0]), r[1].max(passed[0]), r[2].min(passed[1]), r[3].max(passed[1])];
        match answered {
            Some(a) => {
                let i = RELATIONS.iter().position(|&x| x == relate(passed, a)).unwrap_or(5);
                self.by[i] += 1;
            }
            None => self.unanswered += 1,
        }
    }

    /// Every jitter seen inside a render pixel's half (DLSS Programming
    /// Guide 3.7.3: "between -0.5 and +0.5").
    pub(crate) fn in_range(&self) -> bool {
        self.seen > 0 && self.range.iter().all(|v| v.abs() <= 0.5 + 1e-6)
    }

    pub(crate) fn describe(&self) -> String {
        let by: Vec<String> = RELATIONS
            .iter()
            .zip(self.by)
            .filter(|&(_, n)| n > 0)
            .map(|(r, n)| format!("{n} {}", r.says()))
            .collect();
        let by = if by.is_empty() { "none checked".to_owned() } else { by.join(", ") };
        format!(
            "the jitter the title passed against the jitter it was last answered, over {} evaluations: {by}; {} with \
             no answer before them; x {:.4}..{:.4}, y {:.4}..{:.4} px, {} (NVIDIA: between -0.5 and +0.5)",
            self.seen,
            self.unanswered,
            self.range[0],
            self.range[1],
            self.range[2],
            self.range[3],
            if self.in_range() { "all inside" } else { "NOT all inside" },
        )
    }
}

static TALLY: Mutex<JitterTally> = Mutex::new(JitterTally::new());

/// The title's jitter at an evaluation: tallied for the first
/// [`JITTER_CHECKED`], then said once.
fn jitter_seen(title: [f32; 2]) {
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    if tally.seen >= JITTER_CHECKED {
        return;
    }
    let answered = *ANSWERED.lock().unwrap_or_else(|e| e.into_inner());
    tally.add(title, answered);
    if tally.seen == JITTER_CHECKED {
        tracing::info!("DLSS evidence: {}", tally.describe());
    }
}

/// `LARP_DLSS_CAPTURE_MV`: the DLSS evaluation, counted from 1, whose
/// motion vectors are read; none if unset or off. `on` is the 600th.
pub(crate) fn capture_at(v: Option<&str>) -> Result<Option<u64>, String> {
    let Some(v) = v.map(str::trim) else { return Ok(None) };
    match v.to_ascii_lowercase().as_str() {
        "" | "off" | "0" | "no" | "false" => Ok(None),
        "on" | "yes" | "true" => Ok(Some(600)),
        n => n
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("LARP_DLSS_CAPTURE_MV={v:?} (off, on, or the evaluation to read, from 1)")),
    }
}

/// DLSS evaluations so far.
static EVALUATIONS: AtomicU64 = AtomicU64::new(0);

/// The run's capture (read once); a value not understood is said once and
/// taken as off.
fn capture_wanted() -> Option<u64> {
    static AT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *AT.get_or_init(|| match capture_at(std::env::var("LARP_DLSS_CAPTURE_MV").ok().as_deref()) {
        Ok(at) => {
            if let Some(n) = at {
                tracing::info!("DLSS evidence: the motion vectors of DLSS evaluation {n} are read (LARP_DLSS_CAPTURE_MV)");
            }
            at
        }
        Err(why) => {
            tracing::warn!("DLSS evidence: {why} not understood; no motion vectors are read");
            None
        }
    })
}

/// The capture was recorded (or tried with the resources found).
static CAPTURED: AtomicBool = AtomicBool::new(false);

/// A DLSS evaluation is recorded: true from the one whose vectors are read
/// until a dispatch records the capture ([`capture_vectors`]), so a
/// dispatch that records nothing does not spend it.
pub(crate) fn capture_now() -> bool {
    let n = EVALUATIONS.fetch_add(1, Relaxed) + 1;
    capture_due(capture_wanted(), n, CAPTURED.load(Relaxed))
}

/// Whether evaluation `n` reads the vectors, for the run's switch `at`.
pub(crate) fn capture_due(at: Option<u64>, n: u64, captured: bool) -> bool {
    !captured && at.is_some_and(|at| n >= at)
}

/// The previous evaluation's jitter, as the title gave it.
static JITTER_BEFORE: Mutex<Option<[f32; 2]>> = Mutex::new(None);

/// The title's jitter now; answers the one before it.
pub(crate) fn jitter_before(now: [f32; 2]) -> Option<[f32; 2]> {
    JITTER_BEFORE.lock().unwrap_or_else(|e| e.into_inner()).replace(now)
}

/// A texel not written by the copy: the readback buffer is filled with
/// ones before it, which as halves or floats are not numbers no shader
/// writes as vectors.
const UNTOUCHED: u8 = 0xFF;

/// A half's value (IEEE 754 binary16).
pub(crate) fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exp = i32::from((bits >> 10) & 0x1F);
    let frac = f32::from(bits & 0x3FF);
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 if frac == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        e => sign * (1.0 + frac / 1024.0) * 2f32.powi(e - 15),
    }
}

/// The motion-vector formats read (`DXGI_FORMAT`): the texel's bytes and
/// whether its components are halves; and its name.
pub(crate) fn mv_format(format: i32) -> Option<(usize, bool, &'static str)> {
    Some(match format {
        34 => (4, true, "R16G16_FLOAT"),
        33 => (4, true, "R16G16_TYPELESS, read as halves"),
        16 => (8, false, "R32G32_FLOAT"),
        15 => (8, false, "R32G32_TYPELESS, read as floats"),
        10 => (8, true, "R16G16B16A16_FLOAT"),
        2 => (16, false, "R32G32B32A32_FLOAT"),
        _ => return None,
    })
}

/// Each texel of the `width` by `height` top left of a texture read back
/// in `format` with rows `pitch` bytes apart, as its first two components;
/// None for a texel the copy did not write ([`UNTOUCHED`]).
pub(crate) fn texels(
    bytes: &[u8],
    format: i32,
    [width, height]: [usize; 2],
    pitch: usize,
    mut each: impl FnMut(Option<[f32; 2]>),
) -> Result<&'static str, String> {
    let (size, halves, name) = mv_format(format).ok_or_else(|| {
        format!("format {format} (DLSS takes RG16_FLOAT or RG32_FLOAT, Guide 3.6.1), not read")
    })?;
    if height > 0 && bytes.len() < pitch * (height - 1) + width * size {
        return Err(format!("{} bytes read back, short of {width}x{height} texels", bytes.len()));
    }
    for y in 0..height {
        let row = &bytes[y * pitch..];
        for x in 0..width {
            let t = &row[x * size..(x + 1) * size];
            let used = if halves { 4 } else { 8 };
            if t[..used].iter().all(|&b| b == UNTOUCHED) {
                each(None);
                continue;
            }
            each(Some(if halves {
                [half(u16::from_le_bytes([t[0], t[1]])), half(u16::from_le_bytes([t[2], t[3]]))]
            } else {
                [f32::from_le_bytes([t[0], t[1], t[2], t[3]]), f32::from_le_bytes([t[4], t[5], t[6], t[7]])]
            }));
        }
    }
    Ok(name)
}

/// A texel's vector this near (render pixels) to 0 or to the jitter's
/// change is taken as that.
const NEAR: f32 = 0.05;
/// A vector longer than this (render pixels) is counted as large.
const LARGE: f32 = 64.0;

/// One frame's motion vectors summed up.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MvStats {
    /// The scale DLSS is given, and the jitter's change between the two
    /// frames (the previous one's less this one's) in render pixels.
    pub(crate) scale: [f32; 2],
    pub(crate) delta: Option<[f32; 2]>,
    pub(crate) texels: u64,
    pub(crate) untouched: u64,
    pub(crate) not_numbers: u64,
    pub(crate) min: [f32; 2],
    pub(crate) max: [f32; 2],
    pub(crate) sum: [f64; 2],
    /// Texels near 0, near the jitter's change, near its negation.
    pub(crate) near: [u64; 3],
    pub(crate) large: u64,
}

impl MvStats {
    pub(crate) fn new(scale: [f32; 2], delta: Option<[f32; 2]>) -> MvStats {
        MvStats {
            scale,
            delta,
            texels: 0,
            untouched: 0,
            not_numbers: 0,
            min: [f32::MAX; 2],
            max: [f32::MIN; 2],
            sum: [0.0; 2],
            near: [0; 3],
            large: 0,
        }
    }

    pub(crate) fn add(&mut self, texel: Option<[f32; 2]>) {
        let Some(v) = texel else {
            self.untouched += 1;
            return;
        };
        if !v[0].is_finite() || !v[1].is_finite() {
            self.not_numbers += 1;
            return;
        }
        self.texels += 1;
        for i in 0..2 {
            self.min[i] = self.min[i].min(v[i]);
            self.max[i] = self.max[i].max(v[i]);
            self.sum[i] += f64::from(v[i]);
        }
        let px = [v[0] * self.scale[0], v[1] * self.scale[1]];
        let close = |c: [f32; 2]| (px[0] - c[0]).hypot(px[1] - c[1]) <= NEAR;
        if close([0.0, 0.0]) {
            self.near[0] += 1;
        }
        if let Some(d) = self.delta {
            if close(d) {
                self.near[1] += 1;
            }
            if close([-d[0], -d[1]]) {
                self.near[2] += 1;
            }
        }
        if px[0].hypot(px[1]) > LARGE {
            self.large += 1;
        }
    }

    fn share(&self, n: u64) -> f64 {
        if self.texels == 0 { 0.0 } else { n as f64 / self.texels as f64 }
    }

    /// What the vectors of still pixels say of their jitter, against the
    /// MVJittered flag DLSS is given (`jittered_flag`).
    pub(crate) fn verdict(&self, jittered_flag: bool) -> String {
        let flag = if jittered_flag { "on" } else { "off" };
        let Some(d) = self.delta else {
            return "no jitter of the evaluation before to check against".to_owned();
        };
        if d[0].hypot(d[1]) < 2.0 * NEAR {
            return format!(
                "the jitter barely moved between the two frames ({:.3},{:.3} px): the check cannot tell",
                d[0], d[1]
            );
        }
        let [zero, plus, minus] = [self.share(self.near[0]), self.share(self.near[1]), self.share(self.near[2])];
        let best = zero.max(plus).max(minus);
        if best < 0.5 {
            return format!(
                "no still majority (near 0 {:.1}%, near the jitter's change {:.1}%, near its negation {:.1}%): the \
                 camera or the scene moved; read again standing still",
                zero * 100.0,
                plus * 100.0,
                minus * 100.0
            );
        }
        let (what, wants) = if best == zero {
            ("the vectors of still pixels are 0: they carry no jitter", false)
        } else if best == plus {
            ("the vectors of still pixels are the jitter's change (previous less current): they carry the jitter", true)
        } else {
            ("the vectors of still pixels are the jitter's change negated: they carry the jitter, signed the other way", true)
        };
        let agrees = if wants == jittered_flag { "agrees" } else { "DISAGREES" };
        format!(
            "{what} ({:.1}% of texels); MVJittered is {flag}, which {agrees} (near 0 {:.1}%, near the change {:.1}%, near \
             its negation {:.1}%)",
            best * 100.0,
            zero * 100.0,
            plus * 100.0,
            minus * 100.0
        )
    }

    /// The per-axis line.
    pub(crate) fn describe(&self) -> String {
        if self.texels == 0 {
            return format!(
                "no vector read ({} texels not written by the copy, {} not numbers): the list may not have run",
                self.untouched, self.not_numbers
            );
        }
        let mean = [self.sum[0] / self.texels as f64, self.sum[1] / self.texels as f64];
        let s = self.scale;
        format!(
            "{} texels; x {:.5}..{:.5} mean {:.5} as stored, {:.3}..{:.3} mean {:.3} px; y {:.5}..{:.5} mean {:.5} as \
             stored, {:.3}..{:.3} mean {:.3} px (times the scale passed, {},{}); {} not numbers, {} past {LARGE} px, \
             {} not written by the copy",
            self.texels,
            self.min[0],
            self.max[0],
            mean[0],
            self.min[0] * s[0],
            self.max[0] * s[0],
            mean[0] * f64::from(s[0]),
            self.min[1],
            self.max[1],
            mean[1],
            self.min[1] * s[1],
            self.max[1] * s[1],
            mean[1] * f64::from(s[1]),
            s[0],
            s[1],
            self.not_numbers,
            self.large,
            self.untouched,
        )
    }
}

/// The motion vectors read back for the capture: summed up and said once
/// the list that copied them is reset (after it ran, or without running:
/// then no texel was written, and the line says so).
struct VectorRead {
    buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    render: [u32; 2],
    stats: MvStats,
    jittered_flag: bool,
    evaluation: u64,
}

// SAFETY: a readback buffer of ours that nothing else names, and plain
// values; read once, by whichever thread drops it.
unsafe impl Send for VectorRead {}

impl Drop for VectorRead {
    fn drop(&mut self) {
        let f = self.footprint.Footprint;
        let size = [self.render[0].min(f.Width) as usize, self.render[1].min(f.Height) as usize];
        // SAFETY: a live buffer of ours.
        let len = unsafe { self.buffer.GetDesc() }.Width as usize;
        let mut data = std::ptr::null_mut();
        // SAFETY: a buffer of ours on the readback heap, the list that
        // wrote it no longer running; the slice spans its footprint.
        let mapped = unsafe { self.buffer.Map(0, None, Some(&mut data)) };
        if mapped.is_err() || data.is_null() {
            tracing::warn!("DLSS evidence: the motion vectors read back could not be mapped");
            return;
        }
        // SAFETY: the mapping spans the buffer (`len`, its width).
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
        let stats = &mut self.stats;
        let read = texels(bytes, f.Format.0, size, f.RowPitch as usize, |t| stats.add(t));
        // SAFETY: mapped above.
        unsafe { self.buffer.Unmap(0, None) };
        match read {
            Ok(name) => tracing::info!(
                "DLSS evidence: motion vectors of evaluation {} ({name}, {}x{} of a {}x{} texture): {}; jitter check: {}",
                self.evaluation,
                size[0],
                size[1],
                f.Width,
                f.Height,
                self.stats.describe(),
                self.stats.verdict(self.jittered_flag),
            ),
            Err(why) => tracing::warn!("DLSS evidence: motion vectors of evaluation {}: {why}", self.evaluation),
        }
    }
}

/// Records on `list`, before DLSS reads them and after `crate::dlss`'s
/// `input` brought them up to date, a copy of the title's motion vectors
/// `vectors` into a readback buffer, summed up once the list has run
/// ([`VectorRead`]); then takes them back to the layout DLSS reads them
/// in. `region` is the part of the texture the vectors cover (the render
/// size, or the output size for vectors at display resolution), `scale`
/// the scale DLSS is given, `jitter` the title's jitter at the evaluation
/// before and at this one.
pub(crate) fn capture_vectors(
    list: &crate::host::HostList,
    vectors: crate::object::This,
    region: [u32; 2],
    scale: [f32; 2],
    jitter: (Option<[f32; 2]>, [f32; 2]),
    jittered_flag: bool,
) {
    if CAPTURED.swap(true, Relaxed) {
        return;
    }
    let evaluation = EVALUATIONS.load(Relaxed);
    let (Some(host), Some(texture)) = (crate::host::host(), crate::resource::host_resource(vectors)) else {
        tracing::warn!("DLSS evidence: the motion vectors have no host texture; not read");
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if crate::list::resource_use_needs_direct(list, vectors, COPY_SOURCE)
        || crate::list::resource_use_needs_direct(list, vectors, NON_PIXEL_SHADER_RESOURCE)
    {
        CAPTURED.store(false, Relaxed);
        list.request_direct_retry();
        return;
    }
    crate::list::uses(list, vectors, COPY_SOURCE);
    if list.has_needs_direct_retry() {
        CAPTURED.store(false, Relaxed);
        return;
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    list.flush_barriers();
    list.mark_recorded();
    let made = crate::capture::read_back(&host.device, &list.list, texture);
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
    // Back where `input` left them for DLSS.
    crate::list::uses(list, vectors, NON_PIXEL_SHADER_RESOURCE);
    let Some((buffer, footprint)) = made else {
        tracing::warn!("DLSS evidence: no readback buffer for the motion vectors; not read");
        return;
    };
    // Filled before the list runs: what the copy leaves is seen. The
    // buffer's width, not rows times pitch: its last row is not padded.
    // SAFETY: a live buffer of ours.
    let len = unsafe { buffer.GetDesc() }.Width as usize;
    let mut data = std::ptr::null_mut();
    // SAFETY: our buffer on the readback heap, not yet written by the GPU
    // (the list is still being recorded); the range is its footprint.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
            std::ptr::write_bytes(data.cast::<u8>(), UNTOUCHED, len);
            buffer.Unmap(0, None);
        }
    }
    let (before, now) = jitter;
    let delta = before.map(|b| [b[0] - now[0], b[1] - now[1]]);
    list.hold(Box::new(VectorRead {
        buffer,
        footprint,
        render: region,
        stats: MvStats::new(scale, delta),
        jittered_flag,
        evaluation,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fed() -> Fed {
        Fed {
            render: [1712, 960],
            output: [2560, 1440],
            feature_render: [1712, 960],
            perf_quality: 2,
            preset: 11,
            jitter_factor: [1.0, 1.0],
            phases: 18,
            mv_scale_title: [1712.0, 960.0],
            mv_scale_passed: [1712.0, 960.0],
            flags: 0x4b,
            exposure: Exposure::AutoAsked,
            resets_passed: true,
            reactive: false,
            composition: false,
            sharpen: 0.0,
            mip_bias: Some(-1.58),
        }
    }

    const FRAME: ThisFrame = ThisFrame { jitter_title: [0.25, -0.125], jitter_passed: [0.25, -0.125], pre_exposure: 1.0, reset: false };

    #[test]
    fn the_first_evaluation_says_every_part() {
        let said = line(None, &fed(), &FRAME).unwrap();
        for part in [
            "DLSS evidence: first evaluation",
            "render 1712x960 of a feature made for 1712x960, output 2560x1440",
            "perf quality 2 preset K",
            "x right and y down, the title's times 1,1",
            "18 phases answered (NVIDIA's minimum 8 x 1.495^2 = 17.89)",
            "MV scale passed 1712,960 (the title's 1712,960), MVLowRes on, MVJittered off",
            "exposure: DLSS AutoExposure (the title's FidelityFX context asks for automatic exposure), AutoExposure flag on",
            "DepthInverted on (near 1, far 0)",
            "IsHDR on",
            "the title's resets passed",
            "reactive mask none, transparency and composition mask none",
            "NIS sharpening off",
            "the title's mip bias -1.58 (NVIDIA recommends -1.58 for this ratio)",
            "jitter 0.2500,-0.1250 px passed",
            "pre-exposure 1, reset false",
        ] {
            assert!(said.contains(part), "{part:?} not in {said}");
        }
    }

    #[test]
    fn nothing_changed_says_nothing_and_a_change_is_named() {
        let a = fed();
        assert_eq!(line(Some(&a), &a, &FRAME), None);
        // The per-frame values alone are no change.
        let other = ThisFrame { jitter_title: [-0.4, 0.3], jitter_passed: [-0.4, 0.3], pre_exposure: 2.0, reset: true };
        assert_eq!(line(Some(&a), &a, &other), None);
        let mut b = a;
        b.render = [1280, 720];
        b.exposure = Exposure::Texture;
        let said = line(Some(&a), &b, &FRAME).unwrap();
        assert!(said.starts_with("DLSS evidence: changed (render size, exposure source): "), "{said}");
        let mut c = a;
        c.mv_scale_passed = [-1712.0, 960.0];
        assert_eq!(c.changed(&a), ["MV scale"]);
        let mut d = a;
        d.flags |= MV_JITTERED;
        assert_eq!(d.changed(&a), ["feature flags"]);
    }

    #[test]
    fn a_value_that_is_not_a_number_is_no_change() {
        // Read raw from title memory: NaN never equals itself.
        let mut a = fed();
        a.mip_bias = Some(f32::NAN);
        a.sharpen = f32::NAN;
        assert_eq!(line(Some(&a), &a, &FRAME), None);
        let mut b = a;
        b.mip_bias = Some(-1.0);
        assert_eq!(b.changed(&a), ["mip bias"]);
    }

    #[test]
    fn changes_past_the_budget_are_said_spaced_out_and_counted() {
        let mut b = Budget::new();
        for n in 0..CHANGE_LINES {
            assert_eq!(b.take(n, true), Some(0), "{n}");
        }
        // A render size that moves every frame: the rest wait their turn.
        for n in CHANGE_LINES..CHANGE_LINES + 10 {
            assert_eq!(b.take(n, true), None);
        }
        let next = CHANGE_LINES - 1 + SPACING;
        assert_eq!(b.take(next - 1, true), None);
        assert_eq!(b.take(next, true), Some(11), "said, with the 11 not said before it");
        // Changes that stop: the state they left is said once, later.
        assert_eq!(b.take(next + 1, true), None);
        assert_eq!(b.take(next + 2, false), None);
        assert_eq!(b.take(next + SPACING, false), Some(1));
        assert_eq!(b.take(next + 3 * SPACING, false), None, "nothing left to say");
        let settled = settled_line(&fed(), &FRAME, 1);
        assert!(settled.starts_with("DLSS evidence: now, after 1 change not said: render 1712x960"), "{settled}");
    }

    #[test]
    fn the_first_resets_are_said_then_counted() {
        for k in 1..=RESET_LINES {
            let said = reset_line(k, 100 + k).unwrap();
            assert_eq!(said, format!("DLSS evidence: the title asked a history reset at evaluation {}, its reset {k}", 100 + k));
        }
        assert!(reset_line(RESET_LINES + 1, 999).unwrap().contains("counted only"));
        assert_eq!(reset_line(RESET_LINES + 2, 1000), None);
    }

    #[test]
    fn the_exposure_source_is_the_choice_dlss_makes() {
        // Every case against `crate::dlss::wants_auto_exposure`.
        for ffx_auto in [false, true] {
            for texture in [false, true] {
                for forced in [None, Some(false), Some(true)] {
                    let feed = crate::dlss::Feed { auto_exposure: forced, ..crate::dlss::Feed::DOCUMENTED };
                    let ffx = if ffx_auto { 1 << 5 } else { 0 };
                    assert_eq!(
                        Exposure::of(ffx_auto, texture, forced).auto(),
                        crate::dlss::wants_auto_exposure(ffx, texture, &feed),
                        "{ffx_auto} {texture} {forced:?}"
                    );
                }
            }
        }
        assert_eq!(Exposure::of(true, true, None), Exposure::AutoAsked);
        assert_eq!(Exposure::of(false, false, None), Exposure::AutoNoTexture);
        assert_eq!(Exposure::of(false, true, None), Exposure::Texture);
        assert_eq!(Exposure::of(true, false, Some(false)), Exposure::NoneForced);
    }

    #[test]
    fn the_recommended_mip_bias_is_nvidias() {
        // Guide 3.5: Performance (ratio 0.5) is -2.0.
        assert!((crate::sampler::recommended_mip_bias(1280.0 / 2560.0) + 2.0).abs() < 1e-6);
        assert!((crate::sampler::recommended_mip_bias(1712.0 / 2560.0) + 1.5807).abs() < 1e-3);
        assert!((crate::sampler::recommended_mip_bias(2560.0 / 2560.0) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_passed_jitter_is_related_to_the_answer() {
        let a = [0.25, -0.1667];
        assert_eq!(relate([0.25, -0.1667], a), Relation::Same);
        assert_eq!(relate([-0.25, 0.1667], a), Relation::Negated);
        assert_eq!(relate([-0.25, -0.1667], a), Relation::NegatedX);
        assert_eq!(relate([0.25, 0.1667], a), Relation::NegatedY);
        assert_eq!(relate([-0.1667, 0.25], a), Relation::Swapped);
        assert_eq!(relate([0.125, -0.0833], a), Relation::Other, "halved");
        // An axis at 0, or both of one size: the answer cannot tell.
        assert_eq!(relate([0.0, 0.0], [0.0, -0.1667]), Relation::Undecided);
        assert_eq!(relate([0.25, 0.25], [0.25, -0.25]), Relation::Undecided);
    }

    #[test]
    fn the_tally_counts_and_checks_the_range() {
        let mut t = JitterTally::new();
        t.add([0.25, -0.1667], Some([0.25, -0.1667]));
        t.add([-0.25, 0.1667], Some([0.25, -0.1667]));
        t.add([0.1, 0.2], None);
        assert_eq!(t.seen, 3);
        assert_eq!(t.by[0], 1);
        assert_eq!(t.by[1], 1);
        assert_eq!(t.unanswered, 1);
        assert!(t.in_range());
        let said = t.describe();
        assert!(said.contains("over 3 evaluations: 1 the same, 1 negated; 1 with no answer"), "{said}");
        assert!(said.contains("all inside"), "{said}");
        t.add([0.75, 0.0], None);
        assert!(!t.in_range());
        assert!(t.describe().contains("NOT all inside"));
    }

    #[test]
    fn the_capture_switch() {
        assert_eq!(capture_at(None), Ok(None));
        assert_eq!(capture_at(Some("off")), Ok(None));
        assert_eq!(capture_at(Some("")), Ok(None));
        assert_eq!(capture_at(Some("0")), Ok(None));
        assert_eq!(capture_at(Some("on")), Ok(Some(600)));
        assert_eq!(capture_at(Some(" 1200 ")), Ok(Some(1200)));
        assert_eq!(capture_at(Some("1")), Ok(Some(1)));
        assert!(capture_at(Some("soon")).unwrap_err().starts_with("LARP_DLSS_CAPTURE_MV="));
    }

    #[test]
    fn the_capture_waits_for_a_dispatch_that_records_it() {
        assert!(!capture_due(None, 600, false));
        assert!(!capture_due(Some(600), 599, false));
        assert!(capture_due(Some(600), 600, false));
        // The 600th recorded nothing: the next one reads them.
        assert!(capture_due(Some(600), 601, false));
        assert!(!capture_due(Some(600), 602, true));
    }

    #[test]
    fn halves_decode() {
        assert_eq!(half(0x0000), 0.0);
        assert_eq!(half(0x3C00), 1.0);
        assert_eq!(half(0xC000), -2.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0x7BFF), 65504.0);
        assert_eq!(half(0x0001), 2f32.powi(-24));
        assert_eq!(half(0x7C00), f32::INFINITY);
        assert!(half(0x7E00).is_nan());
        assert!((half(0x2E66) - 0.1).abs() < 1e-4);
    }

    fn rg16(v: &[[f32; 2]]) -> Vec<u8> {
        // Exact halves only (the values below are).
        let to = |f: f32| -> u16 {
            if f == 0.0 {
                return 0;
            }
            let (sign, f) = if f < 0.0 { (0x8000u16, -f) } else { (0, f) };
            let e = f.log2().floor() as i32;
            let frac = ((f / 2f32.powi(e) - 1.0) * 1024.0).round() as u16;
            sign | (((e + 15) as u16) << 10) | frac
        };
        v.iter().flat_map(|p| [to(p[0]).to_le_bytes(), to(p[1]).to_le_bytes()].concat()).collect()
    }

    #[test]
    fn texels_are_read_by_row_and_format() {
        // Two rows of 2 texels, rows 12 bytes apart (4 bytes of padding);
        // only the top left 2x2 of a wider texture is read.
        let mut bytes = rg16(&[[0.5, -1.0], [0.25, 2.0]]);
        bytes.extend([0xAA; 4]);
        bytes.extend(rg16(&[[-0.5, 0.0], [1.0, 1.0]]));
        bytes.extend([0xFF; 4]);
        let mut seen = Vec::new();
        let name = texels(&bytes, 34, [2, 2], 12, |t| seen.push(t)).unwrap();
        assert_eq!(name, "R16G16_FLOAT");
        assert_eq!(seen, [Some([0.5, -1.0]), Some([0.25, 2.0]), Some([-0.5, 0.0]), Some([1.0, 1.0])]);
        // A texel the copy left as it was filled.
        let mut seen = Vec::new();
        texels(&[0xFF; 8], 16, [1, 1], 8, |t| seen.push(t)).unwrap();
        assert_eq!(seen, [None]);
        // Floats.
        let mut f = 0.75f32.to_le_bytes().to_vec();
        f.extend((-3.5f32).to_le_bytes());
        let mut seen = Vec::new();
        assert_eq!(texels(&f, 16, [1, 1], 8, |t| seen.push(t)).unwrap(), "R32G32_FLOAT");
        assert_eq!(seen, [Some([0.75, -3.5])]);
        // A format DLSS does not take is not read; nor too few bytes.
        assert!(texels(&f, 28, [1, 1], 8, |_| {}).unwrap_err().contains("format 28"));
        assert!(texels(&f, 34, [3, 1], 12, |_| {}).unwrap_err().contains("short"));
    }

    #[test]
    fn still_vectors_without_jitter_agree_with_mvjittered_off() {
        // UV-space vectors, scaled by the render size; the jitter moved
        // from (0.25, -0.1667) to (-0.25, 0.1667).
        let delta = Some([0.5, -0.3333]);
        let mut s = MvStats::new([1712.0, 960.0], delta);
        for _ in 0..90 {
            s.add(Some([0.0, 0.0]));
        }
        for _ in 0..10 {
            s.add(Some([10.0 / 1712.0, 0.0]));
        }
        s.add(None);
        s.add(Some([f32::NAN, 0.0]));
        assert_eq!((s.texels, s.untouched, s.not_numbers), (100, 1, 1));
        assert_eq!(s.near, [90, 0, 0]);
        let v = s.verdict(false);
        assert!(v.starts_with("the vectors of still pixels are 0: they carry no jitter (90.0% of texels)"), "{v}");
        assert!(v.contains("MVJittered is off, which agrees"), "{v}");
        assert!(s.verdict(true).contains("DISAGREES"));
        let d = s.describe();
        assert!(d.contains("100 texels; x 0.00000..0.00584 mean 0.00058 as stored, 0.000..10.000 mean 1.000 px"), "{d}");
        assert!(d.contains("1 not numbers, 0 past 64 px, 1 not written by the copy"), "{d}");
    }

    #[test]
    fn still_vectors_with_the_jitter_disagree_with_mvjittered_off() {
        let delta = [0.5, -0.3333];
        let mut s = MvStats::new([1.0, 1.0], Some(delta));
        for _ in 0..80 {
            s.add(Some(delta));
        }
        for _ in 0..20 {
            s.add(Some([3.0, 3.0]));
        }
        let v = s.verdict(false);
        assert!(v.starts_with("the vectors of still pixels are the jitter's change (previous less current)"), "{v}");
        assert!(v.contains("which DISAGREES"), "{v}");
        let mut n = MvStats::new([1.0, 1.0], Some(delta));
        for _ in 0..80 {
            n.add(Some([-delta[0], -delta[1]]));
        }
        assert!(n.verdict(true).contains("signed the other way"));
        assert!(n.verdict(true).contains("which agrees"));
    }

    #[test]
    fn a_moving_frame_or_a_still_jitter_cannot_tell() {
        let mut s = MvStats::new([1.0, 1.0], Some([0.5, -0.3333]));
        for i in 0..100 {
            s.add(Some([i as f32, 1.0]));
        }
        assert!(s.verdict(false).starts_with("no still majority"));
        let still = MvStats::new([1.0, 1.0], Some([0.01, 0.0]));
        assert!(still.verdict(false).contains("cannot tell"));
        assert!(MvStats::new([1.0, 1.0], None).verdict(false).starts_with("no jitter of the evaluation before"));
        assert!(MvStats::new([1.0, 1.0], None).describe().contains("the list may not have run"));
    }
}
