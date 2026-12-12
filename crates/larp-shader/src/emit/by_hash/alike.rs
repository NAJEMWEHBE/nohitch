// The entries of `by_hash::ALIKE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // the irradiance-probe SH integration (64 x 1 x 1, one lane per sample of the probe's
    // 8 x 8 map). Every `v_readfirstlane_b32` reads the probe's own data, the same in every
    // lane: reciprocals of scalars, records loaded at an index made of scalars (a scalar moved
    // into a vector register and used as a typed-buffer index), the probe's position, the
    // direction to each neighbour, and the address made of the de-ringing loop's counter. The
    // branches around them test masks made of scalars (`s_cselect_b64 s, exec, 0` of an
    // `s_cmp`, or a compare of a scalar with 0) or the exchanged minimum and the loop counter
    // (the de-ringing loop runs six rounds at most, two group barriers each).
    0x0a5d_4f90_47b3_dce4,
    // The two irradiance-probe shading passes ([`WHOLE`]): reciprocals and records of the
    // probe read through `v_readfirstlane_b32` in the first block, and the
    // scalar branches inside the wave-wide regions (the walks over the ORs' bits) which the
    // wave takes together and around which the halves meet.
    0xa53a_7977_fe76_2268,
    0xbe14_e72d_8636_2031,
]
