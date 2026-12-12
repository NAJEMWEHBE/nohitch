# Changelog

All notable changes to NoHitch are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Removed

- Material copied from the title, against the clean-room rule in CONTRIBUTING.md and REVIEW.md rule 5: the title's own instruction words in the replaced-code table (each rule now holds only the words it changes; the water-surface vertex rule, which reorders the title's instructions, is gone), and 73 replacement shaders that were translations or decompiles of the title's programs (with their `.views`, `.interface` and shared include). 68 of the removed programs now run as the translator gives them; 5 compute programs that the translator cannot handle (they shipped an `.interface` for that reason) are skipped until they are rewritten by hand, so the ray-traced shadow passes they drew are missing for now.
- 5 more hand-written replacement shaders whose own notes said a decompile of the title's program was read as a cross-check, or that were made from such a file: a density read-back pass of the volumetrics, the scalarized decal-tile reduction, and three water volumetrics passes (over the half-size image, seen from under the surface, and volume portals only). That left 7 hand-written replacement shaders, removed in turn (next entry). All 5 programs translate, so they now run as the translator gives them; their notes record differences from the console the translation still has (loops cut at 4,096 passes, work repeated per copy), so the water's light and fog, projected decals and the density read-back may look or time differently until they are rewritten.
- The 7 remaining replacement shaders, because they were written from the console program's disassembly, against the clean-room rule in `shaders/replace/README.md`: the ray-tile sort, the raster-classification writer, the vector-form decal tile reduction, the vector-form and scalar-form decal resolves, and the two classifiers of screen tiles against the water volumes that feed the underwater mask. No replacement shaders ship now. All 7 programs translate, so they run as the translator gives them; whether the translated programs look and run the same (decals, the underwater mask, the tile lists, and their speed) is **not checked yet**: a game run will decide. The `shaders/replace/` folder, its rules and the Runtime's replacement mechanism stay for future replacements written by hand without reading the title's code.
- The title's own shader program names and executable addresses in comments and diagnostic labels (replacement-shader headers, the lowering tables, the dispatch and structure-walk lists): each is now a plain description of what the code does, keyed by the program's hash as before.
- Store add-ons can no longer be marked as owned: `LARP_OWNED` is gone and no add-on licence is ever valid offline. The game's own licence is unchanged.

### Changed

- Zero replacement shaders is a supported state everywhere: the build still makes an empty `target/shader-replace`, and the Runtime starts with it; `tools/cross-vendor-audit.mjs` passes and says none ship; `tools/preflight-cli.mjs --shaders` passes an empty folder; the release build check, the packager and the release ZIP keep an empty `shader-replace\` folder (the Runtime refuses to start without it); the Control Deck says plainly that no replacement shaders ship and every program runs as translated.

## [1.1.0] - 2026-12-11

### Fixed

- Control Deck **Preflight** no longer shows "BLOCKED" on every desktop PC. The UI read host-probe fields the backend never sends (`logical_cores`, `cache_dir_writable`, `live_telemetry_fresh`). It now uses the real ones: logical cores (`cpu_logical_cores`), a writable state folder (`state_dir_writable`) and shader cache kept apart from saves (`cache_save_isolated`, with the backend's reason when they overlap).
- Tuning profiles are now really saved to the state folder. The UI sent `profileId` / `payloadJson`, which the backend's `save_tuning_profile` does not take, so every save was refused without a message.
- **Hold to clear derived shader cache** shows a plain sentence ("Removed 12 shader cache files (3.0 MB) from <folder>. Save data was not touched; the Runtime rebuilds shaders on the next launch.") instead of trying to show the backend's raw result object.
- Preflight and the preset descriptions no longer claim settings the Runtime does not read. The commit reserve and the Strict Precision Guard switch are labelled **Not wired yet** and no longer lower the verdict; XeSS and DLSS Ray Reconstruction show a CHECK saying `LARP_UPSCALER` is not sent; the AMD/Intel advice names FSR only; Intel Arc presets now pick FSR, which the Runtime takes, instead of XeSS.
- Closing the Control Deck leaves a running title running; only **Stop Runtime** ends it. A reopened Deck finds that Runtime (by its exe path), shows it as running, refuses a second launch and a cache clear, and **Stop Runtime** still ends it.
- Your own settings are kept: the active profile, every All Settings choice and the GPU vendor come back when the Deck reopens (values out of the Runtime's range are pulled back in). All Settings gains **Target FPS** and **Sub-render workers**, and the compile-worker slider covers the Runtime's full 1-24.
- A Runtime that ends with exit code 0 shows "Runtime ended (exit code 0)" and its last output line, not "closed normally": a launcher stub can exit 0 while its successor failed.
- The DRED option "Off (Armed on Stall)" is now "Off": nothing is armed; only **Always On** sends `LARP_D3D12_DRED=1`.
- The launch-settings preview and the real launch agree on odd values (a fraction such as `1e-17` workers, or a quality named like a built-in object key).
- A reopened Deck also finds a Runtime installed on a network share or a mapped drive.
- The **Target FPS** box applies a value on Enter or when you leave it, not on every key: typing 144 no longer applies 1, then 14.
- The Deck reads its state folder the way the Runtime does (`NOHITCH_STATE_DIR`, else `%LOCALAPPDATA%\NoHitch`); the old `KEROSENE_STATE_DIR` is no longer read. Under 2 GiB free disk now blocks, the same line as Preflight.
- `tools/profile-cli.mjs` takes every value the Deck's editors take (compile workers 1-24, Target FPS 1-1000, sub-render workers 5-8).
- `tools/bench-harness.mjs` compares two Runtime `telemetry.v1.json` files on the Runtime's own 1% and 0.1% lows; each file holds one frame, too few for a 1% low of its own.

### Added

- **Auto-Detect** in the Control Deck. **Detect my hardware** (on Compact Play and at the top of All Settings) reads this PC's graphics card, video memory, system memory, processor and display, then shows a setup sheet: one row per launch setting with your value, the recommended one, the reason, and whether the pick is **Certain** (settled by the hardware or your answer) or an **Estimate** (a rule of thumb). Nothing changes until you press Apply, and Apply changes only the ticked rows. A value you set by hand starts unticked and says "You set this". Target FPS stays unticked until you answer the G-SYNC or FreeSync question, where the answer changes it. A value the detected card cannot run (DLSS on AMD or Intel) is shown with its reason, ticked and locked, because Apply must change it. Frame generation ticks together with the upscaler and the FPS target. **Performance · Balanced · Quality** and the question "Is G-SYNC or FreeSync on for this display?" re-aim the sheet. When the hardware changes after a detect, a banner offers a review and applies nothing. Advice the Runtime has no setting for yet is listed apart as **Not sent yet**.
- The Deck sends up to seven settings at launch: compile workers (`LARP_PIPELINE_WORKERS`), target FPS (`LARP_FRAME_RATE`), upscaler (`LARP_UPSCALER`: off, DLSS or FSR), upscaler quality (`LARP_UPSCALER_SCALE`, only with DLSS or FSR on), DLSS frame generation (`LARP_FRAME_GENERATION=2x` with `LARP_FRAME_GENERATOR=dlss`, only with DLSS or FSR on), sub-render workers (`LARP_SUBRENDER_WORKERS`) and DRED (`LARP_D3D12_DRED`, Always On only). XeSS and DLSS Ray Reconstruction are not sent.

- UI ↔ backend contract tests. `app/tests/ipcContract.test.ts` fails when the UI invokes a command the backend does not register (the v1.0.1 fault), sends argument names the command does not take, or reads a field the backend does not send. The field check uses JSON samples written by `app/src-tauri/tests/ipc_fixtures.rs`, which itself fails when the samples drift from the Rust types.

## [1.0.2] - 2026-12-11

### Fixed

- Control Deck **Launch Runtime** now really starts `nohitch-runtime.exe run <title .exe> --execute`. Before, the button only changed the screen. You pick the title `.exe` in a Windows file dialog; the Deck shows the Runtime's real state, exit code and last output lines, and **Stop Runtime** ends it. Output goes to `%LOCALAPPDATA%\NoHitch\runtime-launch.log`.
- Live telemetry bridge: the Control Deck called backend commands that did not exist and expected different fields, so live graphs could never connect. It now reads the Runtime's real `nohitch.telemetry.v1` / `nohitch.stall.v1` files. Old stall files from an earlier session are ignored; long frames with no named cause show as "Long frame (no single cause)".
- Memory bars no longer get an invalid width when a budget is unknown.

### Changed

- Settings the Runtime does not read yet are labelled **Not wired yet**. Today the Runtime reads the compile-worker cap (`LARP_PIPELINE_WORKERS`), `NOHITCH_TELEMETRY` and `NOHITCH_STATE_DIR`.

## [1.0.1] - 2026-12-11

### Added

- GitHub Actions: CI (Node tools and Control Deck on Windows, Runtime and Control Deck Rust checks), a cloud release workflow (path remapping, Control Deck built with `tauri/custom-protocol`, optional signing step, SHA-256 manifest), and GitHub Pages deployment of `site/`.
- `docs/RELEASE-SIGNING.md` and the release checker `scripts/Verify-NoHitchRelease.ps1`.
- Compatibility registry: `docs/compatibility.json`, `tools/compat-tracker.mjs` and the generated `COMPATIBILITY.md`.
- `tools/cross-vendor-audit.mjs`: static NVIDIA / AMD / Intel checks of the shader sources and presets.
- Control Deck update check that runs only when you click it.
- `--vrr on|off` flag for `tools/profile-cli.mjs`, used by the project page's command builder.

### Fixed

- The release ZIP now bundles the DirectX 12 Agility SDK 1.620.2 (`D3D12Core.dll`, `d3d12SDKLayers.dll` in `D3D12\`), the compiled `.dxil` shader replacements, and a Control Deck built with its bundled UI.
- Setup Doctor treats the Hyper-V video adapter as a virtual/basic adapter, and its test expects BLOCKED on a headless CI machine with only the basic display adapter.
- `Verify-NoHitchRelease.ps1` computes SHA-256 through .NET, so Windows PowerShell 5.1 works when started from PowerShell 7.
- `preflight-cli` tests use the tool's own RAM and CPU thresholds.
- Project page: Portable ZIP steps are kept apart from the Git-clone CLI commands, and the top Download button links the ZIP.

## [1.0.0] - 2026-12-11

First release. Clean-room GPL-3.0-or-later work rooted at original upstream `cnf src_3 / 67a25de` (not forked from Vodka).

### Added

- Lock-free `TelemetryRing`, atomic snapshot writer, `StallReport` classifier, and live `nohitch.telemetry.v1` / `nohitch.stall.v1` bridge with clean shutdown flush.
- Unified cross-vendor descriptor heap layout: 1M slots (NVIDIA) and 2M slots (AMD/Intel) sharing host window `[606783, 1000000)` and title null slot `606782`.
- Generated `nohitch_slots.hlsli` macros in place of the hardcoded descriptor slot numbers in the 85 replacement shaders.
- DXGI display mode enumeration with rational refresh rates (59.94 Hz stays `60000/1001`).
- Windows commit-budget PSO compile gate (one compile per free GiB of commit above a 2 GiB reserve) and bounded `ByteGate` blob queue, aimed at low-RAM PCs.
- VRAM placement cap: title copies stay under four fifths of the card's budget, and 512 MiB more is kept free only with frame generation on and a budget under 10 GiB.
- `CleanOnly` 64 KiB sparse tiled-UMA page manager: a prototype, unit-tested, not used by the Runtime yet.
- Desktop Control Deck (Tauri v2 + React 19 + TypeScript):
  - System32-pinned DXGI hardware probe in the backend (the UI does not show its results yet; you pick the GPU vendor).
  - 60 Hz 4-channel telemetry oscilloscope and CapFrameX 1% / 0.1% lows.
  - Cross-vendor NVIDIA / AMD / Intel clamping, and a button that applies the Stock Baseline preset.
  - Precision Guard Inspector covering the 85 replacement shaders.
- Interactive project page and quick-start portal (`site/index.html`).
- Portable CLI suite: `setup-doctor.mjs`, `profile-cli.mjs`, `diag-bundle.mjs`, `preflight-cli.mjs`, `bench-harness.mjs`, `shader-audit.mjs`, `privacy-check.mjs`, `release-audit.mjs`, `verify-all.mjs`.
- PowerShell 5.1 tooling: `tools/package-nohitch.ps1` and `scripts/Start-NoHitch.ps1`.
- Plain-English guides: `docs/EASY-INSTALL-AND-PLAY-GUIDE.md` and `docs/SETTINGS-AND-TUNING-GUIDE.md`.

### Performance

No performance numbers were recorded in the repo for these changes.

- Parallel `dxc` shader build (a developer build step; the release ZIP ships compiled `.dxil`).
- QPC frame pacer on a fixed microsecond grid, with high-resolution waitable timers and overrun skip.
- D3D12 Enhanced Barrier narrowing (shader-read guarded) and batch deduplication.
- Tiered hybrid queue waiter (spin → yield → high-resolution timer).
- Lock-free `SlotTable` and 64-shard fence-safe `ShardedViews`: built and unit-tested, not used by the Runtime yet.
- O(N) zero-alloc XMA framing, 64 MiB DirectStorage `StagingPool`, O(log N) AVL `IntervalIndex`, zero-alloc `BcScratch`, and zero-alloc Streamline tags.
- Direct `ID3D12GraphicsCommandList7::OMSetDepthBounds` and shared offline `Arc<Host>`.

### Fixed

- D3D12-spec-compliant RT compaction (`ALLOW_COMPACTION` preserved on in-place updates; post-build query skipped on updates).
- Monotonic DLSS frame-generation cap and sanitized pre-exposure input.
- APU heap `HeapPin` refcounted guards against audio use-after-free races.
- Dead-HWND `IsWindow` check before GPU work/`Present`, and occluded `DXGI_PRESENT_TEST` backoff, aimed at hangs and CPU/GPU spin.
- Replaced the 5 deprecated `Atomic::fetch_update` calls. (In CI only the Control Deck runs clippy with `-D warnings`.)

### Security & Privacy

- DXGI probe pins DLL loading via `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- The Control Deck's shader cache clearing refuses equal, nested, symlinked, or root paths next to the save folder.
- `privacy-check.mjs` and `release-audit.mjs` check for personal paths, hostnames, e-mails, secrets, AI trailers, and time-locks.
- `diag-bundle.mjs` replaces Windows user-profile paths (including names with spaces), UNC network paths, this PC's hostname and username, IPv4 addresses, e-mails, and known token formats before export.
- No third-party titles, DRM, or keys in the repo.
