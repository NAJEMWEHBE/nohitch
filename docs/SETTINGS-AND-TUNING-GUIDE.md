# NoHitch: All-Settings & Hardware Troubleshooting Field Guide

> **Status (v1.0.2):** the Runtime reads only the compile-worker cap from these settings today. The other settings are saved and shown, and the Control Deck marks them **Not wired yet** until the Runtime reads them.

NoHitch picks safe defaults for your GPU, VRAM, and RAM on first launch.
Change a knob only when a symptom in section 6 points to it.

## 1. How to use this guide

1. Find your GPU family in section 2.
2. Check your VRAM and RAM tier in section 3.
3. Match your monitor in section 4.
4. Something wrong? Go straight to the matrix in section 6.

## 2. GPU vendor profiles

| Setting | NVIDIA RTX 20–50 | AMD Radeon RX 6000–9000 | Intel Arc A / B |
|---|---|---|---|
| Upscaler | DLSS | FSR 3 | XeSS |
| Frame generation | DLSS Frame Gen (RTX 40 and 50) | Removed by NoHitch | Removed by NoHitch |
| Latency / pacing | DLSS Frame Gen + Reflex | VRR tearing + adaptive waitable timer | VRR tearing + adaptive waitable timer |
| Descriptor heap capacity | 1M descriptors | 2M descriptors | 2M descriptors |
| Host descriptor window | `[606783, 1000000)` | `[606783, 1000000)` | `[606783, 1000000)` |

**RTX 20 and 30:** DLSS upscaling and Reflex work; DLSS Frame Gen requires RTX 40 or newer.

**One host window for everyone.** Every vendor keeps host-visible descriptors in the
same range, `[606783, 1000000)` (with `606782` as the title null slot). The layout is
identical on all GPUs, so all 85 replacement shaders run cleanly across NVIDIA, AMD, and
Intel without hardcoded vendor slot conflicts.

**Why DLSS and Frame Gen vanish on AMD and Intel.** DLSS and DLSS Frame Gen run only on
NVIDIA RTX hardware. On AMD and Intel GPUs NoHitch strips both options automatically and
routes upscaling to FSR 3 (AMD) or XeSS (Intel). The menu only shows what your card can
actually run. This is intended.

## 3. VRAM & system RAM knobs

### VRAM headroom shield

NoHitch reserves a dynamic VRAM headroom floor (512 MiB minimum) so the driver does not
evict active render targets mid-frame.

| VRAM | Shield floor | What to expect |
|---|---|---|
| 8 GB | 512 MiB (keep) | Texture pool trims first. Use High textures, not Ultra. |
| 10–12 GB | 512 MiB (keep) | Ultra textures fit at 1440p. Watch 4K with ray tracing. |
| 16 GB+ | 512 MiB (default) | Plenty of room. Lowering the shield gains little. |

### 16 GB RAM commit budget (PSO compile throttle)

Shader pipeline (PSO) compiles run on worker threads, and each active compile consumes
Windows commit memory. NoHitch automatically holds concurrent compiles to **1 per GiB of
available Windows commit above a 2 GiB safety reserve**, so 16 GB RAM PCs stay stable.

| Knob | Meaning | When to change |
|---|---|---|
| `LARP_PIPELINE_WORKERS` | Caps total background PSO compile workers | Set to `2` if you see pagefile pressure during first-boot compile |

Fewer workers means a slightly slower first boot, never a slower game afterwards.

### CleanOnly sparse tiled-UMA page budget

NoHitch's sparse 64 KiB page manager defaults to **CleanOnly** eviction: it only reclaims
unmodified cold tiles and never drops dirty guest memory or GPU-pinned command-list tiles.

## 4. Frame pacing & display knobs

### Rational refresh rates

NoHitch stores monitor refresh as an exact fraction (`num / den`), so pacing never drifts
over long sessions.

| Display | Exact rate | Notes |
|---|---|---|
| 59.94 Hz | 60000 / 1001 | TVs and broadcast-style panels |
| 60 Hz | 60 / 1 | Standard monitors |
| 120 Hz | 120 / 1 | 120 Hz TVs and laptops |
| 144 Hz | 144 / 1 | Common gaming monitors |
| 240 Hz | 240 / 1 | Competitive monitors |

If your display reports 59.94 Hz, do not force 60 Hz: the 0.06 Hz mismatch causes one
dropped cadence hitch roughly every 17 seconds.

### `max_catchup`

How many frame intervals the pacer may catch up after a hitch before rebasing cleanly.

| Value | Feel | Use for |
|---|---|---|
| `0` | Lowest latency; no catch-up burst | Competitive play |
| `1`–`2` | Smooth recovery, tiny latency cost | Default for most players |

### VRR tearing vs sync interval

| Your display | Sync interval | Tearing flag | Result |
|---|---|---|---|
| G-SYNC / FreeSync / VRR on | 0 | Allowed | VRR matches each frame; lowest latency |
| Fixed refresh, no VRR | 1 | Off | Classic V-Sync; no tearing, slightly more latency |
| NVIDIA with Frame Gen | Managed by Reflex | Managed by Reflex | Do not override |

### HAGS for NVIDIA Frame Gen

DLSS Frame Gen requires **Hardware-accelerated GPU scheduling (HAGS)** enabled:
Windows Settings > System > Display > Graphics > Default graphics settings > restart PC.
Without HAGS, Frame Gen stays disabled.

## 5. Audio & storage knobs

| Area | What NoHitch does | What you should do |
|---|---|---|
| XMA audio framer | Stateful O(N) framing with reusable scratch and pinned heap guards | Nothing. Audio runs without per-frame heap churn or use-after-free races. |
| DirectStorage staging | Fixed 64 MiB power-of-two staging pool + O(log N) in-flight index | Install on an NVMe or SATA SSD for best streaming speed. |
| Shader cache | Lives in its own isolated folder | Safe to clear; the next boot recompiles cleanly. |
| Saves folder | Strictly isolated; NoHitch refuses overlapping or nested cache/save paths | Keep saves separate from the shader cache folder. |

**Safety rules for folders**

1. Shader cache and saves stay in separate folders. Always.
2. Clearing the derived shader cache never touches save files.
3. Never place NoHitch or its shader cache inside OneDrive or `Program Files`.

## 6. Fast troubleshooting matrix

| Symptom | Likely cause | One-step fix |
|---|---|---|
| Stutter for the first minutes after a fresh install or driver update | Shaders compiling on demand | Let first-boot PSO prewarm finish, then play. |
| `DXGI_ERROR_DEVICE_HUNG` or `DEVICE_REMOVED` | GPU overclock, unstable driver, or VRAM pressure | Remove GPU overclock and clean-install the latest driver. |
| Crash or pagefile warning on a 16 GB PC during first boot | System commit headroom exhausted | Set `LARP_PIPELINE_WORKERS=2` and set Windows pagefile to System Managed. |
| Crash or black screen with an overlay open | Third-party overlay hook conflict | Disable extra recording/chat/FPS overlays, then re-enable one by one. |
| No DLSS or Frame Gen on AMD or Intel | Intended: NVIDIA-only features are stripped | Use FSR 3 (AMD) or XeSS (Intel) in the upscaler menu. |
| Frame Gen greyed out on RTX 40/50 | HAGS is off | Enable HAGS (section 4) and restart Windows. |
| Hitch every ~17 s on a TV | Forced 60 Hz on a 59.94 Hz display | Use the monitor's native 59.94 Hz rational mode. |
| Hitches when spinning the camera on 8 GB VRAM | VRAM budget saturated | Drop textures one step; keep the 512 MiB headroom shield. |
| Need to report an issue cleanly | Unknown fault | Export a scrubbed diagnostic bundle (section 7). |

## 7. Exporting a diagnostic bundle

Run from the NoHitch folder:

```powershell
node tools/diag-bundle.mjs
```

The tool gathers telemetry, stall diagnostics, and the active tuning profile while
scrubbing personal paths, usernames, hostnames, IP addresses, emails, and tokens before
writing.

## 8. Defaults at a glance

| Knob | Default |
|---|---|
| VRAM headroom shield floor | 512 MiB |
| DirectStorage staging pool | 64 MiB |
| Descriptor heap | 1M (NVIDIA) / 2M (AMD, Intel) |
| Host descriptor window | `[606783, 1000000)` |
| `max_catchup` | `0` (competitive) / `1`–`2` (balanced) |
| `LARP_PIPELINE_WORKERS` | Auto (1 concurrent compile per GiB commit above 2 GiB reserve) |
