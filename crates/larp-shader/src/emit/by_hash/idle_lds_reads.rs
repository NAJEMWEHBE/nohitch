// The entries of `by_hash::IDLE_LDS_READS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // - The four mip-scan passes: the lanes with an odd x or y at the reads of the 2 x 2 reduction
    //   (0x3d4-0x43c in the first, 0x338-0x398 in the other three; the addresses are made under the
    //   same mask: v19 at 0x424 of the first still holds a gathered texel in the other lanes),
    //   three of four lanes at the second reduction (0x510-0x550 / 0x464-0x4ac), and every
    //   lane but thread 0 at 0x5dc / 0x534.
    // - a temporal-resolve pass with frame statistics: the lanes without work (s6 at 0x520) at the
    //   reads of the 8 x 8 cache (0x67c-0xb5c), and every lane but thread 0 at 0x1fc0.
    // - a hair shadow-mask pass: the read at 0x7ad8, which the wave-wide branches keep
    //   under EXEC as a guard.
    // - an opaque tiling pass: in the class loop the read of LDS[0] at 0x49c by the lanes
    //   that are not in it (their address register holds a gathered value's bits), and every
    //   lane but thread 0 at the read at 0x758 behind it.
    0x3c196d81eca7ff15, // mip-scan pass 0
    0xacf14a70f37fb012, // mip-scan pass 1
    0xf79824724d8e2daf, // mip-scan pass 2
    0xf0aa2b1e79275592, // mip-scan pass 3
    0x71883e40620a567a, // a temporal-resolve pass with frame statistics
    0x0a5ecfee6b79e13b, // a hair shadow-mask pass
    0x2cc4c197ee29e291, // an opaque tiling pass
    // - a density shadow-map mip pass: three reductions through LDS, each under an EXEC that a
    //   `v_cmpx_eq_u32` on the lane's coordinate bits narrows in front of an `s_cbranch_execz`
    //   the translation leaves out (0xf4 / 0xf8 with the reads 0x11c-0x188, 0x1e4 / 0x1e8 with
    //   0x22c-0x254, 0x2cc / 0x2d0 with 0x318-0x348); the address registers are made under the
    //   same mask, and a lane outside it holds a float's bits there: an NVIDIA card with its
    //   shader error reporting on stops the program at such a read ("Out-Of-Range Address").
    0x5b2ce592c3a5dd09, // a density shadow-map mip pass
    // The other programs that read LDS in a form with skips or early-outs left out and have no
    // replacement shader: the same holds for each (every `ds_read` behind a branch left out is
    // reached by the lanes the console kept from it), the places not listed one by one.
    0x03e3e26783a5799b, // a ray-budget cull
    0x119ee96f602f1668, // a quad-merge pass
    0x55679a0547649d0b, // a tree-culling pass
    0x647443e8b7b68415, // a mip-generation pass (power-of-two)
    0x7168dd781ca7efb9, // a ray pre-pass (opaque)
    0x78c04f8d197a2904, // a sky ambient-map pass (32)
    0x7c4002c5baa28f33, // a mip-generation pass (non-power-of-two)
    0x89d08e561897d4e5, // a tree-culling pass (imposters only)
    0xd2b169b82f67ec5b, // a ray pre-pass (alpha)
    0xdd411d22d78b3625, // a ray-binning pass
    0xdf3cf10a274e26ca, // a particle-emit pass
    0xe24dff38794241ab, // a sky ambient-map pass (16)
    0xeae3498e6553afa8, // a raster-classification list count
    0xe798cc38df9dabc0, // a light-map propagation pass
    0xf8f50ab85e7b10bb, // a batch-draw pass
]
