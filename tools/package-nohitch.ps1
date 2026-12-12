<#
.SYNOPSIS
    Packages NoHitch into a clean, self-contained Windows x64 portable archive
    (NoHitch-<version>-win64.zip) with deterministic SHA-256 checksum manifests
    and an optional Tauri v2 NSIS installer build.

.DESCRIPTION
    Clean-room packaging script compatible with Windows PowerShell 5.1 and PowerShell 7+.
    Stages:
      - Control Deck executable
      - Runtime executable
      - SDL3.dll beside the Runtime (x64 PE; PlayStation pads through SDL's
        gamepad API) and its zlib licence as licenses/SDL3-LICENSE.txt
      - AMD's FidelityFX runtime in fidelityfx\ beside the Runtime (x64 PE;
        FSR upscaling and frame generation) and its MIT licence as
        licenses/FidelityFX-LICENSE.md
      - Compiled shader-replace/ directory (empty while no replacement shaders ship; an
        empty folder is kept in the ZIP as a folder entry, since the Runtime needs it)
      - LICENSE (strictly verified GNU GPL-3.0, excluding LGPL/AGPL)
      - README.md
      - Internal SHA256SUMS.txt (relative paths only, UTF-8 without BOM)
    Hygiene & reproducibility gates:
      - Scans all staged text files AND all staged .exe/.dll binaries (both ASCII and
        UTF-16LE bytes, even & odd offsets) for builder user-profile paths
        and workspace roots or secret patterns.
      - Uses a fixed UTC timestamp (2026-01-01T00:00:00Z) and ordinal path sorting on
        every ZIP entry so consecutive builds produce byte-identical SHA-256 hashes.
      - When -BuildNsis is enabled, verifies the NSIS installer carries $Version and was
        built at or after build start, and copies it to OutputDir only after all license
        and hygiene checks pass.
    Produces:
      - <OutputDir>\NoHitch-<version>-win64.zip
      - <OutputDir>\NoHitch-<version>-win64.sha256.txt
      - Optional: <OutputDir>\NoHitch-<version>-win64-setup.exe (with -BuildNsis)

.NOTES
    Clean release build guidance (prevents builder paths from embedding in Rust binaries):
      Before running `cargo build --release` or `npx tauri build`, strip/remap local paths:
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        $env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=/user --remap-path-prefix=$cargoHome=/cargo --remap-path-prefix=$((Get-Location).ProviderPath)=/src -C strip=symbols"
      Or configure `[profile.release] strip = "symbols"` and `--remap-path-prefix` /
      `trim-paths = "all"` in `.cargo/config.toml`.

.PARAMETER SdlDll
    SDL3.dll (Windows x64) from the official SDL3-<version>-win32-x64.zip.
    Required: packaging fails without it. When omitted, SDL3.dll is looked
    for in the repo root and in target\release.

.PARAMETER SdlLicense
    SDL's zlib licence text. Defaults to LICENSE.txt beside -SdlDll, which is
    where SDL's own win32-x64 zip puts it.

.PARAMETER FidelityFxDir
    A folder holding AMD's prebuilt FidelityFX runtime from the FidelityFX SDK
    (Kits/FidelityFX/signedbin): amd_fidelityfx_loader_dx12.dll,
    amd_fidelityfx_upscaler_dx12.dll and amd_fidelityfx_framegeneration_dx12.dll
    (x64), with the SDK's license.md (MIT for these files). Required: they ship in
    fidelityfx\ beside the Runtime, which the Control Deck sends as LARP_FSR_PATH
    (FSR upscaling and frame generation). When omitted, fidelityfx\ in the repo
    root and in target\release is looked for. NVIDIA's frame generation files are
    never packaged (docs/adr/0006-frame-generation-runtimes.md).

.EXAMPLE
    .\package-nohitch.ps1 -Version 0.2.0 -RepoRoot . -OutputDir .\dist -SdlDll .\sdl\SDL3.dll

.EXAMPLE
    .\package-nohitch.ps1 -Version 0.2.0 -RepoRoot . -OutputDir .\dist -SdlDll .\sdl\SDL3.dll -BuildNsis
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+([\-+][0-9A-Za-z\.-]+)?$')]
    [string]$Version = '0.2.0',

    [Parameter(Mandatory = $false)]
    [string]$RepoRoot = (Get-Location).ProviderPath,

    [Parameter(Mandatory = $false)]
    [string]$OutputDir = '',

    [Parameter(Mandatory = $false)]
    [string]$ControlDeckExe = '',

    [Parameter(Mandatory = $false)]
    [string]$RuntimeExe = '',

    [Parameter(Mandatory = $false)]
    [string]$ShaderReplaceDir = '',

    [Parameter(Mandatory = $false)]
    [string]$D3D12Dir = '',

    [Parameter(Mandatory = $false)]
    [string]$SdlDll = '',

    [Parameter(Mandatory = $false)]
    [string]$SdlLicense = '',

    [Parameter(Mandatory = $false)]
    [string]$FidelityFxDir = '',

    [Parameter(Mandatory = $false)]
    [string]$LicensePath = '',

    [Parameter(Mandatory = $false)]
    [string]$ReadmePath = '',

    [Parameter(Mandatory = $false)]
    [switch]$BuildNsis,

    [Parameter(Mandatory = $false)]
    [switch]$KeepStage
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$Latin1Encoding = [System.Text.Encoding]::GetEncoding(28591)
$DeterministicZipTimestamp = New-Object System.DateTimeOffset(2026, 1, 1, 0, 0, 0, [System.TimeSpan]::Zero)

function Write-Step {
    param([string]$Message)
    Write-Host "[NoHitch-Pkg] $Message"
}

function Resolve-ExistingFile {
    param(
        [string]$ExplicitPath,
        [string[]]$CandidatePaths,
        [string]$Label
    )
    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Required $Label not found at specified path: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).ProviderPath
    }
    foreach ($candidate in $CandidatePaths) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).ProviderPath
        }
    }
    throw "Could not locate required $Label. Checked: $($CandidatePaths -join ', ')"
}

function Resolve-ExistingDirectory {
    param(
        [string]$ExplicitPath,
        [string[]]$CandidatePaths,
        [string]$Label
    )
    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Container)) {
            throw "Required $Label directory not found at specified path: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).ProviderPath
    }
    foreach ($candidate in $CandidatePaths) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Container)) {
            return (Resolve-Path -LiteralPath $candidate).ProviderPath
        }
    }
    throw "Could not locate required $Label directory. Checked: $($CandidatePaths -join ', ')"
}

function Get-LowerSha256 {
    param([string]$FilePath)
    # .NET, not the hash cmdlet: Windows PowerShell started from PowerShell 7
    # (CI) inherits a module path where that cmdlet cannot load.
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($FilePath)
        try {
            $bytes = $sha.ComputeHash($stream)
            return ([System.BitConverter]::ToString($bytes)).Replace('-', '').ToLowerInvariant()
        }
        finally {
            $stream.Dispose()
        }
    }
    finally {
        $sha.Dispose()
    }
}

function Get-HygieneRules {
    $rules = New-Object System.Collections.Generic.List[hashtable]
    $rules.Add(@{ Label = 'Windows user profile path';            Pattern = '(?i)(?<![A-Za-z0-9_])[A-Z]:[\\/]Users[\\/]' })
    $rules.Add(@{ Label = 'Windows legacy profile path';          Pattern = '(?i)(?<![A-Za-z0-9_])[A-Z]:[\\/]Documents and Settings[\\/]' })
    $rules.Add(@{ Label = 'macOS user path (/Users/...)';         Pattern = '(?i)(?<![A-Za-z0-9_])/Users/[A-Za-z0-9._-]+/' })
    $rules.Add(@{ Label = 'Linux user path (/home/...)';          Pattern = '(?i)(?<![A-Za-z0-9_])/home/[A-Za-z0-9._-]+/' })
    $rules.Add(@{ Label = 'AWS access key';                       Pattern = 'AKIA[0-9A-Z]{16}' })
    $rules.Add(@{ Label = 'GitHub personal access token';         Pattern = 'ghp_[A-Za-z0-9]{20,}' })
    $rules.Add(@{ Label = 'API secret key (sk-...)';              Pattern = 'sk-[A-Za-z0-9]{20,}' })

    if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE) -and $env:USERPROFILE.Length -ge 4) {
        $escapedWin = [regex]::Escape($env:USERPROFILE)
        $escapedSlash = [regex]::Escape($env:USERPROFILE.Replace('\', '/'))
        $rules.Add(@{ Label = 'Builder USERPROFILE path'; Pattern = "(?i)$escapedWin" })
        if ($escapedSlash -ne $escapedWin) {
            $rules.Add(@{ Label = 'Builder USERPROFILE path (slash)'; Pattern = "(?i)$escapedSlash" })
        }
    }
    return $rules
}

function Assert-NoPersonalPathLeaks {
    param([string[]]$FilePaths)
    $rules = Get-HygieneRules
    foreach ($path in $FilePaths) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            continue
        }
        $text = [System.IO.File]::ReadAllText($path, $Utf8NoBom)
        foreach ($rule in $rules) {
            if ([System.Text.RegularExpressions.Regex]::IsMatch($text, $rule.Pattern)) {
                throw "Hygiene check failed: forbidden $($rule.Label) matched in text file $([System.IO.Path]::GetFileName($path))."
            }
        }
    }
}

function Assert-NoBinaryPathLeaks {
    param([string[]]$FilePaths)
    $rules = Get-HygieneRules
    $remapGuidance = 'Rebuild release binaries with RUSTFLAGS="--remap-path-prefix=$env:USERPROFILE=/user --remap-path-prefix=$env:CARGO_HOME=/cargo --remap-path-prefix=<repo>=/src -C strip=symbols" (or Cargo trim-paths) so no local builder paths are embedded.'

    foreach ($path in $FilePaths) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            continue
        }
        $bytes = [System.IO.File]::ReadAllBytes($path)
        if ($bytes.Length -eq 0) {
            continue
        }

        $views = New-Object System.Collections.Generic.List[hashtable]
        $views.Add(@{
            Encoding = 'ASCII'
            Text     = $Latin1Encoding.GetString($bytes)
        })
        if ($bytes.Length -ge 2) {
            $evenLen = $bytes.Length - ($bytes.Length % 2)
            $views.Add(@{
                Encoding = 'UTF-16LE (even)'
                Text     = [System.Text.Encoding]::Unicode.GetString($bytes, 0, $evenLen)
            })
        }
        if ($bytes.Length -ge 3) {
            $oddLen = ($bytes.Length - 1) - (($bytes.Length - 1) % 2)
            $views.Add(@{
                Encoding = 'UTF-16LE (odd)'
                Text     = [System.Text.Encoding]::Unicode.GetString($bytes, 1, $oddLen)
            })
        }

        $fileName = [System.IO.Path]::GetFileName($path)
        foreach ($view in $views) {
            foreach ($rule in $rules) {
                if ([System.Text.RegularExpressions.Regex]::IsMatch($view.Text, $rule.Pattern)) {
                    throw "Binary hygiene check failed: forbidden $($rule.Label) found in $fileName ($($view.Encoding) bytes). $remapGuidance"
                }
            }
        }
    }
}

# Every file under $Root with its path relative to $Root (forward slashes).
# The relative path is built from names while walking, never by cutting the
# full path at $Root's length: a root given as an 8.3 short path (CI's temp
# folder, with a RUNNER~1 part) lists its files in their long form.
function Get-RelativeFiles {
    param([string]$Root, [string]$Prefix = '')
    foreach ($file in [System.IO.Directory]::GetFiles($Root)) {
        $name = [System.IO.Path]::GetFileName($file)
        [pscustomobject]@{
            FullName  = $file
            Name      = $name
            Extension = [System.IO.Path]::GetExtension($file)
            RelPath   = "$Prefix$name"
        }
    }
    foreach ($dir in [System.IO.Directory]::GetDirectories($Root)) {
        Get-RelativeFiles -Root $dir -Prefix ($Prefix + [System.IO.Path]::GetFileName($dir) + '/')
    }
}

function New-DeterministicZip {
    param(
        [string]$SourceDir,
        [string]$RootFolderName,
        [string]$DestinationZip
    )
    if (Test-Path -LiteralPath $DestinationZip) {
        Remove-Item -LiteralPath $DestinationZip -Force
    }
    $sourceFull = (Resolve-Path -LiteralPath $SourceDir).ProviderPath
    $entries = @(Get-RelativeFiles -Root $sourceFull | ForEach-Object {
        [pscustomobject]@{
            FullName  = $_.FullName
            EntryName = "$RootFolderName/$($_.RelPath)"
        }
    })
    # An empty folder has no file to carry it, so it gets a folder entry of its own ("<path>/",
    # no data): shader-replace\ is empty while no replacement shaders ship, and the Runtime
    # refuses to start without it.
    # The same two spellings of the root Get-FilesUnder accepts (a short 8.3 name or its long form).
    $sourcePrefixes = @([System.IO.Path]::GetFullPath($sourceFull), $sourceFull) | ForEach-Object { $_.TrimEnd('\', '/') + '\' }
    $entries += @(Get-ChildItem -LiteralPath $sourceFull -Recurse -Directory |
        Where-Object { -not (Get-ChildItem -LiteralPath $_.FullName -Force | Select-Object -First 1) } |
        ForEach-Object {
            $full = $_.FullName
            $prefix = $sourcePrefixes | Where-Object { $full.StartsWith($_, [System.StringComparison]::OrdinalIgnoreCase) } | Select-Object -First 1
            if (-not $prefix) {
                throw "Cannot place $full under $SourceDir"
            }
            [pscustomobject]@{
                FullName  = $null
                EntryName = "$RootFolderName/$($full.Substring($prefix.Length).Replace('\', '/'))/"
            }
        })
    [System.Array]::Sort($entries, [System.Comparison[object]]{
        param($a, $b)
        [System.StringComparer]::Ordinal.Compare($a.EntryName, $b.EntryName)
    })

    $archive = [System.IO.Compression.ZipFile]::Open($DestinationZip, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($item in $entries) {
            if ($null -eq $item.FullName) {
                # A folder entry: a name ending in "/" and no data.
                $entry = $archive.CreateEntry($item.EntryName)
                $entry.LastWriteTime = $DeterministicZipTimestamp
                continue
            }
            $entry = $archive.CreateEntry($item.EntryName, [System.IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = $DeterministicZipTimestamp
            $entryStream = $entry.Open()
            try {
                $fileStream = [System.IO.File]::OpenRead($item.FullName)
                try {
                    $fileStream.CopyTo($entryStream)
                }
                finally {
                    $fileStream.Dispose()
                }
            }
            finally {
                $entryStream.Dispose()
            }
        }
    }
    finally {
        $archive.Dispose()
    }
}

# --- 1. Resolve workspace & output directories ---
$resolvedRepo = (Resolve-Path -LiteralPath $RepoRoot).ProviderPath
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $resolvedRepo 'dist'
}
if (-not (Test-Path -LiteralPath $OutputDir -PathType Container)) {
    [void](New-Item -ItemType Directory -Path $OutputDir -Force)
}
$resolvedOut = (Resolve-Path -LiteralPath $OutputDir).ProviderPath

$packageName = "NoHitch-$Version-win64"
$stageRoot = Join-Path $resolvedOut ".stage-$packageName"
$stageDir = Join-Path $stageRoot $packageName
$zipPath = Join-Path $resolvedOut "$packageName.zip"
$releaseManifestPath = Join-Path $resolvedOut "$packageName.sha256.txt"

# --- 2. Optional Tauri v2 NSIS Installer Build (defer copy to OutputDir until hygiene passes) ---
$builtNsisInstaller = $null
$nsisOutputExe = $null
if ($BuildNsis) {
    $appDir = Join-Path $resolvedRepo 'app'
    if (-not (Test-Path -LiteralPath $appDir -PathType Container)) {
        throw "Cannot run -BuildNsis: Tauri app directory not found at $appDir"
    }
    $npxCmd = Get-Command 'npx' -ErrorAction SilentlyContinue
    if (-not $npxCmd) {
        throw "Cannot run -BuildNsis: 'npx' is not installed or not on PATH."
    }

    $buildStart = Get-Date
    Write-Step "Running Tauri v2 NSIS installer build (npx tauri build --bundles nsis)..."
    Push-Location -LiteralPath $appDir
    $prevPref = $ErrorActionPreference
    $tauriExit = 0
    try {
        $ErrorActionPreference = 'Continue'
        & npx tauri build --bundles nsis 2>&1 | ForEach-Object {
            Write-Host ($_.ToString())
        }
        $tauriExit = if ($null -eq $LASTEXITCODE) { 0 } else { $LASTEXITCODE }
    }
    finally {
        $ErrorActionPreference = $prevPref
        Pop-Location
    }
    if ($tauriExit -ne 0) {
        throw "Tauri NSIS build failed with exit code $tauriExit"
    }

    $nsisCandidateDirs = @(
        (Join-Path $appDir 'src-tauri\target\release\bundle\nsis'),
        (Join-Path $resolvedRepo 'target\release\bundle\nsis')
    )
    $existingNsisDirs = @($nsisCandidateDirs | Where-Object { Test-Path -LiteralPath $_ -PathType Container })
    if ($existingNsisDirs.Count -eq 0) {
        throw "NSIS bundle directory not found after build. Checked: $($nsisCandidateDirs -join ', ')"
    }

    $allInstallers = @(foreach ($dir in $existingNsisDirs) {
        Get-ChildItem -LiteralPath $dir -Filter '*-setup.exe' -File
    })
    if ($allInstallers.Count -eq 0) {
        throw "No *-setup.exe installer artifact found in: $($existingNsisDirs -join ', ')"
    }

    # The whole version field: '-' or '+' after it would mean a pre-release or build of it.
    $versionPattern = '(?<![0-9A-Za-z\.])' + [regex]::Escape($Version) + '(?![0-9A-Za-z\.+-])'
    $matchedInstallers = @($allInstallers | Where-Object {
        ($_.Name -match $versionPattern) -and ($_.LastWriteTime -ge $buildStart)
    } | Sort-Object -Property LastWriteTimeUtc -Descending)

    if ($matchedInstallers.Count -eq 0) {
        $foundSummary = ($allInstallers | ForEach-Object {
            "$($_.Name) (LastWriteTime=$($_.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')))"
        }) -join '; '
        throw "No fresh NSIS installer matching version '$Version' with LastWriteTime >= $($buildStart.ToString('yyyy-MM-dd HH:mm:ss')) found. Rejected candidate(s): $foundSummary"
    }

    $builtNsisInstaller = $matchedInstallers[0]
    Write-Step "Verified fresh NSIS installer candidate: $($builtNsisInstaller.Name) (deferred copy until hygiene/license checks pass)"
}

# --- 3. Locate required release inputs ---
$resolvedControlDeck = Resolve-ExistingFile -ExplicitPath $ControlDeckExe -Label 'Control Deck executable' -CandidatePaths @(
    (Join-Path $resolvedRepo 'app\src-tauri\target\release\nohitch-control-deck.exe'),
    (Join-Path $resolvedRepo 'app\src-tauri\target\release\NoHitch.exe'),
    (Join-Path $resolvedRepo 'app\src-tauri\target\release\nohitch.exe'),
    (Join-Path $resolvedRepo 'target\release\nohitch-control-deck.exe')
)

$resolvedRuntime = Resolve-ExistingFile -ExplicitPath $RuntimeExe -Label 'Runtime executable' -CandidatePaths @(
    (Join-Path $resolvedRepo 'target\release\nohitch-runtime.exe'),
    (Join-Path $resolvedRepo 'target\release\larp-runtime.exe'),
    (Join-Path $resolvedRepo 'target\release\larp.exe')
)

$resolvedShaders = Resolve-ExistingDirectory -ExplicitPath $ShaderReplaceDir -Label 'compiled shader-replace' -CandidatePaths @(
    (Join-Path $resolvedRepo 'target\shader-replace'),
    (Join-Path $resolvedRepo 'shader-replace'),
    (Join-Path $resolvedRepo 'target\release\shader-replace'),
    (Join-Path $resolvedRepo 'assets\shader-replace'),
    (Join-Path $resolvedRepo 'shaders\replace')
)

$resolvedD3D12Dir = ''
if (-not [string]::IsNullOrWhiteSpace($D3D12Dir)) {
    if (-not (Test-Path -LiteralPath $D3D12Dir -PathType Container)) {
        throw "Required D3D12 Agility SDK directory not found at specified path: $D3D12Dir"
    }
    $resolvedD3D12Dir = (Resolve-Path -LiteralPath $D3D12Dir).ProviderPath
}
else {
    foreach ($d3dCand in @((Join-Path $resolvedRepo 'D3D12'), (Join-Path $resolvedRepo 'target\release\D3D12'))) {
        if (Test-Path -LiteralPath (Join-Path $d3dCand 'D3D12Core.dll') -PathType Leaf) {
            $resolvedD3D12Dir = (Resolve-Path -LiteralPath $d3dCand).ProviderPath
            break
        }
    }
}

# SDL3.dll beside the Runtime: without it the Runtime reads pads through
# XInput only, which sees no DualShock 4 or DualSense.
$resolvedSdlDll = Resolve-ExistingFile -ExplicitPath $SdlDll -Label 'SDL3.dll (pass -SdlDll)' -CandidatePaths @(
    (Join-Path $resolvedRepo 'SDL3.dll'),
    (Join-Path $resolvedRepo 'target\release\SDL3.dll')
)
if ([System.IO.Path]::GetFileName($resolvedSdlDll) -ne 'SDL3.dll') {
    throw "-SdlDll must name a file called SDL3.dll (the Runtime loads that name): $resolvedSdlDll"
}
# PE machine field: 0x8664 is x64. An x86 or arm64 DLL would not load.
function Get-PeMachine {
    param([string]$FilePath)
    $bytes = [System.IO.File]::ReadAllBytes($FilePath)
    if (($bytes.Length -ge 0x40) -and ($bytes[0] -eq 0x4D) -and ($bytes[1] -eq 0x5A)) {
        $peOffset = [System.BitConverter]::ToInt32($bytes, 0x3C)
        if (($peOffset -gt 0) -and (($peOffset + 6) -le $bytes.Length) -and
            ($bytes[$peOffset] -eq 0x50) -and ($bytes[$peOffset + 1] -eq 0x45) -and
            ($bytes[$peOffset + 2] -eq 0) -and ($bytes[$peOffset + 3] -eq 0)) {
            return [int][System.BitConverter]::ToUInt16($bytes, $peOffset + 4)
        }
    }
    return -1
}
$sdlMachine = Get-PeMachine -FilePath $resolvedSdlDll
if ($sdlMachine -ne 0x8664) {
    throw "SDL3.dll is not an x64 Windows DLL (PE machine $('0x{0:X4}' -f $sdlMachine)); use SDL3-<version>-win32-x64.zip: $resolvedSdlDll"
}

$resolvedSdlLicense = Resolve-ExistingFile -ExplicitPath $SdlLicense -Label 'SDL3 licence (pass -SdlLicense)' -CandidatePaths @(
    (Join-Path (Split-Path -Path $resolvedSdlDll -Parent) 'LICENSE.txt')
)
$sdlLicenseFlat = ([System.IO.File]::ReadAllText($resolvedSdlLicense, $Utf8NoBom)) -replace '\s+', ' '
if (
    ($sdlLicenseFlat -cnotmatch "This software is provided 'as-is'") -or
    ($sdlLicenseFlat -cnotmatch 'Permission is granted to anyone to use this software for any purpose')
) {
    throw "SDL3 licence verification failed: $resolvedSdlLicense is not SDL's zlib licence text."
}

# AMD's FidelityFX runtime in fidelityfx\ beside the Runtime: the Control Deck sends that
# folder as LARP_FSR_PATH; without it FSR upscaling and FSR frame generation are off.
$FidelityFxDlls = @(
    'amd_fidelityfx_loader_dx12.dll',
    'amd_fidelityfx_upscaler_dx12.dll',
    'amd_fidelityfx_framegeneration_dx12.dll'
)
$resolvedFfxDir = Resolve-ExistingDirectory -ExplicitPath $FidelityFxDir -Label 'AMD FidelityFX runtime (pass -FidelityFxDir)' -CandidatePaths @(
    (Join-Path $resolvedRepo 'fidelityfx'),
    (Join-Path $resolvedRepo 'target\release\fidelityfx')
)
foreach ($ffxName in $FidelityFxDlls) {
    $ffxPath = Join-Path $resolvedFfxDir $ffxName
    if (-not (Test-Path -LiteralPath $ffxPath -PathType Leaf)) {
        throw "AMD FidelityFX runtime is missing $ffxName in $resolvedFfxDir."
    }
    $ffxMachine = Get-PeMachine -FilePath $ffxPath
    if ($ffxMachine -ne 0x8664) {
        throw "AMD FidelityFX $ffxName is not an x64 Windows DLL (PE machine $('0x{0:X4}' -f $ffxMachine)): $ffxPath"
    }
}
$resolvedFfxLicense = Join-Path $resolvedFfxDir 'license.md'
if (-not (Test-Path -LiteralPath $resolvedFfxLicense -PathType Leaf)) {
    throw "AMD FidelityFX licence (license.md from the SDK's Kits/FidelityFX/docs) is missing in $resolvedFfxDir."
}
$ffxLicenseFlat = ([System.IO.File]::ReadAllText($resolvedFfxLicense, $Utf8NoBom)) -replace '\s+', ' '
if (
    ($ffxLicenseFlat -cnotmatch 'Advanced Micro Devices') -or
    ($ffxLicenseFlat -cnotmatch 'Permission is hereby granted, free of charge')
) {
    throw "AMD FidelityFX licence verification failed: $resolvedFfxLicense is not the FidelityFX SDK licence text."
}

$resolvedLicense = Resolve-ExistingFile -ExplicitPath $LicensePath -Label 'LICENSE (GPL-3.0)' -CandidatePaths @(
    (Join-Path $resolvedRepo 'LICENSE'),
    (Join-Path $resolvedRepo 'LICENSE.txt'),
    (Join-Path $resolvedRepo 'COPYING')
)

$resolvedReadme = Resolve-ExistingFile -ExplicitPath $ReadmePath -Label 'README.md' -CandidatePaths @(
    (Join-Path $resolvedRepo 'README.md'),
    (Join-Path $resolvedRepo 'docs\PORTABLE-README.md')
)

# The default mouse and keyboard layout: the Control Deck sends bindings.ini next to
# the Runtime as LARP_MNK_BINDINGS; without it menus ignore the mouse.
$resolvedBindings = Resolve-ExistingFile -ExplicitPath '' -Label 'bindings.ini (assets\bindings.ini)' -CandidatePaths @(
    (Join-Path $resolvedRepo 'assets\bindings.ini')
)

# Strictly verify GNU GPL-3.0 license text (reject LGPL / AGPL) before staging
$licenseText = [System.IO.File]::ReadAllText($resolvedLicense, $Utf8NoBom)
if (
    ($licenseText -cnotmatch 'GNU GENERAL PUBLIC LICENSE') -or
    ($licenseText -cnotmatch 'Version 3, 29 June 2007') -or
    ($licenseText -cmatch 'LESSER') -or
    ($licenseText -cmatch 'AFFERO')
) {
    throw "LICENSE verification failed: $resolvedLicense must be GNU GPL-3.0 ('GNU GENERAL PUBLIC LICENSE', 'Version 3, 29 June 2007', excluding LESSER/AFFERO)."
}

# --- 4. Stage clean portable directory ---
Write-Step "Staging portable package $packageName..."
if (Test-Path -LiteralPath $stageRoot) {
    Remove-Item -LiteralPath $stageRoot -Recurse -Force
}
[void](New-Item -ItemType Directory -Path $stageDir -Force)

$copiedShaderCount = 0
$zipHash = ''
try {
    Copy-Item -LiteralPath $resolvedControlDeck -Destination (Join-Path $stageDir 'NoHitch-Control-Deck.exe') -Force
    Copy-Item -LiteralPath $resolvedRuntime -Destination (Join-Path $stageDir 'nohitch-runtime.exe') -Force
    Copy-Item -LiteralPath $resolvedSdlDll -Destination (Join-Path $stageDir 'SDL3.dll') -Force
    $stagedLicensesDir = Join-Path $stageDir 'licenses'
    [void](New-Item -ItemType Directory -Path $stagedLicensesDir -Force)
    $stagedSdlLicense = Join-Path $stagedLicensesDir 'SDL3-LICENSE.txt'
    Copy-Item -LiteralPath $resolvedSdlLicense -Destination $stagedSdlLicense -Force
    Write-Step "Staged SDL3.dll beside nohitch-runtime.exe and licenses\SDL3-LICENSE.txt."
    $stagedFfxDir = Join-Path $stageDir 'fidelityfx'
    [void](New-Item -ItemType Directory -Path $stagedFfxDir -Force)
    foreach ($ffxName in $FidelityFxDlls) {
        Copy-Item -LiteralPath (Join-Path $resolvedFfxDir $ffxName) -Destination (Join-Path $stagedFfxDir $ffxName) -Force
    }
    Copy-Item -LiteralPath $resolvedFfxLicense -Destination (Join-Path $stagedLicensesDir 'FidelityFX-LICENSE.md') -Force
    Write-Step "Staged AMD's FidelityFX runtime in fidelityfx\ and licenses\FidelityFX-LICENSE.md."
    Copy-Item -LiteralPath $resolvedLicense -Destination (Join-Path $stageDir 'LICENSE') -Force
    Copy-Item -LiteralPath $resolvedReadme -Destination (Join-Path $stageDir 'README.md') -Force
    Copy-Item -LiteralPath $resolvedBindings -Destination (Join-Path $stageDir 'bindings.ini') -Force

    # The runtime links the vendored AMD D3D12 Memory Allocator (MIT): its
    # copyright and permission notice must ship with every binary copy.
    $stagedThirdPartyDir = Join-Path $stageDir 'third-party\D3D12MemoryAllocator'
    [void](New-Item -ItemType Directory -Path $stagedThirdPartyDir -Force)
    foreach ($noticeName in @('LICENSE.txt', 'NOTICES.txt')) {
        $noticeSource = Join-Path $resolvedRepo "crates\larp-gpu\d3d12ma\$noticeName"
        if (-not (Test-Path -LiteralPath $noticeSource -PathType Leaf)) {
            throw "Required third-party notice not found: crates/larp-gpu/d3d12ma/$noticeName"
        }
        Copy-Item -LiteralPath $noticeSource -Destination (Join-Path $stagedThirdPartyDir $noticeName) -Force
    }

    # Copy compiled shader-replace/ while excluding debug/temp junk
    $stagedShadersDir = Join-Path $stageDir 'shader-replace'
    [void](New-Item -ItemType Directory -Path $stagedShadersDir -Force)
    $excludedExts = @('.pdb', '.tmp', '.log', '.ilk', '.exp', '.lib')
    $excludedNames = @('.DS_Store', 'Thumbs.db')

    $shaderFiles = @(Get-RelativeFiles -Root $resolvedShaders | Sort-Object -Property RelPath)
    foreach ($sf in $shaderFiles) {
        if ($excludedExts -contains $sf.Extension.ToLowerInvariant()) { continue }
        if ($excludedNames -contains $sf.Name) { continue }
        $destShader = Join-Path $stagedShadersDir ($sf.RelPath.Replace('/', '\'))
        $destParent = Split-Path -Path $destShader -Parent
        if (-not (Test-Path -LiteralPath $destParent -PathType Container)) {
            [void](New-Item -ItemType Directory -Path $destParent -Force)
        }
        Copy-Item -LiteralPath $sf.FullName -Destination $destShader -Force
        $copiedShaderCount++
    }
    if ($copiedShaderCount -eq 0) {
        # No replacement shaders ship today: the folder goes into the package empty, because the
        # Runtime refuses to start without it (New-DeterministicZip keeps empty folders).
        Write-Step "No replacement shaders in $resolvedShaders; shader-replace\ ships empty (every program runs as translated)."
    }

    # Copy Microsoft DirectX 12 Agility SDK runtime DLLs (D3D12Core.dll / d3d12SDKLayers.dll) when provided
    if (-not [string]::IsNullOrWhiteSpace($resolvedD3D12Dir)) {
        $coreDll = Join-Path $resolvedD3D12Dir 'D3D12Core.dll'
        if (-not (Test-Path -LiteralPath $coreDll -PathType Leaf)) {
            throw "D3D12 Agility SDK directory is missing required D3D12Core.dll: $resolvedD3D12Dir"
        }
        $stagedD3D12Dir = Join-Path $stageDir 'D3D12'
        [void](New-Item -ItemType Directory -Path $stagedD3D12Dir -Force)
        Copy-Item -LiteralPath $coreDll -Destination (Join-Path $stagedD3D12Dir 'D3D12Core.dll') -Force
        $layersDll = Join-Path $resolvedD3D12Dir 'd3d12SDKLayers.dll'
        if (Test-Path -LiteralPath $layersDll -PathType Leaf) {
            Copy-Item -LiteralPath $layersDll -Destination (Join-Path $stagedD3D12Dir 'd3d12SDKLayers.dll') -Force
        }
        Write-Step "Staged DirectX 12 Agility SDK into D3D12\."
    }

    # --- 5. Generate internal SHA256SUMS.txt (ordinal-sorted relative forward-slash paths) ---
    $stageEntries = @(Get-RelativeFiles -Root $stageDir | ForEach-Object {
        [pscustomobject]@{
            FullName = $_.FullName
            RelPath  = $_.RelPath
        }
    })
    [System.Array]::Sort($stageEntries, [System.Comparison[object]]{
        param($a, $b)
        [System.StringComparer]::Ordinal.Compare($a.RelPath, $b.RelPath)
    })

    $internalManifestLines = New-Object System.Collections.Generic.List[string]
    foreach ($item in $stageEntries) {
        $hash = Get-LowerSha256 -FilePath $item.FullName
        $internalManifestLines.Add("$hash  $($item.RelPath)")
    }
    $internalManifestPath = Join-Path $stageDir 'SHA256SUMS.txt'
    [System.IO.File]::WriteAllText(
        $internalManifestPath,
        (($internalManifestLines -join "`n") + "`n"),
        $Utf8NoBom
    )

    # --- 6. Hygiene checks on staged text files AND staged binaries (ASCII + UTF-16LE) ---
    $textExts = @('.txt', '.md', '.json', '.toml', '.yaml', '.yml', '.ini', '.cfg', '.hlsl', '.glsl', '.xml')
    # Every staged file with a text extension (bindings.ini, licences, the manifest, shader
    # folder text), plus LICENSE, which has none: a list kept by hand missed new ones.
    $stagedTextFiles = New-Object System.Collections.Generic.List[string]
    $stagedTextFiles.Add((Join-Path $stageDir 'LICENSE'))
    foreach ($sf in (Get-ChildItem -LiteralPath $stageDir -Recurse -File)) {
        if ($textExts -contains $sf.Extension.ToLowerInvariant()) {
            $stagedTextFiles.Add($sf.FullName)
        }
    }
    Assert-NoPersonalPathLeaks -FilePaths $stagedTextFiles.ToArray()

    $stagedBinaryFiles = New-Object System.Collections.Generic.List[string]
    foreach ($bf in (Get-ChildItem -LiteralPath $stageDir -Recurse -File)) {
        $ext = $bf.Extension.ToLowerInvariant()
        if (($ext -eq '.exe') -or ($ext -eq '.dll')) {
            $stagedBinaryFiles.Add($bf.FullName)
        }
    }
    if ($builtNsisInstaller) {
        $stagedBinaryFiles.Add($builtNsisInstaller.FullName)
    }
    Assert-NoBinaryPathLeaks -FilePaths $stagedBinaryFiles.ToArray()

    # --- 7. Build deterministic portable zip & copy verified NSIS installer ---
    Write-Step "Creating portable archive $([System.IO.Path]::GetFileName($zipPath))..."
    New-DeterministicZip -SourceDir $stageDir -RootFolderName $packageName -DestinationZip $zipPath

    if ($builtNsisInstaller) {
        $nsisOutputExe = Join-Path $resolvedOut "$packageName-setup.exe"
        Copy-Item -LiteralPath $builtNsisInstaller.FullName -Destination $nsisOutputExe -Force
        Write-Step "Collected NSIS installer: $([System.IO.Path]::GetFileName($nsisOutputExe))"
    }

    # --- 8. Write release-level SHA-256 checksum manifest ---
    $releaseManifestLines = New-Object System.Collections.Generic.List[string]
    $zipHash = Get-LowerSha256 -FilePath $zipPath
    $releaseManifestLines.Add("$zipHash  $([System.IO.Path]::GetFileName($zipPath))")

    if ($nsisOutputExe -and (Test-Path -LiteralPath $nsisOutputExe -PathType Leaf)) {
        $nsisHash = Get-LowerSha256 -FilePath $nsisOutputExe
        $releaseManifestLines.Add("$nsisHash  $([System.IO.Path]::GetFileName($nsisOutputExe))")
    }

    [System.IO.File]::WriteAllText(
        $releaseManifestPath,
        (($releaseManifestLines -join "`n") + "`n"),
        $Utf8NoBom
    )
    Assert-NoPersonalPathLeaks -FilePaths @($releaseManifestPath)
}
finally {
    # --- 9. Cleanup staging unless -KeepStage ---
    if (-not $KeepStage -and (Test-Path -LiteralPath $stageRoot)) {
        Remove-Item -LiteralPath $stageRoot -Recurse -Force
    }
}

$zipSizeMb = [Math]::Round(((Get-Item -LiteralPath $zipPath).Length / 1MB), 2)
Write-Step "Package complete: $([System.IO.Path]::GetFileName($zipPath)) ($zipSizeMb MB, $copiedShaderCount shader file(s))"
Write-Step "SHA-256 manifest: $([System.IO.Path]::GetFileName($releaseManifestPath))"

[pscustomobject]@{
    Version          = $Version
    ZipPath          = $zipPath
    ZipSha256        = $zipHash
    ManifestPath     = $releaseManifestPath
    NsisInstaller    = $nsisOutputExe
    ShaderFileCount  = $copiedShaderCount
}
