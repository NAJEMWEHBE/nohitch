//! Immediate samplers: the console's four sampler words (the GPU's public
//! `SQ_IMG_SAMP_WORD0-3` layout) as a D3D12 static sampler.
//!
//! Word 0: address modes x, y, z (bits 0-8, 3 each), log2 of the maximum
//! anisotropy (9-11), comparison function (12-14), reduction (29-30: 0
//! filtering, 1 minimum, 2 maximum). Word 1: minimum and maximum LOD
//! (0-11, 12-23, unsigned 4.8). Word 2: LOD bias (0-13, signed 5.8),
//! magnification and minification filters (20-21, 22-23: point, linear,
//! anisotropic point, anisotropic linear), mip filter (26-27: none, point,
//! linear). Word 3: border colour (30-31: transparent black, opaque black,
//! opaque white, custom).
//!
//! Comparison is the sampling instruction's, not the sampler's: the console
//! encodes a comparison function in every sampler (D3D's default, less or
//! equal, when unused).

/// A static sampler in D3D12 terms; the integers are the `D3D12_FILTER`,
/// `D3D12_TEXTURE_ADDRESS_MODE`, `D3D12_COMPARISON_FUNC` and
/// `D3D12_STATIC_BORDER_COLOR` values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticSampler {
    pub filter: u32,
    /// U, V, W.
    pub address: [u32; 3],
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison: u32,
    pub border: u32,
    pub min_lod: f32,
    pub max_lod: f32,
}

// The floats come from fixed-point fields: never NaN.
impl Eq for StaticSampler {}

impl StaticSampler {
    /// Decodes the four sampler words.
    pub fn from_words(w: [u32; 4]) -> Self {
        let bits = |word: u32, at: u32, n: u32| word >> at & ((1 << n) - 1);
        // wrap, mirror, clamp, mirror once; the half-border modes have no
        // D3D form and become their nearest.
        let address = |m: u32| [1, 2, 3, 5, 3, 5, 4, 5][m as usize];
        let (mag, min, mip) = (bits(w[2], 20, 2), bits(w[2], 22, 2), bits(w[2], 26, 2));
        let reduction = match bits(w[0], 29, 2) {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if mag >= 2 || min >= 2 {
            0x55 | reduction << 7
        } else {
            (min & 1) << 4 | (mag & 1) << 2 | u32::from(mip == 2) | reduction << 7
        };
        let lod = |v: u32| v as f32 / 256.0;
        // Without a mip filter the base level is sampled.
        let (min_lod, max_lod) = if mip == 0 {
            (0.0, 0.0)
        } else {
            (lod(bits(w[1], 0, 12)), lod(bits(w[1], 12, 12)))
        };
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|at| address(bits(w[0], at, 3))),
            mip_lod_bias: ((bits(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0,
            max_anisotropy: 1 << bits(w[0], 9, 3).min(4),
            comparison: bits(w[0], 12, 3) + 1,
            // shortcut: a custom border colour (type 3, a table entry) becomes
            // transparent black; upgrade when a title uses one.
            border: bits(w[3], 30, 2) % 3,
            min_lod,
            max_lod,
        }
    }

    /// Converts this static sampler to a hardware comparison sampler, preserving
    /// its linear/anisotropic filter bits while setting D3D12 comparison reduction.
    pub fn with_comparison(mut self) -> Self {
        self.filter = (self.filter & !0x180) | 0x80;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_comparison_preserves_linear_pcf_and_clears_min_max_reduction() {
        // MIN/MAG/MIP LINEAR, LESS_EQUAL, FILTER_MODE = 0
        let lin_mip_lin = StaticSampler::from_words([0x0000_3092, 0x00c0_0000, 0x1850_0000, 0])
            .with_comparison();
        assert_eq!(lin_mip_lin.filter, 0x95);
        assert_eq!(lin_mip_lin.comparison, 4);

        // MIN/MAG LINEAR, MIP POINT (mip = 1 -> bits 26..27 = 1)
        let lin_mip_pt = StaticSampler::from_words([0x0000_3092, 0x00c0_0000, 0x1450_0000, 0])
            .with_comparison();
        assert_eq!(lin_mip_pt.filter, 0x94);

        // ANISOTROPIC (mag=3, min=3 -> bits 20..23 = 0xF)
        let aniso = StaticSampler::from_words([0x0000_3692, 0x00c0_0000, 0x18f0_0000, 0])
            .with_comparison();
        assert_eq!(aniso.filter, 0xd5);

        // FILTER_MODE = 1 (MINIMUM, bits 29..30 = 1 -> 0x100) must NOT become 0x180 (MAXIMUM)
        let min_mode = StaticSampler::from_words([0x2000_3092, 0x00c0_0000, 0x1850_0000, 0])
            .with_comparison();
        assert_eq!(
            min_mode.filter, 0x95,
            "comparison sampler must clear MINIMUM/MAXIMUM reduction bits (0x180)"
        );

        // FILTER_MODE = 2 (MAXIMUM, bits 29..30 = 2 -> 0x180) must become COMPARISON (0x80)
        let max_mode = StaticSampler::from_words([0x4000_3092, 0x00c0_0000, 0x1850_0000, 0])
            .with_comparison();
        assert_eq!(max_mode.filter, 0x95);
    }
}
