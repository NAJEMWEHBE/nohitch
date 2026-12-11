//! Immediate samplers: the console's four sampler words (the GPU's public
//! `SQ_IMG_SAMP_WORD0-3` layout) as a D3D12 static sampler.
//!
//! Word 0: address modes x, y, z (bits 0-8, 3 each), log2 of the maximum
//! anisotropy (9-11), comparison function (12-14), unnormalized
//! coordinates (15, `FORCE_UNNORMALIZED`: [`unnormalized`]), reduction
//! (29-30: 0 filtering, 1 minimum, 2 maximum). Word 1: minimum and maximum LOD
//! (0-11, 12-23, unsigned 4.8). Word 2: LOD bias (0-13, signed 5.8),
//! secondary LOD bias (14-19, signed 1.4), magnification and minification
//! filters (20-21, 22-23: point, linear, anisotropic point, anisotropic
//! linear), mip filter (26-27: none, point, linear). Word 3: border colour
//! (30-31: transparent black, opaque black, opaque white, custom).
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
        let primary_bias = ((bits(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0;
        // RDNA2 SQ_IMG_SAMP_WORD2[19:14]: LOD_BIAS_SEC, 6-bit signed S1.4 fixed-point.
        let secondary_bias = ((bits(w[2], 14, 6) << 26) as i32 >> 26) as f32 / 16.0;
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|at| address(bits(w[0], at, 3))),
            mip_lod_bias: (primary_bias + secondary_bias).clamp(-16.0, 15.99),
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
    /// its linear/anisotropic filter bits while replacing the reduction with
    /// D3D12 comparison reduction (D3D12 filters have one reduction field).
    pub fn with_comparison(mut self) -> Self {
        self.filter = (self.filter & !0x180) | 0x80;
        self
    }

    /// Alias of [`Self::with_comparison`]: the same sampler as a comparison sampler.
    pub fn compared(self) -> Self {
        self.with_comparison()
    }
}

/// Word 0's `FORCE_UNNORMALIZED` bit (15). Source: the Linux kernel's public
/// AMD register header `drivers/gpu/drm/amd/include/asic_reg/gca/gfx_8_0_sh_mask.h`,
/// `SQ_IMG_SAMP_WORD0__FORCE_UNNORMALIZED_MASK 0x8000` (shift 0xf); the same
/// field is in `gc_9_0_sh_mask.h`. Not confirmed for gfx10.
const FORCE_UNNORMALIZED: u32 = 1 << 15;

/// Whether the four sampler words ask for unnormalized coordinates (word 0
/// bit 15, [`FORCE_UNNORMALIZED`]): the sampling instruction's coordinates are
/// then in texels of the base level, as with the instruction's own `unorm`
/// bit. A D3D12 sampler has no such mode, so the translation divides them by
/// the size of level 0 (`crate::emit::lower`, the sample's coordinates).
/// Limit: whether the bit also forces the base mip level is not verified;
/// the sampler's own mip settings are kept.
pub fn unnormalized(w: [u32; 4]) -> bool {
    w[0] & FORCE_UNNORMALIZED != 0
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_lod_bias_is_decoded_and_added_to_primary() {
        // Word 2: primary LOD_BIAS = -0.5 (-128 in signed 6.8 = 0x3F80),
        // secondary LOD_BIAS_SEC (bits 14..19, signed 1.4 / 16.0) = -1.0 (-16 = 0x30).
        // Combined expected MipLODBias = -1.5.
        let primary = ((-128i32) as u32) & 0x3FFF;
        let secondary = ((-16i32) as u32) & 0x3F;
        let w2 = primary | (secondary << 14) | (3 << 20) | (3 << 22) | (2 << 26);
        let s = StaticSampler::from_words([4 << 9, 0x00C0_0000, w2, 0]);
        assert!((s.mip_lod_bias - (-1.5)).abs() < 1e-4, "expected -1.5, got {}", s.mip_lod_bias);
        assert_eq!(s.filter, 0x55);
        assert_eq!(s.max_anisotropy, 16);

        // Positive secondary bias: +0.5 (+8 in signed 1.4 = 0x08) with primary 0.0 -> +0.5.
        let w2_pos = (8u32 << 14) | (1 << 20) | (1 << 22) | (2 << 26);
        let s_pos = StaticSampler::from_words([0, 0x00C0_0000, w2_pos, 0]);
        assert!((s_pos.mip_lod_bias - 0.5).abs() < 1e-4, "expected 0.5, got {}", s_pos.mip_lod_bias);
    }

    #[test]
    fn word_0_bit_15_asks_for_unnormalized_coordinates() {
        assert!(unnormalized([0x8000, 0, 0, 0]));
        assert!(unnormalized([0x8092, 0x00c0_0000, 0x1850_0000, 0]));
    }

    #[test]
    fn other_sampler_words_keep_normalized_coordinates() {
        // Clamp to the last texel on x, y and z, bilinear, a mip range.
        assert!(!unnormalized([0x92, 0x00c0_0000, 0x1850_0000, 0]));
        // Every other bit of every word set.
        assert!(!unnormalized([!0x8000, !0, !0, !0]));
    }

    #[test]
    fn the_bit_changes_nothing_else_of_the_host_sampler() {
        let plain = StaticSampler::from_words([0x92, 0x00c0_0000, 0x1850_0000, 0]);
        let unnormalized = StaticSampler::from_words([0x8092, 0x00c0_0000, 0x1850_0000, 0]);
        assert_eq!(plain, unnormalized);
    }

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

    #[test]
    fn comparison_replaces_the_reduction() {
        // Linear minification and magnification, minimum reduction.
        let s = StaticSampler::from_words([1 << 29, 0, 1 << 20 | 1 << 22, 0]);
        assert_eq!(s.filter & 0x180, 0x100);
        assert_eq!(s.compared().filter, s.filter & !0x180 | 0x80);
        // A filtering sampler only gains the comparison bit.
        let plain = StaticSampler::from_words([0, 0, 1 << 20, 0]);
        assert_eq!(plain.compared().filter, plain.filter | 0x80);
    }
}
