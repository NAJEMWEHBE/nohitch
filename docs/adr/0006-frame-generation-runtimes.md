# 0006. Ship AMD's FSR Runtime In The Zip, Fetch NVIDIA's Frame Generation Files On The User's Click

The Runtime already has two frame generators: DLSS frame generation through NVIDIA Streamline (`crates/larp-gpu/src/dlssfg.rs`, `streamline.rs`) and FSR frame generation through AMD's FidelityFX runtime (`fsrfg.rs`, `ffx.rs`). Neither ran for users, because the release had none of the vendor files either one loads. Both sets are closed-source binaries under their vendors' licences, and NoHitch is GPL-3.0-or-later, so each set needs a decision about whether it may sit inside the release zip.

## Context

### AMD FidelityFX runtime (FSR upscaling and FSR frame generation)

- Files: `amd_fidelityfx_loader_dx12.dll`, `amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`. `ffx.rs` loads the loader from the folder named by `LARP_FSR_PATH`; the loader finds the other two beside it.
- Source: AMD's [FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK) v2.4.0, tag commit `7539ae8b6568ad29ed78a753404351daf3b5cca7`, folder `Kits/FidelityFX/signedbin/`. The tag has no release assets; the files are fetched from `https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/...`.
- SHA-256 (computed from that download):

  | File | Bytes | SHA-256 |
  | --- | --- | --- |
  | `signedbin/amd_fidelityfx_loader_dx12.dll` | 39,184 | `e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb` |
  | `signedbin/amd_fidelityfx_upscaler_dx12.dll` | 57,664,272 | `aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace` |
  | `signedbin/amd_fidelityfx_framegeneration_dx12.dll` | 29,679,376 | `e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6` |
  | `docs/license.md` | 65,770 | `32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb` |

- Licence: the SDK's `Kits/FidelityFX/docs/license.md` opens with AMD's binary-only licence "for all files except as noted below", then lists files that "are subject to the following license", which is the MIT licence. All three DLLs above are on that list (`Kits\FidelityFX\signedbin\amd_fidelityfx_loader_dx12.dll`, `..._upscaler_dx12.dll`, `..._framegeneration_dx12.dll`). MIT allows redistribution with the copyright and permission notice, and is compatible with shipping beside GPL-3.0 code: the DLLs are separate files loaded at run time, and MIT terms place no restriction GPL forbids.

### NVIDIA Streamline and DLSS frame generation

- Files `streamline.rs` needs: `sl.interposer.dll`, `sl.common.dll`, `sl.dlss_g.dll`, `sl.reflex.dll`, `sl.pcl.dll`, `nvngx_dlssg.dll`; plus `nvngx_dlss.dll` for DLSS upscaling (`LARP_DLSS_PATH`).
- Source: NVIDIA's [Streamline](https://github.com/NVIDIA-RTX/Streamline) v2.14.16 (the `SDK_VERSION` in `streamline.rs`), release asset `https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip`, 276,016,170 bytes, SHA-256 `32041e51db0cab709a271b72a352281b690c2abbd669a827809401a5dd23956b` (computed from the download; it equals the digest GitHub lists for the asset). The files sit in the zip's `bin/x64/`.
- Licences: Streamline's own code (`license.txt`) is MIT. The DLSS binaries (`nvngx_dlss.dll`, `nvngx_dlssg.dll`) are under the NVIDIA RTX SDKs licence (`bin/x64/nvngx_dlss.license.txt`, the same text as `external/ngx-sdk/license.txt`), which says:
  - 4(b): "you may not distribute or sublicense the SDK as a stand-alone product";
  - 4(e): "You may not use the SDK in any manner that would cause it to become subject to an open source software license", one condition of which is being "redistributable at no charge";
  - 2(c): an application that distributes the SDK must do so under terms at least as protective as NVIDIA's.

  A GPL-3.0 zip given away at no charge cannot meet 4(e) or 2(c). The DLSS binaries therefore cannot ship in the NoHitch release.

## Decision

- **AMD's FidelityFX runtime ships in the release zip**, in `fidelityfx\` beside `nohitch-runtime.exe`, with `license.md` as `licenses/FidelityFX-LICENSE.md`. `.github/workflows/release.yml` pins `FFX_SDK_VERSION` and `FFX_SDK_COMMIT` and each file's SHA-256 above; `tools/package-nohitch.ps1 -FidelityFxDir` refuses to package without the three x64 DLLs and the MIT text. The Control Deck sends `LARP_FSR_PATH` = that folder.
- **NVIDIA's files are never in the zip, the repository or CI.** The Control Deck's Auto-Detect offers the download on NVIDIA RTX cards: **Get NVIDIA frame generation files** on RTX 40 and 50 cards, **Get NVIDIA DLSS upscaler files** on older RTX cards, which gain the DLSS upscaler only. Only on the user's click, after showing the download size (276 MB), the source and a link to NVIDIA's licence, the Deck downloads the pinned Streamline release zip from NVIDIA's GitHub release, checks its size and SHA-256, and extracts the seven DLLs plus the three licence texts into `streamline\` inside the Deck's state folder. The Deck sends that folder as `LARP_STREAMLINE_DIR` and `LARP_DLSS_PATH`. The user obtains NVIDIA's files from NVIDIA directly, under NVIDIA's terms.
- **Auto-Detect picks the upscaler and the generator.** RTX cards with the NVIDIA files present get the DLSS upscaler; without them they get FSR's, because the DLSS model is one of those files and the Runtime would otherwise keep the title's own upscaler, which leaves frame generation off. RTX 40 and 50 cards with the files get DLSS frame generation; every other card, and RTX cards without the files, get FSR frame generation (2x) when the display leaves enough room. Frame generation needs the layer's upscaler on, so it stays off at native resolution and for quality-first profiles.
- The user can still pick the generator by hand (**DLSS Frame Gen** or **FSR Frame Gen** in the profile's present mode). If DLSS is picked and NVIDIA's files are missing, the launcher sends FSR instead (`LARP_UPSCALER=fsr` without `nvngx_dlss.dll`, `LARP_FRAME_GENERATOR=fsr` without Streamline) and says why; if AMD's `fidelityfx\` folder is missing too, its warning says that nothing will upscale or generate frames.

## Consequences

- FSR upscaling and FSR frame generation work out of the box on every DirectX 12 GPU, at the cost of about 87 MB more unpacked (about 54 MB more in the compressed zip).
- DLSS frame generation is one click away on NVIDIA RTX cards, never automatic, and stays out of the GPL release. Bumping Streamline means changing `STREAMLINE_*` in `app/src-tauri/src/nvidia_files.rs` and `app/src/contracts/nvidiaFiles.ts` together (a test checks they match) and `SDK_VERSION` in `streamline.rs`.
- Bumping the FidelityFX SDK means new `FFX_SDK_VERSION`, `FFX_SDK_COMMIT` and per-file SHA-256s in `release.yml`, after re-reading its `license.md` to confirm the DLLs are still on the MIT list.
- Neither vendor's files have been run against a game in this change; that is checked separately.
