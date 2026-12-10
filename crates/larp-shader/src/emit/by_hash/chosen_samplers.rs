// The entries of `by_hash::CHOSEN_SAMPLERS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // of a constant (0x214), `s_cmp_lg_u32 s0, 1.0` (0x238), `s_cbranch_scc1` (0x23c); with the
    // constant 1.0 the arm at 0x240 sets s0 = 0x92 (clamp to the last texel on x, y and z), else the
    // one at 0x248 sets s0 = 0 (wrap); after the join (0x250) `s_mov_b32` sets s1..s3 = 0x00c00000,
    // 0x18500000, 0, and the `image_sample` at 0x26c reads s[0:3] as its sampler. A scalar branch:
    // the whole wave samples with one of the two. The places in each entry: the branch, then the
    // sample that reads the joined sampler, where the arms hold nothing else (the compare with 1.0
    // comes earlier at some: 4336a35992d1fa4b 0x324 for 0x3dc, 17cb5f1075a00ef9 0x4b4 for 0x73c,
    // e2f95452ecaeb5e6 0x25c for 0x350). The programs choose more samplers so with each arm loading
    // the texture's descriptor too (006267451f43e7de 0x69c -> 0x6dc, 0x14c4 -> 0x1504): 101 places
    // in the 40.
]
