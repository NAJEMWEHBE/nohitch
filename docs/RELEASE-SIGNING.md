# Release Signing and Download Verification

How NoHitch releases are built, how they can be code-signed, and how anyone can check that a download is exactly what the release workflow built.

## 1. What a release contains

`.github/workflows/release.yml` runs on a `v*` tag (published release) or by hand from the Actions tab (draft release by default). On a clean `windows-latest` runner it:

1. Builds `app/dist`, then `larp.exe` (the Runtime, plus its `target/shader-replace/` folder of compiled replacement shaders, empty while none ship) and `nohitch-control-deck.exe` (the Control Deck, with `--features tauri/custom-protocol` so it loads the bundled UI, not the dev server).
2. Uses path-free `RUSTFLAGS`: `--remap-path-prefix` for the runner's profile, Cargo home and checkout, `-C strip=symbols`, and `-C link-arg=/PDBALTPATH:%_PDB%`.
3. Signs both executables with Authenticode **only if** a certificate is configured (section 4).
4. Runs `tools/package-nohitch.ps1`, which refuses to package if a scanned file contains a user-profile path or a secret pattern. It scans `README.md`, `LICENSE`, `third-party/D3D12MemoryAllocator/LICENSE.txt`, `third-party/D3D12MemoryAllocator/NOTICES.txt` and the internal `SHA256SUMS.txt`; staged shader files ending in `.txt`, `.md`, `.json`, `.toml`, `.yaml`, `.yml`, `.ini`, `.cfg`, `.hlsl`, `.glsl` or `.xml`; and every staged `.exe` and `.dll` plus the NSIS installer. Files with other extensions (for example a `.csv` among the shader replacements) are copied into the ZIP **not scanned**.
5. Writes one manifest, `NoHitch-<ver>-win64.sha256.txt`, covering every uploaded file, and checks it with Windows PowerShell 5.1 before publishing.

| Uploaded file | What it is |
| --- | --- |
| `NoHitch-<ver>-win64.zip` | Portable package: Control Deck, Runtime, `shader-replace/` (empty: no replacement shaders ship), `LICENSE`, `third-party/D3D12MemoryAllocator/` (`LICENSE.txt`, `NOTICES.txt`), `README.md`, and `SHA256SUMS.txt` for the files inside |
| `NoHitch-Control-Deck.exe` | The Control Deck on its own (same bytes as inside the zip) |
| `nohitch-runtime.exe` | The Runtime on its own (same bytes as inside the zip) |
| `NoHitch-<ver>-win64.sha256.txt` | SHA-256 of the four other files |
| `Verify-NoHitchRelease.ps1` | The checker in section 5 |

## 2. Windows SmartScreen

An unsigned `.exe` downloaded from the internet carries the Mark of the Web. Microsoft Defender SmartScreen then shows **"Windows protected your PC"**, and the user must click **More info > Run anyway**.

Microsoft's SmartScreen page says reputation follows the file and the certificate used to sign it. Where a certificate already has reputation, users see no warning. Where nothing has reputation, the file is marked higher risk and the warning appears ([Microsoft Defender SmartScreen overview](https://learn.microsoft.com/en-us/windows/security/operating-system-security/virus-and-threat-protection/microsoft-defender-smartscreen/)). In practice:

- Signing gives every release the same publisher identity, so reputation built by earlier downloads carries over to new versions.
- A brand-new certificate can still show the warning until it gains reputation. Signing alone does not guarantee a warning-free first download.
- A self-signed certificate does nothing for SmartScreen.

## 3. SignPath Foundation: free signing for open-source projects

The [SignPath Foundation](https://signpath.org/) signs open-source releases for free. The certificate is issued to SignPath Foundation (the publisher Windows shows), and the private key stays in their hardware security module. Read the current [terms](https://signpath.org/terms) before applying. At the time of writing they include:

- An OSI-approved licence for every component, with no proprietary parts ("System Libraries" as defined in GPLv3 section 1 are allowed). The Microsoft Agility SDK files and the optional NVIDIA Aftermath feature are not open source, so confirm with SignPath which build is eligible.
- A project that is actively maintained and already released in the form to be signed. Executables also need "a certain verifiable reputation", so a brand-new project may have to publish unsigned releases first.
- Binaries built from source in a verifiable way (a CI build such as `release.yml`).
- Multi-factor authentication for every team member on SignPath and GitHub.
- Named roles (authors, reviewers, approvers), with manual approval of every signing request.
- A "Code signing policy" section on the project's home page.

Apply at [signpath.org/apply](https://signpath.org/apply).

### Wiring SignPath into `release.yml`

SignPath signs a workflow artifact and hands back the signed copy. Add these steps after **Check build outputs** and before **Package with binary hygiene gate**. Then point the packager's `-ControlDeckExe` and `-RuntimeExe` at the signed copies, and do the same for the two `Copy-Item` lines in **Assemble release files**.

```yaml
      - name: Upload unsigned executables for SignPath
        id: unsigned
        uses: actions/upload-artifact@v4
        with:
          name: unsigned-exes
          path: |
            target/release/larp.exe
            app/src-tauri/target/release/nohitch-control-deck.exe

      - name: Sign with SignPath
        uses: signpath/github-action-submit-signing-request@v3
        with:
          api-token: ${{ secrets.SIGNPATH_API_TOKEN }}
          organization-id: ${{ vars.SIGNPATH_ORGANIZATION_ID }}
          project-slug: nohitch
          signing-policy-slug: release-signing
          github-artifact-id: ${{ steps.unsigned.outputs.artifact-id }}
          wait-for-completion: true
          output-artifact-directory: signed
```

This is an untested skeleton: its inputs and the `artifact-id` hand-off come from the action's [`action.yml`](https://github.com/SignPath/github-action-submit-signing-request). Follow SignPath's [GitHub setup guide](https://docs.signpath.io/trusted-build-systems/github) for the trusted build system link, the artifact configuration and any extra job permissions it asks for. The slugs are the names you create in the SignPath dashboard. The repository needs `SIGNPATH_API_TOKEN` (a secret) and `SIGNPATH_ORGANIZATION_ID` (a variable). Because every request needs manual approval, the release run waits until an approver signs it off.

## 4. Built-in Authenticode hook (`WINDOWS_SIGN_PFX_BASE64`)

`release.yml` already contains an **Authenticode signing (optional)** step. With no secret it prints one line and the release stays unsigned. With the secret it:

1. Decodes the PFX into the runner's temp folder.
2. Finds `signtool.exe` in the Windows SDK.
3. Signs both executables with SHA-256 and an RFC 3161 timestamp.
4. Prints each signature's status.
5. Deletes the PFX in a `finally` block.

Signing runs before packaging, so the zip, the loose executables and the manifest all cover the signed bytes.

| Name | Kind | Needed | Meaning |
| --- | --- | --- | --- |
| `WINDOWS_SIGN_PFX_BASE64` | Secret | Yes, to turn signing on | The `.pfx` file, base64-encoded |
| `WINDOWS_SIGN_PFX_PASSWORD` | Secret | If the PFX has one | The PFX password |
| `WINDOWS_SIGN_TIMESTAMP_URL` | Variable | No | Timestamp server (default `http://timestamp.digicert.com`) |

Encode a PFX locally (never commit it), then paste the output into **Settings > Secrets and variables > Actions**:

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes((Resolve-Path .\signing.pfx))) | Set-Clipboard
```

**Realistic use:** since 1 June 2023 the CA/Browser Forum's Code Signing Baseline Requirements (section 6.2.7.4) require the private key of every publicly trusted code-signing certificate to live in a hardware module, a cloud HSM or a signing service, and forbid moving keys out of the module to the subscriber (section 6.2.6) ([requirements](https://cabforum.org/working-groups/code-signing/requirements/)). Our reading: a new publicly trusted certificate will not come as an exportable `.pfx`. The PFX hook is therefore for:

- a self-signed or internal-CA certificate, for test builds or machines that trust that CA (no SmartScreen benefit);
- any older certificate you legitimately hold as a PFX.

For public releases, use SignPath (section 3) or another HSM-backed signing service, and remove the PFX secret.

## 5. Verifying a download

Put the downloaded files and `NoHitch-<ver>-win64.sha256.txt` in one folder (you only need the files you want to check plus the manifest). Open PowerShell in that folder and run:

```powershell
Unblock-File .\Verify-NoHitchRelease.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\Verify-NoHitchRelease.ps1
```

`Unblock-File` removes the downloaded-file mark so PowerShell will run the script. `-ExecutionPolicy Bypass` applies to this one run only and changes no system setting. The script works in Windows PowerShell 5.1 (built into Windows 10 and 11) and PowerShell 7, with no installs. Example output:

```text
PASS  NoHitch-0.2.0-win64.zip
PASS  NoHitch-Control-Deck.exe
FAIL  nohitch-runtime.exe  (hash mismatch: expected ..., got ...)
FAIL  Verify-NoHitchRelease.ps1  (missing)

Result: 2 passed, 2 failed.
VERIFICATION FAILED: do not run these files. Download them again from the official release page.
```

A file you chose not to download shows as `FAIL ... (missing)`. That is expected; check that every file you did download says `PASS`.

| Option | Use |
| --- | --- |
| *(none)* | Uses the one `NoHitch-*-win64.sha256.txt` in the current folder, else beside the script |
| `-Directory <folder>` | Checks files in another folder, for example `-Directory "$env:USERPROFILE\Downloads"` |
| `-ManifestPath <file>` | Names the manifest when it is elsewhere or the folder holds more than one |

**Exit codes:** `0` means every listed file passed. `1` means at least one file is changed, missing, or named unsafely (absolute or with `..`). `2` means the manifest was missing, ambiguous or empty.

The same script checks the extracted zip against its internal list:

```powershell
.\Verify-NoHitchRelease.ps1 -ManifestPath .\NoHitch-0.2.0-win64\SHA256SUMS.txt
```

### Checking the publisher

```powershell
Get-AuthenticodeSignature .\NoHitch-Control-Deck.exe | Format-List Status, SignerCertificate
```

`Status : Valid` and the expected signer mean the file is signed and unchanged since signing. `NotSigned` is normal for releases built without a certificate; the SHA-256 check still applies.

### Why trust the manifest?

The manifest and the files come from the same GitHub Release, so the check catches damaged or swapped downloads (mirrors, proxies, partial downloads, a file passed around by hand). It cannot protect against someone who controls the release page itself, because they could replace the manifest too. Against that, the Authenticode signature is the stronger proof: only the holder of the signing key can produce a `Valid` signature with the expected publisher.
