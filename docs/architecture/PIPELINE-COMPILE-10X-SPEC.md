# NoHitch v1.2.0 — 10× Faster Pipeline Compilation Specification

Status: Approved (locked via `$grill-with-docs` Rounds 1–2, 2026-12-11)
ADRs: [0004-smart-prewarm-and-played-set.md](../adr/0004-smart-prewarm-and-played-set.md), [0005-pipeline-pack-storage.md](../adr/0005-pipeline-pack-storage.md)
Glossary: [GLOSSARY.md](../../GLOSSARY.md)

## Problem Statement

Users launching a console title through NoHitch face a slow **Pipeline Compilation** progress bar (`Compiling pipelines X / 60623` at the menu, followed by another ~23,500 mesh pipelines at world load). Even on warm restarts with an existing cache, the startup gate still takes tens of seconds because workers perform full shader decode, root signature creation, bytecode cloning, and tens of thousands of individual file checks before skipping already-cached pipelines. On cold starts, compiling all ~60,623–84,000+ permutations up front blocks play even though a typical session draws only ~1,000–3,000 pipelines, while a single file-per-pipeline writer thread stalls the worker pool under Windows NTFS and antivirus overhead, and a rigid 1 GiB-per-slot **Commit Budget** starves CPU concurrency.

## Solution

Deliver a **10×–30× faster warm start** and **10×+ faster cold time-to-playable** across NVIDIA RTX, AMD Radeon, and Intel Arc (16 GB and 32 GB+ RAM) by combining:

1. **Smart Pre-warm + Played Set (Default):** Hold the menu and world load only for pipelines in the **Played Set** (both graphics and compute — seeded on run #1 by a clean-room early-pipeline hash list of ~1,970 common pipelines, then expanded automatically from real draws and dispatches) plus exact quad-mask variants actually recorded in `quad-pipelines.txt` (avoiding target-set fan-out into thousands of uncached clones). Move all unplayed permutations — with unplayed compute pipelines sorted ahead of unplayed graphics — to a gentle Background Tail that compiles with up to 2 lowest-priority workers during active rendered frames, pauses immediately on frame-pacing spikes, in-progress stalls, active pipeline waits, or tight **Commit Budget**, and ramps to full normal-priority speed during the startup menu hold, world-load phase build, pre-first-frame startup, and occluded/minimized windows (animated pause menus that present frames at full rate remain in the gentle 2-worker tier). Rare first-draw misses wait briefly with watchdog feeding so hair, sky, and lighting never corrupt.
2. **Hardware-Keyed Append-Only Pipeline Packs:** Replace 60,000–95,000 tiny individual blob files with append-only shard files paired with an in-memory key index and companion `.idx` index, keyed by a compact hardware/driver fingerprint. Checksums run on worker threads before enqueueing, incomplete crash tails truncate cleanly, legacy `blobs/` files remain readable as a fallback, and stale driver packs trim automatically under the cache cap.
3. **Zero-Work Warm Skip & Engine Fast Path:** Check the in-memory pack warm index *before* acquiring a **Commit Budget** slot, decoding shaders, or creating D3D12 root signatures. Add a shared root-signature cache, parallel shader pre-translation outside the compile gate, single-pass GFX10 store analysis, single zlib decompression, zero-copy streaming shader cache keys, precomputed MD5 digest tables, cached negative `.interface` replacement lookups, shader-grouped batch scheduling, `THREAD_PRIORITY_NORMAL` during bulk menu/load holds, and gated completion wakeups.
4. **Adaptive Commit Budget & Control Deck Wiring:** Tune compile concurrency to 512 MiB per slot above a user-configurable **Commit Reserve (GB)** (cached on a 100 ms interval instead of per-pipeline OS queries) so 16 GB PCs stay OOM-safe while 32 GB+ PCs use their full worker pool. Wire **Smart Pre-warm** (Auto-Detect default), **Full Pre-warm**, **On-Demand**, and **Commit Reserve (GB)** cleanly across the **Control Deck**, Rust launcher, shared parity fixtures, Auto-Detect, and CLI tools.

## User Stories

1. As a player launching a title for the very first time, I want **Smart Pre-warm** to compile only the early **Played Set** (and previously drawn quad-mask variants) before unlocking the menu, while unplayed compute pipelines compile first in the background tail, so that I reach gameplay 10×+ faster instead of waiting through 60,623 unused permutations.
2. As a player pressing Start on a cold run, I want the world-load hold to also gate only on the **Played Set** (graphics and compute) and drawn quad-mask variants, so that loading into the world does not freeze for minutes compiling ~23,500 unused mesh permutations.
3. As a player returning for a second session, I want the **Runtime** to remember every pipeline I actually drew in my **Played Set**, so that future launches automatically pre-warm everything my session uses.
4. As a player restarting with a warm cache, I want already-cached graphics and mesh pipelines to be skipped in milliseconds via an in-memory **Pipeline Pack** index without decoding shaders or building D3D12 root signatures, so that warm startup finishes in ~1–2 seconds.
5. As a player actively driving or playing, I want the Background Tail to throttle to 1–2 low-priority workers and pause automatically when frametime spikes or **Commit Budget** tightens, so that background **Pipeline Compilation** never hurts my 1% or 0.1% lows.
6. As a player sitting on the startup menu hold, world-load phase build, or with the window minimized/occluded, I want compile workers to ramp to full normal-priority speed automatically once essential pipelines drain, so that non-gameplay time fills my cache fast.
7. As a player hitting a rare uncached pipeline for the first time in gameplay, I want the **Runtime** to wait briefly with watchdog feeding rather than dropping the draw, so that hair, sky, and lighting caches never break.
8. As a player who prefers zero first-time-ever in-game hitches over fast initial boot, I want to pick **Full Pre-warm** in the **Control Deck**, so that the **Runtime** compiles every listed pipeline before unlocking the menu.
9. As a player testing or troubleshooting quickly, I want to pick **On-Demand** in the **Control Deck**, so that the menu unlocks immediately with zero pre-warm hold.
10. As a Windows user with Windows Defender active, I want compiled blobs stored in append-only **Pipeline Pack** shards instead of 60,000–95,000 individual files, so that NTFS metadata and antivirus scans never stall compilation.
11. As a player whose PC crashes or closes unexpectedly mid-compile, I want every completed record already written to the **Pipeline Pack** to survive intact and any torn trailing record to be ignored safely on next boot, so that compilation progress is never lost.
12. As a player upgrading from NoHitch v1.1.0 with an existing legacy blob cache, I want the **Runtime** to keep reading legacy blob files seamlessly while writing new blobs into **Pipeline Packs**, so that I am not forced through a cold recompile on upgrade.
13. As a player who updates my GPU driver (NVIDIA, AMD, or Intel), I want **Pipeline Packs** separated by a hardware/driver fingerprint with automatic old-pack pruning under the cache cap, so that driver updates start cleanly without disk bloat.
14. As a player on a 16 GB RAM PC, I want the **Commit Budget** to enforce my **Commit Reserve (GB)** strictly so parallel **Pipeline Compilation** never triggers pagefile exhaustion or OS out-of-memory crashes.
15. As a player on a 32 GB+ RAM PC, I want the **Commit Budget** to allow 1 compile slot per 512 MiB of free headroom above reserve (instead of demanding 1 GiB per slot) and never consume slots for warm-start skips, so that my CPU cores actually stay saturated during cold compilation.
16. As a player on any GPU vendor (NVIDIA, AMD, Intel), I want translated shaders pre-translated in parallel before **Pipeline Compilation** and pipelines grouped by shared shaders, so that workers never starve waiting on each other and GPU driver lock contention is minimized.
17. As a player using the **Control Deck**, I want **Auto-Detect** to recommend **Smart Pre-warm** and a RAM-appropriate **Commit Reserve (GB)** as real, wired settings (no longer labelled *Not wired yet*), so that my launch preview and Runtime behavior match 100%.

## Implementation Decisions

### 1. Environment Variable & Launch Contract
- **`LARP_PREWARM_MODE`**: `"smart"` (default when unset or unrecognized), `"full"`, or `"on_demand"`.
- **`LARP_COMMIT_RESERVE_GB`**: whole integer `1..=32` (default `2` GiB when unset in Runtime; Control Deck Auto-Detect recommends `6` GiB for `<= 16 GB` RAM and `4` GiB for `> 16 GB` RAM).
- **`LARP_PIPELINE_CACHE_CAP_GB`**: optional whole integer `1..=64` (default `10` GiB) controlling automatic pruning of stale hardware/driver **Pipeline Pack** folders.
- Both Control Deck TypeScript planning and Tauri Rust launch environment building enforce identical clamping, defaulting, unsetting, and warning strings verified against the shared launch-env parity fixture.

### 2. Hardware-Keyed Append-Only Pipeline Packs & Warm Index
- Replace file-per-PSO storage with sharded append-only **Pipeline Pack** files (256 MiB max shard size) under a hardware/driver fingerprint folder (derived from DXGI adapter vendor/device/revision + driver version on Windows, or existing host key under vkd3d-proton, or dedicated PIX folder during capture).
- Each pack record carries a fixed 64-byte header (magic, version, flags, 16-byte binary key, payload length, worker-computed 64-bit integrity checksum), the raw driver blob payload, and an 8-byte trailer magic. Any incomplete trailing record is detected and truncated safely on open.
- Each shard maintains a companion append-only `.idx` file (compact fixed-size entries: 16-byte key, 8-byte offset, 8-byte length) so startup index loading reads sequentially in milliseconds; if `.idx` is missing or shorter than the shard, it rebuilds automatically from shard headers.
- A lightweight **warm index** maps `(pending_key, build_stamp) -> blob_present` in memory and persists append-only beside the pack shards. The `build_stamp` hashes the shader translator build identity together with all loaded **Shader Replacement** digests, guaranteeing zero stale hits if either the translator or any replacement changes.
- Integrity checksums are calculated on compile worker threads before enqueueing to the buffered pack writer. Manifest saving (`created` and **Played Set**) runs on its own background flusher thread so manifest saves never stall blob writes.
- Legacy individual blob files remain readable as a fallback on pack miss; newly compiled blobs always write to the active **Pipeline Pack**.
- Stale hardware/driver pack folders are pruned oldest-first when total pack storage exceeds the configured cache cap, never touching the active hardware/driver folder.

### 3. Smart Pre-warm, Played Set & Background Tail Scheduler
- Expose the clean-room 1,970-key early-pipeline hash list from the game metadata crate as a static seed slice.
- Maintain a **Played Set** persisted as newline-delimited pipeline keys beside the pack folder. On first run (no saved **Played Set**), seed it from the clean-room early list. Every real draw or dispatch records its key into the **Played Set** lock-free/low-contention and marks it dirty for periodic and exit flush.
- Extend the pipeline queue into three explicit priority tiers:
  1. **Requested** (live draw/dispatch miss — highest priority, immediate execution with wait-on-miss correctness).
  2. **Essential** (in `smart` mode: graphics/mesh and compute pipelines in the **Played Set**, plus exact quad-mask variants recorded in `quad-pipelines.txt`; in `full` mode: every listed and created pipeline including target-set quad-mask variants; in `on_demand` mode: none).
  3. **Tail** (in `smart` mode: unplayed compute pipelines sorted first, followed by unplayed graphics/mesh permutations; never blocks menu hold, world-load hold, or the `"Compiling pipelines X / Y"` startup counter).
- Menu hold (`holding_input`) and world-load hold (`wait_until_all_made`) wait exclusively on the **Essential** counter (`essential_waiting == 0`) in `smart` mode, on all queued pipelines in `full` mode, and return immediately in `on_demand` mode.
- Bulk queued batches are grouped by `(primary_shader_hash, secondary_shader_hash)` before dispatch to minimize GPU driver compiler backend lock contention, with Background Tail placing unplayed compute ahead of unplayed graphics.
- Worker thread priority elevates to `NORMAL` during bulk menu/load holds (`bulk_building() == true`), drops to `BELOW_NORMAL` for normal runtime work, and throttles Background Tail pops during active gameplay to at most 2 concurrent workers while pausing tail pops automatically whenever recent frametime exceeds frame-pacing headroom or **Commit Budget** headroom is tight.
- Gate completion condvar wakeups on active waiters (`DONE_WAITERS > 0` in `notify_done()`) to eliminate per-pipeline thundering herds.

### 4. Adaptive Commit Budget & Zero-Work Warm Skip
- Check `warm_has_key(pending_key, build_stamp)` *before* allocating/queueing listed or newly created graphics/mesh pipelines, and again before acquiring a **Commit Budget** slot, translating/decoding shaders, or constructing D3D12 root signatures. A hit skips the unasked graphics/mesh pipeline immediately with zero queue churn, zero D3D12 API calls, and zero NTFS stat calls.
- Pre-translate unique shaders outside the **Commit Budget** compile gate so multiple workers targeting pipelines with shared shaders never hold scarce GPU compile slots while waiting on shader translation.
- Update the **Commit Budget** concurrency formula to 1 compile slot per **512 MiB** of available Windows commit headroom above `LARP_COMMIT_RESERVE_GB` (clamped to `[1, max_workers]`), and cache OS memory status queries with a 100 ms TTL atomic snapshot.

### 5. Shader Translation & Root-Signature Fast Path
- Add a thread-safe canonical **Root Signature Cache** keyed by BLAKE3 of `(is_compute, root_parameters, static_samplers)` returning cached `(ID3D12RootSignature, Arc<[u8]>)`, eliminating redundant D3D12 root signature serialization and creation across 60,000+ pipelines.
- Merge the three separate GFX10 instruction decode passes (`stores`, `stores_by_address`, `stores_images`) into a single decode pass.
- Eliminate redundant `Container::parse` and zlib `native_programs` calls by reusing parsed native programs per shader, and cache the structure-builder check on the interned shader object.
- Stream cache key parts directly into the BLAKE3 hasher instead of heap-allocating and copying the entire shader container.
- Replace the per-block trigonometric `f64::sin()` MD5 constant loop and heap allocation in DXBC container signing with a compile-time constant table and stack array.
- Replace the linear mutex-guarded scan of replacement heap structures with a hash set, and cache negative translation results for `.interface` replacement shaders so untranslatable shaders do not re-fail on every launch.

### 6. Control Deck, Auto-Detect & CLI Integration
- Replace the unwired `shader-prewarm` options in the Control Deck settings catalog with three wired options: **Smart Pre-warm**, **Full Pre-warm**, and **On-Demand**.
- Move `commitReserveGb` from unwired to wired profile fields and make it editable in the Control Deck alongside `compileWorkersCap`.
- Update Auto-Detect (`autoTuneCore` + `autoDetect` + `setupSheet` + `settingOrigins` + `deckChoices`) to recommend **Smart Pre-warm** and the RAM-matched **Commit Reserve (GB)** as wired launch settings with plain-English reasons, and keep CLI profiles in schema parity.

## Testing Decisions

- **Behavior-first TDD:** Every new module and contract change starts with failing tests asserting externally observable behavior (never brittle internal state).
- **Test seams:**
  - **Pipeline Pack & Warm Index (`larp-gpu` unit tests):** Round-trip write/read across shard rotation, torn-tail crash recovery, `.idx` rebuild when missing/truncated, legacy `blobs/` fallback hit, checksum corruption rejection, hardware/driver folder isolation + cache-cap pruning, warm-index invalidation on `build_stamp` change, and micro-benchmark proving 60k warm-index lookups complete in milliseconds.
  - **Smart Pre-warm, Played Set & Commit Budget (`larp-gpu` + `larp-game` unit tests):** `LARP_PREWARM_MODE` parsing (`smart`, `full`, `on_demand`, invalid fallback), `LARP_COMMIT_RESERVE_GB` parsing & clamping, 512 MiB/slot `effective_compile_slots` boundary tests (16 GB tight vs 32 GB roomy), Played Set seeding from the 1,970-key early list + recording + persistence round-trip, 3-tier queue priority (`Requested > Essential > Tail`), menu/world-load gate releasing as soon as `Essential` drains while `Tail` remains, Background Tail throttling & pause on frame spike, and shader-group batch ordering.
  - **Root Signature Cache & Shader Fast Path (`larp-gpu`, `larp-pipeline`, `larp-shader` unit tests):** Canonical root-signature key deduplication & collision resistance, single-pass GFX10 store analysis parity against the original 3-pass behavior, streaming `CacheKey` byte-for-byte parity with prior keys, precomputed MD5 table bit-for-bit parity with signed DXBC containers, and cached `.interface` replacement lookup avoiding repeated failed translations.
  - **Control Deck & CLI Parity (Vitest + Tauri Rust `cargo test` + Node `verify-all.mjs`):** Shared `launch-env-cases.json` parity covering `LARP_PREWARM_MODE` and `LARP_COMMIT_RESERVE_GB`, Auto-Detect setup sheet ticks & reasons, `deckChoices` persistence & clamping, and `profile-cli` schema parity.
- **Verification gates:** `cargo test --workspace --all-features`, Control Deck `npm test` + `tsc` + `cargo test` + `cargo clippy`, `node tools/verify-all.mjs`, `node tools/privacy-check.mjs`, and opposite-family cold review via `proof-reviewer` before calling the feature ready.

## Out of Scope

- Bundling or distributing precompiled vendor-specific GPU driver binaries (NVIDIA/AMD/Intel binary PSOs are hardware- and driver-version-locked).
- Dropping draws on first-use pipeline misses (proven to corrupt persistent hair/sky/lighting state).
- Shipping a separate one-click offline "Pre-compile Now" UI button in the Control Deck (deferred past v1.2.0).
- Pushing or releasing v1.2.0 to GitHub without owner confirmation.

## Further Notes

- Feature branch `feat/pipeline-compile-10x` is cleanly stacked on `origin/main` (v1.1.0 + NoHitch icon) inside an isolated worktree so v1.1.0 remains completely untouched.
- Any real-hardware cold/warm timing numbers must come from measured runs and never be fabricated; unmeasured real-title GPU driver timings will be explicitly marked as not measured until tested with a real title.
