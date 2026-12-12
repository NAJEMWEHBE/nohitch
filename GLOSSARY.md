# NoHitch

NoHitch is an independent open-source Windows/RTX compatibility runtime and desktop control deck that aims to run console titles on Windows hardware while exposing live telemetry, safe tuning, and diagnostics. No game has been run through it yet, so how smoothly titles run is not measured.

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

**Telemetry Frame**:
A compact, lock-free snapshot emitted by the **Runtime** containing live frametime, CPU/GPU breakdown, shader compilation queue depth, VRAM and **Commit Budget** pressure, active **Upscaler Mode**, and watchdog state for the **Control Deck**.
_Avoid_: Metrics dump, perf log, stats blob

**Upscaler Mode**:
The upscaler answering the title's, as a **Tuning Profile** sets it: `off` (the title's own), `dlss` (NVIDIA DLSS) or `fsr` (AMD FSR), with optional DLSS or FSR frame generation. The Runtime has no XeSS.
_Avoid_: AA mode, scaler, AI frames

**Stall Diagnostic**:
A structured crash or hang capture triggered when rendering, shader compilation, or presentation stalls past threshold, capturing subsystem state, stack context, and display-surface health.
_Avoid_: Crash log, hang dump, watchdog text

### Control Deck & Workflow

**Tuning Profile**:
A named, reversible set of **Runtime** settings (target frame cap, **Upscaler Mode**, VRAM/commit guardrails, shader-cache path, and world-density dials) tailored to a specific hardware tier or play session.
_Avoid_: Preset, config file, ini

**Preflight Health**:
The automated pre-launch check run by the **Control Deck** verifying GPU driver, D3D12 Agility SDK, upscaler runtimes, DXC/shader replacement integrity, disk/pagefile headroom, and writable cache/save directories before launching the **Runtime**.
_Avoid_: Sanity check, startup scan, validator
