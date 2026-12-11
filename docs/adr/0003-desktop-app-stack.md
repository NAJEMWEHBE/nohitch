# 0003. Separate Headless Telemetry Producer From Tauri v2 Desktop Control Deck

Kerosene splits runtime observability into two decoupled pieces: a zero-allocation, headless Rust `Telemetry Frame` producer inside the `Runtime` (writing atomic versioned snapshots / optional named shared memory) and a **Tauri v2 (WebView2 + Rust)** `Control Deck` desktop application that polls at 10–60 Hz only when visible and drops to 0 Hz (`MemoryUsageTargetLevel=Low` or closed) while a D3D12 title runs full-screen.

## Considered Options

- **Electron desktop app:** Heavy resident memory (~200–350 MB) and bundled Chromium GPU process competing with D3D12 gameplay on Windows 11.
- **Pure `egui` immediate-mode Rust GUI:** Smaller native stack without WebView2, but weaker typographic fidelity for variable display faces (`Archivo` + `Barlow Semi Condensed`), slower UI iteration for multi-panel diagnostics, and still requires GPU composition if kept open over a game.
- **Always-on in-game overlay:** Risks breaking DXGI Independent Flip and pushing the game back to DWM composition (measured up to ~6% cost in overlay studies).
- **Headless Rust producer + Tauri v2 Control Deck (Chosen):** Matches the battle-tested PresentMon / RTSS / Unreal Insights split: zero focus stealing, zero Independent Flip disruption during play, small system-WebView2 footprint, crisp DPR-aware 60 Hz Canvas2D frametime plotting, and direct Rust IPC for `Preflight Health` and `Tuning Profile` management.

## Consequences

- `Control Deck` never renders or shows toasts/modals while the game is foregrounded.
- All UI-to-Runtime data flows strictly through versioned contracts (`kerosene.telemetry.v1` and `kerosene.stall.v1`), so the web UI can also run standalone with deterministic replay telemetry during development, automated tests, and visual reviews.
