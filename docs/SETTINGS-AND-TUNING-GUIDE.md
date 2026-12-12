# NoHitch: All-Settings & Hardware Troubleshooting Field Guide

> **Status (v1.2.0):** when you press Launch, the Control Deck sends up to nine settings to the Runtime: compile workers, commit reserve, pipeline pre-warm mode (`smart`, `full`, or `on_demand`), target FPS, upscaler (off, DLSS or FSR), upscaler quality and DLSS frame generation (both only with DLSS or FSR on), sub-render workers, and DRED (only when Always On). Everything else it shows is marked **Not wired yet** and is not sent. Your settings are saved and come back when the Deck reopens.

**Auto-Detect** (**Detect my hardware**, on Compact Play and at the top of All Settings) reads your graphics card, video memory, system memory, processor and display, then proposes a value for each of the nine settings with its reason, tagged **Certain** or **Estimate**. Nothing changes until you press Apply, and only the ticked rows change. Values you set by hand start unticked, and Target FPS waits for your G-SYNC or FreeSync answer when the answer changes it. A value the detected card cannot run (DLSS on AMD or Intel) is shown ticked and locked, with its reason, because Apply must change it. Frame generation ticks together with the upscaler and the FPS target (with frame generation on, the target is the game's own rate, half the cap). Without Auto-Detect the Deck starts on the **60 FPS Locked** preset with the NVIDIA vendor selected, and you pick the vendor yourself.
Change a knob only when a symptom in section 6 points to it.

NoHitch has had one short play-test with a game, on a development build ([first play-test](PLAYTEST-2026-12-12.md)); the v1.1.0 download has not been played yet. AMD Radeon and Intel Arc pass static checks only and are untested on hardware.

## 1. How to use this guide

1. Find your GPU family in section 2.
2. Check the VRAM and RAM notes in section 3.
3. Match your monitor in section 4.
4. Something wrong? Go straight to the matrix in section 6.

## 2. GPU vendor profiles

| Setting | NVIDIA RTX 20–50 | AMD Radeon RX 6000–9000 | Intel Arc A / B |
|---|---|---|---|
| Runtime upscaler | DLSS or FSR | FSR | FSR, or the title's own (no XeSS) |
| Frame generation | DLSS frame gen (RTX 40 and 50); FSR frame gen **Not wired yet** | FSR frame gen **Not wired yet** | FSR frame gen **Not wired yet** |
| Latency | NVIDIA Reflex (NVIDIA cards only) | — | — |
| Descriptor heap capacity | 1M descriptors | 2M descriptors | 2M descriptors |
| Host descriptor window | `[606783, 1000000)` | `[606783, 1000000)` | `[606783, 1000000)` |

The Runtime's upscaler setting offers `off`, `dlss` and `fsr` (`crates/larp-game/src/settings.rs`). The Runtime also takes FSR frame generation (`LARP_FRAME_GENERATOR=fsr`), but the Control Deck only ever sends `dlss` for it (`app/src/contracts/launch.ts`), so FSR frame generation is **Not wired yet** from the Deck. FSR frame generation has not been measured on any card. DLSS frame generation needs an NVIDIA RTX 40 or 50 card.

**RTX 20 and 30:** DLSS upscaling and Reflex are available; DLSS Frame Gen requires RTX 40 or newer. FSR frame generation: **Not wired yet** in the Deck.

**One host window for everyone.** Every vendor keeps host-visible descriptors in the
same range, `[606783, 1000000)` (with `606782` as the title null slot), so a
replacement shader would use the same slot numbers on every vendor. No replacement shaders
ship today: every title program runs as the translator gives it. On AMD and Intel the
shared window passes static checks; it is untested on that hardware.

**DLSS on AMD and Intel.** DLSS and DLSS Frame Gen run only on NVIDIA RTX hardware. On
AMD and Intel use FSR upscaling (on Intel, or the title's own upscaler); FSR frame
generation is **Not wired yet** in the Deck. In the Control Deck, picking AMD or Intel switches DLSS to FSR, which the
Runtime takes (`LARP_UPSCALER=fsr`). XeSS is listed with no Runtime support yet and is
not sent.

## 3. VRAM & system RAM knobs

### VRAM placement cap

The Runtime places its copies of title data only while card memory in use stays under
four fifths of the budget DXGI reports. With frame generation on and a budget under
10 GiB, it keeps a further 512 MiB free for the upscaler and frame generation. There is
no other reserve, and no setting for it.

### Commit budget & Pipeline Compilation pre-warm

Pipeline Compilation runs on worker threads, and each active driver compile consumes
Windows commit memory. The Runtime holds concurrent compiles to **1 per 512 MiB of free
Windows commit above the configured commit reserve** (`LARP_COMMIT_RESERVE_GB`, default 2 GiB,
at least one slot). It reads free commit (cached at 100 ms intervals), not installed RAM, and
skips warm-cached pipelines via the in-memory Pipeline Pack index before taking a compile slot.

| Knob | Meaning | When to change |
|---|---|---|
| `LARP_PREWARM_MODE` | Startup pre-warm policy: `smart` (default: Played Set graphics/compute + drawn quad-mask variants at menu/world load, unplayed compute first in background tail), `full` (all pipelines up front), or `on_demand` (zero menu hold) | Pick `full` if you prefer waiting once for zero first-time in-game hitches; pick `on_demand` for instant menu boot |
| `LARP_COMMIT_RESERVE_GB` | Windows commit headroom kept free during parallel compiles (1 to 32 GiB; default 2 GiB, Auto-Detect uses 6 GiB on ≤16 GB RAM and 4 GiB above) | Raise to `6` or `8` on tight 16 GB PCs if other apps run alongside the title |
| `LARP_PIPELINE_WORKERS` | Caps total background PSO compile workers (1 to 24) | Lower if you want less CPU use during initial compilation |

Fewer workers or a higher commit reserve may make cold compilation slower.

### CleanOnly sparse tiled-UMA page manager (prototype)

A 64 KiB sparse page manager with **CleanOnly** eviction is built and unit-tested, but
the Runtime does not use it yet. It is not a setting.

## 4. Frame pacing & display knobs

### Refresh rates

NoHitch reads display modes from DXGI with their refresh as a fraction (`num / den`),
so 59.94 Hz stays `60000 / 1001` instead of being rounded to 60. The frame pacer runs on
a fixed grid of whole microseconds. It has not been tested on a TV.

| Display | Rate as a fraction | Notes |
|---|---|---|
| 59.94 Hz | 60000 / 1001 | TVs and broadcast-style panels |
| 60 Hz | 60 / 1 | Standard monitors |
| 120 Hz | 120 / 1 | 120 Hz TVs and laptops |
| 144 Hz | 144 / 1 | Common gaming monitors |
| 240 Hz | 240 / 1 | Competitive monitors |

If your display reports 59.94 Hz, do not force 60 Hz: the 0.06 frames-a-second
difference may give one repeated or dropped frame about every 17 seconds.

### VRR tearing vs sync interval

| Your display | Sync interval | Tearing flag | Possible result |
|---|---|---|---|
| G-SYNC / FreeSync / VRR on | 0 | Allowed | VRR follows each frame; lowest latency |
| Fixed refresh, no VRR | 1 | Off | Classic V-Sync; no tearing, slightly more latency |
| NVIDIA with DLSS Frame Gen | Managed by Reflex | Managed by Reflex | Do not override |

**Auto-Detect's FPS cap** follows your answer to "Is G-SYNC or FreeSync on for this display?": with VRR on, or Not sure, it caps 3 FPS under the refresh rate (lower still from 240 Hz up) so VRR stays engaged; with VRR off, it caps at the refresh rate. With DLSS frame generation on, the cap sent is the game's own rate, half of that, because frame generation doubles it on screen. The FPS row stays unticked until you answer, because a cap under the refresh rate repeats frames on a fixed-refresh display. On the safe fallback (no graphics card confirmed) the answer changes nothing, so the row is not held.

### HAGS for NVIDIA Frame Gen

DLSS Frame Gen requires **Hardware-accelerated GPU scheduling (HAGS)** enabled:
Windows Settings > System > Display > Graphics > Default graphics settings > restart PC.
Without HAGS, DLSS Frame Gen is not available.

## 5. Audio & storage knobs

| Area | What NoHitch does | What you should do |
|---|---|---|
| XMA audio framer | Stateful framing with reusable scratch and pinned heap guards | Nothing to set. |
| DirectStorage staging | Fixed 64 MiB power-of-two staging pool + O(log N) in-flight index | Install on an NVMe or SATA SSD for faster streaming. |
| Shader caches | The Runtime's cache is `%LOCALAPPDATA%\larp\cache\shaders`. The Control Deck's cache button clears this folder; it refuses while the Runtime runs or when the folder overlaps the save, data or Deck state folder. | Safe to clear; shaders are compiled again on the next start. |
| Saves folder | The Control Deck's cache button refuses a cache folder that overlaps the save folder | Keep saves separate from any shader cache folder. |

**Safety rules for folders**

1. Shader cache and saves stay in separate folders. Always.
2. The Control Deck's cache button refuses a cache folder that is equal to, nested in, or contains the save folder.
3. Never place NoHitch or its shader cache inside OneDrive or `Program Files`.

## 6. Fast troubleshooting matrix

| Symptom | Possible cause | One-step fix |
|---|---|---|
| Stutter for the first minutes after a fresh install or driver update | Shaders compiling on demand | Let the first compile pass finish, then play. |
| `DXGI_ERROR_DEVICE_HUNG` or `DEVICE_REMOVED` | GPU overclock, unstable driver, or VRAM pressure | Remove GPU overclock and clean-install the latest driver. |
| Crash or pagefile warning on a 16 GB PC during the first compile pass | System commit headroom exhausted | Set `LARP_PIPELINE_WORKERS=2` and set Windows pagefile to System Managed. |
| Crash or black screen with an overlay open | Third-party overlay hook conflict | Disable extra recording/chat/FPS overlays, then re-enable one by one. |
| No DLSS on AMD or Intel | DLSS needs an NVIDIA RTX card | Use FSR upscaling (Intel: or the title's own upscaler; there is no XeSS). FSR frame generation is **Not wired yet** in the Deck. |
| DLSS Frame Gen unavailable on RTX 40/50 | HAGS may be off | Enable HAGS (section 4) and restart Windows. |
| Hitch every ~17 s on a TV | Forced 60 Hz on a 59.94 Hz display | Use the display's native 59.94 Hz mode. |
| Hitches when spinning the camera on 8 GB VRAM | VRAM budget saturated | Drop textures one step. |
| Need to report an issue cleanly | Unknown fault | Export a scrubbed diagnostic bundle (section 7). |

## 7. Exporting a diagnostic bundle

The ZIP has no `tools\` folder, so run this from a GitHub clone of NoHitch:

```powershell
node tools/diag-bundle.mjs
```

The tool gathers telemetry, stall diagnostics, and the active tuning profile. Before
writing, it replaces Windows user-profile paths (including names with spaces), UNC
network paths, this PC's hostname and username, IPv4 addresses, e-mail addresses, and
known token formats (GitHub, AWS, Google API and `sk-` keys, `Bearer` tokens). Other
secrets are not matched, so read the bundle before you share it.

## 8. Defaults at a glance

| Knob | Default |
|---|---|
| VRAM placement cap | Four fifths of the budget; 512 MiB more kept free only with frame generation on and a budget under 10 GiB |
| DirectStorage staging pool | 64 MiB |
| Descriptor heap | 1M (NVIDIA) / 2M (AMD, Intel) |
| Host descriptor window | `[606783, 1000000)` |
| `LARP_PIPELINE_WORKERS` | Three quarters of the CPU's logical threads (2 to 24); concurrent compiles: 1 per free GiB of commit above a 2 GiB reserve |
| `LARP_SAMPLER_MIP_BIAS` | `auto` (`log2(render/output) - 1.0` floor on wrap/mirror mipmapped linear/anisotropic host samplers when DLSS/FSR upscales); accepts `auto`, `off`, or a float (`-16.0`..`15.99`) |
| `LARP_ANISOTROPY` | `auto` (preserve title filter and anisotropy); accepts `auto` or an integer floor `2`..`16` |
