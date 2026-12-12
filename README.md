<p align="center">
  <img src="assets/nohitch-banner.svg" alt="NoHitch — Windows D3D12 Runtime and Pit-Wall Control Deck" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/NAJEMWEHBE/nohitch/actions/workflows/ci.yml"><img src="https://github.com/NAJEMWEHBE/nohitch/actions/workflows/ci.yml/badge.svg" alt="CI Status" /></a>
  <a href="https://github.com/NAJEMWEHBE/nohitch/releases/latest"><img src="https://img.shields.io/badge/Download-v1.2.0%20(.exe%20%2F%20ZIP)-F59E0B?style=flat-square&labelColor=121417" alt="Download v1.2.0" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0--or--later-22C55E?style=flat-square&labelColor=121417" alt="License: GPL-3.0-or-later" /></a>
  <img src="https://img.shields.io/badge/Engine-Rust%202024%20%2B%20D3D12%20SM%206.6-60A5FA?style=flat-square&labelColor=121417" alt="Rust + D3D12 SM 6.6" />
  <img src="https://img.shields.io/badge/GPUs-NVIDIA%20%C2%B7%20AMD%20%26%20Intel%20untested-A78BFA?style=flat-square&labelColor=121417" alt="NVIDIA; AMD and Intel untested on hardware" />
  <img src="https://img.shields.io/badge/Privacy-No%20telemetry%20upload-14B8A6?style=flat-square&labelColor=121417" alt="No analytics or telemetry upload" />
</p>

<p align="center">
  <strong><a href="https://github.com/NAJEMWEHBE/nohitch/releases/latest">Download v1.2.0 (.exe / ZIP)</a></strong> &nbsp;·&nbsp;
  <strong><a href="https://najemwehbe.github.io/nohitch/">Project Page</a></strong> &nbsp;·&nbsp;
  <strong><a href="COMPATIBILITY.md">Compatibility</a></strong> &nbsp;·&nbsp;
  <strong><a href="#what-is-measured">What Is Measured</a></strong> &nbsp;·&nbsp;
  <strong><a href="#quick-start">Quick Start</a></strong> &nbsp;·&nbsp;
  <strong><a href="CONTRIBUTING.md">Contributing</a></strong>
</p>

---

## What is NoHitch?

**NoHitch** is an independent, clean-room open-source Windows compatibility **Runtime** (Rust + D3D12 / DXIL SM 6.6 / DXR) and a desktop **Control Deck** (Tauri v2 + React, 10 languages including Arabic RTL). It aims to reduce shader stutter, frame-pacing drift and memory spikes. It has had one short play-test with a game, on a development build (`824db8a`): [first play-test, 12 Dec 2026](docs/PLAYTEST-2026-12-12.md); live play-testing of the v1.2.0 release build is pending.

> **Clean-Room & Legal Notice:** Forked cleanly from the original upstream `cnf src_3 (67a25de)` base (descended from [VIctory](https://github.com/Marvisak/VIctory), GPL-3.0-or-later) and completely independent of downstream forks. **This repository contains no game files, encryption keys, DRM handling, decryption code, or copyrighted assets.** You must provide your own legal title copy.

---

## Download Ready-to-Run Windows x64 Binaries

Skip compiling — grab the prebuilt **[NoHitch v1.2.0 Release](https://github.com/NAJEMWEHBE/nohitch/releases/latest)** and check it against its SHA-256 list:

| Download | Best For |
| :--- | :--- |
| **[`NoHitch-1.2.0-win64.zip`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.2.0/NoHitch-1.2.0-win64.zip)** | **Most users** — portable bundle containing Control Deck `.exe`, Runtime `.exe`, DirectX 12 Agility SDK (`D3D12\`), `SDL3.dll` (DualShock 4 / DualSense), `bindings.ini` (mouse & keyboard), `fidelityfx\` (MIT AMD FidelityFX runtime for FSR upscaling & frame generation), an empty `shader-replace\` folder (zero replacement shaders ship; clean-room), third-party licences, and checksums. It has no `tools\` folder: the Node.js tools below need a GitHub clone. |
| **[`NoHitch-Control-Deck.exe`](https://github.com/NAJEMWEHBE/nohitch/releases/latest/download/NoHitch-Control-Deck.exe)** | Control Deck on its own |
| **[`nohitch-runtime.exe`](https://github.com/NAJEMWEHBE/nohitch/releases/latest/download/nohitch-runtime.exe)** | Runtime CLI on its own |
| **[`NoHitch-1.2.0-win64.sha256.txt`](https://github.com/NAJEMWEHBE/nohitch/releases/download/v1.2.0/NoHitch-1.2.0-win64.sha256.txt)** | Verify downloads locally with `scripts/Verify-NoHitchRelease.ps1` ([Signing & Verification Guide](docs/RELEASE-SIGNING.md)) |

### Controls

Console titles read a controller. An Xbox controller works as it is; a PlayStation controller needs `SDL3.dll` next to `nohitch-runtime.exe` (included in the v1.2.0 portable ZIP; the standalone `.exe` downloads do not include it). With no controller, the keyboard and mouse play as one: click the game window first, then press **Enter** to confirm (or click a menu item).

Launching through the Control Deck copies the shipped `bindings.ini` (included next to `nohitch-runtime.exe` in the v1.2.0 portable ZIP) into `%LOCALAPPDATA%\NoHitch\bindings.ini` on first run and sends that per-user copy as `LARP_MNK_BINDINGS` (unless you already set `LARP_MNK_BINDINGS`). To change keys, mouse aim, or turn mouse and keyboard off in the Deck, use the **Controls** view (switch **Input Mode** to **Controller Only**) or edit `%LOCALAPPDATA%\NoHitch\bindings.ini` (deleting only the per-user copy while the shipped `bindings.ini` stays beside `nohitch-runtime.exe` will re-seed it on the next Deck launch). Standalone Runtime launches read `LARP_MNK_BINDINGS` if set, or `%LOCALAPPDATA%\NoHitch\bindings.ini` otherwise (set `LARP_MNK_BINDINGS` to the shipped file's path if you run `nohitch-runtime.exe` directly without launching the Deck first).

| Controller | Keyboard and mouse |
|---|---|
| Move | W A S D |
| Camera | Mouse |
| A (confirm) | Enter or Space |
| B (back) | Backspace or Ctrl |
| X / Y | R / F |
| Left / right bumper | Q / E |
| Left / right trigger (aim / fire) | Right click / Left click |
| Left / right stick click | Shift / Middle click |
| Menu / View | Esc / Tab |
| D-pad | Arrow keys |

The game starts borderless over your display when the display has the picture's 16:9 shape (otherwise in a window, so the picture is not stretched). **Alt+Enter** switches it to a window and back; set `LARP_BORDERLESS=off` (or choose **Windowed** in the Control Deck's **Display** tab) to start in a window.

### Performance overlay

A small panel in a corner of the game shows how it runs. It starts at **FPS** (one number).

| Keys | What they do |
|---|---|
| **Right Shift + F12** | Overlay off, and back on at the level it had |
| **Right Shift + F11** | Next level: Off → FPS → Simple → Detailed (→ Custom, when you set one) |

Only the **right** Shift key works with them, and the game does not get those presses. The new level's name shows for a second.

- **FPS**: frames a second. Green at or above the game's frame-rate cap, amber below it, red under half of it. With frame generation on, the game's own rate and the multiple show under it (`59 base ×2 FG`).
- **Simple**: FPS, frame time, the 1% low over the last 10 seconds, and **Building shaders N left · R/s** while shaders are being built (it leaves 1.5 s after the last one).
- **Detailed**: Simple, plus a frame-time graph (a bar a frame; violet where a draw waited for its shader), CPU prepare and wait time, GPU time, draws per frame, pipelines made / waiting / dropped, the last stall and its likely cause, video memory used / budget, the upscaler (DLSS preset and mode, or FSR; render size → output size), frame generation (base fps → shown fps) and the overlay's own cost.
- **Custom**: the Detailed items you name.

It is drawn last, after the upscaler and after frame generation, so it shows in screenshots and recordings. With DLSS frame generation it stays out of the generated frames' motion. At Off it costs nothing.

| Variable | Values (default first) |
|---|---|
| `LARP_OVERLAY` | `fps`, `off`, `simple`, `detailed`, `custom:<items>` with items from `fps,frametime,low1,shaders,graph,cpu,gpu,draws,pipelines,stall,vram,upscaler,framegen,cost` |
| `LARP_OVERLAY_POS` | `top-left`, `top-right`, `bottom-left`, `bottom-right` |
| `LARP_OVERLAY_SCALE` | `auto` (100 up to 1080p, 150 at 1440p, 200 at 4K), `100`, `125`, `150`, `200`. Text is drawn at whole pixels, so 125 draws as 150. |
| `LARP_OVERLAY_KEYS` | `rshift+f12,rshift+f11`: the toggle key and the cycle key, each `[modifier+]key`. A modifier names its side: `rshift`, `lshift`, `rctrl`, `lctrl`, `ralt`, `lalt`. |

The Control Deck sends all four (level, position, scale, and custom hotkeys). The F9 memory panel is separate and stays as it was.

---

## What's New in Runtime v1.2.0

### Frame Generation & Upscaling

- **AMD FidelityFX FSR (shipped in ZIP):** The v1.2.0 portable ZIP bundles the official MIT-licensed AMD FidelityFX DX12 runtime (`amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`) in `fidelityfx\` beside `nohitch-runtime.exe`. The Control Deck sends that folder as `LARP_FSR_PATH` automatically for FSR upscaling and 2× FSR frame generation.
- **NVIDIA Streamline & DLSS (opt-in fetch):** NVIDIA's Streamline/DLSS binaries are never bundled in the open-source ZIP ([ADR 0006](docs/adr/0006-frame-generation-runtimes.md)). On NVIDIA RTX cards, Control Deck Auto-Detect offers a one-click opt-in download of NVIDIA's official Streamline 2.14.16 release (276 MB, verified against its pinned SHA-256) into the Deck's state folder and passes `LARP_STREAMLINE_DIR` and `LARP_DLSS_PATH` at launch. You can also set `LARP_STREAMLINE_DIR` or `LARP_DLSS_PATH` manually in the environment.

### Host Audio Controls (default OFF)

When none of the variables below are set and neither `audio.ini` nor `audio-muted.flag` exists in the state folder (`%LOCALAPPDATA%\NoHitch\`), no audio control thread starts, COM is never initialized, and `xaudio2_9.dll` is not hooked.

| Variable | Values (default first) | What it does |
|---|---|---|
| `LARP_AUDIO_VOLUME` | unset, `0`..`100` | Sets per-process Windows Core Audio session volume (percentage). |
| `LARP_AUDIO_MUTE_UNFOCUSED` | `0` (`off`), `1` (`on`) | Mutes game audio while the game window does not have focus. |
| `LARP_AUDIO_DEVICE` | unset, active render device name | Routes `xaudio2_9.dll` (`XAudio2Create` / `XAudio2CreateWithVersionInfo`) to a matching active Windows output endpoint; falls back to default on no match or ambiguous match. |
| `LARP_AUDIO_MODE` | `safe`, `low_latency` | Selects the XMA decoder scheduling mode. |
| `LARP_AUDIO_REVERB_DSP` | `on`, `off` | Bypasses the convolution reverb DSP pass when set to `off`. |

**Live `audio.ini` reload:** Placing `audio.ini` in `%LOCALAPPDATA%\NoHitch\audio.ini` with `Volume=0..100`, `MuteUnfocused=0|1`, or `ReverbDsp=on|off` lets the Runtime reload those three settings live while running without restarting.

### Display, Visual & Controller Tuning

| Variable / Key | Values (default first) | What it does |
|---|---|---|
| `LARP_VSYNC` | `auto`, `off`, `on`, `half` | Controls DXGI present sync interval (`auto`/`off`: interval 0 with tearing when supported; `on`: interval 1; `half`: interval 2 when no frame generator overrides it). |
| `LARP_MONITOR` | unset, `0`-based index or `\\.\DISPLAY<N>` | Chooses the desktop-attached display for mode queries and window placement. |
| `LARP_MOTION_BLUR` | unset, `off`/`on` (`0`/`1`) | Launch-time seed for the title's motion blur toggle; leaves the in-game F10 menu live-editable. |
| `LARP_GAMMA` | unset, `0`..`30` (title default `15` = 2.4) | Launch-time seed for display gamma; leaves the in-game F10 menu live-editable. |
| `LARP_SAMPLER_MIP_BIAS` | `auto`, `off`, or float `-16.0`..`15.99` | Controls negative mip LOD bias (`log2(render/output) - 1.0` floor on wrap/mirror mipmapped linear/anisotropic samplers when upscaling; UI/post/LUT/cubemap samplers untouched). |
| `LARP_ANISOTROPY` | `auto`, or integer `2`..`16` | Sets an anisotropic filtering floor on eligible mipmapped linear/anisotropic samplers. |

**Controller tuning (`bindings.ini`):** Add any of these keys to `bindings.ini` (loaded live by the Runtime; at defaults physical gamepad state is bit-for-bit untouched):

- `LeftDeadzone` (`0`..`30`%, default `0`) and `RightDeadzone` (`0`..`30`%, default `0`) — circular stick deadzones with smooth rescaling.
- `TriggerDeadzone` (`0`..`25`%, default `0`) — analog trigger deadzone.
- `RumbleIntensity` (`0`..`100`%, default `100`) — scales vibration motor strength.
- `PadInvertY` (`off`/`on`, default `off`), `SwapSticks` (`off`/`on`, default `off`), `SwapBumpersTriggers` (`off`/`on`, default `off`).

### Experimental Engine & Diagnostics Switches (default OFF)

All experimental switches below are **OFF by default** and intended for opt-in A/B testing and profiling. Alongside them, v1.2.0 merges always-on heap-pass and submission optimizations (in-place heap-slot updates, watch-index off the hot path, per-span-snapshot ask-plan reuse, sorted heap-feed coalescing, and zero-AddRef send refs). **Live FPS gains for v1.2.0 and these Wave 2 switches are not measured in a live game yet** (unit-tested only).

| Variable | Default | Purpose |
|---|---|---|
| `LARP_ASYNC_SUBMIT=1` | Off | Enables the asynchronous GPU submission worker with monotonic lifetime sequence tracking. |
| `LARP_LOCKFREE_VIEWS=1` | Off | Enables the lock-free atomic mirror for hot draw descriptor lookups (`HostHeap::made`). |
| `LARP_BIND_CACHE=1` | Off | Enables the per-pipeline draw bind cache fast path (`1`, `true`, or `on`). |
| `LARP_FEED_STRIPES=1` | Off | Stripes heap-feed write announcements across per-stripe locks (`LARP_FEED_STRIPE_KB` `16`..`1024`, default `64` KiB) instead of the global feed lock; disabled automatically under `LARP_HEAP_CHECK=1`. |
| `LARP_HEAP_PASS_EVERY_LIST=1` | Off | Diagnostic switch: runs the heap buffer-view pass on every command list instead of once per frame and lifts the per-frame unwatched refresh limiter. |
| `LARP_FRAME_TIMELINE=1` | Off | Enables per-frame CPU timeline, heap-pass phase, and `Host::submit` sub-phase breakdown logging (also enabled by `LARP_CARD_TIMES=1`). |

---

## What the Code Does

| Area | What NoHitch Does | Status |
| :--- | :--- | :--- |
| **Cross-Vendor Descriptor Heap** | `1M` (NVIDIA) and `2M` (AMD / Intel) heap layouts sharing one host window. No replacement shaders ship today: every title program runs as the translator gives it. A future hand-written replacement takes its descriptor slot numbers from named macros in `nohitch_slots.hlsli` (generated at build time), never hardcoded numbers. | AMD and Intel layouts pass static checks; untested on that hardware. |
| **Frame Pacing & Display** | Frame interval on a fixed microsecond grid; display modes read from DXGI with their rational refresh (`60000/1001` stays 59.94 Hz); `LARP_VSYNC`, `LARP_MONITOR`, dead-window check and occluded-window backoff. | Aims to avoid repeated frames and to stop a minimized window from spinning the GPU. Not tested on a TV. |
| **PSO Compile Gate** | Concurrent pipeline compiles are limited to one slot per 512 MiB of free Windows commit above a configurable reserve (`LARP_COMMIT_RESERVE_GB`, default 2 GiB). `LARP_PIPELINE_WORKERS` caps the worker count. | Aims to keep low-RAM PCs from running out of commit during shader compiles. The Runtime does not detect installed RAM; Auto-Detect recommends a reserve from host RAM. |
| **VRAM Placement Cap** | Title copies are placed only while card memory in use stays under four fifths of the budget. With frame generation on and a budget under 10 GiB, a further 512 MiB is kept free. | No reserve on larger cards or with frame generation off. The four fifths and the 512 MiB are set in code (`crates/larp-gpu/src/cardmem.rs`, `placement_cap`); neither limit is measured. |
| **Runtime Engine & Building Blocks** | Always-on heap-pass and heap-feed coalescing optimizations plus opt-in switches (`LARP_ASYNC_SUBMIT`, `LARP_LOCKFREE_VIEWS`, `LARP_BIND_CACHE`, `LARP_FEED_STRIPES`, `LARP_FRAME_TIMELINE`, `LARP_HEAP_PASS_EVERY_LIST`). Separately, the standalone `SlotTable`, 64-shard `ShardedViews`, and `CleanOnly` 64 KiB sparse UMA page manager remain unit-tested prototypes with no Runtime callers yet. | Unit-tested; live FPS gains for v1.2.0 / Wave 2 switches are **not measured in a live game yet**. |
| **Pit-Wall Control Deck** | Tauri v2 desktop app with a **4-tab Pro-Tier Settings UI** (**Display**, **Graphics & Clarity**, **Controls**, **Performance**), **10-language UI** (English, Arabic RTL, Spanish, French, German, Portuguese (Brazil), Russian, Japanese, Korean, Simplified Chinese), **First-Run Quick Guide**, **Performance Overlay** controls (level, position, scale, custom items, hotkeys), **DLSS & FSR Frame Generation** selector with opt-in NVIDIA Streamline download button, and **Auto-Detect** with per-tab **Reset Tab**. Launches the Runtime on a title `.exe` you pick, shows telemetry and stall files while running, pauses graphs while hidden or running, and safely clears `%LOCALAPPDATA%\larp\cache\shaders`. | Sends **29+ wired launch variables** (`DECK_RUNTIME_VARS` plus resolution, overlay, bindings, and upscaler/frame-gen paths); dead/unwired placeholder controls are removed from the Settings UI. Auto-Detect's picks are rules of thumb tagged Certain or Estimate, not measured in a game. |
| **CLI Tools (GitHub clone only)** | `Setup Doctor` (VC++ runtime, DirectX 12, pagefile and commit, overlays, HAGS, shader cache folder), `Profile CLI`, `Shader Precision Guard`, `Diagnostic Bundle` (scrubbed), `fps-ab-launch` / `parse-fps-log` / `parse-xperf`, and the hardware picker on the project page. | `profile-cli apply` writes `profiles/active.json` in the state folder. The Runtime never reads that file. |

---

## What Is Measured

**First play-test (12 Dec 2026, development build `824db8a`, not the v1.2.0 download):** one PC with an NVIDIA RTX 40-series card, DLSS and DLSS frame generation 2x at 2560x1440. The game took input 13 s after start on a second launch (134 s on the first launch of the build). In the world it made a median of 17 to 20 frames per second, shown as 21 to 44 with frame generation, with no errors or crashes. Known problems: blocky sunlight shadows, frame generation dropping out during play, and a freeze of a few seconds when entering the world. Details and sources: [docs/PLAYTEST-2026-12-12.md](docs/PLAYTEST-2026-12-12.md).

Earlier versions of this README listed timings and sizes taken on v1.0.0; they were not re-measured and no log of them is kept in the repo, so they were removed.

What CI runs on every push (see `.github/workflows/ci.yml`):

- `node tools/privacy-check.mjs`, `node tools/shader-audit.mjs`, the cross-vendor and compatibility-tracker audits, every Node test suite, and `node tools/verify-all.mjs`.
- `cargo check` and `cargo test` for the Runtime workspace.
- `cargo clippy -- -D warnings` and `cargo test` for the Control Deck backend. Only the Control Deck runs clippy with `-D warnings`.

> **Not measured yet:** the v1.2.0 release build and its Wave 2 engine switches (`LARP_ASYNC_SUBMIT`, `LARP_LOCKFREE_VIEWS`, `LARP_BIND_CACHE`, `LARP_FEED_STRIPES`, heap-pass optimizations) have **not been play-tested in a live game yet** — only the short 12 Dec 2026 play-test on build `824db8a` has in-game numbers. AMD Radeon and Intel Arc layouts pass static checks only and are untested on hardware. Hardware reports are welcome via the [Hardware Report form](.github/ISSUE_TEMPLATE/hardware_report.yml).

---

## Hardware Support Matrix

| GPU / System Tier | Descriptor Heap | Runtime Upscaler & Frame Gen | `profile-cli` Preset | Tested |
| :--- | :--- | :--- | :--- | :--- |
| **NVIDIA RTX 40 / 50** | 1M | DLSS or FSR; DLSS (2x/3x/4x) or FSR (2x) frame generation | `nvidia-rtx-flagship` / `nvidia-rtx-balanced` | Short dev-build play-test (`824db8a`); v1.2.0 pending |
| **NVIDIA RTX 20 / 30** | 1M | DLSS or FSR; FSR frame generation (DLSS frame generation needs RTX 40 / 50) | `nvidia-rtx-balanced` / `nvidia-rtx-8gb-safe` | Not with a game |
| **AMD Radeon RX 6000–9000** | 2M | FSR; FSR frame generation (2x) | `amd-radeon-rdna` | Static checks only; untested on hardware |
| **Intel Arc A / B Series** | 2M | FSR or the title's own upscaler (no XeSS); FSR frame generation (2x) | `intel-arc-xess` (the name is historical: the Runtime has no XeSS) | Static checks only; untested on Arc |
| **Low-RAM PCs** | Vendor-matched | Compile gate: one compile per 512 MiB of free commit above 2 GiB | `low-ram-16gb-safe` | Unit tests only |

The Runtime's upscaler setting offers `off`, `dlss` or `fsr` (`crates/larp-game/src/settings.rs`). Launching from the Control Deck sends your chosen settings directly as `LARP_*` environment variables; the standalone `profile-cli` presets write `profiles/active.json`, which the Runtime does not read.

---

## Quick Start

### Option A — Hardware Picker (in the browser)
Open the **[project page](https://najemwehbe.github.io/nohitch/)** (or local [`site/index.html`](site/index.html)) and pick your GPU, VRAM, RAM and refresh rate. It builds a `profile-cli apply` command for a GitHub clone. That command writes `profiles/active.json`, which the Runtime does not read yet (for live launches, use the desktop Control Deck's Auto-Detect and 4-tab Settings UI).

See **[COMPATIBILITY.md](COMPATIBILITY.md)** for subsystem status and how to submit a hardware report.

### Option B — Fresh Clone, Checks and Build (PowerShell)

Requirements: **Windows 10/11 x64**, **Node.js 20+**, and (to build the Runtime and the Control Deck `.exe`) **Rust**, **MSVC C++17**, and **Windows SDK `dxc`**.

```powershell
# 1. Clone the repository
git clone https://github.com/NAJEMWEHBE/nohitch.git
cd nohitch

# 2. Check your PC (VC++ runtime, DirectX 12, pagefile, overlays, HAGS, folders)
node tools/setup-doctor.mjs

# 3. Install Control Deck packages, build its front end, and run the verification gate
cd app
npm ci
npm run build
cd ..
node tools/verify-all.mjs

# 4. Build the Runtime (larp.exe) and the Control Deck, as .github/workflows/release.yml does
cargo build --release --locked -p larp
cargo build --release --locked --manifest-path app/src-tauri/Cargo.toml --features tauri/custom-protocol

# 5. The Control Deck looks for nohitch-runtime.exe beside its own .exe
Copy-Item target\release\larp.exe app\src-tauri\target\release\nohitch-runtime.exe
```

Without `--features tauri/custom-protocol` the Control Deck builds in dev mode and loads a localhost URL instead of the bundled `app/dist`. To point the Control Deck at a Runtime elsewhere, set `NOHITCH_RUNTIME_EXE`.

For full walkthroughs, see the **[Easy Install & Play Guide](docs/EASY-INSTALL-AND-PLAY-GUIDE.md)** and **[Settings & Tuning Guide](docs/SETTINGS-AND-TUNING-GUIDE.md)**.

---

## Repository Layout

| Path | Purpose |
| :--- | :--- |
| `crates/*` & `apps/larp` | Core Rust D3D12 / DXIL / DXR / HLE compatibility runtime (`larp.exe`) |
| `shaders/replace/` | Folder and rules for hand-written HLSL SM 6.6 replacement shaders (none ship today; see its `README.md`); `nohitch_slots.hlsli` is generated at build time by `apps/larp/build.rs` |
| `app/` | Pit-Wall desktop Control Deck (React 19 + TypeScript + Tauri v2 backend, 10-language i18n) |
| `site/index.html` | Project page with the v1.2.0 overview and hardware picker |
| `tools/` & `scripts/` | `setup-doctor`, `profile-cli`, `diag-bundle`, `shader-audit`, `cross-vendor-audit`, `compat-tracker`, `privacy-check`, `fps-ab-launch`, `parse-fps-log`, `parse-xperf`, `package-nohitch.ps1`, `Verify-NoHitchRelease.ps1` |
| `assets/` | Pit-Wall vector identity (`nohitch-logo.svg`, `nohitch-banner.svg`) and default `bindings.ini` |
| `docs/` & `COMPATIBILITY.md` | Install & tuning guides, code-signing guide, compatibility registry (`docs/compatibility.json`), ADRs (`docs/adr/`), `GLOSSARY.md`, `CHANGELOG.md` |

---

## Habits Borrowed From Other Projects & Review Guide

NoHitch borrows working habits from these open-source graphics and compatibility projects:

| Reference Project | Habit | How NoHitch Applies It |
| :--- | :--- | :--- |
| **[RPCS3](https://github.com/RPCS3/rpcs3)** | Clear hardware demands, clean-room legal boundary, and navigation from the README top. | Clean-room notice, quick nav bar, and hardware tiers. |
| **[shadPS4](https://github.com/shadps4-emu/shadPS4)** | Onboarding and structured issue intake. | Quick start, First-Run Quick Guide, project-page hardware picker, and [Hardware Report](.github/ISSUE_TEMPLATE/hardware_report.yml) form. |
| **[DXVK](https://github.com/doitsujin/dxvk)** | Driver/GPU bug templates, environment-variable logging, and focused subsystem commits. | GPU/driver fields in the [Bug Report](.github/ISSUE_TEMPLATE/bug_report.yml), `Setup Doctor`, and scoped commits. |
| **[Xenia Canary](https://github.com/xenia-canary/xenia-canary)** | Status badges, experimental caveats, and reproducible build instructions. | Build steps copied from the release workflow and a *"What Is Measured"* section. |
| **[Dolphin](https://github.com/dolphin-emu/dolphin)** | Long-term documentation (ADRs, guides) and regression testing. | `docs/adr/`, `GLOSSARY.md`, `tools/bench-harness.mjs`, and automated tests in CI. |

### 5-Point Checklist to Review This Repo

1. **Privacy & Clean-Room Hygiene:** Run `node tools/privacy-check.mjs` (it should report no personal paths, secrets or keys in tracked files) and check that `LICENSE` is the unmodified GNU GPL-3.0.
2. **Shader & Cross-Vendor Static Checks:** Run `node tools/shader-audit.mjs` and `node tools/cross-vendor-audit.mjs`. These are static checks of the shader sources and presets, not hardware runs.
3. **Verification Gate:** Run `npm ci` inside `app/`, then `node tools/verify-all.mjs` (privacy, shader audit, CLI tools, Control Deck tests, and production build).
4. **Rust Tests:** Run `cargo test --workspace` and `cargo test --manifest-path app/src-tauri/Cargo.toml`. CI runs clippy with `-D warnings` on the Control Deck only.
5. **Measured Claims Only:** Check that every number in `README.md` has a recorded measurement in the repo, and that tested and untested hardware are kept apart.

---

## Upstream Credits (GPL-3.0-or-later)

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and contributors — original base of the compatibility runtime (GPL-3.0-or-later).
- **[XCL](https://github.com/ivall/xcl)** by ivall and contributors (GPL-2.0-only) — used upstream as a behavioral reference; fixes were written anew in VIctory's code.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and contributors (GPL-3.0) — upstream source of mouse/keyboard bindings and 1:1 look hooks (`v2026.12.04.01`).

## Third-Party Components

- **Overlay font**: the performance overlay and the in-game menus use NoHitch's own 5×9 pixel font (`crates/larp-gpu/src/overlay/font.rs`), drawn for this project and shipped under its GPL-3.0-or-later licence. No third-party font is bundled.
- **[SDL](https://www.libsdl.org/)** (Simple DirectMedia Layer) 3 by Sam Lantinga and contributors, zlib licence. `nohitch-runtime.exe` loads `SDL3.dll` from its own folder to read DualShock 4 and DualSense pads. The v1.2.0 portable ZIP ships the official Windows x64 `SDL3.dll` there, with its licence as `licenses/SDL3-LICENSE.txt`; the pinned version and SHA-256 are in `.github/workflows/release.yml`.
- **[AMD FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK)** runtime by Advanced Micro Devices, MIT licence (the SDK's `license.md` lists these DLLs under MIT). The v1.2.0 portable ZIP ships `amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_upscaler_dx12.dll` and `amd_fidelityfx_framegeneration_dx12.dll` in `fidelityfx\` beside `nohitch-runtime.exe`, with the licence as `licenses/FidelityFX-LICENSE.md`; the Control Deck sends that folder as `LARP_FSR_PATH` for FSR upscaling and FSR frame generation. The pinned SDK commit and each file's SHA-256 are in `.github/workflows/release.yml`.
- **[NVIDIA Streamline](https://github.com/NVIDIA-RTX/Streamline)** and DLSS frame generation by NVIDIA: not shipped in the zip, because the DLSS binaries' licence does not allow it in an open-source release ([ADR 0006](docs/adr/0006-frame-generation-runtimes.md)). On an NVIDIA RTX card, the Control Deck's Auto-Detect offers **Get NVIDIA frame generation files** (on RTX 20 and 30 cards **Get NVIDIA DLSS upscaler files**, as there they bring the DLSS upscaler only): on your click, after showing the size (276 MB), it downloads NVIDIA's official Streamline 2.14.16 release from NVIDIA's GitHub, checks its pinned SHA-256 and puts the files and NVIDIA's licences in `streamline\` in the Deck's state folder. You accept NVIDIA's licence for those files.

---

## Contributing & License

- Read **[CONTRIBUTING.md](CONTRIBUTING.md)** for build checks and commit guidelines, and **[SECURITY.md](SECURITY.md)** for what goes over the network and what the tools scrub.
- Licensed under **GNU GPL-3.0-or-later** — see [LICENSE](LICENSE).
