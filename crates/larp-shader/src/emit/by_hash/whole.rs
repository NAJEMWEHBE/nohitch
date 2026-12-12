// The entries of `by_hash::WHOLE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // The program (8 x 8 threads: one 8 x 8-pixel tile per console wave).
    // The wave is the tile, and its 64 lanes are also 64 workers on a list:
    // - six reductions over all 64 lanes (EXEC opened to the whole wave, DPP rows of
    //   `v_min_f32` / `v_max_f32`, `v_permlanex16_b32`, `v_readlane_b32` of lanes 32 and 0):
    //   the minimum and maximum of the tile's positions, its bounding box.
    // - lane n tests list entries n, n + 64, ... against that box (`v_mbcnt` of -1 is the
    //   lane's number, a `v_cmpx` against the count, a step of 64), a loop the wave leaves
    //   together (an `s_cbranch_scc1` on a mask operation).
    // - `s_bcnt1_i32_b64` of masks as "some pixel of the tile" / "every pixel of the tile"
    //   choosing the path of the whole tile, throughout the program.
    // - the tile's results go out through first-lane atomics (`buffer_atomic_add`,
    //   `buffer_atomic_umax`) with counts over the tile's lanes, and through LDS.
    // Each host wave on its own gives the upper four rows of the tile their own box, tested
    // by lanes 32-63 against entries 32-63 only, and two paths through one tile.
    (0x0a5ecfee6b79e13b, Rule::WaveWide),
    // The tiled shadow programs. A thread group is one
    // tile of the tile list (8 x 16 or 16 x 16 threads: two or four console waves); the code
    // steers the filtering of a wave's block of pixels by what its 64 lanes hold together,
    // HLSL's wave operations expanded by the console compiler (each program repeats them per
    // cascade):
    // - "every lane's three weights are 1.0": `v_cmp_eq_f32` x 3, `s_and_b64`,
    //   `s_xor_b64 .., exec`, `s_bcnt1_i32_b64` and `s_cselect_b32 .., 0, 1`, a scalar that
    //   later opens a path for the whole wave (`s_cbranch_vccz`); in fa0bd10a35bfef3c the
    //   count is branched on at once;
    // - "every lane holds the first lane's value": `v_readfirstlane_b32`, `v_cmp_eq_f32`,
    //   `s_xor_b64 .., exec`, `s_bcnt1_i32_b64`, `s_cbranch_scc0`: unless they do, all the
    //   wave's lanes take the wide filter, whose result replaces the narrow one's also in the
    //   lanes that agreed;
    // - "some lane's sample is below 0": `v_cmp_gt_f32`, `s_bcnt1_i32_b64 .., vcc`,
    //   `s_cbranch_scc0` around code that every lane left in EXEC then runs;
    // - the wave's least and greatest depth ratio: `v_min_f32` / `v_max_f32` rows,
    //   `v_permlanex16_b32`, `v_readlane_b32` at lanes 32 and 0, compared to pick one path
    //   for the wave;
    // - "some lane has it set": `s_bcnt1_i32_b64 .., vcc` and `s_cbranch_scc0` before the
    //   wave's first lane sets bit 14 of the tile's word.
    // A half-wave deciding these for its 32 lanes gives the two halves of a block different
    // filters. Not every lane reaches them (pixels off the target are masked at the start,
    // lanes outside a cascade inside its code), and the console waves of a group branch on
    // them each for itself, so the halves cannot meet at a group barrier either.
    (0xf133e35efed2a48a, Rule::LanePairs),
    (0x20b78ee12ecdb57d, Rule::LanePairs),
    (0xce79e9eba7ae0348, Rule::LanePairs),
    (0xfa0bd10a35bfef3c, Rule::LanePairs),
    // Two more of the same family: 922e1d0ee1e19a85 and
    // be6ce5d849d51127. Like the four above: 8 x 16 threads (two console waves), each lane
    // two pixels of the tile, no LDS, no `s_barrier`, the waves' only shared store the first
    // lane's tile word. Their wave-wide values are the same kinds, at the first cascade's
    // copy:
    // - "every lane's three weights are 1.0": `v_cmp_eq_f32 .., 1.0` x 3 to
    //   `s_cselect_b32 .., 0, 1`, made a mask and branched on (`s_cbranch_vccz`); be6c, like
    //   20b78ee12ecdb57d, has none;
    // - "every lane holds the first lane's value", with the wide filter after it (only the
    //   shadow factor; the colour comes after);
    // - "some lane's sample is below 0";
    // - the wave's least and greatest depth ratio (`v_readlane_b32` at lanes 32 and 0). It
    //   decides whether the second pixel's filter runs;
    // - "some lane has it set" before the first lane sets bit 14 of the tile's word.
    // Their other first-lane reads are of the tile's record, of the tile's flag loaded at the
    // tile's scalar coordinates and of values made of scalars.
    (0x922e1d0ee1e19a85, Rule::LanePairs),
    (0xbe6ce5d849d51127, Rule::LanePairs),
    // Twelve more tiled shadow render variants of the same family as the six above: they get
    // `Rule::LanePairs` for the same reason — each console wave makes wave-wide decisions that
    // steer its block's filter and diverge from sibling waves in the group, so half-wave
    // exchange barriers cannot safely sit inside wave-divergent branches, whereas lane pairs
    // keeps each console wave whole without group barriers. Controlled by
    // `LARP_TILED_SHADOW_LANE_PAIRS` (default on; `0` turns this rule off for these twelve).
    (0xd7db57731ada919b, Rule::LanePairs),
    (0xab5455fc6abb804f, Rule::LanePairs),
    (0x191ecaed66eea3b1, Rule::LanePairs),
    (0x31d703207b51549a, Rule::LanePairs),
    (0x56f3bf2d9388e5a7, Rule::LanePairs),
    (0x804b342cb4b9d1e9, Rule::LanePairs),
    (0xabd7a22106898c66, Rule::LanePairs),
    (0x1d44a723bdebbf27, Rule::LanePairs),
    (0xb4b0427232707598, Rule::LanePairs),
    (0x240cb516c1af0bc3, Rule::LanePairs),
    (0x466ec41d3f9d24c0, Rule::LanePairs),
    (0x65de113e23fa4fdd, Rule::LanePairs),
    // The program (64 x 1 x 1: an 8 x 8 pixel tile). Near the start a scalar holds the
    // number of lanes inside the target (`s_bcnt1_i32_b64` of EXEC after the bounds test).
    // Each round of the decal loop takes the lowest decal of every lane's own mask and asks
    // whether the whole tile is on one decal: it reads the first lane's decal number
    // (`s_ff1_i32_b64`, `v_readlane_b32`), counts the lanes that hold the same, and makes
    // "all the same" (count == the lanes inside the target) and "not" into two masks. Every
    // sample of the decal's textures goes by them (`s_andn2_b64 vcc, exec, ..`,
    // `s_cbranch_vccnz`): `image_sample` with the tile's derivatives when the tile is on one
    // decal, `image_sample_l` at the level `v_cndmask_b32 .., 0, -1.0, ..` gives when it is
    // not. Half a tile on one decal is no tile on one decal.
    (0xc4183d3cbee28e8e, Rule::ConsoleBranches),
    // The program (64 x 1 x 1). The whole tile goes by its first lane's
    // records: it reads a loaded word and two bit fields of the pixel's own at the first lane
    // inside the target (`s_ff1_i32_b64` of EXEC, `v_readlane_b32`), and the scalar loads
    // that serve every lane are indexed with them; it counts the lanes inside the target and
    // each round of the decal loop compares that with the count of lanes still there for the
    // same two masks as the vectorized program. The upper half-wave's first lane is lane 32,
    // another pixel with other data.
    (0xe4a9f58e3acfcf7b, Rule::ConsoleBranches),
    // The program (4 x 4 x 4). Each step of the march (left when no lane is still
    // marching: SCC of an `s_andn2_b64`) ORs the two words of light bits the lanes loaded for
    // their own cells over the wave (DPP ORs, `v_permlanex16`, `v_readlane` 32 and 0) and
    // walks the bits of the OR: every lane in EXEC adds every light of the walk to its sums,
    // whether its own word has that bit or not. A half-wave's OR leaves out the lights only
    // the other half has.
    (0x136986812880cead, Rule::ConsoleBranches),
    // The program (64 x 1 x 1). Thread t holds bin 64 g + t and its two
    // counts. Their exclusive prefix sums over the 64 lanes (DPP row sums, `v_permlanex16`,
    // `v_readlane` 31 into lanes 32-63); then lane 63 alone (`v_cmpx_eq_u32 exec, 63` of the
    // lane number) adds the wave's totals, its prefix plus its count, to two counters
    // (`buffer_atomic_add`); `v_readlane_b32 .., 63` gives what the counters held to every
    // lane, and a bin's offset is that plus its prefix. A lower half-wave has no lane 63, and
    // an upper one's prefixes and totals leave out the lower half's counts.
    (0x8dd8d739047fe557, Rule::ConsoleBranches),
    // The program (4 x 4 x 4, one voxel a lane). As the density program: it ORs the lanes'
    // word masks over the wave and, once per word, their light bits; the walk adds each
    // light of the OR to the sums of every lane in EXEC.
    (0xce2378e5e8711aad, Rule::ConsoleBranches),
    // A particle light-atlas pass (64 x 1 x 1). Wave-wide values: the minimum and maximum of the
    // lanes' z-bin bounds (`WaveActiveMin` / `Max` expanded, into scalars) give the words of
    // the light mask to walk and, per word, the bits inside the bounds; the OR of the lanes'
    // mask words ANDed with those bits is walked bit by bit, each lane working at its own
    // bits. The minimum, maximum and OR are used as data, so each must be the console wave's:
    // both host waves give theirs where every thread stands (the skips and the branches
    // around the word loop taken by the console wave). The skip in front of the word loop is
    // kept: the word loop is left only by a `v_cmp_eq_u32` on VCC and an `s_cbranch_vccz`
    // back to its head, which needs a lane in EXEC. The other first-lane reads are of values
    // made of scalars (light records read with `s_buffer_load`, squared, normalised and
    // converted in VGPRs).
    (0x2561_af95_77c4_7289, Rule::WaveWideMade),
    // The program (8 x 8 x 1). Wave-wide values: the OR over the wave of
    // the lanes' probe-mask words (`WaveActiveBitOr` expanded, over a word loop of two
    // rounds), whose set bits the wave walks with every lane in EXEC blending each probe
    // whether or not its own word has the bit. A lane's result depends on the words of all 64
    // lanes of its tile: the two host waves OR their halves' words where every thread stands.
    // The other first-lane reads in the loops are of values made of scalars.
    (0xb795_3a05_b189_dfc1, Rule::WaveWideMade),
    // The program (4 x 4 x 4). The wave is used as 64 workers: lane n tests
    // light base + n against the bounds of the group's 4 x 4 x 4 block, built from the first
    // lane's position; the lanes' answers are read as one 64-bit number (the lower 32 lanes'
    // in one scalar, the upper 32 lanes' in the next), and every lane then tests each light
    // that number names against its own cluster. A host wave on its own would see only the
    // 32 lights its own lanes tested: both halves give their 32 bits where every thread
    // stands, and the first lane's position comes from the half that holds it. The block's
    // extents and each light's record are made of scalars.
    (0xd3e5_b737_ea7c_c150, Rule::WaveWideMade),
    // The program (64 x 1 x 1: one console wave per group, one lane per texel of
    // a probe's 8 x 8 map).
    // - Volume loops (six wave ORs, each inside a loop over two z layers): the OR over the
    //   wave of the lanes' cell masks (`image_load` per lane; EXEC opened to the whole wave,
    //   DPP `v_or_b32` rows, `v_permlanex16_b32`, `v_readlane_b32 ... 32` and `... 0`), whose
    //   bits the wave then walks (`v_readfirstlane_b32`, `s_ff1_i32_b32`, an `s_xor_b32` that
    //   clears the bit, until one bit is left) with EVERY lane in EXEC weighing every volume
    //   found: there is no test of the lane's own bit, so a lane's result depends on the other
    //   lanes' cells. The OR is taken where only the lanes inside the volume grid run, behind
    //   `s_cbranch_execz` skips and the branches between them.
    // - Light loops (three wave ORs; eight rounds): each lane works only at its own bits (a
    //   `v_and_b32` of the walked mask with its own, then `v_cmpx_ne_u32`), but they stand
    //   inside the regions above.
    // On the console the wave stands at each OR as long as one lane is in it, so the OR has the
    // whole wave's bits. Here the 42 branches around these places are
    // taken by the whole console wave: both host waves vote, walk the region together (lanes
    // outside EXEC under their guard, as on the console), and exchange the OR and the loop's
    // first-lane reads. Every loop with an exchange in it is bounded by
    // its code, whatever the data: 2 or 8 rounds outside, and inside, a walk over the bits of a
    // 32-bit OR that stops when one bit is left (33 rounds at most, even for a zero). No lane
    // ends before the last exchange (the program's only two ends come after the last
    // meeting).
    (0xa53a_7977_fe76_2268, Rule::WaveWide),
    // The next program: the same code in another layout (six volume ORs, three light ORs;
    // loops bounded as in the program above: two and eight rounds, bit walks of 32-bit ORs),
    // 41 branches taken by the wave. Its only end comes after the last meeting.
    (0xbe14_e72d_8636_2031, Rule::WaveWide),
    // The program (64 x 1 x 1: one 8 x 8 half-resolution tile per console wave).
    // Wave-wide values:
    // - The class loop over up to four gather4 samples: a lane whose class & 12 is 4 writes
    //   LDS[0] and every other lane still in the loop reads it, so the tile stops at the first
    //   round in which any of its lanes found that class. The wave leaves when no lane is
    //   still in the loop (SCC of `s_andn2_b64 .., exec`) or after four rounds. LDS[0] needs
    //   both host waves at the barriers around that write and read in every round, and a host
    //   wave leaving on its own lanes alone (none of its 32 left in the loop) would stand at
    //   the barriers after the loop while the other is still at those, and the two would come
    //   to the exchanges after it (the tile's appends) having passed different numbers.
    // - The branches around the loop and LDS[1] (set before the loop, read after it): "some
    //   lane of the tile in bounds" and "some lane gathered a value that is not 0 and has bit
    //   2 clear". A half-wave with none would skip the barriers the other half stands at.
    // The tile's appends (at two offsets of the table, the second by LDS[0]) are made by lane
    // 0 alone (EXEC: lane 0, with LDS[1] set), with counts of 1, 2, 4, 8, 1 and 4, their
    // returns given to the wave by `v_readfirstlane_b32`. ConsoleBranches and not WaveWide:
    // only with its rules is the loop's last block taken as reached by the lanes still in the
    // loop after the first round, so that the loop's exit becomes one the wave takes. The
    // only loop is bounded by its code, whatever the data: four rounds (a counter from 0 and
    // an `s_cmp_gt_i32 .., 3`). The program's only end comes after the last exchange.
    (0x2cc4_c197_ee29_e291, Rule::ConsoleBranches),
    // The program (8 x 8 x 1: one console wave, one 8 x 8-pixel tile). Wave-wide
    // values: the tile's sums over all 64 lanes (two reductions: DPP rows of `v_add_f32`,
    // `v_permlanex16_b32`, `v_readlane_b32` of lanes 32 and 0). The skip in front of the
    // final block is kept: EXEC there is the lane whose x and y are the bytes of the tile's
    // max word LDS[0], so at most one lane. A wave without it skips the block as the
    // console's does; otherwise that lane alone runs it, and the block's
    // `v_readfirstlane_b32` reads it. In the forms that leave skips out, a wave with no lane
    // walked the block's loop, whose exit test lies behind an `s_cbranch_execz`, to the
    // iteration limit and left the program before its stores. A wave with no lane at the
    // skip in front of the light loop would go round that loop the same way: its only exit,
    // an `s_cbranch_vccz`, needs a lane in EXEC.
    (0x6f22_5b64_1c5b_0708, Rule::WaveWide),
    // The program (8 x 8 x 1: one lane per water tile). Its wave-wide values are the two
    // reservations of its tile lists alone (tiles with no local light, the count at byte 0 of
    // the record buffer, and the others, the count at byte 32): the first lane of the list's
    // lanes adds their number (`s_bcnt1_i32_b64`, `buffer_atomic_add`), every lane takes that
    // base (`v_readfirstlane_b32`) plus its own place among them (`v_mbcnt`), and stores its
    // tile there. Its one other first-lane read is of a value made of scalars.
    // Its first form, with the lane masks and the base exchanged between the two host waves
    // behind the per-lane cluster loop, lost tiles on native Windows D3D12:
    // the transmission target was black in blocks of 8 x 4 tiles on
    // this program's group grid, one host wave's tiles of one list, differing from frame to
    // frame. Under vkd3d-proton the same form lost none.
    (0x1aa2_47ed_3653_b616, Rule::LocalWaves),
]
