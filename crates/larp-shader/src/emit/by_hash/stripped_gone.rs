// The entries of `by_hash::STRIPPED_GONE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // What in the console code asks for it is the same in each: an `s_cbranch_execz` that the
    // console takes when no lane of the wave is left, in front of scalar code. The console then
    // runs none of it; the stripped form, which needs every lane at the group barriers of its
    // exchanges, walked it with the wave's scalars as they were: scalar loads at offsets taken from
    // group's record offset into s88 before the test at 0x78-0x7c, and behind it 0x84.. loads at
    // s88 + 52 and + 40 and 0x124-0x128 picks a descriptor by a loaded index), and loops on those
    // values to the translation's limit of 4,096 iterations a loop
    // at 0x1624 / 0x1644 behind its body). The offsets are the first branch each program has left
    // the tile's max lane, in front of the `v_readfirstlane_b32` at 0x2e1c / 0x2e20 and the loop
    // 0x2e60-0x2eb4, whose exit test at 0x2e8c lies behind the `s_cbranch_execz` at 0x2e6c; a
    // wave with no lane that walked it could go round to the limit and leave the program before
    // its stores at 0x3814-0x382c.
]
