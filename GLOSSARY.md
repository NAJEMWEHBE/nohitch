# NoHitch

NoHitch is an independent open-source Windows compatibility **Runtime** and desktop **Control Deck** that aims to run console titles on Windows hardware while exposing live telemetry, safe tuning, and diagnostics. No game has been run through it yet, so how smoothly titles run is not measured.

## Language

### Core System

**Runtime**:
The core Windows execution and graphics translation engine built from the original open-source base that translates console instructions, OS calls, audio, and D3D12 rendering live onto the host PC.
_Avoid_: Emulator, wrapper, Vodka, binary

**Control Deck**:
NoHitch's pro-grade desktop application that launches the **Runtime**, displays live **Telemetry Frames**, manages **Tuning Profiles**, validates **Preflight Health**, and surfaces **Stall Diagnostics**.
_Avoid_: Launcher, frontend, GUI, dashboard

**Upstream Base**:
The clean GPL-3.0 original source snapshot (`cnf src_3 / 67a25de`) that serves as NoHitch's independent root commit, free of third-party fork history.
_Avoid_: Vodka base, fork parent, legacy branch

**Clean-Room Win**:
A performance, shader, graphics, or stability improvement designed from first principles or verified open-source lessons and accepted into NoHitch only after passing a reproducing test, a real measurement, and an independent code review.
_Avoid_: Cherry-pick, port, hack, tweak

### Shaders & Graphics

**Shader Translation**:
The automated conversion of a console shader program into validated Windows DXIL (Shader Model 6.6) with a matching host **Binding Interface**.
_Avoid_: Decompilation, shader hack, transpiler

**Pipeline Compilation**:
The host GPU driver step that turns translated shaders, a **Binding Interface**, and fixed-function graphics or compute state into a native D3D12 Pipeline State Object (PSO).
_Avoid_: Shader compilation (when referring to PSOs), PSO building, shader warmup

**Smart Pre-warm**:
The **Runtime** startup policy that holds the menu and world load only for the **Played Set** (graphics and compute) and drawn quad-mask variants while compiling unplayed compute and graphics pipelines in the background, paired with optional **Full Pre-warm** and **On-Demand** modes.
_Avoid_: Lazy compile only, partial cache, fast boot hack

**Played Set**:
The recorded set of graphics, mesh, and compute pipeline keys actually drawn or dispatched in prior sessions (seeded on a first run by a clean-room early-pipeline hash list) that **Smart Pre-warm** prioritizes ahead of unused permutations.
_Avoid_: Hot list, shader whitelist, menu cache

**Pipeline Pack**:
An append-only shard file paired with an in-memory index that stores compiled **Pipeline Compilation** blobs on disk without creating one file per pipeline.
_Avoid_: Blob folder, PSO dump, pipeline archive

**Shader Replacement**:
A hand-authored or repaired HLSL program compiled to DXIL that substitutes for a specific **Shader Translation** by hash without altering its **Binding Interface** (except declared **Ray Structure Views**). None ships today: every program runs as its **Shader Translation**.
_Avoid_: Shader mod, override, patch shader

**Binding Interface**:
The exact contract of user-data constants, descriptor tables, root views, static samplers, and **Ray Structure Views** that the **Runtime** binds for a shader program.
_Avoid_: Root layout, shader signature, slot map

**Ray Structure View**:
A host DXR acceleration structure (top-level or bottom-level BVH) bound to a shader program so inline ray queries trace real host geometry accurately.
_Avoid_: RT buffer, BVH handle, ray slot

**Precision Guard**:
An explicit floating-point invariance or quantization constraint (such as HLSL `precise`) that prevents compiler re-association from corrupting packed lighting, color, or particle math.
_Avoid_: Float hack, smoke fix, compiler flag

### Performance, Memory & Stability

**Commit Budget**:
The safe ceiling on Windows virtual commit charge enforced by the **Runtime** during parallel shader and pipeline compilation so background workers never trigger pagefile exhaustion or OS out-of-memory crashes.
_Avoid_: RAM cap, memory limit, pagefile guard

**Frame Pacing**:
The consistency of intervals between consecutive presented frames, judged primarily by 1% lows, 0.1% lows, and frametime variance rather than peak average FPS.
_Avoid_: Frame rate, FPS boost, smoothness

**Base Rate**:
The frames per second the title itself renders, before any frame generation adds frames. The first performance target is a Base Rate of 60.
_Avoid_: FPS (alone), real FPS, native FPS

**Shown Rate**:
The frames per second presented on screen, frame-generated frames included. With 2x frame generation it is about twice the **Base Rate**; the second target is a Shown Rate of 120 on top of a Base Rate of 60.
_Avoid_: FPS (alone), output FPS, FG FPS

**Freeze**:
A gap of 0.5 s or more with no frame presented during play, seen by the player as the picture stopping. A **Stall Diagnostic** records each one; a short dip in rate is not a Freeze.
_Avoid_: Stutter, hitch, lag

**Test Route**:
A fixed, short stretch of play (walking, turning the camera, a fight, fast driving, saving and loading) played the same way each time with the overlay on Detailed, so runs can be compared. A build passes when the route holds a **Base Rate** average of 60 or more, a 1% low of 50 or more, no **Freeze**, no audio glitch, and a sharp picture to the player's eye.
_Avoid_: Benchmark, test scene, playtest

**Telemetry Frame**:
A compact, lock-free snapshot emitted by the **Runtime** containing live frametime, CPU/GPU breakdown, shader compilation queue depth, VRAM and **Commit Budget** pressure, active **Upscaler Mode**, and watchdog state for the **Control Deck**.
_Avoid_: Metrics dump, perf log, stats blob

**Upscaler Mode**:
The upscaler answering the title's, as a **Tuning Profile** sets it: `off` (the title's own), `dlss` (NVIDIA DLSS) or `fsr` (AMD FSR), with optional DLSS or FSR frame generation. The Runtime has no XeSS.
_Avoid_: AA mode, scaler, AI frames

**Stall Diagnostic**:
A structured crash or hang capture triggered when rendering, shader compilation, or presentation stalls past threshold, capturing subsystem state, stack context, and display-surface health.
_Avoid_: Crash log, hang dump, watchdog text

**Frame Budget**:
The wall-clock time available per rendered frame to hold the target **Base Rate** (16.67 ms at a **Base Rate** of 60), split across CPU work, GPU execution, and **Frame Pacing** waits.
_Avoid_: Frametime limit, ms target, frame time ceiling

**CPU Flamegraph**:
A symbolicated stack-sampled breakdown of where host CPU time goes during gameplay (captured via Windows ETW / `wpr` + `xperf` against the release `.pdb`), used to rank hot functions before writing code.
_Avoid_: CPU trace, perf dump, call tree

**Frame Timeline**:
The **Runtime**'s 5-second per-stage timing report (`LARP_FRAME_TIMELINE=1`) that splits each frame across recording, translation, descriptors, barriers, submission, pacing, waits, heap-pass unwatched copies, and unattributed CPU time.
_Avoid_: Perf log, frame stats, timing dump

**Single-Variable A/B**:
A controlled comparison of two gameplay runs on the same **Test Route** where every runtime toggle is reset to baseline and exactly one switch or code change differs, judged against a ±3% noise band.
_Avoid_: Quick benchmark, multi-flag test, eyeballing FPS

### Control Deck & Workflow

**Tuning Profile**:
A named, reversible set of **Runtime** settings (target frame cap, **Upscaler Mode**, VRAM/commit guardrails, shader-cache path, and world-density dials) tailored to a specific hardware tier or play session.
_Avoid_: Preset, config file, ini

**Preflight Health**:
The automated pre-launch check run by the **Control Deck** verifying GPU driver, D3D12 Agility SDK, upscaler runtimes, DXC/shader replacement integrity, disk/pagefile headroom, and writable cache/save directories before launching the **Runtime**.
_Avoid_: Sanity check, startup scan, validator

### Input & Controls

**Input Mode**:
The player's choice of which input families drive gameplay in the **Runtime**: Auto (controller and keyboard & mouse both live), Controller Only, or Keyboard & Mouse Only.
_Avoid_: Control scheme, input priority

**Prompt Profile**:
The button-name and glyph family (PlayStation, Xbox, or PC Keyboard & Mouse) that the **Control Deck** and the **Quick Controls Overlay** use to show controls, chosen by the last device touched or locked by the player.
_Avoid_: Icon pack, glyph theme, controller UI

**Controls Guide**:
The **Control Deck** reference that lists every game action by group and shows the title's original Xbox prompt beside the player's active **Prompt Profile** binding.
_Avoid_: Keybind sheet, controls list, cheat sheet

**Keymap**:
The player's saved input preferences: keyboard & mouse slots per action, aim feel (sensitivities, Invert Y, Sprint Mode), and their **Input Mode** and **Prompt Profile** choices, which the **Runtime** reads live.
_Avoid_: Bindings file, config ini

**Quick Controls Overlay**:
The **Runtime**'s own in-game card that shows the **Controls Guide** for the active **Prompt Profile** on demand, plus a brief corner notice when the **Prompt Profile** changes.
_Avoid_: Controls HUD, button popup
