# Changelog

All notable changes to NoHitch are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.2.0] - 2026-12-12

### Added

- **Control Deck 4-tab Pro-Tier Settings UI** (#91, #97): Settings are reorganized into four tabs (**Display**, **Graphics & Clarity**, **Controls**, **Performance**) with progressive disclosure, apply-timing badges, per-tab **Reset Tab**, cleanup of unwired placeholders, and expanded **Auto-Detect** recommendations (`reflex`, `anisotropy`, `textureDetail`, `cores`). Follow-up fixes add U+2028/U+2029 translation parity, hotkey row trim parity, and linear `trimOverlayKeys`.
- **10-language Control Deck localization, Controls editor, and First-Run Quick Guide** (#1, #7, #33): Full Control Deck localization across 10 languages (`en`, `ar`, `de`, `es`, `fr`, `ja`, `ko`, `pt-BR`, `ru`, `zh-CN`) with Arabic right-to-left (RTL) layout and bidi isolation, an interactive **Controls** tab with input-mode selection and keymap editor, and a **First-Run Quick Guide**.
- **Clean-room Host Audio Controls** (#93, #99): Opt-in host audio controls (default OFF when unset) supporting master volume (`LARP_AUDIO_VOLUME`), mute-when-unfocused (`LARP_AUDIO_MUTE_UNFOCUSED`), output device routing (`LARP_AUDIO_DEVICE`, covering `XAudio2Create` and `XAudio2CreateWithVersionInfo` by name and ordinal `#9`, and warning on unrouted create variants), safe vs. low-latency mode (`LARP_AUDIO_MODE`), reverb DSP bypass (`LARP_AUDIO_REVERB_DSP`), and live `audio.ini` reload. Unit-tested; live in-game verification is pending.
- **Clean-room Controller Tuning and Display/Visual launch seeds** (#90, #92): Controller tuning for stick deadzones, rumble scaling, invert Y, and stick/bumper swaps, plus display and visual launch seeds (`LARP_VSYNC`, `LARP_MONITOR`, `LARP_MOTION_BLUR`, `LARP_GAMMA`). Unit-tested; live in-game verification is pending.
- **In-world shader compile pause and Measure-First diagnostics** (#42, #76, #78, #80, #81, #85, #86, #95): Opt-in `LARP_INWORLD_TAIL_PAUSE` pauses background tail pipeline compilation during active world play with live menu resume and quiet compute pass-overs. Opt-in frame timeline and `Host::submit` sub-phase / drain-wait / `worker[other]` (`other_top`) / heap-pass diagnostics (`LARP_FRAME_TIMELINE`, default OFF), opt-in `LARP_SHADOW_DIAG` diagnostics, and an A/B measurement harness (`tools/fps-ab-launch.ps1`, `tools/parse-fps-log.mjs`, including UTF-16LE `xperf` profile parsing and `--pid` filtering).
- Frame generation runs for users, both ways ([ADR 0006](docs/adr/0006-frame-generation-runtimes.md)):
  - **FSR frame generation (2x) on every DirectX 12 GPU.** The release zip now ships AMD's FidelityFX runtime (FidelityFX SDK 2.4.0, MIT licence in `licenses/FidelityFX-LICENSE.md`) in `fidelityfx\` beside `nohitch-runtime.exe`, and the Control Deck sends it as `LARP_FSR_PATH`. Before, nothing set `LARP_FSR_PATH`, so FSR upscaling and FSR frame generation never loaded. `tools/package-nohitch.ps1` takes `-FidelityFxDir` and refuses to package without the three x64 DLLs and their licence; the release workflow fetches them from AMD's repository at a pinned commit and checks each file's SHA-256.
  - **DLSS frame generation on NVIDIA RTX 40 and 50 cards, on your click.** NVIDIA's files cannot ship in this GPL release. Auto-Detect offers **Get NVIDIA frame generation files**: it shows the size (276 MB), the source and NVIDIA's licence first, then downloads NVIDIA's official Streamline 2.14.16 release, checks its pinned SHA-256 and puts the files in `streamline\` in the Deck's state folder. The Deck sends that folder as `LARP_STREAMLINE_DIR` and `LARP_DLSS_PATH`. On RTX 20 and 30 cards the same download is offered as **Get NVIDIA DLSS upscaler files**, and says plainly that it brings the DLSS upscaler only.
  - **Auto-Detect picks the upscaler and the generator:** the DLSS upscaler on RTX cards once NVIDIA's files are present (the DLSS model is one of them), FSR's until then, so frame generation always has an upscaler that runs; DLSS frame generation on RTX 40 and 50 cards once NVIDIA's files are present, FSR frame generation on every other card (and on RTX cards without the files) when the display leaves enough room. Frame generation stays off at native resolution and for quality-first profiles, since the Runtime needs upscaling on.
  - Profiles gain an **FSR Frame Gen** present mode beside **DLSS Frame Gen**, and the Deck sends `LARP_FRAME_GENERATOR=fsr` or `dlss` to match (it only ever sent `dlss` before). If DLSS is picked and NVIDIA's files are missing, the launch sends FSR for the upscaler and the generator and says why; if AMD's `fidelityfx\` folder is missing too, the warning says nothing will upscale or generate frames. The **Sent to the Runtime** list names the three new variables.
- Audio telemetry in the log, in every build: a line every 5 s (written from a non-realtime thread) while an XMA context had a late refill (the decoder's next block came after the play time of the blocks the title just took to empty the ring) or an underrun (the title's read found the ring empty while input or decoded samples remained), naming the worst contexts, the XMA decode time per block (largest and 99th percentile) and the decoder's longest pass; a summary when the title ends; and the decoder thread's priority once at start. The performance overlay does not show it yet: its items are a contract shared with the Control Deck.
- A "loading too long" report: when frames with fewer than 50 draws each keep coming for 30 s (short gaps without frames included) after a save is read or the title builds its render phases, the log says once what the Runtime waits on (pipelines queued and being made, storage requests and file reads with their age, async calls, the last save read, and every thread's noted wait). It only logs diagnostics without suspending running threads or changing how loading runs. A `ReadFile` into title memory that fails again and again with the same handle, buffer, length and error (ignoring `ERROR_HANDLE_EOF` and `ERROR_MORE_DATA`) is now warned of at 4, 8, 16... failures in a row.
- Test switches for stair-stepped edges on lit surfaces, which show with DLSS and with FSR alike. All are off unless set, and none changes the picture by default. `LARP_EDGE_LINEAR=null` or `all` turns point samplers linear (`null`: only the layer's sampler for empty sampler slots). `LARP_EDGE_SCALING=none` shows the picture unscaled instead of stretched to the window; if Windows refuses that, the picture is stretched as before and the log says so once. `LARP_EDGE_DPI_AWARE=on` declares the Runtime DPI aware, so Windows does not stretch its window by the display's scale setting. The log also says when the jitter the game hands its upscaler stays the same or hardly moves (again only after it was seen moving, so a loading screen does not use the warning up), and whether Windows scales the picture to show it. Whether any of these removes the stair-steps is not measured yet.
- An in-game performance overlay with four levels: **FPS** (the default), **Simple**, **Detailed** and **Custom**. Right Shift + F12 turns it off and on; Right Shift + F11 steps the levels. It is drawn over the final picture after upscaling and frame generation, and costs nothing at Off. Settings: `LARP_OVERLAY`, `LARP_OVERLAY_POS`, `LARP_OVERLAY_SCALE` and `LARP_OVERLAY_KEYS` (see the README, **Performance overlay**). Its panel for each level is checked byte for byte against reference pictures in the tests. Not checked in a game yet: how it looks there, and its cost on the card.
- The Control Deck has a **Performance overlay** section: pick the level the in-game overlay starts on (Off, FPS, Simple, Detailed or your own Custom lines), its corner and its size (Auto, 100, 125, 150 or 200%), with a preview of the lines it draws. Compact Play has the level picker. A launch sends `LARP_OVERLAY`, `LARP_OVERLAY_POS` and `LARP_OVERLAY_SCALE` only where they differ from the Runtime's defaults (FPS, top left, Auto), and never over a value you set yourself. In game, Right Shift+F11 moves to the next level: Off, FPS, Simple, Detailed, and Custom when the game started on Custom. Right Shift+F12 hides the overlay, and at Off brings back the last level that was on (FPS when the game started Off and no level was picked since). The full `LARP_OVERLAY*` contract is in `app/src/contracts/overlay.ts`.
- Variables to A/B test how the title's FidelityFX values reach DLSS, read at start. Unset, each value is passed as NVIDIA's and AMD's documents give it, and every value was checked against both: `LARP_DLSS_JITTER_SIGN` (a factor on the jitter, one for both axes or `x,y`, e.g. `-1,1`; `LARP_DLSS_JITTER=negate` still works and means `-1`), `LARP_DLSS_MV_SCALE` (factors on the motion-vector scale, e.g. `1,-1`), `LARP_DLSS_MV_JITTERED=on|off`, `LARP_DLSS_AUTO_EXPOSURE=on|off` and `LARP_DLSS_RESET=off`. The start line names the ones that are set. `LARP_DLSS_PRESET` takes only the presets DLSS still runs (E, F, J, K, L, M, or their numbers); any other value is refused with a warning and each mode keeps its default.

### Performance

No live in-game frame-rate savings are claimed below: every Wave 1 and Wave 2 runtime optimization is covered by unit and oracle tests, and live in-game impact is pending A/B measurement.

- **Shader pipeline compile and start-up speedups** (#2, #19, #32, #34, #35, #36, #38, #40): Lazy shader index, one-time migration of legacy pipeline blobs into pipeline packs, played-set graphics hydration ahead of world entry, warm compute pipelines no longer holding menus, in-world pipeline priority ordering, free-core tail floor, commit-budget safety valve, and offline pre-compile support.
- **Engine fast paths (Waves 1 & 2, opt-in switches default OFF)** (#43, #44, #50, #53, #79, #96): Opt-in lock-free view fast path (`LARP_LOCKFREE_VIEWS`), opt-in draw bind cache (`LARP_BIND_CACHE`), opt-in async submit worker (`LARP_ASYNC_SUBMIT`), opt-in real async compute queue (`LARP_ASYNC_COMPUTE`), opt-in inline coalesced heap uploads, and opt-in striped heap-feed announcements (`LARP_FEED_STRIPES`, default OFF).
- **Heap buffer-view pass and submission optimizations** (#3, #5, #6, #83, #87, #88, #94, #100, #101, #103): Heap buffer-view pass optimizations (`WatchIndex`, in-place `Picks::replace`, snapshot-reused `AskPlan`, diagnostic switch `LARP_HEAP_PASS_EVERY_LIST`), sorted heap-feed coalescing, zero-`AddRef` send reference copies, `stage_lists` reuse, `FastMap`, single `BindKey`, core placement (`free_tail_cores` fix), and shared refresh step oracle test coverage.

### Fixed

- **DLSS-G Reflex frame-ID dropouts** (#52, #60): Fixed DLSS frame generation dropouts caused by Reflex frame-ID latching, hardened re-arming, and kept DLSS frame generation active across transient VRAM warnings and hitches.
- **Wave64-on-Wave32 shader lowering and shadow correctness** (#46, #49, #51, #74, #75, #82, #84, #89): Added shared uniformity analysis and `ExchangePlan`-driven wave64 lowering with barrier gating, mask learning, `code_smem` / `v_writelane_b32` guards, exact lane-pair lowering ahead of approximate fallback, split-wave DPP `row_mask` / `console_lane` / `permlane` / `ds_swizzle` fixes, deterministic `Structured::highs`, direct-queue barrier layout fixes, depth shadow-map SRV resolution on promoted typeless textures, shadow comparison sample/gather lowering, and comparison preservation on min/max sampler filters. Unit-tested; live in-game visual impact is pending play-test measurement where not yet recorded.
- **Tooling and test reliability** (#58, #59, #98, #102): Hardened packager, auditor, bench harness, compatibility tracker, and Control Deck edge cases; made `scrubText` identity tests independent of the host account name; and fixed flaky wall-clock frametime timing tests via QPC bracketing and aligned strides.
- The stall stack dumper (`larp-loader`) no longer calls `RtlLookupFunctionEntry` or `RtlVirtualUnwind` while a thread is suspended (which deadlocked when a suspended thread held the Windows loader lock or inverted function table lock). It now reads the TEB stack bounds and a bounded copy of the thread's stack into a pre-allocated buffer via `ReadProcessMemory`, resumes the thread at once through a drop guard, and unwinds purely in Rust against the copied stack after resume (pinning each loaded module before lookup, checking image bounds via `ReadProcessMemory`, and never calling `RtlVirtualUnwind` against copied stack data).
- Music and sounds that run across consecutive XMA contexts (a stream longer than one input block) no longer fade in from silence at each join. Each context started from a cold decoder, so its first 512 samples (10.7 ms at 48 kHz) were wrong; the decoder's state now carries over when the next context is given the same overlap buffer's contents, without emitting a duplicate 256-sample flush tail or carrying stale state across a mid-stream disable. Proven on synthetic XMA data; whether the title hands the overlap buffer on this way, and whether this is the stutter heard in the car, is not measured yet (no game run behind this change; the summary line counts the hand-overs).
- The XMA decoder thread now asks for audio priority (MMCSS "Pro Audio" held in a drop guard that reverts on exit, or highest priority where MMCSS refuses) instead of normal; tests show the priority rises, reverts on drop, and falls back to `THREAD_PRIORITY_HIGHEST`. Whether busy threads such as pipeline builds delayed the decoder before, and whether this changes the stutter, is not measured yet.
- Host heap samplers now apply the upscaler negative mip LOD bias (`log2(render/output) - 1.0`, NVIDIA DLSS Programming Guide §3.5 / AMD FSR) as a floor on wrap- and mirror-addressed mipmapped linear/anisotropic samplers when DLSS or FSR renders below output resolution, leaving clamp/border/mirror-once (UI, post-process, LUT, cubemap), comparison, min/max, point, single-mip, and positive-blur samplers untouched. `LARP_SAMPLER_MIP_BIAS` (`auto` default, `off`, or a float) and `LARP_ANISOTROPY` (`auto` default, or `2`..=`16` floor) control this policy at start; live sampler heaps re-mirror on upscaler or quality resets, and a periodic `INFO` count line reports biased vs skipped host samplers alongside shader-embedded static samplers seen (which the host policy does not reach). Secondary mip LOD bias (`SQ_IMG_SAMP_WORD2[19:14]` in `larp-shader` and `words[12]` in `CreateSamplerX`) is now decoded and added to the primary bias; because `crates/larp-shader/src/emit/sampler.rs` feeds `larp_shader::sources()`, **the first launch rebuilds the shader cache once** (subsequent runtime scale or upscaler switches do not invalidate caches). `nvprofile` also tries best-effort to set `PS_TEXFILTER_NO_NEG_LODBIAS_ID` (`0x0019BB68`) to Allow (`0`) without blocking or reverting the shader-heap bit if that setting cannot be read or written.
- DLSS now uses NVIDIA's default preset for each mode: K at DLAA, Quality and Balanced, M at Performance, L at Ultra Performance. Before, it asked for preset M (NVIDIA's Performance model) in every mode, so the default Quality setting ran the Performance model. `LARP_DLSS_PRESET` still forces one preset for every mode; `LARP_DLSS_PRESET=M` gives the old picture. Whether this changes the stair-stepped lit edges reported with DLSS is not measured yet (no game run behind this change).
- Shaders whose immediate (built-in) sampler sets bit 15 of its first word (the GPU's force-unnormalized bit) now sample at texel coordinates, as that bit asks. Before, the bit was ignored, so their texel coordinates were read as 0 to 1 ones and the sample landed past the texture's edge. A cube sample with such a sampler is now refused, as one with the instruction's own unnormalized bit already was. This changes how those shaders are translated with no switch set. Samplers read from the heap are not covered (their words are not known when a shader is translated).
- DLSS's jitter phase count is rounded up to NVIDIA's minimum (DLSS Programming Guide 3.7.1.1: 8 times the ratio of pixel areas, Quality 18). It was rounded down, as FSR's code does, so a 1712x960 render for a 2560x1440 output cycled 17 jitter positions where NVIDIA asks for at least 17.89. The effect on the picture is not measured (no game run behind this change).
- The log now says what DLSS is fed, as evidence for soft or haloed objects: one `DLSS evidence:` line at the first evaluation and one each time a value changes (render and output size, preset, jitter factor and phase count, motion-vector scale, the MVJittered, MVLowRes, DepthInverted, IsHDR and AutoExposure flags, where the exposure comes from, whether resets pass, whether the title gives FidelityFX's reactive and transparency masks, the sharpening strength, and the title's mip bias against NVIDIA's recommended one), and one line after 64 evaluations comparing the jitter the title passes with the jitter it was answered. `LARP_DLSS_CAPTURE_MV=<n>` (or `on`: the 600th evaluation; off by default) reads one evaluation's motion vectors back and logs their least, greatest and mean value per axis and whether still pixels carry the jitter, against the MVJittered flag DLSS is given. Nothing is written to a file.
- The log now warns once if the title asks for a history reset on 30 upscaler dispatches in a row. With a reset every frame, DLSS or FSR keeps no history, and edges alias and flicker.
- Mouse and keyboard work out of the box. Menus ignored clicks because the Runtime turns mouse and keyboard on only when `LARP_MNK_BINDINGS` names a layout file, and none shipped. The zip now carries `bindings.ini` (W A S D to move, the mouse for the camera, clicks on menus, Enter for A, Esc for Menu) next to `nohitch-runtime.exe`, and the Control Deck sends it at launch unless you name your own layout in `LARP_MNK_BINDINGS`. The Deck lists the keys under **Controls**, and the README has the same table.
- The title's output size is held to what fits your display. Its saved settings can hold 3840x2160 on a 2560x1440 display, which sizes its output and the targets made from it at 4K (the frame cost of that is not measured; the interface plane stays at 3840x2160 either way). The Control Deck now sends `LARP_RESOLUTION_MAX`, the largest of the title's five sizes that fits your main display, and the Runtime holds a saved size larger than that to it; a smaller size you chose stays. Setting `LARP_RESOLUTION` or `LARP_RESOLUTION_MAX` yourself turns this off.
- The game starts borderless over its monitor instead of in a window whose title bar and edges push part of the picture off screen, when the monitor has the picture's shape (a 21:9 or 16:10 monitor keeps the window, since borderless would stretch the picture). Alt+Enter still switches between the two; `LARP_BORDERLESS=off` starts in a window.
- A `bindings.ini` saved as "UTF-8 with BOM" (Notepad's choice) no longer turns mouse and keyboard off: the Runtime read the byte-order mark as part of the first line and refused the file.
- PlayStation pads (DualShock 4 and DualSense) work from the release zip: it now ships `SDL3.dll` (official SDL 3.4.22 Windows x64 build, zlib licence in `licenses/SDL3-LICENSE.txt`) beside `nohitch-runtime.exe`. Before, the Runtime found no `SDL3.dll` and read pads through XInput only, which sees neither. `tools/package-nohitch.ps1` takes `-SdlDll` (and `-SdlLicense`) and refuses to package without an x64 `SDL3.dll`; the release workflow downloads the pinned SDL zip and checks its SHA-256 first.

### Removed

- Material copied from the title, against the clean-room rule in CONTRIBUTING.md and REVIEW.md rule 5: the title's own instruction words in the replaced-code table (each rule now holds only the words it changes; the water-surface vertex rule, which reorders the title's instructions, is gone), and 73 replacement shaders that were translations or decompiles of the title's programs (with their `.views`, `.interface` and shared include). 68 of the removed programs now run as the translator gives them; 5 compute programs that the translator cannot handle (they shipped an `.interface` for that reason) are skipped until they are rewritten by hand, so the ray-traced shadow passes they drew are missing for now.
- 5 more hand-written replacement shaders whose own notes said a decompile of the title's program was read as a cross-check, or that were made from such a file: a density read-back pass of the volumetrics, the scalarized decal-tile reduction, and three water volumetrics passes (over the half-size image, seen from under the surface, and volume portals only). That left 7 hand-written replacement shaders, removed in turn (next entry). All 5 programs translate, so they now run as the translator gives them; their notes record differences from the console the translation still has (loops cut at 4,096 passes, work repeated per copy), so the water's light and fog, projected decals and the density read-back may look or time differently until they are rewritten.
- The 7 remaining replacement shaders, because they were written from the console program's disassembly, against the clean-room rule in `shaders/replace/README.md`: the ray-tile sort, the raster-classification writer, the vector-form decal tile reduction, the vector-form and scalar-form decal resolves, and the two classifiers of screen tiles against the water volumes that feed the underwater mask. No replacement shaders ship now. All 7 programs translate, so they run as the translator gives them; whether the translated programs look and run the same (decals, the underwater mask, the tile lists, and their speed) is **not checked yet**: a game run will decide. The `shaders/replace/` folder, its rules and the Runtime's replacement mechanism stay for future replacements written by hand without reading the title's code.
- The title's own shader program names and executable addresses in comments and diagnostic labels (replacement-shader headers, the lowering tables, the dispatch and structure-walk lists): each is now a plain description of what the code does, keyed by the program's hash as before.
- Store add-ons can no longer be marked as owned: `LARP_OWNED` is gone and no add-on licence is ever valid offline. The game's own licence is unchanged.

### Changed

- Zero replacement shaders is a supported state everywhere: the build still makes an empty `target/shader-replace`, and the Runtime starts with it; `tools/cross-vendor-audit.mjs` passes and says none ship; `tools/preflight-cli.mjs --shaders` passes an empty folder; the release build check, the packager and the release ZIP keep an empty `shader-replace\` folder (the Runtime refuses to start without it); the Control Deck says plainly that no replacement shaders ship and every program runs as translated.

## [1.1.0] - 2026-12-11

### Fixed

- Control Deck **Preflight** no longer shows "BLOCKED" on every desktop PC. The UI read host-probe fields the backend never sends (`logical_cores`, `cache_dir_writable`, `live_telemetry_fresh`). It now uses the real ones: logical cores (`cpu_logical_cores`), a writable state folder (`state_dir_writable`) and shader cache kept apart from saves (`cache_save_isolated`, with the backend's reason when they overlap).
- Tuning profiles are now really saved to the state folder. The UI sent `profileId` / `payloadJson`, which the backend's `save_tuning_profile` does not take, so every save was refused without a message.
- **Hold to clear derived shader cache** shows a plain sentence ("Removed 12 shader cache files (3.0 MB) from <folder>. Save data was not touched; the Runtime rebuilds shaders on the next launch.") instead of trying to show the backend's raw result object.
- Preflight and the preset descriptions no longer claim settings the Runtime does not read. The commit reserve and the Strict Precision Guard switch are labelled **Not wired yet** and no longer lower the verdict; XeSS and DLSS Ray Reconstruction show a CHECK saying `LARP_UPSCALER` is not sent; the AMD/Intel advice names FSR only; Intel Arc presets now pick FSR, which the Runtime takes, instead of XeSS.
- Closing the Control Deck leaves a running title running; only **Stop Runtime** ends it. A reopened Deck finds that Runtime (by its exe path), shows it as running, refuses a second launch and a cache clear, and **Stop Runtime** still ends it.
- Your own settings are kept: the active profile, every All Settings choice and the GPU vendor come back when the Deck reopens (values out of the Runtime's range are pulled back in). All Settings gains **Target FPS** and **Sub-render workers**, and the compile-worker slider covers the Runtime's full 1-24.
- A Runtime that ends with exit code 0 shows "Runtime ended (exit code 0)" and its last output line, not "closed normally": a launcher stub can exit 0 while its successor failed.
- The DRED option "Off (Armed on Stall)" is now "Off": nothing is armed; only **Always On** sends `LARP_D3D12_DRED=1`.
- The launch-settings preview and the real launch agree on odd values (a fraction such as `1e-17` workers, or a quality named like a built-in object key).
- A reopened Deck also finds a Runtime installed on a network share or a mapped drive.
- The **Target FPS** box applies a value on Enter or when you leave it, not on every key: typing 144 no longer applies 1, then 14.
- The Deck reads its state folder the way the Runtime does (`NOHITCH_STATE_DIR`, else `%LOCALAPPDATA%\NoHitch`); the old `KEROSENE_STATE_DIR` is no longer read. Under 2 GiB free disk now blocks, the same line as Preflight.
- `tools/profile-cli.mjs` takes every value the Deck's editors take (compile workers 1-24, Target FPS 1-1000, sub-render workers 5-8).
- `tools/bench-harness.mjs` compares two Runtime `telemetry.v1.json` files on the Runtime's own 1% and 0.1% lows; each file holds one frame, too few for a 1% low of its own.

### Added

- **Auto-Detect** in the Control Deck. **Detect my hardware** (on Compact Play and at the top of All Settings) reads this PC's graphics card, video memory, system memory, processor and display, then shows a setup sheet: one row per launch setting with your value, the recommended one, the reason, and whether the pick is **Certain** (settled by the hardware or your answer) or an **Estimate** (a rule of thumb). Nothing changes until you press Apply, and Apply changes only the ticked rows. A value you set by hand starts unticked and says "You set this". Target FPS stays unticked until you answer the G-SYNC or FreeSync question, where the answer changes it. A value the detected card cannot run (DLSS on AMD or Intel) is shown with its reason, ticked and locked, because Apply must change it. Frame generation ticks together with the upscaler and the FPS target. **Performance · Balanced · Quality** and the question "Is G-SYNC or FreeSync on for this display?" re-aim the sheet. When the hardware changes after a detect, a banner offers a review and applies nothing. Advice the Runtime has no setting for yet is listed apart as **Not sent yet**.
- The Deck sends up to seven settings at launch: compile workers (`LARP_PIPELINE_WORKERS`), target FPS (`LARP_FRAME_RATE`), upscaler (`LARP_UPSCALER`: off, DLSS or FSR), upscaler quality (`LARP_UPSCALER_SCALE`, only with DLSS or FSR on), DLSS frame generation (`LARP_FRAME_GENERATION=2x` with `LARP_FRAME_GENERATOR=dlss`, only with DLSS or FSR on), sub-render workers (`LARP_SUBRENDER_WORKERS`) and DRED (`LARP_D3D12_DRED`, Always On only). XeSS and DLSS Ray Reconstruction are not sent.

- UI ↔ backend contract tests. `app/tests/ipcContract.test.ts` fails when the UI invokes a command the backend does not register (the v1.0.1 fault), sends argument names the command does not take, or reads a field the backend does not send. The field check uses JSON samples written by `app/src-tauri/tests/ipc_fixtures.rs`, which itself fails when the samples drift from the Rust types.

## [1.0.2] - 2026-12-11

### Fixed

- Control Deck **Launch Runtime** now really starts `nohitch-runtime.exe run <title .exe> --execute`. Before, the button only changed the screen. You pick the title `.exe` in a Windows file dialog; the Deck shows the Runtime's real state, exit code and last output lines, and **Stop Runtime** ends it. Output goes to `%LOCALAPPDATA%\NoHitch\runtime-launch.log`.
- Live telemetry bridge: the Control Deck called backend commands that did not exist and expected different fields, so live graphs could never connect. It now reads the Runtime's real `nohitch.telemetry.v1` / `nohitch.stall.v1` files. Old stall files from an earlier session are ignored; long frames with no named cause show as "Long frame (no single cause)".
- Memory bars no longer get an invalid width when a budget is unknown.

### Changed

- Settings the Runtime does not read yet are labelled **Not wired yet**. Today the Runtime reads the compile-worker cap (`LARP_PIPELINE_WORKERS`), `NOHITCH_TELEMETRY` and `NOHITCH_STATE_DIR`.

## [1.0.1] - 2026-12-11

### Added

- GitHub Actions: CI (Node tools and Control Deck on Windows, Runtime and Control Deck Rust checks), a cloud release workflow (path remapping, Control Deck built with `tauri/custom-protocol`, optional signing step, SHA-256 manifest), and GitHub Pages deployment of `site/`.
- `docs/RELEASE-SIGNING.md` and the release checker `scripts/Verify-NoHitchRelease.ps1`.
- Compatibility registry: `docs/compatibility.json`, `tools/compat-tracker.mjs` and the generated `COMPATIBILITY.md`.
- `tools/cross-vendor-audit.mjs`: static NVIDIA / AMD / Intel checks of the shader sources and presets.
- Control Deck update check that runs only when you click it.
- `--vrr on|off` flag for `tools/profile-cli.mjs`, used by the project page's command builder.

### Fixed

- The release ZIP now bundles the DirectX 12 Agility SDK 1.620.2 (`D3D12Core.dll`, `d3d12SDKLayers.dll` in `D3D12\`), the compiled `.dxil` shader replacements, and a Control Deck built with its bundled UI.
- Setup Doctor treats the Hyper-V video adapter as a virtual/basic adapter, and its test expects BLOCKED on a headless CI machine with only the basic display adapter.
- `Verify-NoHitchRelease.ps1` computes SHA-256 through .NET, so Windows PowerShell 5.1 works when started from PowerShell 7.
- `preflight-cli` tests use the tool's own RAM and CPU thresholds.
- Project page: Portable ZIP steps are kept apart from the Git-clone CLI commands, and the top Download button links the ZIP.

## [1.0.0] - 2026-12-11

First release. Clean-room GPL-3.0-or-later work rooted at original upstream `cnf src_3 / 67a25de` (not forked from Vodka).

### Added

- Lock-free `TelemetryRing`, atomic snapshot writer, `StallReport` classifier, and live `nohitch.telemetry.v1` / `nohitch.stall.v1` bridge with clean shutdown flush.
- Unified cross-vendor descriptor heap layout: 1M slots (NVIDIA) and 2M slots (AMD/Intel) sharing host window `[606783, 1000000)` and title null slot `606782`.
- Generated `nohitch_slots.hlsli` macros in place of the hardcoded descriptor slot numbers in the 85 replacement shaders.
- DXGI display mode enumeration with rational refresh rates (59.94 Hz stays `60000/1001`).
- Windows commit-budget PSO compile gate (one compile per free GiB of commit above a 2 GiB reserve) and bounded `ByteGate` blob queue, aimed at low-RAM PCs.
- VRAM placement cap: title copies stay under four fifths of the card's budget, and 512 MiB more is kept free only with frame generation on and a budget under 10 GiB.
- `CleanOnly` 64 KiB sparse tiled-UMA page manager: a prototype, unit-tested, not used by the Runtime yet.
- Desktop Control Deck (Tauri v2 + React 19 + TypeScript):
  - System32-pinned DXGI hardware probe in the backend (the UI does not show its results yet; you pick the GPU vendor).
  - 60 Hz 4-channel telemetry oscilloscope and CapFrameX 1% / 0.1% lows.
  - Cross-vendor NVIDIA / AMD / Intel clamping, and a button that applies the Stock Baseline preset.
  - Precision Guard Inspector covering the 85 replacement shaders.
- Interactive project page and quick-start portal (`site/index.html`).
- Portable CLI suite: `setup-doctor.mjs`, `profile-cli.mjs`, `diag-bundle.mjs`, `preflight-cli.mjs`, `bench-harness.mjs`, `shader-audit.mjs`, `privacy-check.mjs`, `release-audit.mjs`, `verify-all.mjs`.
- PowerShell 5.1 tooling: `tools/package-nohitch.ps1` and `scripts/Start-NoHitch.ps1`.
- Plain-English guides: `docs/EASY-INSTALL-AND-PLAY-GUIDE.md` and `docs/SETTINGS-AND-TUNING-GUIDE.md`.

### Performance

No performance numbers were recorded in the repo for these changes.

- Parallel `dxc` shader build (a developer build step; the release ZIP ships compiled `.dxil`).
- QPC frame pacer on a fixed microsecond grid, with high-resolution waitable timers and overrun skip.
- D3D12 Enhanced Barrier narrowing (shader-read guarded) and batch deduplication.
- Tiered hybrid queue waiter (spin → yield → high-resolution timer).
- Lock-free `SlotTable` and 64-shard fence-safe `ShardedViews`: built and unit-tested, not used by the Runtime yet.
- O(N) zero-alloc XMA framing, 64 MiB DirectStorage `StagingPool`, O(log N) AVL `IntervalIndex`, zero-alloc `BcScratch`, and zero-alloc Streamline tags.
- Direct `ID3D12GraphicsCommandList7::OMSetDepthBounds` and shared offline `Arc<Host>`.

### Fixed

- D3D12-spec-compliant RT compaction (`ALLOW_COMPACTION` preserved on in-place updates; post-build query skipped on updates).
- Monotonic DLSS frame-generation cap and sanitized pre-exposure input.
- APU heap `HeapPin` refcounted guards against audio use-after-free races.
- Dead-HWND `IsWindow` check before GPU work/`Present`, and occluded `DXGI_PRESENT_TEST` backoff, aimed at hangs and CPU/GPU spin.
- Replaced the 5 deprecated `Atomic::fetch_update` calls. (In CI only the Control Deck runs clippy with `-D warnings`.)

### Security & Privacy

- DXGI probe pins DLL loading via `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- The Control Deck's shader cache clearing refuses equal, nested, symlinked, or root paths next to the save folder.
- `privacy-check.mjs` and `release-audit.mjs` check for personal paths, hostnames, e-mails, secrets, AI trailers, and time-locks.
- `diag-bundle.mjs` replaces Windows user-profile paths (including names with spaces), UNC network paths, this PC's hostname and username, IPv4 addresses, e-mails, and known token formats before export.
- No third-party titles, DRM, or keys in the repo.
