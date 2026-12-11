<#
.SYNOPSIS
    Verifies downloaded NoHitch release files against their SHA-256 manifest.

.DESCRIPTION
    Reads NoHitch-<version>-win64.sha256.txt (lines of "<64 hex>  <file name>",
    the format sha256sum writes) and checks every file it names:

      PASS  <file>                    the file's SHA-256 matches
      FAIL  <file>  (hash mismatch)   the file was changed or damaged
      FAIL  <file>  (missing)         the file is not in the folder
      FAIL  <file>  (unsafe path)     the name is absolute or climbs out with ..
      FAIL  line N  (malformed)       the line is not "<hash>  <name>"

    Exit codes: 0 = every file passed; 1 = at least one FAIL;
    2 = usage error (manifest not found, ambiguous or empty).

    Works in Windows PowerShell 5.1 and PowerShell 7+, with no modules or
    downloads. It also verifies SHA256SUMS.txt inside the extracted zip.

.PARAMETER ManifestPath
    The .sha256.txt manifest. Default: the one NoHitch-*-win64.sha256.txt in
    -Directory, else in the current folder, else beside this script.

.PARAMETER Directory
    The folder holding the downloaded files. Default: the manifest's folder.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\Verify-NoHitchRelease.ps1

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\Verify-NoHitchRelease.ps1 -Directory "$env:USERPROFILE\Downloads"

.EXAMPLE
    .\Verify-NoHitchRelease.ps1 -ManifestPath .\NoHitch-0.2.0-win64.sha256.txt -Directory .\files
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [string]$ManifestPath = '',

    [Parameter(Mandatory = $false)]
    [string]$Directory = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ManifestFilter = 'NoHitch-*-win64.sha256.txt'

function Write-UsageError {
    param([string]$Message)
    [Console]::Error.WriteLine("ERROR: $Message")
}

function Find-Manifest {
    param([string[]]$SearchDirs)
    foreach ($dir in $SearchDirs) {
        if ([string]::IsNullOrWhiteSpace($dir)) { continue }
        if (-not (Test-Path -LiteralPath $dir -PathType Container)) { continue }
        $found = @(Get-ChildItem -LiteralPath $dir -Filter $ManifestFilter -File)
        if ($found.Count -eq 1) {
            return $found[0].FullName
        }
        if ($found.Count -gt 1) {
            $names = ($found | ForEach-Object { $_.Name }) -join ', '
            throw "More than one manifest in ${dir}: $names. Name one with -ManifestPath."
        }
    }
    return $null
}

function Get-Sha256Hex {
    param([string]$FilePath)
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

function Test-SafeRelativeName {
    param([string]$Name)
    if ([string]::IsNullOrWhiteSpace($Name)) { return $false }
    if ($Name.Contains(':')) { return $false }
    if ($Name.StartsWith('/') -or $Name.StartsWith('\')) { return $false }
    if ([System.IO.Path]::IsPathRooted($Name)) { return $false }
    foreach ($segment in ($Name -split '[\\/]')) {
        if ($segment -eq '..') { return $false }
    }
    return $true
}

# --- 1. Find the manifest and the folder to check ---
try {
    if ([string]::IsNullOrWhiteSpace($ManifestPath)) {
        $searchDirs = @()
        if (-not [string]::IsNullOrWhiteSpace($Directory)) {
            $searchDirs += $Directory
        }
        else {
            $searchDirs += (Get-Location).ProviderPath
            $searchDirs += $PSScriptRoot
        }
        $ManifestPath = Find-Manifest -SearchDirs $searchDirs
        if ($null -eq $ManifestPath) {
            Write-UsageError "No $ManifestFilter found in: $($searchDirs -join ', '). Download it beside the release files or pass -ManifestPath."
            exit 2
        }
    }
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        Write-UsageError "Manifest not found: $ManifestPath"
        exit 2
    }
    $ManifestPath = (Resolve-Path -LiteralPath $ManifestPath).ProviderPath

    if ([string]::IsNullOrWhiteSpace($Directory)) {
        $Directory = Split-Path -Path $ManifestPath -Parent
    }
    if (-not (Test-Path -LiteralPath $Directory -PathType Container)) {
        Write-UsageError "Directory not found: $Directory"
        exit 2
    }
    $Directory = (Resolve-Path -LiteralPath $Directory).ProviderPath
}
catch {
    Write-UsageError $_.Exception.Message
    exit 2
}

# --- 2. Read the manifest (BOM, CRLF and LF all accepted) ---
$text = [System.IO.File]::ReadAllText($ManifestPath, (New-Object System.Text.UTF8Encoding($false)))
$text = $text.TrimStart([char]0xFEFF)
$lines = $text -split "`r`n|`n|`r"

Write-Host "NoHitch release check"
Write-Host "  Manifest : $ManifestPath"
Write-Host "  Folder   : $Directory"
Write-Host ''

$passed = 0
$failed = 0
$entries = 0
$lineNumber = 0

foreach ($rawLine in $lines) {
    $lineNumber++
    $line = $rawLine.Trim()
    if ($line.Length -eq 0) { continue }
    if ($line.StartsWith('#')) { continue }
    $entries++

    $m = [System.Text.RegularExpressions.Regex]::Match($line, '^([0-9A-Fa-f]{64}) [ *](.+)$')
    if (-not $m.Success) {
        Write-Host "FAIL  line $lineNumber  (malformed: expected '<64 hex>  <file name>')" -ForegroundColor Red
        $failed++
        continue
    }
    $expected = $m.Groups[1].Value.ToLowerInvariant()
    $name = $m.Groups[2].Value.Trim()

    if (-not (Test-SafeRelativeName -Name $name)) {
        Write-Host "FAIL  $name  (unsafe path, not read)" -ForegroundColor Red
        $failed++
        continue
    }

    $filePath = Join-Path $Directory ($name.Replace('/', '\'))
    if (-not (Test-Path -LiteralPath $filePath -PathType Leaf)) {
        Write-Host "FAIL  $name  (missing)" -ForegroundColor Red
        $failed++
        continue
    }

    $actual = Get-Sha256Hex -FilePath $filePath
    if ($actual -eq $expected) {
        Write-Host "PASS  $name" -ForegroundColor Green
        $passed++
    }
    else {
        Write-Host "FAIL  $name  (hash mismatch: expected $expected, got $actual)" -ForegroundColor Red
        $failed++
    }
}

if ($entries -eq 0) {
    Write-UsageError "Manifest has no entries: $ManifestPath"
    exit 2
}

Write-Host ''
Write-Host "Result: $passed passed, $failed failed."
if ($failed -gt 0) {
    Write-Host 'VERIFICATION FAILED: do not run these files. Download them again from the official release page.' -ForegroundColor Red
    exit 1
}
Write-Host 'ALL FILES VERIFIED.' -ForegroundColor Green
exit 0
