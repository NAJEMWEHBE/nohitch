## Summary

- What does this change improve or fix?
- Link related issue(s): `#`

## Verification

- [ ] `node tools/verify-all.mjs` passes (`5/5`, with `npm ci` in `app/`)
- [ ] `node tools/privacy-check.mjs` reports `0` violations
- [ ] `cargo test --workspace --all-features` passes (`0` failures, `0` warnings)
- [ ] `cargo test --manifest-path app/src-tauri/Cargo.toml` passes (if `app/src-tauri` changed)
- [ ] No copyrighted game files, keys, DRM code, or personal paths were added

## Measured Impact (if performance or UI)

- Hardware tested:
- Before / After numbers (or screenshot for UI changes):
