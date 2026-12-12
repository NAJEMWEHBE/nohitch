//! Regression and byte-identity tests for stripped early-out / skip guards (Bugs A–E).

use super::*;
use crate::dxbc::Container;
use crate::gfx10;
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};

fn empty_dxbc() -> Vec<u8> {
    let mut raw = Vec::with_capacity(32);
    raw.extend_from_slice(b"DXBC");
    raw.extend_from_slice(&[0u8; 16]);
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&32u32.to_le_bytes());
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw
}

fn validate_dxil_container(dxil: &[u8]) {
    let loaded = match super::validator::Validator::default_path() {
        Some(path) => super::validator::Validator::load(Some(&path)),
        None => super::validator::Validator::load(None),
    };
    match loaded {
        Ok(mut v) => {
            let mut container = dxil.to_vec();
            v.validate(&mut container)
                .unwrap_or_else(|e| panic!("DXIL validation failed: {e}"));
        }
        Err(why) => {
            if std::env::var_os("CI").is_some() {
                panic!("DXIL validation cannot be skipped in CI: dxil.dll unavailable ({why})");
            }
            eprintln!("WARNING: DXIL validation skipped (dxil.dll unavailable: {why})");
        }
    }
}

struct Asm {
    words: Vec<u32>,
}

impl Asm {
    fn new() -> Self {
        Self { words: Vec::new() }
    }

    fn pos(&self) -> usize {
        self.words.len()
    }

    fn push(&mut self, w: u32) {
        self.words.push(w);
    }

    fn patch_sopp_branch(&mut self, at: usize, target: usize) {
        let delta = (target as isize - at as isize - 1) as i16 as u16;
        self.words[at] = (self.words[at] & 0xFFFF_0000) | u32::from(delta);
    }

    fn into_bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for w in self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    // SOPP helpers
    fn s_nop(&mut self) {
        self.push(0x17F_u32 << 23);
    }

    fn s_endpgm(&mut self) {
        self.push((0x17F_u32 << 23) | (0x001 << 16));
    }

    fn s_endpgm_saved(&mut self) {
        self.push((0x17F_u32 << 23) | (0x01b << 16));
    }

    fn s_code_end(&mut self) {
        self.push((0x17F_u32 << 23) | (0x01f << 16));
    }

    fn s_barrier(&mut self) {
        self.push((0x17F_u32 << 23) | (0x00a << 16));
    }

    fn s_sendmsg(&mut self, imm: u16) {
        self.push((0x17F_u32 << 23) | (0x010 << 16) | u32::from(imm));
    }

    fn s_sendmsghalt(&mut self, imm: u16) {
        self.push((0x17F_u32 << 23) | (0x011 << 16) | u32::from(imm));
    }

    fn s_round_mode(&mut self, imm: u16) {
        self.push((0x17F_u32 << 23) | (0x024 << 16) | u32::from(imm));
    }

    fn s_denorm_mode(&mut self, imm: u16) {
        self.push((0x17F_u32 << 23) | (0x025 << 16) | u32::from(imm));
    }

    fn s_wakeup(&mut self) {
        self.push((0x17F_u32 << 23) | (0x003 << 16));
    }

    fn s_icache_inv(&mut self) {
        self.push((0x17F_u32 << 23) | (0x013 << 16));
    }

    fn s_cbranch_scc1_placeholder(&mut self) -> usize {
        let at = self.pos();
        self.push((0x17F_u32 << 23) | (0x005 << 16));
        at
    }

    fn s_cbranch_execz_placeholder(&mut self) -> usize {
        let at = self.pos();
        self.push((0x17F_u32 << 23) | (0x008 << 16));
        at
    }

    // SOPK helpers
    fn s_getreg_b32(&mut self, sdst: u32, hwreg: u16) {
        self.push((0xB_u32 << 28) | (0x012 << 23) | (sdst << 16) | u32::from(hwreg));
    }

    fn s_setreg_b32(&mut self, hwreg: u16, ssrc: u32) {
        self.push((0xB_u32 << 28) | (0x013 << 23) | (ssrc << 16) | u32::from(hwreg));
    }

    fn s_setreg_imm32_b32(&mut self, hwreg: u16, lit: u32) {
        self.push((0xB_u32 << 28) | (0x015 << 23) | u32::from(hwreg));
        self.push(lit);
    }

    // SOPC helpers
    fn s_cmp_eq_u32(&mut self, ssrc0: u32, ssrc1: u32) {
        self.push((0x17E_u32 << 23) | (0x006 << 16) | (ssrc1 << 8) | ssrc0);
    }

    fn s_cmp_lg_u32(&mut self, ssrc0: u32, ssrc1: u32) {
        self.push((0x17E_u32 << 23) | (0x007 << 16) | (ssrc1 << 8) | ssrc0);
    }

    fn s_cmp_lt_u32(&mut self, ssrc0: u32, ssrc1: u32) {
        self.push((0x17E_u32 << 23) | (0x00a << 16) | (ssrc1 << 8) | ssrc0);
    }

    // SOP2 helpers
    fn s_add_u32(&mut self, sdst: u32, ssrc0: u32, ssrc1: u32) {
        self.push((0x2_u32 << 30) | (sdst << 16) | (ssrc1 << 8) | ssrc0);
    }

    fn s_sub_u32(&mut self, sdst: u32, ssrc0: u32, ssrc1: u32) {
        self.push((0x2_u32 << 30) | (0x001 << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0);
    }

    fn s_cselect_b32(&mut self, sdst: u32, ssrc0: u32, ssrc1: u32) {
        self.push((0x2_u32 << 30) | (0x00a << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0);
    }

    fn s_and_b64(&mut self, sdst: u32, ssrc0: u32, ssrc1: u32) {
        self.push((0x2_u32 << 30) | (0x00f << 23) | (sdst << 16) | (ssrc1 << 8) | ssrc0);
    }

    // SOP1 helpers
    fn s_mov_b32(&mut self, sdst: u32, ssrc0: u32) {
        self.push((0x17D_u32 << 23) | (sdst << 16) | (0x003 << 8) | ssrc0);
    }

    fn s_bcnt1_i32_b64(&mut self, sdst: u32, ssrc0: u32) {
        self.push((0x17D_u32 << 23) | (sdst << 16) | (0x010 << 8) | ssrc0);
    }

    fn s_and_saveexec_b64_vcc(&mut self, sdst: u32) {
        self.push((0x17D_u32 << 23) | (sdst << 16) | (0x024 << 8) | 106);
    }

    fn s_mov_b64_exec(&mut self, ssrc0: u32) {
        self.push((0x17D_u32 << 23) | (126 << 16) | (0x004 << 8) | ssrc0);
    }

    // SMEM helpers
    fn s_load_dwordx4(&mut self, sdata: u32, sbase: u32, offset: u32) {
        self.push((0x3D_u32 << 26) | (0x002 << 18) | (sdata << 6) | (sbase >> 1));
        self.push((0x7D_u32 << 25) | (offset & 0x001F_FFFF));
    }

    fn s_buffer_load_dword(&mut self, sdata: u32, sbase: u32, offset: u32) {
        self.push((0x3D_u32 << 26) | (0x008 << 18) | (sdata << 6) | (sbase >> 1));
        self.push((0x7D_u32 << 25) | (offset & 0x001F_FFFF));
    }

    fn s_buffer_load_dword_soffset(&mut self, sdata: u32, sbase: u32, soffset: u32) {
        self.push((0x3D_u32 << 26) | (0x008 << 18) | (sdata << 6) | (sbase >> 1));
        self.push(soffset << 25);
    }

    fn s_gl1_inv(&mut self) {
        self.push((0x3D_u32 << 26) | (0x01f << 18));
        self.push(0x7D_u32 << 25);
    }

    fn s_dcache_inv(&mut self) {
        self.push((0x3D_u32 << 26) | (0x020 << 18));
        self.push(0x7D_u32 << 25);
    }

    fn s_memtime(&mut self, sdata: u32) {
        self.push((0x3D_u32 << 26) | (0x024 << 18) | (sdata << 6));
        self.push(0x7D_u32 << 25);
    }

    fn s_memrealtime(&mut self, sdata: u32) {
        self.push((0x3D_u32 << 26) | (0x025 << 18) | (sdata << 6));
        self.push(0x7D_u32 << 25);
    }

    fn s_get_waveid_in_workgroup(&mut self, sdata: u32) {
        self.push((0x3D_u32 << 26) | (0x02a << 18) | (sdata << 6));
        self.push(0x7D_u32 << 25);
    }

    fn s_store_dword(&mut self, sdata: u32, sbase: u32, offset: u32) {
        self.push((0x3D_u32 << 26) | (0x010 << 18) | (sdata << 6) | (sbase >> 1));
        self.push((0x7D_u32 << 25) | (offset & 0x001F_FFFF));
    }

    fn s_buffer_store_dword(&mut self, sdata: u32, sbase: u32, offset: u32) {
        self.push((0x3D_u32 << 26) | (0x018 << 18) | (sdata << 6) | (sbase >> 1));
        self.push((0x7D_u32 << 25) | (offset & 0x001F_FFFF));
    }

    // VALU helpers
    fn v_mov_b32(&mut self, vdst: u32, src0: u32) {
        self.push((0x3F_u32 << 25) | (vdst << 17) | (0x001 << 9) | src0);
    }

    fn v_readfirstlane_b32(&mut self, sdst: u32, vsrc: u32) {
        self.push((0x3F_u32 << 25) | (sdst << 17) | (0x002 << 9) | (256 + vsrc));
    }

    fn v_add_f16(&mut self, vdst: u32, src0: u32, vsrc1: u32) {
        self.push((0x032_u32 << 25) | (vdst << 17) | (vsrc1 << 9) | src0);
    }

    fn v_cmp_eq_u32(&mut self, src0: u32, vsrc1: u32) {
        self.push((0x3E_u32 << 25) | (0x0c2 << 17) | (vsrc1 << 9) | src0);
    }

    fn v_readlane_b32(&mut self, sdst: u32, vsrc: u32, lane: u32) {
        self.push((0x35_u32 << 26) | (0x360 << 16) | sdst);
        self.push((256 + vsrc) | ((128 + lane) << 9));
    }

    // DS helpers
    fn ds_write_b32(&mut self, addr_v: u32, data_v: u32) {
        self.push((0x36_u32 << 26) | (0x00d << 18));
        self.push(addr_v | (data_v << 8));
    }

    fn ds_swizzle_b32(&mut self, dst_v: u32, addr_v: u32, offset: u16) {
        self.push((0x36_u32 << 26) | (0x035 << 18) | u32::from(offset));
        self.push(addr_v | (dst_v << 24));
    }

    fn ds_read_b32(&mut self, dst_v: u32, addr_v: u32) {
        self.push((0x36_u32 << 26) | (0x036 << 18));
        self.push(addr_v | (dst_v << 24));
    }

    fn ds_gws_init(&mut self, addr_v: u32) {
        self.push((0x36_u32 << 26) | (0x019 << 18) | (1 << 16));
        self.push(addr_v);
    }

    fn ds_gws_barrier(&mut self, addr_v: u32) {
        self.push((0x36_u32 << 26) | (0x01d << 18) | (1 << 16));
        self.push(addr_v);
    }
}

/// Summary extracted directly from an emitted DXIL container's LLVM bitcode.
#[derive(Debug, Default)]
struct DxilSummary {
    int_consts: Vec<i64>,
    ret_count: usize,
    barrier_calls: usize,
    ballot_calls: usize,
}

fn inspect_dxil(dxil: &[u8]) -> DxilSummary {
    let c = Container::parse(dxil).expect("parse emitted DXBC");
    let part = c.part(FourCC::DXIL).expect("DXIL part");
    let prog = crate::dxil::DxilProgram::parse(part.data).expect("parse DXIL program");
    let bc = prog.bitcode;
    assert_eq!(&bc[..4], &[0x42, 0x43, 0xC0, 0xDE]);

    struct Bits<'a> {
        bytes: &'a [u8],
        pos: usize, // bit offset
    }
    impl<'a> Bits<'a> {
        fn read(&mut self, width: u32) -> u64 {
            let mut out = 0u64;
            for i in 0..width {
                let byte = self.bytes[self.pos / 8];
                let bit = u64::from((byte >> (self.pos % 8)) & 1);
                out |= bit << i;
                self.pos += 1;
            }
            out
        }
        fn vbr(&mut self, width: u32) -> u64 {
            let mut out = 0u64;
            let mut shift = 0u32;
            let mask = (1u64 << (width - 1)) - 1;
            let cont = 1u64 << (width - 1);
            loop {
                let chunk = self.read(width);
                out |= (chunk & mask) << shift;
                if chunk & cont == 0 {
                    return out;
                }
                shift += width - 1;
            }
        }
        fn align32(&mut self) {
            let rem = self.pos % 32;
            if rem != 0 {
                self.pos += 32 - rem;
            }
        }
    }

    let mut r = Bits { bytes: bc, pos: 32 };
    let mut stack: Vec<(u64, u32)> = Vec::new();
    let mut summary = DxilSummary::default();
    let mut void_types = std::collections::HashSet::<u64>::new();
    let mut func_ret_void = std::collections::HashMap::<u64, bool>::new();
    let mut next_ty = 0u64;
    let mut num_globals = 0u64;
    let mut num_funcs = 0u64;
    let mut num_consts = 0u64;
    let mut symtab = std::collections::HashMap::<u64, String>::new();
    let mut raw_calls: Vec<u64> = Vec::new();
    let mut fn_inst_id = 0u64;

    while r.pos + 2 <= bc.len() * 8 {
        let abbrev_w = stack.last().map_or(2, |&(_, w)| w);
        let id = r.read(abbrev_w);
        match id {
            0 => {
                // END_BLOCK
                r.align32();
                stack.pop();
            }
            1 => {
                // ENTER_SUBBLOCK
                let block_id = r.vbr(8);
                let new_w = r.vbr(4) as u32;
                r.align32();
                let _len_words = r.read(32);
                if block_id == 12 {
                    fn_inst_id = num_globals + num_funcs + num_consts;
                }
                stack.push((block_id, new_w));
            }
            3 => {
                // UNABBREV_RECORD
                let code = r.vbr(6);
                let num_ops = r.vbr(6) as usize;
                let mut ops = Vec::with_capacity(num_ops);
                for _ in 0..num_ops {
                    ops.push(r.vbr(6));
                }
                let cur_block = stack.last().map_or(0, |&(b, _)| b);
                match cur_block {
                    8 => {
                        // MODULE_BLOCK
                        if code == 7 {
                            num_globals += 1;
                        } else if code == 8 {
                            num_funcs += 1;
                        }
                    }
                    17 => {
                        // TYPE_BLOCK
                        match code {
                            1 | 19 => {} // NUMENTRY, STRUCT_NAME (do not allocate type id)
                            2 => {
                                void_types.insert(next_ty);
                                next_ty += 1;
                            }
                            21 => {
                                // FUNCTION: [vararg, ret_ty, param_tys...]
                                let is_void = void_types.contains(&ops[1]);
                                func_ret_void.insert(next_ty, is_void);
                                next_ty += 1;
                            }
                            _ => {
                                next_ty += 1;
                            }
                        }
                    }
                    11 => {
                        // CONSTANTS_BLOCK
                        match code {
                            1 => {} // SETTYPE
                            4 => {
                                let raw = ops[0];
                                let signed = if raw & 1 == 0 {
                                    (raw >> 1) as i64
                                } else {
                                    -((raw >> 1) as i64)
                                };
                                summary.int_consts.push(signed);
                                num_consts += 1;
                            }
                            3 | 6 | 7 => {
                                num_consts += 1;
                            }
                            _ => {}
                        }
                    }
                    14 => {
                        // VALUE_SYMTAB_BLOCK
                        if code == 1 && !ops.is_empty() {
                            let vid = ops[0];
                            let name: String = ops[1..].iter().map(|&b| b as u8 as char).collect();
                            symtab.insert(vid, name);
                        }
                    }
                    12 => {
                        // FUNCTION_BLOCK
                        match code {
                            1 => {} // DECLAREBLOCKS
                            10 => summary.ret_count += 1, // RET
                            11 => {} // BR
                            44 => {} // STORE (void)
                            34 => {
                                // CALL: [cc, attr_flags, fn_ty, rel_callee, args...]
                                let fn_ty = ops[2];
                                let rel_callee = ops[3];
                                let callee = fn_inst_id - rel_callee;
                                raw_calls.push(callee);
                                if !func_ret_void.get(&fn_ty).copied().unwrap_or(false) {
                                    fn_inst_id += 1;
                                }
                            }
                            2 | 3 | 16 | 20 | 26 | 28 | 29 | 38 | 43 | 46 => {
                                fn_inst_id += 1;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            _ => panic!("unexpected bitcode abbrev id {id}"),
        }
    }
    for callee in raw_calls {
        if let Some(name) = symtab.get(&callee) {
            if name == "dx.op.barrier" {
                summary.barrier_calls += 1;
            } else if name == "dx.op.waveActiveBallot" {
                summary.ballot_calls += 1;
            }
        }
    }
    summary
}

/// HW_REG_MODE (id=1), offset=2, size=2 (f16/f64 rounding mode bits 3:2).
const HW_REG_MODE_F16: u16 = (1 << 11) | (2 << 6) | 1;

fn cs_wave64_threads(code: Vec<u8>, lds_granules: u32, threads: [u32; 3]) -> NativeProgram {
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: Vec::new(),
        io: StageIo::Cs(ComputeIo {
            rsrc2: (1 << 1) | (lds_granules << 15),
            threads,
        }),
        code,
    }
}

fn prepare(
    native: &NativeProgram,
) -> (ir::Program, structure::Structured, io::Io, resource::Resources) {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let io = io::raise(&p, native).expect("io");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");
    (p, st, io, res)
}

fn prepare_program(
    p: &ir::Program,
    native: &NativeProgram,
) -> (structure::Structured, io::Io, resource::Resources) {
    let st = structure::structure(p).expect("structure");
    let io = io::raise(p, native).expect("io");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource");
    (st, io, res)
}

// =========================================================================
// Bug A: `ir::left` sets `ends` without checking end-only, and
// `without_early_outs` / `without_skips` accept any SOPP in an "ends" block.
// =========================================================================

#[test]
fn bug_a_skip_joining_epilogue_block_is_not_marked_ends() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Pure skip whose join is the final block (Exit::End) with real epilogue work
    // (restore EXEC + LDS store + s_endpgm).
    let mut a = Asm::new();
    a.v_mov_b32(2, 128);
    a.v_mov_b32(4, 128);
    a.v_cmp_eq_u32(256 + 2, 0);
    a.s_and_saveexec_b64_vcc(6);
    let br = a.s_cbranch_execz_placeholder();
    a.v_readlane_b32(8, 0, 33);
    a.v_mov_b32(4, 8);
    let epilogue = a.pos();
    a.patch_sopp_branch(br, epilogue);
    a.s_mov_b64_exec(6);
    a.ds_write_b32(2, 4);
    a.s_endpgm();
    let native = cs_wave64_threads(a.into_bytes(), 1, [64, 1, 1]);

    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert!(
        ir::without_early_outs(&p).is_none(),
        "epilogue block with stores must not be treated as an early-out target"
    );
    ir::with_gone(true, || {
        let stripped = ir::without_skips(&p, false).expect("pure skip should strip");
        let sites = ir::left(&stripped);
        assert_eq!(sites.len(), 1);
        assert!(
            !sites[0].ends,
            "skip targeting a non-end-only final block must have ends == false"
        );
        let (st, io, res) = prepare_program(&stripped, &native);
        let (shader, wave) = emit_program(&c, &native, &stripped, &st, &io, &res)
            .expect("stripped skip with epilogue should lower");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
    });
}

#[test]
fn bug_a_sopp_barrier_and_sendmsg_in_end_block_are_not_end_only() {
    // 1. Target block is `s_barrier; s_endpgm` (all SOPP, Exit::End) -> NOT end-only.
    let barrier_end = {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_mov_b32(1, 129);
        a.s_endpgm();
        let target = a.pos();
        a.patch_sopp_branch(br, target);
        a.s_barrier();
        a.s_endpgm();
        a.into_bytes()
    };
    let p_barrier = ir::build(&barrier_end, true, 16).expect("ir::build barrier_end");
    assert!(
        ir::without_early_outs(&p_barrier).is_none(),
        "s_barrier + s_endpgm must not be treated as end-only in without_early_outs"
    );
    assert!(
        ir::without_skips(&p_barrier, false).is_none(),
        "s_barrier + s_endpgm must not be treated as end-only in without_skips(false)"
    );
    assert!(
        ir::without_skips(&p_barrier, true).is_none(),
        "s_barrier + s_endpgm must not be treated as end-only in without_skips(true)"
    );

    // 2. Target block is `s_sendmsg; s_endpgm` (all SOPP, Exit::End) -> NOT end-only.
    let sendmsg_end = {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_mov_b32(1, 129);
        a.s_endpgm();
        let target = a.pos();
        a.patch_sopp_branch(br, target);
        a.s_sendmsg(1);
        a.s_endpgm();
        a.into_bytes()
    };
    let p_sendmsg = ir::build(&sendmsg_end, true, 16).expect("ir::build sendmsg_end");
    assert!(
        ir::without_early_outs(&p_sendmsg).is_none(),
        "s_sendmsg + s_endpgm must not be treated as end-only in without_early_outs"
    );
    assert!(
        ir::without_skips(&p_sendmsg, false).is_none(),
        "s_sendmsg + s_endpgm must not be treated as end-only in without_skips(false)"
    );

    // 3. Pure skip whose join is `s_barrier; s_endpgm`: `without_early_outs` refuses, and
    // `without_skips` leaves `ends == false` in `ir::left`.
    let skip_to_barrier_end = {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_mov_b32(1, 129);
        let target = a.pos();
        a.patch_sopp_branch(br, target);
        a.s_barrier();
        a.s_endpgm();
        a.into_bytes()
    };
    let p_skip_bar = ir::build(&skip_to_barrier_end, true, 16).expect("ir::build skip_bar");
    assert!(ir::without_early_outs(&p_skip_bar).is_none());
    ir::with_gone(true, || {
        let stripped = ir::without_skips(&p_skip_bar, false).expect("pure skip to barrier end");
        let sites = ir::left(&stripped);
        assert_eq!(sites.len(), 1);
        assert!(
            !sites[0].ends,
            "skip targeting s_barrier + s_endpgm must have ends == false"
        );
    });

    // 4. Positive control: genuine end-only blocks (`s_nop; s_endpgm`, `s_endpgm_saved`, `s_code_end`).
    for end_kind in 0..3 {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_mov_b32(1, 129);
        a.s_endpgm();
        let target = a.pos();
        a.patch_sopp_branch(br, target);
        match end_kind {
            0 => {
                a.s_nop();
                a.s_endpgm();
            }
            1 => a.s_endpgm_saved(),
            _ => a.s_code_end(),
        }
        let p = ir::build(&a.into_bytes(), true, 16).expect("ir::build end_only");
        ir::with_gone(true, || {
            let stripped = ir::without_early_outs(&p).expect("genuine end-only must strip");
            let sites = ir::left(&stripped);
            assert_eq!(sites.len(), 1);
            assert!(sites[0].ends, "genuine end-only block must have ends == true");
        });
    }
}

// =========================================================================
// Bug B: `gone_site` must not emit per-console-wave `Term::Ret` before a
// thread-group barrier in `group > 64` when `ends == true` and `site` is in
// `ask`. Instead, for a steady, 64-aligned ask site, clear `ends` so an
// empty console wave walks the region inertly via `wavewise` and reaches
// every steady group barrier. Unsteady or non-64-aligned early-outs remain
// refused by Bug D.
// =========================================================================

#[test]
fn bug_b_multiwave_steady_early_out_walks_inertly_wavewise_without_early_ret() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Early-out (`s_cbranch_execz -> s_endpgm`) with steady cross-half exchange + LDS store.
    let build_shader = |threads: [u32; 3]| {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(3, 8);
        a.ds_write_b32(2, 3);
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, threads)
    };

    // Multi-wave 64-aligned steady early-out (128 threads = 2 console waves):
    // must lower cleanly in the exact `without_early_outs` wavewise WaveSize=32 form
    // with NO early `Term::Ret` (only the single final `ret void`), so empty console
    // waves walk inertly and reach every steady group barrier.
    let multi = build_shader([128, 1, 1]);
    ir::with_gone(true, || {
        let (p, st, io, res) = prepare(&multi);
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        assert!(ir::left(&stripped)[0].ends);
        let (st_s, io_s, res_s) = prepare_program(&stripped, &multi);
        let (exact_shader, wave) = emit_program(&c, &multi, &stripped, &st_s, &io_s, &res_s)
            .expect("steady 128-thread early-out must lower via wavewise without early Term::Ret");
        assert_eq!(wave, Some(32), "must stay exact WaveSize=32");
        validate_dxil_container(&exact_shader.dxil);
        let info = inspect_dxil(&exact_shader.dxil);
        assert_eq!(
            info.ret_count, 1,
            "multi-wave ask early-out must clear ends (no per-console-wave early Term::Ret)"
        );
        assert!(
            info.barrier_calls >= 5,
            "expected entry + gone_site + v_readlane + split_lds barriers, got {}",
            info.barrier_calls
        );
        // Full ladder (`emit_forms`) must land on that exact stripped wavewise form.
        let full = emit_forms(&c, &multi, &p, &st, &io, &res)
            .expect("emit_forms should land on exact stripped wavewise form");
        assert_eq!(
            full.dxil, exact_shader.dxil,
            "emit_forms must land directly on the exact stripped wavewise form"
        );
    });

    // Variant where the region has only a non-effect instruction (`v_mov_b32`) + `s_barrier`:
    // steady in 128 threads, so it also lowers cleanly without early `Term::Ret`.
    let barrier_only = {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_mov_b32(3, 129);
        a.s_barrier();
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 0, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&barrier_only.code, true, barrier_only.vgprs).expect("ir::build");
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &barrier_only);
        let (shader, wave) = emit_program(&c, &barrier_only, &stripped, &st_s, &io_s, &res_s)
            .expect("steady 128-thread early-out before s_barrier must lower inertly via wavewise");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
        let info = inspect_dxil(&shader.dxil);
        assert_eq!(info.ret_count, 1, "must not emit early Term::Ret before s_barrier");
        assert!(
            info.barrier_calls >= 3,
            "expected gone_site + s_barrier calls, got {}",
            info.barrier_calls
        );
    });

    // Negative control 1 (Bug D): non-64-aligned early-out (96 threads) must still be refused.
    let odd = build_shader([96, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&odd.code, true, odd.vgprs).expect("ir::build");
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &odd);
        let r = emit_program(&c, &odd, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "96-thread early-out before group barrier must still be refused by Bug D, got: {r:?}"
        );
    });

    // Negative control 2 (Bug D): unsteady early-out (conditional v_readlane inside early-out)
    // in 128 threads must still be refused because an empty wave cannot match unsteady barriers.
    let unsteady_early_out = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.s_cmp_eq_u32(0, 128);
        let br_skip = a.s_cbranch_scc1_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(3, 8);
        let after = a.pos();
        a.patch_sopp_branch(br_skip, after);
        a.ds_write_b32(2, 3);
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&unsteady_early_out.code, true, unsteady_early_out.vgprs).expect("ir::build");
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &unsteady_early_out);
        let r = emit_program(&c, &unsteady_early_out, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "unsteady 128-thread early-out must still be refused by Bug D, got: {r:?}"
        );
    });

    // Positive control: single console wave (64 threads) keeps its early `Term::Ret`
    // (all 64 threads of the single-wave group return together, byte-identical to dev/fps).
    let single = build_shader([64, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&single.code, true, single.vgprs).expect("ir::build");
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &single);
        let (shader, wave) = emit_program(&c, &single, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 64 early-out stripped form must remain exact");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
        assert_eq!(inspect_dxil(&shader.dxil).ret_count, 2);
    });
}

// =========================================================================
// Bug C: multi-wave `group_sync` behind wave-divergent scalar branches must
// be refused, while group-uniform scalar branches and constant-count loops
// must stay exact WaveSize=32 (byte-identical to dev/fps).
// =========================================================================

#[test]
fn bug_c_multiwave_group_sync_under_wave_divergent_scalar_branch_is_refused() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Wave-divergent scalar branch (`v_readfirstlane_b32 s4, v0; s_cmp_eq_u32 s4, 0`)
    // wrapping an interior skip with a steady `v_readlane_b32`.
    let build_wave_div = |threads: [u32; 3]| {
        let mut a = Asm::new();
        a.v_readfirstlane_b32(4, 0);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, threads)
    };

    // Multi-wave group (128 threads): `v_readfirstlane_b32(v0)` differs across console waves
    // in the group, so placing `group_sync` at the stripped skip inside it must be refused.
    let multi = build_wave_div([128, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&multi.code, true, multi.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &multi);
        let r = emit_program(&c, &multi, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(
                r,
                Err(ShaderError::Unsupported {
                    what: "a lane read where not every lane runs",
                    ..
                })
            ),
            "group > 64 stripped skip inside wave-divergent scalar branch must be refused, got: {r:?}"
        );
    });

    // Also verify other non-group-uniform scalar sources are refused in group > 64 with
    // exact refusal text per subcase (`s_bcnt1_exec` reaches the wave-divergent gate;
    // `s_get_waveid_in_workgroup` and `s_memtime` stop earlier in `Lower::smem`, so their
    // `all_group_blocks` behaviour is also unit-tested directly below).
    let non_uniform_sources: &[(&str, &dyn Fn(&mut Asm), &str)] = &[
        (
            "s_bcnt1_exec",
            &|a| a.s_bcnt1_i32_b64(4, 126),
            "a lane read where not every lane runs",
        ),
        (
            "s_get_waveid_in_workgroup",
            &|a| a.s_get_waveid_in_workgroup(4),
            "a scalar memory read as data",
        ),
        (
            "s_memtime",
            &|a| a.s_memtime(4),
            "a scalar memory read as data",
        ),
    ];
    for &(label, emit_src, expected_what) in non_uniform_sources {
        let mut a = Asm::new();
        emit_src(&mut a);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        let prog = cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1]);
        ir::with_gone(true, || {
            let p = ir::build(&prog.code, true, prog.vgprs).expect("ir::build");
            let stripped = ir::without_skips(&p, false).expect("interior skip strips");
            let (st_s, io_s, res_s) = prepare_program(&stripped, &prog);
            let r = emit_program(&c, &prog, &stripped, &st_s, &io_s, &res_s);
            assert!(
                matches!(r, Err(ShaderError::Unsupported { what, .. }) if what == expected_what),
                "{label}: expected Unsupported({expected_what:?}), got: {r:?}"
            );
        });
    }

    // Also verify `s_buffer_load_dword` from a non-uniform soffset (`v_readfirstlane_b32`) is refused.
    let non_uniform_sload = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.s_load_dwordx4(12, 0, 0);
        a.v_readfirstlane_b32(8, 0);
        a.s_buffer_load_dword_soffset(4, 12, 8);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: (1 << 1) | (1 << 15),
                threads: [128, 1, 1],
            }),
            code: a.into_bytes(),
        }
    };
    ir::with_gone(true, || {
        let p = ir::build(&non_uniform_sload.code, true, non_uniform_sload.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &non_uniform_sload);
        let r = emit_program(&c, &non_uniform_sload, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(
                r,
                Err(ShaderError::Unsupported {
                    what: "a lane read where not every lane runs",
                    ..
                })
            ),
            "s_buffer_load_dword from non-uniform soffset must be refused at lane-read gate in group > 64, got: {r:?}"
        );
    });

    // Positive control: single console wave (64 threads) takes the scalar branch together.
    let single = build_wave_div([64, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&single.code, true, single.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &single);
        let (shader, wave) = emit_program(&c, &single, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 64 stripped skip under wave-uniform branch remains valid");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });
}

#[test]
fn low_2_all_group_blocks_marks_non_uniform_scalar_sources_false() {
    // Direct unit test on `all_group_blocks` for non-group-uniform scalar sources whose
    // instructions may fail earlier during `Lower` (or be lowered directly):
    // `s_get_waveid_in_workgroup`, `s_memtime`, `s_memrealtime`, `s_getreg_b32`, `s_bcnt1` of `exec`.
    let sources: &[(&str, &dyn Fn(&mut Asm), bool)] = &[
        (
            "s_get_waveid_in_workgroup",
            &|a| a.s_get_waveid_in_workgroup(4),
            false,
        ),
        ("s_memtime", &|a| a.s_memtime(4), false),
        ("s_memrealtime", &|a| a.s_memrealtime(4), false),
        ("s_getreg_b32", &|a| a.s_getreg_b32(4, 0), false),
        ("s_bcnt1_exec", &|a| a.s_bcnt1_i32_b64(4, 126), false),
        // Positive control: group-uniform root constant `s0` copied into `s4`.
        ("root_constant_control", &|a| a.s_mov_b32(4, 0), true),
    ];

    for &(label, emit_src, expected_body_uniform) in sources {
        let mut a = Asm::new();
        emit_src(&mut a);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        let body_pos = a.pos();
        a.s_nop();
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        let prog = cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1]);
        let (p, st, io, res) = prepare(&prog);
        let gb = lower::all_group_blocks(&p, &st, &io, &res, &prog.io)
            .expect("all_group_blocks");
        let body_block = p
            .blocks
            .iter()
            .position(|b| b.offset == body_pos * 4)
            .expect("body block exists");
        assert!(gb[0], "{label}: entry block must be group-uniform");
        assert_eq!(
            gb[body_block], expected_body_uniform,
            "{label}: expected gb[body]={expected_body_uniform}, got gb={gb:?}"
        );
    }
}

#[test]
fn low_3_all_group_blocks_treats_smem_inside_stripped_left_region_as_non_uniform_when_gone_on() {
    let make_prog = |code: Vec<u8>| NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: Vec::new(),
        io: StageIo::Cs(ComputeIo {
            rsrc2: (1 << 1) | (1 << 15),
            threads: [128, 1, 1],
        }),
        code,
    };

    // 1. Probe: `s_buffer_load_dword s8, s[12:15], 0; s_cmp_eq_u32 s8, 0; s_cbranch_scc1`
    // inside a stripped early-out (`left` region). When `gone_on()` is true, `Span` skips
    // the SMEM load for inert waves and substitutes 0 via phi, so `s8` is not group-uniform.
    let (buf_prog, buf_body_pos) = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.s_load_dwordx4(12, 0, 0);
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_end = a.s_cbranch_execz_placeholder();
        // Inside stripped early-out (`left` region):
        a.s_buffer_load_dword(8, 12, 0);
        a.s_cmp_eq_u32(8, 128);
        let br_skip = a.s_cbranch_scc1_placeholder();
        let body_pos = a.pos();
        a.v_mov_b32(4, 8);
        let after_skip = a.pos();
        a.patch_sopp_branch(br_skip, after_skip);
        a.ds_write_b32(2, 4);
        let end_pos = a.pos();
        a.patch_sopp_branch(br_end, end_pos);
        a.s_endpgm();
        (make_prog(a.into_bytes()), body_pos)
    };

    let stripped_buf = ir::with_gone(true, || {
        let p = ir::build(&buf_prog.code, true, buf_prog.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, true).expect("early-out should strip");
        let sites = ir::left(&stripped);
        assert!(!sites.is_empty(), "stripped early-out must produce a left site");
        let (st, io, res) = prepare_program(&stripped, &buf_prog);
        let gb = lower::all_group_blocks(&stripped, &st, &io, &res, &buf_prog.io)
            .expect("all_group_blocks");
        let body_block = stripped
            .blocks
            .iter()
            .position(|b| b.offset == buf_body_pos * 4)
            .expect("body block exists");
        assert!(
            sites.iter().any(|s| s.region[body_block]),
            "body block must lie in stripped left region"
        );
        assert!(
            !gb[body_block],
            "s_buffer_load_dword inside stripped left region with gone_on() must not be group-uniform, got gb={gb:?}"
        );
        stripped
    });

    // Control A: with `gone_on() == false`, Span does not skip the SMEM load, so `gb[body]` stays true.
    ir::with_gone(false, || {
        let (st, io, res) = prepare_program(&stripped_buf, &buf_prog);
        let gb = lower::all_group_blocks(&stripped_buf, &st, &io, &res, &buf_prog.io)
            .expect("all_group_blocks");
        let body_block = stripped_buf
            .blocks
            .iter()
            .position(|b| b.offset == buf_body_pos * 4)
            .expect("body block exists");
        assert!(
            gb[body_block],
            "with gone_on() == false, uniform s_buffer_load_dword remains group-uniform, got gb={gb:?}"
        );
    });

    // 2. `s_load_dwordx4` inside a stripped early-out (`left` region) with `gone_on() == true`.
    let (sload_prog, sload_body_pos) = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_end = a.s_cbranch_execz_placeholder();
        // Inside stripped early-out (`left` region):
        a.s_load_dwordx4(12, 0, 0);
        a.s_cmp_eq_u32(12, 128);
        let br_skip = a.s_cbranch_scc1_placeholder();
        let body_pos = a.pos();
        a.v_mov_b32(4, 12);
        let after_skip = a.pos();
        a.patch_sopp_branch(br_skip, after_skip);
        a.ds_write_b32(2, 4);
        let end_pos = a.pos();
        a.patch_sopp_branch(br_end, end_pos);
        a.s_endpgm();
        (make_prog(a.into_bytes()), body_pos)
    };
    ir::with_gone(true, || {
        let p = ir::build(&sload_prog.code, true, sload_prog.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, true).expect("early-out should strip");
        let (st, io, res) = prepare_program(&stripped, &sload_prog);
        let gb = lower::all_group_blocks(&stripped, &st, &io, &res, &sload_prog.io)
            .expect("all_group_blocks");
        let body_block = stripped
            .blocks
            .iter()
            .position(|b| b.offset == sload_body_pos * 4)
            .expect("body block exists");
        assert!(
            !gb[body_block],
            "s_load_dwordx4 inside stripped left region with gone_on() must not be group-uniform, got gb={gb:?}"
        );
    });

    // Control B: `s_buffer_load_dword` defined BEFORE the stripped early-out (outside `left`)
    // remains group-uniform even when `gone_on() == true`.
    let (outside_prog, outside_body_pos) = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.s_load_dwordx4(12, 0, 0);
        a.s_buffer_load_dword(8, 12, 0);
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_end = a.s_cbranch_execz_placeholder();
        a.s_cmp_eq_u32(8, 128);
        let br_skip = a.s_cbranch_scc1_placeholder();
        let body_pos = a.pos();
        a.v_mov_b32(4, 8);
        let after_skip = a.pos();
        a.patch_sopp_branch(br_skip, after_skip);
        a.ds_write_b32(2, 4);
        let end_pos = a.pos();
        a.patch_sopp_branch(br_end, end_pos);
        a.s_endpgm();
        (make_prog(a.into_bytes()), body_pos)
    };
    ir::with_gone(true, || {
        let p = ir::build(&outside_prog.code, true, outside_prog.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, true).expect("early-out should strip");
        let (st, io, res) = prepare_program(&stripped, &outside_prog);
        let gb = lower::all_group_blocks(&stripped, &st, &io, &res, &outside_prog.io)
            .expect("all_group_blocks");
        let body_block = stripped
            .blocks
            .iter()
            .position(|b| b.offset == outside_body_pos * 4)
            .expect("body block exists");
        assert!(
            gb[body_block],
            "s_buffer_load_dword outside stripped left region must stay group-uniform, got gb={gb:?}"
        );
    });
}

#[test]
fn bug_c_group_uniform_scalar_branches_and_loops_stay_exact_multiwave() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // 1. Root constant `s0` branch wrapping a steady skip with `v_readlane_b32` lane 33 (128 threads).
    let root_const_readlane = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&root_const_readlane.code, true, root_const_readlane.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &root_const_readlane);
        let (shader, wave) = emit_program(&c, &root_const_readlane, &stripped, &st_s, &io_s, &res_s)
            .expect("group-uniform root-constant branch must stay exact in 128-thread group");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });

    // 2. Root constant `s0` branch wrapping a steady skip with `ds_write_b32` / `ds_read_b32` (128 threads).
    let root_const_lds = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.ds_swizzle_b32(5, 0, 0);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.ds_write_b32(2, 5);
        a.ds_read_b32(4, 2);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&root_const_lds.code, true, root_const_lds.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &root_const_lds);
        let (shader, wave) = emit_program(&c, &root_const_lds, &stripped, &st_s, &io_s, &res_s)
            .expect("group-uniform root-constant LDS skip must stay exact in 128-thread group");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });

    // 3. Constant-count scalar loop `for (s2 = 0; s2 < 4; s2++)` around a steady skip (128 threads).
    let const_loop = {
        let mut a = Asm::new();
        a.s_mov_b32(2, 128); // s2 = 0
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        let loop_hdr = a.pos();
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_add_u32(2, 2, 129); // s2 += 1
        a.s_cmp_lt_u32(2, 132); // s2 < 4
        let br_back = a.s_cbranch_scc1_placeholder();
        a.patch_sopp_branch(br_back, loop_hdr);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&const_loop.code, true, const_loop.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("loop-interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &const_loop);
        let (shader, wave) = emit_program(&c, &const_loop, &stripped, &st_s, &io_s, &res_s)
            .expect("constant-count loop around steady skip must stay exact in 128-thread group");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });

    // 4. Thread-group ID (`tgid_x` in s1, enabled by rsrc2 bit 7) branch around steady skip (128 threads).
    let tgid_branch = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(1, 128); // s1 = tgid_x
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: (1 << 1) | (1 << 7) | (1 << 15),
                threads: [128, 1, 1],
            }),
            code: a.into_bytes(),
        }
    };
    ir::with_gone(true, || {
        let p = ir::build(&tgid_branch.code, true, tgid_branch.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &tgid_branch);
        let (shader, wave) = emit_program(&c, &tgid_branch, &stripped, &st_s, &io_s, &res_s)
            .expect("tgid branch around steady skip must stay exact in 128-thread group");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });

    // 5. Constant-buffer `s_load_dwordx4` + `s_buffer_load_dword` from uniform descriptor table (128 threads).
    let uniform_sload = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.s_load_dwordx4(12, 0, 0);
        a.s_buffer_load_dword(4, 12, 0);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: (1 << 1) | (1 << 15),
                threads: [128, 1, 1],
            }),
            code: a.into_bytes(),
        }
    };
    ir::with_gone(true, || {
        let p = ir::build(&uniform_sload.code, true, uniform_sload.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &uniform_sload);
        let (shader, wave) = emit_program(&c, &uniform_sload, &stripped, &st_s, &io_s, &res_s)
            .expect("uniform s_buffer_load_dword branch around steady skip must stay exact in 128-thread group");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });
}

// =========================================================================
// MEDIUM-4: `exchange_halves` users (ballot, scc_some, v_readlane) and
// `split_lds` must not place group barriers inside wave-divergent scalar
// branches or wave-divergent scalar loops in `group > 64`.
// =========================================================================

#[test]
fn medium_4_exchange_halves_and_split_lds_under_wave_divergent_scalar_branch() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // 1. Probe 10: 128 threads, `s_cmp_eq_u32` on `s_bcnt1_i32_b64` of exec wrapping a skip
    // that reads `s_bcnt1_i32_b64` of exec (emitting waveActiveBallot + exchange barriers)
    // plus `ds_write_b32` inside the wave-divergent scalar branch.
    let probe_10 = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(4);
        a.s_bcnt1_i32_b64(8, 126); // wave-divergent count of active lanes in EXEC
        a.s_mov_b64_exec(4);
        a.s_cmp_eq_u32(8, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.s_bcnt1_i32_b64(10, 126); // ballot inside wave-divergent scalar branch
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    for gone in [false, true] {
        ir::with_gone(gone, || {
            let (p, st, io, res) = prepare(&probe_10);
            let stripped = ir::without_skips(&p, false).expect("Probe 10 inner skip strips");
            let (st_s, io_s, res_s) = prepare_program(&stripped, &probe_10);
            let r = emit_program(&c, &probe_10, &stripped, &st_s, &io_s, &res_s);
            assert!(
                matches!(r, Err(ShaderError::Unsupported { .. })),
                "Probe 10 (gone={gone}): exact stripped form must refuse ballot exchange inside wave-divergent scalar branch, got: {r:?}"
            );
            // Ladder falls through cleanly and produces valid DXIL.
            let fell = emit_forms(&c, &probe_10, &p, &st, &io, &res)
                .expect("Probe 10 emit_forms must fall through safely");
            validate_dxil_container(&fell.dxil);
        });
    }

    // 2. Direct `v_readlane_b32` under a wave-divergent scalar branch (no skip at all).
    let div_readlane = {
        let mut a = Asm::new();
        a.v_readfirstlane_b32(4, 0);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(2, 8);
        a.ds_write_b32(0, 2);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    {
        let (p, st, io, res) = prepare(&div_readlane);
        let r = emit_program(&c, &div_readlane, &p, &st, &io, &res);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "v_readlane under wave-divergent scalar branch in group=128 must refuse exact form, got: {r:?}"
        );
        let fell = emit_forms(&c, &div_readlane, &p, &st, &io, &res)
            .expect("emit_forms must fall through safely");
        validate_dxil_container(&fell.dxil);
    }

    // 3. Direct `scc_some` flowing through an SCC phi with `console_lanes == true`:
    //    entry sets SCC via a scalar compare and branches around a body whose `s_and_b64`
    //    writes `st.scc_some`; `join` consumes the SCC phi via `s_cselect_b32`, reaching
    //    `Lower::scc_some` from `fill_phis`.
    let build_scc_some = |wave_divergent: bool| {
        let mut a = Asm::new();
        // Entry block (group-uniform): forces `console_lanes == true` and `exchange == Some`.
        a.v_readlane_b32(10, 0, 33);
        if wave_divergent {
            a.v_readfirstlane_b32(4, 0);
            a.s_cmp_eq_u32(4, 128);
        } else {
            a.s_cmp_eq_u32(0, 128); // root constant s0: group-uniform control
        }
        let br_join = a.s_cbranch_scc1_placeholder();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_b64(6, 126, 106); // s[6:7] = exec & vcc; SCC = (result != 0) -> st.scc_some
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_cselect_b32(8, 129, 128); // reads SCC phi at `join` -> `fill_phis` -> `Lower::scc_some`
        a.v_mov_b32(2, 8);
        a.ds_write_b32(0, 2);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    {
        let div_scc_some = build_scc_some(true);
        let (p, st, io, res) = prepare(&div_scc_some);
        assert!(
            !st.scc_some.is_empty(),
            "div_scc_some must populate st.scc_some"
        );
        assert!(
            p.blocks
                .iter()
                .any(|b| b.phis.iter().any(|phi| phi.reg == ir::Reg::Scc)),
            "div_scc_some must route SCC through an SCC phi to reach Lower::scc_some"
        );
        let r = emit_program(&c, &div_scc_some, &p, &st, &io, &res);
        assert!(
            matches!(
                r,
                Err(ShaderError::Unsupported {
                    what: "a lane mask exchanged where not every lane runs",
                    ..
                })
            ),
            "scc_some via SCC phi under wave-divergent scalar branch in group=128 must refuse at exchange gate, got: {r:?}"
        );
    }
    {
        let uniform_scc_some = build_scc_some(false);
        let (p, st, io, res) = prepare(&uniform_scc_some);
        assert!(
            !st.scc_some.is_empty(),
            "uniform_scc_some must populate st.scc_some"
        );
        assert!(
            p.blocks
                .iter()
                .any(|b| b.phis.iter().any(|phi| phi.reg == ir::Reg::Scc)),
            "uniform_scc_some must route SCC through an SCC phi to reach Lower::scc_some"
        );
        let (shader, wave) = emit_program(&c, &uniform_scc_some, &p, &st, &io, &res)
            .expect("group-uniform control for scc_some via SCC phi must lower Ok");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    }

    // 4. Direct `split_lds` (`ds_write_b32` + `ds_read_b32`) under wave-divergent scalar branch (128 threads).
    let div_split_lds = {
        let mut a = Asm::new();
        a.ds_swizzle_b32(5, 0, 0); // sets console_lanes = true
        a.v_readfirstlane_b32(4, 0);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.ds_write_b32(0, 5);
        a.ds_read_b32(3, 0);
        a.v_mov_b32(2, 256 + 3);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    {
        let (p, st, io, res) = prepare(&div_split_lds);
        let r = emit_program(&c, &div_split_lds, &p, &st, &io, &res);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. }) | Ok((_, Some(64)))),
            "split_lds write+read inside wave-divergent scalar branch in group=128 must not lower to WaveSize=32 with in-branch barriers, got: {r:?}"
        );
    }

    // 5. Wave-divergent single-block scalar loop holding `v_readlane_b32` (128 threads):
    // different console waves iterate different counts, so the loop test block itself is not group-uniform.
    let div_scalar_loop = {
        let mut a = Asm::new();
        a.v_readfirstlane_b32(4, 0);
        let loop_hdr = a.pos();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(2, 8);
        a.ds_write_b32(0, 2);
        a.s_sub_u32(4, 4, 129);
        a.s_cmp_lg_u32(4, 128);
        let br_back = a.s_cbranch_scc1_placeholder();
        a.patch_sopp_branch(br_back, loop_hdr);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    {
        let (p, st, io, res) = prepare(&div_scalar_loop);
        let r = emit_program(&c, &div_scalar_loop, &p, &st, &io, &res);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "v_readlane in wave-divergent scalar loop in group=128 must refuse exact form, got: {r:?}"
        );
    }

    // 6. Group-uniform control for Probe 10: root constant `s0` wrapping the same skip + ballot.
    let uniform_probe_10 = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.s_cmp_eq_u32(0, 128); // group-uniform root constant s0
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.s_bcnt1_i32_b64(10, 126);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };
    ir::with_gone(true, || {
        let p = ir::build(&uniform_probe_10.code, true, uniform_probe_10.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("inner skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &uniform_probe_10);
        let (shader, wave) = emit_program(&c, &uniform_probe_10, &stripped, &st_s, &io_s, &res_s)
            .expect("group-uniform root-constant ballot skip must stay exact WaveSize=32");
        assert_eq!(wave, Some(32));
        validate_dxil_container(&shader.dxil);
    });
}

// =========================================================================
// Bug D: `group > 64` with `console == false` ORs all waves in the group
// together; an empty console wave next to a live one gets `gone = false`.
// =========================================================================

#[test]
fn bug_d_multiwave_unsteady_skip_meeting_is_refused() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Entry-level interior skip (`ends == false`, group-uniform entry so Bug C does not fire)
    // containing a conditional `v_readlane_b32` (so the meeting is NOT steady in `site.region`).
    let build_unsteady = |threads: [u32; 3]| {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.s_cmp_eq_u32(0, 128);
        let br_skip_read = a.s_cbranch_scc1_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let after_read = a.pos();
        a.patch_sopp_branch(br_skip_read, after_read);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_cmp_eq_u32(0, 129);
        let br_end = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(5, 256 + 4);
        let end = a.pos();
        a.patch_sopp_branch(br_end, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, threads)
    };

    // Multi-wave (128 threads): unsteady meeting -> cannot run `wavewise`, must refuse instead
    // of ORing all waves together.
    let multi = build_unsteady([128, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&multi.code, true, multi.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        assert!(!ir::left(&stripped)[0].ends, "isolate Bug D from Bug A/B");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &multi);
        let r = emit_program(&c, &multi, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "group > 64 ask site with unsteady meeting must be refused, got: {r:?}"
        );
    });

    // Positive control: single console wave (64 threads) ORs only its own two host waves.
    let single = build_unsteady([64, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&single.code, true, single.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &single);
        let (shader, wave) = emit_program(&c, &single, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 64 ask site with unsteady meeting remains exact");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
    });
}

#[test]
fn bug_d_multiwave_non_multiple_of_64_group_is_refused() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Steady meeting inside an interior skip, but `threads = [96, 1, 1]` (`group > 64` and
    // `group % 64 != 0`), so `wavewise` cannot pair waves and `console` would stay `false`.
    let build_steady = |threads: [u32; 3]| {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_cmp_eq_u32(0, 129);
        let br_end = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(5, 256 + 4);
        let end = a.pos();
        a.patch_sopp_branch(br_end, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, threads)
    };

    let odd = build_steady([96, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&odd.code, true, odd.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        assert!(!ir::left(&stripped)[0].ends, "isolate Bug D from Bug A/B");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &odd);
        let r = emit_program(&c, &odd, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "group == 96 (> 64, not multiple of 64) ask site must be refused, got: {r:?}"
        );
    });

    // Positive control: `threads = [128, 1, 1]` with a STEADY meeting uses `wavewise` cleanly.
    let steady_128 = build_steady([128, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&steady_128.code, true, steady_128.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &steady_128);
        let (shader, wave) = emit_program(&c, &steady_128, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 128 steady ask site must stay wavewise-exact");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
    });
}

// =========================================================================
// Bug E: `ir::without_skips` never inspects instructions inside the skipped
// region (barriers, mode/hwreg writes, messages, SMEM stores/atomics).
// =========================================================================

#[test]
fn bug_e_without_skips_refuses_forbidden_instructions_in_skipped_region() {
    let build_with_body = |emit_body: &dyn Fn(&mut Asm)| -> Vec<u8> {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br = a.s_cbranch_execz_placeholder();
        emit_body(&mut a);
        let join = a.pos();
        a.patch_sopp_branch(br, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_endpgm();
        a.into_bytes()
    };

    let cases: &[(&str, &dyn Fn(&mut Asm))] = &[
        ("s_barrier", &|a| a.s_barrier()),
        ("s_setreg_imm32_b32", &|a| a.s_setreg_imm32_b32(HW_REG_MODE_F16, 3)),
        ("s_setreg_b32", &|a| a.s_setreg_b32(HW_REG_MODE_F16, 0)),
        ("s_round_mode", &|a| a.s_round_mode(0x0c)),
        ("s_denorm_mode", &|a| a.s_denorm_mode(0x03)),
        ("s_sendmsg", &|a| a.s_sendmsg(1)),
        ("s_sendmsghalt", &|a| a.s_sendmsghalt(1)),
        ("s_store_dword", &|a| a.s_store_dword(0, 2, 0)),
        ("s_buffer_store_dword", &|a| a.s_buffer_store_dword(0, 4, 0)),
        ("ds_gws_init", &|a| a.ds_gws_init(2)),
        ("ds_gws_barrier", &|a| a.ds_gws_barrier(2)),
    ];

    for &(label, emit_body) in cases {
        let code = build_with_body(emit_body);
        let p = ir::build(&code, true, 16)
            .unwrap_or_else(|e| panic!("{label}: ir::build failed: {e}"));
        assert!(
            ir::without_skips(&p, false).is_none(),
            "{label} inside skipped region must prevent without_skips(false)"
        );
        assert!(
            ir::without_skips(&p, true).is_none(),
            "{label} inside skipped region must prevent without_skips(true)"
        );
    }

    // Cache-invalidation and wakeup hints (`s_dcache_inv`, `s_gl1_inv`, `s_icache_inv`,
    // `s_wakeup`) emit no DXIL side effects and remain allowed inside skipped regions.
    let allowed_hints: &[(&str, &dyn Fn(&mut Asm))] = &[
        ("s_dcache_inv", &|a| a.s_dcache_inv()),
        ("s_gl1_inv", &|a| a.s_gl1_inv()),
        ("s_icache_inv", &|a| a.s_icache_inv()),
        ("s_wakeup", &|a| a.s_wakeup()),
    ];
    for &(label, emit_body) in allowed_hints {
        let code = build_with_body(emit_body);
        let p = ir::build(&code, true, 16)
            .unwrap_or_else(|e| panic!("{label}: ir::build failed: {e}"));
        assert!(
            ir::without_skips(&p, false).is_some(),
            "{label} has no DXIL side effects and should stay allowed in without_skips(false)"
        );
    }

    // SMEM atomics (`s_atomic_add`, `s_buffer_atomic_add`): `ir::build` does not currently lower
    // SMEM atomics, so inject decoded instructions directly into the skipped block to verify
    // `without_skips` refuses SMEM atomics as well.
    let base_code = build_with_body(&|a| a.v_mov_b32(4, 129));
    for &(op, expected_name) in &[(0x082u32, "s_atomic_add"), (0x042u32, "s_buffer_atomic_add")] {
        let mut p_atomic = ir::build(&base_code, true, 16).expect("ir::build base");
        let atomic_words = [
            (0x3D_u32 << 26) | (op << 18) | (2 >> 1),
            0x7D_u32 << 25,
            (0x17F_u32 << 23) | (0x001 << 16), // s_endpgm terminator for gfx10::decode
        ];
        let mut atomic_bytes = Vec::with_capacity(12);
        for w in atomic_words {
            atomic_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let decoded = gfx10::decode(&atomic_bytes).expect("decode SMEM atomic");
        assert_eq!(decoded[0].name(), Some(expected_name));
        let fields = decoded[0].fields(true);
        p_atomic.blocks[1].insts.push(ir::Inst {
            machine: decoded[0].clone(),
            fields,
            reads: Vec::new(),
            writes: Vec::new(),
        });
        assert!(
            ir::without_skips(&p_atomic, false).is_none(),
            "{expected_name} inside skipped region must prevent without_skips(false)"
        );
        assert!(
            ir::without_skips(&p_atomic, true).is_none(),
            "{expected_name} inside skipped region must prevent without_skips(true)"
        );
    }
}

#[test]
fn bug_e_round16_mode_change_inside_skip_preserves_join_rounding() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Real miscompile scenario: the skipped region switches f16 rounding to RTZ via
    // `s_setreg_imm32_b32 hwreg(HW_REG_MODE, 2, 2), 3`; the join runs `v_add_f16` (which uses
    // `f16_narrow`). Removing the skip edge would force RTZ at the join for waves that skipped.
    let mut a = Asm::new();
    a.v_mov_b32(2, 128);
    a.v_mov_b32(4, 128);
    a.v_cmp_eq_u32(256 + 2, 0);
    a.s_and_saveexec_b64_vcc(6);
    let br = a.s_cbranch_execz_placeholder();
    a.s_setreg_imm32_b32(HW_REG_MODE_F16, 3);
    a.v_readlane_b32(10, 0, 33);
    a.v_mov_b32(4, 10);
    let join = a.pos();
    a.patch_sopp_branch(br, join);
    a.s_mov_b64_exec(6);
    a.v_add_f16(5, 256 + 4, 0);
    a.ds_write_b32(2, 5);
    a.s_endpgm();
    let native = cs_wave64_threads(a.into_bytes(), 1, [64, 1, 1]);

    let (p, st, io, res) = prepare(&native);
    assert!(
        ir::without_skips(&p, false).is_none(),
        "skip containing HW_REG_MODE write must not be stripped (shallow)"
    );
    assert!(
        ir::without_skips(&p, true).is_none(),
        "skip containing HW_REG_MODE write must not be stripped (deep)"
    );
    let shader = emit(&c, &native, &p, &st, &io, &res).expect("emit with fallback");
    validate_dxil_container(&shader.dxil);
    // Verify the join's `v_add_f16` rounds to nearest-even (RNE: bias 0xFFF, no RTZ 0x7BFF clamp)
    // in the emitted DXIL rather than being forced to RTZ by stripping the skip edge.
    let join_info = inspect_dxil(&shader.dxil);
    assert!(
        join_info.int_consts.contains(&0xFFF),
        "join v_add_f16 must emit RNE tie-breaking constant 0xFFF in DXIL, got consts: {:?}",
        join_info.int_consts
    );
    assert!(
        !join_info.int_consts.contains(&0x7BFF),
        "join v_add_f16 must NOT emit RTZ max-finite clamp 0x7BFF in DXIL"
    );

    // Positive control: unconditional `s_setreg_imm32_b32 HW_REG_MODE_F16, 3` before `v_add_f16`
    // emits RTZ (0x7BFF clamp, no 0xFFF RNE bias), confirming the DXIL check discriminates modes.
    let rtz_control = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.s_setreg_imm32_b32(HW_REG_MODE_F16, 3);
        a.v_add_f16(5, 256 + 4, 0);
        a.ds_write_b32(2, 5);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [64, 1, 1])
    };
    let (p_rtz, st_rtz, io_rtz, res_rtz) = prepare(&rtz_control);
    let rtz_shader = emit(&c, &rtz_control, &p_rtz, &st_rtz, &io_rtz, &res_rtz).expect("emit rtz");
    validate_dxil_container(&rtz_shader.dxil);
    let rtz_info = inspect_dxil(&rtz_shader.dxil);
    assert!(
        rtz_info.int_consts.contains(&0x7BFF),
        "unconditional RTZ v_add_f16 must emit 0x7BFF clamp in DXIL"
    );
    assert!(
        !rtz_info.int_consts.contains(&0xFFF),
        "unconditional RTZ v_add_f16 must not emit 0xFFF RNE bias in DXIL"
    );
}

// =========================================================================
// Byte-identity check: untouched synthetic shaders must emit byte-identical
// DXIL compared against origin/dev/fps (824db8a).
// =========================================================================

#[test]
fn untouched_shaders_emit_identical_dxil_bytes() {
    let _guard = HostWaveGuard::set(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // 1. Plain wave64 CS (no cross-lane ops, no LDS)
    let plain = {
        let mut a = Asm::new();
        a.v_mov_b32(1, 128);
        a.v_cmp_eq_u32(256 + 1, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 0, [64, 1, 1])
    };

    // 2. Wave64 CS with LDS write+read behind safe end-only early-out (group=64)
    let lds_early_out = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.ds_write_b32(2, 0);
        a.ds_read_b32(3, 2);
        a.v_mov_b32(4, 256 + 3);
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [64, 1, 1])
    };

    // 3. Wave64 CS with v_readlane_b32 behind safe end-only early-out (group=64)
    let readlane_early_out = {
        let mut a = Asm::new();
        a.v_cmp_eq_u32(128, 0);
        a.s_and_saveexec_b64_vcc(4);
        let br = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.s_cmp_eq_u32(8, 128);
        let br2 = a.s_cbranch_scc1_placeholder();
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.patch_sopp_branch(br2, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 0, [64, 1, 1])
    };

    // 4. Wave64 CS with v_readlane_b32 behind safe interior skip + LDS store (group=64;
    // join block is interior, not Exit::End, so untouched by Bug A)
    let readlane_skip_64 = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(4, 8);
        let after = a.pos();
        a.patch_sopp_branch(br, after);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_cmp_eq_u32(0, 129);
        let br_end = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(5, 256 + 4);
        let end = a.pos();
        a.patch_sopp_branch(br_end, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [64, 1, 1])
    };

    // 5. Wave64 CS with v_readlane_b32 behind steady interior skip + LDS store (group=128, wavewise)
    let readlane_skip_128_steady = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(8, 0, 33);
        a.v_mov_b32(4, 8);
        let after = a.pos();
        a.patch_sopp_branch(br, after);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_cmp_eq_u32(0, 129);
        let br_end = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(5, 256 + 4);
        let end = a.pos();
        a.patch_sopp_branch(br_end, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };

    // 6. Wave64 CS with all-lane v_readlane_b32 (direct exchange in original)
    let readlane_direct = {
        let mut a = Asm::new();
        a.v_mov_b32(3, 256);
        a.v_readlane_b32(8, 0, 33);
        a.s_cmp_eq_u32(8, 128);
        let br = a.s_cbranch_scc1_placeholder();
        a.s_endpgm();
        let end = a.pos();
        a.patch_sopp_branch(br, end);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 0, [64, 1, 1])
    };

    // 7. Group-uniform root-constant branch around steady skip with v_readlane lane 33 (128 threads)
    let root_const_readlane_128 = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };

    // 8. Group-uniform root-constant branch around steady skip with ds_write + ds_read (128 threads)
    let root_const_lds_128 = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(0, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.ds_swizzle_b32(5, 0, 0);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.ds_write_b32(2, 5);
        a.ds_read_b32(4, 2);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };

    // 9. Group-uniform constant-count loop `for (s2 = 0; s2 < 4; s2++)` around steady skip (128 threads)
    let const_loop_readlane_128 = {
        let mut a = Asm::new();
        a.s_mov_b32(2, 128);
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        let loop_hdr = a.pos();
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        a.s_add_u32(2, 2, 129);
        a.s_cmp_lt_u32(2, 132);
        let br_back = a.s_cbranch_scc1_placeholder();
        a.patch_sopp_branch(br_back, loop_hdr);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };

    // 10. Group-uniform tgid_x branch around steady skip (128 threads)
    let tgid_readlane_128 = {
        let mut a = Asm::new();
        a.s_cmp_eq_u32(1, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: (1 << 1) | (1 << 7) | (1 << 15),
                threads: [128, 1, 1],
            }),
            code: a.into_bytes(),
        }
    };

    // 11. Probe 9: uniform CBV s_load_dwordx4 + s_buffer_load_dword branch around steady skip (128 threads)
    let probe_9_sload_128 = {
        let mut a = Asm::new();
        a.s_mov_b32(1, 128);
        a.s_load_dwordx4(12, 0, 0);
        a.s_buffer_load_dword(4, 12, 0);
        a.s_cmp_eq_u32(4, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.v_readlane_b32(10, 0, 33);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: (1 << 1) | (1 << 15),
                threads: [128, 1, 1],
            }),
            code: a.into_bytes(),
        }
    };

    // 12. Group-uniform Probe 10 control (root constant s0 wrapping skip + s_bcnt1_i32_b64 exec + ds_write)
    let uniform_probe_10_128 = {
        let mut a = Asm::new();
        a.v_mov_b32(2, 128);
        a.v_mov_b32(4, 128);
        a.s_cmp_eq_u32(0, 128);
        let br_done = a.s_cbranch_scc1_placeholder();
        a.v_cmp_eq_u32(256 + 2, 0);
        a.s_and_saveexec_b64_vcc(6);
        let br_join = a.s_cbranch_execz_placeholder();
        a.s_bcnt1_i32_b64(10, 126);
        a.v_mov_b32(4, 10);
        let join = a.pos();
        a.patch_sopp_branch(br_join, join);
        a.s_mov_b64_exec(6);
        a.ds_write_b32(2, 4);
        let done = a.pos();
        a.patch_sopp_branch(br_done, done);
        a.s_endpgm();
        cs_wave64_threads(a.into_bytes(), 1, [128, 1, 1])
    };

    let cases: &[(&str, &NativeProgram, u32, bool)] = &[
        ("plain", &plain, 32, false),
        ("lds_early_out", &lds_early_out, 32, false),
        ("lds_early_out_gone", &lds_early_out, 32, true),
        ("readlane_early_out", &readlane_early_out, 32, false),
        ("readlane_early_out_gone", &readlane_early_out, 32, true),
        ("readlane_skip_64", &readlane_skip_64, 32, false),
        ("readlane_skip_64_gone", &readlane_skip_64, 32, true),
        ("readlane_skip_128_steady", &readlane_skip_128_steady, 32, false),
        ("readlane_skip_128_steady_gone", &readlane_skip_128_steady, 32, true),
        ("readlane_direct", &readlane_direct, 32, false),
        ("plain_w64", &plain, 64, false),
        ("lds_early_out_w64", &lds_early_out, 64, false),
        ("readlane_skip_64_w64", &readlane_skip_64, 64, false),
        ("root_const_readlane_128", &root_const_readlane_128, 32, false),
        ("root_const_readlane_128_gone", &root_const_readlane_128, 32, true),
        ("root_const_lds_128", &root_const_lds_128, 32, false),
        ("root_const_lds_128_gone", &root_const_lds_128, 32, true),
        ("const_loop_readlane_128", &const_loop_readlane_128, 32, false),
        ("const_loop_readlane_128_gone", &const_loop_readlane_128, 32, true),
        ("tgid_readlane_128_gone", &tgid_readlane_128, 32, true),
        ("probe_9_sload_128_gone", &probe_9_sload_128, 32, true),
        ("uniform_probe_10_128", &uniform_probe_10_128, 32, false),
        ("uniform_probe_10_128_gone", &uniform_probe_10_128, 32, true),
    ];

    // Baseline digests captured on origin/dev/fps (824db8a) before applying fixes A-E.
    let expected: &[(&str, usize, &str)] = &[
        (
            "plain",
            1332,
            "b8aee3527d4addd5fdfff25c9f043823bc1c3262550d30c14206d37e8c51548e",
        ),
        (
            "lds_early_out",
            1460,
            "3b7208297386e8c440f3be946cad52350c0f8b62da84f1860ae876fdc9cfa62d",
        ),
        (
            "lds_early_out_gone",
            1872,
            "9d698e51e979f1c9fd26f0ff3845f87ba8da8408432c1f29a29d4fc894903c96",
        ),
        (
            "readlane_early_out",
            1668,
            "7c8e324d5350d9a9d1b11d7285b5c21f03fa0a2b0e5d6aa90ee618e1e7026daf",
        ),
        (
            "readlane_early_out_gone",
            1876,
            "f609a3661e55176bfc20993f671c46b5ac0a233b9c25b587f8e6322f801a2643",
        ),
        (
            "readlane_skip_64",
            2156,
            "7e632ad94aed1d82a9b104f303e5e59f4f3ae08933573fae5f29e01058074cc3",
        ),
        (
            "readlane_skip_64_gone",
            2332,
            "3825a4a063d2a9a030202072f392a573ca7a349d25bc0625f250753807eeec37",
        ),
        (
            "readlane_skip_128_steady",
            2148,
            "3f6e83beced36efaf72b4efb817bc9c89f72e0e86bbcc57710675d2981c798f2",
        ),
        (
            "readlane_skip_128_steady_gone",
            2324,
            "5a4977d803434e7a03ec110c670e6f5e1bf97a74e4d5181910110962e94405bf",
        ),
        (
            "readlane_direct",
            1664,
            "285f85776355f5af116500bfe43df7a481e3f163e45e1b170dcc8e23466a95ac",
        ),
        (
            "plain_w64",
            1332,
            "b8aee3527d4addd5fdfff25c9f043823bc1c3262550d30c14206d37e8c51548e",
        ),
        (
            "lds_early_out_w64",
            1384,
            "b1fdb4b443ba1b8da5e0b1baadbde5f9d01ac4b09b4bae10f2a0866daa7634c5",
        ),
        (
            "readlane_skip_64_w64",
            2096,
            "a042bee0699b4857c722f12f44d74a75966f662210e67474bc4e0baca614d843",
        ),
        (
            "root_const_readlane_128",
            2148,
            "cd958aeb1a66f6e5066b3732c612053a69669c141e2f0d0aa87e582fabcf2b6f",
        ),
        (
            "root_const_readlane_128_gone",
            2300,
            "1429345e42b1ee264c479c890e08b6d5407a9c697cedabce2e63f593315836cd",
        ),
        (
            "root_const_lds_128",
            2188,
            "b4a5a735b1c0c55630771a681ab2c529dd0b3932c8bf98b64f02fda9d559a0b1",
        ),
        (
            "root_const_lds_128_gone",
            2428,
            "fbd38084538da036cd0a1639756b8a44aca044edb6ee436322ba2c1442d83e1a",
        ),
        (
            "const_loop_readlane_128",
            1736,
            "4a801c53dcaba425df61a660fab4b59fa0786ab5bcecae69e4e9209b34f5fa62",
        ),
        (
            "const_loop_readlane_128_gone",
            1884,
            "93ccd5986f4c7b3ec01d3211d01c69bcd0efd255c96b40b871ba2a883e27cb14",
        ),
        (
            "tgid_readlane_128_gone",
            2356,
            "a2dbc0624679786ec2c022015026a8a96c6f80e525688af9cc365d188209871a",
        ),
        (
            "probe_9_sload_128_gone",
            2836,
            "42b0c1f79611aeb196b581f9842d93555a2a43b679a93d5e8def11f27c214347",
        ),
        (
            "uniform_probe_10_128",
            2360,
            "ff93feb11f87ec1de39530674157cef173bdb20eccc4f0656f5f5d00e56a99ae",
        ),
        (
            "uniform_probe_10_128_gone",
            2360,
            "ff93feb11f87ec1de39530674157cef173bdb20eccc4f0656f5f5d00e56a99ae",
        ),
    ];

    let mut mismatches = Vec::new();
    for ((name, native, host_wave, gone), &(ename, want_len, want_hash)) in
        cases.iter().zip(expected)
    {
        assert_eq!(*name, ename);
        let _wave = HostWaveGuard::set(*host_wave);
        let (p, st, io, res) = prepare(native);
        let shader = ir::with_gone(*gone, || emit_forms(&c, native, &p, &st, &io, &res))
            .unwrap_or_else(|e| panic!("{name}: emit_forms failed: {e}"));
        let hash = blake3::hash(&shader.dxil).to_hex();
        validate_dxil_container(&shader.dxil);
        if (shader.dxil.len(), hash.as_str()) != (want_len, want_hash) {
            mismatches.push(format!("(\"{name}\", {}, \"{hash}\"),", shader.dxil.len()));
        }
    }
    assert!(
        mismatches.is_empty(),
        "digest mismatches:\n{}",
        mismatches.join("\n")
    );
}
