# NoHitch: Easy Install and Play Guide

Short steps. Skip what you don't need.

NoHitch has had one short play-test with a game, on a development build ([first play-test](PLAYTEST-2026-12-12.md)); the v1.1.0 download has not been played yet. AMD Radeon and Intel Arc pass static checks only and are untested on hardware.

---

## 1. Portable Install

1. Download `NoHitch-<ver>-win64.zip`.
2. Right-click the zip, choose **Properties**, tick **Unblock** if you see it, then click **OK**.
3. Unzip it to a plain folder, for example `C:\Games\NoHitch`.
   - **Not** inside OneDrive. Sync can lock files while NoHitch is using them.
   - **Not** inside Program Files. Windows blocks apps from writing there.
4. Open the folder and run **NoHitch Control Deck**.
5. Check the **Preflight Health** panel:
   - **All green:** the Control Deck's settings checks passed. Go to section 3.
   - **Any yellow or red:** fix what it names, or run the Setup Doctor (section 2).

> NoHitch is portable: there's no installer. To remove it:
>
> 1. Delete the NoHitch folder.
> 2. Delete `%LOCALAPPDATA%\NoHitch` (Control Deck state, logs and its shader cache).
> 3. Delete `%LOCALAPPDATA%\larp` (the Runtime's cache and data).
> 4. On NVIDIA cards the Runtime may have written a driver profile for its program (this needs administrator rights). It stays after the folders are gone. Remove it with NVIDIA Profile Inspector or the driver's own settings program.

---

## 2. Setup Doctor (needs a GitHub clone)

The ZIP has no `tools\` folder. To run the Setup Doctor, clone the repository from GitHub (or download its source code ZIP), open a terminal in that folder and run:

    node tools/setup-doctor.mjs

You need Node.js installed (the LTS version from nodejs.org). The Doctor only checks and reports.

| Check | What it looks for | If it fails |
|---|---|---|
| **VC++ Runtime** | Microsoft Visual C++ Redistributable (x64) | Install the latest x64 package from Microsoft. |
| **DirectX 12** | GPU and driver support DirectX 12 | Update your graphics driver. |
| **Pagefile headroom** | Enough virtual memory (commit) | Set the pagefile to **System managed size**. |
| **HAGS** | Hardware-Accelerated GPU Scheduling is on (needed for DLSS Frame Generation) | Turn it on (path below), then restart. |
| **Overlay conflicts** | Other overlays hooking the game (chat, recording, FPS counters) | Close or disable the extra overlays. |
| **Save-folder isolation** | NoHitch's own data folder is kept apart from your saves | Move the NoHitch folder somewhere separate. |

**Turn on HAGS:** Settings → System → Display → Graphics → **Advanced graphics settings** → Hardware-accelerated GPU scheduling → **On** → restart.

Run the Doctor again after any fix. Then reopen Control Deck and check Preflight Health.

---

## 3. Picking Your GPU Profile

Not sure what GPU you have? Press **Detect my hardware** in the Control Deck: it reads your GPU and proposes settings for it (see below). Or open **Task Manager → Performance → GPU**; the name is top right.

| Your GPU | Choose this vendor | Runtime upscaler options |
|---|---|---|
| **NVIDIA RTX 20 / 30 series** | NVIDIA RTX | DLSS or FSR. DLSS Frame Gen needs RTX 40/50. FSR frame generation: **Not wired yet** in the Deck. |
| **NVIDIA RTX 40 / 50 series** | NVIDIA RTX | DLSS or FSR, plus DLSS frame generation (needs HAGS on). FSR frame generation: **Not wired yet** in the Deck. |
| **AMD Radeon RX 6000 / 7000 / 9000** | AMD Radeon RDNA | FSR. FSR frame generation: **Not wired yet** in the Deck. Untested on AMD hardware. |
| **Intel Arc A / B series** | Intel Arc | FSR or the title's own upscaler. FSR frame generation: **Not wired yet** in the Deck. There is no XeSS. Untested on Arc. |

> **Where these come from:** the upscaler choices are the Runtime's own list (`off`, `dlss`, `fsr` in `crates/larp-game/src/settings.rs`; there is no XeSS entry). The Runtime also takes FSR frame generation (`LARP_FRAME_GENERATOR=fsr`), but the Control Deck only ever sends `dlss` for it, so from the Deck it is **Not wired yet**. None of these options has been measured with a game.

> **What is sent:** at launch the Control Deck sends up to nine settings: compile workers, commit reserve, pipeline pre-warm mode, target FPS, the upscaler (off, DLSS or FSR), its quality and DLSS or FSR frame generation (both only with DLSS or FSR on), sub-render workers, and DRED (only when Always On). Present mode and VRR are not sent (**Not wired yet**). Your settings are saved and come back when the Deck reopens.

### Let the Deck pick: Auto-Detect

1. Press **Detect my hardware**.
2. Read the setup sheet: each row shows your value, the recommended one and why. **Certain** means a hard fact about your hardware; **Estimate** means a rule of thumb you may want to adjust.
3. Pick **Performance**, **Balanced** or **Quality**, and answer **Is G-SYNC or FreeSync on for this display?** Target FPS stays unticked until you answer, where the answer changes it.
4. Untick any row you want to keep as it is, then press **Apply**. Only ticked rows change; values you set by hand start unticked. Frame generation ticks together with the upscaler and the FPS target. A value your card cannot run (DLSS on AMD or Intel) is ticked and locked, with its reason, because Apply must change it.

### Only 16 GB of RAM?

You can pick the **Low-Commit Safe Compile** profile.

- It sends a lower compile-worker cap (4) to the Runtime at launch.
- The Runtime also limits compiles on its own: one slot per 512 MiB of free Windows commit above the configured commit reserve (default 2 GiB, recommended 6 GiB on 16 GB PCs; `effective_compile_slots` in `crates/larp-gpu/src/pipeline/make.rs`).
- The first load may take longer. How much longer has not been measured.

---

## 4. Compact Play vs Pit-Wall Bay

Control Deck has two views. Play in one, tune in the other.

| | **Compact Play** | **Pit-Wall Bay** |
|---|---|---|
| **Use it for** | Playing | Tuning and checking |
| **What you see** | A clean quick-launch screen | Full panel: scope, settings, diagnostics |
| **While gaming** | Graphs pause while the Deck is hidden or after Launch | Same |

With no Runtime attached, the graphs show a demo, not your PC.

### What pausing does

When the Control Deck is hidden, or after you press Launch, its graphs stop redrawing. The Deck still checks once a second whether the Runtime is running.

The aim is to keep the Deck's own work small while you play, so it does not get in the way of **DXGI Independent Flip**, the low-latency way Windows shows game frames. This has not been measured.

### Two buttons worth knowing

- **Revert all to Stock Baseline:** applies the Stock Baseline preset. It is not an undo of your earlier changes, and it does not remove the NVIDIA driver profile (see section 1).
- **Stall Diagnostics:** while the Runtime is live, shows recent long frames with their time and a possible cause. There is no burst count for live data; the inject buttons on that page are a demo.

> **Rule of thumb:** play in Compact Play. Open Pit-Wall Bay only when tuning or checking telemetry.

---

## 5. Fast Troubleshooting

| Problem | Fix |
|---|---|
| **"Windows protected your PC"** pop-up | Click **More info → Run anyway**, only for a zip from the official NoHitch release. |
| **App won't start, or files look blocked** | Delete the folder, **Unblock** the zip in its Properties, and unzip again. |
| **"VCRUNTIME140.dll was not found"** | Install the latest Microsoft Visual C++ Redistributable (x64) and restart. |
| **"Access denied"** | Move NoHitch out of OneDrive and Program Files, or allow it in Windows Security → Ransomware protection. |
| **"'node' is not recognized"** | Install Node.js LTS from nodejs.org, then close and reopen the terminal. |

Still stuck? From a GitHub clone, run the Setup Doctor (`node tools/setup-doctor.mjs`) and check the action list it prints.
