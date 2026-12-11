# Security & Privacy Policy

## Privacy Guarantee

NoHitch is designed to run **100% locally** with zero cloud telemetry, zero analytics, and zero background network calls.

- **Diagnostic bundles** (`node tools/diag-bundle.mjs`) automatically scrub usernames, Windows user-profile paths (including spaces), IP addresses, tokens, and environment secrets before saving.
- **Portable releases** (`tools/package-nohitch.ps1`) scan every staged text file and compiled `.exe`/`.dll` (ASCII and UTF-16LE) to block leaked builder paths or credentials.
- **Cache safety** guarantees derived shader cache resets never touch game saves or overlapping directories.

## Reporting a Vulnerability or Privacy Leak

If you discover a security bug (such as an unsafe DLL load, path traversal in cache clearing, or a privacy scrub bypass in diagnostic bundles):

1. **Do not** post raw secrets, unredacted crash dumps, or exploit payloads in a public issue.
2. Open a private security advisory via GitHub's **Security -> Report a vulnerability** tab on `NAJEMWEHBE/nohitch`.
3. Include minimal reproduction steps, affected component (`runtime`, `control-deck`, `tools`), and your OS/Rust/Node version.

We aim to acknowledge reports promptly and ship verified fixes with regression tests.
