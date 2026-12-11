// The entries of `by_hash::CHOSEN_SAMPLERS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // What the console code does (a deferred textured pixel shader, 006267451f43e7de): `s_buffer_load_dword s0`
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
    0x925d917ce78662eb, // a cascade-shadow domain shader (0x1800 -> 0x182c)
    0xefce39ec51c443c0, // a terrain domain shader (0x15b4 -> 0x15e8)
    0xf4fd42dc10ebd74d, // a terrain domain shader (0x15b4 -> 0x15e8)
    0x028198219db43888, // a mirror-reflection pixel shader (0x2e8 -> 0x318)
    0x386771306a526f9e, // a mirror-reflection pixel shader (0x23c -> 0x26c)
    0x433fb2aeec8a63f2, // a mirror-reflection pixel shader (0x270 -> 0x29c)
    0x4909ccd69ef29ded, // a mirror-reflection pixel shader (0x344 -> 0x374)
    0x6c3a24ab3406c760, // a mirror-reflection pixel shader (0x26c -> 0x2a8)
    0x95d14fac2a5b5840, // a mirror-reflection pixel shader (0x23c -> 0x26c)
    0xcbfeba8fce1dd1ae, // a mirror-reflection pixel shader (0x23c -> 0x268)
    0x023e53b08ce01357, // a puddle pixel shader (0x1dc -> 0x210)
    0x5a94c88f2ee40bc8, // a puddle pixel shader (0x208 -> 0x244)
    0x86c214405bf22736, // a puddle pixel shader (0x1f0 -> 0x218, 0xe40 -> 0xe70)
    0xa7dc32bf2185e215, // a puddle pixel shader (0x214 -> 0x248, 0xe24 -> 0xe58)
    0xbc78a82ba2382a71, // a puddle pixel shader (0x1f0 -> 0x218, 0xe40 -> 0xe70)
    0xd54ba0ff001dabdd, // a puddle pixel shader (0x210 -> 0x24c)
    0x006267451f43e7de, // a deferred textured pixel shader (0x23c -> 0x26c)
    0x103ee468bb36e9f7, // a deferred textured pixel shader (0x2e8 -> 0x318)
    0x45fa76191e66c3ce, // a deferred textured pixel shader (0x23c -> 0x26c)
    0x481ab63a1473061d, // a deferred textured pixel shader (0x344 -> 0x374)
    0x54fac5d3e86f9aa3, // a deferred textured pixel shader (0x26c -> 0x2a8)
    0x70b1e733c912c8e9, // a deferred textured pixel shader (0x344 -> 0x374)
    0x7da1402abc1d4af4, // a deferred textured pixel shader (0x23c -> 0x268)
    0x91321f9948435001, // a deferred textured pixel shader (0x270 -> 0x29c)
    0xce86cdeea9f1b2c7, // a deferred textured pixel shader (0x23c -> 0x26c)
    0xf70d4e2a8eb354a6, // a deferred textured pixel shader (0x2e8 -> 0x318)
    0x17cb5f1075a00ef9, // a lit textured pixel shader (0x378 -> 0x3a0, 0x73c -> 0x768, 0xe34 -> 0xe68)
    0x5ff5fd0611b044d1, // a lit textured pixel shader (0x224 -> 0x250)
    0x70cb520ef8275799, // a lit textured pixel shader (0x254 -> 0x290)
    0x71f318decc1233b0, // a lit textured pixel shader (0x224 -> 0x258)
    0xbb23eaac564f1d86, // a lit textured pixel shader (0x23c -> 0x26c)
    0xc8bf259e98736faf, // a lit textured pixel shader (0x360 -> 0x39c, 0xe44 -> 0xe78)
    0xd7f87775f42fab9f, // a lit textured pixel shader (0x250 -> 0x27c)
    0x36fcfa1f850bdcf1, // a lit reflection-map pixel shader (0x1b0 -> 0x1d8, 0x264 -> 0x290)
    0x4336a35992d1fa4b, // a lit reflection-map pixel shader (0x2b4 -> 0x2e0, 0x3dc -> 0x40c)
    0x58899977d59e95c9, // a lit reflection-map pixel shader (0x24c -> 0x278, 0x358 -> 0x384)
    0x676c77fe81c73ce6, // a lit reflection-map pixel shader (0x1d8 -> 0x200, 0x2d8 -> 0x304)
    0x8f0871129b4f3061, // a lit reflection-map pixel shader (0x1d8 -> 0x200, 0x2d8 -> 0x304)
    0xcbf2f85a3c0e5043, // a lit reflection-map pixel shader (0x1d8 -> 0x200, 0x2d8 -> 0x304)
    0xe2f95452ecaeb5e6, // a lit reflection-map pixel shader (0x1e8 -> 0x210, 0x350 -> 0x37c)
]
