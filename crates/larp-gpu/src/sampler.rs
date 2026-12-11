//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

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
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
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

    fn console_words(mag: u32, min: u32, mip: u32, mode: u32, compare: u32) -> [u32; 27] {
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
        let lin_mip_pt = console(&console_words(1, 1, 1, 0, 4)); // LESS_EQUAL
        assert_eq!(lin_mip_pt.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(lin_mip_pt.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);

        let lin_mip_lin = console(&console_words(1, 1, 2, 0, 7)); // GREATER_EQUAL
        assert_eq!(lin_mip_lin.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);
        assert_eq!(lin_mip_lin.ComparisonFunc, D3D12_COMPARISON_FUNC_GREATER_EQUAL);

        let aniso = console(&console_words(3, 3, 2, 0, 2)); // LESS
        assert_eq!(aniso.Filter, D3D12_FILTER_COMPARISON_ANISOTROPIC);
        assert_eq!(aniso.MaxAnisotropy, 8);

        let plain = console(&console_words(1, 1, 2, 0, 1)); // NEVER -> plain non-comparison
        assert_eq!(plain.Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
    }

    #[test]
    fn console_comparison_sampler_clears_min_and_max_filter_mode_and_counts_as_heap() {
        // mode = 1 (MINIMUM) and mode = 2 (MAXIMUM) with a real comparison func must
        // apply `(f & !0x180) | 0x80` so they stay comparison filters instead of 0x115 / 0x195.
        let min_cmp = console(&console_words(1, 1, 2, 1, 4)); // LESS_EQUAL
        assert_eq!(min_cmp.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);

        let max_cmp = console(&console_words(1, 1, 2, 2, 4)); // LESS_EQUAL
        assert_eq!(max_cmp.Filter, D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR);

        let aniso_min_cmp = console(&console_words(3, 3, 2, 1, 2)); // LESS
        assert_eq!(aniso_min_cmp.Filter, D3D12_FILTER_COMPARISON_ANISOTROPIC);

        // Non-comparison samplers (NEVER = 1) keep MINIMUM / MAXIMUM reduction modes.
        let min_plain = console(&console_words(1, 1, 2, 1, 1));
        assert_eq!(min_plain.Filter, D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);

        let max_plain = console(&console_words(1, 1, 2, 2, 1));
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
