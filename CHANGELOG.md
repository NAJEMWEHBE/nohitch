# Changelog

All notable changes to NoHitch are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- Control Deck **Preflight** no longer shows "BLOCKED" on every desktop PC. The UI read host-probe fields the backend never sends (`logical_cores`, `cache_dir_writable`, `live_telemetry_fresh`). It now uses the real ones: logical cores (`cpu_logical_cores`), a writable state folder (`state_dir_writable`) and shader cache kept apart from saves (`cache_save_isolated`, with the backend's reason when they overlap).
- Tuning profiles are now really saved to the state folder. The UI sent `profileId` / `payloadJson`, which the backend's `save_tuning_profile` does not take, so every save was refused without a message.
- **Hold to clear derived shader cache** shows a plain sentence ("Removed 12 shader cache files (3.0 MB) from <folder>. Save data was not touched; the Runtime rebuilds shaders on the next launch.") instead of trying to show the backend's raw result object.
- Preflight and the preset descriptions no longer claim settings the Runtime does not read. The commit reserve and the Strict Precision Guard switch are labelled **Not wired yet** and no longer lower the verdict; XeSS and DLSS Ray Reconstruction show a CHECK saying `LARP_UPSCALER` is not sent; the AMD/Intel advice names FSR only; Intel Arc presets now pick FSR, which the Runtime takes, instead of XeSS.
- Closing the Control Deck leaves a running title running; only **Stop Runtime** ends it.
- A Runtime that ends with exit code 0 shows "Runtime ended (exit code 0)" and its last output line, not "closed normally": a launcher stub can exit 0 while its successor failed.
- The DRED option "Off (Armed on Stall)" is now "Off": nothing is armed; only **Always On** sends `LARP_D3D12_DRED=1`.
- The launch-settings preview and the real launch agree on odd values (a fraction such as `1e-17` workers, or a quality named like a built-in object key).

### Added

- UI ↔ backend contract tests. `app/tests/ipcContract.test.ts` fails when the UI invokes a command the backend does not register (the v1.0.1 fault), sends argument names the command does not take, or reads a field the backend does not send. The field check uses JSON samples written by `app/src-tauri/tests/ipc_fixtures.rs`, which itself fails when the samples drift from the Rust types.

## [1.0.2] - 2026-12-11

### Fixed

- Control Deck **Launch Runtime** now really starts `nohitch-runtime.exe run <title .exe> --execute`. Before, the button only changed the screen. You pick the title `.exe` in a Windows file dialog; the Deck shows the Runtime's real state, exit code and last output lines, and **Stop Runtime** ends it. Output goes to `%LOCALAPPDATA%\NoHitch\runtime-launch.log`.
- Live telemetry bridge: the Control Deck called backend commands that did not exist and expected different fields, so live graphs could never connect. It now reads the Runtime's real `nohitch.telemetry.v1` / `nohitch.stall.v1` files. Old stall files from an earlier session are ignored; long frames with no named cause show as "Long frame (no single cause)".
- Memory bars no longer get an invalid width when a budget is unknown.

### Changed

- Settings the Runtime does not read yet are labelled **Not wired yet**. Today the Runtime reads the compile-worker cap (`LARP_PIPELINE_WORKERS`), `NOHITCH_TELEMETRY` and `NOHITCH_STATE_DIR`.

## [1.0.0] - 2026-12-11

First release. Clean-room GPL-3.0-or-later work rooted at original upstream `cnf src_3 / 67a25de` (not forked from Vodka).

### Added

- Lock-free `TelemetryRing`, atomic snapshot writer, `StallReport` classifier, and live `nohitch.telemetry.v1` / `nohitch.stall.v1` bridge with clean shutdown flush.
- Unified cross-vendor descriptor heap layout: 1M slots (NVIDIA) and 2M slots (AMD/Intel) sharing host window `[606783, 1000000)` and title null slot `606782`.
- Generated `nohitch_slots.hlsli` macros replacing all 15,247 hardcoded slot literals across all 85 replacement shaders (DXIL byte-for-byte identical).
- Real DXGI display mode enumeration with exact rational refresh rates (preserving 59.94 Hz = `60000/1001`).
- Windows Commit Budget PSO compile gate and bounded `ByteGate` blob queue for 16 GB RAM stability.
- 512 MiB VRAM headroom shield floor and `CleanOnly` 64 KiB sparse tiled-UMA page manager.
- Desktop Control Deck (Tauri v2 + React 19 + TypeScript):
  - System32-pinned live DXGI hardware probe.
  - 60 Hz 4-channel telemetry oscilloscope and CapFrameX 1% / 0.1% lows.
  - Cross-vendor NVIDIA / AMD / Intel clamping with 1-click revert.
  - Precision Guard Inspector covering all 85 guarded shaders.
- Interactive offline-ready product showcase and quick-start portal (`site/index.html`).
- Portable CLI suite: `setup-doctor.mjs`, `profile-cli.mjs`, `diag-bundle.mjs`, `preflight-cli.mjs`, `bench-harness.mjs`, `shader-audit.mjs`, `privacy-check.mjs`, `release-audit.mjs`, `verify-all.mjs`.
- PowerShell 5.1 tooling: `tools/package-nohitch.ps1` and `scripts/Start-NoHitch.ps1`.
- Plain-English guides: `docs/EASY-INSTALL-AND-PLAY-GUIDE.md` and `docs/SETTINGS-AND-TUNING-GUIDE.md`.

### Performance

- Parallel `dxc` shader build: 6.4× faster (81.2 s → 12.7 s).
- Zero-drift 128-bit rational QPC frame pacer with high-resolution waitable timers and overrun skip.
- D3D12 Enhanced Barrier narrowing (shader-read guarded) and batch deduplication.
- Tiered hybrid queue waiter (spin → yield → high-resolution timer).
- Lock-free `SlotTable` and 64-shard fence-safe `ShardedViews`.
- O(N) zero-alloc `XmaFramer`, 64 MiB DirectStorage `StagingPool`, O(log N) AVL `IntervalIndex`, zero-alloc `BcScratch`, and zero-alloc Streamline tags.
- Direct `ID3D12GraphicsCommandList7::OMSetDepthBounds` and shared offline `Arc<Host>`.

### Fixed

- D3D12-spec-compliant RT compaction (`ALLOW_COMPACTION` preserved on in-place updates; post-build query skipped on updates).
- Monotonic DLSS frame-generation cap and sanitized pre-exposure input.
- APU heap `HeapPin` refcounted guards eliminating audio use-after-free races.
- Dead-HWND `IsWindow` check before GPU work/`Present` and occluded `DXGI_PRESENT_TEST` backoff preventing hangs and CPU/GPU spin.
- Replaced all 5 deprecated `Atomic::fetch_update` calls for a zero-warning workspace build.

### Security & Privacy

- DXGI probe pins DLL loading via `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- Derived shader cache clearing strictly enforces save-folder isolation (refusing equal, nested, symlinked, or root paths).
- `privacy-check.mjs` and `release-audit.mjs` verify zero personal paths, hostnames, emails, secrets, AI trailers, or time-locks.
- `diag-bundle.mjs` scrubs personal paths (including spaced usernames), hostnames, IPs, emails, and tokens before export.
- Zero third-party titles, DRM, or keys.
