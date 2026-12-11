# Changelog

All notable changes to NoHitch are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
