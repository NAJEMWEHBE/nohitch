//! Test switches and checks for stair-stepped edges on lit surfaces, seen
//! with DLSS and with FSR answering the title's upscaler alike. The cause
//! is then in what the two share: before the upscaler (the title's scene,
//! the samplers it reads its lighting through, the jitter it renders with)
//! or after it (showing the picture in the window).
//!
//! Each switch is off unless its variable is set, is read once, and says
//! in the log, once, the first time it changes something. None changes
//! what the layer does by default: they are for A/B runs, listed for the
//! player in `larp_game::settings::EDGE_SWITCHES`.
//!
//! - `LARP_EDGE_LINEAR=null|all`: samplers with a point minification or
//!   magnification filter get a linear one; the mip filter, a comparison
//!   or reduction, and anisotropic filtering stay. `null`: only the sampler
//!   the layer puts in sampler slots the title gave nothing (a point
//!   sampler, `crate::descriptor::host` `null_sampler`). `all`: that one,
//!   every sampler the title makes, and every sampler a translated program
//!   carries in its code. A lighting or shadow term made at a part of the
//!   render size and read through a point sampler over the whole picture
//!   shows as steps along lit edges, whatever upscales the picture later.
//! - `LARP_EDGE_SCALING=none`: the swap chain shows its buffers unscaled
//!   from the window's top left (`DXGI_SCALING_NONE`) instead of stretched
//!   to the window (`DXGI_SCALING_STRETCH`, DXGI's default). If DXGI
//!   refuses a swap chain without scaling, it is asked for with the
//!   stretch; once that is made, it is said once and the stretch is kept
//!   for the rest of the run. If the stretch is refused too, that is said
//!   once and the next swap chain asks without scaling again.
//! - `LARP_EDGE_DPI_AWARE=on`: the process declares itself per-monitor DPI
//!   aware at its start (`DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`),
//!   before the title makes its window. A process that declares nothing
//!   (this one: no manifest says otherwise) is shown by Windows scaled by
//!   the monitor's scale setting (above 100%, its window's pixels are
//!   stretched).
//!
//! The checks, always on, only log:
//! - the title's jitter as the upscaler is handed it (`crate::dlss`
//!   `dispatch`, for DLSS and FSR alike): one value for [`SAME`] dispatches
//!   in a row, or a spread under [`NARROW`] pixels on an axis across
//!   [`WINDOW`] dispatches, is said; said again only after a whole
//!   [`WINDOW`] of moving jitter, one that changed at at least half of the
//!   window's dispatches, not one jump between two still values (a loading
//!   screen's still jitter does not use the warning up), at most
//!   [`JITTER_SAID`] times. A temporal upscaler given no
//!   moving jitter has nothing to smooth an edge with: the edge keeps the
//!   steps of the render size, stretched to the output size.
//! - the window against the swap chain's buffers ([`present`]): when the
//!   client area in the monitor's pixels is not the buffers' size, or the
//!   process is DPI unaware on a monitor above 96 DPI, Windows scales the
//!   picture to show it. Said at each change, at most [`SAID`] times.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_FILTER, D3D12_SAMPLER_DESC};
use windows::Win32::Graphics::Dxgi::{DXGI_SCALING, DXGI_SCALING_NONE, DXGI_SCALING_STRETCH};

/// The variables the switches are read from, in the order they are listed
/// to the player.
pub const VARIABLES: [&str; 3] = ["LARP_EDGE_LINEAR", "LARP_EDGE_SCALING", "LARP_EDGE_DPI_AWARE"];

/// Which samplers `LARP_EDGE_LINEAR` makes linear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linear {
    /// None (the default).
    Off,
    /// Only the layer's sampler for slots the title gave nothing.
    Null,
    /// Every sampler.
    All,
}

/// The switches as set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches {
    pub linear: Linear,
    /// The swap chain shows its buffers unscaled (`LARP_EDGE_SCALING=none`).
    pub unscaled: bool,
    /// The process declares itself DPI aware (`LARP_EDGE_DPI_AWARE=on`).
    pub dpi_aware: bool,
}

impl Switches {
    /// Every switch off: what the layer does by default.
    pub const OFF: Switches = Switches { linear: Linear::Off, unscaled: false, dpi_aware: false };
}

/// `on`, `1`, `true`, `yes` and `off`, `0`, `false`, `no` or nothing, case
/// and spaces ignored.
fn on_off(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(true),
        "off" | "0" | "false" | "no" | "" => Some(false),
        _ => None,
    }
}

/// `LARP_EDGE_LINEAR`: unset or off is [`Linear::Off`]; `null`; `all` (or
/// on). Anything else is refused, with the text to log.
pub fn parse_linear(value: Option<&str>) -> Result<Linear, String> {
    let Some(value) = value else { return Ok(Linear::Off) };
    match value.trim().to_ascii_lowercase().as_str() {
        "null" => Ok(Linear::Null),
        "all" => Ok(Linear::All),
        other => match on_off(other) {
            Some(true) => Ok(Linear::All),
            Some(false) => Ok(Linear::Off),
            None => Err(format!("LARP_EDGE_LINEAR={value} is not null, all or off")),
        },
    }
}

/// `LARP_EDGE_SCALING`: `none` shows the buffers unscaled (true); unset,
/// `stretch` or off keeps DXGI's stretch. Anything else is refused.
pub fn parse_scaling(value: Option<&str>) -> Result<bool, String> {
    let Some(value) = value else { return Ok(false) };
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(true),
        "stretch" => Ok(false),
        other => match on_off(other) {
            Some(false) => Ok(false),
            _ => Err(format!("LARP_EDGE_SCALING={value} is not none or stretch")),
        },
    }
}

/// A switch that is on or off (`name` for the refusal's text).
pub fn parse_on(name: &str, value: Option<&str>) -> Result<bool, String> {
    let Some(value) = value else { return Ok(false) };
    on_off(value).ok_or_else(|| format!("{name}={value} is not on or off"))
}

/// The switches from the variables' values (`get` gives a variable's
/// value, `None` when unset), and the texts of the values refused (each of
/// those switches stays off).
pub fn read_switches(get: impl Fn(&str) -> Option<String>) -> (Switches, Vec<String>) {
    let mut refused = Vec::new();
    let linear = parse_linear(get(VARIABLES[0]).as_deref()).unwrap_or_else(|e| {
        refused.push(e);
        Linear::Off
    });
    let unscaled = parse_scaling(get(VARIABLES[1]).as_deref()).unwrap_or_else(|e| {
        refused.push(e);
        false
    });
    let dpi_aware = parse_on(VARIABLES[2], get(VARIABLES[2]).as_deref()).unwrap_or_else(|e| {
        refused.push(e);
        false
    });
    (Switches { linear, unscaled, dpi_aware }, refused)
}

/// The switches of this run, read from the environment once; the first
/// read logs the ones set and the values refused.
pub fn switches() -> Switches {
    static SWITCHES: OnceLock<Switches> = OnceLock::new();
    *SWITCHES.get_or_init(|| {
        let (switches, refused) = read_switches(|name| std::env::var(name).ok());
        for text in &refused {
            tracing::warn!(refused = %text, "edges: a test switch's value was not understood; that switch stays off");
        }
        if switches != Switches::OFF {
            tracing::info!(
                linear = ?switches.linear,
                unscaled = switches.unscaled,
                dpi_aware = switches.dpi_aware,
                "edges: test switches set (LARP_EDGE_LINEAR, LARP_EDGE_SCALING, LARP_EDGE_DPI_AWARE)"
            );
        }
        switches
    })
}

/// `D3D12_ANISOTROPIC_FILTERING_BIT`.
const ANISOTROPIC: u32 = 0x40;
/// A linear minification (bits 4-5) and magnification (bits 2-3) filter in
/// a `D3D12_FILTER` (`D3D12_ENCODE_BASIC_FILTER`: the mip filter is bits
/// 0-1, the reduction bits 7-8).
const LINEAR_MIN_MAG: u32 = 0x14;

/// `filter` (a `D3D12_FILTER`) with linear minification and magnification:
/// its mip filter and reduction (comparison, minimum, maximum) kept; an
/// anisotropic filter as it is.
pub const fn linear_filter(filter: u32) -> u32 {
    if filter & ANISOTROPIC != 0 { filter } else { filter | LINEAR_MIN_MAG }
}

/// The filter a sampler gets under `linear`: `null_slot` for the layer's
/// sampler of slots the title gave nothing.
pub const fn filter_for(linear: Linear, null_slot: bool, filter: u32) -> u32 {
    match (linear, null_slot) {
        (Linear::All, _) | (Linear::Null, true) => linear_filter(filter),
        _ => filter,
    }
}

/// Says once per kind of sampler that the switch changed one.
fn said_linear(before: u32, after: u32, what: &'static str, said: &AtomicBool) -> u32 {
    if before != after && !said.swap(true, Relaxed) {
        tracing::info!(
            what,
            before = format_args!("{before:#x}"),
            after = format_args!("{after:#x}"),
            "edges: LARP_EDGE_LINEAR made a point sampler linear (said once for each kind)"
        );
    }
    after
}

/// A sampler the title made (`CreateSampler`, `CreateSamplerX`), as the
/// host gets it.
pub(crate) fn title_sampler(desc: &mut D3D12_SAMPLER_DESC) {
    static SAID: AtomicBool = AtomicBool::new(false);
    let before = desc.Filter.0 as u32;
    let after = filter_for(switches().linear, false, before);
    desc.Filter = D3D12_FILTER(said_linear(before, after, "a sampler the title made", &SAID) as i32);
}

/// The filter of the layer's sampler for slots the title gave nothing
/// (point, unless the switch says otherwise).
pub(crate) fn null_filter(point: D3D12_FILTER) -> D3D12_FILTER {
    static SAID: AtomicBool = AtomicBool::new(false);
    let before = point.0 as u32;
    let after = filter_for(switches().linear, true, before);
    D3D12_FILTER(said_linear(before, after, "the sampler of empty sampler slots", &SAID) as i32)
}

/// The filter of a sampler a translated program carries in its code (a
/// static sampler of its root signature).
pub(crate) fn code_filter(filter: u32) -> u32 {
    static SAID: AtomicBool = AtomicBool::new(false);
    let after = filter_for(switches().linear, false, filter);
    said_linear(filter, after, "a sampler in a translated program's code", &SAID)
}

/// The scalings a swap chain is made with, tried in order: DXGI's stretch;
/// under `LARP_EDGE_SCALING=none` (`unscaled`), none first, then the
/// stretch if DXGI refuses none, and the stretch alone once it has
/// (`refused`).
pub fn scalings_for(unscaled: bool, refused: bool) -> &'static [DXGI_SCALING] {
    if unscaled && !refused { &[DXGI_SCALING_NONE, DXGI_SCALING_STRETCH] } else { &[DXGI_SCALING_STRETCH] }
}

/// What the scaling switch has to say once a swap chain was asked for
/// ([`fallback`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Nothing: the switch is off or already gave way to the stretch.
    Quiet,
    /// Made without scaling, as the switch asks.
    Unscaled,
    /// DXGI refused it without scaling and made it with the stretch.
    StretchInstead,
    /// DXGI refused it without scaling and with the stretch.
    BothRefused,
}

/// What there is to say after asking for a swap chain with the scalings
/// `tried` ([`scalings_for`]): whether one was `made`, after how many
/// `refusals`. Only a swap chain made with the stretch after none was
/// refused shows DXGI refuses none; when every scaling is refused, the
/// fault is not the scaling's.
pub fn fallback(tried: &[DXGI_SCALING], made: bool, refusals: usize) -> Fallback {
    if tried.first() != Some(&DXGI_SCALING_NONE) {
        return Fallback::Quiet;
    }
    match (made, refusals) {
        (true, 0) => Fallback::Unscaled,
        (true, _) => Fallback::StretchInstead,
        (false, _) => Fallback::BothRefused,
    }
}

/// Asks `make` for a swap chain with each of `tried` in order until one is
/// made: that one, if any, and the refusals before it, in order.
pub fn made_with<T, E>(tried: &[DXGI_SCALING], mut make: impl FnMut(DXGI_SCALING) -> Result<T, E>) -> (Option<T>, Vec<E>) {
    let mut refused = Vec::new();
    for &scaling in tried {
        match make(scaling) {
            Ok(made) => return (Some(made), refused),
            Err(e) => refused.push(e),
        }
    }
    (None, refused)
}

/// DXGI refused a swap chain without scaling and made it with the stretch
/// in this run ([`make_swap_chain`]): none is not asked again.
#[allow(dead_code)] // Superseded by crate::display::make_swap_chain; kept for edges::tests.
static NONE_REFUSED: AtomicBool = AtomicBool::new(false);

/// Makes the swap chain (`make` with a scaling) with the scalings of this
/// run ([`scalings_for`], [`made_with`]), and says what came of the
/// scaling switch only once the outcome is known ([`fallback`]). The
/// error, when none was made, is the last refusal.
#[allow(dead_code)] // Superseded by crate::display::make_swap_chain; kept for edges::tests.
pub(crate) fn make_swap_chain<T>(make: impl FnMut(DXGI_SCALING) -> windows::core::Result<T>) -> windows::core::Result<T> {
    static BOTH_SAID: AtomicBool = AtomicBool::new(false);
    let tried = scalings_for(switches().unscaled, NONE_REFUSED.load(Relaxed));
    let (made, mut refused) = made_with(tried, make);
    match fallback(tried, made.is_some(), refused.len()) {
        Fallback::Quiet => {}
        Fallback::Unscaled => {
            tracing::info!("edges: LARP_EDGE_SCALING=none: the swap chain shows its buffers unscaled from the window's top left");
        }
        Fallback::StretchInstead => {
            if !NONE_REFUSED.swap(true, Relaxed) {
                tracing::warn!(
                    error = %refused[0],
                    "edges: LARP_EDGE_SCALING=none: DXGI refused a swap chain without scaling; made with the stretch \
                     instead, kept for the rest of the run (said once)"
                );
            }
        }
        Fallback::BothRefused => {
            if !BOTH_SAID.swap(true, Relaxed) {
                tracing::warn!(
                    unscaled = %refused[0],
                    stretched = %refused[refused.len() - 1],
                    "edges: LARP_EDGE_SCALING=none: DXGI refused the swap chain without scaling and with the stretch; \
                     no swap chain was made, and the next one asks without scaling again (said once)"
                );
            }
        }
    }
    match made {
        Some(made) => Ok(made),
        None => Err(refused.pop().unwrap_or_else(windows::core::Error::empty)),
    }
}

/// At the start, before the title makes its window: under
/// `LARP_EDGE_DPI_AWARE=on`, the process declares itself per-monitor DPI
/// aware. Says whether Windows took it (it refuses once the process has a
/// window or has declared already).
pub fn at_start() {
    if !switches().dpi_aware {
        return;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(context: isize) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR_V2: isize = -4;
    // SAFETY: a plain process setting, with a constant Windows defines.
    let taken = unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_V2) } != 0;
    tracing::info!(taken, "edges: LARP_EDGE_DPI_AWARE=on: the process declares itself per-monitor DPI aware");
}

/// Dispatches in a row with one jitter that are said.
pub const SAME: u32 = 30;
/// Dispatches over which the jitter's spread is measured.
pub const WINDOW: u32 = 64;
/// A spread, in render pixels, below which the jitter is said too narrow
/// (FidelityFX's and DLSS's Halton jitter spans nearly a whole pixel on each
/// axis within its phase count, at most 72 dispatches at Ultra Performance
/// and 18 at Quality).
pub const NARROW: f32 = 0.1;

/// What the jitter watch found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Jitter {
    /// This jitter, [`SAME`] dispatches in a row.
    Same([f32; 2]),
    /// The spread on x and y across [`WINDOW`] dispatches, one under
    /// [`NARROW`].
    Narrow([f32; 2]),
}

/// The most jitter findings said in a run ([`jitter`]).
pub const JITTER_SAID: u32 = 8;

/// The title's jitter across its upscaler dispatches. After a finding it
/// finds nothing more until a whole [`WINDOW`] of dispatches has a jitter
/// that moves: one that changed at at least half of the window's
/// dispatches (a title may hand one frame's jitter to two) and spread at
/// least [`NARROW`] on both axes. A single jump from one still jitter to
/// another is not moving. Then it watches again.
#[derive(Debug, Clone)]
pub struct JitterWatch {
    last: Option<[u32; 2]>,
    same: u32,
    seen: u32,
    /// Dispatches in the current window whose jitter is not the one before.
    changed: u32,
    /// Least and most x, least and most y in the current window.
    range: [f32; 4],
    /// A finding was made, and the jitter has not been seen moving since.
    found: bool,
}

impl Default for JitterWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterWatch {
    const EMPTY: [f32; 4] = [f32::MAX, f32::MIN, f32::MAX, f32::MIN];

    pub const fn new() -> Self {
        JitterWatch { last: None, same: 0, seen: 0, changed: 0, range: Self::EMPTY, found: false }
    }

    /// Takes a dispatch's jitter (x, y in render pixels); a finding at the
    /// dispatch that makes it, then none until the jitter was seen moving.
    pub fn see(&mut self, jitter: [f32; 2]) -> Option<Jitter> {
        let bits = jitter.map(f32::to_bits);
        if self.last == Some(bits) {
            self.same = self.same.saturating_add(1);
        } else {
            self.last = Some(bits);
            self.same = 1;
            self.changed += 1;
        }
        let [x, y] = jitter;
        let r = self.range;
        self.range = [r[0].min(x), r[1].max(x), r[2].min(y), r[3].max(y)];
        self.seen += 1;
        if self.same >= SAME {
            if self.found {
                return None;
            }
            self.found = true;
            return Some(Jitter::Same(jitter));
        }
        if self.seen >= WINDOW {
            let r = self.range;
            let spread = [r[1] - r[0], r[3] - r[2]];
            let changed = self.changed;
            self.seen = 0;
            self.changed = 0;
            self.range = Self::EMPTY;
            if spread[0] < NARROW || spread[1] < NARROW {
                if self.found {
                    return None;
                }
                self.found = true;
                return Some(Jitter::Narrow(spread));
            }
            // A whole window of moving jitter (not one jump between two
            // still ones): watched again.
            if changed * 2 >= WINDOW {
                self.found = false;
            }
        }
        None
    }
}

/// An upscaler dispatch's jitter, as the title hands it (`crate::dlss`
/// `dispatch`, DLSS or FSR alike).
pub(crate) fn jitter(jitter: [f32; 2], fsr: bool) {
    static WATCH: Mutex<JitterWatch> = Mutex::new(JitterWatch::new());
    static TOLD: AtomicU32 = AtomicU32::new(0);
    let found = WATCH.lock().unwrap_or_else(|e| e.into_inner()).see(jitter);
    if found.is_none() || TOLD.fetch_add(1, Relaxed) >= JITTER_SAID {
        return;
    }
    let upscaler = if fsr { "FSR" } else { "DLSS" };
    match found {
        Some(Jitter::Same(j)) => tracing::warn!(
            upscaler,
            x = j[0],
            y = j[1],
            dispatches = SAME,
            "edges: the title's jitter stayed the same across its upscaler dispatches; a temporal upscaler without \
             moving jitter leaves edges stepped as rendered (said again only after the jitter moved; a paused \
             picture or a loading screen also does this, so look \
             at what the game showed then; the title's own TAA setting may turn its jitter off)"
        ),
        Some(Jitter::Narrow(s)) => tracing::warn!(
            upscaler,
            spread_x = s[0],
            spread_y = s[1],
            dispatches = WINDOW,
            "edges: the title's jitter spans less than a tenth of a pixel on an axis; a temporal upscaler expects \
             nearly a whole pixel (said again only after the jitter moved)"
        ),
        None => {}
    }
}

/// What the window shows of the swap chain's buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// The buffers' size.
    pub buffers: (u32, u32),
    /// The window's client area, in the monitor's pixels.
    pub client: (u32, u32),
    /// The monitor's DPI (96 at 100%).
    pub dpi: u32,
    /// The process's DPI awareness (`DPI_AWARENESS`): 0 unaware, 1 system
    /// aware, 2 per-monitor aware, -1 not known.
    pub awareness: i32,
}

impl Shown {
    /// Whether Windows scales the picture to show it: buffers of another
    /// size than the client area are stretched to it, and an unaware
    /// process's window is stretched by the monitor's scale.
    pub fn scaled(&self) -> bool {
        self.buffers != self.client || (self.awareness == 0 && self.dpi != 96)
    }
}

/// The most changes of [`Shown`] said.
pub const SAID: u32 = 8;

/// After a present: at most every two seconds, what the window shows of
/// buffers of `buffers` size, said when it changed.
pub(crate) fn present(buffers: (u32, u32)) {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static LAST: Mutex<Option<Shown>> = Mutex::new(None);
    static TOLD: AtomicU32 = AtomicU32::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    if now < NEXT.load(Relaxed) {
        return;
    }
    NEXT.store(now + 2000, Relaxed);
    let Some(shown) = crate::host::shown_facts(buffers) else { return };
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(shown) {
            return;
        }
        *last = Some(shown);
    }
    if TOLD.fetch_add(1, Relaxed) >= SAID {
        return;
    }
    let buffers = format!("{}x{}", shown.buffers.0, shown.buffers.1);
    let client = format!("{}x{}", shown.client.0, shown.client.1);
    if shown.scaled() {
        tracing::warn!(
            %buffers,
            %client,
            dpi = shown.dpi,
            awareness = shown.awareness,
            "edges: Windows scales the picture to show it (the window's client area, in the monitor's pixels, is not \
             the buffers' size, or a DPI-unaware process is on a monitor above 96 DPI); try LARP_EDGE_DPI_AWARE=on \
             or LARP_EDGE_SCALING=none"
        );
    } else {
        tracing::info!(%buffers, %client, dpi = shown.dpi, awareness = shown.awareness, "edges: the window shows the picture pixel for pixel");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_switches_are_off() {
        let (s, refused) = read_switches(|_| None);
        assert_eq!(s, Switches::OFF);
        assert!(refused.is_empty());
    }

    #[test]
    fn switches_read_their_own_variables() {
        let (s, refused) = read_switches(|name| match name {
            "LARP_EDGE_LINEAR" => Some("all".into()),
            "LARP_EDGE_SCALING" => Some("none".into()),
            "LARP_EDGE_DPI_AWARE" => Some("on".into()),
            _ => None,
        });
        assert_eq!(s, Switches { linear: Linear::All, unscaled: true, dpi_aware: true });
        assert!(refused.is_empty());
    }

    #[test]
    fn values_are_read_without_case_or_spaces() {
        assert_eq!(parse_linear(Some(" Null ")), Ok(Linear::Null));
        assert_eq!(parse_linear(Some("ALL")), Ok(Linear::All));
        assert_eq!(parse_linear(Some("on")), Ok(Linear::All));
        assert_eq!(parse_linear(Some("off")), Ok(Linear::Off));
        assert_eq!(parse_scaling(Some("None")), Ok(true));
        assert_eq!(parse_scaling(Some("stretch")), Ok(false));
        assert_eq!(parse_on("X", Some("1")), Ok(true));
        assert_eq!(parse_on("X", Some("false")), Ok(false));
    }

    #[test]
    fn a_value_not_understood_is_refused_and_that_switch_stays_off() {
        let (s, refused) = read_switches(|name| match name {
            "LARP_EDGE_LINEAR" => Some("bilinear".into()),
            "LARP_EDGE_SCALING" => Some("fit".into()),
            "LARP_EDGE_DPI_AWARE" => Some("maybe".into()),
            _ => None,
        });
        assert_eq!(s, Switches::OFF);
        assert_eq!(refused.len(), 3);
        assert!(refused[0].contains("LARP_EDGE_LINEAR=bilinear"));
    }

    #[test]
    fn point_filters_become_linear_and_keep_mip_and_reduction() {
        // D3D12_FILTER_MIN_MAG_MIP_POINT -> MIN_MAG_LINEAR_MIP_POINT.
        assert_eq!(linear_filter(0x00), 0x14);
        // MIN_MAG_POINT_MIP_LINEAR -> MIN_MAG_MIP_LINEAR.
        assert_eq!(linear_filter(0x01), 0x15);
        // MIN_POINT_MAG_LINEAR_MIP_POINT -> MIN_MAG_LINEAR_MIP_POINT.
        assert_eq!(linear_filter(0x04), 0x14);
        // COMPARISON_MIN_MAG_MIP_POINT -> COMPARISON_MIN_MAG_LINEAR_MIP_POINT.
        assert_eq!(linear_filter(0x80), 0x94);
        // MAXIMUM_MIN_MAG_MIP_POINT -> MAXIMUM_MIN_MAG_LINEAR_MIP_POINT.
        assert_eq!(linear_filter(0x180), 0x194);
    }

    #[test]
    fn linear_and_anisotropic_filters_stay() {
        assert_eq!(linear_filter(0x15), 0x15);
        assert_eq!(linear_filter(0x55), 0x55);
        assert_eq!(linear_filter(0xD5), 0xD5);
        // MIN_MAG_ANISOTROPIC_MIP_POINT.
        assert_eq!(linear_filter(0x54), 0x54);
    }

    #[test]
    fn null_changes_only_the_empty_slot_sampler() {
        assert_eq!(filter_for(Linear::Off, true, 0), 0);
        assert_eq!(filter_for(Linear::Null, true, 0), 0x14);
        assert_eq!(filter_for(Linear::Null, false, 0), 0);
        assert_eq!(filter_for(Linear::All, false, 0), 0x14);
        assert_eq!(filter_for(Linear::All, true, 0), 0x14);
    }

    /// FidelityFX's jitter (`halton(i % n + 1) - 0.5`, bases 2 and 3).
    fn halton(mut index: u32, base: u32) -> f32 {
        let (mut f, mut r) = (1.0f32, 0.0f32);
        while index > 0 {
            f /= base as f32;
            r += f * (index % base) as f32;
            index /= base;
        }
        r
    }

    #[test]
    fn a_moving_halton_jitter_is_not_said() {
        let mut watch = JitterWatch::new();
        for frame in 0..1000u32 {
            let i = frame % 17 + 1;
            assert_eq!(watch.see([halton(i, 2) - 0.5, halton(i, 3) - 0.5]), None, "frame {frame}");
        }
    }

    #[test]
    fn a_jitter_that_stays_is_said_once() {
        let mut watch = JitterWatch::new();
        let found: Vec<(u32, Jitter)> = (0..200u32).filter_map(|n| watch.see([0.0, 0.0]).map(|j| (n, j))).collect();
        assert_eq!(found, vec![(SAME - 1, Jitter::Same([0.0, 0.0]))]);
    }

    #[test]
    fn a_jitter_that_hardly_moves_is_said() {
        let mut watch = JitterWatch::new();
        let found: Vec<Jitter> =
            (0..WINDOW).filter_map(|n| watch.see([if n % 2 == 0 { 0.001 } else { -0.001 }, 0.25])).collect();
        assert_eq!(found.len(), 1);
        assert!(matches!(found[0], Jitter::Same(_) | Jitter::Narrow(_)));
        let mut watch = JitterWatch::new();
        let found: Vec<Jitter> = (0..WINDOW)
            .filter_map(|n| watch.see([if n % 2 == 0 { 0.4 } else { -0.4 }, if n % 2 == 0 { 0.01 } else { -0.01 }]))
            .collect();
        assert_eq!(found.len(), 1);
        let Jitter::Narrow(spread) = found[0] else { panic!("{:?}", found[0]) };
        assert!((spread[0] - 0.8).abs() < 1e-6 && (spread[1] - 0.02).abs() < 1e-6, "{spread:?}");
    }

    #[test]
    fn a_stuck_jitter_is_said_again_after_the_jitter_was_seen_moving() {
        // A loading screen holds the jitter still, the game then moves it, and later it
        // stays still again: the second stop is said too.
        let mut watch = JitterWatch::new();
        let mut found = Vec::new();
        let mut n = 0u32;
        let mut see = |watch: &mut JitterWatch, jitter: [f32; 2]| {
            if let Some(j) = watch.see(jitter) {
                found.push((n, j));
            }
            n += 1;
        };
        for _ in 0..40 {
            see(&mut watch, [0.0, 0.0]);
        }
        for frame in 0..3 * WINDOW {
            let i = frame % 17 + 1;
            see(&mut watch, [halton(i, 2) - 0.5, halton(i, 3) - 0.5]);
        }
        for _ in 0..40 {
            see(&mut watch, [0.25, -0.25]);
        }
        let at = 40 + 3 * WINDOW;
        assert_eq!(found, vec![(SAME - 1, Jitter::Same([0.0, 0.0])), (at + SAME - 1, Jitter::Same([0.25, -0.25]))]);
    }

    #[test]
    fn a_single_jump_between_two_still_jitters_does_not_watch_again() {
        // Still at one value, one change, then still at another: the window holding the
        // jump spreads 0.25 on both axes, but the jitter moved once, not across the window.
        let mut watch = JitterWatch::new();
        let found: Vec<(u32, Jitter)> = (0..500u32)
            .filter_map(|n| watch.see(if n < 100 { [0.0, 0.0] } else { [0.25, -0.25] }).map(|j| (n, j)))
            .collect();
        assert_eq!(found, vec![(SAME - 1, Jitter::Same([0.0, 0.0]))]);
    }

    #[test]
    fn a_jitter_handed_twice_per_frame_still_counts_as_moving() {
        // A title that dispatches its upscaler twice a frame with that frame's jitter:
        // the jitter changes at every other dispatch, and that is moving.
        let mut watch = JitterWatch::new();
        let mut found = Vec::new();
        for n in 0..40 + 3 * WINDOW + 40 {
            let jitter = if n < 40 {
                [0.0, 0.0]
            } else if n < 40 + 3 * WINDOW {
                let i = (n - 40) / 2 % 17 + 1;
                [halton(i, 2) - 0.5, halton(i, 3) - 0.5]
            } else {
                [0.25, -0.25]
            };
            if let Some(j) = watch.see(jitter) {
                found.push((n, j));
            }
        }
        let at = 40 + 3 * WINDOW;
        assert_eq!(found, vec![(SAME - 1, Jitter::Same([0.0, 0.0])), (at + SAME - 1, Jitter::Same([0.25, -0.25]))]);
    }

    #[test]
    fn a_jitter_that_never_moves_is_said_once_however_long_it_stays() {
        let mut watch = JitterWatch::new();
        let found = (0..20 * WINDOW).filter_map(|_| watch.see([0.0, 0.0])).count();
        assert_eq!(found, 1);
    }

    #[test]
    fn unscaled_swap_chains_fall_back_to_the_stretch_once_refused() {
        assert_eq!(scalings_for(false, false), [DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(true, false), [DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]);
        // Once none was refused, the stretch at once.
        assert_eq!(scalings_for(true, true), [DXGI_SCALING_STRETCH]);
        assert_eq!(scalings_for(false, true), [DXGI_SCALING_STRETCH]);
    }

    #[test]
    fn scalings_are_tried_in_order_until_one_is_made() {
        let both = scalings_for(true, false);
        let mut asked = Vec::new();
        let (made, refused) = made_with(both, |s| {
            asked.push(s);
            if s == DXGI_SCALING_NONE { Err("none refused") } else { Ok("stretched") }
        });
        assert_eq!(asked, [DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]);
        assert_eq!((made, refused), (Some("stretched"), vec!["none refused"]));

        let mut asked = Vec::new();
        let (made, refused) = made_with(both, |s| {
            asked.push(s);
            Ok::<_, &str>("unscaled")
        });
        assert_eq!(asked, [DXGI_SCALING_NONE]);
        assert_eq!((made, refused), (Some("unscaled"), vec![]));

        let (made, refused) = made_with(both, Err::<(), _>);
        assert_eq!((made, refused), (None, vec![DXGI_SCALING_NONE, DXGI_SCALING_STRETCH]));
    }

    #[test]
    fn the_stretch_is_said_and_kept_only_once_it_was_made() {
        let both = scalings_for(true, false);
        let stretch = scalings_for(false, false);
        assert_eq!(fallback(both, true, 0), Fallback::Unscaled);
        assert_eq!(fallback(both, true, 1), Fallback::StretchInstead);
        // The stretch refused too: not a refusal of none alone, and no swap chain was made.
        assert_eq!(fallback(both, false, 2), Fallback::BothRefused);
        // Without the switch, nothing of this module's to say either way.
        assert_eq!(fallback(stretch, true, 0), Fallback::Quiet);
        assert_eq!(fallback(stretch, false, 1), Fallback::Quiet);
    }

    #[test]
    fn a_window_of_the_buffers_size_on_an_aware_or_96_dpi_process_is_not_scaled() {
        let shown = Shown { buffers: (2560, 1440), client: (2560, 1440), dpi: 96, awareness: 0 };
        assert!(!shown.scaled());
        assert!(!Shown { dpi: 144, awareness: 2, ..shown }.scaled());
    }

    #[test]
    fn a_window_of_another_size_or_an_unaware_process_above_96_dpi_is_scaled() {
        let shown = Shown { buffers: (2560, 1440), client: (2544, 1401), dpi: 96, awareness: 0 };
        assert!(shown.scaled());
        assert!(Shown { client: (2560, 1440), dpi: 120, ..shown }.scaled());
    }
}
