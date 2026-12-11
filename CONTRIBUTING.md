# Contributing to NoHitch

Thank you for helping make **NoHitch** faster, cleaner, and smoother across NVIDIA RTX, AMD Radeon, and Intel Arc hardware.

## Clean-Room & Legal Boundary

NoHitch is a strictly clean-room, open-source (**GPL-3.0-or-later**) project.
- **Never** submit copyrighted game assets, title executables, encryption keys, DRM workarounds, or proprietary SDK binaries.
- **Never** submit code copied from closed-source tools or license-incompatible forks.
- Keep all tests, logs, and diagnostic samples completely scrubbed of personal paths, usernames, or machine identifiers.

## Quick Setup for Contributors

```powershell
# 1. Install Control Deck dependencies
cd app
npm ci
cd ..

# 2. Run the full verification gate (privacy, shader audit, CLI tools, Control Deck)
node tools/verify-all.mjs

# 3. Run the Rust runtime & live DXGI probe test suites
cargo test --workspace --all-features
cargo test --manifest-path app/src-tauri/Cargo.toml
```

## Pull Request Checklist

Before opening a pull request, please verify:

1. **Tests pass:** `cargo test --workspace --all-features` and `node tools/verify-all.mjs` exit `0`.
2. **Zero warnings:** `cargo check --workspace --all-targets --all-features` and `cargo clippy --manifest-path app/src-tauri/Cargo.toml --all-targets -- -D warnings` are clean.
3. **Shader safety:** If you touched `shaders/replace/`, `node tools/shader-audit.mjs` reports `0` precision or vendor-slot faults.
4. **Privacy hygiene:** `node tools/privacy-check.mjs` reports `0` violations.
5. **UI ↔ backend contract:** If you changed a Tauri command or a struct it returns, regenerate the fixtures in PowerShell with `$env:UPDATE_IPC_FIXTURES = '1'; cargo test --manifest-path app/src-tauri/Cargo.toml --test ipc_fixtures; Remove-Item Env:UPDATE_IPC_FIXTURES`, then run `npx vitest run` in `app/`. `app/tests/ipcContract.test.ts` fails when the UI invokes a command the backend does not register, sends the wrong argument names, or reads a field the backend does not send.
6. **Measured claims:** Performance or frame-pacing improvements include before/after numbers and hardware specs (GPU, VRAM, RAM, OS build).

Reviewers also apply the judgement calls in [REVIEW.md](REVIEW.md) (real actions, wired settings, measured claims, contract fixtures, clean-room content).

## Commit Style

Keep commit titles short, clear, and scoped by subsystem:

- `feat(gpu): ...` — D3D12 barriers, descriptor heap, pipelines, frame pacing
- `fix(hle): ...` — audio, XMA, DirectStorage, sparse UMA, host memory
- `feat(deck): ...` — Control Deck UI or Tauri DXGI backend
- `feat(tools): ...` — Setup Doctor, Profile CLI, Diagnostic Bundle, packager
- `docs: ...` — guides, ADRs, README, and performance reports
