# Plan-Driven Wave Exchanges (`ExchangePlan`)

Status: design, replaces the exchange-capability model of `uniformity-analysis.md` Sec. 2.1 (`exchange_mode`, `exchange_at`, `wave_wide_at`, `Context::exchange_storage`). Line numbers refer to `dev/uniformity-barrier-gating` at `cd53988`.

## Why

On a 32-lane host a console wave64 runs as two 32-lane halves. Wave-wide results (`v_readfirstlane`, `v_readlane`, ballots read as data, `scc` of a wave-wide test, wave reductions including the 16-bit half sum, wave-wide branches, `ds_read` after LDS writes) are exchanged between the halves through LDS plus a group barrier. A barrier must never sit where only some lanes or waves reach it.

Two approaches failed review twice each:

1. Ad-hoc sites in `uniform.rs` that assumed an exchange.
2. One predicate model meant to mirror lowering. Round 3 found 4 mismatches (`SccWaveTest` without `scc_some`; `WideBranch` without `wave_any`; `WideBranch` at group <= 32; `HalfSum` on group % 64 != 0). Round 4 found 3 more: `DsRead` assumed an exchange for group > 64 when lowering never enters `split_lds`; `Ballot` assumed an exchange for `v_cndmask_b32` / `*_co_ci_*` data operands and `code+1` (`st.highs`) reads where lowering's `reads_mask_as_data` is false; `once_barrier` hardcoded `group > 64` and ignored `p.wave64 == false`.

A predicate that predicts lowering keeps diverging, because lowering's set-up decisions (`console_lanes`, `crosses`, `one_wave`, `reads_mask_as_data`, `split_lds`, wave size, TGSM budget, `lds_ok`, `p.wave64`, `st.highs`) are computed elsewhere. So the analysis must never predict: lowering builds an explicit plan and the analysis reads it.

## 1. Model

Wave geometry, from `p.wave64`, `group` and the host wave size:

- `console_wave = if p.wave64 { 64 } else { 32 }`; `group == 0` means unknown.
- `single_console_wave = group > 0 && group <= console_wave`.
- `once_barrier(b) = if single_console_wave { once_wave(b) } else { once_group(b) }`. A wave32 program with group 64 has two console waves, so it needs `once_group`. Unknown group uses `once_group`.
- `one_host_wave = group > 0 && group <= host_wave`.
- `split_wave = console_wave > host_wave && !one_host_wave`.

Plan entries map a `SiteKey` to a `SiteMode`:

- `SiteMode`: `None` (absent: no wave-wide guarantee), `OneHostWave` (one host wave holds the console wave, no LDS exchange), `HalvesExchange` (the two halves exchange and synchronise through LDS plus a group barrier).
- `SiteKey`:
  - `ReadFirstLane(block, inst)`: `v_readfirstlane_b32`.
  - `ReadLane(block, inst)`: `v_readlane_b32`.
  - `Ballot(Value)`: low dword `lo` of a tracked mask read as data (`mask_dword`).
  - `SccWaveTest(Value)`: mask-SOP `scc` in `st.scc_some`.
  - `WaveReduction(Value)`: whole-wave section output (`Shape::Active` with op != `AddH`, `ActiveF64`).
  - `HalfSum(Value)`: whole-wave 16-bit float sum output (`Shape::Active(Op::AddH)`).
  - `WideBranch(block)`: `st.wide` branch with `st.wave_any[b].is_some()`.
  - `DsReadBlock(block)`: block where `ds_read*` sees barrier-synchronised LDS across the console wave.

Reductions are keyed by output value, not instruction, because one section instruction can write several outputs (`ActiveF64` lo and hi).

Analysis contract:

- `Uniformity::analyze(p, st, group, ctx, plan)` checks only `plan.is_wave_wide(key)` at each transfer rule. It has no per-kind lowering predicates, no storage flag and no source-kind rules.
- Lowering emits `exchange_halves` or `split_lds` barriers only for sites whose mode is `HalvesExchange` (or `plan.split_lds && once_barrier(b)` for local-mode LDS barriers). A needed site that is absent refuses the form (`Err`), so `emit_forms` falls through.

## 2. Types (in `uniform.rs`)

```rust
pub(super) enum SiteKey {
    ReadFirstLane(usize, usize),
    ReadLane(usize, usize),
    Ballot(Value),
    SccWaveTest(Value),
    WaveReduction(Value),
    HalfSum(Value),
    WideBranch(usize),
    DsReadBlock(usize),
}

pub(super) enum SiteMode { None, OneHostWave, HalvesExchange }

pub(super) struct ExchangePlan {
    pub console_wave: u32,       // 64 if p.wave64 else 32
    pub host_wave: u32,          // 32 if host_uses_wave32() else 64
    pub group: u32,
    pub local: bool,
    pub wave_size: Option<u32>,  // final wave size
    pub console_lanes: bool,
    pub split_lds: bool,
    pub exchange_slot: Option<u32>,
    pub halves_slot: Option<u32>,
    pub batch_slots: Option<(u32, u32)>,
    pub gone_slot: Option<u32>,
    pub lds_dwords: u32,
    pub sites: HashMap<SiteKey, SiteMode>, // absent => None
}
```

Helpers: `empty(..)`, `mode(key)`, `is_wave_wide(key)`, `is_halves_exchange(key)`, `single_console_wave()`, `one_host_wave()`, `split_wave()`, `verify_against(&Uniformity) -> Result<(), Why>`.

## 3. Analysis API and transfer rules

`Uniformity::analyze(p, st, group, ctx, plan: &ExchangePlan) -> Option<Self>`; `Context::exchange_storage` is removed. `Uniformity` stores `console_wave` (asserted equal to `plan.console_wave`).

- `v_readfirstlane_b32`: if `c_src <= WaveUniform` then `c_src`; else if `plan.is_wave_wide(ReadFirstLane(b, i))` then `WaveUniform`; else `c_src`.
- `v_readlane_b32`: if `c_lane == PerLane` then `PerLane`; else if `c_src <= WaveUniform` then `c_src.max(c_lane)`; else if `plan.is_wave_wide(ReadLane(b, i))` then `WaveUniform`; else `PerLane`.
- `mask_data_class`: `WaveUniform` if `plan.is_wave_wide(Ballot(lo))` else `PerLane`, then `.max(temporal_div(lo, at))`.
- `Fields::Sop` `scc`: `WaveUniform` if `plan.is_wave_wide(SccWaveTest(w))` else `PerLane`.
- Sections: `Shape::Active(AddH)` reads `HalfSum(w)`; other `Shape::Active` and `ActiveF64` read `WaveReduction(w)`; `Shape::Prefix` stays `PerLane`.
- `branch_div`: clamp to `bool_class(when, d).min(WaveUniform)` only if `plan.is_wave_wide(WideBranch(d))`.
- `ds_read*`: `PerLane` unless `plan.mode(DsReadBlock(b))` is `OneHostWave`, or `HalvesExchange` with `plan.split_lds == true`.

## 4. Plan construction in lowering

One module-level function `resolve_exchange_plan(p, st, io, native, res, has_left, local, approx_local)` returns the plan, the final `Uniformity`, LDS meetings, the left-out LDS info and own-barrier bits. Both `Lower::new` (~2562-2924) and `branches_around_of` (~1066-1104) call it.

| Current site (`cd53988`) | Moves to |
|---|---|
| `lds_dwords` / `own_barriers` (~2564-2571), `wave` / `one_wave` (~2572-2574) | Computed once before the loop; set `console_wave`, `host_wave`, `split_wave`. |
| `reads_mask_as_data` (~2283-2306), `has_scc_some_phi` (~2580-2584), `core_console_lanes` (~2586-2599), `core_crosses` (~2600-2609), `raw_firstlane` (~2610-2620) | One `mask_data_reads(p, st) -> HashSet<Value>` derived from `inst.reads` (via shared `sop_writes_mask` and `valu_mask_operand` helpers), reachable `st.bools` `Atom::Opaque` atoms (via shared `opaque_mask_dwords`), and non-mask phis, plus `scc_phi_reads`. It drives both `core_crosses` and the `Ballot` / `SccWaveTest` candidates. |
| `pre_own_bits` (~2633-2635), `check_lds` (~2649-2666), `per_lane_firstlane` (~2687-2710) | Evaluated each iteration against `u_k`. |
| Ad-hoc retries: `!lds_ok` (~2673-2686), `ds_read_sync` (~2720-2744), `tgsm_fits_split` (~2778-2806) | Deleted; replaced by the loop below, with `split_lds` latched once admitted. |
| Wave32 split / TGSM / slot layout (~2754-2923, `exchange_tgsm_dwords` ~1009-1032) | Computed in `build_plan_step`; refuses with `EXCHANGE_TGSM`, or `need(b)` plus `Err`, at once if TGSM or `!lds_ok` blocks the form. |
| `branches_around_of` (~1066-1104) | Calls `resolve_exchange_plan` (phase-1 result if it errors); duplicated `tgsm_fits` / `exchange_storage` removed. |
| Emit-time `exchange_mode` / `exchange_at` / `wave_wide_at` sites (~3497, 3638, 3714, 4832, 4867, 5620, 5656, 7390-7396, 10761, 10938) and `made.rs` ~532 | Read `self.plan.mode(SiteKey::..)` and fail closed on split waves (`console_wave > host_wave`) whenever a site is absent or exchange storage is missing. `Lower.local` is deleted in favour of `self.plan.local` everywhere. `Lower::inst` uses `self.plan.split_lds && once_barrier(b)`; `DsReadBlock(b)` is inserted only when `!local`. |
| `gone_site` (~5822, 5834), `settle_left` (~6039, 6052, 6067) | Hardcoded 64 replaced by `plan.console_wave`. |

### 4.1 Single source of truth for mask-as-data reads

`mask_data_reads` is the **first-guess seed**, and **lowering-driven learning** is the completeness guarantee:

- `mask_data_reads` walks reachable `inst.reads` (subtracting closed lane-boolean consumers via helpers shared with `Lower::sop` and `Lower::valu`: `sop_writes_mask`, `sop_ignored`, `valu_mask_operand`, `Fields::Sopp`/`Fields::Vintrp`, `Const(251/252/254)`-only regs, and implicit vector `EXEC` guards), non-mask phis, and reachable `st.bools` `Atom::Opaque` atoms (`opaque_mask_dwords`). Keeping it as the seed means normal shaders converge in zero learning retries with byte-identical DXIL, and `own_bits::find` can still query `inst_reads_mask_as_data` per instruction before lowering.
- Correctness does not depend on that seed being exhaustive, because lowering itself rewrites values (e.g. `wave::simulate` folding a whole-wave section `s_mov_b32` + `v_mov_b32` to `Shape::Value(src)`). Whenever `Lower::mask_dword` on a compute (`MaskData::Console`) shader is called for a tracked mask `lo` absent from `collected_mask_reads` (seed ∪ learned), it records `lo`, emits nothing, and aborts the pass with `Stop::LearnMasks`.
- `lower()` merges the learned keys into a monotonically growing `learned` set, discards stale `NEEDS`/phi/left retries from the aborted pass, re-runs `resolve_exchange_plan` seeded with `mask_data_reads ∪ learned` (including transitive `Atom::Opaque` expansion), and re-runs lowering; `take_learned_masks()` passes the same learned set into `branches_around_of` for widening.
- Learned keys go through the exact same admission rules as seeded keys (`st.active || once_wave` for `OneHostWave`, `once_barrier` for `HalvesExchange`, TGSM limits): an inadmissible learned key stays `SiteMode::None` and fails closed with a clean refusal, never a silent half-wave result.
- **Convergence**: each `Stop::LearnMasks` strictly expands `learned` within the finite set of tracked SSA mask values `st.masks`, so the outer loop terminates; it is capped at `MAX_PLAN_ITERS` (32) and refuses cleanly if exceeded.
- In tests, `record_mask_dword_read` and the end-of-`Lower::run` check assert that the **final** successful lowering pass makes no `mask_dword` call for an uncollected key, while `Lowered::mask_learning_retries` counts learning retries.

## 5. Fixed point

1. Phase 1: analyse with `P_0 = ExchangePlan::empty(..)`: no `HalvesExchange` sites, `split_lds = false`.
2. Plan step: lowering computes `P_{k+1}` from `u_k` and `P_k` with its own set-up logic, refusing at once if TGSM or LDS barriers cannot be satisfied. `P_{k+1} = P_k ∪ new_admissible(u_k)`: admitted sites and `split_lds` are latched, never revoked. Candidate sites that lowering commits to emitting (including loop-closing widened branches `WideBranch` or loop-body sites whose own exchange establishes loop convergence) are validated against the post-step fixed point `u_{k+1}` in step 3 (sound by Lemma 3).
3. Phase 2 and later: `u_{k+1} = analyze(.., &P_{k+1})`, then `P_{k+1}.verify_against(&u_{k+1})`: every `HalvesExchange` site has `u.once_barrier(b)` (and `DsReadBlock(HalvesExchange)` requires `plan.split_lds`); `HalfSum` requires `p.wave64 && group > 0 && group % 64 == 0`, plus `u.once_wave(def_b)` for `OneHostWave` (and `u.once_barrier(def_b)` for `HalvesExchange`); `Ballot(OneHostWave)` for a mask outside `st.active` requires `u.once_wave(def_b)`; `ReadLane` lane class <= `WaveUniform`; `WideBranch` is refused when `console_wave > host_wave && one_host_wave()` (native `console_wave <= host_wave` uses `OneHostWave`); `DsReadBlock` requires `u.once_barrier(b)` for both modes. Stop when `P_{k+1} == P_k`; hard cap `MAX_PLAN_ITERS = 32`, else refuse. At convergence, prune any transient `DsReadBlock(b)` latched on an earlier iteration for a block that has neither an `lds_op` nor an emitted `lds_meet` barrier, then run `verify_against(&u)` on the pruned plan.

Order: `P_a ⊑ P_b` iff every site of `P_a` is in `P_b` with a mode other than `None`, and `P_a.split_lds` implies `P_b.split_lds`.

- Lemma 1 (monotone in the plan): if `P_a ⊑ P_b`, analysing with `P_b` gives pointwise lower or equal `val_class`, `branch_div`, `loop_exit_div`, and pointwise greater or equal `once_wave`, `once_group`, `once_barrier`. Each `is_wave_wide` (and `DsReadBlock` `split_lds`) check only lowers a site's output, and every transfer rule is monotone (`uniformity-analysis.md` Sec. 4.2).
- Lemma 2 (no oscillation, no TGSM growth): as `u_k` only gets more uniform, the set of per-lane first-lane reads only shrinks, so `crosses` and extra exchange dwords never grow after `k = 0`. Latching prevents the loop where `split_lds` makes a `ds_read -> v_readfirstlane` chain uniform, which would drop `crosses_firstlane` and turn `split_lds` off again. Keeping an admitted `ReadFirstLane` is sound: the analysis checks `c_src <= WaveUniform` first and lowering skips the exchange when the value is alike.
- Lemma 3 (soundness of fixed-point admission): let `P` be a plan such that `u = analyze(.., &P)` succeeds, `P.verify_against(&u)` is `Ok(())`, and lowering emits the corresponding exchange, wave-wide op, or `split_lds` barrier for every active site in `P` (with console-valid race-free LDS when `DsReadBlock` is active without `split_lds`). Then every uniformity and convergence claim of `u` and every barrier/exchange convergence requirement of `P` holds dynamically on every execution, including self-justifying ("bootstrap") loop sites where `u_0.once_barrier(b)` was `false`. *Proof:* by strong induction on the earliest dynamic step `t` where any claim of `u` could fail. At `t = 0`, all threads start together at entry block `0` of a reducible CFG (`analyze` rejects irreducible CFGs and indirect exits) and entry inputs satisfy `seed_entry_inputs`. Assume every dynamic step `< t` satisfied `u`. At step `t` in block `b` at loop-iteration vector `m`: (1) if `u.once_S(b)` holds (`S ∈ {WaveUniform, GroupUniform}`), every controlling branch `d` with `b ∈ R(d)` ran at `< t` with `u.branch_div[d] <= S`, and every enclosing natural loop `L` had `u.loop_uniform_S[L]` (on `m_L = 0` all threads enter `L`'s header together from its preheader; on `m_L > 0` the stay/exit decision of iteration `m_L - 1` ran at `< t` and by `Stay` soundness kept all threads in scope `S` together), so all threads in scope `S` arrive at `(b, m)` together; (2) for any active `HalvesExchange` site at `t`, `verify_against` requires `u.once_barrier(b)` (scope `WaveUniform` when `single_console_wave`, `GroupUniform` otherwise), so by (1) all threads of the group reach the barrier/exchange together without deadlock, and because lowering emits it (`split_lds` verified for `DsReadBlock`, `c_lane <= WaveUniform` by IH for `ReadLane`, `wave64 && group % 64 == 0` for `HalfSum`), the output satisfies `u` (note that for `group > console_wave`, none of the seven wave-scoped sites yields `GroupUniform`, so only `DsReadBlock` with `split_lds == true` can bootstrap `once_group`); for any active `OneHostWave` site at `t`, `verify_against` enforces `once_wave` for `HalfSum` and `!st.active` `Ballot`, `once_barrier` for `DsReadBlock`, `c_lane <= WaveUniform` for `ReadLane`, and rejects `WideBranch` when `console_wave > host_wave && one_host_wave()`, so the single-wave op is exact; (3) every non-plan instruction, phi, or branch reads values defined at `< t` (with temporal divergence joined across exited loops via `use_class`) and preserves `u` by local transfer soundness. Contradiction.
- Termination: each non-final step strictly grows `P_k.sites` or flips `split_lds` to true, within the finite set of candidate sites, so at most `|U| + 1` steps (1-2 in practice).

## 6. Deleted

- `uniform.rs`: `Context::exchange_storage`, `ExchangeSrc`, `ExchangeKind`, `ExchangeMode`, `Uniformity::{exchange_mode, exchange_at, wave_wide_at, one_host_wave}`, `reads_mask_as_data_local` (~1658-1669), the duplicate mask-as-data SOP branch (~1831-1837).
- `lower.rs`: `reads_mask_as_data` (~2283-2306), the three ad-hoc retry blocks, the duplicated `tgsm_fits` / `exchange_storage` in `branches_around_of`.

## 7. Why each past mismatch cannot recur

| Mismatch | Under the plan |
|---|---|
| `SccWaveTest` without `scc_some` | Only `scc` in `st.scc_some` used by `scc` phis can enter the plan. |
| `WideBranch` without `wave_any` | Only `d` in `st.wide` with `wave_any[d]` set and distinct targets can enter. |
| `WideBranch` at `cw > hw && group <= 32` | `build_plan_step` omits it when `console_wave > host_wave && one_host_wave()`; native `console_wave <= host_wave` uses `OneHostWave`; `wave_wide` reads the plan. |
| `HalfSum` on group % 64 != 0 | Inserted only for `p.wave64 && group > 0 && group % 64 == 0`; `half_sum` reads the plan. |
| `DsRead` for group > 64 without `split_lds` | `DsReadBlock` is inserted only when `plan.split_lds` is on (or `!split_wave`). |
| `Ballot` on `v_cndmask` / `*_co_ci_*` data and `code+1` | One `mask_data_reads` feeds both `core_crosses` and `Ballot(lo)`; `mask_dword` and `mask_data_class` both read the plan. |
| `once_barrier` ignoring `p.wave64 == false` | Uses `console_wave`. |
| `ReadLane(Scalar)` over-conservative | No source-kind rule; lowering decides membership. |

## 8. Byte identity with `dev/fps` 824db8a

- `e8_shadow_lowering_dxil_blake3_matches_dev_fps_824db8a`: no exchanges or LDS; the empty plan changes nothing.
- `exact_wave32_corpus_digests_match_dev_fps_824db8a` (12 digests): `high1a/b/c` stay off the split path (phase 1 proves the values group-uniform); `high1d` refuses with `EXCHANGE_TGSM` and falls through as today; the others keep the LDS slot order (program, exchange, batch, halves, gone), the wave-size condition, one-host-wave skipping the halves slot, and the alike fast path for `v_readfirstlane_b32`.

## 9. Tests

1. Plan and analysis units (`uniform.rs`): the empty plan gives no wave-wide upgrades under `split_wave`; adding one key upgrades only that site; `once_barrier` with `p.wave64 == false` (group 32 once_wave, 64 once_group, 0 once_group); monotonicity over `P_a ⊑ P_b`; `verify_against` rejects inconsistent plans.
2. Parity (`lower.rs`): a test hook records every site where lowering emits an exchange or `split_lds` barrier and asserts it is a `HalvesExchange` site of the plan; rewrite `lowering_matches_exchange_capability_matrix` for plan-vs-analysis and emitted-vs-planned parity across all 8 kinds x group {32, 64, 96, 128, 256} x once_barrier x local x storage x `p.wave64`.
3. One regression per mismatch above, plus: `v_readlane_b32` with a per-lane SGPR source; a multi-iteration chain (`v_readfirstlane` -> branch -> `v_readlane` -> branch -> `v_readlane`, converges in 3 steps); `ds_read -> v_readfirstlane` converging without oscillation. Both digest tests stay green.

## 10. Migration

On #74 (`dev/uniformity-analysis`):
1. This spec.
2. Drive `Uniformity::analyze` from `ExchangePlan`; fix wave32 `once_barrier`.
3. Tests for the plan, monotonicity and wave32 `once_barrier`.

On #75 (`dev/uniformity-barrier-gating`, after merging #74):
4. `mask_data_reads` and the fixed-point plan builder in `lower.rs`.
5. Switch every lowering exchange site and `made.rs` to the plan.
6. Emitted-vs-planned parity checks and the round-4 regressions.

Risks: `mask_data_reads` over-triggering `core_crosses` on `dev/fps` shaders (exclude predicate / carry-in `src[2]` and mask-writing SOPs; check all digests in step 4); tight TGSM at 8191 dwords with `ds_read -> v_readfirstlane` (falls through safely); local mode with `split_lds` (keep `plan.split_lds` separate from `DsReadBlock`, which is omitted under local).
