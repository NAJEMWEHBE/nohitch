// The entries of `by_hash::STRIPPED_GONE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // What in the console code asks for it is the same in each: an `s_cbranch_execz` that the
    // console takes when no lane of the wave is left, in front of scalar code. The console then
    // runs none of it; the stripped form, which needs every lane at the group barriers of its
    // exchanges, walked it with the wave's scalars as they were: scalar loads at offsets taken from
    // registers or from loaded records the console never reads (a tree-culling pass: 0x58 loads the
    // group's record offset into s88 before the test at 0x78-0x7c, and behind it 0x84.. loads at
    // s88 + 52 and + 40 and 0x124-0x128 picks a descriptor by a loaded index), and loops on those
    // values to the translation's limit of 4,096 iterations a loop
    // (the vector-form decal tile reduction: the loop 0x14d8-0x1680, left only by the tests
    // at 0x1624 / 0x1644 behind its body). The offsets are the first branch each program has left
    // out. The tiled transmission pass (not its first): the skip at 0x2da8, taken when no lane of the march is
    // the tile's max lane, in front of the `v_readfirstlane_b32` at 0x2e1c / 0x2e20 and the loop
    // 0x2e60-0x2eb4, whose exit test at 0x2e8c lies behind the `s_cbranch_execz` at 0x2e6c; a
    // wave with no lane that walked it could go round to the limit and leave the program before
    // its stores at 0x3814-0x382c.
    0xe75ab410050ae3e0, // a vegetation particle spawn (without skips; 4 branches left out)
    0x5c6224a6bc3a4066, // a transmission depth-tile pass (first mip) (without early-outs; 3 branches left out)
    0x9bdd33d77fb8ca0f, // a transmission depth-tile pass (later mips) (without early-outs; 3 branches left out)
    0xe24dff38794241ab, // a sky ambient-map pass (16) (without skips; 5 branches left out)
    0x78c04f8d197a2904, // a sky ambient-map pass (32) (without skips; 6 branches left out)
    0xeae3498e6553afa8, // a raster-classification list count (without skips; 8 branches left out)
    0x058b0f6379a8e312, // a feedback-list pass (without early-outs; 2 branches left out)
    0x5b2ce592c3a5dd09, // a density shadow-map mip pass (without skips; 3 branches left out)
    0xa1f6cdf8874960a9, // an emissive-culling pass (without early-outs; 3 branches left out)
    0xf8f50ab85e7b10bb, // a batch-draw pass (without skips; 18 branches left out)
    0xdf3cf10a274e26ca, // a particle-emit pass (without skips; 10 branches left out)
    0x92c12c7a7d607a9a, // a blur-argument pass (without skips; 4 branches left out)
    0x7c4002c5baa28f33, // a mip-generation pass (non-power-of-two) (without skips; 4 branches left out)
    0x647443e8b7b68415, // a mip-generation pass (power-of-two) (without skips; 4 branches left out)
    0x9d1d228b02e56a96, // a ray-bin offset pass (without skips; 13 branches left out)
    0x2809db6c31de483d, // a ray-bin offset pass (without skips; 13 branches left out)
    0xdd411d22d78b3625, // a ray-binning pass (without skips; 4 branches left out)
    0xbfad8c6743ac5977, // a hair tile classifier (without early-outs; 3 branches left out)
    0xe07a678d3f79d4cd, // an irradiance-probe allocation pass (without skips; 6 branches left out)
    0xe798cc38df9dabc0, // a light-map propagation pass (without skips; 3 branches left out)
    0x119ee96f602f1668, // a quad-merge pass (without early-outs; 2 branches left out)
    0x14264103296aa43a, // a primary-ray allocation pass (without skips; 6 branches left out)
    0x0e90505eff274aa4, // a decal classification pass (without skips; 3 branches left out)
    0x1f1fbd86759b3da2, // the scalar-form decal tile reduction (without skips, scalars followed; 24 branches left out)
    0xb96880482a17f632, // the vector-form decal tile reduction (without early-outs; 2 branches left out)
    0x03e3e26783a5799b, // a ray-budget cull (without early-outs; 3 branches left out)
    0xd2b169b82f67ec5b, // a ray pre-pass (alpha) (without skips, scalars followed; 20 branches left out)
    0x7168dd781ca7efb9, // a ray pre-pass (opaque) (without skips; 54 branches left out)
    0xd7db57731ada919b, // a tiled shadow render, variant 1 (without skips, scalars followed; 316 branches left out)
    0xab5455fc6abb804f, // a tiled shadow render, variant 2 (without skips, scalars followed; 163 branches left out)
    0x191ecaed66eea3b1, // a tiled shadow render, variant 3 (without skips, scalars followed; 161 branches left out)
    0x31d703207b51549a, // a tiled shadow render, variant 4 (without skips, scalars followed; 155 branches left out)
    0x56f3bf2d9388e5a7, // a tiled shadow render, variant 5 (without skips, scalars followed; 280 branches left out)
    0x804b342cb4b9d1e9, // a tiled shadow render, variant 6 (without skips, scalars followed; 145 branches left out)
    0xabd7a22106898c66, // a tiled shadow render, variant 7 (without skips, scalars followed; 300 branches left out)
    0x1d44a723bdebbf27, // a tiled shadow render, variant 8 (without skips, scalars followed; 155 branches left out)
    0xb4b0427232707598, // a tiled shadow render, variant 9 (without skips, scalars followed; 296 branches left out)
    0x240cb516c1af0bc3, // a tiled shadow render, variant 10 (without skips, scalars followed; 153 branches left out)
    0x466ec41d3f9d24c0, // a tiled shadow render, variant 11 (without skips, scalars followed; 280 branches left out)
    0x65de113e23fa4fdd, // a tiled shadow render, variant 12 (without skips, scalars followed; 145 branches left out)
    0x0c028454b58543f0, // a shadow raster clear (without skips; 5 branches left out)
    0xa1bf269d5b19f025, // the ray-tile sort (without skips; 6 branches left out)
    0x5dc3b25986622949, // the tiled transmission pass (wave-wide branches (last resort), without skips, scalars followed; 36 branches left out)
    0x2b17036bf3a1d615, // a tile-neighbourhood classifier (3x3) (without skips; 5 branches left out)
    0xf8a6133bfedc5759, // a tile-neighbourhood classifier (boundary) (without early-outs; 2 branches left out)
    0xb22a16a178976e1b, // a matrix-transpose multiply (without early-outs; 6 branches left out)
    0x89d08e561897d4e5, // a tree-culling pass (imposters only) (local waves (idiom), without early-outs; 2 branches left out)
    0x55679a0547649d0b, // a tree-culling pass (local waves (idiom), without early-outs; 2 branches left out)
    0x369cbe906ea72764, // a visibility pass (wave-wide branches (last resort); 5 branches left out)
    0xb8f3f7979d6bbc50, // the raster-classification writer (without skips; 8 branches left out)
    0xc9da71da40af2e28, // a particle sprite pre-render (without skips; 16 branches left out)
]
