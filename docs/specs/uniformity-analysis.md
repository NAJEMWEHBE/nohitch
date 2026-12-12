# Shared Sound Uniformity Analysis for `larp-shader`

**Scope:** Design note for a single shared, sound 3-level uniformity and convergence analysis (`crates/larp-shader/src/emit/uniform.rs`) in `NAJEMWEHBE/nohitch`, serving wave64-on-wave32 exchange decisions, barrier placement, stripped-skip multi-wave guards (PR #72 rework), and retiring the overlapping ad-hoc passes (`Alike`, `lane_uniform`, `own_loop_tests`, `all_group_blocks`).

**Base reference:** `origin/dev/fps` (`824db8aa`). Every `file:line` citation below refers to `origin/dev/fps` unless explicitly labelled with another branch/PR.

---

## 1. The Lattice and Value Mapping

### 1.1 Lattice Definition

Each SSA `Value` (`crates/larp-shader/src/ir.rs:40`) is assigned one element of a 3-element total order (chain), ordered by **increasing divergence** (height = 2):

```
GroupUniform (⊥)  <  WaveUniform  <  PerLane (⊤)
```

- **Join (`⊔`):** `max(a, b)`.
- **Default for unknown / unmodeled / unsupported:** `PerLane (⊤)`.
- **Meaning at a dynamic execution point** (all threads executing the same dynamic instance of an instruction or block):
  - **`GroupUniform`**: every lane of every console wave in the entire thread group holds the exact same bit pattern.
  - **`WaveUniform`**: every lane (all 64 lanes, across both 32-lane host halves) of a given console wave holds the exact same bit pattern, but different console waves in a multi-wave group (`group > 64`) may hold different values.
  - **`PerLane`**: lanes within the same console wave (or the two 32-lane host halves of one console wave) may hold different values.

Because the chain has height 2, `Uniformity` fits in `u8` and `val_class: Vec<Uniformity>` is indexed directly by `v.0 as usize` ($O(1)$ lookup, no hashing).

### 1.2 How Scalars, VGPRs, and Lane Masks Map onto the Lattice

1. **Scalars (`Reg::S(c)` not tracked as a lane mask, and `Reg::Scc` not in `st.scc_some`):**
   - `structure.rs` duplicates scalar registers per thread in DXIL (`crates/larp-shader/src/emit/alike.rs:24-29`).
   - `val_class[v]` directly records whether all threads in the group (`GroupUniform`), all 64 lanes of a console wave (`WaveUniform`), or neither (`PerLane`) hold the same 32-bit scalar (or 1-bit `Scc`) value.
   - Example: a scalar written behind a per-lane branch, an unexchanged `v_readfirstlane_b32`, a waterfall `own_read`, or an `own_bits` per-host-wave OR is `PerLane` even though it lives in an SGPR.

2. **VGPRs (`Reg::V(r)`):**
   - `val_class[v]` records whether every lane (including lanes disabled in `EXEC` at the defining instruction) holds the same 32-bit value.
   - Because `ir::build` adds an implicit read of the destination VGPR's old value to every VGPR write (`crates/larp-shader/src/ir.rs:203-207`) and `structure.rs` records per-instruction EXEC masks in `st.guards[b][i]`, any guarded write joins the guard's divergence and the old `vdst`'s class. Thus a VGPR only stays `GroupUniform`/`WaveUniform` across a guarded write if every lane in that scope agrees on the guard and on the preserved old value.

3. **Lane masks (`Reg::S(EXEC)`, `Reg::S(EXEC + 1)`, values in `st.masks` / `st.highs`, and `st.scc_some`):**
   Lane masks have two distinct roles in GFX10 and `structure.rs` (`crates/larp-shader/src/structure.rs:45-70, 594-616`):
   - **Role A — Per-lane boolean predicate (`Bool` in `st.bools`):** used by branch conditions (`LaneExit::Branch::when`), instruction guards (`st.guards[b][i]`), `v_cndmask_b32` `src[2]`, carry-in (`_co_ci_`), `v_div_fmas_*`, and mask-combining SOPs.
     - For any `v` that is the low dword of a mask (`st.masks.contains_key(&v)`), `val_class[v]` stores the **per-lane boolean uniformity** of its `Atom` (whether all lanes in the scope have the same 1-bit boolean value). The paired high dword (`st.highs.get(&hi) == Some(&lo)`) mirrors `val_class[lo]`.
     - Evaluating any BDD `b: Bool` at block `at` computes `bool_class(b, at) = ⊔ { atom_class(a, at) | a ∈ st.bools.support(b) }`:
       - `Bool::TRUE` / `Bool::FALSE` (empty support) → `GroupUniform`.
       - `Atom::Uniform(scc)` → `use_class(scc, at)`.
       - `Atom::Lane(v)` (`v_cmp_*`, `v_cmpx_*`, VOP3B carry-out, `structure.rs:46-48, 1621-1634`) → `use_class(v, at)`.
       - `Atom::Phi(id)` (`structure.rs:51-52, 607`) → `use_class(id, at)` (updated from `st.phi_masks[id]` + control dependence).
       - `Atom::Quad(_)` / `Atom::QuadLive(_)` → `PerLane`.
       - `Atom::Opaque(_, _)` → `PerLane` (each lane indexes bit `lane_id` of an arbitrary 64-bit integer).
       - `Atom::Constant(_)` → `PerLane` (`structure.rs:68-69, 1344-1348` already folds `0` → `FALSE` and all-ones → `TRUE`, so every `Atom::Constant` has mixed 0/1 bits across lanes).
   - **Role B — 32/64-bit integer mask read as data (`reads_mask_as_data`, `lower.rs:2285-2308`, `mask_dword`, `lower.rs:4567-4625`) and `st.scc_some` (`lower.rs:5328-5356`):**
     - A ballot (`waveActiveBallot`) or `scc_some` (`waveAnyTrue`) is wave-scoped and depends on the wave's active lane count (which even differs on tail waves in non-64-aligned groups).
     - Reading a mask as data therefore NEVER produces `GroupUniform`: it yields `WaveUniform` iff `wave_wide_at(def_block(lo), ExchangeKind::Ballot)` holds (Section 2.1), and `PerLane` otherwise.

### 1.3 Program Entry Inputs (`p.inputs`, `ir.rs:53`)

Inputs are seeded once before iteration from `io::Io` (`crates/larp-shader/src/io.rs:184-193, 233-245, 300-304`) and `ComputeIo`:

| Entry Input | Class | Rationale |
|---|---|---|
| Compute `Input::GroupId(0..=2)` (`io.rs:238-242`, `lower.rs:3764-3772`) | `GroupUniform` | Same workgroup ID for all threads in the group. |
| Compute user-data SGPRs (`Reg::S(c)` with `c < cs.user_sgprs()` when `ComputeIo` is present, not `GroupInfo`/`EXEC`/`VCC`/`M0`/`TTMP`, or in `res.params`) | `GroupUniform` | Root constants / descriptor table bases are dispatch-wide. When `ComputeIo` is absent, `io.initialized_sgprs` is NOT used because it includes the per-wave scratch offset SGPR (`rsrc2` bit 0); unmapped SGPRs stay `PerLane`. |
| Compute `Input::GroupInfo` (`io.rs:243`, `lower.rs:3773`) | `WaveUniform` | Encodes wave index within the group; differs across waves. |
| Compute `Input::ThreadIdInGroup(c)` (`v0..v2`, `io.rs:235-237`, `lower.rs:3763`) | `GroupUniform` if `cs.threads[c] == 1`; else `PerLane` | Exact when a dimension is 1; conservative `PerLane` otherwise. (Optional refinement: `WaveUniform` for `c == 1` when `tx % 64 == 0`, or `c == 2` when `(tx * ty) % 64 == 0`.) |
| Mesh `Input::MeshGroup` (`v5`, `io.rs:301`) | `GroupUniform` | Group ID × stride. |
| Mesh `Input::MergedWaveInfo` (`s3`, `io.rs:302`) | `WaveUniform` | Wave index in bits 24–27. |
| Entry `Reg::S(EXEC)` / `EXEC+1` | `GroupUniform` (via `st.masks[exec_lo] == Bool::TRUE`, `structure.rs:871-879`) | All lanes start active. |
| Uninitialized SGPRs (`c >= initialized_sgprs`), entry `VCC`/`M0`/`Scc`/`TTMP`, unmapped VGPRs, pixel/vertex inputs (`VertexId`, `Barycentric`, `Position`, etc.) | `PerLane` | Unknown / per-lane hardware state. |

---

## 2. Complete Transfer Table over GFX10 Opcode Classes

Every `Fields` variant accepted by `ir::build` / `ir::effects` (`crates/larp-shader/src/ir.rs:1515-1790`), cross-checked against `crates/larp-shader/src/gfx10/opcodes.rs` and `crates/larp-shader/src/emit/lower.rs`.

### 2.1 Single Exchange-Capability Model (`exchange_mode`, `exchange_at`, `wave_wide_at`)

> Superseded by [`uniformity-exchange-plan.md`](uniformity-exchange-plan.md): lowering builds an explicit `ExchangePlan` and the analysis reads it instead of predicting lowering. The text below describes the model being replaced.

On a 32-lane host, a console wave64 runs as two 32-lane host halves unless the entire thread group fits in one host wave. Every `PerLane -> WaveUniform` upgrade (and every barrier-synchronized LDS read) goes through one explicit, documented capability check on `Uniformity` rather than re-deriving partial conditions per site:

- **`Context::exchange_storage: bool`** (conservative default `false`): whether lowering has reserved LDS exchange storage (fits within the 32 KiB / 8192-dword TGSM cap and `lds_ok` permits exchanging halves), decided before analysis and passed in `Context`.
- **`one_host_wave(&self) -> bool`**: `1 <= group <= 32` ("small" group). One 32-lane host wave holds the entire thread group, so there is no upper half and no LDS + barrier halves exchange is ever needed. (`group == 0` is unknown and returns `false`.)
- **`ExchangeSrc`**: `Vector` (`Operand::Vector`), `Scalar` (`Operand::Scalar` with `code != NULL`), or `Const` (inline constant, literal, `NULL`).
- **`ExchangeKind`**: `ReadFirstLane(ExchangeSrc)`, `ReadLane(ExchangeSrc)`, `Ballot`, `SccWaveTest`, `WaveReduction`, `HalfSum`, `WideBranch`, `DsRead`.
- **`exchange_mode(&self, b, kind) -> ExchangeMode`** (mirrors `emit/lower.rs` on `dev/uniformity-barrier-gating` `a258409` per kind; returns `None` wherever lowering can never exchange):
  1. If `self.local || self.group == 0` → `ExchangeMode::None`.
  2. If `kind` is `ReadFirstLane(src)` or `ReadLane(src)` with `src != ExchangeSrc::Vector` → `ExchangeMode::None` (ISA meaning: lowering never exchanges scalar or constant `src0`; the op preserves its source class).
  3. If `kind` is `HalfSum` (`Shape::Active(Op::AddH)`, `half_sum`): requires `group % 64 == 0` (refuses `group <= 32`, `group == 96`, etc. as `"in a wave that is not full"`), returning `ExchangeMode::HalvesExchange` iff `self.exchange_storage && self.once_barrier(b)`, else `ExchangeMode::None`.
  4. If `kind` is `WideBranch` (`st.wide` / `wave_wide`): returns `ExchangeMode::None` for `self.one_host_wave()` (`group <= 32`, where lowering refuses when `exchange.1` is true); for `group > 32`, returns `ExchangeMode::HalvesExchange` iff `self.exchange_storage && self.once_barrier(b)`, else `ExchangeMode::None` (call site also requires `st.wave_any[d].is_some()`).
  5. Otherwise if `self.one_host_wave()` (`1 <= group <= 32`):
     - For `ExchangeKind::DsRead`, requires `self.once_barrier(b)` (a divergent LDS read stays `PerLane`); otherwise returns `ExchangeMode::OneHostWave` (no halves exchange and no `exchange_storage` needed; `Ballot` call site additionally requires `st.active.contains(&lo) || once_barrier(def_b)`).
  6. Otherwise (`group > 32`): returns `ExchangeMode::HalvesExchange` iff `self.exchange_storage && self.once_barrier(b)`, else `ExchangeMode::None`.
- **`exchange_at(&self, b, kind) -> bool`**: `exchange_mode(b, kind) == ExchangeMode::HalvesExchange` (true only when lowering performs a 2-half LDS + group-barrier exchange; always `false` for `group <= 32` so lowering never forces an unnecessary exchange on one-host-wave groups).
- **`wave_wide_at(&self, b, kind) -> bool`**: `exchange_mode(b, kind) != ExchangeMode::None` (true for both `OneHostWave` and `HalvesExchange`).

**Shorthand used in the table:**
- `use(x)` = `use_class(x, b)` (definition class joined with temporal loop-exit divergence; Section 3.2).
- `ops` = `⊔ { use(x) | reg ∈ operand_reads(p, inst), reg != EXEC/EXEC+1, x = inst.read(reg) }` (with `NULL`, inline constants `128..=208, 240..=248`, and `Literal` contributing `GroupUniform`).
- `guard_eff(r)` = if `st.guards[b][i] == Some(g)` then `bool_class(g, b) ⊔ use(old_v(r))` else `GroupUniform`.
- `old(r)` = `inst.read(Reg::V(r)).map_or(PerLane, use)`.
- `wave_exch(at, kind)` = if `wave_wide_at(at, kind)` then `WaveUniform` else `PerLane`.
- `ro_load(site)` = requires `ctx.native.is_some() && ctx.res.is_some() && !cache.glc && !touches_memory_uav(site)` and a proven read-only resource kind (`ResourceType::Srv | ResourceType::Cbv`, or for `s_load_dword*` an immutable descriptor table/heap/constants/code address); unknown context or unproved kind returns `false` (`PerLane`).

| Opcode Class (`ir.rs` / `opcodes.rs`) | Condition / Subclass | Result Class per Written Value | Notes & `dev/fps` Reference |
|---|---|---|---|
| **Whole-wave section** (`wave::sections`, `start < i < sec.end`) | `Shape::K(_)` | `GroupUniform` | Constant (`wave.rs:129`). |
| | `Shape::Value(v)` | `use(v)` | Pass-through (`wave.rs:130`). |
| | `Shape::Active(Op::AddH, ..)` | `PerLane` if `own_bits.totals.contains(&w) && !once_barrier[b]`; else `wave_exch(b, HalfSum)` | 16-bit float balanced-tree sum (`half_sum`, `lower.rs:3461-3511`); refuses `group % 64 != 0` (incl. 32 and 96). |
| | Other `Shape::Active(..)` / `Shape::ActiveF64(..)` | `PerLane` if `own_bits.totals.contains(&w) && !once_barrier[b]`; else `wave_exch(b, WaveReduction)` | Wave reduction (`wave.rs:134-136`, `lower.rs:3307-3358, 3410-3429`). |
| | `Shape::Masked(..)` / `Shape::Prefix(..)` / `None` | `PerLane` | Prefix varies per lane (`wave.rs:132, 138`). |
| **Special operands** (any `Sop`, `Smem`, `Valu`, `Buffer`, `Image`, or `Flat` reading them as source/offset/rsrc/saddr) | Non-inline `Operand::Const` (`251..=254`: `vccz`, `execz`, `scc`, `lds_direct`) or explicit `Operand::Scalar` overlapping `EXEC`/`EXEC+1` (outside mask SOPs) | `PerLane` | `ir.rs:1872-1875`, `fields.rs:327`, `lower.rs:4640-4642`; prevents `ops_class` from skipping explicit `EXEC`/`execz` or accepting `scc`/`lds_direct` in `Buffer::soffset`, `Smem`, `Image`, or `Flat`. |
| **SALU** (`Fields::Sop`, `ir.rs:1542-1575`) | `s_getpc_b64` | `GroupUniform` (lo & hi) | Fixed `(offset + 4, 0)` at this PC (`lower.rs:7378-7390`). **Never merged in GVN** (Section 3.4). |
| | `s_getreg_b32` | `PerLane` | Hardware register (`opcodes.rs:100`); unknown = `PerLane`. |
| | `s_setreg_*`, `s_version`, `s_swappc_b64`, `s_setpc_b64` | *(no dst or refused in `lower.rs:7368-7376`)* | Any write treated as `PerLane`. |
| | Mask-producing SOP (writes `EXEC` or `st.masks.contains_key(&dst_lo)`) | Mask dst: `bool_class(st.masks[lo], b)`. `Scc`: `wave_exch(b, SccWaveTest)` if `st.scc_some.contains_key(&w)`, else `PerLane` | Covers `s_*_saveexec_*`, `s_*_wrexec_*`, `s_wqm_b*`, mask `s_and/or/xor/not/cselect/mov` (`structure.rs:1369-1590`, `lower.rs:5328-5356`). Non-`scc_some` writes (e.g. `s_add_u32 exec_hi`, `s_lshl_b64 exec`) keep `Scc` as `PerLane`. |
| | Mask-as-data SOP (`reads_mask_as_data(st, inst)`, `lower.rs:2285-2308`) | `⊔ { wave_exch(def_block(lo), Ballot) for mask ops } ⊔ { use(x) for non-mask ops }` (never `< WaveUniform`) | Covers `s_bcnt1/0`, `s_ff1/0`, `s_flbit`, `s_bitcmp*`, etc. on masks (`lower.rs:4567-4625`). |
| | `s_mov_b64` (non-mask) | Per-dword: `dst_lo ← use(src_lo)`, `dst_hi ← use(src_hi)` | Preserves precision on packed pairs (`lower.rs:7602-7613`). |
| | All other plain SALU (`SOP1`/`SOP2`/`SOPC`/`SOPK`, incl. `s_addk`, `s_mulk`, `s_bitset*`, `s_cmov*`, `s_cselect*`, `s_addc`, `s_subb`, `s_cmp*`, `s_bitcmp*`) | `⊔ { use(x) \| (_, x) ∈ inst.reads }` | `ir.rs:1555-1567` already puts old `dst` and `Scc` in `inst.reads`. |
| **SOPP** (`Fields::Sopp`, `ir.rs:1576-1592`) | `s_cbranch_*`, `s_barrier`, `s_endpgm*`, `s_branch`, `s_sendmsg*`, `s_round_mode`, `s_denorm_mode`, etc. | *(no register writes)* | Branches handled by `branch_div` (Section 3.1). |
| **SMEM** (`Fields::Smem`, `ir.rs:1593-1617`) | `s_memtime`, `s_memrealtime` | `PerLane` | Wall-clock differs across waves and 32-lane host halves (`ir.rs:1599`). |
| | `s_get_waveid_in_workgroup` | `WaveUniform` | Same across all 64 lanes of one console wave; differs across waves (`ir.rs:1599`). |
| | `s_scratch_load_*` | `PerLane` | Private scratch; unmodeled in `lower.rs`. |
| | `s_load_dword*`, `s_buffer_load_dword*` | If `!ro_load(site)` or `EXEC`/special `base`/`soffset` → `PerLane`; else `use(base) ⊔ use(soffset)` | Read-only CBV/SRV/table/code loads at uniform addresses stay `GroupUniform` (`lower.rs:7881-8101`); unknown `ctx.native`/`ctx.res`, `MEMORY`, or UAV yields `PerLane`. |
| | `s_store_*`, `s_buffer_store_*`, `s_gl1_inv`, `s_dcache_*` | *(no register writes)* | — |
| **VALU — lane / cross-lane** (`Fields::Valu`, `ir.rs:1618-1675`) | `v_mbcnt_lo_u32_b32`, `v_mbcnt_hi_u32_b32` | `PerLane` | Depends on `console_lane` (`lower.rs:11705-11753`). |
| | `v_writelane_b32` | `PerLane` | Writes one lane, leaves other 63 lanes at `old(dst)` (`lower.rs:10471-10489`). |
| | `v_readfirstlane_b32` | If `own_reads.contains(&dst) \|\| own_bits.alike.contains(&src)` → `PerLane`. Else let `c = use(src)`: if `c <= WaveUniform` → `c`; else if `wave_wide_at(b, ReadFirstLane(src_kind))` → `WaveUniform`; else `c` | Non-vector `src0` (`Scalar`/`Const`) never exchanges and preserves `c` (`lower.rs:10490-10586`). |
| | `v_readlane_b32` | Let `c_src = use(src0)`, `c_lane = use(src1)`: if `c_lane == PerLane` → `PerLane`; else if `c_src <= WaveUniform` → `c_src ⊔ c_lane`; else `wave_exch(b, ReadLane(src_kind))` | Checks lane index uniformity and routes through `wave_wide_at` (`lower.rs:10419-10470`). |
| | `v_permlane16_b32`, `v_permlanex16_b32` | `PerLane` | Cross-lane shuffle; inactive source lanes read `old`/`0` (`lower.rs:10158-10195`). |
| | Any VALU with `v.dpp.is_some()` (DPP16 `Dpp::Row` or DPP8 `Dpp::Lanes`) | `PerLane` | Partial `row_mask`/`bank_mask`, row-shift `bound_ctrl`, and inactive source lanes diverge even on uniform `src0` (`lower.rs:9546-9681`). Fixes Attempt 2 DPP bug. |
| | Any VALU with `v.sdwa.is_some()` | `PerLane` | Sub-dword `dst_unused == 2` preserves untouched bits; matching `alike.rs:400` & `lower.rs:1103` keeps zero regression vs `dev/fps`. |
| **VALU — M0-indexed & swap** | `v_movrels_b32` | `ops ⊔ guard_eff(dst)` (`ir.rs:1638, 1673` already puts `v[sreg..vgprs]` and `M0` in `operand_reads`) | Reads `v[sreg + M0]` (`lower.rs:9809-9839`). |
| | `v_movreld_b32`, `v_movrelsd_b32`, `v_movrelsd_2_b32`, `v_swaprel_b32` | For **each** written `Reg::V(r)`: `ops ⊔ old(r) ⊔ guard_eff(r)` | Untouched registers in `[dreg..vgprs]` keep their old values (`ir.rs:1619-1624, 1648, 1663-1668`, `lower.rs:9840-9854`). Fixes Attempt 2 `keeps_dst` bug. |
| | `v_swap_b32 vdst, vsrc` | `dst_new ← use(old_src) ⊔ guard_eff(dst)`; `src_new ← use(old_dst) ⊔ guard_eff(src)` | Exact per-register swap (`ir.rs:1657-1662`, `lower.rs:9855-9870`). |
| **VALU — compares, selects, carries** | `v_cmp_*` | Mask dst (`lo`, `hi`): `ops ⊔ bool_class(in_exec, b)` | Inactive lanes write 0 (`st.masks[dst] = in_exec & Atom::Lane(dst)`, `structure.rs:1626-1633`). |
| | `v_cmpx_*` | `EXEC` (`lo`, `hi`): `ops ⊔ bool_class(in_exec, b)` | Joins incoming `EXEC` class so `use_class` on chained `v_cmpx` matches `st.masks[exec_lo]` (`ir.rs:1644-1645`, `structure.rs:1621-1624`). |
| | `v_cndmask_b32` | `use(src0) ⊔ use(src1) ⊔ cond_div ⊔ guard_eff(dst)`, where `cond_div = st.masks.get(&m_lo).map_or(PerLane, \|&b\| bool_class(b, blk))` | Untracked constant bitmasks are `PerLane` (`lower.rs:10331-10385`). |
| | Carry ops (`v_add/sub/subrev_co[_ci]_u32`, `v_mad_u64/i64_*`, `v_div_scale_f32/f64`, `v_div_fmas_f32/f64`) | Carry-in `cin_div = bool_class(st.masks[cin_lo], b)` (or `PerLane` if untracked). Carry-out mask: `ops_non_mask ⊔ cin_div ⊔ bool_class(in_exec, b)`. VGPR dst: `ops_non_mask ⊔ cin_div ⊔ guard_eff(dst)` | `lower.rs:9700-9729, 9908-10006, 10386-10418`. |
| **VALU — accumulators & partial 16/8-bit** | Accumulators (`v_fmac_f32`, `v_mac_f32`, `v_mac_legacy_f32`, `v_fmac_f16`, `v_pk_fmac_f16`, `v_dot2c_f32_f16`, `v_dot4c_i32_i8`) | `ops ⊔ old(dst) ⊔ guard_eff(dst)` (all `dwords` of `dst`) | Implicitly read `vdst` (`made.rs:145`, `lower.rs:10057-10082, 11014-11020`). |
| | 16-bit / 8-bit partial-write VALU (`made::partial(name)`: `v_*_f16`, `v_*_u16/i16/b16`, `v_cvt_f16_f32`, `v_fma_mixlo_f16`, `v_fma_mixhi_f16`, `v_sat_pk_u8_i16`; **not** `v_pk_*`, `v_cvt_pk*`, `v_pack_b32_f16`) | `ops ⊔ old(dst) ⊔ guard_eff(dst)` | Untouched upper/lower 16 bits survive even when unguarded (`made.rs:126-137`, `lower.rs:10255-10298, 10900-11020`). |
| | All other plain VALU (full 32/64-bit overwrites, `v_pk_*`, `v_pack_b32_f16`, `v_cvt_pk*`, 3-src `v_dot*`, `v_fma_mix_f32`) | For each written `Reg::V(r)`: `ops ⊔ guard_eff(r)` | `lower.rs:9683-10330, 11275-11704`. |
| **VINTRP / `v_interp_*`** (`Fields::Vintrp` or `Valu`) | `v_interp_p1*`, `v_interp_p2*`, `v_interp_mov_f32` | `PerLane` | Pixel barycentric interpolation (`ir.rs:1672-1680`). |
| **DS / LDS** (`Fields::Ds`, `ir.rs:1681-1701`) | `ds_swizzle_b32`, `ds_permute_b32`, `ds_bpermute_b32` | `PerLane` | Cross-lane shuffles; inactive lanes yield 0/old (`lower.rs:6588-6695`). |
| | Returning atomics & GDS/queue (`ds_*_rtn_*`, `ds_append`, `ds_consume`, `ds_ordered_count`, or `gds == true`) | `PerLane` | Atomic return values differ per lane (`opcodes.rs:846-922`). |
| | `ds_read_addtid_b32` | `PerLane` | Adds lane index to address (`opcodes.rs:948`). |
| | Plain `ds_read*` (`!gds`, not `_addtid`) | If `!wave_wide_at(b, DsRead)` → `PerLane`; else let `d = ops ⊔ (old(r) if name.contains("_d16")) ⊔ guard_eff(r)`: if `once_group[b]` → `d`, else `d ⊔ WaveUniform` | Requires barrier-ordered LDS synchronization (`once_barrier[b]` and `exchange_storage` for `group > 32`, `lower.rs:6740-6835`). |
| | `ds_write*`, non-returning atomics, `ds_gws*`, `ds_nop` | *(no VGPR writes)* | — |
| **Buffer** (`Fields::Buffer`, `MUBUF`/`MTBUF`, `ir.rs:1702-1737`) | `buffer_atomic_*` (with `glc` returning old value) | `PerLane` | Returning atomic (`ir.rs:1728-1732`). |
| | `buffer_load_*`, `tbuffer_load_*` (`!lds`) | If `tfe \|\| !ro_load(site)` or `EXEC`/special `soffset`/`rsrc` → `PerLane`; else `ops ⊔ (old(r) if name.contains("_d16")) ⊔ guard_eff(r)` | Proven read-only SRV/CBV only; `_d16` preserves untouched half (`lower.rs:13157-13260`). |
| | `buffer_store_*`, `tbuffer_store_*`, `lds == true`, `buffer_gl*_inv` | *(no VGPR writes)* | — |
| **Image** (`Fields::Image`, `MIMG`, `ir.rs:1738-1759`) | `image_atomic_*` (with `glc`) | `PerLane` | Returning atomic (`ir.rs:1751-1755`). |
| | `image_load*`, `image_sample*`, `image_gather4*`, `image_get_resinfo`, `image_get_lod`, `image_msaa_load`, `image_bvh*_intersect_ray` | If `tfe \|\| lwe \|\| !ro_load(site)` or `EXEC` `rsrc`/`sampler` → `PerLane`; else let `d = ops ⊔ (old(r) if *d16 \|\| name.contains("_d16")) ⊔ guard_eff(r)`. If implicit-derivative (`image_get_lod` or `image_sample*` without `_l`/`_lz`/`_d`/`_cd`): if `!once_wave[b]` → `PerLane`, else if `!once_group[b]` → `d ⊔ WaveUniform`, else `d`. Otherwise `d` | Covers `d16` partial writes (`fields.rs:114`) and quad-derivative dependence (`lower.rs:12247-12330`). |
| | `image_store*` | *(no VGPR writes)* | — |
| **Flat / Global / Scratch** (`Fields::Flat`, `ir.rs:1760-1773`) | `*_atomic_*` (with `glc`) | `PerLane` | Returning atomic. |
| | `scratch_load_*`, `flat_load_*`, `global_load_dword_addtid` | `PerLane` | Thread-private scratch, unknown flat space, or lane-indexed `_addtid` (`opcodes.rs:1241, 1293-1315`). |
| | `global_load_*` (`!lds`, not `_addtid`) | If `cache.glc \|\| ctx.native.is_none() \|\| ctx.res.is_none() \|\| (scalar[site].param != CODE && not_readonly_srv)` or `EXEC`/special `saddr` → `PerLane`; else `ops ⊔ (old(r) if name.contains("_d16")) ⊔ guard_eff(r)` | `lower.rs:3031-3124`. |
| | `*_store_*` | *(no VGPR writes)* | — |
| **Export / Synthetic** | `Fields::Exp`, `Synthetic::of(&inst.machine).is_some()` | `Exp`: no writes. `Synthetic` (ray query): `PerLane` | Unknown/synthetic = `PerLane`. |

---

## 3. Control Dependence, Temporal Divergence, and Value Numbering

### 3.1 Branch Divergence and Post-Dominance Regions

1. **Structured CFG with virtual `EXIT`:**
   - Build post-dominators on the `Structured` CFG (`st.exits`) with a **single virtual `EXIT` node** receiving edges from every `LaneExit::End` block.
   - If any block has `LaneExit::Indirect` / `Exit::Indirect`, or if `ir::irreducible_edge` finds an irreducible edge, `Uniformity::analyze` returns `None` (cannot prove convergence or uniformity across unknown targets or irreducible loops).
   - **Infinite-loop handling:** Compute reverse-reachability from `EXIT` first; any block that cannot reach `EXIT` has `pdom[b] = {b}` (so nothing falsely post-dominates a branch into an infinite loop).
2. **Branch divergence (`branch_div[d]`):**
   - For `LaneExit::Branch { when, taken, not_taken }`:
     - If `taken == not_taken`: `GroupUniform`.
     - Else if `st.wide.contains(&d) && st.wave_any[d].is_some() && wave_wide_at(d, ExchangeKind::WideBranch)`: `bool_class(when, d).min(WaveUniform)` (all 64 lanes of a console wave vote via `wave_wide`, `lower.rs:5363-5404`; different console waves in `group > 64` can still disagree; clamping applies only when `st.wave_any[d].is_some()` and `wave_wide_at(d, WideBranch)` holds — i.e., `!local`, `group > 32`, `exchange_storage`, and `once_barrier(d)`).
     - Else: `bool_class(when, d)`.
   - Non-branch blocks have `branch_div[d] = GroupUniform`.
3. **Branch region `R(d)`:**
   - Precomputed **once** for every branch block `d`: all blocks reachable from `succ(d)` without passing through any block `x != d` that post-dominates `d` (excluding `d` itself).
   - Because `EXIT` unifies all `LaneExit::End` blocks, if one arm of `d` reaches `s_endpgm` and the other reaches block `b`, `b` does **not** post-dominate `d`, so `b ∈ R(d)`.

### 3.2 Loop Trip-Count Uniformity (`Stay`) and Temporal Divergence

Natural loops `loops: Vec<Loop>` are computed from back-edges `q -> h` where `h` dominates `q` (`ir.rs:722-756, 1219-1255`; the CFG is guaranteed reducible by `ir::build` and `structure.rs:803`).

For each scope $S \in \{\text{WaveUniform}, \text{GroupUniform}\}$ and each natural loop $L$ with header $h$, run a backward fixpoint over `b ∈ L` on the lattice:

```
Unset  <  { Always, Never, When(Vn, bool) }  <  UniformOnly  <  Mixed
```

- Edge `u -> v` contributes: `Always` if `v == h`; `Never` if `v ∉ L` (including `LaneExit::End`); `stay[v]` if `v ∈ L`.
- At a **uniform-in-$S$** branch `b` (`branch_div[b] <= S`):
  - If either arm is `Mixed` → `Mixed`.
  - If `st_t == st_f` → `st_t` (preserves `When(vn, pol)` identically!).
  - If `(Always, Never)` → `When(cond_vn(b), true)` (if `cond_vn(b)` exists, else `UniformOnly`); `(Never, Always)` → `When(cond_vn(b), false)` (or `UniformOnly`).
  - If one arm is `Unset` → the other; otherwise `UniformOnly`.
- At a **divergent-in-$S$** branch `b` (`branch_div[b] > S`):
  - If one arm is `Unset` → the other.
  - `(Always, Always)` → `Always`; `(Never, Never)` → `Never`.
  - `(When(c1, p1), When(c2, p2))` with `c1 == c2 && p1 == p2` → `When(c1, p1)`.
  - Anything else (including `Always` vs `Never`, `UniformOnly` vs anything, mismatched `When`, or `Mixed`) → `Mixed`.

Then:
- `loop_uniform[S][L] = (stay[h] != Mixed && stay[h] != Unset)`.
  - An early `s_endpgm` inside a divergent arm of $L$ gives `Never` vs `Always` → `Mixed` → `loop_uniform = false` (fixes Attempt 1's early-`s_endpgm` loop-header barrier hang).
  - A tail-duplicated uniform latch behind a divergent `if` has identical `When(vn, pol)` on both arms → `loop_uniform = true` (preserves exact shaders without false regression).
- **Loop exit divergence:**
  - `loop_exit_div[L]` = `PerLane` if `!loop_uniform[WaveUniform][L]`, else `WaveUniform` if `!loop_uniform[GroupUniform][L]`, else `GroupUniform`.
- **Temporal divergence at every read (`use_class(v, use_b)`):**
  - `ir.rs:483-548` builds standard SSA (not LCSSA), so a block outside $L$ can directly read a value defined inside $L$ with no exit phi.
  - Therefore, for ANY read of `v` in block `use_b` (including a phi in `use_b` reading `arg` from predecessor `q` — checked against **`use_b`**, NOT `q`!):
    $$\text{use\_class}(v, \text{use\_b}) = \text{val\_class}[v] \sqcup \bigsqcup_{\substack{L \in \text{loops}(\text{def\_block}(v)) \\ \text{use\_b} \notin L}} \text{loop\_exit\_div}[L]$$
  - A divergent loop-carried counter `v1` is `GroupUniform` per iteration inside $L$, has `loop_exit_div[L] = PerLane`, and therefore has `use_class(v1, exit_block) = PerLane` (fixes Attempt 2's divergent loop-carried counter read after the loop).

### 3.3 Block Convergence (`once_wave`, `once_group`)

For scope $S \in \{\text{WaveUniform}, \text{GroupUniform}\}$, block `b` satisfies **`once[S][b]`** ("every thread in scope $S$ executes `b` together and the exact same number of times") iff:
1. `b` is reachable from block 0 (and no `LaneExit::Indirect` exists);
2. `b ∉ R(d)` for every branch `d` with `branch_div[d] > S`;
3. `loop_uniform[S][L] == true` for every natural loop $L$ containing `b` (including $b = L.\text{header}$).

Define `once_barrier[b] = if group > 64 { once_group[b] } else { once_wave[b] }`.

### 3.4 Control Dependence at Phis with Hash-Consed Value Numbering (GVN)

Before the uniformity fixpoint, run a single forward RPO pass to assign every SSA `Value` a canonical hash-consed `Vn(u32)` in `VnTable`:

```rust
enum VnKey {
    Leaf(Value),                                // unique nominal identity (never merges)
    Const(u32),                                 // exact 32-bit constant materialized in a register
    InlineConst(u8),                            // direct Operand::Const(c) op operand (width/type-sensitive)
    Literal(u32),                               // direct Operand::Literal(x) op operand (width/type-sensitive)
    Null(u8),                                   // direct Operand::Scalar { code: NULL, dwords } op operand
    Op { name: &'static str, out_idx: u8, imm: Option<u16>, mods: u32, fp_epoch: u32, args: Vec<Vn> },
}
```

**Exact equality rule — two expressions get the same `Vn` ONLY when:**
1. **Constants:**
   - Exact 32-bit register materializations (`s_mov_b32`, `s_movk_i32`, `s_mov_b64` per-half with sign-extended `128..=208` / zero-extended `Literal`, or unguarded modifier-free `v_mov_b32`) → `VnKey::Const(bits)`.
   - Direct op operands keep `Operand::Const(128..=208 | 240..=248)` (`VnKey::InlineConst(c)`), `Operand::Literal(x)` (`VnKey::Literal(x)`), and `NULL` (`VnKey::Null(dwords)`) distinct from each other and from register `VnKey::Const`, so 64-bit integer sign-extension (`Const(193)` `-1` vs `Literal(0xFFFF_FFFF)`), f16 (`Const(240..=248)` vs `Literal`), and f64 operands never collide in GVN. `out_idx` tags `Reg::Scc` and scalar vs vector outputs distinctly so `dst == NULL` writes never collide with register results.
2. **Copies:** `s_mov_b32` (non-mask), `s_mov_b64` per-half (non-mask), or unguarded modifier-free `v_mov_b32` (source not `EXEC`/`Const(251..=254)`) → inherits source operand's `Vn`.
3. **Pure deterministic ALU ops:**
   - **SALU:** pure arithmetic/bitwise/shift/BFE/BFM/sext/pack/compare (`s_cmp_*`, `s_cmpk_*`, `s_bitcmp*`), `s_cselect_*`, `s_cmov*`, `s_bitset*`, `s_addk_i32`, `s_mulk_i32`, `s_addc_u32`, `s_subb_u32` — **excluding** `s_getpc_b64`, `s_getreg_b32`, `s_setreg_*`, mask-writing SOPs, and `reads_mask_as_data`.
   - **VALU:** unguarded (`st.guards[b][i].is_none()`), no `dpp`, no `sdwa`, full 32/64-bit overwrite (not `made::partial`, not `v_movrel*`/`v_swaprel`), not cross-lane/lane-indexed (`v_mbcnt*`, `v_readfirstlane*`, `v_readlane*`, `v_writelane*`, `v_permlane*`, `v_interp_*`), not `v_cmpx_*`, not inside a `wave::Section`, and (for FP VALU ops or any VOP with `omod`/`clamp`/`abs`/`neg`, including `v_mov_b32` with output/input modifiers) tagged with the block's FP mode epoch across `s_round_mode`/`s_denorm_mode`/`s_setreg*`. Includes `out_idx` (so low dword, high dword, and `Scc` never collide) and packs `abs`/`neg`/`neg_hi`/`opsel`/`opsel_hi`/`clamp`/`omod` into `mods`; accumulators include `vn(old_vdst)` in `args`. Commutative ops sort their two commutative `args`.
4. **Congruent Phis:** if all non-self arguments of `phi` already have the exact same `Vn` during the RPO pass, `vn[phi.value]` collapses to that `Vn`; otherwise `VnKey::Leaf(phi.value)`.

**NEVER merged (`VnKey::Leaf(v)` unconditionally):**
- `s_getpc_b64` (PC-dependent — fixes Attempt 2's proven in-loop barrier hang!)
- `s_memtime`, `s_memrealtime`, `s_get_waveid_in_workgroup`, `s_getreg_b32`
- **All** `Operand::Const(251..=254)` (`vccz`, `execz`, `scc`, `lds_direct`) — never folded to `VnKey::Const`!
- **All** memory loads, stores, and atomics (`Smem`, `Ds`, `Buffer`, `Image`, `Flat`, `Vintrp`, `Exp`, `Synthetic`)
- **All** cross-lane ops, ballots, `scc_some`, `v_readfirstlane`, `v_readlane`, `v_writelane`, DPP, SDWA, `v_movrel*`, `v_swaprel`, whole-wave sections, and guarded VGPR writes.

**Branch condition VN (`cond_vn(b)`):** for `LaneExit::Branch { when, .. }`:
- If `st.wide.contains(&b)` → `None` (`wave_wide` reduces `waveAnyTrue`/`waveAllTrue` over the active lanes reaching `b`, which differs across divergent arms even for identical per-lane predicates).
- Else if `st.bools.node(when)` is `(Atom::Uniform(v), FALSE, TRUE)` → `Some((vn[v], false))` (and flipped for `(TRUE, FALSE)`).
- Same for `(Atom::Lane(v), FALSE/TRUE)` when `v` is an unguarded pure `v_cmp_*` (only consulted in `Stay` when `branch_div[b] <= scope`, i.e., non-per-lane).
- Otherwise `None` (cannot match across divergent arms).

**Phi transfer rule at block `b`:**
Precompute for each join block `b` its controlling branches `phi_ctrl[b]` (do **not** skip when `b ∈ R(d)`, because a side exit such as `s_endpgm` prevents `b` from post-dominating `d` while both arms still reach `b`):
- If `b` is **not** a loop header: every branch `d` (`taken != not_taken`) whose two successors each reach at least one reachable predecessor of `b` along edges in `R(d) ∪ {d}` without passing through `b` (a direct edge `d -> b` counts `preds[k] == d` for that successor), and whose union covers `> 1` predecessor indices.
- If `b` **is** the header of loop $L$:
  - Entry edges (`preds[k]` not dominated by `b`): same two-successor reachability test in `R(d) ∪ {d}` without passing through `b`, over `d ∉ L` and `entry_idxs` (not skipping `b ∈ R(d)`).
  - Latch edges (`preds[k]` dominated by `b`): if `latches.len() > 1`, same two-successor reachability test inside `L` without passing through `b`, over `d ∈ L` and `latch_idxs`.

For each `phi` in `b` (for mask phis `Atom::Phi(id)`, check `st.phi_masks[id]`):
```
ctrl_div = ⊔ { branch_div[d] | (d, edge_idxs) ∈ phi_ctrl[b],
                                NOT all { vn[phi.args[k]] | k ∈ edge_idxs } are equal }
val_class[phi.value] = (⊔_{a ∈ phi.args} use_class(a, b)) ⊔ ctrl_div
```
*(For mask phis `Atom::Phi(id)`, compare `st.phi_masks[id][k]` `Bool` equality across `edge_idxs`, and join `bool_class(st.phi_masks[id][k], b)`.)*

**Result:** Identical pure expressions in both arms of a divergent `if` share the same `Vn`, so `ctrl_div` does **not** taint the join phi (fixes Attempt 2's `divergent_join_differs` false taint), while temporal divergence (`use_class`) still taints any value escaping a divergent loop even when all edges carry the same `Vn`.

---

## 4. The Fixed Point: Monotonicity, Termination, and Cost

### 4.1 Algorithm

1. **Precompute once:** RPO, `idoms`, reverse-CFG post-dominators (with virtual `EXIT`), `R(d)` bitsets, natural loops + `loops_of[b]`, `phi_ctrl[b]`, pre-extracted `support(Bool) -> Vec<Atom>` cache, and single-pass RPO `VnTable`.
2. **Initialize:**
   - `val_class`: `GroupUniform` for all reachable defined/phi values; hardware classes for `p.inputs` (Section 1.3); `PerLane` for unreachable values.
   - `branch_div`: all `GroupUniform`; `loop_uniform_*`: all `true`; `loop_exit_div`: all `GroupUniform`; `once_*`: all `true` for reachable blocks.
3. **Iterate until `changed == false`:**
   - Recompute `branch_div[d]` from `val_class` (only raising `branch_div[d] = branch_div[d].max(new)`).
   - If any `branch_div` changed: recompute `loop_uniform_wave`, `loop_uniform_group` (via `Stay`), `loop_exit_div`, and `once_wave` / `once_group`.
   - Sweep blocks `b` in RPO:
     - For each `phi` in `b` with `val_class[phi.value] < PerLane`: evaluate phi rule, raise `val_class[phi.value] = old.max(new)`.
     - For each `inst` in `b` that has any write with `val_class[w] < PerLane`: evaluate transfer rule (Section 2), raise `val_class[w] = old.max(new)`.

### 4.2 Soundness, Monotonicity, and Termination

- **Monotonicity:**
  - Every `val_class[v]`, `branch_div[d]`, and `loop_exit_div[L]` can only increase along `GroupUniform < WaveUniform < PerLane`.
  - In `Stay`, switching a branch from uniform to divergent strictly increases its output in `Unset < {Always, Never, When} < UniformOnly < Mixed` (crucially, a uniform branch with identical `(When(c, p), When(c, p))` returns `When(c, p)`, not `UniformOnly`). Therefore `loop_uniform_*[L]` and `once_*[b]` can only flip `true -> false`.
  - Every transfer rule in Section 2 is monotone in `(val_class, !once_wave, !once_group, loop_exit_div)`. In particular, `v_readfirstlane_b32`, `v_readlane_b32`, ballots, `scc_some`, `Shape::Active`, and `ds_read*` only raise their output when an operand class increases or when `once_*` flips `true -> false`.
- **Soundness (optimistic least-divergence / greatest-precision fixed point):** By induction on the earliest dynamic execution step where two threads in scope $S$ diverge in value or branch target, the first divergence must either be an entry input (seeded accurately), a non-deterministic/cross-lane/unmodeled instruction (unconditionally raised above $S$), a guarded/partial/accumulating write (explicitly checked), a divergent join of non-equal VNs (raised by `phi_ctrl`), or a value read after a divergently exited loop (raised by `use_class`). Contradiction.
- **Termination:** At most $2V$ value upgrades total, so at most **$2V + 1$** outer iterations. In practice RPO converges in **2–4 rounds**.
- **Cost:** Precomputation is $O(B \cdot \lceil B/64 \rceil + D \cdot (B + E) + I + P)$. Each round is $O(I + P)$ with $O(1)$ `Vec` lookups and cached `Bool` support atoms (skipping `PerLane` values and skipping `Stay`/`once` recomputation when `branch_div` did not change). Expected wall time on the largest shaders (~500 blocks, ~15k instructions): **< 2 ms**, and it runs **once** per form instead of five separate passes.

---

## 5. How Each Consumer Uses the Lattice

### 5.1 Consumer Mapping

1. **`v_readfirstlane_b32` exchange decision (`crosses_firstlane` + `valu_op`):**
   - At each non-waterfall, non-`own_bits.alike`, non-`made_of`, non-`scalars` `v_readfirstlane_b32`:
     - `u.use_class(src, b) <= WaveUniform`: **no exchange needed** (every lane in both 32-lane halves holds the same value). Keep `dev/fps`'s codegen choice (`int(self, a)` for `by_hash::ALIKE`, `first_lane` → `mine` otherwise) for bit-for-bit byte identity on existing exact shaders, or unify to `int(self, a)` once verified.
     - `u.use_class(src, b) == PerLane`: sets `crosses_firstlane = true` in `Lower::new` (subject to the 32 KiB / `8192`-dword TGSM cap and `lds_ok` safety check so it never overflows TGSM or strands a safe `dev/fps` shader on `WaveSize(64)`). In `valu_op`: if `self.all_lanes(b)` (`once_barrier[b]`), emit `exchange_halves`; if `!self.all_lanes(b)`, call `need(b)` and return `Err("a first-lane read where not every lane runs")` (removing the unsound `return int(self, mine)` shortcut at `lower.rs:10553-10559` — the ray-tracing builder's uniform scalar sums are now proven `WaveUniform` by the fixed point and never hit the `!all_lanes` branch!).
2. **Placing exchange & LDS barriers (`exchange_halves`, `split_lds`, `lds_meetings`, `wave_wide`, `scc_some`, `mask_dword`, `v_readlane_b32`, `active_sum`, `active_f64_sum`, `half_sum`):**
   - Every group barrier requires `u.once_barrier(b)` (`once_group[b]` when `group > 64`, `once_wave[b]` when `group <= 64`).
   - Store `once_barrier` directly in `exchange.2` (`lower.rs:2696`), so `Lower::all_lanes(b)` (`lower.rs:5402-5404`) automatically enforces `once_barrier` at all 8 call sites (`lower.rs:3307/3312, 3410, 3476, 4577/4613, 5347, 5375, 10445, 10553`).
   - Use `once_barrier` for `split_lds` (`within(&once_barrier)` and `lds_meetings`) and delete the unsound fallback `lds_meetings(p, x.st, &all, lane)` at `lower.rs:2663-2668`.
   - `branches_around_of` (`lower.rs:1037-1047`) delegates to `u.branches_around(p, st, needs)`, which returns any `PerLane` branch `d` whose `R(d)` contains `b ∈ needs` OR that causes a loop $L \ni b$ to have `!loop_uniform_wave[L]` (including `d == b`).
   - In `v_readlane_b32` (`lower.rs:10419-10470`), also require `u.use_class(lane, b) <= WaveUniform` before emitting the single-slot LDS exchange (`lower.rs:10453-10466`); if `lane` is `PerLane`, refuse `"a lane read at a per-lane index"`.
3. **PR #72 stripped-skip `gone` guards (replacing `all_group_blocks`):**
   - In `gone_site` (`lower.rs:5506-5615`) and `settle_left` (`lower.rs:5700-5762`), replace both `self.every` (`lower.rs:572, 2924`) and PR #72's `every_group` / `all_group_blocks` with `u.once_barrier(site)`:
     - In `group > 64`, `once_group[site]` allows `gone` barriers behind `GroupUniform` scalar branches and constant-count loops while refusing `gone` barriers behind `WaveUniform` or `PerLane` branches.
     - Keep PR #72's refusals for `group > 64 && ends`, non-64-aligned multi-wave groups, and unsteady meetings.
4. **`Alike` (`emit/alike.rs`), `lane_uniform` (`lower.rs:1087`), `scalar_made` (`lower.rs:1166`), and `Made` (`emit/made.rs`):**
   - **`lane_uniform`**: **Delete and replace** with `Uniformity` (`use_class(x, b) <= WaveUniform`).
   - **`Alike` (`emit/alike.rs`)**: **Replace and delete** after cross-checking the 3 `by_hash::ALIKE` shaders (`crates/larp-shader/src/emit/by_hash/alike.rs:15, 20, 21`). Every capability of `Alike` (`holds`, `together`, `all`→`once`, `branches_around`) is strictly subsumed and made sound by `Uniformity`.
   - **`Made` (`emit/made.rs`)**: **Keep** (orthogonal: proves *active-lane-only* scalar functions under a per-lane EXEC guard, where `Uniformity` must say `PerLane`), and **strengthen** by passing `&Uniformity` into `made::find` and sharing opcode helpers (`operands`, `keeps_dst`).

### 5.2 Exact Functions Changing (with `origin/dev/fps` Line Numbers)

| File | Function / Symbol (`origin/dev/fps` lines) | Change |
|---|---|---|
| `emit/uniform.rs` *(new)* | `Uniformity::analyze`, `use_class`, `bool_class`, `once_wave`, `once_group`, `once_barrier`, `branches_around`, `VnTable`, `keeps_dst` | New shared 3-level analysis module. |
| `emit/mod.rs` | `mod alike;` (`emit/mod.rs:99`) | Add `mod uniform;`; remove `mod alike;` once Step B retires `alike.rs`. |
| `emit/lower.rs` | `Lower` fields `uniform`, `alike`, `every` (`lower.rs:467-473, 572`) | Replace with `uniformity: Option<super::uniform::Uniformity>`. |
| `emit/lower.rs` | `all_lane_blocks` (`lower.rs:728-737`), `lane_regions` / `branch_regions` (`lower.rs:742-850`) | Share post-dom/region core with `uniform.rs` (adding unified virtual `EXIT` + infinite-loop guard); compute consumers switch to `Uniformity`. |
| `emit/lower.rs` | `own_loop_tests` (`lower.rs:859-877`) | **Delete** (subsumed by `Uniformity` `Stay` + `once_*`). |
| `emit/lower.rs` | `branches_around` (`lower.rs:1024-1033`), `branches_around_of` (`lower.rs:1037-1047`) | Delegate to `Uniformity::branches_around`. |
| `emit/lower.rs` | `lane_uniform` (`lower.rs:1087-1134`) | **Delete** (replaced by `Uniformity`). |
| `emit/lower.rs` | `scalar_made` (`lower.rs:1166-1350`) | Take `&Uniformity` (replace manual `tainted` loop at `lower.rs:1183-1206` with `use_class <= WaveUniform` and `once_barrier`). |
| `emit/lower.rs` | `Lower::new` (`lower.rs:2559, 2575-2729, 2785-2798, 2869-2873, 2924`) | Run `Uniformity::analyze` once; wire `crosses_firstlane` (with 32 KiB TGSM & `lds_ok` guards); use `once_barrier` for `split_lds`, `lds_meetings` (delete `lower.rs:2663-2668` fallback), `lds_left_out`, `exchange.2` (`lower.rs:2696`), `made::find`, and `gone`. |
| `emit/lower.rs` | `Lower::all_lanes` (`lower.rs:5402-5404`) | Reads `once_barrier` (guards `lower.rs:3307/3312, 3410, 3476, 4577/4613, 5347, 5375, 10445, 10553`). |
| `emit/lower.rs` | `Lower::gone_site` (`lower.rs:5506-5615`), `Lower::settle_left` (`lower.rs:5700-5762`) | Use `u.once_barrier(site)` + PR #72 multi-wave early-out / alignment / steadiness refusals. |
| `emit/lower.rs` | `Lower::valu_op` — `"v_readlane_b32"` (`lower.rs:10419-10470`) | Reject `PerLane` lane index in exchange mode before single-slot LDS store. |
| `emit/lower.rs` | `Lower::valu_op` — `"v_readfirstlane_b32"` (`lower.rs:10533-10586`) | Query `u.use_class(x, self.cur_ir) <= WaveUniform`; replace `lower.rs:10553-10559` shortcut with `need(b); Err(...)`. |
| `emit/alike.rs` | `Alike`, `find`, `rule` (`alike.rs:47-423`) | **Retire and delete** in Step B after cross-checking the 3 `by_hash::ALIKE` shaders. |
| `emit/made.rs` | `partial` (`made.rs:126-137`), `operands` (`made.rs:142-150`), `find` (`made.rs:316-539`), `alike` (`made.rs:552-609`) | Multi-dword loop in `operands`; share `keeps_dst` (incl. `v_movrel*`/`v_swaprel` and `_d16`) with `uniform.rs`; pass `&Uniformity` into `find` to tighten `made.rs:460` (`u.use_class(x, b) <= WaveUniform`) and `made.rs:506` (`once_barrier`). |

---

## 6. Test Plan

All synthetic tests run with `set_host_max_wave(32)` and validate emitted DXIL via `dxil.dll` (`Validator::validate`).

### 6.1 Synthetic Breaker Tests (PR #69 Reviews 1 & 2, PR #72 Review)

| # | Origin | Synthetic Shader Pattern | Group Size | Expected Uniformity & Lowered Form |
|---|---|---|---|---|
| T1 | #69 Att. 1 | `lds_bytes = 32760` (near 32 KiB) + per-lane `v_readfirstlane_b32 v0` | 128 | `v0 = PerLane`; TGSM budget guard prevents >32 KiB overflow; **no** invalid >32 KiB DXIL (refuses exchange cleanly). |
| T2 | #69 Att. 1 | Multi-wave LDS in divergent block (where `lds_meetings` fails) + per-lane `v_readfirstlane_b32 v0` (no `core_crosses`) | 128 | Does **not** silently emit `WaveSize(64)` on wave32 host; cleanly refused / safe fallback. |
| T3 | #69 Att. 1 | Loop header `H` with exchange (`v_readfirstlane v0` / ballot) + divergent branch inside loop whose taken arm is `s_endpgm` and not-taken arm loops back to `H` | 64 & 128 | `Stay[H] = Mixed`, `once[H] = false`; **zero** `dx.op.barrier` in `H`; `group=64` widens (`widen`) or `lane_pairs`; `group=128` uses `lane_pairs` (no LDS) or refuses. |
| T4 | #69 Att. 1 | Uniform VGPR loop (`v1 = 0; H: v1 += 1; vcc = v_cmp_lt_u32 v1, 8; s_cbranch_vccnz H`) with `exchange_halves` / `ds_read` in `H` | 64 & 128 | `v1 = GroupUniform`, `once_group[H] = true`; stays on **direct exact wave32** form (no regression to `widen`/`lane_pairs`/`WaveSize(64)`). |
| T5 | #69 Att. 1 | Tail-duplicated identical scalar latch behind divergent `if (v0 & 1)` (both arms compute `s1 = s_add_u32 s0, 1; s_cmp_lt_u32 s1, 8; s_cbranch_scc1 H`) + exchange in `H` | 64 & 128 | GVN matches both latch args and both compares; `s0 = GroupUniform`, `once_group[H] = true`; stays **direct exact wave32**. |
| T6 | #69 Att. 1 | (a) `v_add_f16`/`v_cvt_f16_f32`/`v_fma_mixlo_f16`, (b) `buffer_load_short_d16`/`ds_read_u16_d16`/`image_load d16`, (c) `v_fmac_f32`/`v_dot2c_f32_f16`/`v_dot4c_i32_i8`/`v_pk_fmac_f16` writing into `v` holding `v0` (PerLane) with uniform sources, then `v_readfirstlane_b32` | 64 | Target VGPR stays `PerLane` in all cases; `v_readfirstlane_b32` emits `exchange_halves` (exact wave32). |
| T7 | #69 Att. 1 | `Alike`-style shader with ballot / wave reduction / `v_readfirstlane` inside a divergent loop header (`all[H] == true`, `once[H] == false`) | 64 | `once_wave[H] = false`; result is `PerLane` (not `WaveUniform`); **no** barrier in `H`; `widen` or `lane_pairs`. |
| T8 | #69 Att. 2 | Tail-duplicated latch behind divergent `if (v0 & 1)` where both arms do `s_getpc_b64 s[2:3]; s_cmp_eq_u32 s2, K; s_cbranch_scc1 H` at different PCs + exchange in `H` | 64 & 128 | `s_getpc_b64` gets distinct `Leaf` VNs → `Stay[H] = Mixed` → `once[H] = false`; **no** barrier in `H` (hang prevented). |
| T9 | #69 Att. 2 | Divergent `if (v0 & 1)` where both arms reference `Operand::Const(253)` (`scc` from different compares) or `Const(251/252/254)` | 64 | `Const(251..=254)` never folded as equal constants → `PerLane` / `Mixed`; no unsound merge or barrier. |
| T10 | #69 Att. 2 | `v4 = 0` (`GroupUniform`), `v5 = v0` (`PerLane`), `m0 = 0`, `v_movreld_b32 v4, 42` (and variants `v_movrelsd_b32`, `v_movrelsd_2_b32`, `v_swaprel_b32`), then `v_readfirstlane_b32 s0, v5` | 64 | `v5` joins with `old(v5) = PerLane` → stays `PerLane` → `v_readfirstlane_b32` emits `exchange_halves`. (Also test `PerLane` `m0` tainting `v4..vgprs`.) |
| T11 | #69 Att. 2 | `v_cmpx_eq_u32 v0, 0`; `v_mov_b32 v2, 7` (old `v2 = v0`); `s_mov_b64 exec, -1`; `v_readfirstlane_b32 s0, v2` | 64 | `v_cmpx` produces `PerLane` `EXEC` → guarded `v_mov` yields `v2 = PerLane` → `v_readfirstlane_b32` emits `exchange_halves`. |
| T12 | #69 Att. 2 | Divergent loop `v1 = 0; H: v1 += 1; vcc = v_cmp_lt_u32 v1, v0; s_cbranch_vccnz H; E: v_readfirstlane_b32 s0, v1` | 64 | `loop_exit_div = PerLane` → `use_class(v1, E) = PerLane` → `v_readfirstlane_b32` in `E` emits `exchange_halves`. |
| T13 | #69 Att. 2 | `v1 = v_mov_b32 42`; (a) `v_mov_b32_dpp v2, v1 row_shr:1 row_mask:0xf bank_mask:0xf bound_ctrl:1`, (b) `v_mov_b32_dpp v2, v1 quad_perm:[0,0,0,0] row_mask:0x5 bank_mask:0xf`; then `v_readfirstlane_b32 s0, v2` | 64 | `v2 = PerLane` in both (a) and (b) → `v_readfirstlane_b32` emits `exchange_halves`. |
| T14 | #69 Att. 2 | Inside divergent `if (v0 & 1)` (`!once`): `s4 = v_readfirstlane_b32 v0; v3 = v_mov_b32 s4`; after join (`once`): `s5 = v_readfirstlane_b32 v3` | 64 & 128 | First `v_readfirstlane` is in `!once` → `s4 = PerLane` → `v3 = PerLane` → refuses unsound unexchanged first read (triggers `widen`/`lane_pairs`) and in unit test of `Uniformity::analyze`, `use_class(v3, join) == PerLane`. |
| T15 | #69 Att. 2 | Divergent `if (v0 & 1) { v1 = v_add_nc_u32 s0, 1; } else { v2 = v_add_nc_u32 s0, 1; } v3 = phi(v1, v2); s5 = v_readfirstlane_b32 v3` | 64 & 128 | `vn[v1] == vn[v2]` → `v3 = GroupUniform` → **no** `exchange_halves` and **no** `WaveSize(64)`. |
| T16 | #69 Att. 2 | `v_readlane_b32 s_out, v0, s_idx` where `s_idx` is `PerLane` (divergent scalar join) | 64 | `s_out = PerLane`; single-slot LDS exchange refused (`"a lane read at a per-lane index"`), falls back to `lane_pairs` (no LDS) or `Err`. |
| T17 | #72 review | `gone_on = true`, stripped `s_cbranch_execz` before group meeting inside: (a) `s_buffer_load_dword` CBV branch, (b) `tgid.x == 0` branch, (c) constant-count scalar loop `s0 < 4` | 128 | `once_group[site] == true` in all three; stripped-skip form succeeds as **exact wave32** DXIL. |
| T18 | #72 review | `gone_on = true`, stripped `s_cbranch_execz` before group meeting behind branch on: (a) `EXEC`/`VCC`/`scc_some`, (b) exchanged `v_readfirstlane_b32 v0`, (c) exchanged `v_readlane_b32 v0, 0`, (d) ballot `s_bcnt1_i32_b64`, (e) `s_get_waveid_in_workgroup`, (f) `s_memtime` | 128 | `once_group[site] == false` in all six; stripped form refuses `gone` barrier at `site` (`"where not every wave runs"`), safe fallback. |

### 6.2 Byte-Identity & Non-Regression Check Against `origin/dev/fps`

1. **Synthetic golden corpus** (checked in unit tests): translate a suite of exact wave64 compute shaders that already emit exact wave32 on `origin/dev/fps` — covering:
   - uniform scalar/VGPR loops with `exchange_halves` and `ds_read`/`ds_write`,
   - `v_readfirstlane_b32` of a uniform VGPR (no exchange),
   - `v_readfirstlane_b32` of a per-lane VGPR in a `once` block alongside an existing ballot,
   - `split_lds` + `lds_meetings`,
   - `without_early_outs` / `without_skips` with `gone_on` on a `GroupUniform` path,
   - `Alike`-shaped uniform-probe shader,
   - `WaveWideMade` scalar-chain shader.
   Assert **bit-for-bit identical DXIL bytes** (SHA-256 / slice equality) against `origin/dev/fps` baselines (with any intentional delta on broken/unsound shaders explicitly listed and verified as an exactness upgrade).
2. **Corpus diff pass (local before merge, never committed to public repo):** run `translate` on all available compute shaders comparing `origin/dev/fps` vs the branch and verify **zero** regressions into approximate local waves, `WaveSize(64)`, DXIL validation errors, or >32 KiB TGSM.

---

## 7. Merge Plan with PR #72 Rework and Open PRs (#66, #67, #68, #70, #73)

Observed file touchpoints against `origin/dev/fps`:
- **PR #66** (`dev/fix-threaded-retry-wave64`): `emit/mod.rs`, `ir.rs` (`thread_edges`). Orthogonal to uniformity.
- **PR #67** (`dev/fix-wave64-dpp-lanes`): `emit/bitcode.rs`, `emit/by_hash.rs`, `emit/by_hash/rules.rs`, `emit/lower.rs` (`dpp`, `console_lane`, `permlane`, `ds_swizzle`, `active_f64_sum`). Disjoint hunks in `lower.rs`.
- **PR #73** (`dev/fix-lane-pairs-exec`): `emit/bitcode.rs`, `emit/bitcode/pairs.rs`, `emit/lower.rs` (EXEC masks on DPP/permlane/swizzle/writelane/co_ci). Disjoint from uniformity; makes `lane_pairs` exact.
- **PR #68** (`dev/fix-wave64-approx-fallback`): `emit/mod.rs` (promotes `lane_pairs` ahead of approximate fallback), `emit/lower.rs` (`mask_dword`, `sop`), `emit/bitcode/pairs.rs`, `emit/shader.rs`. **Key synergy:** once #73 + #68 land, any no-LDS shader whose unsound barrier or unexchanged `v_readfirstlane` is refused by `Uniformity` automatically upgrades to exact `lane_pairs`.
- **PR #70** (`dev/fix-tiled-shadow-lane-pairs`): `emit/by_hash.rs`, `emit/by_hash/whole.rs`, `emit/mod.rs`, `emit/lower.rs` (helper near line 2088), `lib.rs`. Orthogonal.
- **PR #72** (`dev/fix-stripped-skip-guards`): `ir.rs` (`end_only`, `unskippable`, `without_early_outs`, `without_skips`, `left`), `emit/lower.rs` (`gone_site`, `settle_left`), `emit/stripped_skip_tests.rs`.

### Recommended Merge Order

1. **Wave 1 (independent fixes, can merge immediately without waiting on uniformity):**
   - **PR #66** (`threaded-retry`), **PR #67** (`dpp-lanes`), **PR #73** (`lane-pairs-exec`), then **PR #68** (`approx-fallback`, semantically after #73 so promoted `lane_pairs` honours EXEC), and **PR #70** (`tiled-shadow-lane-pairs`).
2. **Wave 2 — PR #72 rework lands `emit/uniform.rs` FIRST:**
   - **Why PR #72 lands the shared analysis first:** PR #72 is already being reworked to replace `all_group_blocks` with scalar group-uniformity. Landing `emit/uniform.rs` in PR #72 avoids writing throwaway group-uniformity code, lets the full 3-level lattice + GVN + `Stay` + transfer table be reviewed and unit-tested cleanly (T1–T18 unit tests on `Uniformity::analyze`), and limits its runtime surface in PR #72 to `gone_site` / `settle_left` (`STRIPPED_GONE` hashes only) with zero blast radius on `exchange`/`split_lds`/`alike`.
3. **Wave 3 — New PR replacing PR #69 (close #69 rather than patching a 3rd time):**
   - Rebased on `dev/fps` after Wave 1 + PR #72.
   - Wires the remaining consumers in `lower.rs` (`crosses_firstlane`, `once_barrier` for `exchange` / `split_lds` / `lds_meetings`, `v_readfirstlane_b32`, `v_readlane_b32` lane-index check, `branches_around_of`, `scalar_made`), tightens `made.rs`, and deletes `lane_uniform`, `own_loop_tests`, and `alike.rs` (after verifying the 3 `by_hash::ALIKE` shaders).
   - Because #73 + #68 are already merged, any no-LDS shader newly refused by `once_barrier` or `v_readfirstlane_b32` immediately lands on exact `lane_pairs`.

---

## 8. Risks and What Cannot Be Made Exact (Must Be Refused)

### 8.1 Cases That Cannot Be Made Exact in Two-Half Exchange Lowering (Must Be Refused)

1. **Per-lane `v_readfirstlane_b32`, ballot, `scc_some`, `v_readlane_b32`, or wave reduction inside a divergent branch or divergent loop in a multi-wave group (`group > 64`):** `widen` cannot widen branches across multiple console waves (`emit/mod.rs:792`) because different waves would hang any `group_sync`. Must refuse exchange (no-LDS shaders fall through to exact `lane_pairs`; LDS + `group > 64` shaders cannot run as `lane_pairs` today and must be refused).
2. **Wave-wide exchange behind a non-mask divergent scalar branch** (`st.wave_any[d].is_none()`, e.g., `s_cbranch_scc` on a `PerLane` scalar in `group <= 64` or a `WaveUniform` scalar in `group > 64`): `widen` has no lane-mask vote to exchange. Must refuse.
3. **`v_readlane_b32` with a `PerLane` lane index (`group > 32`) in exchange mode:** the single-slot LDS exchange (`lower.rs:10453-10466`) assumes one uniform source lane per console wave; a per-lane index races on the slot. Must refuse (fall through to `lane_pairs` if no LDS).
4. **32 KiB TGSM exhaustion:** when `program_lds + 2 * ceil(group / 64) + 1 + gone_dw + batch_dw > 8192` dwords, exchange slots cannot fit in DXIL's 32 KiB limit. Must refuse.
5. **Programs with `Exit::Indirect` (`s_setpc_b64`):** post-dominators and convergence are undefined; `Uniformity::analyze` returns `None`, refusing exchange/LDS/gone barriers.
6. **Multi-wave (`group > 64`) stripped early-out (`site.ends`) before a group meeting, unsteady meetings, or non-64-aligned multi-wave groups:** a console wave returning early via `Ret` before another wave's `group_sync` deadlocks D3D12. Must refuse (PR #72).
7. **Concurrent UAV / coherent (`glc`) / unbarriered-LDS races:** loads from writable UAVs, `glc` loads, or unbarriered `local` LDS cannot be proven uniform even at uniform addresses; they stay `PerLane` and are refused if they require exchange inside `!once`.

### 8.2 Implementation Risks and Mitigations

1. **Precision regressions on shaders that "accidentally" passed on `dev/fps`:** Removing the unsound `!all_lanes` shortcut (`lower.rs:10553-10559`) and `lds_meetings(..., &all)` fallback (`lower.rs:2663-2668`), and switching `exchange.2` from `all` to `once_barrier`, may catch real shaders that previously ran with latent barrier hangs or half-wave corruption.
   - *Mitigation:* Run the full byte-identity / form comparison against `origin/dev/fps` before merging Wave 3; inspect every single shader whose form changes and confirm whether it is a genuine bug upgrade or a missing pure transfer rule.
2. **Heap-picked descriptors where `used_kind(src)` is `None` (`lower.rs:7951-7954`):** Dynamic `ResourceDescriptorHeap` loads have no `used_kind` entry, and an unproved heap descriptor (or missing `ctx.native`/`ctx.res`) may alias a writable UAV even without `glc`.
   - *Mitigation:* Align `Fields::Smem` with Section 2 (`ro_load(site)` / `smem_load_readonly`): require `ctx.native.is_some() && ctx.res.is_some() && !cache.glc && !touches_memory_uav(site)`; for `s_buffer_load_dword*`, require `used_kind_site(site)` to prove `ResourceType::Srv | ResourceType::Cbv` (unproved heap descriptors conservatively stay `PerLane`); for `s_load_dword*`, allow `CODE`, immutable root parameters (`Table | ResourceHeap | SamplerHeap | Constants | ImmediateSampler`), or `RootType::Descriptor` proven `Srv | Cbv`.
3. **Stale analysis across `emit_forms` retries (`emit/mod.rs:534-761`):** Stripping early-outs/skips or widening branches mutates `p`, `st`, and `st.wide`. `Uniformity::analyze` must run fresh inside `Lower::new` (and `branches_around_of`) for every form, never cached across forms.
4. **FP rounding-mode changes in GVN:** Two identical FP VALU instructions separated by `s_round_mode` / `s_denorm_mode` can differ by 1 ULP. Gate FP VALU GVN on the absence of mode-changing instructions (or include mode epoch in `VnKey`).
5. **Retiring `by_hash::ALIKE` (`emit/by_hash/alike.rs`):** Cross-check the 3 listed hashes against `Uniformity` before deleting `alike.rs` to confirm identical wave32 forms and barrier counts (especially `Shape::Active` reductions and `buffer_load_format_x` on probe descriptors).

---

not checked:
- Rust compilation, `cargo test`, and `dxil.dll` validation (no Rust toolchain on this PC; read-only design pass).
- Real shader corpus regression counts / byte-identity measurements against `origin/dev/fps` (no game files or dumps accessed; clean-room design only).
- Full line-by-line diffs of PRs #66, #67, #68, #70, #73 beyond their diff stats, hunk headers, and PR metadata.
