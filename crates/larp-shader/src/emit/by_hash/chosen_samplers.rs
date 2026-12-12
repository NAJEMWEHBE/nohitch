// The entries of `by_hash::CHOSEN_SAMPLERS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // What the console code does (a deferred textured pixel shader, 006267451f43e7de): an
    // `s_buffer_load_dword` of a constant, an `s_cmp_lg_u32` of it with 1.0, `s_cbranch_scc1`;
    // with the constant 1.0 one arm sets the sampler's first word to clamp to the last texel on
    // x, y and z, else the other sets it to wrap; after the join `s_mov_b32` sets the other
    // three words, and the `image_sample` reads the four as its sampler. A scalar branch: the
    // whole wave samples with one of the two. Each place the rule finds is a branch, then the
    // sample that reads the joined sampler, where the arms hold nothing else (in some programs
    // the compare with 1.0 comes earlier). The programs choose more samplers so with each arm
    // loading the texture's descriptor too: 101 places in the 40.
    0x925d917ce78662eb, // a cascade-shadow domain shader
    0xefce39ec51c443c0, // a terrain domain shader
    0xf4fd42dc10ebd74d, // a terrain domain shader
    0x028198219db43888, // a mirror-reflection pixel shader
    0x386771306a526f9e, // a mirror-reflection pixel shader
    0x433fb2aeec8a63f2, // a mirror-reflection pixel shader
    0x4909ccd69ef29ded, // a mirror-reflection pixel shader
    0x6c3a24ab3406c760, // a mirror-reflection pixel shader
    0x95d14fac2a5b5840, // a mirror-reflection pixel shader
    0xcbfeba8fce1dd1ae, // a mirror-reflection pixel shader
    0x023e53b08ce01357, // a puddle pixel shader
    0x5a94c88f2ee40bc8, // a puddle pixel shader
    0x86c214405bf22736, // a puddle pixel shader
    0xa7dc32bf2185e215, // a puddle pixel shader
    0xbc78a82ba2382a71, // a puddle pixel shader
    0xd54ba0ff001dabdd, // a puddle pixel shader
    0x006267451f43e7de, // a deferred textured pixel shader
    0x103ee468bb36e9f7, // a deferred textured pixel shader
    0x45fa76191e66c3ce, // a deferred textured pixel shader
    0x481ab63a1473061d, // a deferred textured pixel shader
    0x54fac5d3e86f9aa3, // a deferred textured pixel shader
    0x70b1e733c912c8e9, // a deferred textured pixel shader
    0x7da1402abc1d4af4, // a deferred textured pixel shader
    0x91321f9948435001, // a deferred textured pixel shader
    0xce86cdeea9f1b2c7, // a deferred textured pixel shader
    0xf70d4e2a8eb354a6, // a deferred textured pixel shader
    0x17cb5f1075a00ef9, // a lit textured pixel shader
    0x5ff5fd0611b044d1, // a lit textured pixel shader
    0x70cb520ef8275799, // a lit textured pixel shader
    0x71f318decc1233b0, // a lit textured pixel shader
    0xbb23eaac564f1d86, // a lit textured pixel shader
    0xc8bf259e98736faf, // a lit textured pixel shader
    0xd7f87775f42fab9f, // a lit textured pixel shader
    0x36fcfa1f850bdcf1, // a lit reflection-map pixel shader
    0x4336a35992d1fa4b, // a lit reflection-map pixel shader
    0x58899977d59e95c9, // a lit reflection-map pixel shader
    0x676c77fe81c73ce6, // a lit reflection-map pixel shader
    0x8f0871129b4f3061, // a lit reflection-map pixel shader
    0xcbf2f85a3c0e5043, // a lit reflection-map pixel shader
    0xe2f95452ecaeb5e6, // a lit reflection-map pixel shader
]
