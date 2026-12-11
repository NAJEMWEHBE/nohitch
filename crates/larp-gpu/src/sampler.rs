//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// D3D12 legal `MipLODBias` bounds (`D3D12_MIP_LOD_BIAS_MIN/MAX`).
const BIAS_MIN: f32 = -16.0;
const BIAS_MAX: f32 = 15.99;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        // Comparison takes precedence over MIN/MAX reduction mode, matching
        // `StaticSampler::with_comparison()` (`(f & !0x180) | 0x80`).
        let mut raw_filter = reduction << 7 | filter;
        if compares {
            raw_filter = (raw_filter & !0x180) | 0x80;
        }
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(raw_filter as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias,
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let primary = f(11);
    let secondary = f(12);
    let bias = if primary.is_finite() && secondary.is_finite() {
        (primary + secondary).clamp(BIAS_MIN, BIAS_MAX)
    } else if primary.is_finite() {
        primary.clamp(BIAS_MIN, BIAS_MAX)
    } else {
        0.0
    };
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias,
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
}

/// Mip LOD bias policy for host samplers (`LARP_SAMPLER_MIP_BIAS`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MipBiasMode {
    /// Apply NVIDIA/AMD recommended negative mip bias `log2(render/output) - 1.0`
    /// as a floor when an upscaler renders below output resolution.
    Auto,
    /// Leave the title's sampler `MipLODBias` untouched.
    Off,
    /// Override eligible world samplers' `MipLODBias` with a fixed value.
    Force(f32),
}

/// Anisotropy policy for host samplers (`LARP_ANISOTROPY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnisoMode {
    /// Preserve the title's filter and `MaxAnisotropy`.
    Auto,
    /// Promote eligible mipmapped linear/anisotropic samplers to at least this
    /// anisotropy level (`2..=16`).
    Floor(u32),
}

/// Combined sampler bias and anisotropy policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    pub mip_bias: MipBiasMode,
    pub anisotropy: AnisoMode,
}

impl Policy {
    /// Parses `LARP_SAMPLER_MIP_BIAS` and `LARP_ANISOTROPY` values.
    pub fn from_vars(mip_bias: Option<&str>, anisotropy: Option<&str>) -> Self {
        let mip_bias = match mip_bias.map(str::trim) {
            None | Some("") => MipBiasMode::Auto,
            Some(v) if v.eq_ignore_ascii_case("auto") => MipBiasMode::Auto,
            Some(v) if v.eq_ignore_ascii_case("off") => MipBiasMode::Off,
            Some(v) => match v.parse::<f32>() {
                Ok(b) if b.is_finite() => MipBiasMode::Force(b.clamp(BIAS_MIN, BIAS_MAX)),
                _ => MipBiasMode::Auto,
            },
        };
        let anisotropy = match anisotropy.map(str::trim) {
            None | Some("") => AnisoMode::Auto,
            Some(v) if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("off") => AnisoMode::Auto,
            Some(v) => match v.parse::<u32>() {
                Ok(n) if (2..=16).contains(&n) => AnisoMode::Floor(n),
                _ => AnisoMode::Auto,
            },
        };
        Self { mip_bias, anisotropy }
    }
}

/// The active sampler policy for this process (read once from the environment).
pub fn current_policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let mip = std::env::var("LARP_SAMPLER_MIP_BIAS").ok();
        let aniso = std::env::var("LARP_ANISOTROPY").ok();
        Policy::from_vars(mip.as_deref(), aniso.as_deref())
    })
}

/// The mip bias NVIDIA recommends for a render-to-output ratio, with no
/// native bias: `log2(render_scale) - 1.0` (DLSS Programming Guide §3.5;
/// AMD's FSR documents give the same).
pub fn recommended_mip_bias(render_scale: f32) -> f32 {
    render_scale.log2() - 1.0
}

/// Upscaler negative mip LOD bias target for `render_scale`
/// (`render_width / output_width`), clamped to D3D12's legal range.
/// Returns `None` when not upscaling (`>= 1.0`) or when `render_scale` is invalid.
pub fn upscaler_mip_bias(render_scale: f32) -> Option<f32> {
    if !render_scale.is_finite() || render_scale <= 0.0 || render_scale >= 1.0 {
        return None;
    }
    Some(recommended_mip_bias(render_scale).clamp(BIAS_MIN, BIAS_MAX))
}

fn is_wrap_or_mirror(mode: D3D12_TEXTURE_ADDRESS_MODE) -> bool {
    mode == D3D12_TEXTURE_ADDRESS_MODE_WRAP || mode == D3D12_TEXTURE_ADDRESS_MODE_MIRROR
}

/// Whether `desc` is a standard mipmapped linear or anisotropic tiled world
/// texture sampler eligible for upscaler negative mip-LOD bias and anisotropy
/// policy. Excludes comparison (shadow), min/max (Hi-Z), pure point, single-mip
/// (`MaxLOD <= MinLOD` or `MaxLOD <= 0`), and non-tiling (`CLAMP`, `BORDER`,
/// `MIRROR_ONCE`) samplers used by UI, post-processing, LUTs, and cubemaps.
fn eligible_world_sampler(desc: &D3D12_SAMPLER_DESC) -> bool {
    let f = desc.Filter.0 as u32;
    let reduction = (f >> 7) & 0x3;
    if reduction != 0 {
        return false;
    }
    // Standard filters: anisotropic (0x55), trilinear (0x15), or bilinear + mip point (0x14).
    let linear_or_aniso = matches!(f, 0x55 | 0x15 | 0x14);
    if !linear_or_aniso {
        return false;
    }
    if !is_wrap_or_mirror(desc.AddressU) || !is_wrap_or_mirror(desc.AddressV) {
        return false;
    }
    desc.MaxLOD.is_finite() && desc.MinLOD.is_finite() && desc.MaxLOD > desc.MinLOD && desc.MaxLOD > 0.0
}

/// Applies `policy` to `desc` given whether an upscaler is active and its
/// `render_scale`. Returns `true` if `desc` was modified.
pub(crate) fn apply_policy(
    desc: &mut D3D12_SAMPLER_DESC,
    upscaler_on: bool,
    render_scale: f32,
    policy: &Policy,
) -> bool {
    if !eligible_world_sampler(desc) {
        return false;
    }
    let mut changed = false;

    // Never override an intentional positive blur bias (e.g. bloom, prefilter, DOF).
    let bias_eligible = desc.MipLODBias.is_finite() && desc.MipLODBias <= 0.0;
    if bias_eligible {
        match policy.mip_bias {
            MipBiasMode::Auto => {
                if upscaler_on
                    && let Some(target) = upscaler_mip_bias(render_scale)
                    && target < desc.MipLODBias
                {
                    desc.MipLODBias = target;
                    changed = true;
                }
            }
            MipBiasMode::Off => {}
            MipBiasMode::Force(target) => {
                let target = target.clamp(BIAS_MIN, BIAS_MAX);
                if (desc.MipLODBias - target).abs() > 1e-6 {
                    desc.MipLODBias = target;
                    changed = true;
                }
            }
        }
    }

    if let AnisoMode::Floor(floor) = policy.anisotropy {
        let floor = floor.clamp(2, 16);
        if desc.Filter != D3D12_FILTER_ANISOTROPIC || desc.MaxAnisotropy < floor {
            desc.Filter = D3D12_FILTER_ANISOTROPIC;
            desc.MaxAnisotropy = desc.MaxAnisotropy.max(floor).clamp(1, 16);
            changed = true;
        }
    }

    changed
}

static HOST_SAMPLERS_BIASED: AtomicU64 = AtomicU64::new(0);
static HOST_SAMPLERS_SKIPPED: AtomicU64 = AtomicU64::new(0);
static STATIC_SAMPLERS_SEEN: AtomicU64 = AtomicU64::new(0);
static TOTAL_SAMPLERS_SEEN: AtomicU64 = AtomicU64::new(0);

/// Returns `true` when advancing the total sampler count from `prev` to `now`
/// crosses a reporting milestone (1, 64, 256, or any multiple of 1024).
fn crossed_log_milestone(prev: u64, now: u64) -> bool {
    if now <= prev {
        return false;
    }
    (prev < 1 && now >= 1)
        || (prev < 64 && now >= 64)
        || (prev < 256 && now >= 256)
        || (now / 1024 > prev / 1024)
}

fn maybe_log_counts(delta: u64) {
    if delta == 0 {
        return;
    }
    let prev = TOTAL_SAMPLERS_SEEN.fetch_add(delta, Relaxed);
    let now = prev.saturating_add(delta);
    if crossed_log_milestone(prev, now) {
        tracing::info!(
            host_samplers_biased = HOST_SAMPLERS_BIASED.load(Relaxed),
            host_samplers_skipped = HOST_SAMPLERS_SKIPPED.load(Relaxed),
            static_samplers_seen = STATIC_SAMPLERS_SEEN.load(Relaxed),
            "sampler bias counts (shader-embedded static samplers are not biased by host policy)"
        );
    }
}

/// Records shader-embedded static samplers seen while building a pipeline's
/// root signature; these are not modified by the host sampler bias policy.
pub(crate) fn note_static_samplers(count: usize) {
    let n = count as u64;
    if n == 0 {
        return;
    }
    STATIC_SAMPLERS_SEEN.fetch_add(n, Relaxed);
    maybe_log_counts(n);
}

/// Applies the process sampler policy using the current upscaler state.
pub(crate) fn apply(desc: &mut D3D12_SAMPLER_DESC) {
    let policy = current_policy();
    let upscaler_on = crate::dlss::active_for_samplers();
    let scale = crate::dlss::render_scale();
    let before = desc.MipLODBias;
    let changed = apply_policy(desc, upscaler_on, scale, &policy);
    let biased = (desc.MipLODBias - before).abs() > 1e-6;
    if biased {
        HOST_SAMPLERS_BIASED.fetch_add(1, Relaxed);
    } else {
        HOST_SAMPLERS_SKIPPED.fetch_add(1, Relaxed);
    }
    maybe_log_counts(1);
    if changed {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::debug!(
                before_bias = before,
                after_bias = desc.MipLODBias,
                filter = desc.Filter.0,
                max_anisotropy = desc.MaxAnisotropy,
                upscaler_on,
                render_scale = scale,
                "sampler policy: adjusted first eligible host sampler"
            );
        });
    }
}

/// Logs the start-up sampler mip-bias and anisotropy policy once at `INFO`
/// so a test run's log confirms what the layer applies to host samplers.
pub fn log_startup_policy() {
    let policy = current_policy();
    let upscaler_on = crate::dlss::active_for_samplers();
    let upscaler = crate::dlss::upscaler_name();
    let scale = crate::dlss::render_scale();
    let mip_policy = match policy.mip_bias {
        MipBiasMode::Auto => "auto (log2(render/output)-1.0 floor, wrap/mirror only)".to_owned(),
        MipBiasMode::Off => "off (title bias untouched)".to_owned(),
        MipBiasMode::Force(v) => format!("force({v:.2})"),
    };
    let effective_target = match policy.mip_bias {
        MipBiasMode::Auto if upscaler_on => upscaler_mip_bias(scale)
            .map_or_else(|| "none (native scale)".to_owned(), |b| format!("{b:.2}")),
        MipBiasMode::Auto => "none (upscaler off)".to_owned(),
        MipBiasMode::Off => "none (off)".to_owned(),
        MipBiasMode::Force(v) => format!("{v:.2}"),
    };
    let aniso_policy = match policy.anisotropy {
        AnisoMode::Auto => "auto (preserve title filter/anisotropy)".to_owned(),
        AnisoMode::Floor(n) => format!("floor({n}x)"),
    };
    tracing::info!(
        mip_bias_policy = %mip_policy,
        effective_mip_bias_target = %effective_target,
        anisotropy_policy = %aniso_policy,
        secondary_mip_bias = "decoded",
        upscaler,
        upscaler_on,
        render_scale = format_args!("{scale:.4}"),
        "startup sampler policy"
    );
}

/// D3D12 comparison filter buckets tracked at creation time (`(filter & 0x180) == 0x80`).
const COMPARISON_FILTERS: [(u32, &str); 9] = [
    (0x80, "COMPARISON_MIN_MAG_MIP_POINT"),
    (0x81, "COMPARISON_MIN_MAG_POINT_MIP_LINEAR"),
    (0x84, "COMPARISON_MIN_POINT_MAG_LINEAR_MIP_POINT"),
    (0x85, "COMPARISON_MIN_POINT_MAG_MIP_LINEAR"),
    (0x90, "COMPARISON_MIN_LINEAR_MAG_MIP_POINT"),
    (0x91, "COMPARISON_MIN_LINEAR_MAG_POINT_MIP_LINEAR"),
    (0x94, "COMPARISON_MIN_MAG_LINEAR_MIP_POINT"),
    (0x95, "COMPARISON_MIN_MAG_MIP_LINEAR"),
    (0xd5, "COMPARISON_ANISOTROPIC"),
];

struct ComparisonSamplerStats {
    buckets: [AtomicU64; COMPARISON_FILTERS.len() + 1],
    heap: AtomicU64,
    static_root: AtomicU64,
    last_logged_total: AtomicU64,
}

impl ComparisonSamplerStats {
    const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; COMPARISON_FILTERS.len() + 1],
            heap: AtomicU64::new(0),
            static_root: AtomicU64::new(0),
            last_logged_total: AtomicU64::new(0),
        }
    }

    fn record(&self, filter: D3D12_FILTER, is_static: bool) {
        let raw = filter.0 as u32;
        if (raw & 0x180) != 0x80 {
            return;
        }
        let idx = COMPARISON_FILTERS
            .iter()
            .position(|&(code, _)| code == raw)
            .unwrap_or(COMPARISON_FILTERS.len());
        self.buckets[idx].fetch_add(1, Relaxed);
        if is_static {
            self.static_root.fetch_add(1, Relaxed);
        } else {
            self.heap.fetch_add(1, Relaxed);
        }
    }

    fn format_summary(&self) -> Option<String> {
        let heap = self.heap.load(Relaxed);
        let static_root = self.static_root.load(Relaxed);
        let total = heap + static_root;
        if total == 0 {
            return None;
        }
        let mut parts = Vec::new();
        for (i, &(_, name)) in COMPARISON_FILTERS.iter().enumerate() {
            let n = self.buckets[i].load(Relaxed);
            if n > 0 {
                parts.push(format!("{name}={n}"));
            }
        }
        let other = self.buckets[COMPARISON_FILTERS.len()].load(Relaxed);
        if other > 0 {
            parts.push(format!("OTHER={other}"));
        }
        Some(format!(
            "total={total} (heap={heap}, static={static_root}): {}",
            parts.join(", ")
        ))
    }

    fn take_if_changed(&self) -> Option<String> {
        let total = self.heap.load(Relaxed) + self.static_root.load(Relaxed);
        if total == 0 {
            return None;
        }
        let prev = self.last_logged_total.load(Relaxed);
        if total == prev {
            return None;
        }
        if self
            .last_logged_total
            .compare_exchange(prev, total, Relaxed, Relaxed)
            .is_err()
        {
            return None;
        }
        self.format_summary()
    }
}

static COMPARISON_STATS: ComparisonSamplerStats = ComparisonSamplerStats::new();

/// Records a host sampler created with `filter` if it is a D3D12 comparison filter.
pub(crate) fn record_created(filter: D3D12_FILTER, is_static: bool) {
    COMPARISON_STATS.record(filter, is_static);
}

/// Logs the accumulated comparison-sampler counts by D3D12 filter whenever the
/// cumulative total has grown since the last logged summary.
pub(crate) fn log_comparison_samplers_if_changed() {
    if let Some(summary) = COMPARISON_STATS.take_if_changed() {
        tracing::info!("comparison samplers created by filter: {summary}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console_words(mag: u32, min: u32, mip: u32, bias: f32, secondary_bias: f32, aniso: u32) -> [u32; 27] {
        let mut w = [0u32; 27];
        w[1] = mag;
        w[2] = min;
        w[3] = mip;
        w[6] = 1; // WRAP
        w[7] = 1;
        w[8] = 1;
        w[9] = 0.0f32.to_bits();
        w[10] = f32::MAX.to_bits();
        w[11] = bias.to_bits();
        w[12] = secondary_bias.to_bits();
        w[13] = aniso;
        w[16] = 1; // NEVER
        w
    }

    fn world_sampler(filter: D3D12_FILTER, max_aniso: u32, bias: f32, min_lod: f32, max_lod: f32) -> D3D12_SAMPLER_DESC {
        D3D12_SAMPLER_DESC {
            Filter: filter,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MipLODBias: bias,
            MaxAnisotropy: max_aniso,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }

    #[test]
    fn console_sampler_adds_secondary_mip_lod_bias() {
        let w = console_words(3, 3, 2, -0.5, -1.0, 16);
        let d = console(&w);
        assert_eq!(d.Filter, D3D12_FILTER_ANISOTROPIC);
        assert_eq!(d.MaxAnisotropy, 16);
        assert!(
            (d.MipLODBias - (-1.5)).abs() < 1e-5,
            "expected primary + secondary bias = -1.5, got {}",
            d.MipLODBias
        );
    }

    #[test]
    fn recommended_mip_bias_matches_dlss_guide() {
        // Quality (0.6667): log2(0.6667) - 1.0 ~= -1.585
        let q = upscaler_mip_bias(1712.0 / 2560.0).expect("quality bias");
        assert!((q - (-1.5807)).abs() < 1e-3, "got {q}");
        // Balanced (0.58): ~= -1.786
        let b = upscaler_mip_bias(0.58).expect("balanced bias");
        assert!((b - (-1.7859)).abs() < 1e-3, "got {b}");
        // Performance (0.5): exactly -2.0
        let p = upscaler_mip_bias(0.5).expect("performance bias");
        assert!((p - (-2.0)).abs() < 1e-5, "got {p}");
        // Raw guide formula at native 1.0 is -1.0; upscaler_mip_bias returns None when not upscaling.
        assert!((recommended_mip_bias(1.0) - (-1.0)).abs() < 1e-6);
        assert_eq!(upscaler_mip_bias(1.0), None);
        assert_eq!(upscaler_mip_bias(1.25), None);
        assert_eq!(upscaler_mip_bias(0.0), None);
        assert_eq!(upscaler_mip_bias(f32::NAN), None);
    }

    #[test]
    fn sampler_count_milestones_trigger_on_startup_and_periodically() {
        assert!(crossed_log_milestone(0, 1));
        assert!(!crossed_log_milestone(1, 2));
        assert!(crossed_log_milestone(62, 66));
        assert!(crossed_log_milestone(255, 256));
        assert!(!crossed_log_milestone(256, 500));
        assert!(crossed_log_milestone(1020, 1028));
        assert!(!crossed_log_milestone(1028, 2000));
        assert!(crossed_log_milestone(2040, 2048));
    }

    #[test]
    fn policy_parses_env_vars() {
        let def = Policy::from_vars(None, None);
        assert_eq!(def.mip_bias, MipBiasMode::Auto);
        assert_eq!(def.anisotropy, AnisoMode::Auto);

        let off = Policy::from_vars(Some("off"), Some("auto"));
        assert_eq!(off.mip_bias, MipBiasMode::Off);
        assert_eq!(off.anisotropy, AnisoMode::Auto);

        let forced = Policy::from_vars(Some("-1.25"), Some("16"));
        assert_eq!(forced.mip_bias, MipBiasMode::Force(-1.25));
        assert_eq!(forced.anisotropy, AnisoMode::Floor(16));

        // Invalid values fall back safely to defaults.
        let bad = Policy::from_vars(Some("nonsense"), Some("1"));
        assert_eq!(bad.mip_bias, MipBiasMode::Auto);
        assert_eq!(bad.anisotropy, AnisoMode::Auto);
    }

    #[test]
    fn apply_policy_biases_world_samplers_without_double_biasing() {
        let auto = Policy {
            mip_bias: MipBiasMode::Auto,
            anisotropy: AnisoMode::Auto,
        };
        let scale = 1712.0 / 2560.0;

        // World anisotropic sampler with bias 0.0 gets NVIDIA recommended bias.
        let mut s = world_sampler(D3D12_FILTER_ANISOTROPIC, 16, 0.0, 0.0, f32::MAX);
        assert!(apply_policy(&mut s, true, scale, &auto));
        assert!((s.MipLODBias - (-1.5807)).abs() < 1e-3, "got {}", s.MipLODBias);
        assert_eq!(s.MaxAnisotropy, 16);

        // Title sampler already biased stronger (-2.0) is NOT double-biased.
        let mut already = world_sampler(D3D12_FILTER_ANISOTROPIC, 8, -2.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut already, true, scale, &auto));
        assert!((already.MipLODBias - (-2.0)).abs() < 1e-5);

        // Positive blur sampler (+1.5) is untouched.
        let mut blur = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 1.5, 0.0, 8.0);
        assert!(!apply_policy(&mut blur, true, scale, &auto));
        assert!((blur.MipLODBias - 1.5).abs() < 1e-5);

        // Shadow comparison sampler is untouched.
        let mut shadow = world_sampler(D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT, 1, 0.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut shadow, true, scale, &auto));
        assert_eq!(shadow.MipLODBias, 0.0);

        // Min/Max reduction sampler (Hi-Z) is untouched.
        let mut hiz = world_sampler(D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut hiz, true, scale, &auto));
        assert_eq!(hiz.MipLODBias, 0.0);

        // Pure point sampler is untouched.
        let mut point = world_sampler(D3D12_FILTER_MIN_MAG_MIP_POINT, 1, 0.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut point, true, scale, &auto));
        assert_eq!(point.MipLODBias, 0.0);

        // Single-mip (MaxLOD == 0) post/UI sampler is untouched.
        let mut ui = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, 0.0);
        assert!(!apply_policy(&mut ui, true, scale, &auto));
        assert_eq!(ui.MipLODBias, 0.0);

        // Upscaler off -> untouched under Auto.
        let mut native = world_sampler(D3D12_FILTER_ANISOTROPIC, 16, 0.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut native, false, scale, &auto));
        assert_eq!(native.MipLODBias, 0.0);
    }

    #[test]
    fn apply_policy_anisotropy_floor_promotes_trilinear_only() {
        let floor = Policy {
            mip_bias: MipBiasMode::Off,
            anisotropy: AnisoMode::Floor(16),
        };
        let mut trilinear = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        assert!(apply_policy(&mut trilinear, false, 1.0, &floor));
        assert_eq!(trilinear.Filter, D3D12_FILTER_ANISOTROPIC);
        assert_eq!(trilinear.MaxAnisotropy, 16);

        // Point sampler is NOT promoted to anisotropic.
        let mut point = world_sampler(D3D12_FILTER_MIN_MAG_MIP_POINT, 1, 0.0, 0.0, f32::MAX);
        assert!(!apply_policy(&mut point, false, 1.0, &floor));
        assert_eq!(point.Filter, D3D12_FILTER_MIN_MAG_MIP_POINT);
    }

    #[test]
    fn apply_policy_auto_biases_only_wrap_and_mirror_samplers() {
        let auto = Policy {
            mip_bias: MipBiasMode::Auto,
            anisotropy: AnisoMode::Auto,
        };
        let scale = 1712.0 / 2560.0;

        // Clamp-addressed linear sampler (UI, post-process, LUT, cubemap) -> NO bias.
        let mut clamp = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        clamp.AddressU = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        clamp.AddressV = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        clamp.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        assert!(!apply_policy(&mut clamp, true, scale, &auto), "clamp sampler must not be biased");
        assert_eq!(clamp.MipLODBias, 0.0);

        // CreateSamplerX clamp sampler with MaxLOD = 15.0 -> NO bias.
        let mut w_clamp = console_words(1, 1, 2, 0.0, 0.0, 1);
        w_clamp[6] = D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0 as u32;
        w_clamp[7] = D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0 as u32;
        w_clamp[8] = D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0 as u32;
        w_clamp[10] = 15.0f32.to_bits();
        let mut console_clamp = console(&w_clamp);
        assert!(!apply_policy(&mut console_clamp, true, scale, &auto), "CreateSamplerX clamp sampler must not be biased");
        assert_eq!(console_clamp.MipLODBias, 0.0);

        // Border and MirrorOnce samplers -> NO bias.
        let mut border = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        border.AddressU = D3D12_TEXTURE_ADDRESS_MODE_BORDER;
        border.AddressV = D3D12_TEXTURE_ADDRESS_MODE_BORDER;
        assert!(!apply_policy(&mut border, true, scale, &auto));
        assert_eq!(border.MipLODBias, 0.0);

        let mut mirror_once = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        mirror_once.AddressU = D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE;
        mirror_once.AddressV = D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE;
        assert!(!apply_policy(&mut mirror_once, true, scale, &auto));
        assert_eq!(mirror_once.MipLODBias, 0.0);

        // Wrap-addressed sampler (even with W=CLAMP for 2D textures) -> biased.
        let mut wrap = world_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1, 0.0, 0.0, f32::MAX);
        wrap.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        assert!(apply_policy(&mut wrap, true, scale, &auto));
        assert!((wrap.MipLODBias - (-1.5807)).abs() < 1e-3, "got {}", wrap.MipLODBias);

        // CreateSamplerX wrap sampler -> biased.
        let mut w_wrap = console_words(3, 3, 2, 0.0, 0.0, 16);
        w_wrap[10] = 15.0f32.to_bits();
        let mut console_wrap = console(&w_wrap);
        assert!(apply_policy(&mut console_wrap, true, scale, &auto));
        assert!((console_wrap.MipLODBias - (-1.5807)).abs() < 1e-3, "got {}", console_wrap.MipLODBias);

        // Mirror-addressed sampler -> biased.
        let mut mirror = world_sampler(D3D12_FILTER_ANISOTROPIC, 16, 0.0, 0.0, f32::MAX);
        mirror.AddressU = D3D12_TEXTURE_ADDRESS_MODE_MIRROR;
        mirror.AddressV = D3D12_TEXTURE_ADDRESS_MODE_MIRROR;
        mirror.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        assert!(apply_policy(&mut mirror, true, scale, &auto));
        assert!((mirror.MipLODBias - (-1.5807)).abs() < 1e-3, "got {}", mirror.MipLODBias);

        // CreateSamplerX mirror sampler -> biased.
        let mut w_mirror = console_words(1, 1, 2, 0.0, 0.0, 1);
        w_mirror[6] = D3D12_TEXTURE_ADDRESS_MODE_MIRROR.0 as u32;
        w_mirror[7] = D3D12_TEXTURE_ADDRESS_MODE_MIRROR.0 as u32;
        w_mirror[8] = D3D12_TEXTURE_ADDRESS_MODE_MIRROR.0 as u32;
        w_mirror[10] = 15.0f32.to_bits();
        let mut console_mirror = console(&w_mirror);
        assert!(apply_policy(&mut console_mirror, true, scale, &auto));
        assert!((console_mirror.MipLODBias - (-1.5807)).abs() < 1e-3, "got {}", console_mirror.MipLODBias);
    }

    fn cmp_words(mag: u32, min: u32, mip: u32, mode: u32, compare: u32) -> [u32; 27] {
        let mut w = [0u32; 27];
        w[1] = mag;
        w[2] = min;
        w[3] = mip;
        w[5] = mode;
        w[6] = 3; // CLAMP
        w[7] = 3;
        w[8] = 3;
        w[10] = f32::MAX.to_bits();
        w[13] = 8; // anisotropy
        w[16] = compare;
        w
    }

    #[test]
    fn console_comparison_sampler_preserves_linear_pcf_and_aniso() {
        let lin_mip_pt = console(&cmp_words(1, 1, 1, 0, 4)); // LESS_EQUAL
        assert_eq!(lin_mip_pt.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(lin_mip_pt.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);

        let lin_mip_lin = console(&cmp_words(1, 1, 2, 0, 7)); // GREATER_EQUAL
        assert_eq!(lin_mip_lin.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);
        assert_eq!(lin_mip_lin.ComparisonFunc, D3D12_COMPARISON_FUNC_GREATER_EQUAL);

        let aniso = console(&cmp_words(3, 3, 2, 0, 2)); // LESS
        assert_eq!(aniso.Filter, D3D12_FILTER_COMPARISON_ANISOTROPIC);
        assert_eq!(aniso.MaxAnisotropy, 8);

        let plain = console(&cmp_words(1, 1, 2, 0, 1)); // NEVER -> plain non-comparison
        assert_eq!(plain.Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
    }

    #[test]
    fn console_comparison_sampler_clears_min_and_max_filter_mode_and_counts_as_heap() {
        // mode = 1 (MINIMUM) and mode = 2 (MAXIMUM) with a real comparison func must
        // apply `(f & !0x180) | 0x80` so they stay comparison filters instead of 0x115 / 0x195.
        let min_cmp = console(&cmp_words(1, 1, 2, 1, 4)); // LESS_EQUAL
        assert_eq!(min_cmp.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);

        let max_cmp = console(&cmp_words(1, 1, 2, 2, 4)); // LESS_EQUAL
        assert_eq!(max_cmp.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);

        let aniso_min_cmp = console(&cmp_words(3, 3, 2, 1, 2)); // LESS
        assert_eq!(aniso_min_cmp.Filter, D3D12_FILTER_COMPARISON_ANISOTROPIC);

        // Non-comparison samplers (NEVER = 1) keep MINIMUM / MAXIMUM reduction modes.
        let min_plain = console(&cmp_words(1, 1, 2, 1, 1));
        assert_eq!(min_plain.Filter, D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);

        let max_plain = console(&cmp_words(1, 1, 2, 2, 1));
        assert_eq!(max_plain.Filter, D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_LINEAR);

        // Heap samplers produced by console() are counted under `heap=` in the INFO line.
        let stats = ComparisonSamplerStats::new();
        stats.record(min_cmp.Filter, false);
        stats.record(max_cmp.Filter, false);
        stats.record(aniso_min_cmp.Filter, false);
        stats.record(min_plain.Filter, false);
        stats.record(max_plain.Filter, false);
        let summary = stats
            .format_summary()
            .expect("heap comparison samplers from console() must be counted");
        assert!(summary.contains("total=3 (heap=3, static=0)"), "{summary}");
        assert!(summary.contains("COMPARISON_MIN_MAG_MIP_LINEAR=2"), "{summary}");
        assert!(summary.contains("COMPARISON_ANISOTROPIC=1"), "{summary}");
    }

    #[test]
    fn comparison_sampler_counter_relogs_when_totals_grow_and_skips_when_unchanged() {
        let stats = ComparisonSamplerStats::new();
        assert_eq!(stats.take_if_changed(), None);

        // Non-comparison filters (plain, MINIMUM, MAXIMUM) must be ignored.
        stats.record(D3D12_FILTER_MIN_MAG_MIP_LINEAR, false);
        stats.record(D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR, true);
        stats.record(D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_LINEAR, false);
        assert_eq!(stats.take_if_changed(), None);

        stats.record(D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT, false);
        stats.record(D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, true);
        stats.record(D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, true);
        stats.record(D3D12_FILTER_COMPARISON_ANISOTROPIC, false);

        let first = stats
            .take_if_changed()
            .expect("must emit when comparison samplers exist");
        assert!(first.contains("total=4 (heap=2, static=2)"), "{first}");
        assert!(
            first.contains("COMPARISON_MIN_MAG_LINEAR_MIP_POINT=1"),
            "{first}"
        );
        assert!(first.contains("COMPARISON_MIN_MAG_MIP_LINEAR=2"), "{first}");
        assert!(first.contains("COMPARISON_ANISOTROPIC=1"), "{first}");
        assert!(!first.contains("COMPARISON_MIN_MAG_MIP_POINT="), "{first}");

        // Unchanged totals must not emit duplicate lines.
        assert_eq!(stats.take_if_changed(), None);

        // Later samplers created during gameplay must trigger a fresh cumulative summary.
        stats.record(D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, false);
        stats.record(D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT, true);
        let second = stats
            .take_if_changed()
            .expect("must emit updated totals after later samplers are created");
        assert!(second.contains("total=6 (heap=3, static=3)"), "{second}");
        assert!(second.contains("COMPARISON_MIN_MAG_MIP_LINEAR=3"), "{second}");
        assert!(second.contains("COMPARISON_MIN_MAG_MIP_POINT=1"), "{second}");

        // Silent again once totals settle.
        assert_eq!(stats.take_if_changed(), None);
    }
}
