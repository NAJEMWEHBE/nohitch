// The entries of `by_hash::DEFRAG_SCAN`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
        // v24 = capacity, v25 = tag size, v4 = unit shift (read just before the scan)
        0xBF8C_C07F, // s_waitcnt 0xc07f
        0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
        0xBE82_246A, // s_and_saveexec_b64 s2, vcc
        0xBF88_002B, // s_cbranch_execz FEND
        0x7E16_0280, // v_mov_b32 v11, 0
        0xD8D8_0014, // ds_read_b32 v5, [v11 + 20]
        0x0500_000B,
        0xD8D8_0010, // ds_read_b32 v10, [v11 + 16]
        0x0A00_000B,
        0xD8D8_0004, // ds_read_b32 v8, [v11 + 4]
        0x0800_000B,
        0xBF8C_C07F, // s_waitcnt 0xc07f
        0x7D84_0AC1, // v_cmp_eq_u32 vcc, -1, v5
        0xBF87_0021, // s_cbranch_vccnz FEND
        0x7E12_0280, // FOUTER: v_mov_b32 v9, 0
        0xE030_1000, // FINNER: buffer_load_dword v6, [s8.. + v5]
        0x8002_0605,
        0xBF8C_3F70, // s_waitcnt 0x3f70
        0x3618_0CFF, // v_and_b32 v12, lit(0xffffff), v6
        0x00FF_FFFF,
        0x3418_1904, // v_lshlrev_b32 v12, v4, v12
        0xD76D_0007, // v_add3_u32 v7, v5, v25, v12
        0x0432_3305,
        0x3618_0CFF, // v_and_b32 v12, lit(0xfffffe), v6
        0x00FF_FFFE,
        0x7D02_0CC1, // v_cmp_lt_i32 vcc, -1, v6
        0xBF86_000A, // s_cbranch_vccz FNEXT
        0x7D82_1881, // v_cmp_lt_u32 vcc, 1, v12
        0xBF86_0008, // s_cbranch_vccz FNEXT
        0x7D82_3108, // v_cmp_lt_u32 vcc, v8, v24
        0xBF86_0005, // s_cbranch_vccz FFULL
        0x3418_1082, // v_lshlrev_b32 v12, 2, v8
        0x4A18_18FF, // v_add_nc_u32 v12, lit(0x2024), v12
        0x0000_2024,
        0xD83C_1000, // ds_write2st64_b32 [v12 + 0*256], v6, [v12 + 16*256], v7
        0x0007_060C,
        0x4A10_1081, // FFULL: v_add_nc_u32 v8, 1, v8
        0x4A0A_3307, // FNEXT: v_add_nc_u32 v5, v7, v25
        0x7D88_1505, // v_cmp_gt_u32 vcc, v5, v10
        0xBF87_0005, // s_cbranch_vccnz FDONE
        0x4A12_1281, // v_add_nc_u32 v9, 1, v9
        0x7D88_12C0, // v_cmp_gt_u32 vcc, 64, v9
        0xBF87_FFE4, // s_cbranch_vccnz FINNER
        0x7D82_3108, // v_cmp_lt_u32 vcc, v8, v24
        0xBF87_FFE1, // s_cbranch_vccnz FOUTER
        0xD834_0004, // FDONE: ds_write_b32 [v11 + 4], v8
        0x0000_080B,
        0xBEFE_0402, // FEND: s_mov_b64 exec, s2
        0x7D84_00C0, // v_cmp_eq_u32 vcc, 64, v0
        0xBE82_246A, // s_and_saveexec_b64 s2, vcc
        0xBF88_0026, // s_cbranch_execz BEND
        0x7E16_0280, // v_mov_b32 v11, 0
        0xD8D8_0010, // ds_read_b32 v5, [v11 + 16]
        0x0500_000B,
        0xD8D8_0014, // ds_read_b32 v10, [v11 + 20]
        0x0A00_000B,
        0xD8D8_0000, // ds_read_b32 v8, [v11 + 0]
        0x0800_000B,
        0xBF8C_C07F, // s_waitcnt 0xc07f
        0x7D84_0AC1, // v_cmp_eq_u32 vcc, -1, v5
        0xBF87_001C, // s_cbranch_vccnz BEND
        0x7E12_0280, // BOUTER: v_mov_b32 v9, 0
        0xE030_1000, // BINNER: buffer_load_dword v6, [s8.. + v5]
        0x8002_0605,
        0xBF8C_3F70, // s_waitcnt 0x3f70
        0x3618_0CFF, // v_and_b32 v12, lit(0xffffff), v6
        0x00FF_FFFF,
        0x3418_1904, // v_lshlrev_b32 v12, v4, v12
        0x4C0E_3305, // v_sub_nc_u32 v7, v5, v25
        0x4C0E_1907, // v_sub_nc_u32 v7, v7, v12
        0x7D08_0C80, // v_cmp_gt_i32 vcc, 0, v6
        0xBF86_0007, // s_cbranch_vccz BNEXT
        0x7D82_3108, // v_cmp_lt_u32 vcc, v8, v24
        0xBF86_0004, // s_cbranch_vccz BFULL
        0x3418_1082, // v_lshlrev_b32 v12, 2, v8
        0x4A18_18A4, // v_add_nc_u32 v12, 36, v12
        0xD83C_1000, // ds_write2st64_b32 [v12 + 0*256], v6, [v12 + 16*256], v7
        0x0007_060C,
        0x4A10_1081, // BFULL: v_add_nc_u32 v8, 1, v8
        0x4C0A_3307, // BNEXT: v_sub_nc_u32 v5, v7, v25
        0x7D02_1505, // v_cmp_lt_i32 vcc, v5, v10
        0xBF87_0005, // s_cbranch_vccnz BDONE
        0x4A12_1281, // v_add_nc_u32 v9, 1, v9
        0x7D88_12C0, // v_cmp_gt_u32 vcc, 64, v9
        0xBF87_FFE9, // s_cbranch_vccnz BINNER
        0x7D82_3108, // v_cmp_lt_u32 vcc, v8, v24
        0xBF87_FFE6, // s_cbranch_vccnz BOUTER
        0xD834_0000, // BDONE: ds_write_b32 [v11 + 0], v8
        0x0000_080B,
        0xBEFE_0402, // BEND: s_mov_b64 exec, s2
        0xBF82_00E9, // s_branch AFTER
]
