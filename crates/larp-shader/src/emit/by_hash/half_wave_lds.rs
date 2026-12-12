// The entries of `by_hash::HALF_WAVE_LDS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // the irradiance-probe SH integration: the 64 lanes' SH terms are summed through LDS
    // without a barrier. Every lane writes its terms to four LDS arrays indexed by the lane.
    // Then five rounds, each one block entered by the lanes below K (`v_cmpx_gt_u32` of K and
    // the lane number, then `s_cbranch_execz`: K = 32, 16, 8, 4, 2), and lane 0 last (reads
    // only): lane n reads its own slots and lane n + K's (an address made of the lane number
    // plus K) and writes its own. Every lane of a round is below 32: one host wave. A round
    // needs no order between its lanes (lane n writes only slot n, which no other lane of the round
    // reads: they read slots m and m + K >= K), and the halves meet between rounds, so each round
    // reads what the round before wrote.
    0x0a5d_4f90_47b3_dce4,
]
