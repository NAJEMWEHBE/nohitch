# Frame-Time Reduction Plan (Base Rate 24 fps -> 60 fps)

Target: **Base Rate >= 60 fps** (<= 16.67 ms/frame average, 1% low >= 50 fps, zero Freezes).

## 1. Measured Baseline Evidence

### Session A (20-minute gameplay run, DLSS Quality 1712x960 -> 2560x1440)
- Median frame time: **44 ms** (~23 fps Base Rate).
- Legacy log figures: **"CPU preparing" 8.6 ms**, **"waiting on the GPU" 1.4 ms** -> ~30 ms/frame unaccounted for.
- Draw volume: **~5,900 draws/frame** (8,000-13,000 in heavy scenes).
- Earlier `LARP_CARD_TIMES=1` run: GPU busy median **29.9 ms/frame**; compute queue unused (async compute off).
- Thread layout: 8 sub-render recording workers and background pipeline workers; `Mode::Fast` placement pins title threads and layer frame threads to the host's fast-core subset while the remaining cores sit unbound for background work.

### Session B (`dev/fps` `b867c77`, ~6-minute gameplay run, `LARP_CARD_TIMES=1`, 2560x1440 forced, DLSS FG 2x requested)
- **Base Rate**: 24.6 fps average (14 fps min), **43-71 ms** frame times.
- **`cardzones` GPU breakdown**:
  - Graphics queue total: **27.93 ms/frame**, of which **13.26 ms (47.5%) is GAPS between command lists**:
    - **7.40 ms**: `"a submission not yet sent"` (GPU starved waiting on CPU submission).
    - **4.58 ms**: `"sent and not begun"`, including **3.90 ms** `"behind a wait for the copy queue"` and **2.0 ms** after `"uploads into texture objects"`.
  - Compute queue: **0.00 ms** in 0 kinds (async compute disabled).
  - **Real GPU shader/draw execution is only ~14.7 ms/frame** (~68 fps theoretical GPU ceiling at 1712x960 -> 2560x1440 before any GPU shader optimizations).
- **`framewaits` CPU submission breakdown**:
  - Title's `ExecuteCommandLists`: **13.74 ms/frame** inside the layer (8 calls/frame, longest **12.82 ms**).
  - Present: **1.94 ms/frame** (longest **9.53 ms**).
- **`heapfeed` copy traffic**:
  - **~4,200 descriptor/buffer copies/frame** sent through the copy queue in **~8.6 copy lists/frame**, with the graphics queue waiting on a copy-queue fence before running.
- **DLSS Frame Generation (Shown Rate note)**:
  - Repeatedly switched itself off (`"showed one frame a present that long"`, `crates/larp-gpu/src/dlssfg.rs:1735`) and mostly ran at `presented_each=1` while Streamline warned it ignores the `sl.reflex` plugin.

### Core Diagnosis
The Session B data changes the priority order decisively: **the GPU is idle for nearly half of its 27.93 ms active window (13.26 ms of inter-list gaps)** because:
1. Submission preparation is **serialized on the title's submit thread** (`13.74 ms/frame` in `ExecuteCommandLists`, starving the GPU for `7.40 ms/frame`).
2. Graphics submissions are **gated on late-flushed copy-queue fence waits** (`3.90 ms/frame` waiting on ~4,200 `heapfeed` copies in ~8.6 copy lists) plus separate pre-submission graphics submits (`2.0 ms` after `"uploads into texture objects"`).
3. Meanwhile, ~15-25 ms of the 43-71 ms frame occurs outside submission (command-list recording, descriptor binding, barriers, or title-side waits), which this PR's `frametime` module measures end to end when enabled with `LARP_FRAME_TIMELINE=1` or `LARP_CARD_TIMES=1`.

---

## 2. Top 5 Concrete Optimizations (Ranked by Measured Impact)

Each claim below is explicitly labelled **[proven-in-code]** (verified directly in the repository source) or **[guess]** (projected gain or runtime hypothesis awaiting live measurement).

### #1. Eliminate Copy-Queue Fence Stalls & Coalesce `heapfeed` + `object_send` Uploads
- **Bottleneck addressed**: **3.90 ms/frame** GPU bubble (`"sent and not begun, behind a wait for the copy queue"`), **2.0 ms/frame** gap after `"uploads into texture objects"`, plus CPU recording cost of ~4,200 copies across ~8.6 copy lists/frame.
- **Code evidence [proven-in-code]**:
  - `crates/larp-gpu/src/heapfeed.rs:1710-1755` (`heapfeed::send`): queued graphics-heap updates accumulate until `Host::submit` (`crates/larp-gpu/src/host.rs:9194`), then call `Host::copy_send` (`crates/larp-gpu/src/host.rs:6500-6541`). `copy_send` splits overlapping ranges into separate command lists (`copy_runs`), records individual `CopyBufferRegion` commands, and submits each list with its own `self.copy_queue.ExecuteCommandLists`.
  - `crates/larp-gpu/src/host.rs:6552-6580` (`Host::behind_copies`), called right before graphics list execution (`crates/larp-gpu/src/host.rs:9242`): signals `self.copy_fence` on `copy_queue` and immediately inserts `self.queues[queue].Wait(&self.copy_fence, value)` on `queues[GRAPHICS]`. Because `heapfeed::send` only runs immediately before execution inside `Host::submit`, the copy queue gets **zero head start**, forcing a cross-engine GPU fence stall on every graphics submission.
  - `crates/larp-gpu/src/host.rs:6919-6971` (`Host::object_send`): records a separate graphics list `"layer: uploads into texture objects"` and immediately calls `self.queues[GRAPHICS].ExecuteCommandLists` ahead of the main submission instead of batching it into the submission's `lists` array in `send_groups`, adding an extra submission boundary and a measured 2.0 ms gap.
- **Concrete changes**:
  1. **Eager copy-queue kicks**: Flush `heapfeed` copies to `copy_queue` asynchronously when `WriteBack` / `TransientKick` / `Flip` events arrive (or on a small byte/count threshold) instead of waiting until `Host::submit`, giving the DMA engine lead time while recording workers finish.
  2. **Merge small `heapfeed` copies / eliminate cross-queue fence on tiny batches**: Coalesce nearby small ranges (within a 256 B-1 KiB gap) or execute small per-submission copies inline on the graphics queue (a single compute scatter or `CopyBufferRegion` prelude list in the same `ExecuteCommandLists` call as the draw lists) so `queues[GRAPHICS].Wait(&copy_fence)` is skipped whenever no large async DMA transfer is pending.
  3. **Batch `object_send` / `texture_send` into `Host::submit`'s `lists` vector**: Prepend their closed `ID3D12CommandList` handles ahead of the title lists in one `ExecuteCommandLists` call instead of issuing standalone pre-submissions.
- **Expected gain [guess]**: **5-9 ms/frame** wall-time reduction (eliminating most of the 3.90 ms copy-queue stall, the 2.0 ms `object_send` gap, and ~1-3 ms of CPU copy-list recording overhead).
- **Risk**: Medium. Copy ordering against title writes must preserve zero mismatches under `LARP_HEAP_CHECK=1`, and staging arena retirement (`feed.staging.taken`) must remain tied to the executing submission's fence.

---

### #2. Offload & Pipeline `Host::submit` Off the Title's Submit Thread
- **Bottleneck addressed**: **13.74 ms/frame** spent synchronously inside `ExecuteCommandLists` (longest **12.82 ms**) and **7.40 ms/frame** GPU starvation (`"a submission not yet sent"`).
- **Code evidence [proven-in-code]**:
  - `crates/larp-gpu/src/queue.rs:456-699` (`submit_cut`, `release_held`): every title `ExecuteCommandLists` acquires the global `RELEASING` mutex (`crates/larp-gpu/src/queue.rs:79`, held across the entire submission and any settle wait) and runs `Host::execute_late` -> `Host::submit` synchronously on the title's submit thread.
  - `crates/larp-gpu/src/host.rs:8847-9271` (`Host::submit`): acquires the global `self.submitted` mutex (`crates/larp-gpu/src/host.rs:8871`) and executes **all** preparation serially on the caller thread before returning: `plan_card_order`, `late_blocked`/`relay_wait`, `sweep`, `descriptor::make_waiting`, `slotfree::send`, `object_send`, `watch::ask_once` (Windows `GetWriteWatch` syscall), `list.run_deferred(&mut batch)` + `batch.flush()`, `shadow::take_snapshots()`, `pieces_send`, `texture_send`, `small_send`, `heapfeed::send`, `sparse::send`, `card_before`, `send_groups`, and `sent_ranges`.
  - Because `queue::execute` does not return until all of that finishes, the title's submit thread cannot accept the next command-list batch or advance toward `Present`, starving the GPU between submissions (`7.40 ms/frame`).
- **Concrete changes**:
  1. **Dedicated async submission worker thread**: Have `queue::execute` detach the title's closed lists (`list::detach`), push a lightweight submission packet (lists, order, queue kind, fence signals) into a lock-free/bounded SPSC queue, and return to the title immediately. The dedicated submit worker (running on the cores that placement leaves unbound, see #3) performs `watch::ask_once`, `run_deferred`, `take_snapshots`, sends, and `ExecuteCommandLists`.
  2. **Narrow `RELEASING` lock scope**: Release `RELEASING` before waiting on `relay_wait` / `self.submitted` so `watch_values` and `late_helper` never stall the title's submit thread.
  3. **Fast-path `watch::ask_once` & `take_snapshots`**: Skip write-watch scans for buffers already governed by `heapfeed` or `wcheap` and avoid re-hashing unchanged read-only ranges.
- **Expected gain [guess]**: **8-14 ms/frame** wall-time reduction (overlapping the 13.74 ms serial submit cost with title recording/update and cutting the 7.40 ms `"submission not yet sent"` GPU gap toward < 1 ms).
- **Risk**: High. Must strictly preserve FIFO submission order across graphics/compute queues, `ValueWait` / `Held::Signal` ordering, and full drain before `Present` / synchronous `SetEventOnCompletion(null)` waits.

---

### #3. Spread Layer & Overflow Recording Threads onto Unbound Cores + Cut Per-Draw Binding Overhead
- **Bottleneck addressed**: CPU contention on the bound fast-core subset (8 sub-render workers + render/update/submit + layer frame threads competing on the same subset while the remaining cores sit unbound once pipeline warm-up ends) and per-draw translation/descriptor CPU cost across 5,900-13,000 draws/frame.
- **Code evidence [proven-in-code]**:
  - `crates/larp-hle/src/modules/placement.rs:180-200, 248-320` (`Mode::Fast`, the default): pins **every** title thread AND every layer frame thread (`larp-relay`, `larp-land`, `larp-late-wait`, `larp-value-wait`) onto `better()` (the host's fast-core subset), leaving the remaining cores (`allowed & !wanted`, already counted at `placement.rs:276` for background tail compiles) unused by frame work once pipeline pre-warming finishes.
  - `crates/larp-gpu/src/draw.rs:2889-3100` (`State::bind`) and `crates/larp-gpu/src/draw.rs:4788-4900` (`table_lists` / `stage_lists`): every draw/dispatch loops over every pipeline stage, reads four global/list invalidation counters (`moved`, `buffers`, `textures`, `objects`), walks `plan.tables`, builds/copies slot-index lists into scratch memory (`SLOT_TABLES`, `t252`), rebuilds `user_data` constants, and calls `Sent::constants` / `Sent::set`. Even when consecutive draws reuse the exact same pipeline and descriptor tables (common in shadow, G-buffer, and instanced material batches), `bind` still performs the full per-stage walk and counter validation.
- **Concrete changes**:
  1. **Split thread affinity (`LARP_CORES=split` or updated `fast`)**: Keep the title's primary simulation/render threads on the fast-core subset, while letting the layer's service threads (`larp-relay`, `larp-land`, `larp-late-wait`, `larp-value-wait`, and the submit worker from #2) — and optionally overflow sub-render workers — spill onto the cores that placement leaves unbound.
  2. **Per-stage bind dirty-mask in `draw::State`**: Track a dirty bitmask across `set_pipeline`, `set_table`, `set_constants`, `set_view`, `set_heaps`, `after_foreign`, and `stage::moved()`. When a draw binds the same `HostPipeline` and none of its consumed root slots or `stage::moved()` changed since the previous draw on that list, skip `stage_lists` and `user_data` rebuilding completely.
  3. **Inline root constants for small constant tables**: Where a shader reads small immutable constant buffers via `SLOT_TABLES` indirection, verify via our new `descriptors` bucket whether avoiding scratch-buffer table-list copies saves measurable CPU + GPU cache latency.
- **Expected gain [guess]**: **3-6 ms/frame** CPU reduction (especially in 8k-13k draw scenes where `title_record` + `translation` + `descriptors` dominate).
- **Risk**: Low-Medium. On hybrid CPUs, moving the primary simulation/render thread to lower-IPC cores can regress frame time, so only layer service threads and secondary workers should use the cores that placement leaves unbound. Bind-cache dirty tracking must conservatively invalidate on `reset`, `after_foreign`, `host_compute_lost`, and any `stage::moved()` increment.

---

### #4. Re-enable Async Compute on a True `COMPUTE` Queue & Coalesce Enhanced Barriers
- **Bottleneck addressed**: Unused GPU compute engine (**0.00 ms in 0 kinds** in Session B) and redundant pipeline flushes from unbatched Enhanced Barriers.
- **Code evidence [proven-in-code]**:
  - `crates/larp-game/src/subrender.rs:184` and `apps/larp/src/subrender.rs:794`: explicitly patch `g_rdev_async_compute_enabled_q = 0` whenever `LARP_SUBRENDER_WORKERS > 5` (default 8) because the title's inline texture-state tracking record has 12 slots (fitting 1 render + 5 workers x 2 queues = 11, whereas 8 workers x 2 + 1 = 17 > 12). However, `apps/larp/src/subrender.rs:110` and `larp_track_*` (`apps/larp/src/subrender.rs:165-170`) already intercept out-of-range track-slot accesses (`slot >= 5`) into a side table (`TRACK`).
  - `crates/larp-gpu/src/queues.rs:82`: defines `pub(crate) const COMPUTE_TYPE: D3D12_COMMAND_LIST_TYPE = D3D12_COMMAND_LIST_TYPE_DIRECT;` — even when async compute is enabled, compute work runs on a second `DIRECT` queue rather than a true `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue, limiting hardware async compute overlap. Additionally, `crates/larp-gpu/src/queues.rs:137` (`WHY_UNTOLD`) inserts conservative cross-queue fence waits for dynamically indexed textures.
  - `crates/larp-gpu/src/barriers.rs:1251` (`barriers::title_groups`): deduplicates barriers only **within** a single `BarrierX` call (`dedup_barriers`) and immediately invokes `list7.Barrier()`. Adjacent barrier calls (or a layer `Wait::CopyAfter` at `crates/larp-gpu/src/barriers.rs:1102` using `SYNC_COPY -> SYNC_ALL / ACCESS_COMMON`, or `barriers::sync_wait` at `crates/larp-gpu/src/barriers.rs:1323` using `SYNC_ALL/COMMON -> SYNC_ALL/COMMON`) are never deferred/coalesced across consecutive calls before the next draw/dispatch.
- **Concrete changes**:
  1. **Extend `TRACK` slot redirection for async compute (or A/B test 5 workers + async compute vs 8 workers)**: Allow async compute to stay enabled alongside 8 recording threads, and switch `COMPUTE_TYPE` to `D3D12_COMMAND_LIST_TYPE_COMPUTE` (allocating compute-typed host lists and filtering out graphics-only layout transitions on compute lists).
  2. **Defer & coalesce Enhanced Barriers on `HostList`**: Buffer `Global` and `Texture` barriers on `HostList` and flush them in a single `list7.Barrier()` call right before the next draw, dispatch, copy, clear, or list close — merging identical/redundant global barriers and narrowing `Wait::CopyAfter` sync bits where possible.
- **Expected gain [guess]**: **2-5 ms/frame** GPU time reduction once CPU submission starvation (#1 + #2) is removed and GPU execution (~14.7 ms) becomes the primary ceiling.
- **Risk**: Medium-High. True `COMPUTE` queues reject graphics-only resource layouts (`RENDER_TARGET`, `DEPTH_STENCIL_*`, `PIXEL_SHADER_RESOURCE`) and can cause device removal if any graphics transition leaks onto a compute list; barrier coalescing must preserve exact relative order of non-commutative texture layout transitions.

---

### #5. Shader Translation Quality (Fast-Math Flags, Native FP16, Wave64->Wave32 LDS Reduction) & Indirect / Post-Pass Cleanup
- **Bottleneck addressed**: The ~14.7 ms/frame of real GPU shader execution (which needs to drop to ~10-12 ms/frame for a comfortable 60 fps Base Rate with >= 50 fps 1% lows across heavy scenes). Exact slowest shader hashes will be printed on the next run by this PR's `top GPU passes (LARP_CARD_TIMES)` report.
- **Code evidence [proven-in-code]**:
  - **No fast-math flags [proven-in-code]**: `crates/larp-shader/src/emit/bitcode.rs:1007` emits `Op::Bin(op, a, b) => w.record(2, &[rel(*a), rel(*b), *op as u64])` with no LLVM fast-math flags word. Every floating-point add/mul/div across every translated shader is compiled as strict IEEE, preventing host GPU drivers from fusing `fmul + fadd` into hardware FMA or folding algebraic identities — even in shaders that do not require a Precision Guard.
  - **No native 16-bit float type [proven-in-code]**: `crates/larp-shader/src/emit/bitcode.rs:17-27` (`TypeDef`) has no `Half` (`f16`) variant. Console 16-bit float ops (`v_*_f16`, `v_pk_*_f16`, `v_fma_mix*_f16`) widen to `f32`, execute at 32-bit rate, and convert via `dx.op.legacyF16ToF32` / `legacyF32ToF16` (`crates/larp-shader/src/emit/lower.rs:3327, 8453, 10104`), losing 2x packed FP16 ALU throughput and increasing VGPR pressure.
  - **Wave64 emulation via LDS on 32-lane GPUs [proven-in-code]**: `crates/larp-shader/src/emit/lower.rs:339-346, 2567, 6944` lowers console wave64 compute shaders on 32-lane GPUs using two host waves exchanging through LDS + group barriers (`split_lds`), increasing LDS occupancy pressure and barrier latency on every wave op not recognized by `wave_local` (`crates/larp-shader/src/emit/lower.rs:1275`).
  - **ExecuteIndirect clamp overhead [proven-in-code]**: `crates/larp-gpu/src/draw.rs:6404` and `crates/larp-gpu/src/indirect.rs:400` (`bound_split`) dispatch a compute clamp shader + `Wait::ClampAfter` global barrier and invalidate `self.host_pipeline`/`self.host_roots[1]` for split-dispatch indirects; `crates/larp-gpu/src/list.rs:2288-2292` notes indirect `DispatchMeshX` is dropped.
  - **4K swap-chain post passes (separate PR) [proven-in-code]**: `crates/larp-hle/src/modules/lifecycle.rs:114` and `crates/larp-gpu/src/dxgi.rs:292` advertise 3840x2160 as the console target; when post-processing/UI runs at 4K rather than 2560x1440, fill cost increases 2.25x. The separate PR removing 4K swap-chain post passes eliminates this overhead independently (already bypassed in Session B's forced-1440p run).
- **Concrete changes**:
  1. **Use `LARP_CARD_TIMES=1` `top GPU passes` output** from the next test drive to pick the top 5-10 slowest shader hashes first (data-driven targeting).
  2. **Emit DXIL fast-math flags (`nsz`/`arcp`/`contract` or `fast`)** for translated shaders outside the Precision Guard allowlist (keeping strict IEEE on bit-packing / RGB9E5 shaders verified by `tools/shader-audit.mjs`).
  3. **Add native SM 6.2 `TypeDef::Half` lowering** for pure FP16 arithmetic chains and expand `wave_local` / `by_hash` rules on the slowest wave64 compute shaders to eliminate LDS exchange barriers.
  4. **Eliminate unnecessary `bound_split` clamp dispatches** where `indirect::bounded` (`crates/larp-gpu/src/indirect.rs:545`) can prove counts stay <= 65,535.
- **Expected gain [guess]**: **2-4 ms/frame** GPU execution reduction on top of #1-#4 (plus ~2-4 ms when 4K post passes were active, handled by the separate PR).
- **Risk**: Medium. Relaxing float precision without Precision Guards can introduce specular/lighting NaN or color-banding regressions; native FP16 requires checking `D3D12_FEATURE_DATA_D3D12_OPTIONS4::Native16BitShaderOpsSupported` and updating shader cache keys.

---

## 3. Bonus Note for Shown Rate 120 (DLSS Frame Generation)

In Session B, DLSS-G repeatedly fell back to `presented_each=1` and auto-toggled off (`crates/larp-gpu/src/dlssfg.rs:1735`), while Streamline logged that it ignored `sl.reflex`. **[proven-in-code]**: `crates/larp-gpu/src/streamline.rs:50-52, 449` requests `FEATURE_REFLEX` (3), `FEATURE_PCL` (4), and `FEATURE_DLSS_G` (1000), and `crates/larp-gpu/src/dlssfg.rs:1715` requires Streamline Reflex frame markers (`status` bit 2 = `Reflex not seen`) to pace generated frames. Fixing the Streamline `sl.reflex` plugin load/version pairing does not affect **Base Rate** (target 60), but is directly required to unlock **Shown Rate 120** once Base Rate reaches 60.

---

## 4. Projected Path to 60 fps Base Rate (Summary Table)

| Rank | Optimization | Primary Side | Measured Anchor | Expected Gain [guess] | Risk |
|---|---|---|---|---|---|
| 1 | Eager/inlined `heapfeed` + batch `object_send` (cut copy-queue waits) | GPU bubble + CPU | 3.90 ms copy wait + 2.0 ms `object_send` gap + 4,200 copies/f | 5-9 ms | Medium |
| 2 | Async submit worker thread (offload `Host::submit` off submit thread) | CPU + GPU starvation | 13.74 ms `ExecuteCommandLists` + 7.40 ms `"not yet sent"` | 8-14 ms | High |
| 3 | Spill layer/overflow threads to unbound cores + `State::bind` dirty cache | CPU recording | 5.9k-13k draws/f; placement leaves cores unbound | 3-6 ms | Low-Medium |
| 4 | Re-enable async compute (`COMPUTE` queue) + coalesce Enhanced Barriers | GPU overlap + barriers | 0.00 ms compute queue; unbatched `BarrierX` / `CopyAfter` | 2-5 ms | Medium-High |
| 5 | Shader DXIL fast-math, native FP16, wave64 LDS reduction (guided by `top GPU passes`) | GPU shader time | ~14.7 ms real GPU shader work | 2-4 ms | Medium |

*(Combined gains overlap partially as CPU and GPU pipelines rebalance; cutting the 13.26 ms GPU bubble + 13.74 ms serial submit stall alone is projected **[guess]** to move Base Rate from ~24 fps into the 45-60+ fps band, with #3-#5 closing the remaining gap to a locked 60 fps Base Rate and >= 50 fps 1% lows.)*
