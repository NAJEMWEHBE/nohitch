use super::*;
use crate::native::{ComputeIo, RootParam};

fn validate_dxil(dxil: &[u8]) {
    let loaded = match crate::emit::validator::Validator::default_path() {
        Some(path) => crate::emit::validator::Validator::load(Some(&path)),
        None => crate::emit::validator::Validator::load(None),
    };
    match loaded {
        Ok(mut v) => {
            let mut container = dxil.to_vec();
            v.validate(&mut container)
                .unwrap_or_else(|e| panic!("DXIL validation failed: {e}"));
        }
        Err(why) => {
            if std::env::var_os("CI").is_some() {
                panic!("DXIL validation cannot be skipped in CI: {why}");
            }
            eprintln!("WARNING: DXIL validation skipped (dxil.dll unavailable: {why})");
        }
    }
}

fn push_sop2(code: &mut Vec<u8>, op: u8, sdst: u8, ssrc0: u8, ssrc1: u8) {
    let w0 = (2u32 << 30)
        | (u32::from(op & 0x7F) << 23)
        | (u32::from(sdst) << 16)
        | (u32::from(ssrc1) << 8)
        | u32::from(ssrc0);
    code.extend_from_slice(&w0.to_le_bytes());
}

fn push_sop1(code: &mut Vec<u8>, op: u8, sdst: u8, src0: u8) {
    let w0 = (0x17D_u32 << 23) | (u32::from(sdst) << 16) | (u32::from(op) << 8) | u32::from(src0);
    code.extend_from_slice(&w0.to_le_bytes());
}

fn push_s_mov_lit(code: &mut Vec<u8>, sdst: u8, lit: u32) {
    push_sop1(code, 0x003, sdst, 0xFF);
    code.extend_from_slice(&lit.to_le_bytes());
}

fn push_sopp(code: &mut Vec<u8>, op: u8, imm: i16) {
    let w0 = (0x17F_u32 << 23) | (u32::from(op) << 16) | u32::from(imm as u16);
    code.extend_from_slice(&w0.to_le_bytes());
}

fn push_s_load_dwordx8(code: &mut Vec<u8>, sdst: u8, sbase: u8, offset: u32) {
    let w0 = (0x3D_u32 << 26)
        | (0x003 << 18)
        | (u32::from(sdst) << 6)
        | u32::from(sbase >> 1);
    let w1 = (0x7D_u32 << 25) | (offset & 0x001F_FFFF);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_vop2(code: &mut Vec<u8>, op: u8, vdst: u8, src0: u16, vsrc1: u8) {
    let w0 = (u32::from(op & 0x3F) << 25)
        | (u32::from(vdst) << 17)
        | (u32::from(vsrc1) << 9)
        | u32::from(src0 & 0x1FF);
    code.extend_from_slice(&w0.to_le_bytes());
}

fn push_vop2_lit(code: &mut Vec<u8>, op: u8, vdst: u8, lit: u32, vsrc1: u8) {
    push_vop2(code, op, vdst, 0xFF, vsrc1);
    code.extend_from_slice(&lit.to_le_bytes());
}

fn push_v_mov_lit(code: &mut Vec<u8>, vdst: u8, lit: u32) {
    let w0 = (0x3F_u32 << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | 0xFF;
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&lit.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
fn push_vop2_dpp16(
    code: &mut Vec<u8>,
    op: u8,
    vdst: u8,
    vsrc0: u8,
    vsrc1: u8,
    ctrl: u16,
    row_mask: u8,
    bank_mask: u8,
    bound_ctrl: bool,
    fi: bool,
) {
    let w0 = (u32::from(op & 0x3F) << 25)
        | (u32::from(vdst) << 17)
        | (u32::from(vsrc1) << 9)
        | 0xFA;
    let w1 = (u32::from(row_mask & 0xF) << 28)
        | (u32::from(bank_mask & 0xF) << 24)
        | (u32::from(bound_ctrl) << 19)
        | (u32::from(fi) << 18)
        | (u32::from(ctrl & 0x1FF) << 8)
        | u32::from(vsrc0);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_ds_write_b32(code: &mut Vec<u8>, vaddr: u8, vdata0: u8, offset: u16) {
    let w0 = (0x36_u32 << 26) | (0x00D << 18) | u32::from(offset);
    let w1 = u32::from(vaddr) | (u32::from(vdata0) << 8);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
fn push_v_mov_dpp16(
    code: &mut Vec<u8>,
    vdst: u8,
    vsrc0: u8,
    ctrl: u16,
    row_mask: u8,
    bank_mask: u8,
    bound_ctrl: bool,
    fi: bool,
) {
    let w0 = (0x3F_u32 << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | 0xFA;
    let w1 = (u32::from(row_mask & 0xF) << 28)
        | (u32::from(bank_mask & 0xF) << 24)
        | (u32::from(bound_ctrl) << 19)
        | (u32::from(fi) << 18)
        | (u32::from(ctrl & 0x1FF) << 8)
        | u32::from(vsrc0);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_v_mov_dpp8(code: &mut Vec<u8>, vdst: u8, vsrc0: u8, sel: u32, fi: bool) {
    let w0 = (0x3F_u32 << 25)
        | (u32::from(vdst) << 17)
        | (0x001 << 9)
        | if fi { 0xEA } else { 0xE9 };
    let w1 = ((sel & 0x00FF_FFFF) << 8) | u32::from(vsrc0);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_vopc(code: &mut Vec<u8>, op: u8, src0: u16, vsrc1: u8) {
    let w0 = (0x3E_u32 << 25)
        | (u32::from(op) << 17)
        | (u32::from(vsrc1) << 9)
        | u32::from(src0 & 0x1FF);
    code.extend_from_slice(&w0.to_le_bytes());
}

fn push_vop3(code: &mut Vec<u8>, op: u16, opsel: u8, dst: u8, src0: u16, src1: u16, src2: u16) {
    let w0 = (0x35_u32 << 26)
        | (u32::from(op & 0x3FF) << 16)
        | (u32::from(opsel & 0xF) << 11)
        | u32::from(dst);
    let w1 = u32::from(src0 & 0x1FF)
        | (u32::from(src1 & 0x1FF) << 9)
        | (u32::from(src2 & 0x1FF) << 18);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_ds_swizzle(code: &mut Vec<u8>, vdst: u8, vaddr: u8, offset: u16) {
    let w0 = (0x36_u32 << 26) | (0x035 << 18) | u32::from(offset);
    let w1 = (u32::from(vdst) << 24) | u32::from(vaddr);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn push_image_store_2d(code: &mut Vec<u8>, vdata: u8, vaddr: u8, srsrc: u8) {
    // MIMG image_store (op 0x008), dmask=0xF, dim=1 (2D)
    let w0 = (0x3C_u32 << 26) | (0x008 << 18) | (0xF << 8) | (1 << 3);
    let w1 = u32::from(vaddr) | (u32::from(vdata) << 8) | (u32::from(srsrc >> 2) << 16);
    code.extend_from_slice(&w0.to_le_bytes());
    code.extend_from_slice(&w1.to_le_bytes());
}

fn build_wave64_compute(threads: [u32; 3], body: impl FnOnce(&mut Vec<u8>)) -> NativeProgram {
    let mut code = Vec::new();
    // Load 2D UAV descriptor into s[20:27] from UAV table at s2 (high half s3 = 0).
    push_s_mov_lit(&mut code, 3, 0);
    push_s_load_dwordx8(&mut code, 20, 2, 0);
    body(&mut code);
    // s_endpgm
    push_sopp(&mut code, 1, 0);

    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 2,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 2,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            // 3 user SGPRs (s0..s2) + 2 thread-id VGPRs (v0 = tid.x, v1 = tid.y)
            rsrc2: (3 << 1) | (1 << 11),
            threads,
        }),
        code,
    }
}

/// Lowers a wave64 compute shader forced through the exact `Rule::LanePairs` path
/// (`emit::lane_pairs`: widen every `wave_any` branch + `with_lane_pairs`).
fn lower_as_lane_pairs(native: &NativeProgram) -> Result<Lowered, ShaderError> {
    let p = crate::spill::build(native)?;
    let per_lane = crate::structure::structure(&p)?;
    let wide: HashSet<usize> = (0..p.blocks.len())
        .filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some())
        .collect();
    let st = crate::structure::structure_wide(&p, &wide)?;
    let io = crate::io::raise(&p, native)?;
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let parts = Parts {
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    };
    let lowered = with_lane_pairs(|| lower(&parts))?;
    validate_dxil(&lowered.dxil);
    Ok(lowered)
}

/// Initializes:
/// - `v2 = 0x100 + lane` (unique non-zero source value per console lane `0..63`)
/// - `v10 = 0xDEAD_0000 + lane` (unique pre-branch `vdst` sentinel per lane)
/// - `v11..v13 = 0`
///
/// Then opens a wave-divergent EXEC branch where only lanes satisfying `predicate` are active,
/// runs `inside_branch`, restores EXEC, and stores `v[10:13]` at `(v0, v1)`.
fn push_divergent_test_body(
    code: &mut Vec<u8>,
    only_low_two: bool,
    inside_branch: impl FnOnce(&mut Vec<u8>),
) {
    // v3 = v1 << 4 (row base in 0, 16, 32, 48 for wave 0 of [16, 16, 1])
    push_vop2(code, 0x01a, 3, 128 + 4, 1); // v_lshlrev_b32 v3, 4, v1
    // v5 = v0 | v3 = console lane 0..63
    push_vop2(code, 0x01c, 5, 256, 3); // v_or_b32 v5, v0, v3
    // v2 = v5 + 0x100 (source operand)
    push_vop2_lit(code, 0x025, 2, 0x100, 5); // v_add_nc_u32 v2, 0x100, v5
    // v10 = v5 + 0xDEAD_0000 (initial vdst sentinel)
    push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
    push_v_mov_lit(code, 11, 0);
    push_v_mov_lit(code, 12, 0);
    push_v_mov_lit(code, 13, 0);

    if only_low_two {
        // Active lanes: (v0 & 3) < 2  (lanes 0,1,4,5,... active; 2,3,6,7,... inactive)
        push_vop2(code, 0x01b, 4, 128 + 3, 0); // v_and_b32 v4, 3, v0
        push_vopc(code, 0x0c4, 128 + 2, 4); // v_cmp_gt_u32 vcc, 2, v4  (v4 < 2)
    } else {
        // Active lanes: even lanes (v0 & 1 == 0); odd lanes inactive.
        push_vop2(code, 0x01b, 4, 128 + 1, 0); // v_and_b32 v4, 1, v0
        push_vopc(code, 0x0c2, 128, 4); // v_cmp_eq_u32 vcc, 0, v4
    }
    push_sop1(code, 0x024, 4, crate::ir::VCC); // s_and_saveexec_b64 s[4:5], vcc
    let branch_at = code.len();
    push_sopp(code, 8, 0); // s_cbranch_execz +delta
    let after_branch = code.len();

    inside_branch(code);

    let skip_target = code.len();
    let delta = ((skip_target - after_branch) / 4) as i16;
    let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
    code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());

    push_sop1(code, 0x004, crate::ir::EXEC, 4); // s_mov_b64 exec, s[4:5]
    // Store v[10:13] to UAV at (v0, v1)
    push_image_store_2d(code, 10, 0, 20);
}

/// Evaluates both the pre-optimisation and post-optimisation paired wave32 modules, verifying
/// that `bitcode::opt` preserves the exact 64-lane results, and returns all 4 channels per lane
/// `lane -> [v10, v11, v12, v13]`.
fn eval_64_lanes_rgba(lowered: &Lowered) -> [[u32; 4]; 64] {
    let pre = lowered
        .module
        .eval_wave32_texture_stores()
        .expect("pre-opt paired module evaluation failed");
    let mut opt_mod = lowered.module.clone();
    opt_mod.optimise(crate::emit::bitcode::opt::MODULE);
    let post = opt_mod
        .eval_wave32_texture_stores()
        .expect("post-opt paired module evaluation failed");
    assert_eq!(pre, post, "bitcode::opt changed 64-lane execution output");

    let mut out = [[0u32; 4]; 64];
    for lane in 0..64u32 {
        let key = (lane & 15, lane >> 4);
        let pixel = post
            .get(&key)
            .unwrap_or_else(|| panic!("missing textureStore for console lane {lane} at {key:?}"));
        out[lane as usize] = *pixel;
    }
    out
}

/// Evaluates both the pre-optimisation and post-optimisation paired wave32 modules, verifying
/// that `bitcode::opt` preserves the exact 64-lane results, and returns the 64 lane outputs
/// `lane -> v10_u32`.
fn eval_64_lanes(lowered: &Lowered) -> [u32; 64] {
    let rgba = eval_64_lanes_rgba(lowered);
    std::array::from_fn(|i| rgba[i][0])
}

#[test]
fn lane_pairs_ds_swizzle_from_inactive_source_reads_zero() {
    let _guard = HostWaveGuard::set(32);

    // (a) Even lanes active, odd lanes inactive.
    // ds_swizzle_b32 quad_perm [1,0,3,2] (0x80B1): even lane 2k reads inactive lane 2k+1 -> must be 0.
    let native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_ds_swizzle(code, 10, 2, 0x80B1);
        });
    });
    let lowered = lower_as_lane_pairs(&native).expect("ds_swizzle under LanePairs must lower");
    assert_eq!(lowered.wave_size, Some(32));
    let out = eval_64_lanes(&lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            out[lane as usize], expected,
            "ds_swizzle_b32 lane {lane}: got {:#x}, expected {:#x}",
            out[lane as usize], expected
        );
    }

    // Active source lane control: lanes {0,1} of each quad active, quad_perm [1,0,3,2] reads active partner.
    let active_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, true, |code| {
            push_ds_swizzle(code, 10, 2, 0x80B1);
        });
    });
    let active_lowered = lower_as_lane_pairs(&active_native).expect("ds_swizzle active partner must lower");
    let active_out = eval_64_lanes(&active_lowered);
    for lane in 0..64u32 {
        let expected = if (lane & 3) < 2 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            active_out[lane as usize], expected,
            "ds_swizzle_b32 active source lane {lane}: got {:#x}, expected {:#x}",
            active_out[lane as usize], expected
        );
    }
}

#[test]
fn lane_pairs_dpp_bound_ctrl_and_fi_honour_source_exec() {
    let _guard = HostWaveGuard::set(32);

    // (b) DPP16 quad_perm [1,0,3,2] bound_ctrl:0 fi:0 from inactive source -> vdst kept.
    let native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_v_mov_dpp16(code, 10, 2, 0xB1, 0xF, 0xF, false, false);
        });
    });
    let lowered = lower_as_lane_pairs(&native).expect("DPP bound_ctrl:0 under LanePairs must lower");
    assert_eq!(lowered.wave_size, Some(32));
    let out = eval_64_lanes(&lowered);
    for lane in 0..64u32 {
        assert_eq!(
            out[lane as usize],
            0xDEAD_0000 + lane,
            "DPP bound_ctrl:0 fi:0 lane {lane}: inactive source must suppress write and keep vdst"
        );
    }

    // Active source with bound_ctrl:0 fi:0 -> writes source lane's value.
    let active_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, true, |code| {
            push_v_mov_dpp16(code, 10, 2, 0xB1, 0xF, 0xF, false, false);
        });
    });
    let active_lowered = lower_as_lane_pairs(&active_native).expect("DPP active source must lower");
    let active_out = eval_64_lanes(&active_lowered);
    for lane in 0..64u32 {
        let expected = if (lane & 3) < 2 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            active_out[lane as usize], expected,
            "DPP bound_ctrl:0 active source lane {lane}"
        );
    }

    // DPP16 bound_ctrl:1 fi:0 from inactive source -> reads 0 and writes 0 to active dest lanes.
    let bc1_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_v_mov_dpp16(code, 10, 2, 0xB1, 0xF, 0xF, true, false);
        });
    });
    let bc1_lowered = lower_as_lane_pairs(&bc1_native).expect("DPP bound_ctrl:1 fi:0 must lower");
    let bc1_out = eval_64_lanes(&bc1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            bc1_out[lane as usize], expected,
            "DPP bound_ctrl:1 fi:0 lane {lane}: inactive source must yield 0"
        );
    }

    // DPP16 bound_ctrl:0 fi:1 from inactive source -> fetches inactive lane's VGPR.
    let fi1_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_v_mov_dpp16(code, 10, 2, 0xB1, 0xF, 0xF, false, true);
        });
    });
    let fi1_lowered = lower_as_lane_pairs(&fi1_native).expect("DPP fi:1 must lower");
    let fi1_out = eval_64_lanes(&fi1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            fi1_out[lane as usize], expected,
            "DPP fi:1 lane {lane}: fetch-inactive must read inactive source VGPR"
        );
    }

    // DPP8 fi:0 reading odd partner (sel: lane i reads i^1 within 8-lane group) -> yields 0.
    let sel_xor1: u32 = (0..8u32).fold(0, |acc, i| acc | ((i ^ 1) << (3 * i)));
    let dpp8_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_v_mov_dpp8(code, 10, 2, sel_xor1, false);
        });
    });
    let dpp8_lowered = lower_as_lane_pairs(&dpp8_native).expect("DPP8 fi:0 must lower");
    let dpp8_out = eval_64_lanes(&dpp8_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            dpp8_out[lane as usize], expected,
            "DPP8 fi:0 lane {lane}: inactive source must yield 0"
        );
    }

    // DPP8 fi:1 reading odd partner -> fetches inactive lane's VGPR.
    let dpp8_fi1_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_v_mov_dpp8(code, 10, 2, sel_xor1, true);
        });
    });
    let dpp8_fi1_lowered = lower_as_lane_pairs(&dpp8_fi1_native).expect("DPP8 fi:1 must lower");
    let dpp8_fi1_out = eval_64_lanes(&dpp8_fi1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            dpp8_fi1_out[lane as usize], expected,
            "DPP8 fi:1 lane {lane}: fetch-inactive must read inactive source VGPR"
        );
    }

    // DPP16 row_shr:1 (ctrl=0x111) bound_ctrl:0 fi:0 with lanes (lane & 3) < 2 active:
    // - pos==0 (lanes 0,16,32,48): out-of-bounds -> keeps vdst
    // - lane%4==0 (pos>0, e.g. 4,8,12): src=lane-1 is inactive -> keeps vdst
    // - lane%4==1 (e.g. 1,5,9,13): src=lane-1 is in-bounds AND active -> reads v2[lane-1]
    // - lane%4>=2: inactive dest -> keeps vdst
    let shr_native = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, true, |code| {
            push_v_mov_dpp16(code, 10, 2, 0x111, 0xF, 0xF, false, false);
        });
    });
    let shr_lowered = lower_as_lane_pairs(&shr_native).expect("DPP row_shr:1 bound_ctrl:0 must lower");
    let shr_out = eval_64_lanes(&shr_lowered);
    for lane in 0..64u32 {
        let expected = if (lane & 3) == 1 {
            0x100 + (lane - 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            shr_out[lane as usize], expected,
            "DPP row_shr:1 bound_ctrl:0 lane {lane}: got {:#x}, expected {:#x}",
            shr_out[lane as usize], expected
        );
    }
}

#[test]
fn lane_pairs_permlane16_and_permlanex16_honour_source_exec() {
    let _guard = HostWaveGuard::set(32);

    // Selector nibbles: lane (i & 15) picks (i ^ 1) -> even lanes read inactive odd lanes.
    let sel_lo: u32 = 0x6745_2301;
    let sel_hi: u32 = 0xEFCD_AB89;

    // (c) v_permlane16_b32 (0x377) fi:0 bound_ctrl:0 (opsel=0) -> vdst kept.
    let native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x377, 0, 10, 256 + 2, 6, 7);
        });
    });
    let lowered = lower_as_lane_pairs(&native).expect("v_permlane16 fi:0 under LanePairs must lower");
    assert_eq!(lowered.wave_size, Some(32));
    let out = eval_64_lanes(&lowered);
    for lane in 0..64u32 {
        assert_eq!(
            out[lane as usize],
            0xDEAD_0000 + lane,
            "v_permlane16 fi:0 bound_ctrl:0 lane {lane}: inactive source must keep vdst"
        );
    }

    // v_permlanex16_b32 (0x378) fi:0 bound_ctrl:0 -> vdst kept.
    let x16_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x378, 0, 10, 256 + 2, 6, 7);
        });
    });
    let x16_lowered = lower_as_lane_pairs(&x16_native).expect("v_permlanex16 fi:0 must lower");
    let x16_out = eval_64_lanes(&x16_lowered);
    for lane in 0..64u32 {
        assert_eq!(
            x16_out[lane as usize],
            0xDEAD_0000 + lane,
            "v_permlanex16 fi:0 bound_ctrl:0 lane {lane}: inactive source must keep vdst"
        );
    }

    // Active source with v_permlane16 fi:0 bound_ctrl:0 -> writes active partner's value.
    let active_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, true, |code| {
            push_vop3(code, 0x377, 0, 10, 256 + 2, 6, 7);
        });
    });
    let active_lowered = lower_as_lane_pairs(&active_native).expect("v_permlane16 active source must lower");
    let active_out = eval_64_lanes(&active_lowered);
    for lane in 0..64u32 {
        let expected = if (lane & 3) < 2 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            active_out[lane as usize], expected,
            "v_permlane16 active source lane {lane}"
        );
    }

    // v_permlane16_b32 fi:0 bound_ctrl:1 (opsel=2) -> inactive source yields 0.
    let bc1_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x377, 2, 10, 256 + 2, 6, 7);
        });
    });
    let bc1_lowered = lower_as_lane_pairs(&bc1_native).expect("v_permlane16 bound_ctrl:1 must lower");
    let bc1_out = eval_64_lanes(&bc1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            bc1_out[lane as usize], expected,
            "v_permlane16 fi:0 bound_ctrl:1 lane {lane}: inactive source must yield 0"
        );
    }

    // v_permlane16_b32 fi:1 bound_ctrl:0 (opsel=1) -> fetches inactive source VGPR.
    let fi1_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x377, 1, 10, 256 + 2, 6, 7);
        });
    });
    let fi1_lowered = lower_as_lane_pairs(&fi1_native).expect("v_permlane16 fi:1 must lower");
    let fi1_out = eval_64_lanes(&fi1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0x100 + (lane ^ 1)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            fi1_out[lane as usize], expected,
            "v_permlane16 fi:1 lane {lane}: fetch-inactive must read inactive source VGPR"
        );
    }

    // Active source with v_permlanex16_b32 fi:0 bound_ctrl:0 -> reads active cross-row partner (lane ^ 16) ^ 1.
    let x16_active_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, true, |code| {
            push_vop3(code, 0x378, 0, 10, 256 + 2, 6, 7);
        });
    });
    let x16_active_lowered = lower_as_lane_pairs(&x16_active_native).expect("v_permlanex16 active source must lower");
    let x16_active_out = eval_64_lanes(&x16_active_lowered);
    for lane in 0..64u32 {
        let expected = if (lane & 3) < 2 {
            0x100 + (lane ^ 17)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            x16_active_out[lane as usize], expected,
            "v_permlanex16 active source lane {lane}"
        );
    }

    // v_permlanex16_b32 fi:0 bound_ctrl:1 (opsel=2) -> inactive cross-row source yields 0.
    let x16_bc1_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x378, 2, 10, 256 + 2, 6, 7);
        });
    });
    let x16_bc1_lowered = lower_as_lane_pairs(&x16_bc1_native).expect("v_permlanex16 bound_ctrl:1 must lower");
    let x16_bc1_out = eval_64_lanes(&x16_bc1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            x16_bc1_out[lane as usize], expected,
            "v_permlanex16 fi:0 bound_ctrl:1 lane {lane}: inactive source must yield 0"
        );
    }

    // v_permlanex16_b32 fi:1 bound_ctrl:0 (opsel=1) -> fetches inactive cross-row source VGPR.
    let x16_fi1_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 6, sel_lo);
        push_s_mov_lit(code, 7, sel_hi);
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x378, 1, 10, 256 + 2, 6, 7);
        });
    });
    let x16_fi1_lowered = lower_as_lane_pairs(&x16_fi1_native).expect("v_permlanex16 fi:1 must lower");
    let x16_fi1_out = eval_64_lanes(&x16_fi1_lowered);
    for lane in 0..64u32 {
        let expected = if lane & 1 == 0 {
            0x100 + (lane ^ 17)
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            x16_fi1_out[lane as usize], expected,
            "v_permlanex16 fi:1 lane {lane}: fetch-inactive must read inactive source VGPR"
        );
    }
}

#[test]
fn lane_pairs_v_writelane_into_inactive_lane_is_kept() {
    let _guard = HostWaveGuard::set(32);

    // (d) Even lanes active, odd lanes inactive.
    // v_writelane_b32 writes 0xCAFE_BABE into inactive lane 5 (lower half) and inactive lane 37 (upper half).
    let native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 8, 0xCAFE_BABE);
        push_divergent_test_body(code, false, |code| {
            // v_writelane_b32 v10, s8, 5 (inline const 5 = 128 + 5)
            push_vop3(code, 0x361, 0, 10, 8, 128 + 5, 0);
            // v_writelane_b32 v10, s8, 37 (inline const 37 = 128 + 37)
            push_vop3(code, 0x361, 0, 10, 8, 128 + 37, 0);
        });
    });
    let lowered = lower_as_lane_pairs(&native).expect("v_writelane under LanePairs must lower");
    assert_eq!(lowered.wave_size, Some(32));
    let out = eval_64_lanes(&lowered);
    for lane in 0..64u32 {
        let expected = if lane == 5 || lane == 37 {
            0xCAFE_BABE
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            out[lane as usize], expected,
            "v_writelane_b32 lane {lane}: got {:#x}, expected {:#x}",
            out[lane as usize], expected
        );
    }
}

/// Lowers a shader via `ir::without_skips` or `ir::without_early_outs` with the requested `gone_on`
/// setting, optionally under `LanePairs`.
fn lower_stripped(
    native: &NativeProgram,
    early_out: bool,
    gone_on: bool,
    lane_pairs: bool,
) -> Result<Lowered, ShaderError> {
    crate::ir::with_gone(gone_on, || {
        let p0 = crate::spill::build(native)?;
        let p = if early_out {
            crate::ir::without_early_outs(&p0).expect("without_early_outs should strip the branch")
        } else {
            crate::ir::without_skips(&p0, false).expect("without_skips should strip the branch")
        };
        let st = if lane_pairs {
            let per_lane = crate::structure::structure(&p)?;
            let wide: HashSet<usize> = (0..p.blocks.len())
                .filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some())
                .collect();
            crate::structure::structure_wide(&p, &wide)?
        } else {
            crate::structure::structure(&p)?
        };
        let io = crate::io::raise(&p, native)?;
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let parts = Parts {
            native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let lowered = if lane_pairs {
            with_lane_pairs(|| lower(&parts))?
        } else {
            lower(&parts)?
        };
        validate_dxil(&lowered.dxil);
        Ok(lowered)
    })
}

#[test]
fn lane_pairs_v_writelane_masks_lane_index_mod_wave_size() {
    let _guard = HostWaveGuard::set(32);

    // (a) Constant scalar lane index s9 = 69 -> 69 % 64 = 5.
    let const_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 8, 0xCAFE_BABE);
        push_s_mov_lit(code, 9, 69);
        push_divergent_test_body(code, false, |code| {
            // v_writelane_b32 v10, s8, s9
            push_vop3(code, 0x361, 0, 10, 8, 9, 0);
        });
    });
    let const_lowered = lower_as_lane_pairs(&const_native).expect("v_writelane const s9=69 must lower");
    let const_out = eval_64_lanes(&const_lowered);
    for lane in 0..64u32 {
        let expected = if lane == 5 {
            0xCAFE_BABE
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            const_out[lane as usize], expected,
            "v_writelane_b32 const s9=69 lane {lane}: got {:#x}, expected {:#x}",
            const_out[lane as usize], expected
        );
    }

    // (b) Dynamic (non-constant) scalar lane index s9 = 64 + 5 = 69 -> 69 & 63 = 5.
    let dyn_native = build_wave64_compute([16, 16, 1], |code| {
        push_s_mov_lit(code, 8, 0xCAFE_BABE);
        push_s_mov_lit(code, 9, 64);
        push_sop2(code, 0x000, 9, 9, 128 + 5); // s_add_u32 s9, s9, 5
        push_divergent_test_body(code, false, |code| {
            push_vop3(code, 0x361, 0, 10, 8, 9, 0);
        });
    });
    let dyn_lowered = lower_as_lane_pairs(&dyn_native).expect("v_writelane dynamic s9=69 must lower");
    let dyn_out = eval_64_lanes(&dyn_lowered);
    for lane in 0..64u32 {
        let expected = if lane == 5 {
            0xCAFE_BABE
        } else {
            0xDEAD_0000 + lane
        };
        assert_eq!(
            dyn_out[lane as usize], expected,
            "v_writelane_b32 dynamic s9=69 lane {lane}: got {:#x}, expected {:#x}",
            dyn_out[lane as usize], expected
        );
    }

    // (c) Wave32 (wave64=false): s9 = 37 -> 37 & 31 = 5.
    let mut w32 = build_wave64_compute([8, 4, 1], |code| {
        push_s_mov_lit(code, 8, 0xCAFE_BABE);
        push_s_mov_lit(code, 9, 32);
        push_sop2(code, 0x000, 9, 9, 128 + 5); // s_add_u32 s9, 32, 5 (= 37)
        push_vop2(code, 0x01a, 3, 128 + 3, 1); // v3 = v1 << 3
        push_vop2(code, 0x01c, 5, 256, 3); // v5 = v0 | v3 = lane 0..31
        push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
        push_v_mov_lit(code, 11, 0);
        push_v_mov_lit(code, 12, 0);
        push_v_mov_lit(code, 13, 0);
        push_vop3(code, 0x361, 0, 10, 8, 9, 0); // v_writelane_b32 v10, s8, s9
        push_image_store_2d(code, 10, 0, 20);
    });
    w32.wave64 = false;
    let p = crate::spill::build(&w32).expect("w32 spill");
    let st = crate::structure::structure(&p).expect("w32 structure");
    let io = crate::io::raise(&p, &w32).expect("w32 io");
    let res = crate::resource::track(&p, &w32.layout, w32.stage, Some(&st)).expect("w32 res");
    let parts = Parts {
        native: &w32,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    };
    let w32_lowered = lower(&parts).expect("w32 v_writelane s9=37 must lower");
    validate_dxil(&w32_lowered.dxil);
    let stores = w32_lowered
        .module
        .eval_wave32_texture_stores()
        .expect("w32 eval must succeed");
    for lane in 0..32u32 {
        let key = (lane & 7, lane >> 3);
        let expected = if lane == 5 { 0xCAFE_BABE } else { 0xDEAD_0000 + lane };
        assert_eq!(
            stores[&key][0], expected,
            "wave32 v_writelane_b32 s9=37 lane {lane}: got {:#x}, expected {:#x}",
            stores[&key][0], expected
        );
    }
}

/// Helper: wave64 shader with `s_and_saveexec_b64` + `s_cbranch_execz` around
/// `v_writelane_b32 v10, s8, 5`. When `extra_non_wavewise_barrier` is set, adds a
/// conditional scalar branch around `s_barrier` + LDS write so the region has a
/// non-steady meeting and `gone` falls back to group-wide liveness on 128 threads.
fn writelane_skip_shader(threads: [u32; 3], extra_non_wavewise_barrier: bool) -> NativeProgram {
    let mut native = build_wave64_compute(threads, |code| {
        push_s_mov_lit(code, 8, 0xCAFE_BABE);
        push_vop2(code, 0x01a, 3, 128 + 4, 1); // v3 = v1 << 4
        push_vop2(code, 0x01c, 5, 256, 3); // v5 = v0 | v3
        push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
        push_v_mov_lit(code, 11, 0);
        push_v_mov_lit(code, 12, 0);
        push_v_mov_lit(code, 13, 0);
        // Active lanes: even lanes (v0 & 1 == 0)
        push_vop2(code, 0x01b, 4, 128 + 1, 0);
        push_vopc(code, 0x0c2, 128, 4);
        push_sop1(code, 0x024, 4, crate::ir::VCC); // s_and_saveexec_b64 s[4:5], vcc
        let branch_at = code.len();
        push_sopp(code, 8, 0); // s_cbranch_execz +delta
        let after_branch = code.len();
        if extra_non_wavewise_barrier {
            // Conditional scalar branch around s_barrier + LDS write so the region has a
            // non-steady meeting and `gone` falls back to group-wide liveness on 128 threads.
            push_sop2(code, 0x000, 12, 0, 128 + 1); // s_add_u32 s12, s0, 1 (sets scc)
            let sb_at = code.len();
            push_sopp(code, 4, 0); // s_cbranch_scc0 +delta
            let sb_after = code.len();
            push_v_mov_lit(code, 6, 0);
            push_ds_write_b32(code, 6, 10, 0);
            push_sopp(code, 0x00a, 0); // s_barrier
            let sb_target = code.len();
            let sb_delta = ((sb_target - sb_after) / 4) as i16;
            let sb_patched = (0x17F_u32 << 23) | (4 << 16) | u32::from(sb_delta as u16);
            code[sb_at..sb_at + 4].copy_from_slice(&sb_patched.to_le_bytes());
        }
        push_vop3(code, 0x361, 0, 10, 8, 128 + 5, 0); // v_writelane_b32 v10, s8, 5
        let skip_target = code.len();
        let delta = ((skip_target - after_branch) / 4) as i16;
        let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
        code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
        push_sop1(code, 0x004, crate::ir::EXEC, 4); // s_mov_b64 exec, s[4:5]
        // Jump to a separate epilogue block so the skip target has Exit::Jump (`ended == false`).
        push_sopp(code, 2, 0); // s_branch +0 (next block)
        push_image_store_2d(code, 10, 0, 20);
    });
    if extra_non_wavewise_barrier {
        native.layout.push(RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 1,
        });
        if let StageIo::Cs(ref mut cs) = native.io {
            // Reserve 1 LDS block (512 bytes) in rsrc2 bits [23:15]
            cs.rsrc2 |= 1 << 15;
        }
    }
    native
}

#[test]
fn split_halves_writelane_stripped_skips_gone_on_byte_identical_to_dev_fps() {
    let _guard = HostWaveGuard::set(32);

    // Baseline BLAKE3 digests computed on dev/fps (824db8a) for split-halves
    // without_skips with gone_on = true. Because `self.guard()` already includes
    // `stays` (which implies `live` in `gone_site`), emitting an extra `and i1 ..., live`
    // is redundant and must not alter DXIL bytes outside LanePairs.
    const DEV_FPS_SPLIT_64_GONE_ON: &str =
        "95a7017120dc9f3190d280f69ff715df19f205b4973fb538a1675b2cb47f390d";
    const DEV_FPS_SPLIT_128_BARRIER_FREE_GONE_ON: &str =
        "835882d35aa812c7f843ab46ae6a37b173ad4f1c53e5ec521dd2f2dc6c98d8df";

    let s64 = writelane_skip_shader([16, 4, 1], false);
    let l64 = lower_stripped(&s64, false, true, false).expect("skip [16,4,1] gone_on=true must lower");
    assert_eq!(l64.wave_size, Some(32));
    let h64 = blake3::hash(&l64.dxil).to_hex().to_string();
    assert_eq!(
        h64, DEV_FPS_SPLIT_64_GONE_ON,
        "split-halves [16,4,1] without_skips gone_on=true v_writelane_b32 must emit byte-identical DXIL to dev/fps (824db8a)"
    );

    // 128-thread [16, 8, 1] skip containing s_barrier is now refused by without_skips (PR #72,
    // ir::unskippable; multi-wave unsteady meetings are also refused by lower::settle_left).
    let s128_barrier = writelane_skip_shader([16, 8, 1], true);
    let p128_barrier = crate::spill::build(&s128_barrier).expect("128-thread barrier skip IR");
    assert!(
        crate::ir::without_skips(&p128_barrier, false).is_none(),
        "without_skips must refuse to strip a skip region containing s_barrier"
    );

    // 128-thread [16, 8, 1] barrier-free split-halves skip with gone_on = true must emit
    // byte-identical DXIL to dev/fps (824db8a).
    let s128 = writelane_skip_shader([16, 8, 1], false);
    let l128 = lower_stripped(&s128, false, true, false).expect("skip [16,8,1] gone_on=true must lower");
    assert_eq!(l128.wave_size, Some(32));
    let h128 = blake3::hash(&l128.dxil).to_hex().to_string();
    assert_eq!(
        h128, DEV_FPS_SPLIT_128_BARRIER_FREE_GONE_ON,
        "split-halves [16,8,1] barrier-free without_skips gone_on=true v_writelane_b32 must emit byte-identical DXIL to dev/fps (824db8a)"
    );
}

#[test]
fn writelane_stripped_skips_and_early_outs_guard_correctly() {
    let skip_shader = writelane_skip_shader;

    // Helper: wave64 shader with an early-out (s_and_saveexec_b64 + s_cbranch_execz -> s_endpgm).
    let early_out_shader = |threads: [u32; 3]| {
        build_wave64_compute(threads, |code| {
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_vop2(code, 0x01a, 3, 128 + 4, 1);
            push_vop2(code, 0x01c, 5, 256, 3);
            push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
            push_v_mov_lit(code, 11, 0);
            push_v_mov_lit(code, 12, 0);
            push_v_mov_lit(code, 13, 0);
            push_vop2(code, 0x01b, 4, 128 + 1, 0);
            push_vopc(code, 0x0c2, 128, 4);
            push_sop1(code, 0x024, 4, crate::ir::VCC);
            let branch_at = code.len();
            push_sopp(code, 8, 0); // s_cbranch_execz endpgm
            let after_branch = code.len();
            push_vop3(code, 0x361, 0, 10, 8, 128 + 5, 0); // v_writelane_b32 v10, s8, 5
            push_image_store_2d(code, 10, 0, 20);
            let end_target = code.len();
            let delta = ((end_target - after_branch) / 4) as i16;
            let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
            code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
        })
    };

    // 1. 32-lane host (split halves without LanePairs): keep dev/fps per-lane guard (no regression).
    {
        let _guard = HostWaveGuard::set(32);

        // Reviewer's probe: [16, 4, 1] without_skips with gone_on = false.
        let s64 = skip_shader([16, 4, 1], false);
        let l_skip_off = lower_stripped(&s64, false, false, false).expect("skip gone_on=false must lower");
        assert_eq!(l_skip_off.wave_size, Some(32));
        assert_eq!(
            l_skip_off.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "[16,4,1] split-halves without_skips (gone_on=false) must keep per-lane select guard"
        );

        // [16, 4, 1] without_skips with gone_on = true.
        let l_skip_on = lower_stripped(&s64, false, true, false).expect("skip gone_on=true must lower");
        assert_eq!(l_skip_on.wave_size, Some(32));
        assert_eq!(
            l_skip_on.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "[16,4,1] split-halves without_skips (gone_on=true) must keep per-lane select guard (guard already includes stays)"
        );

        // [16, 4, 1] without_early_outs with gone_on = false and gone_on = true.
        let eo64 = early_out_shader([16, 4, 1]);
        let l_eo_off = lower_stripped(&eo64, true, false, false).expect("early_out gone_on=false must lower");
        assert_eq!(l_eo_off.wave_size, Some(32));
        assert_eq!(
            l_eo_off.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "[16,4,1] split-halves without_early_outs (gone_on=false) must keep per-lane select guard"
        );
        let l_eo_on = lower_stripped(&eo64, true, true, false).expect("early_out gone_on=true must lower");
        assert_eq!(l_eo_on.wave_size, Some(32));
        assert_eq!(
            l_eo_on.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "[16,4,1] split-halves without_early_outs (gone_on=true) must keep per-lane select guard"
        );

        // 128-thread [16, 8, 1] skip containing s_barrier is now refused by without_skips (PR #72).
        let s128_barrier = skip_shader([16, 8, 1], true);
        let p128_barrier = crate::spill::build(&s128_barrier).expect("128-thread barrier skip IR");
        assert!(
            crate::ir::without_skips(&p128_barrier, false).is_none(),
            "without_skips must refuse to strip a skip region containing s_barrier"
        );
        // 128-thread [16, 8, 1] barrier-free skip with gone_on = false and gone_on = true.
        let s128 = skip_shader([16, 8, 1], false);
        let l128_off = lower_stripped(&s128, false, false, false).expect("128-thread gone_on=false must lower");
        assert_eq!(l128_off.wave_size, Some(32));
        assert_eq!(
            l128_off.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "128-thread split-halves (gone_on=false) must keep per-lane select guard"
        );
        let l128_on = lower_stripped(&s128, false, true, false).expect("128-thread gone_on=true must lower");
        assert_eq!(l128_on.wave_size, Some(32));
        assert_eq!(
            l128_on.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, false, true)),
            "128-thread split-halves (gone_on=true) must keep per-lane guard"
        );

        // 2. LanePairs (one host wave holds all 64 console lanes via pairs): exact waveAnyTrue over both halves.
        // (a) Dead wave (all 64 lanes inactive behind stripped skip): MUST NOT write lane 5!
        let dead_wave = build_wave64_compute([16, 4, 1], |code| {
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_vop2(code, 0x01a, 3, 128 + 4, 1);
            push_vop2(code, 0x01c, 5, 256, 3);
            push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
            push_v_mov_lit(code, 11, 0);
            push_v_mov_lit(code, 12, 0);
            push_v_mov_lit(code, 13, 0);
            // Condition false for all 64 lanes: 0 > v5 (unsigned, always false since v5 >= 0).
            push_vopc(code, 0x0c4, 128, 5); // v_cmp_gt_u32 vcc, 0, v5
            push_sop1(code, 0x024, 4, crate::ir::VCC);
            let branch_at = code.len();
            push_sopp(code, 8, 0); // s_cbranch_execz +delta (stripped by without_skips)
            let after_branch = code.len();
            push_vop3(code, 0x361, 0, 10, 8, 128 + 5, 0); // v_writelane_b32 v10, s8, 5
            let skip_target = code.len();
            let delta = ((skip_target - after_branch) / 4) as i16;
            let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
            code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
            push_sop1(code, 0x004, crate::ir::EXEC, 4);
            push_image_store_2d(code, 10, 0, 20);
        });
        let dead_lp = lower_stripped(&dead_wave, false, false, true).expect("LanePairs dead-wave stripped skip must lower");
        assert_eq!(dead_lp.wave_size, Some(32));
        assert_eq!(
            dead_lp.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, true, false)),
            "LanePairs v_writelane_b32 must guard with exact waveAnyTrue over both halves"
        );
        let dead_out = eval_64_lanes(&dead_lp);
        for lane in 0..64u32 {
            assert_eq!(
                dead_out[lane as usize],
                0xDEAD_0000 + lane,
                "LanePairs dead wave (EXEC==0) must NOT write lane {lane}"
            );
        }

        // (b) Only upper-half lane 40 active (lanes 0..31 all inactive): MUST still write inactive lower-half lane 5!
        let upper_only = build_wave64_compute([16, 4, 1], |code| {
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_vop2(code, 0x01a, 3, 128 + 4, 1);
            push_vop2(code, 0x01c, 5, 256, 3);
            push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
            push_v_mov_lit(code, 11, 0);
            push_v_mov_lit(code, 12, 0);
            push_v_mov_lit(code, 13, 0);
            push_vopc(code, 0x0c2, 128 + 40, 5); // v_cmp_eq_u32 vcc, 40, v5 (only lane 40 active)
            push_sop1(code, 0x024, 4, crate::ir::VCC);
            let branch_at = code.len();
            push_sopp(code, 8, 0);
            let after_branch = code.len();
            push_vop3(code, 0x361, 0, 10, 8, 128 + 5, 0); // v_writelane_b32 v10, s8, 5
            let skip_target = code.len();
            let delta = ((skip_target - after_branch) / 4) as i16;
            let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
            code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
            push_sop1(code, 0x004, crate::ir::EXEC, 4);
            push_image_store_2d(code, 10, 0, 20);
        });
        let upper_lp = lower_stripped(&upper_only, false, false, true).expect("LanePairs upper-half-only active must lower");
        let upper_out = eval_64_lanes(&upper_lp);
        for lane in 0..64u32 {
            let expected = if lane == 5 { 0xCAFE_BABE } else { 0xDEAD_0000 + lane };
            assert_eq!(
                upper_out[lane as usize], expected,
                "LanePairs upper-half-only active lane {lane}: got {:#x}, expected {:#x}",
                upper_out[lane as usize], expected
            );
        }

        // (c) Only lower-half lane 0 active (lanes 32..63 all inactive): MUST still write inactive upper-half lane 37!
        let lower_only = build_wave64_compute([16, 4, 1], |code| {
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_vop2(code, 0x01a, 3, 128 + 4, 1);
            push_vop2(code, 0x01c, 5, 256, 3);
            push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
            push_v_mov_lit(code, 11, 0);
            push_v_mov_lit(code, 12, 0);
            push_v_mov_lit(code, 13, 0);
            push_vopc(code, 0x0c2, 128, 5); // v_cmp_eq_u32 vcc, 0, v5 (only lane 0 active)
            push_sop1(code, 0x024, 4, crate::ir::VCC);
            let branch_at = code.len();
            push_sopp(code, 8, 0);
            let after_branch = code.len();
            push_vop3(code, 0x361, 0, 10, 8, 128 + 37, 0); // v_writelane_b32 v10, s8, 37
            let skip_target = code.len();
            let delta = ((skip_target - after_branch) / 4) as i16;
            let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
            code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
            push_sop1(code, 0x004, crate::ir::EXEC, 4);
            push_image_store_2d(code, 10, 0, 20);
        });
        let lower_lp = lower_stripped(&lower_only, false, false, true).expect("LanePairs lower-half-only active must lower");
        let lower_out = eval_64_lanes(&lower_lp);
        for lane in 0..64u32 {
            let expected = if lane == 37 { 0xCAFE_BABE } else { 0xDEAD_0000 + lane };
            assert_eq!(
                lower_out[lane as usize], expected,
                "LanePairs lower-half-only active lane {lane}: got {:#x}, expected {:#x}",
                lower_out[lane as usize], expected
            );
        }
    }

    // 3. 64-lane host (one 64-lane host wave holds the whole console wave): exact waveAnyTrue over guard.
    {
        let _guard = HostWaveGuard::set(64);
        let s64 = skip_shader([16, 4, 1], false);
        let l_w64_skip = lower_stripped(&s64, false, false, false).expect("w64 host skip must lower");
        assert_eq!(l_w64_skip.wave_size, Some(64));
        assert_eq!(
            l_w64_skip.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, true, false)),
            "64-lane host without_skips (gone_on=false) must guard v_writelane_b32 with exact waveAnyTrue"
        );
        let eo64 = early_out_shader([16, 4, 1]);
        let l_w64_eo = lower_stripped(&eo64, true, false, false).expect("w64 host early_out must lower");
        assert_eq!(l_w64_eo.wave_size, Some(64));
        assert_eq!(
            l_w64_eo.module.writelane_guard_summary(0xCAFE_BABE),
            Some((true, true, false)),
            "64-lane host without_early_outs (gone_on=false) must guard v_writelane_b32 with exact waveAnyTrue"
        );
    }
}

#[test]
fn lane_pairs_dpp_carry_out_honours_dpp_enable_and_source_exec() {
    let _guard = HostWaveGuard::set(32);

    // (a) Guarded v_add_co_ci_u32 DPP quad_perm [1,0,3,2] bound_ctrl:0 fi:0 from inactive source:
    // Odd (inactive) lanes hold v2 = 0xFFFF_FFFF; v6 = 1; carry-in = 0.
    // Inactive source must suppress BOTH the v10 write AND the VCC carry-out (stored into v11).
    let inactive_native = build_wave64_compute([16, 16, 1], |code| {
        push_vop2(code, 0x01a, 3, 128 + 4, 1);
        push_vop2(code, 0x01c, 5, 256, 3);
        push_v_mov_lit(code, 2, 0xFFFF_FFFF);
        push_v_mov_lit(code, 6, 1);
        push_v_mov_lit(code, 7, 1);
        push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
        push_v_mov_lit(code, 11, 0);
        push_v_mov_lit(code, 12, 0);
        push_v_mov_lit(code, 13, 0);
        // Active lanes: even lanes (v0 & 1 == 0)
        push_vop2(code, 0x01b, 4, 128 + 1, 0);
        push_vopc(code, 0x0c2, 128, 4);
        push_sop1(code, 0x024, 4, crate::ir::VCC);
        let branch_at = code.len();
        push_sopp(code, 8, 0);
        let after_branch = code.len();
        // Clear carry-in (tracked lane mask): v_cmp_gt_u32 vcc, 0, v5 (0 > v5 is always false)
        push_vopc(code, 0x0c4, 128, 5);
        // v_add_co_ci_u32 v10, vcc, v2, v6, vcc quad_perm:[1,0,3,2] bound_ctrl:0 fi:0
        push_vop2_dpp16(code, 0x028, 10, 2, 6, 0xB1, 0xF, 0xF, false, false);
        // Capture carry-out bit inside the branch: v_cndmask_b32 v11, 0, v7(=1), vcc
        push_vop2(code, 0x001, 11, 128, 7);
        let skip_target = code.len();
        let delta = ((skip_target - after_branch) / 4) as i16;
        let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
        code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
        push_sop1(code, 0x004, crate::ir::EXEC, 4);
        push_image_store_2d(code, 10, 0, 20);
    });
    let inactive_lowered = lower_as_lane_pairs(&inactive_native).expect("guarded DPP carry-out inactive must lower");
    let inactive_rgba = eval_64_lanes_rgba(&inactive_lowered);
    for lane in 0..64u32 {
        assert_eq!(
            inactive_rgba[lane as usize][0],
            0xDEAD_0000 + lane,
            "DPP carry-out inactive source lane {lane}: vdst must be preserved"
        );
        assert_eq!(
            inactive_rgba[lane as usize][1], 0,
            "DPP carry-out inactive source lane {lane}: VCC carry-out must be 0"
        );
    }

    // (b) Guarded v_add_co_ci_u32 DPP quad_perm [1,0,3,2] bound_ctrl:0 fi:0 with active partner:
    // Lanes (lane & 3) < 2 active: v2(0xFFFF_FFFF) + v6(1) wraps to 0 with carry-out = 1.
    let active_native = build_wave64_compute([16, 16, 1], |code| {
        push_vop2(code, 0x01a, 3, 128 + 4, 1);
        push_vop2(code, 0x01c, 5, 256, 3);
        push_v_mov_lit(code, 2, 0xFFFF_FFFF);
        push_v_mov_lit(code, 6, 1);
        push_v_mov_lit(code, 7, 1);
        push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
        push_v_mov_lit(code, 11, 0);
        push_v_mov_lit(code, 12, 0);
        push_v_mov_lit(code, 13, 0);
        push_vop2(code, 0x01b, 4, 128 + 3, 0);
        push_vopc(code, 0x0c4, 128 + 2, 4);
        push_sop1(code, 0x024, 4, crate::ir::VCC);
        let branch_at = code.len();
        push_sopp(code, 8, 0);
        let after_branch = code.len();
        push_vopc(code, 0x0c4, 128, 5);
        push_vop2_dpp16(code, 0x028, 10, 2, 6, 0xB1, 0xF, 0xF, false, false);
        push_vop2(code, 0x001, 11, 128, 7);
        let skip_target = code.len();
        let delta = ((skip_target - after_branch) / 4) as i16;
        let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
        code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
        push_sop1(code, 0x004, crate::ir::EXEC, 4);
        push_image_store_2d(code, 10, 0, 20);
    });
    let active_lowered = lower_as_lane_pairs(&active_native).expect("guarded DPP carry-out active must lower");
    let active_rgba = eval_64_lanes_rgba(&active_lowered);
    for lane in 0..64u32 {
        let on = (lane & 3) < 2;
        assert_eq!(
            active_rgba[lane as usize][0],
            if on { 0 } else { 0xDEAD_0000 + lane },
            "DPP carry-out active source lane {lane}: vdst"
        );
        assert_eq!(
            active_rgba[lane as usize][1],
            u32::from(on),
            "DPP carry-out active source lane {lane}: VCC carry-out"
        );
    }

    // (c) Unguarded v_add_co_ci_u32 DPP row_shr:1 bound_ctrl:0:
    // Out-of-bounds lanes (lane % 16 == 0) must keep vdst AND have VCC carry-out = 0;
    // in-bounds lanes add 0xFFFF_FFFF + 1 = 0 with VCC carry-out = 1.
    let oob_native = build_wave64_compute([16, 16, 1], |code| {
        push_vop2(code, 0x01a, 3, 128 + 4, 1);
        push_vop2(code, 0x01c, 5, 256, 3);
        push_v_mov_lit(code, 2, 0xFFFF_FFFF);
        push_v_mov_lit(code, 6, 1);
        push_v_mov_lit(code, 7, 1);
        push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
        push_v_mov_lit(code, 11, 0xBAD0_0000);
        push_v_mov_lit(code, 12, 0);
        push_v_mov_lit(code, 13, 0);
        push_vopc(code, 0x0c4, 128, 5);
        push_vop2_dpp16(code, 0x028, 10, 2, 6, 0x111, 0xF, 0xF, false, false);
        push_vop2(code, 0x001, 11, 128, 7);
        push_image_store_2d(code, 10, 0, 20);
    });
    let oob_lowered = lower_as_lane_pairs(&oob_native).expect("unguarded DPP row_shr:1 carry-out must lower");
    let oob_rgba = eval_64_lanes_rgba(&oob_lowered);
    for lane in 0..64u32 {
        let in_bounds = (lane & 15) != 0;
        assert_eq!(
            oob_rgba[lane as usize][0],
            if in_bounds { 0 } else { 0xDEAD_0000 + lane },
            "unguarded DPP row_shr:1 bound_ctrl:0 lane {lane}: vdst"
        );
        assert_eq!(
            oob_rgba[lane as usize][1],
            u32::from(in_bounds),
            "unguarded DPP row_shr:1 bound_ctrl:0 lane {lane}: VCC carry-out"
        );
    }
}

#[test]
fn pixel_shader_quad_dpp_bound_ctrl0_checks_source_exec() {
    let _guard = HostWaveGuard::set(32);

    let build_ps = |bank_mask: u8| {
        let mut code = Vec::new();
        // v0 is SV_Position.x (from input_addr bit 8).
        push_v_mov_lit(&mut code, 2, 0x1234_5678);
        push_v_mov_lit(&mut code, 10, 0xDEAD_BEEF);
        push_v_mov_lit(&mut code, 11, 0);
        push_v_mov_lit(&mut code, 12, 0);
        push_v_mov_lit(&mut code, 13, 0);
        // Divergent EXEC predication (branchless s_and_saveexec_b64 without s_cbranch_execz,
        // so all lanes remain in the block with a per-lane EXEC guard).
        push_vopc(&mut code, 0x0c5, 128, 0); // v_cmp_ne_u32 vcc, 0, v0
        push_sop1(&mut code, 0x024, 4, crate::ir::VCC); // s_and_saveexec_b64 s[4:5], vcc
        // DPP16 quad_perm:[1,0,3,2] bound_ctrl:0 fi:0
        push_v_mov_dpp16(&mut code, 10, 2, 0xB1, 0xF, bank_mask, false, false);
        push_sop1(&mut code, 0x004, crate::ir::EXEC, 4);
        // exp mrt0 v10, v11, v12, v13 done
        let w0 = (0x3E_u32 << 26) | (1 << 11) | 0xF;
        let w1 = 10u32 | (11u32 << 8) | (12u32 << 16) | (13u32 << 24);
        code.extend_from_slice(&w0.to_le_bytes());
        code.extend_from_slice(&w1.to_le_bytes());
        push_sopp(&mut code, 1, 0);

        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: true,
            vgprs: 16,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 1 << 8,
                db_shader_control: 0,
                patches: Vec::new(),
            },
            code,
        };
        let p = crate::spill::build(&native).expect("ps spill::build");
        let st = crate::structure::structure(&p).expect("ps structure");
        let io = crate::io::raise(&p, &native).expect("ps io::raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("ps resource::track");
        let inputs = vec![SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
        }];
        let outputs = vec![SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
        }];
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs,
            outputs,
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let lowered = lower(&parts).expect("ps quad DPP bound_ctrl:0 must lower");
        validate_dxil(&lowered.dxil);
        lowered
    };

    // Fast path: row_mask=0xF, bank_mask=0xF.
    let ps_full = build_ps(0xF);
    assert!(
        ps_full.module.has_quad_exec_select(),
        "pixel-shader quad DPP bound_ctrl:0 (full mask) must check source EXEC via quadOp/quadReadLaneAt"
    );
    // Masked path: row_mask=0xF, bank_mask=0x3.
    let ps_masked = build_ps(0x3);
    assert!(
        ps_masked.module.has_quad_exec_select(),
        "pixel-shader quad DPP bound_ctrl:0 (partial bank_mask) must check source EXEC via quadOp/quadReadLaneAt"
    );
}

#[test]
fn interpreter_sext_and_wave_read_at_activity() {
    use super::super::bitcode::{Attr, Bin, Cast, Module, Term, pred};

    // (a) Verify Cast::SExt sign-extends narrow integers (i1 -> i32, i8 -> i32, i8 -> i16).
    let mut m = Module::default();
    let b0 = m.new_block();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i16t = m.int(16);
    let i32t = m.int(32);
    let void = m.void();
    let lane_fn_ty = m.func_ty(i32t, vec![i32t]);
    m.ptr(lane_fn_ty);
    let lane_fn = m.function("dx.op.waveGetLaneIndex", lane_fn_ty, Some(Attr::ReadOnly), false);
    let k111 = m.i32(111);
    let lane = m.call(b0, lane_fn, vec![k111]);
    let k1 = m.i32(1);
    let odd_bits = m.bin(b0, Bin::And, lane, k1);
    let k0 = m.i32(0);
    let is_odd = m.cmp(b0, pred::NE, odd_bits, k0);
    let sext_i1 = m.cast(b0, Cast::SExt, is_odd, i32t);
    let k_neg = m.int_const(i8t, -128);
    let sext_i8 = m.cast(b0, Cast::SExt, k_neg, i32t);
    let sext_i8_to_i16 = m.cast(b0, Cast::SExt, k_neg, i16t);
    let sext_i16_zext = m.cast(b0, Cast::ZExt, sext_i8_to_i16, i32t);
    let store_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t, i32t, i32t, i32t, i32t, i32t, i8t]);
    m.ptr(store_ty);
    let store_fn = m.function("dx.op.textureStore.i32", store_ty, Some(Attr::NoUnwind), false);
    let k67 = m.i32(67);
    let kmask = m.i8(15);
    m.call(b0, store_fn, vec![k67, k0, lane, k0, k0, sext_i1, sext_i8, sext_i16_zext, k0, kmask]);
    m.terminate(b0, Term::Ret);
    let _ = i1t;
    let stores = m.eval_wave32_texture_stores().expect("SExt eval must succeed");
    assert_eq!(stores[&(0, 0)][0], 0, "sext i1 0 -> i32 must be 0");
    assert_eq!(stores[&(1, 0)][0], 0xFFFF_FFFF, "sext i1 1 -> i32 must be -1");
    assert_eq!(stores[&(0, 0)][1], 0xFFFF_FF80, "sext i8 -128 -> i32 must be 0xFFFF_FF80");
    assert_eq!(stores[&(0, 0)][2], 0x0000_FF80, "sext i8 -128 -> i16 must mask to 0xFF80");

    // (b) Verify WAVE_READ_AT rejects reading from an inactive host lane.
    let mut bad = Module::default();
    let entry = bad.new_block();
    let then_b = bad.new_block();
    let join_b = bad.new_block();
    let i32t = bad.int(32);
    let lane_fn_ty = bad.func_ty(i32t, vec![i32t]);
    bad.ptr(lane_fn_ty);
    let lane_fn = bad.function("dx.op.waveGetLaneIndex", lane_fn_ty, Some(Attr::ReadOnly), false);
    let read_fn_ty = bad.func_ty(i32t, vec![i32t, i32t, i32t]);
    bad.ptr(read_fn_ty);
    let read_fn = bad.function("dx.op.waveReadLaneAt.i32", read_fn_ty, Some(Attr::NoUnwind), false);
    let k111 = bad.i32(111);
    let k117 = bad.i32(117);
    let k1 = bad.i32(1);
    let k0 = bad.i32(0);
    let lane = bad.call(entry, lane_fn, vec![k111]);
    let bit0 = bad.bin(entry, Bin::And, lane, k1);
    let is_even = bad.cmp(entry, pred::EQ, bit0, k0);
    bad.terminate(entry, Term::CondBr(is_even, then_b, join_b));
    // Inside then_b only even lanes are active; reading odd lane (lane ^ 1) must error.
    let partner = bad.bin(then_b, Bin::Xor, lane, k1);
    bad.call(then_b, read_fn, vec![k117, lane, partner]);
    bad.terminate(then_b, Term::Br(join_b));
    bad.terminate(join_b, Term::Ret);
    let err = bad
        .eval_wave32_texture_stores()
        .expect_err("WAVE_READ_AT from inactive host lane must return Err");
    assert!(
        err.contains("inactive host lane"),
        "unexpected error message: {err}"
    );

    // (c) Verify WAVE_READ_AT rejects out-of-range host lane >= 32 instead of masking.
    let mut oob = Module::default();
    let entry = oob.new_block();
    let i32t = oob.int(32);
    let lane_fn_ty = oob.func_ty(i32t, vec![i32t]);
    oob.ptr(lane_fn_ty);
    let lane_fn = oob.function("dx.op.waveGetLaneIndex", lane_fn_ty, Some(Attr::ReadOnly), false);
    let read_fn_ty = oob.func_ty(i32t, vec![i32t, i32t, i32t]);
    oob.ptr(read_fn_ty);
    let read_fn = oob.function("dx.op.waveReadLaneAt.i32", read_fn_ty, Some(Attr::NoUnwind), false);
    let k111 = oob.i32(111);
    let k117 = oob.i32(117);
    let k32 = oob.i32(32);
    let lane = oob.call(entry, lane_fn, vec![k111]);
    oob.call(entry, read_fn, vec![k117, lane, k32]);
    oob.terminate(entry, Term::Ret);
    let err = oob
        .eval_wave32_texture_stores()
        .expect_err("WAVE_READ_AT lane >= 32 must return Err");
    assert!(
        err.contains("out-of-range host lane"),
        "unexpected error message: {err}"
    );
}

/// Builds the same synthetic shadow shaders exercised by `shadow_lowering_tests` at the given
/// wave mode (`wave64: false` for w32, `wave64: true` for w64) and returns `(name, blake3_hex)`.
fn collect_all_digests() -> Vec<(&'static str, String)> {
    const LINEAR_CMP_SAMPLER: [u32; 4] = [0x0000_0000, 0x0000_0000, 0x0050_0000, 0x0000_0000];
    #[allow(clippy::too_many_arguments)]
    fn push_mimg(
        code: &mut Vec<u8>,
        op: u8,
        vdata: u8,
        vaddr: u8,
        srsrc: u8,
        ssamp: u8,
        dmask: u8,
        dim: u8,
        a16: bool,
    ) {
        let w0 = (0x3C_u32 << 26)
            | (u32::from(op) << 18)
            | (u32::from(dmask & 0xF) << 8)
            | (u32::from(dim & 7) << 3);
        let w1 = u32::from(vaddr)
            | (u32::from(vdata) << 8)
            | (u32::from(srsrc >> 2) << 16)
            | (u32::from(ssamp >> 2) << 21)
            | (u32::from(a16) << 30);
        code.extend_from_slice(&w0.to_le_bytes());
        code.extend_from_slice(&w1.to_le_bytes());
    }
    fn push_exp_mrt0(code: &mut Vec<u8>, v0: u8, v1: u8, v2: u8, v3: u8) {
        let w0 = (0x3E_u32 << 26) | (1 << 11) | 0xF;
        let w1 = u32::from(v0)
            | (u32::from(v1) << 8)
            | (u32::from(v2) << 16)
            | (u32::from(v3) << 24);
        code.extend_from_slice(&w0.to_le_bytes());
        code.extend_from_slice(&w1.to_le_bytes());
    }
    fn lower_shadow(stage: HwStage, wave64: bool, body: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut code = Vec::new();
        push_s_mov_lit(&mut code, 1, 0);
        push_s_load_dwordx8(&mut code, 8, 0, 0);
        for (i, &w) in LINEAR_CMP_SAMPLER.iter().enumerate() {
            push_s_mov_lit(&mut code, 16 + i as u8, w);
        }
        body(&mut code);
        push_sopp(&mut code, 1, 0);
        let (io_stage, outputs, mut layout, mut used) = match stage {
            HwStage::Ps => (
                StageIo::Ps {
                    inputs: Vec::new(),
                    input_addr: 0,
                    db_shader_control: 0,
                    patches: Vec::new(),
                },
                vec![SigElement {
                    name: "SV_Target".into(),
                    index: 0,
                    kind: 16,
                    comp: 9,
                    interp: 0,
                    row: Some(0),
                    col: 0,
                    cols: 4,
                    usage: 0,
                    half: false,
                }],
                Vec::new(),
                Vec::new(),
            ),
            HwStage::Cs => (
                StageIo::Cs(ComputeIo {
                    rsrc2: 3 << 1,
                    threads: [8, 8, 1],
                }),
                Vec::new(),
                vec![RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 2,
                    slot: 1,
                }],
                vec![UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 8,
                    user_data: 2,
                    slot: 1,
                }],
            ),
            _ => unreachable!(),
        };
        layout.insert(
            0,
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
        );
        used.insert(
            0,
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            },
        );
        let native = NativeProgram {
            stage,
            wave64,
            vgprs: 32,
            layout,
            used,
            io: io_stage,
            code,
        };
        let p = crate::spill::build(&native).expect("spill::build");
        let st = crate::structure::structure(&p).expect("structure");
        let io = crate::io::raise(&p, &native).expect("io::raise");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs,
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let lowered = lower(&parts).expect("lower");
        blake3::hash(&lowered.dxil).to_hex().to_string()
    }

    let mut out = Vec::new();
    for wave64 in [false, true] {
        let names: [(&'static str, HwStage, fn(&mut Vec<u8>)); 16] = if !wave64 {
            [
                ("shadow_gather4_c_lz_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_o_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x4, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_arr_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 5, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_cube_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 1.5f32.to_bits());
                    push_v_mov_lit(code, 2, 1.5f32.to_bits());
                    push_v_mov_lit(code, 3, 0.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 3, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_o_cs_w32", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
                ("shadow_sample_c_lz_o_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_cl_o_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 1.25f32.to_bits());
                    push_mimg(code, 0x039, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_lz_o_wide_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_o_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 2u32 | (((-3i32 as u32) & 0x3F) << 8));
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_mimg(code, 0x038, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_l_o_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 2u32 | (((-3i32 as u32) & 0x3F) << 8));
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_l_o_wide_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_cs_sample_gather_w32", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 0.0f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x028, 10, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x02c, 11, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x048, 12, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                    push_mimg(code, 0x008, 12, 20, 20, 0, 0xF, 1, false);
                }),
                ("shadow_gather4_c_l_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_sample_c_dmask2_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x2, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_a16_w32", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0x3400u32 | (0x3A00u32 << 16));
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x3, 1, true);
                    push_exp_mrt0(code, 10, 11, 10, 11);
                }),
                ("shadow_cs_sample_cl_o_w32", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 0.5f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x031, 10, 0, 8, 16, 0xF, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
            ]
        } else {
            [
                ("shadow_gather4_c_lz_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_o_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x4, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_arr_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 5, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_cube_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 1.5f32.to_bits());
                    push_v_mov_lit(code, 2, 1.5f32.to_bits());
                    push_v_mov_lit(code, 3, 0.0f32.to_bits());
                    push_mimg(code, 0x04f, 10, 0, 8, 16, 0x1, 3, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_gather4_c_lz_o_cs_w64", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x05f, 10, 0, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
                ("shadow_sample_c_lz_o_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_cl_o_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 1.25f32.to_bits());
                    push_mimg(code, 0x039, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_lz_o_wide_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_mimg(code, 0x03f, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_o_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 2u32 | (((-3i32 as u32) & 0x3F) << 8));
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_mimg(code, 0x038, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_l_o_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 2u32 | (((-3i32 as u32) & 0x3F) << 8));
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_l_o_wide_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 12u32);
                    push_v_mov_lit(code, 1, 0.625f32.to_bits());
                    push_v_mov_lit(code, 2, 0.125f32.to_bits());
                    push_v_mov_lit(code, 3, 0.875f32.to_bits());
                    push_v_mov_lit(code, 4, 2.0f32.to_bits());
                    push_mimg(code, 0x03c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_cs_sample_gather_w64", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 1, 0.5f32.to_bits());
                    push_v_mov_lit(code, 2, 0.25f32.to_bits());
                    push_v_mov_lit(code, 3, 0.75f32.to_bits());
                    push_v_mov_lit(code, 4, 0.0f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x028, 10, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x02c, 11, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x048, 12, 1, 8, 16, 0x1, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                    push_mimg(code, 0x008, 12, 20, 20, 0, 0xF, 1, false);
                }),
                ("shadow_gather4_c_l_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 1.0f32.to_bits());
                    push_mimg(code, 0x04c, 10, 0, 8, 16, 0x1, 1, false);
                    push_exp_mrt0(code, 10, 11, 12, 13);
                }),
                ("shadow_sample_c_dmask2_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x2, 1, false);
                    push_exp_mrt0(code, 10, 10, 10, 10);
                }),
                ("shadow_sample_c_a16_w64", HwStage::Ps, |code| {
                    push_v_mov_lit(code, 0, 0.5f32.to_bits());
                    push_v_mov_lit(code, 1, 0x3400u32 | (0x3A00u32 << 16));
                    push_mimg(code, 0x02f, 10, 0, 8, 16, 0x3, 1, true);
                    push_exp_mrt0(code, 10, 11, 10, 11);
                }),
                ("shadow_cs_sample_cl_o_w64", HwStage::Cs, |code| {
                    push_s_mov_lit(code, 3, 0);
                    push_s_load_dwordx8(code, 20, 2, 0);
                    push_v_mov_lit(code, 0, 1u32 | (0x3Fu32 << 8));
                    push_v_mov_lit(code, 1, 0.25f32.to_bits());
                    push_v_mov_lit(code, 2, 0.75f32.to_bits());
                    push_v_mov_lit(code, 3, 0.5f32.to_bits());
                    push_v_mov_lit(code, 20, 0);
                    push_v_mov_lit(code, 21, 0);
                    push_mimg(code, 0x031, 10, 0, 8, 16, 0xF, 1, false);
                    push_mimg(code, 0x008, 10, 20, 20, 0, 0xF, 1, false);
                }),
            ]
        };
        for (label, stage, body) in names {
            out.push((label, lower_shadow(stage, wave64, body)));
        }
    }

    // Wave64 LanePairs synthetics without the four ops
    let lp_valu = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_vop2_lit(code, 0x025, 10, 7, 2);
        });
    });
    out.push((
        "lp_no_ops_divergent_valu",
        blake3::hash(&lower_as_lane_pairs(&lp_valu).unwrap().dxil).to_hex().to_string(),
    ));

    let lp_ballot = build_wave64_compute([16, 16, 1], |code| {
        push_divergent_test_body(code, false, |code| {
            push_sop1(code, 0x010, 6, crate::ir::EXEC); // s_bcnt1_i32_b64 s6, exec
            push_vop2(code, 0x025, 10, 6, 2); // v_add_nc_u32 v10, s6, v2
        });
    });
    out.push((
        "lp_no_ops_divergent_ballot",
        blake3::hash(&lower_as_lane_pairs(&lp_ballot).unwrap().dxil).to_hex().to_string(),
    ));

    // Wave64 LanePairs synthetics using each of the four ops ONLY where every lane is active (guard == None)
    let lp_unguarded = |op: fn(&mut Vec<u8>)| {
        let native = build_wave64_compute([16, 16, 1], |code| {
            push_s_mov_lit(code, 6, 0x6745_2301);
            push_s_mov_lit(code, 7, 0xEFCD_AB89);
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_vop2(code, 0x01a, 3, 128 + 4, 1);
            push_vop2(code, 0x01c, 5, 256, 3);
            push_vop2_lit(code, 0x025, 2, 0x100, 5);
            push_vop2_lit(code, 0x025, 10, 0xDEAD_0000, 5);
            push_v_mov_lit(code, 11, 0);
            push_v_mov_lit(code, 12, 0);
            push_v_mov_lit(code, 13, 0);
            // Every lane is active here (before the divergent branch):
            op(code);
            // Divergent branch so LanePairs has a wide branch + ballot (stays wave64 -> paired):
            push_vop2(code, 0x01b, 4, 128 + 1, 0);
            push_vopc(code, 0x0c2, 128, 4);
            push_sop1(code, 0x024, 4, crate::ir::VCC);
            let branch_at = code.len();
            push_sopp(code, 8, 0);
            let after_branch = code.len();
            push_vop2_lit(code, 0x025, 11, 1, 10);
            let skip_target = code.len();
            let delta = ((skip_target - after_branch) / 4) as i16;
            let patched = (0x17F_u32 << 23) | (8 << 16) | u32::from(delta as u16);
            code[branch_at..branch_at + 4].copy_from_slice(&patched.to_le_bytes());
            push_sop1(code, 0x004, crate::ir::EXEC, 4);
            push_image_store_2d(code, 10, 0, 20);
        });
        blake3::hash(&lower_as_lane_pairs(&native).unwrap().dxil).to_hex().to_string()
    };
    out.push(("lp_unguarded_ds_swizzle", lp_unguarded(|c| push_ds_swizzle(c, 10, 2, 0x80B1))));
    out.push((
        "lp_unguarded_dpp_bc0",
        lp_unguarded(|c| push_v_mov_dpp16(c, 10, 2, 0xB1, 0xF, 0xF, false, false)),
    ));
    out.push((
        "lp_unguarded_permlane16",
        lp_unguarded(|c| push_vop3(c, 0x377, 0, 10, 256 + 2, 6, 7)),
    ));
    out.push((
        "lp_unguarded_writelane",
        lp_unguarded(|c| push_vop3(c, 0x361, 0, 10, 8, 128 + 37, 0)),
    ));

    // Guarded LanePairs synthetics of the four ops (expected to change digest!)
    let lp_guarded = |op: fn(&mut Vec<u8>)| {
        let native = build_wave64_compute([16, 16, 1], |code| {
            push_s_mov_lit(code, 6, 0x6745_2301);
            push_s_mov_lit(code, 7, 0xEFCD_AB89);
            push_s_mov_lit(code, 8, 0xCAFE_BABE);
            push_divergent_test_body(code, false, op);
        });
        blake3::hash(&lower_as_lane_pairs(&native).unwrap().dxil).to_hex().to_string()
    };
    out.push(("lp_guarded_ds_swizzle", lp_guarded(|c| push_ds_swizzle(c, 10, 2, 0x80B1))));
    out.push((
        "lp_guarded_dpp_bc0",
        lp_guarded(|c| push_v_mov_dpp16(c, 10, 2, 0xB1, 0xF, 0xF, false, false)),
    ));
    out.push((
        "lp_guarded_permlane16",
        lp_guarded(|c| push_vop3(c, 0x377, 0, 10, 256 + 2, 6, 7)),
    ));
    out.push((
        "lp_guarded_writelane",
        lp_guarded(|c| push_vop3(c, 0x361, 0, 10, 8, 128 + 37, 0)),
    ));

    out
}

#[test]
fn unaffected_shaders_emit_byte_identical_dxil_to_dev_fps() {
    let _guard = HostWaveGuard::set(32);

    // Baseline BLAKE3 digests recorded on dev/fps before the LanePairs EXEC fix.
    const UNCHANGED: &[(&str, &str)] = &[
        ("shadow_gather4_c_lz_w32", "66c60930dbfe3d01f826e895a84c19163cce10fb2b0296a6058bb50e82685b9c"),
        ("shadow_gather4_c_lz_o_w32", "84b3c919647e0d03bd9bb175662a46cacbe6aac88e64f4d901dffc0c6bc137c0"),
        ("shadow_gather4_c_lz_arr_w32", "07e31a27a2fe96e4344dc313dc7da553211df000df07e82c21f4ecb774a4a61f"),
        ("shadow_gather4_c_lz_cube_w32", "88dbd21f52f75f4b6b1dcd37d1f50be4478c16881041bce665f14990afd42fe4"),
        ("shadow_gather4_c_lz_o_cs_w32", "f08369004d921bfdab5ef882eff089122e6bcd7be494c37d11c1df11d57a4bef"),
        ("shadow_sample_c_lz_o_w32", "21ea502af5e5847b86d8fd35eadaa48513be98bcd610855691e55b18d566a60f"),
        ("shadow_sample_c_cl_o_w32", "bf5b5d11f0e73f915645dcb6cc264ee9a2749194505835908024e6eff700e863"),
        ("shadow_sample_c_lz_o_wide_w32", "7c85276c882538b99d90dfd77ee895190e2ec0b1d1a557b4bf4051e4f9dfaaa4"),
        ("shadow_sample_c_o_w32", "f1f2866d5915a19aa505b0a7a9317ef26df27c6899f6a096ca05a304c71c4165"),
        ("shadow_sample_c_l_o_w32", "4519dda78f64195d0c923b81184a133832d45c961cb2cb8bbf0af3df1ffeff34"),
        ("shadow_sample_c_l_o_wide_w32", "e67b2905d5f0e7821c56e3a37dd62526e93f391fa2928f0defa3367fd94e0bc5"),
        ("shadow_cs_sample_gather_w32", "7afff071c373e4711ea8d0aa25038ab608cb4fffc29facab4528dfd34678b6a7"),
        ("shadow_gather4_c_l_w32", "0e30d2fda5b0cc935257605f66360c3be8a7583f52b4025874eedfe94475b93b"),
        ("shadow_sample_c_dmask2_w32", "08568b5891615216e0537673d14e1110d687b5cf52e6c4bb72d9fa9dea9b6ddc"),
        ("shadow_sample_c_a16_w32", "a6197af0706d5f290b73d2ec0a8e7aa7d8272de200a7f98aad4018f027106516"),
        ("shadow_cs_sample_cl_o_w32", "7f15c25f6db91e2ea5744011613236fbdc75840bd9ecff476f58cf2a18eed8e1"),
        ("shadow_gather4_c_lz_w64", "66c60930dbfe3d01f826e895a84c19163cce10fb2b0296a6058bb50e82685b9c"),
        ("shadow_gather4_c_lz_o_w64", "84b3c919647e0d03bd9bb175662a46cacbe6aac88e64f4d901dffc0c6bc137c0"),
        ("shadow_gather4_c_lz_arr_w64", "07e31a27a2fe96e4344dc313dc7da553211df000df07e82c21f4ecb774a4a61f"),
        ("shadow_gather4_c_lz_cube_w64", "88dbd21f52f75f4b6b1dcd37d1f50be4478c16881041bce665f14990afd42fe4"),
        ("shadow_gather4_c_lz_o_cs_w64", "f08369004d921bfdab5ef882eff089122e6bcd7be494c37d11c1df11d57a4bef"),
        ("shadow_sample_c_lz_o_w64", "21ea502af5e5847b86d8fd35eadaa48513be98bcd610855691e55b18d566a60f"),
        ("shadow_sample_c_cl_o_w64", "bf5b5d11f0e73f915645dcb6cc264ee9a2749194505835908024e6eff700e863"),
        ("shadow_sample_c_lz_o_wide_w64", "7c85276c882538b99d90dfd77ee895190e2ec0b1d1a557b4bf4051e4f9dfaaa4"),
        ("shadow_sample_c_o_w64", "f1f2866d5915a19aa505b0a7a9317ef26df27c6899f6a096ca05a304c71c4165"),
        ("shadow_sample_c_l_o_w64", "4519dda78f64195d0c923b81184a133832d45c961cb2cb8bbf0af3df1ffeff34"),
        ("shadow_sample_c_l_o_wide_w64", "e67b2905d5f0e7821c56e3a37dd62526e93f391fa2928f0defa3367fd94e0bc5"),
        ("shadow_cs_sample_gather_w64", "7afff071c373e4711ea8d0aa25038ab608cb4fffc29facab4528dfd34678b6a7"),
        ("shadow_gather4_c_l_w64", "0e30d2fda5b0cc935257605f66360c3be8a7583f52b4025874eedfe94475b93b"),
        ("shadow_sample_c_dmask2_w64", "08568b5891615216e0537673d14e1110d687b5cf52e6c4bb72d9fa9dea9b6ddc"),
        ("shadow_sample_c_a16_w64", "a6197af0706d5f290b73d2ec0a8e7aa7d8272de200a7f98aad4018f027106516"),
        ("shadow_cs_sample_cl_o_w64", "f41a31089764ea377ca059ae5a236a3b3e5724cfea62a5bcfe494a2fc5bc071c"),
        ("lp_no_ops_divergent_valu", "1f917ad37ee96c1f4adffd66fc9cfd6aba7e3741ce05669cbc8ce8826e262d86"),
        ("lp_no_ops_divergent_ballot", "6cbf9b195b6c71e6e8c91b9a7cd73c02ee0a7544e123c22b665c44da923a25e2"),
        // Updated from dev/fps for PR #68's 6-bit WAVE_READ_AT mask in pairs.rs (`(lane & 32) == 0`).
        ("lp_unguarded_ds_swizzle", "494a17e21019a0842ce44738f580ee037db7acab9e9d21b16a77a861cc5c0e26"),
        ("lp_unguarded_dpp_bc0", "48058205b96e84cf888695bcea647a28b00e66450a6184aea8d6f5cf2e21ca09"),
        ("lp_unguarded_permlane16", "5b59abbdcc52660bf0b2911ae5b0252f7348718f63686c889d7805abd4e88d06"),
        ("lp_unguarded_writelane", "b91a293af14ae4b2316fc7f9c67250957b5efc9a55805493008b8097596163dc"),
    ];
    const CHANGED_FROM_DEV_FPS: &[(&str, &str)] = &[
        ("lp_guarded_ds_swizzle", "a1cdb6b949bf8028b29be47c991a4c9b09595ea2360593cc545ff2520f5240e5"),
        ("lp_guarded_dpp_bc0", "f1a189b5d4a95e29b76caca7ee0f9e7b3416dc4570afea86f267a2088c5d498a"),
        ("lp_guarded_permlane16", "db8a3159ee6b6a47a7a3f0eece8a45432606ea6166f23118f2ae455a99a6cf84"),
        ("lp_guarded_writelane", "1aaed5adaafc71561f05d726851a44f98406c1d17c0db32ec546e3256b4bb155"),
    ];

    let actual: HashMap<&str, String> = collect_all_digests().into_iter().collect();
    for &(name, expected) in UNCHANGED {
        let got = actual
            .get(name)
            .unwrap_or_else(|| panic!("missing digest for {name}"));
        assert_eq!(
            got, expected,
            "unaffected shader {name} changed DXIL digest from dev/fps"
        );
    }
    for &(name, old_digest) in CHANGED_FROM_DEV_FPS {
        let got = actual
            .get(name)
            .unwrap_or_else(|| panic!("missing digest for {name}"));
        assert_ne!(
            got, old_digest,
            "guarded LanePairs shader {name} should change DXIL digest after EXEC fix"
        );
    }
}
