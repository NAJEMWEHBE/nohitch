// The entries of `by_hash::CODE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// Every word here is ours: an entry covers only the instructions it changes, and the rest of
// the program stays as the title's files hold it on the user's machine (CONTRIBUTING.md,
// "Clean-Room & Legal Boundary"). Where a comment names a console instruction, it is the one
// the entry's word replaces.
&[
    // The heap defragmentation compute program: thread groups of 128, two console waves, LDS.
    //
    // What the program does, between its `s_barrier`s (LDS offsets in bytes):
    //   0x000-0x0b0  thread 0 zeroes LDS[0], [4], [8] and copies six constants to [12]..[32].
    //   0x0b4-0x5e4  the scan. Threads 0..63 (console wave 0) walk the heap's blocks up from the
    //                first (LDS[20]) and list the free ones of two units or more: tag word to
    //                LDS[0x2024 + 4n], footer offset to LDS[0x3024 + 4n], count in LDS[4].
    //                Threads 64..127 (wave 1) walk down from the last block's footer (LDS[16])
    //                and list the used ones: tag word to LDS[0x24 + 4n], header offset to
    //                LDS[0x1024 + 4n], count in LDS[0].
    //   0x5e8-0x618  thread 0 clamps both counts to the lists' capacity (LDS[12]).
    //   0x61c-0x8f4  every thread t takes the used blocks t, t + 128, ... and looks for room in
    //                the free blocks in list order, claiming it with a compare-and-store on the
    //                free block's word; a block that found room takes a slot of the output with
    //                an atomic add on LDS[8].
    //   0x8f8-0xa68  per thread: the lists' tags written back to the heap.
    //   0xa6c-       thread 0 writes (LDS[8], 1, 1), the number of moves, to a buffer of its
    //                own (by its shape the arguments of a later dispatch).
    //
    // What the two console waves of a group share through LDS. In the scan: nothing but the
    // constants thread 0 wrote before the first barrier. Wave 0 reads and writes LDS[4] and the
    // lists at 0x2024 and 0x3024 only; wave 1 LDS[0] and the lists at 0x24 and 0x1024 only.
    // After the barrier at 0x5e4 they share everything, and the program is written for that: the
    // counts and the lists are only read except the free blocks' words, which change by
    // compare-and-store alone, and LDS[8], by atomic add alone. No lane relies on what another
    // lane of its wave did an instruction earlier, so from 0x5e4 on the program is right a lane
    // at a time, as every multi-wave program with LDS is translated; the order in which threads
    // win a free block or an output slot is as open on the console (its two waves race) as on
    // the host.
    //
    // The scan is the part that needs a wave of 64, and no exchange between host waves can
    // give it one: the two console waves run different loops for different numbers of rounds,
    // so a group barrier inside either would wait for threads that never come. But the scan is
    // a serial walk that the console only spreads over a wave: each round takes the next 64
    // blocks, lane i holding block i of the round, and the lanes whose block qualifies take
    // the next list slots in lane order. So block n of the walk is lane n % 64 of round n / 64,
    // its list slot is the number of qualifying blocks before it, and the walk goes on, round
    // by round, to the heap's end or to the first round's end at which the count has reached
    // the capacity (blocks that qualify past the capacity are counted and not stored; the
    // clamp at 0x5e8 takes the count back). Wave 1's scan is the same downwards, testing for
    // used blocks.
    //
    // The replacement (`by_hash::DEFRAG_SCAN`, written for this layer) is that walk, done once
    // by one lane for each console wave (thread 0 for wave 0, thread 64 for wave 1; all other
    // threads skip it): the same blocks' tags loaded (each once) and no other dword of the
    // heap, the same words to the same LDS dwords, the same final counts. It keeps the
    // console's rounds (an inner loop of 64, an outer one), so no loop runs more often than the
    // console's, which matters where the translation cuts loops short (`lower::LOOP_LIMIT`). It
    // has no cross-lane instruction, and it is itself valid console code with the same result.
    // Registers: it writes v5..v12 and s2, s3, which the code after 0x5dc sets before reading;
    // it reads v0, v4, v24, v25 and the heap's descriptor (s8..s11) and touches no other
    // register.
    //
    // Checked outside the translator by interpreting both codes, the console's in waves of 64
    // and the replacement a lane at a time, on well-formed and on arbitrary heaps: LDS after
    // the scan and the heap dwords read are identical, and so are the program's final outputs
    // wherever the order of the atomics is fixed.
    // The program 02384a60fda6f2d0 (the first 16 hex digits of its container's BLAKE3).
    Code {
        len: 2880,
        fnv: 0xbb0a_7864_d480_5479,
        from: 0xcc,
        to: 0x5dc,
        every_host: false,
        words: DEFRAG_SCAN,
    },
    // The same program in another build, 22338086ea4c5364: 2880 bytes too, the same outside
    // 0xcc..0x5dc but for two `v_nop` payloads; inside, the compiler ordered independent
    // instructions otherwise. What the replacement reads (v0, v4, v24, v25, s8..s11, set
    // before 0xcc) and what the code after 0x5dc reads of it are the same.
    Code {
        len: 2880,
        fnv: 0xd18d_1f34_9527_02ae,
        from: 0xcc,
        to: 0x5dc,
        every_host: false,
        words: DEFRAG_SCAN,
    },
    // The tessellation's compute pass: the mesh dispatch record it writes.
    //
    // A mesh dispatch of the console has one dimension. Its indirect signature is a single
    // mesh argument of 12 bytes (the title's descriptor at 0x1424794E8), its direct call is
    // always (x, 1, 1) (`gctx_dispatch_mesh` 0x14555E640), and the console's mesh programs
    // read the group's x alone: a record means x groups whatever its second and third
    // dwords hold. On the host the same 12 bytes are the three counts of `DispatchMesh`, and
    // the dispatch runs x * y * z groups. The host reads the record itself, so the rule
    // "x groups" can be kept only where a record is written. Every writer of mesh records
    // stores (x, 1, 1) (the batch cull's arguments; the frame heap's defaults, the title's
    // constant at 0x14615D5E0) but this program: at 0x24c it stores v[4:7] = (the groups of
    // the three chunk sizes summed at 0x224, 0, 0, 0), the record the tessellated draw pass
    // (0x14325B330) executes, which on the host is a dispatch of x * 0 * 0 groups: every
    // tessellated draw empty.
    //
    // The replacement stores (x, 1, 1, 0): the two moves of 0 into v5 and v6 at 0x1c4 and
    // 0x1c8 become moves of 1. Nothing reads v5 or v6 between them and the store at 0x24c,
    // and v7, the record's fourth dword, stays 0. On the console the code is as valid and
    // draws the same.
    // The program 792af18f4ca4c474 (the first 16 hex digits of its container's BLAKE3).
    Code {
        len: 768,
        fnv: 0x89a2_528d_b866_59d0,
        from: 0x1c4,
        to: 0x1cc,
        every_host: true,
        words: &[
            0x7E0A_0281, // 1c4 v_mov_b32 v5, 1
            0x7E0C_0281, // 1c8 v_mov_b32 v6, 1
        ],
    },
    // A pixel program in ten builds: the console's lowering of rasterizer-ordered views
    // (primitive-ordered pixel shading). Their stage word SPI_SHADER_PGM_RSRC2_PS (stage data
    // +0x128) has LOAD_COLLISION_WAVEID (bit 25) set, the only ten of the title's pixel
    // programs with it, so the hardware loads the collision wave id into s18, the register
    // after the user registers. A stretch of 0x8c bytes (at 0x2d3c in the builds of 12,544
    // bytes of code and at 0x2f94 in those of 13,120; offsets below are from its start)
    // decodes it: bits 28-29 the packer, written to HW_REG_POPS_PACKER (+0x50); bits 0-9 the
    // wave's own id; bits 16-25 the newest earlier wave that covers a pixel of this one; bit
    // 31 whether there is one. With bit 31 clear, s[0:1] = EXEC (+0x54) and the branch at
    // +0x80 skips the wait; else, unless the newest overlapped wave has already gone, the wave
    // sleeps at +0x84 and reads src_pops_exiting_wave_id until it has. Behind the stretch the
    // program reads and writes three UAVs at the pixel and sends MSG_ORDERED_PS_DONE.
    //
    // The host has neither value, and the translator refuses both. The replacement decodes
    // the collision wave id 1 (wave 1, packer 0, nothing overlapping: bit 31 clear) and reads
    // 1 for the exiting wave, in six places, each a stretch of its own:
    //   +0x00 s_mov_b32 s1, 0 (replaces the 8-byte s_bfe_u32 of the packer; s_nop after it)
    //   +0x10 s_mov_b32 s2, 1 (replaces the s_bfe_u32 of the wave's own id; s_nop after it)
    //   +0x28 s_mov_b32 s5, 0 (replaces the s_bfe_u32 of the newest overlapped wave; s_nop)
    //   +0x34 s_mov_b32 s0, 0 (replaces the s_lshr_b32 of bit 31)
    //   +0x58 s_add_i32 s2, 1, s4 (1 in place of src_pops_exiting_wave_id)
    //   +0x88 s_add_i32 s0, 1, s4 (the same)
    // For a wave that has nothing to wait for, that is the program's own path: s[0:1] = EXEC,
    // the branch skips the wait. What differs is only in values nothing reads behind the
    // stretch: s1, s2, s4, s5, SCC and the packer's field. The exiting id is 1 and not 0 so
    // that the loop, if it were entered, would leave after one round (1 + !1 = 0xffffffff is
    // above s5 = 0 + !1); with 0 it would never leave.
    //
    // Every wave so runs the section at once, with no wait of its own: the ordering the
    // console's wait gives comes from the three UAVs declared rasterizer ordered
    // (`by_hash::ORDERED_VIEWS`), under which the host orders the accesses of overlapping
    // fragments at one pixel in primitive order.
    // The builds: 8c5ae9ea0f2158eb, a76619e2dcb45652, aafcf40b30b9df18, c1dacd75698a5db8,
    // c94ff21793ffd81e, f0296ce9fbe481cb (12,544 bytes); 09cee52e3ebbdf51, 1b1bee1ab00a82b5,
    // 5ac9e7769a54e90c, bb3f113d13bd2788 (13,120), in this order below.
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d3c, to: 0x2d44, every_host: true, words: &[0xBE81_0380] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d4c, to: 0x2d54, every_host: true, words: &[0xBE82_0381] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d64, to: 0x2d6c, every_host: true, words: &[0xBE85_0380] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d70, to: 0x2d74, every_host: true, words: &[0xBE80_0380] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d94, to: 0x2d98, every_host: true, words: &[0x8102_0481] },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2dc4, to: 0x2dc8, every_host: true, words: &[0x8100_0481] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2f94, to: 0x2f9c, every_host: true, words: &[0xBE81_0380] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fa4, to: 0x2fac, every_host: true, words: &[0xBE82_0381] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fbc, to: 0x2fc4, every_host: true, words: &[0xBE85_0380] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fc8, to: 0x2fcc, every_host: true, words: &[0xBE80_0380] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fec, to: 0x2ff0, every_host: true, words: &[0x8102_0481] },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x301c, to: 0x3020, every_host: true, words: &[0x8100_0481] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2f94, to: 0x2f9c, every_host: true, words: &[0xBE81_0380] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fa4, to: 0x2fac, every_host: true, words: &[0xBE82_0381] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fbc, to: 0x2fc4, every_host: true, words: &[0xBE85_0380] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fc8, to: 0x2fcc, every_host: true, words: &[0xBE80_0380] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fec, to: 0x2ff0, every_host: true, words: &[0x8102_0481] },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x301c, to: 0x3020, every_host: true, words: &[0x8100_0481] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2f94, to: 0x2f9c, every_host: true, words: &[0xBE81_0380] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fa4, to: 0x2fac, every_host: true, words: &[0xBE82_0381] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fbc, to: 0x2fc4, every_host: true, words: &[0xBE85_0380] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fc8, to: 0x2fcc, every_host: true, words: &[0xBE80_0380] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fec, to: 0x2ff0, every_host: true, words: &[0x8102_0481] },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x301c, to: 0x3020, every_host: true, words: &[0x8100_0481] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2f94, to: 0x2f9c, every_host: true, words: &[0xBE81_0380] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fa4, to: 0x2fac, every_host: true, words: &[0xBE82_0381] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fbc, to: 0x2fc4, every_host: true, words: &[0xBE85_0380] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fc8, to: 0x2fcc, every_host: true, words: &[0xBE80_0380] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fec, to: 0x2ff0, every_host: true, words: &[0x8102_0481] },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x301c, to: 0x3020, every_host: true, words: &[0x8100_0481] },
    // A pixel program of the voxelization: v56 is a park for scalars, lanes 0-4
    // (`v_writelane_b32` / `v_readlane_b32`, and no other instruction names v56). The lane
    // mask s[34:35] is parked in lanes 3 and 4 at 0xa18/0xa38 and taken back at 0xe44/0xe4c;
    // later, in the block 0x2dac-0x31f0, which only the fall-through enters and leaves (no
    // branch from outside lands in 0x2dfc-0x3188 and none inside leaves it), s59 alone is
    // parked in lane 3 (0x2df8) and taken back (0x3184). Where the two ways meet behind that
    // block (0x3378), the translator holds lane 3 as a mask on one edge and an opaque scalar on
    // the other, and refuses the program at 0x1020 ("an opaque lane mask"), though nothing
    // reads lane 3 after 0x3184 (the only later read of v56 is lane 0, at 0x3c6c, and no
    // branch goes back to 0xe44).
    //
    // The replacement parks s59 in lane 5, which no instruction of the program writes or
    // reads: the second word of the `v_writelane_b32` at 0x2df8 (0x2dfc) and of the
    // `v_readlane_b32` at 0x3184 (0x3188), each now naming lane 5 where it named lane 3. The
    // write dominates the read and nothing between writes lane 5, so s59 comes back the same,
    // and lane 3 keeps the mask's low word, which nothing reads either. On the console the code
    // is as valid and does the same.
    // The program 405bfb31f54125ae (the first 16 hex digits of its container's BLAKE3).
    Code {
        len: 17024,
        fnv: 0xa936_ffd2_ae90_59be,
        from: 0x2dfc,
        to: 0x2e00,
        every_host: true,
        words: &[
            0x0001_0A3B, // 2dfc v_writelane_b32 v56, s59, 5: its second word (lane 5)
        ],
    },
    Code {
        len: 17024,
        fnv: 0xa936_ffd2_ae90_59be,
        from: 0x3188,
        to: 0x318c,
        every_host: true,
        words: &[
            0x0001_0B38, // 3188 v_readlane_b32 s59, v56, 5: its second word (lane 5)
        ],
    },
    // The tiled transmission volumetrics for water: thread groups of 8x8, one console wave;
    // v0, v1 the thread's x and y in the tile. The lanes taken out of EXEC on the way in
    // (outside the image at 0x94; the dry pixels at 0x128, which store nothing; and at 0x1f0
    // the lanes whose four texels are all zero, which have stored their defaults) are never put
    // back but for the wave sums of 0x570-0x6f0, which touch no LDS; each of those
    // `s_cbranch_execz` goes to the program's end at 0x3834. So from 0x1f0 EXEC holds the
    // tile's water lanes, or a part of them, at every LDS access below. The tile's shared
    // words: at 0x21c-0x238 thread 0 alone (`v_cmpx_eq_u32 exec, 0, v19` at 0x224 on
    // v19 = v1 | v0, EXEC put back from s[10:11] at 0x238) writes LDS[0] = 0 and LDS[4] = -1
    // (`ds_write2_b32` at 0x230): the identities of the `ds_max_u32` into LDS[0] at 0x440 and
    // the `ds_min_u32` into LDS[4] at 0x408, whose values are the f16 of a depth over the
    // lane's y and x bytes. The `ds_read2_b32` at 0x4c4 reads both words back, and 0x4fc-0x530
    // pick the max lane and the min lane by those coordinate bytes. Nothing else in the program
    // touches LDS.
    //
    // When thread 0 of a tile is a dry pixel and other lanes are water, nothing writes the two
    // words: the min, the max and the two lanes picked from them come from whatever the memory
    // held, which on the host is undefined (a group's shared memory starts with no value). The
    // replacement is an `s_nop` in place of the `v_cmpx` at 0x224, so that every water lane
    // writes the same two constants to the same two dwords: the program's initial values in
    // every tile that goes on to use them, since EXEC at 0x408, 0x440 and 0x4c4 is a part of
    // EXEC at 0x230. Nothing between 0x224 and 0x238 reads EXEC but the store, v19 and v20 are
    // written again at 0x24c and 0x254 before any read, and the `v_cmpx` writes no other
    // register. Where thread 0 is water the words get the values they got before. On the
    // console the code is as valid and gives the same words.
    // The program 5dc3b25986622949 (the first 16 hex digits of its container's BLAKE3).
    Code {
        len: 14528,
        fnv: 0xdd96_a4a9_16a1_62b7,
        from: 0x224,
        to: 0x228,
        every_host: true,
        words: &[
            0xBF80_0000, // 224 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    // The same with local lights, 6f225b641c5b0708: the same tile and the same words as
    // 5dc3b25986622949 above. EXEC holds the water lanes from 0x200 (the lanes taken out on
    // the way in are put back only for the wave sums of 0x580-0x700, which touch no LDS, and
    // their `s_cbranch_execz` go to the program's end at 0x5794); thread 0 alone
    // (`v_cmpx_eq_u32 exec, 0, v19` at 0x238, EXEC put back at 0x24c) writes LDS[0] = 0 and
    // LDS[4] = -1 (0x244); `ds_min_u32` at 0x41c, `ds_max_u32` at 0x454, `ds_read2_b32` at
    // 0x4e4, the lanes picked by the coordinate bytes from 0x520. The replacement is an
    // `s_nop` in place of the `v_cmpx` at 0x238, for the same reason; v19 and v20 are written
    // again at 0x260 and 0x268.
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x238,
        to: 0x23c,
        every_host: true,
        words: &[
            0xBF80_0000, // 238 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    // 6f225b641c5b0708 again (two more stretches of the same code): the loop over the light
    // bits of one word, 0x3038-0x48bc, inside the loop over the words 0x2f50-0x48c4
    // ([`WHOLE`]). On entry s0 is the word's bits in range, and the compiler carries the bits
    // still to visit through a VGPR: `v_mov_b32 v105, s0` (0x3030, followed at 0x3034 by a
    // branch to 0x3040) or `v_mov_b32 v105, s6` (0x3038, s6 = s89 ^ s88 from 0x48b4) and back
    // with `v_readfirstlane_b32 s88, v105` (0x3040). The loop ends when one bit is left
    // (`s_cmp_eq_u32 s88, s89`, 0x48b8; s89 = 1 << ff1(s88), 0x3048-0x3050), after at most 32
    // rounds. EXEC at 0x3030 and 0x3038 is the lanes of the region at 0x2ea4 (none taken out
    // until 0x3058; 0x48b0 puts back EXEC of 0x3044), never empty there, so the console's s88
    // is s0, then s6: scalars of the wave. On a host of 32-lane waves the read at 0x3040 stands
    // where not every lane runs and is the host wave's own first lane; a host wave with no lane
    // of the region reads a thread whose v105 the v_movs never wrote. Its s88 then never
    // changes, and unless that stale number has one bit set the loop goes to the iteration
    // limit and the wave leaves the program before its stores at 0x5774-0x578c.
    // The replacement moves the scalar itself: s_mov_b32 s88, s0 and s88, s6 in place of the
    // two v_movs, and no read at 0x3040 (the branch at 0x3034 stays as it is). v105 is written
    // again at 0x3054 under the same EXEC before any other read, so no lane's v105 changes for
    // anything that reads it. On the console the code gives the same s88.
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3030,
        to: 0x3034,
        every_host: false,
        words: &[
            0xBED8_0300, // 3030 s_mov_b32 s88, s0 (replaces v_mov_b32 v105, s0)
        ],
    },
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3038,
        to: 0x3044,
        every_host: false,
        words: &[
            0xBED8_0306, // 3038 s_mov_b32 s88, s6 (replaces v_mov_b32 v105, s6)
            // 303c s_nop 0; 3040 s_nop 0 (replaces v_readfirstlane_b32 s88, v105)
        ],
    },
    // The transmission volumetrics for water over the whole half-size image, 6871d6e4b3ac9a10
    // (8x8 groups, one console wave, group ids x and y from s7 and s8), where 5dc3b25986622949
    // runs over a tile list: dispatched directly at ceil(W/8) x ceil(H/8) of the half-size
    // image. Each lane gathers two depths at 0xc0 and 0xc8: the water depth and a 1x1 fallback
    // texture (in the runs looked at). At 0x100 the lanes whose first gather is all zero branch
    // to 0x108; of them those whose second is all zero too store their defaults and leave, the
    // rest run the first copy of the body (0x194 to 0x587c); the other lanes, those with water,
    // run the second copy (from 0x5880). The two copies are the same code. Each begins as the
    // tiled program's tile does: thread 0 alone (`v_cmpx_eq_u32 exec, 0, v20` on
    // v20 = v1 | v0, EXEC put back after the store) writes LDS[0] = 0 and LDS[4] = -1
    // (`ds_write2_b32`, 0x1cc and 0x58c4), the identities of the `ds_min_u32` into LDS[4]
    // (0x3c0, 0x5ac0) and the `ds_max_u32` into LDS[0] (0x414, 0x5b18), and the
    // `ds_read2_b32` (0x4b4, 0x5ba8) reads both back to pick the group's min and max lanes.
    // Nothing else touches LDS.
    //
    // A group whose thread 0 is a dry pixel and whose other lanes are water runs the second
    // copy with nothing having written the two words: the min, the max and the lanes picked
    // come from undefined memory, and the group's texels of the transmission data are wrong
    // (the next pass, cad2edef5ecea3ba, then finds no weight at its taps and writes black
    // 16x16 blocks of render pixels along the waterline). The replacement is an `s_nop` in
    // place of each `v_cmpx`, as for the tiled program: every lane of the copy writes the same
    // two constants to the same two dwords before its `ds_min`/`ds_max`, since EXEC at those
    // is a part of EXEC at the store. The first copy has no lanes where the second gather reads
    // a zero texture, so no group runs both copies and inherits words from the other; where
    // thread 0 runs the copy the words are those it wrote before. v19 and v20 are written again
    // before any read (0x1d8 and 0x1e0; 0x5934 and 0x5a88), the `v_cmpx` writes no other
    // register, and nothing between it and the EXEC restore reads EXEC but the store.
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x1c0,
        to: 0x1c4,
        every_host: true,
        words: &[
            0xBF80_0000, // 1c0 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v20)
        ],
    },
    // 6871d6e4b3ac9a10 again: the second copy's thread 0 store.
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x58b8,
        to: 0x58bc,
        every_host: true,
        words: &[
            0xBF80_0000, // 58b8 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v20)
        ],
    },
    // The same program for volume portals alone, a10179ab7eda0dc3: the same two copies and the
    // same words (first copy `v_cmpx_eq_u32 exec, 0, v19` at 0x1c0 before the `ds_write2_b32`
    // at 0x1cc, v19 and v20 written again at 0x1e0 and 0x1e8; second copy from 0x5714, the
    // `v_cmpx` at 0x5728 before the store at 0x5734, v19 and v20 written again at 0x5748 and
    // 0x57b8). The replacement is an `s_nop` in place of each `v_cmpx`, for the same reason.
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x1c0,
        to: 0x1c4,
        every_host: true,
        words: &[
            0xBF80_0000, // 1c0 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x5728,
        to: 0x572c,
        every_host: true,
        words: &[
            0xBF80_0000, // 5728 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    // The water's tile lists, 1aa247ed3653b616: dark blocks on the water. Each of its two
    // tile-list allocations (`buffer_atomic_add` of the counter buffer's dwords 0 and 8)
    // elects one lane (`v_cmpx_eq_i32 exec, s14, v6` with s14 the first lane of EXEC), adds
    // the lane count (`s_bcnt1_i32_b64`) and hands each lane base + its rank
    // (`v_readfirstlane_b32` and `v_mbcnt`). On a host of 32-lane waves the lanes of one
    // console wave reach the allocation on different loop passes: a part without the elected
    // lane takes slots another part reserved, so tiles are overwritten and lose their light.
    // Here every lane takes its own slot: no election, an add of 1, and the atomic's own result
    // as its slot (base 0, rank the result). Each allocation is four stretches of our words,
    // the instructions between them left as they are; a stretch keeps the length of what it
    // replaces (an 8-byte `v_mbcnt` becomes `v_mov_b32` and `s_nop`), so no branch moves.
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x6c8,
        to: 0x6cc,
        every_host: false,
        words: &[
            // 6c8 s_nop 0 (replaces v_cmpx_eq_i32 exec, s14, v6: the election)
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x6d0,
        to: 0x6d4,
        every_host: false,
        words: &[
            0xBE82_0381, // 6d0 s_mov_b32 s2, 1 (replaces s_bcnt1_i32_b64 s2, s[2:3])
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x6e8,
        to: 0x6f0,
        every_host: false,
        words: &[
            0x7E0C_0280, // 6e8 v_mov_b32 v6, 0 (replaces v_mbcnt_lo_u32_b32 v6, exec_lo, 0)
            // 6ec s_nop 0
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x6f4,
        to: 0x700,
        every_host: false,
        words: &[
            0xBE82_0380, // 6f4 s_mov_b32 s2, 0 (replaces v_readfirstlane_b32 s2, v5)
            0x7E0A_0305, // 6f8 v_mov_b32 v5, v5 (replaces v_mbcnt_hi_u32_b32 v5, exec_hi, v6)
            // 6fc s_nop 0; 700 v_add_nc_u32 v5, s2, v5: the lane's own slot
        ],
    },
    // The second allocation (dword 8): see the first.
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x72c,
        to: 0x730,
        every_host: false,
        words: &[
            // 72c s_nop 0 (replaces v_cmpx_eq_i32 exec, s14, v6: the election)
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x734,
        to: 0x738,
        every_host: false,
        words: &[
            0xBE82_0381, // 734 s_mov_b32 s2, 1 (replaces s_bcnt1_i32_b64 s2, s[2:3])
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x754,
        to: 0x75c,
        every_host: false,
        words: &[
            0x7E0C_0280, // 754 v_mov_b32 v6, 0 (replaces v_mbcnt_lo_u32_b32 v6, exec_lo, 0)
            // 758 s_nop 0
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x760,
        to: 0x76c,
        every_host: false,
        words: &[
            0xBE83_0380, // 760 s_mov_b32 s3, 0 (replaces v_readfirstlane_b32 s3, v5)
            0x7E0A_0305, // 764 v_mov_b32 v5, v5 (replaces v_mbcnt_hi_u32_b32 v5, exec_hi, v6)
            // 768 s_nop 0; 76c v_add_nc_u32 v5, s3, v5: the lane's own slot
        ],
    },
]
