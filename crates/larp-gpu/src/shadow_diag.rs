//! Env-switch-gated diagnostics (`LARP_SHADOW_DIAG=1`, off by default) for
//! investigating blocky / tile-granular sun shadows and shadow-mask / sampler /
//! view anomalies in live play-tests without altering default runtime behavior.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_shader::emit::{HostShader, StaticSampler, Wave64Form};
use windows::Win32::Graphics::Direct3D12::D3D12_SAMPLER_DESC;

/// Known tiled-shadow, shadow-tile-classification, shadow-mask denoise, and
/// shadow-ray compute program hashes referenced by `larp_shader::emit::by_hash`,
/// `crate::indirect`, and `crate::bvh` (sorted for binary search).
const TRACKED_SHADOW_HASHES: &[&str] = &[
    "0873f80dd84a3c5c", // shadow-ray pass 1
    "0a5ecfee6b79e13b", // hair shadow-mask pass (WaveWide)
    "0c028454b58543f0", // shadow raster clear
    "0ea6fac38d096770", // shadow-mask denoise
    "17829ac71aab4e8d", // shadow-ray pass 2
    "191ecaed66eea3b1", // tiled shadow render, variant 3
    "1d44a723bdebbf27", // tiled shadow render, variant 8
    "20b78ee12ecdb57d", // tiled shadow (LanePairs)
    "240cb516c1af0bc3", // tiled shadow render, variant 10
    "2854b7f2e22168ed", // tile classifier 2
    "2b17036bf3a1d615", // tile-neighbourhood classifier (3x3)
    "31d703207b51549a", // tiled shadow render, variant 4
    "32ed072b9f845048", // shadow-ray pass 3
    "374e035a642e7955", // tile classifier 4
    "466ec41d3f9d24c0", // tiled shadow render, variant 11
    "559d9f0184e15fe3", // shadow rays
    "56f3bf2d9388e5a7", // tiled shadow render, variant 5
    "5b2ce592c3a5dd09", // density shadow-map mip pass
    "5d6ccbb896943e8f", // tile classifier 1
    "63381c3250b287fa", // spatial filter 2
    "65de113e23fa4fdd", // tiled shadow render, variant 12
    "6f47c21364591991", // tile classifier 3
    "7cd148448c6f5f5e", // tile clear 1
    "804b342cb4b9d1e9", // tiled shadow render, variant 6
    "922e1d0ee1e19a85", // tiled shadow (LanePairs)
    "a1b20bc47e3c9597", // shadow-ray pass 5
    "aa1b3f9d32f16240", // tile fill 1
    "ab5455fc6abb804f", // tiled shadow render, variant 2
    "abd7a22106898c66", // tiled shadow render, variant 7
    "afeea48bbb9913ad", // shadow-ray pass 6
    "b4b0427232707598", // tiled shadow render, variant 9
    "be6ce5d849d51127", // tiled shadow (LanePairs)
    "ce79e9eba7ae0348", // tiled shadow (LanePairs)
    "d6328cc01ebc6026", // tile fill 2
    "d650520811a54b13", // tile clear 2
    "d7db57731ada919b", // tiled shadow render, variant 1
    "e8c962358d862e3f", // shadow-ray pass 7
    "f133e35efed2a48a", // tiled shadow (LanePairs)
    "f607780aa8e502d0", // shadow-ray pass 8
    "f8a6133bfedc5759", // tile-neighbourhood classifier (boundary)
    "fa0bd10a35bfef3c", // tiled shadow (LanePairs)
    "ff6fdf23ce0b9048", // spatial filter 1
];

/// Parses `LARP_SHADOW_DIAG`: enabled only when trimmed value is `"1"`.
pub(crate) fn parse_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether `LARP_SHADOW_DIAG=1` is active for this process (default: false).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("LARP_SHADOW_DIAG").ok();
        let on = parse_enabled(val.as_deref());
        if on {
            tracing::info!("shadow_diag: enabled (LARP_SHADOW_DIAG=1)");
        }
        on
    })
}

pub(crate) fn is_tracked_shadow_hash(hash: &str) -> bool {
    TRACKED_SHADOW_HASHES.binary_search(&hash).is_ok()
}

/// Whether a compute shader should emit a per-shader `shadow_diag:` line.
pub(crate) fn should_log_compute(hash: &str, form: Wave64Form, rule_fell_through: bool) -> bool {
    form.is_approximate()
        || rule_fell_through
        || form == Wave64Form::LanePairs
        || is_tracked_shadow_hash(hash)
}

/// Per-shader static sampler breakdown for shadow diagnostics.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StaticSamplerAudit {
    pub comparison: usize,
    pub min_max: usize,
    pub custom_border: usize,
    pub mip0_nonzero_min_lod: usize,
}

fn is_comparison_filter(filter: u32) -> bool {
    (filter & 0x180) == 0x80
}

fn is_minmax_filter(filter: u32) -> bool {
    (filter & 0x180) >= 0x100
}

fn raw_border_type(raw: [u32; 4]) -> u32 {
    (raw[3] >> 30) & 3
}

fn raw_mip0_nonzero_min_lod(raw: [u32; 4]) -> bool {
    let mip = (raw[2] >> 26) & 3;
    let min_lod = raw[1] & 0xFFF;
    mip == 0 && min_lod != 0
}

pub(crate) fn audit_static_samplers(
    raw: &[[u32; 4]],
    decoded: &[StaticSampler],
) -> StaticSamplerAudit {
    let mut audit = StaticSamplerAudit::default();
    for (w, s) in raw.iter().zip(decoded.iter()) {
        if is_comparison_filter(s.filter) {
            audit.comparison += 1;
        }
        if is_minmax_filter(s.filter) {
            audit.min_max += 1;
        }
        if raw_border_type(*w) == 3 {
            audit.custom_border += 1;
        }
        if raw_mip0_nonzero_min_lod(*w) {
            audit.mip0_nonzero_min_lod += 1;
        }
    }
    audit
}

pub(crate) struct Wave64Summary {
    counts: [AtomicU64; Wave64Form::COUNT],
    replaced: AtomicU64,
    total: AtomicU64,
    last_logged_total: AtomicU64,
}

impl Wave64Summary {
    pub(crate) const fn new() -> Self {
        Self {
            counts: [const { AtomicU64::new(0) }; Wave64Form::COUNT],
            replaced: AtomicU64::new(0),
            total: AtomicU64::new(0),
            last_logged_total: AtomicU64::new(0),
        }
    }

    pub(crate) fn record(&self, form: Wave64Form) {
        self.counts[form.as_u8() as usize].fetch_add(1, Relaxed);
        self.total.fetch_add(1, Relaxed);
    }

    pub(crate) fn record_replaced(&self) {
        self.replaced.fetch_add(1, Relaxed);
        self.total.fetch_add(1, Relaxed);
    }

    pub(crate) fn take_if_changed(&self) -> Option<String> {
        let total = self.total.load(Relaxed);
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
        let mut approx = 0u64;
        let mut parts = Vec::new();
        for raw in 0..Wave64Form::COUNT as u8 {
            let n = self.counts[raw as usize].load(Relaxed);
            if n == 0 {
                continue;
            }
            if let Some(form) = Wave64Form::from_u8(raw) {
                if form.is_approximate() {
                    approx += n;
                }
                parts.push(format!("{}={n}", form.label()));
            }
        }
        let replaced = self.replaced.load(Relaxed);
        if replaced > 0 {
            parts.push(format!("replaced={replaced}"));
        }
        Some(format!("total={total} approx={approx} ({})", parts.join(", ")))
    }
}

static SUMMARY: Wave64Summary = Wave64Summary::new();
static SEEN_SAME_FAMILY: OnceLock<Mutex<HashSet<(u32, u32, bool)>>> = OnceLock::new();
static HEAP_SAMPLERS_LOGGED: AtomicU64 = AtomicU64::new(0);
static DEPTH_TWIN_SKIP_LOGGED: AtomicBool = AtomicBool::new(false);

const MAX_HEAP_SAMPLER_LOGS: u64 = 128;

fn record_compute_summary(summary: &Wave64Summary, host: &HostShader, replaced: bool) {
    if replaced {
        summary.record_replaced();
    } else {
        summary.record(host.wave64_form);
    }
}

pub(crate) fn on_shader_translated(
    hash: &str,
    stage: &str,
    host: &HostShader,
    threads: Option<[u32; 3]>,
    replaced: bool,
) {
    if !enabled() {
        return;
    }
    let audit = audit_static_samplers(&host.samplers, &host.static_samplers);
    let is_compute = stage == "compute";
    if is_compute {
        record_compute_summary(&SUMMARY, host, replaced);
        if should_log_compute(hash, host.wave64_form, host.wave64_rule_fell_through) {
            let [tx, ty, tz] = threads.unwrap_or([0, 0, 0]);
            tracing::info!(
                hash,
                form = host.wave64_form.label(),
                approx = host.wave64_form.is_approximate(),
                rule_fell_through = host.wave64_rule_fell_through,
                threads = format_args!("{tx}x{ty}x{tz}"),
                replaced,
                static_samplers = host.static_samplers.len(),
                cmp_samplers = audit.comparison,
                minmax_samplers = audit.min_max,
                custom_border_samplers = audit.custom_border,
                mip0_minlod_samplers = audit.mip0_nonzero_min_lod,
                "shadow_diag: compute"
            );
        }
    }
    let tracked = is_tracked_shadow_hash(hash);
    for (slot, (raw, dec)) in host
        .samplers
        .iter()
        .zip(host.static_samplers.iter())
        .enumerate()
    {
        let cmp = is_comparison_filter(dec.filter);
        let minmax = is_minmax_filter(dec.filter);
        let border_raw = raw_border_type(*raw);
        let mip0_minlod = raw_mip0_nonzero_min_lod(*raw);
        let interesting = minmax
            || border_raw == 3
            || mip0_minlod
            || (cmp && (is_compute || tracked));
        if interesting {
            tracing::info!(
                stage,
                hash,
                slot,
                filter = format_args!("{:#x}", dec.filter),
                cmp = dec.comparison,
                addr = ?dec.address,
                border = dec.border,
                border_raw,
                min_lod = dec.min_lod,
                max_lod = dec.max_lod,
                unorm = larp_shader::emit::unnormalized_sampler(*raw),
                "shadow_diag: static_sampler"
            );
        }
    }
}

pub(crate) fn on_heap_sampler(desc: &D3D12_SAMPLER_DESC) {
    if !enabled() {
        return;
    }
    let raw = desc.Filter.0 as u32;
    if (raw & 0x180) == 0 {
        return;
    }
    if HEAP_SAMPLERS_LOGGED.fetch_add(1, Relaxed) >= MAX_HEAP_SAMPLER_LOGS {
        return;
    }
    tracing::info!(
        filter = format_args!("{raw:#x}"),
        cmp = desc.ComparisonFunc.0,
        addr = ?[desc.AddressU.0, desc.AddressV.0, desc.AddressW.0],
        min_lod = desc.MinLOD,
        max_lod = desc.MaxLOD,
        bias = desc.MipLODBias,
        "shadow_diag: heap_sampler"
    );
}

pub(crate) fn on_same_family_overwrite(own: u32, view: u32, unordered: bool) {
    if !enabled() {
        return;
    }
    let seen = SEEN_SAME_FAMILY.get_or_init(|| Mutex::new(HashSet::new()));
    let inserted = seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((own, view, unordered));
    if inserted {
        tracing::info!(
            own_format = own,
            view_format = view,
            unordered,
            "shadow_diag: same_family_overwrite"
        );
    }
}

pub(crate) fn on_depth_plane_twin_skip() {
    if !enabled() {
        return;
    }
    if !DEPTH_TWIN_SKIP_LOGGED.swap(true, Relaxed) {
        tracing::info!("shadow_diag: depth_plane_twin_in_skipped");
    }
}

pub(crate) fn log_summary_if_changed() {
    if !enabled() {
        return;
    }
    if let Some(summary) = SUMMARY.take_if_changed() {
        tracing::info!("shadow_diag: wave64_summary {summary}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_diag_is_off_by_default_and_parses_only_one() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("false")));
        assert!(!parse_enabled(Some("true")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
    }

    #[test]
    fn tracked_hashes_are_sorted_and_compute_filter_matches_expected_cases() {
        assert!(TRACKED_SHADOW_HASHES.windows(2).all(|w| w[0] < w[1]));
        assert!(is_tracked_shadow_hash("be6ce5d849d51127"));
        assert!(is_tracked_shadow_hash("5d6ccbb896943e8f"));
        assert!(!is_tracked_shadow_hash("0000000000000000"));

        // Ordinary exact compute shader should not spam per-shader log lines.
        assert!(!should_log_compute("0000000000000000", Wave64Form::Original, false));
        assert!(!should_log_compute("0000000000000000", Wave64Form::NotApplicable, false));

        // Approximate half-wave, LanePairs, rule fall-through, and tracked shadow hashes must log.
        assert!(should_log_compute("0000000000000000", Wave64Form::LocalWavesApprox, false));
        assert!(should_log_compute("0000000000000000", Wave64Form::LocalWavesAnyApprox, false));
        assert!(should_log_compute("0000000000000000", Wave64Form::LanePairs, false));
        assert!(should_log_compute("0000000000000000", Wave64Form::Original, true));
        assert!(should_log_compute("be6ce5d849d51127", Wave64Form::Original, false));
    }

    #[test]
    fn tiled_shadow_render_clear_classifier_ray_and_mask_passes_are_tracked() {
        let expected = [
            // 12 tiled shadow render variants (`by_hash/stripped_gone.rs`)
            "d7db57731ada919b",
            "ab5455fc6abb804f",
            "191ecaed66eea3b1",
            "31d703207b51549a",
            "56f3bf2d9388e5a7",
            "804b342cb4b9d1e9",
            "abd7a22106898c66",
            "1d44a723bdebbf27",
            "b4b0427232707598",
            "240cb516c1af0bc3",
            "466ec41d3f9d24c0",
            "65de113e23fa4fdd",
            // shadow raster clear & tile-neighbourhood classifiers (`by_hash/stripped_gone.rs`)
            "0c028454b58543f0",
            "2b17036bf3a1d615",
            "f8a6133bfedc5759",
            // 7 shadow-ray walkers (`bvh.rs`)
            "0873f80dd84a3c5c",
            "17829ac71aab4e8d",
            "32ed072b9f845048",
            "a1b20bc47e3c9597",
            "afeea48bbb9913ad",
            "e8c962358d862e3f",
            "f607780aa8e502d0",
            // density shadow-map mip pass & hair shadow-mask pass
            "5b2ce592c3a5dd09",
            "0a5ecfee6b79e13b",
        ];
        for hash in expected {
            assert!(is_tracked_shadow_hash(hash), "missing tracked shadow hash {hash}");
            assert!(
                should_log_compute(hash, Wave64Form::Original, false),
                "tracked shadow hash {hash} must log even with Wave64Form::Original"
            );
        }
    }

    #[test]
    fn static_sampler_audit_detects_cmp_minmax_custom_border_and_mip0_minlod() {
        // 1) Comparison linear sampler
        let raw_cmp = [0x0000_3092, 0x00c0_0000, 0x1850_0000, 0];
        let dec_cmp = StaticSampler::from_words(raw_cmp).with_comparison();

        // 2) MINIMUM reduction sampler (word 0 bits 29..30 = 1) with custom border type 3 (word 3 bits 30..31 = 3)
        let raw_min_custom = [(1u32 << 29) | 0x92, 0x00c0_0000, 0x1850_0000, 3u32 << 30];
        let dec_min_custom = StaticSampler::from_words(raw_min_custom);

        // 3) mip == 0 (word 2 bits 26..27 = 0) with nonzero min_lod (word 1 bits 0..11 = 0x100 = 1.0)
        let raw_mip0 = [0x92, 0x00c0_0100, 0x0050_0000, 0];
        let dec_mip0 = StaticSampler::from_words(raw_mip0);

        let audit = audit_static_samplers(
            &[raw_cmp, raw_min_custom, raw_mip0],
            &[dec_cmp, dec_min_custom, dec_mip0],
        );
        assert_eq!(
            audit,
            StaticSamplerAudit {
                comparison: 1,
                min_max: 1,
                custom_border: 1,
                mip0_nonzero_min_lod: 1,
            }
        );
    }

    #[test]
    fn wave64_summary_counts_forms_and_skips_unchanged_ticks() {
        let s = Wave64Summary::new();
        assert_eq!(s.take_if_changed(), None);
        s.record(Wave64Form::LanePairs);
        s.record(Wave64Form::LocalWavesAnyApprox);
        s.record(Wave64Form::LocalWavesAnyApprox);
        let first = s.take_if_changed().expect("first summary after records");
        assert!(first.contains("total=3"), "{first}");
        assert!(first.contains("approx=2"), "{first}");
        assert!(first.contains("lane-pairs=1"), "{first}");
        assert!(first.contains("local-waves-any-approx=2"), "{first}");
        assert_eq!(s.take_if_changed(), None, "unchanged tick must not re-log");
    }

    #[test]
    fn wave64_summary_excludes_replaced_shaders_from_translated_forms() {
        let s = Wave64Summary::new();
        let replaced_approx = HostShader {
            stage: larp_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            static_samplers: Vec::new(),
            samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            wave64_form: Wave64Form::LocalWavesAnyApprox,
            wave64_rule_fell_through: true,
        };
        let live_lane_pairs = HostShader {
            wave64_form: Wave64Form::LanePairs,
            wave64_rule_fell_through: false,
            ..replaced_approx.clone()
        };

        record_compute_summary(&s, &replaced_approx, true);
        record_compute_summary(&s, &live_lane_pairs, false);

        let line = s.take_if_changed().expect("summary after records");
        assert!(line.contains("total=2"), "{line}");
        assert!(line.contains("approx=0"), "{line}");
        assert!(line.contains("lane-pairs=1"), "{line}");
        assert!(line.contains("replaced=1"), "{line}");
        assert!(!line.contains("local-waves-any-approx"), "{line}");
    }
}
