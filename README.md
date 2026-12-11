<p align="center">
  <img src="assets/nohitch-banner.svg" alt="NoHitch — Zero-Hitch Windows D3D12 Runtime and Pit-Wall Control Deck" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/NAJEMWEHBE/nohitch/actions/workflows/ci.yml"><img src="https://github.com/NAJEMWEHBE/nohitch/actions/workflows/ci.yml/badge.svg" alt="CI Status" /></a>
  <a href="https://github.com/NAJEMWEHBE/nohitch/releases/latest"><img src="https://img.shields.io/badge/Download-v1.0.0%20(.exe%20%2F%20ZIP)-F59E0B?style=flat-square&labelColor=121417" alt="Download v1.0.0" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0--or--later-22C55E?style=flat-square&labelColor=121417" alt="License: GPL-3.0-or-later" /></a>
  <img src="https://img.shields.io/badge/Engine-Rust%202024%20%2B%20D3D12%20SM%206.6-60A5FA?style=flat-square&labelColor=121417" alt="Rust + D3D12 SM 6.6" />
  <img src="https://img.shields.io/badge/GPUs-NVIDIA%20%7C%20AMD%20%7C%20Intel%20Arc-A78BFA?style=flat-square&labelColor=121417" alt="NVIDIA, AMD, Intel Arc" />
  <img src="https://img.shields.io/badge/Privacy-100%25%20Local%20%C2%B7%200%20Telemetry-14B8A6?style=flat-square&labelColor=121417" alt="100% Local Zero Telemetry" />
</p>

<p align="center">
  <strong><a href="https://github.com/NAJEMWEHBE/nohitch/releases/latest">Download v1.0.0 (.exe)</a></strong> &nbsp;·&nbsp;
  <strong><a href="https://najemwehbe.github.io/nohitch/">Interactive Auto-Tuner</a></strong> &nbsp;·&nbsp;
  <strong><a href="COMPATIBILITY.md">Compatibility</a></strong> &nbsp;·&nbsp;
  <strong><a href="#measured-performance-report">Performance Report</a></strong> &nbsp;·&nbsp;
  <strong><a href="#60-second-quick-start">Quick Start</a></strong> &nbsp;·&nbsp;
  <strong><a href="CONTRIBUTING.md">Contributing</a></strong>
</p>

---

## What is NoHitch?

**NoHitch** is an independent, clean-room open-source Windows compatibility **Runtime** (Rust + D3D12 / DXIL SM 6.6 / DXR) and native desktop **Control Deck** (Tauri v2 + React). It is built to eliminate shader stutters, vendor-locked GPU assumptions, frame-pacing drift, and memory spikes across **NVIDIA RTX**, **AMD Radeon**, and **Intel Arc**.

> **Clean-Room & Legal Notice:** Forked cleanly from the original upstream `cnf src_3 (67a25de)` base (descended from [VIctory](https://github.com/Marvisak/VIctory), GPL-3.0-or-later) and completely independent of downstream forks. **This repository contains no game files, encryption keys, DRM handling, decryption code, or copyrighted assets.** You must provide your own legal title copy.

---

## Download Ready-to-Run Windows x64 Binaries

Skip compiling — grab the prebuilt, SHA-256 verified **[NoHitch v1.0.0 Release](https://github.com/NAJEMWEHBE/nohitch/releases/latest)**:

| Download | Size | Best For |
| :--- | :---: | :--- |
| **[`NoHitch-1.0.0-win64.zip`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.0.0/NoHitch-1.0.0-win64.zip)** | `12.2 MB` | **Most users** — complete portable bundle (Control Deck `.exe`, Runtime `.exe`, 156 shaders, checksums) |
| **[`NoHitch-Control-Deck.exe`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.0.0/NoHitch-Control-Deck.exe)** | `3.1 MB` | Standalone native Windows desktop Control Deck |
| **[`nohitch-runtime.exe`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.0.0/nohitch-runtime.exe)** | `14.0 MB` | Standalone Windows x64 compatibility runtime CLI |
| **[`NoHitch-1.0.0-win64.sha256.txt`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.0.0/NoHitch-1.0.0-win64.sha256.txt)** | `267 B` | Verify downloads locally with `scripts/Verify-NoHitchRelease.ps1` ([Signing & Verification Guide](docs/RELEASE-SIGNING.md)) |

---

## Key Engineering Upgrades

| Area | What NoHitch Does | Why It Matters |
| :--- | :--- | :--- |
| **Cross-Vendor Descriptor Heap** | Unified `1M` (NVIDIA) + `2M` (AMD / Intel) heap layout; all `15,247` hardcoded slot literals swept into `nohitch_slots.hlsli` macros. | Removes NVIDIA-only shader crashes and unlocks first-class AMD Radeon & Intel Arc parity. |
| **Zero-Hitch Frame Pacing** | 128-bit zero-drift rational frame pacer (`59.94 Hz` / `60000/1001` exact), dead-window guards, and occluded-window backoff. | Prevents repeated-frame micro-stutters on 59.94 Hz TVs and stops minimized windows from spinning the GPU. |
| **Lock-Free Runtime Hot Paths** | Lock-free `SlotTable` + 64-shard `ShardedViews`, SDK-bound D3D12 Enhanced Barriers, hybrid queue waiter, `StagingPool` + AVL index, `HeapPin` audio safety, and `CleanOnly` 64 KiB sparse UMA. | Cuts lock contention, eliminates audio/streaming stalls, and keeps 16 GB RAM PCs safe from commit spikes. |
| **Pit-Wall Control Deck** | Native `3.1 MB` Tauri v2 desktop app with live DXGI hardware probing, 60 Hz frametime oscilloscope, 0 Hz idle gaming protection, and one-click shader cache reset (strictly isolated from saves). | Lets anyone configure their PC in 60 seconds without touching a terminal or risking save files. |
| **Privacy-First CLI Suite** | Built-in `Setup Doctor`, `Profile CLI`, `Shader Precision Guard`, `Diagnostic Bundle` (auto-scrubbed), and interactive `site/index.html` Hardware Auto-Tuner. | Diagnoses driver, VRAM, pagefile, and overlay issues in under 2 seconds with zero personal data leaked. |

---

## Measured Performance Report

<p align="center">
  <img src="assets/nohitch-perf-chart.svg" alt="NoHitch Measured Performance Report" width="100%" />
</p>

Every number below was measured directly on fresh GitHub clones and compiled release binaries (`opt-level = "s"` / thin LTO / stripped symbols) — **no synthetic or estimated scores**.

### 1. Live Release Binary & Engine Timings (Windows 11 x64)

| Measurement | Measured Result | Notes |
| :--- | :--- | :--- |
| **Parallel DXC Shader Build (85 shaders)** | **12.7 s** (down from `81.2 s`) | **6.4× faster** with byte-identical `.dxil` output and `0` RGB9E5 precision faults |
| **Control Deck Release Binary (`nohitch-control-deck.exe`)** | **3.1 MB** · cold window in **565 ms** | Native Rust backend uses **24.5 MB RAM** and **0.047 s CPU** over an 8 s live watch (`330 MB` incl. WebView2) |
| **Runtime Release Binary (`larp.exe`)** | **14.0 MB** · warm launch **9.0 ms** | Inspects its own 14 MB PE binary in **16.6 ms** warm (`0` leaked builder paths in binary hygiene scan) |
| **Full Rust Engine Release Test Suite (`196` tests)** | **0.68 s** execution (`196/196 PASS`) | Covers D3D12 pipelines, barriers, slot table, sparse UMA, audio pinning, XMA, and DirectStorage |
| **Live Native DXGI Probe Suite (`13` tests)** | **0.25 s** execution (`13/13 PASS`) | Verified native D3D12 Tier 3, DXR 1.1, Shader Model 6.8, VRAM budget, and display refresh detection |
| **Fresh GitHub Clone Release Build** | **83.7 s** runtime · **111.6 s** desktop app | Built from clean `git clone` with path-remapping and symbol stripping (`0` warnings) |

### 2. Fresh-Clone & Multi-Configuration Verification

| Verification Check | Result Across Windows 11 x64 Test Runs | Notes |
| :--- | :--- | :--- |
| **Setup Doctor (`setup-doctor.mjs`)** | **7/7 PASS** (`0.49 – 1.64 s`) | Verified single-GPU and dual-GPU selection (discrete GPU chosen over integrated GPU) |
| **Privacy & Secret Scan (`privacy-check.mjs`)** | **0 leaks** (`540` files scanned) | Runs in under 1 second on fresh clones |
| **Full Gate (`verify-all.mjs` post `npm ci`)** | **5/5 PASS** (`48 – 82 s`) | Privacy, shader precision audit, CLI test suites, Control Deck tests, and production build |

> **Honesty Note — What Is Not Yet Measured:** Because this clean-room repository contains no game files, live in-game FPS, real gameplay shader rendering, and physical **AMD Radeon** / **Intel Arc** hardware runs have not been measured here yet. AMD and Intel descriptor heap layouts, shader macros, and upscaler clamping are verified through automated unit and shader tests. Community hardware reports are welcome via our [Hardware Report form](.github/ISSUE_TEMPLATE/hardware_report.yml).

---

## Hardware Support Matrix

| GPU / System Tier | Descriptor Heap | Upscaler & Frame Gen | Auto-Tuner Profile |
| :--- | :--- | :--- | :--- |
| **NVIDIA RTX 40 / 50 (12 GB+)** | 1M Unified (Tier 3) | DLSS + optional Frame Gen | `nvidia-rtx-balanced` / `nvidia-rtx-max` |
| **NVIDIA RTX 20 / 30 (8–12 GB)** | 1M Unified (Tier 3) | DLSS (VRAM shield active) | `nvidia-rtx-balanced` |
| **AMD Radeon RX 6000–9000** | 2M Unified (Tier 3) | FSR 3 (DLSS safely stripped) | `amd-radeon-parity` |
| **Intel Arc A / B Series** | 2M Unified (Tier 3) | XeSS (DLSS safely stripped) | `intel-arc-parity` |
| **16 GB System RAM PCs** | Clamped PSO workers (max 2) | Safe commit budget + sparse UMA | `low-ram-16gb-safe` |

---

## 60-Second Quick Start

### Option A — Interactive Hardware Auto-Tuner (Live in Browser, No Terminal Needed)
Open the live **[NoHitch Interactive Auto-Tuner](https://najemwehbe.github.io/nohitch/)** (or local [`site/index.html`](site/index.html)) to pick your GPU, VRAM, RAM, and refresh rate — it generates your exact safe NoHitch command in 5 seconds.

See **[COMPATIBILITY.md](COMPATIBILITY.md)** for verified subsystem status and how to submit a hardware report.

### Option B — Fresh Clone & Verification (PowerShell)

Requirements: **Windows 10/11 x64**, **Node.js 20+**, and (to build the Rust runtime / native `.exe`) **Rust**, **MSVC C++17**, and **Windows SDK `dxc`**.

```powershell
# 1. Clone the repository
git clone https://github.com/NAJEMWEHBE/nohitch.git
cd nohitch

# 2. Check your PC health in ~1 second (GPU, driver, DX12, RAM, pagefile, overlays)
node tools/setup-doctor.mjs

# 3. Install Control Deck packages & run the full verification gate
cd app
npm ci
cd ..
node tools/verify-all.mjs

# 4. Build the release Runtime (larp.exe) and native Control Deck (.exe)
cargo build --release -p larp
cargo build --release --manifest-path app/src-tauri/Cargo.toml
```

For full walkthroughs, see the **[Easy Install & Play Guide](docs/EASY-INSTALL-AND-PLAY-GUIDE.md)** and **[Settings & Tuning Guide](docs/SETTINGS-AND-TUNING-GUIDE.md)**.

---

## Repository Layout

| Path | Purpose |
| :--- | :--- |
| `crates/*` & `apps/larp` | Core Rust D3D12 / DXIL / DXR / HLE compatibility runtime (`larp.exe`) |
| `shaders/replace/` | Validated HLSL SM 6.6 replacement shaders + unified `nohitch_slots.hlsli` |
| `app/` | Pit-Wall desktop Control Deck (React 19 + TypeScript + Tauri v2 native DXGI backend) |
| `site/index.html` | Zero-CDN interactive quick-start portal & 5-second Hardware Auto-Tuner |
| `tools/` & `scripts/` | `setup-doctor`, `profile-cli`, `diag-bundle`, `shader-audit`, `cross-vendor-audit`, `compat-tracker`, `privacy-check`, `package-nohitch.ps1`, `Verify-NoHitchRelease.ps1` |
| `assets/` | Custom Pit-Wall vector identity (`nohitch-logo.svg`, `nohitch-banner.svg`, `nohitch-perf-chart.svg`) |
| `docs/` & `COMPATIBILITY.md` | Install & tuning guides, code-signing guide, compatibility registry (`docs/compatibility.json`), ADRs (`docs/adr/`), `GLOSSARY.md`, `CHANGELOG.md` |

---

## How NoHitch Compares & Professional Repo Review Guide

NoHitch studied five leading open-source graphics and compatibility repositories and adopted their strongest engineering habits:

| Reference Project | What It Does Best | How NoHitch Applies It |
| :--- | :--- | :--- |
| **[RPCS3](https://github.com/RPCS3/rpcs3)** | Clear hardware demands, clean-room legal boundary, and fast navigation from the README top. | Upfront clean-room notice, 6-link quick nav bar, and explicit hardware/RAM tiers. |
| **[shadPS4](https://github.com/shadps4-emu/shadPS4)** | Fast onboarding, structured issue intake, and clear Vulkan/modern-GPU progress framing. | 60-second setup bar, interactive `site/index.html` tuner, and [Hardware Report](.github/ISSUE_TEMPLATE/hardware_report.yml) form. |
| **[DXVK](https://github.com/doitsujin/dxvk)** | Strict driver/GPU bug templates, environment-variable logging, and focused subsystem commits. | Mandatory GPU/driver fields in [Bug Report](.github/ISSUE_TEMPLATE/bug_report.yml), `Setup Doctor`, and scoped commits. |
| **[Xenia Canary](https://github.com/xenia-canary/xenia-canary)** | Status badges, transparent experimental caveats, and reproducible build instructions. | Fresh-clone verified PowerShell build steps and explicit *"Measured vs. Not Yet Measured"* honesty block. |
| **[Dolphin](https://github.com/dolphin-emu/dolphin)** | Deep engineering rigor, real measured regressions, and long-term documentation (ADRs/guides). | `docs/adr/`, `GLOSSARY.md`, `tools/bench-harness.mjs` regression gate, and `390/390` automated tests. |

### 5-Point Checklist to Review This Repo Professionally

1. **Privacy & Clean-Room Hygiene:** Run `node tools/privacy-check.mjs` (`0` personal paths, secrets, or keys across all tracked files) and verify `LICENSE` is unmodified GNU GPL-3.0.
2. **Shader & Cross-Vendor Parity:** Run `node tools/shader-audit.mjs` and `node tools/cross-vendor-audit.mjs` (`0` RGB9E5 precision faults, `0` hardcoded NVIDIA slot literals, full AMD/Intel upscaler clamping).
3. **Full Verification Gate:** Run `npm ci` inside `app/`, then `node tools/verify-all.mjs` (`5/5` pass across privacy, shader audit, CLI tools, Control Deck tests, and production build).
4. **Rust Engine & Live DXGI Probe:** Run `cargo test --workspace --all-features` and `cargo test --manifest-path app/src-tauri/Cargo.toml` (`0` warnings, `0` failures).
5. **Measured Claims Only:** Check that every performance figure in `README.md` matches real timed output and clearly separates tested hardware from untested hardware.

---

## Upstream Credits (GPL-3.0-or-later)

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and contributors — original base of the compatibility runtime (GPL-3.0-or-later).
- **[XCL](https://github.com/ivall/xcl)** by ivall and contributors (GPL-2.0-only) — used upstream as a behavioral reference; fixes were written anew in VIctory's code.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and contributors (GPL-3.0) — upstream source of mouse/keyboard bindings and 1:1 look hooks (`v2026.12.04.01`).

---

## Contributing & License

- Read **[CONTRIBUTING.md](CONTRIBUTING.md)** for build checks and commit guidelines, and **[SECURITY.md](SECURITY.md)** for our local-only privacy guarantees.
- Licensed under **GNU GPL-3.0-or-later** — see [LICENSE](LICENSE).
