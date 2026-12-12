# Security & Privacy Policy

## Privacy

NoHitch has no analytics or telemetry upload. The Control Deck's update check runs only when you click it (it asks the GitHub releases API for the latest version).

- **Diagnostic bundles** (`node tools/diag-bundle.mjs`) replace these before saving: IPv4 addresses (except loopback and `0.0.0.0`), e-mail addresses, known token formats (`Bearer` tokens, GitHub `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_` and `github_pat_` tokens, `sk-` keys, Google `AIza` keys, AWS `AKIA` keys), Windows user-profile paths (a drive's `Users` folder plus the profile name, including names with spaces), UNC network paths (`\\server\share\...`), and this PC's hostname and username. Other secrets, such as arbitrary environment-variable values, and IPv6 addresses are not matched: read a bundle before you share it.
- **Portable releases** (`tools/package-nohitch.ps1`) scan the staged `README.md` and `LICENSE`, every staged file with one of a fixed list of text extensions (`.txt`, `.md`, `.json`, `.toml`, `.yaml`, `.yml`, `.ini`, `.cfg`, `.hlsl`, `.glsl`, `.xml`), and every staged `.exe` and `.dll` (as ASCII and UTF-16LE). They look for user-profile paths (Windows, macOS, Linux), the builder's own user-profile path, and AWS `AKIA`, GitHub `ghp_` and `sk-` keys. Files with other extensions are not scanned.
- **Cache safety:** the Control Deck's cache button clears the Runtime's translated shader cache, `%LOCALAPPDATA%\larp\cache\shaders` by default. It refuses while the Runtime runs, and refuses a cache folder that is a symlink or junction, or that equals or nests with the save folder, the Runtime's data folder or the Deck's own state folder (either way round), deleting nothing.

## Reporting a Vulnerability or Privacy Leak

If you discover a security bug (such as an unsafe DLL load, path traversal in cache clearing, or a privacy scrub bypass in diagnostic bundles):

1. **Do not** post raw secrets, unredacted crash dumps, or exploit payloads in a public issue.
2. Open a private security advisory via GitHub's **Security -> Report a vulnerability** tab on `NAJEMWEHBE/nohitch`.
3. Include minimal reproduction steps, affected component (`runtime`, `control-deck`, `tools`), and your OS/Rust/Node version.

We aim to acknowledge reports and to ship fixes with regression tests.
