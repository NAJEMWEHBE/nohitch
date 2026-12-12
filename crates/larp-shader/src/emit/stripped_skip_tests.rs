//! Regression and byte-identity tests for stripped early-out / skip guards (Bugs A–E).

use std::sync::Mutex;

use super::*;
use crate::dxbc::Container;
use crate::gfx10;
use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};

static HOST_WAVE_LOCK: Mutex<()> = Mutex::new(());

struct HostWaveGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl HostWaveGuard {
    fn new(lanes: u32) -> Self {
        let lock = HOST_WAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_host_max_wave(lanes);
        Self { _lock: lock }
    }
}

impl Drop for HostWaveGuard {
    fn drop(&mut self) {
        set_host_max_wave(0);
    }
}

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

    // SOP1 helpers
    fn s_and_saveexec_b64_vcc(&mut self, sdst: u32) {
        self.push((0x17D_u32 << 23) | (sdst << 16) | (0x024 << 8) | 106);
    }

    fn s_mov_b64_exec(&mut self, ssrc0: u32) {
        self.push((0x17D_u32 << 23) | (126 << 16) | (0x004 << 8) | ssrc0);
    }

    // SMEM helpers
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

    fn ds_read_b32(&mut self, dst_v: u32, addr_v: u32) {
        self.push((0x36_u32 << 26) | (0x036 << 18));
        self.push(addr_v | (dst_v << 24));
    }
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
    let _guard = HostWaveGuard::new(32);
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
// Bug B: `gone_site` emits per-console-wave `Term::Ret` before a thread-group
// barrier in `group > 64` when `ends == true` and `site` is in `ask`.
// =========================================================================

#[test]
fn bug_b_multiwave_early_out_before_group_barrier_refuses_stripped_form_and_falls_back() {
    let _guard = HostWaveGuard::new(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Early-out (`s_cbranch_execz -> s_endpgm`) with cross-half exchange + LDS store behind it.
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

    // Multi-wave group (128 threads = 2 console waves): stripped form must be refused,
    // and `emit_forms` must fall back to a valid wave32 form.
    let multi = build_shader([128, 1, 1]);
    ir::with_gone(true, || {
        let (p, st, io, res) = prepare(&multi);
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        assert!(ir::left(&stripped)[0].ends);
        let (st_s, io_s, res_s) = prepare_program(&stripped, &multi);
        let r = emit_program(&c, &multi, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "group > 64 early-out with group barrier in region must refuse stripped form, got: {r:?}"
        );
        // Full ladder falls back cleanly to a non-wave64 form.
        let fallback = emit_forms(&c, &multi, &p, &st, &io, &res)
            .expect("emit_forms should fall back past refused stripped form");
        validate_dxil_container(&fallback.dxil);
    });

    // Variant where the region has only a non-effect instruction (`v_mov_b32`) + `s_barrier`:
    // ensures refusal still fires even if `guard()` is only invoked on non-effect instructions.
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
        let r = emit_program(&c, &barrier_only, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "group > 64 early-out before s_barrier must refuse stripped form even without effect insts, got: {r:?}"
        );
    });

    // Positive control: single console wave (64 threads) still lowers cleanly in stripped form.
    let single = build_shader([64, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&single.code, true, single.vgprs).expect("ir::build");
        let stripped = ir::without_early_outs(&p).expect("early-out strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &single);
        let (shader, wave) = emit_program(&c, &single, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 64 early-out stripped form must remain exact");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
    });
}

// =========================================================================
// Bug C: `every` uses `branch_regions(st, false)`, skipping `Atom::Uniform`
// scalar branches; in `group > 64`, `gone_site`'s `group_sync` can be reached
// by only some console waves.
// =========================================================================

#[test]
fn bug_c_multiwave_group_sync_under_uniform_scc_branch_is_refused() {
    let _guard = HostWaveGuard::new(32);
    let raw = empty_dxbc();
    let c = Container::parse(&raw).expect("empty DXBC");

    // Uniform scalar branch `s0 == 0` wrapping an interior skip with a steady `v_readlane_b32`
    // (so neither Bug B nor Bug D triggers; only Bug C separates multi-wave from single-wave).
    let build_shader = |threads: [u32; 3]| {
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
        cs_wave64_threads(a.into_bytes(), 1, threads)
    };

    // Multi-wave group (128 threads): scalar SCC branch is only wave-uniform, so placing
    // `group_sync` at the stripped skip inside it must be refused.
    let multi = build_shader([128, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&multi.code, true, multi.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &multi);
        let r = emit_program(&c, &multi, &stripped, &st_s, &io_s, &res_s);
        assert!(
            matches!(r, Err(ShaderError::Unsupported { .. })),
            "group > 64 stripped skip with group_sync inside Atom::Uniform branch must be refused, got: {r:?}"
        );
    });

    // Positive control: single console wave (64 threads) takes the scalar branch together.
    let single = build_shader([64, 1, 1]);
    ir::with_gone(true, || {
        let p = ir::build(&single.code, true, single.vgprs).expect("ir::build");
        let stripped = ir::without_skips(&p, false).expect("interior skip strips");
        let (st_s, io_s, res_s) = prepare_program(&stripped, &single);
        let (shader, wave) = emit_program(&c, &single, &stripped, &st_s, &io_s, &res_s)
            .expect("group == 64 stripped skip under uniform branch remains valid");
        assert_ne!(wave, Some(64));
        validate_dxil_container(&shader.dxil);
    });
}

// =========================================================================
// Bug D: `group > 64` with `console == false` ORs all waves in the group
// together; an empty console wave next to a live one gets `gone = false`.
// =========================================================================

#[test]
fn bug_d_multiwave_unsteady_skip_meeting_is_refused() {
    let _guard = HostWaveGuard::new(32);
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
    let _guard = HostWaveGuard::new(32);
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
    let _guard = HostWaveGuard::new(32);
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
}

// =========================================================================
// Byte-identity check: untouched synthetic shaders must emit byte-identical
// DXIL compared against origin/dev/fps (824db8a).
// =========================================================================

#[test]
fn untouched_shaders_emit_identical_dxil_bytes() {
    let _guard = HostWaveGuard::new(32);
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
    ];

    let mut mismatches = Vec::new();
    for ((name, native, host_wave, gone), &(ename, want_len, want_hash)) in
        cases.iter().zip(expected)
    {
        assert_eq!(*name, ename);
        set_host_max_wave(*host_wave);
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
