# 0008. Measure-First FPS Profiling and Optimization Workflow

Performance work on NoHitch targets two distinct walls—first CPU frame-preparation starvation, then GPU pass cost—and guessing between them wastes engineering cycles and risks regressions. Every FPS optimization on `dev/fps` therefore follows a Measure-First workflow: attribute 100% of frame wall time with `LARP_FRAME_TIMELINE=1` and ETW CPU sampling (`wpr`/`xperf` with PDB line symbols) before writing code, benchmark one variable at a time through `tools/fps-ab-launch.ps1`, compare gameplay-only samples (`--min-draws 1000`) with `tools/parse-fps-log.mjs` and `tools/parse-xperf.mjs`, preserve visual parity at DLSS Quality before considering lower render scales, and pass independent cross-model review before merging.

## Context

Early performance investigations on complex titles showed two recurring traps:

1. **The Two-Wall Order.** While the runtime reports near-zero GPU wait (`0.0 ms on the GPU`), the GPU is starved by CPU-side recording, translation, descriptor staging, barrier tracking, or unattributed wall-clock gaps. Tuning GPU passes or lowering render resolution cannot raise frame rate until Wall 1 (CPU starvation) is cleared and Wall 2 (GPU busy time) becomes the active limiter.
2. **Confounded measurements.** Comparing runs with different scenes, menu frames mixed into gameplay averages, inherited shell environment variables, or multiple experimental toggles flipped together hides whether a change actually helped or stayed within run-to-run variance.

## Considered Options

- **Ad-hoc micro-optimizations based on intuition:** Fast to start, but repeatedly targets functions that represent under 1% of frame wall time while missing the real bottleneck sitting in unattributed gaps or lock contention.
- **Bundled multi-flag performance patches:** Tempting when several ideas look promising together, but makes regressions impossible to isolate and leaves unmeasured toggles entangled in the default path.
- **Lowering upscaler render scale immediately to chase headline FPS:** Hides CPU starvation when GPU wait is already near zero, and degrades image quality before the translation layer is even healthy at DLSS Quality.
- **Measure-First Two-Wall workflow with single-variable A/B tooling and cross-model review (Chosen):** Forces every change to start from attributed wall-time and symbol-level ETW data, isolates each variable cleanly with a default-off rollback path, keeps visual parity at DLSS Quality as the acceptance bar, and blocks unsafe or unmeasured changes before merge.

## Decision

1. **Respect the Two-Wall order.** Check median GPU wait and unattributed frame time first (`tools/parse-fps-log.mjs`). While GPU wait stays near `0 ms`, work strictly on Wall 1 (CPU recording, translation, descriptors, barriers, submission, and lock contention). Move to Wall 2 (GPU pass cost, `LARP_CARD_TIMES=1`, and render-scale trade-offs) only after CPU starvation is cleared.
2. **Attribute 100% of frame time before coding.** Every optimization PR starts from two artifacts captured on the same gameplay route:
   - Runtime stderr logs with `LARP_FRAME_TIMELINE=1`, parsed with `tools/parse-fps-log.mjs` to separate gameplay windows (`--min-draws 1000`) from menus and report median ms/frame, FPS, preparing, GPU wait, unattributed time, `us/draw`, timeline buckets, DLSS-FG shown FPS, and longest present gap.
   - ETW CPU profiles (`wpr`/`xperf -a profile -detail` or `wpaexporter` CSV) resolved with PDB line symbols, ranked with `tools/parse-xperf.mjs` to pinpoint exact functions and modules in `nohitch-runtime.exe` and host D3D12 drivers.
3. **Single-variable A/B execution.** Every new optimization ships behind an explicit environment toggle (defaulting to the safe baseline path until proven in live play-testing). Benchmarks launch through `tools/fps-ab-launch.ps1`, which enforces wildcard `LARP_*` clean-room isolation: it snapshots every inherited `Env:LARP_*` variable from the caller into `meta.json` (`inheritedLarpEnv`), strips every inherited `LARP_*` variable via `Remove-Item` except the explicit runtime asset-path preserve list (`LARP_MNK_BINDINGS`, `LARP_STREAMLINE_DIR`, `LARP_DLSS_PATH`, `LARP_FSR_PATH`), sets only `LARP_FRAME_TIMELINE=1` plus explicit `-Resolution`/`-FrameRate` (when provided) and the single named `-Variant` toggle (`card-times`, `async-submit`, `bind-cache`, `heap-inline`, `subrender-5`, `cores-shared`, or `lockfree-views`)—or, when `-Variant custom` is used, applies all keys passed via `-CustomEnv` without single-variable enforcement—and on exit removes every `LARP_*` variable added during the run while restoring every snapshotted caller variable cleanly. Use `tools/parse-fps-log.mjs --compare <baseline.log> <candidate.log>` and treat deltas within the noise floor (default `+/-3%`) as `WITHIN_NOISE`, not wins.
4. **Visual parity at DLSS Quality before stepping down render scale.** Never lower render scale below DLSS Quality or disable rendering features to compensate for CPU-side overhead. Verify visual parity at DLSS Quality first; only evaluate lower render scales once GPU time is proven to be the bottleneck and image quality remains clean.
5. **Cross-model review discipline.** Before merging any FPS optimization PR into `dev/fps`, run an independent review verifying barrier/lifetime correctness, strict default-path rollback guarantees, clean-room and privacy hygiene (`tools/privacy-check.mjs` and `tools/release-audit.mjs`), and real before/after measurement tables rather than projected gains.

## Consequences

- Every performance claim in PR descriptions and commit notes is backed by reproducible `parse-fps-log.mjs` and `parse-xperf.mjs` tables from single-variable A/B runs on gameplay draws.
- Experimental FPS paths remain safe to test and roll back one toggle at a time without contaminating other measurements or breaking the default runtime path.
- Profiling scripts and tests stay portable, free of personal machine names, user paths, or hardware inventories, and run cleanly under Node's built-in test runner, Windows PowerShell 5.1, and PowerShell 7+.
