// The entries of `by_hash::IDLE_LDS_READS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    //   three of four lanes at the second reduction (0x510-0x550 / 0x464-0x4ac), and every
    //   lane but thread 0 at 0x5dc / 0x534.
    //   reads of the 8 x 8 cache (0x67c-0xb5c), and every lane but thread 0 at 0x1fc0.
    //   under EXEC as a guard.
    //   that are not in it (their address register holds a gathered value's bits), and every
    //   lane but thread 0 at the read at 0x758 behind it.
    //   `v_cmpx_eq_u32` on the lane's coordinate bits narrows in front of an `s_cbranch_execz`
    //   the translation leaves out (0xf4 / 0xf8 with the reads 0x11c-0x188, 0x1e4 / 0x1e8 with
    //   0x22c-0x254, 0x2cc / 0x2d0 with 0x318-0x348); the address registers are made under the
    //   same mask, and a lane outside it holds a float's bits there: an NVIDIA card with its
    //   shader error reporting on stops the program at such a read ("Out-Of-Range Address").
    // The other programs that read LDS in a form with skips or early-outs left out and have no
    // replacement shader: the same holds for each (every `ds_read` behind a branch left out is
    // reached by the lanes the console kept from it), the places not listed one by one.
]
