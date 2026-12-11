# NoHitch: Easy Install and Play Guide

About one minute to get running. Short steps. Skip what you don't need.

---

## 1. 60-Second Portable Install

1. Download `NoHitch-<ver>-win64.zip`.
2. Right-click the zip, choose **Properties**, tick **Unblock** if you see it, then click **OK**.
3. Unzip it to a plain folder, for example `C:\Games\NoHitch`.
   - **Not** inside OneDrive. Sync can lock files while NoHitch is using them.
   - **Not** inside Program Files. Windows blocks apps from writing there.
4. Open the folder and run **NoHitch Control Deck**.
5. Check the **Preflight Health** panel:
   - **All green:** you're ready. Go to section 3.
   - **Any yellow or red:** run the Setup Doctor (section 2).

> NoHitch is portable: there's no installer. To remove it, delete the folder.

---

## 2. One-Click Setup Doctor

Open a terminal in the NoHitch folder and run:

    node tools/setup-doctor.mjs

You need Node.js installed (the LTS version from nodejs.org). The Doctor only checks and reports.

| Check | What it looks for | If it fails |
|---|---|---|
| **VC++ Runtime** | Microsoft Visual C++ Redistributable (x64) | Install the latest x64 package from Microsoft. |
| **DirectX 12** | GPU and driver support DirectX 12 | Update your graphics driver. |
| **Pagefile headroom** | Enough virtual memory on 16 GB RAM PCs | Set the pagefile to **System managed size**. |
| **HAGS** | Hardware-Accelerated GPU Scheduling is on (needed for DLSS Frame Generation) | Turn it on (path below), then restart. |
| **Overlay conflicts** | Other overlays hooking the game (chat, recording, FPS counters) | Close or disable the extra overlays. |
| **Save-folder isolation** | NoHitch's own data folder is kept apart from your saves | Move the NoHitch folder somewhere separate. |

**Turn on HAGS:** Settings → System → Display → Graphics → **Advanced graphics settings** → Hardware-accelerated GPU scheduling → **On** → restart.

Run the Doctor again after any fix. Then reopen Control Deck and confirm Preflight Health is green.

---

## 3. Picking Your GPU Profile

Not sure what GPU you have? Open **Task Manager → Performance → GPU**. The name is top right.

| Your GPU | Choose this profile | Upscaling and pacing |
|---|---|---|
| **NVIDIA RTX 20 / 30 series** | NVIDIA RTX | DLSS upscaling with monotonic QPC pacing (DLSS Frame Gen requires RTX 40/50). |
| **NVIDIA RTX 40 / 50 series** | NVIDIA RTX | DLSS upscaling plus optional DLSS Frame Generation (needs HAGS on). |
| **AMD Radeon RX 6000 / 7000 / 9000** | AMD Radeon RDNA | FSR 3.1 upscaling with VRR Tearing and monotonic QPC pacing. |
| **Intel Arc A / B series** | Intel Arc | XeSS upscaling with VRR Tearing and monotonic QPC pacing. |

### Only 16 GB of RAM?

Also turn on **Low-Commit Safe Compile** mode.

- It keeps memory use lower while shaders compile, so the PC doesn't run out.
- The first load can take longer. Later loads are normal.
- Leave it off if you have 32 GB or more.

---

## 4. Compact Play vs Pit-Wall Bay

Control Deck has two views. Play in one, tune in the other.

| | **Compact Play** | **Pit-Wall Bay** |
|---|---|---|
| **Use it for** | Playing | Tuning and checking |
| **What you see** | A clean quick-launch screen | Full panel: 60 Hz scope, settings, diagnostics |
| **While gaming** | **0 Hz**: paused while hidden | Live when open |

### Why 0 Hz matters

When hidden behind your game, NoHitch stops refreshing completely.

That keeps zero overhead on your game and protects **DXGI Independent Flip**, the fastest, lowest-latency way Windows shows game frames. A busy overlay can knock a game off that path. NoHitch won't.

### Two buttons worth knowing

- **Revert all to Stock Baseline:** one click puts every setting NoHitch changed back to how it was before.
- **Stall Diagnostics:** records each hitch with its time and burst count so you can see when and why it happened.

> **Rule of thumb:** play in Compact Play. Open Pit-Wall Bay only when tuning or checking telemetry.

---

## 5. Fast Troubleshooting

| Problem | Fix |
|---|---|
| **"Windows protected your PC"** pop-up | Click **More info → Run anyway**, only for a zip from the official NoHitch release. |
| **App won't start, or files look blocked** | Delete the folder, **Unblock** the zip in its Properties, and unzip again. |
| **"VCRUNTIME140.dll was not found"** | Install the latest Microsoft Visual C++ Redistributable (x64) and restart. |
| **"Access denied" or settings won't save** | Move NoHitch out of OneDrive and Program Files, or allow it in Windows Security → Ransomware protection. |
| **"'node' is not recognized"** | Install Node.js LTS from nodejs.org, then close and reopen the terminal. |

Still stuck? Run the Setup Doctor (`node tools/setup-doctor.mjs`) and check the action list it prints.
