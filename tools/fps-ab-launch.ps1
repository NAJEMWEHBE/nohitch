<#
.SYNOPSIS
    Single-variable A/B FPS profiling launcher for NoHitch Runtime.

.DESCRIPTION
    Windows PowerShell 5.1+ compatible launcher that resets every FPS profiling
    environment toggle to an explicit baseline with LARP_FRAME_TIMELINE=1 enabled,
    then flips exactly one variable for each named A/B variant.

    Use -DryRun to emit the resolved launch plan, effective environment, and
    single-variable diff as JSON without launching any process or touching disk.

.EXAMPLE
    .\tools\fps-ab-launch.ps1 -RuntimeExe .\nohitch-runtime.exe -TitleExe .\title.exe -LogDir .\logs -Variant bind-cache -DryRun
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$RuntimeExe,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$TitleExe,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$LogDir,

    [Parameter(Mandatory = $false)]
    [ValidateSet(
        'baseline',
        'card-times',
        'async-submit',
        'bind-cache',
        'heap-inline',
        'subrender-5',
        'cores-shared',
        'lockfree-views',
        'custom'
    )]
    [string]$Variant = 'baseline',

    [Parameter(Mandatory = $false)]
    [string]$Resolution = '',

    [Parameter(Mandatory = $false)]
    [ValidateRange(0, 1000)]
    [int]$FrameRate = 0,

    [Parameter(Mandatory = $false)]
    [ValidateRange(0, 3600)]
    [int]$EtwSeconds = 0,

    [Parameter(Mandatory = $false)]
    [hashtable]$CustomEnv = @{},

    [Parameter(Mandatory = $false)]
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Get-BaselineEnv {
    $envMap = [ordered]@{
        'LARP_ASYNC_COMPUTE'     = '0'
        'LARP_ASYNC_SUBMIT'      = '0'
        'LARP_BIND_CACHE'        = '0'
        'LARP_CARD_TIMES'        = '0'
        'LARP_CORES'             = 'fast'
        'LARP_FRAME_TIMELINE'    = '1'
        'LARP_HEAP_COPY_QUEUE'   = '1'
        'LARP_LOCKFREE_VIEWS'    = '0'
        'LARP_SUBRENDER_WORKERS' = '8'
    }
    return $envMap
}

function Copy-OrderedHashtable {
    param([System.Collections.IDictionary]$Source)
    $copy = [ordered]@{}
    foreach ($key in $Source.Keys) {
        $copy[$key] = [string]$Source[$key]
    }
    return $copy
}

function Format-CommandArg {
    param([string]$Value)
    if ($Value -match '[\s"]') {
        return '"' + ($Value -replace '"', '\"') + '"'
    }
    return $Value
}

$baselineEnv = Get-BaselineEnv
$effectiveEnv = Copy-OrderedHashtable -Source $baselineEnv

switch ($Variant) {
    'baseline' {
        # Exact baseline: zero overrides.
    }
    'card-times' {
        $effectiveEnv['LARP_CARD_TIMES'] = '1'
    }
    'async-submit' {
        $effectiveEnv['LARP_ASYNC_SUBMIT'] = '1'
    }
    'bind-cache' {
        $effectiveEnv['LARP_BIND_CACHE'] = '1'
    }
    'heap-inline' {
        $effectiveEnv['LARP_HEAP_COPY_QUEUE'] = '0'
    }
    'subrender-5' {
        $effectiveEnv['LARP_SUBRENDER_WORKERS'] = '5'
    }
    'cores-shared' {
        $effectiveEnv['LARP_CORES'] = 'fast-shared'
    }
    'lockfree-views' {
        $effectiveEnv['LARP_LOCKFREE_VIEWS'] = '1'
    }
    'custom' {
        if ($null -ne $CustomEnv) {
            $sortedCustomKeys = @($CustomEnv.Keys | Sort-Object)
            foreach ($k in $sortedCustomKeys) {
                $effectiveEnv[[string]$k] = [string]$CustomEnv[$k]
            }
        }
    }
}

if (-not [string]::IsNullOrWhiteSpace($Resolution)) {
    $effectiveEnv['LARP_RESOLUTION'] = $Resolution.Trim()
}
if ($FrameRate -gt 0) {
    $effectiveEnv['LARP_FRAME_RATE'] = [string]$FrameRate
}

$envDiff = [ordered]@{}
foreach ($key in $effectiveEnv.Keys) {
    $hasBase = $baselineEnv.Contains($key)
    $baseVal = if ($hasBase) { [string]$baselineEnv[$key] } else { $null }
    $curVal = [string]$effectiveEnv[$key]
    if ((-not $hasBase) -or ($baseVal -cne $curVal)) {
        $envDiff[$key] = [ordered]@{
            baseline = $baseVal
            value    = $curVal
        }
    }
}

$stamp = [System.DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
$logFile = Join-Path $LogDir ("fps-$Variant-$stamp.log")
$metaFile = "$logFile.meta.json"
$etwTraceFile = if ($EtwSeconds -gt 0) { Join-Path $LogDir ("etw-$Variant-$stamp.etl") } else { $null }
$etwCommands = @()
if ($EtwSeconds -gt 0) {
    $etwCommands = @(
        'wpr -start GeneralProfile -start CPU -filemode',
        ("wpr -stop " + (Format-CommandArg -Value $etwTraceFile))
    )
}

$arguments = @('run', $TitleExe, '--execute')
$formattedArgs = @($arguments | ForEach-Object { Format-CommandArg -Value $_ })
$commandLine = (Format-CommandArg -Value $RuntimeExe) + ' ' + ($formattedArgs -join ' ')

$plan = [ordered]@{
    dryRun       = [bool]$DryRun
    variant      = $Variant
    runtimeExe   = $RuntimeExe
    titleExe     = $TitleExe
    logDir       = $LogDir
    logFile      = $logFile
    metaFile     = $metaFile
    arguments    = $arguments
    commandLine  = $commandLine
    etwSeconds   = $EtwSeconds
    etwTraceFile = $etwTraceFile
    etwCommands  = $etwCommands
    baselineEnv  = $baselineEnv
    env          = $effectiveEnv
    envDiff      = $envDiff
}

if ($DryRun) {
    Write-Output ($plan | ConvertTo-Json -Depth 6)
    exit 0
}

if (-not (Test-Path -LiteralPath $RuntimeExe -PathType Leaf)) {
    throw "Runtime executable not found: $RuntimeExe"
}
if (-not (Test-Path -LiteralPath $TitleExe -PathType Leaf)) {
    throw "Title executable not found: $TitleExe"
}
if (-not (Test-Path -LiteralPath $LogDir -PathType Container)) {
    [void](New-Item -ItemType Directory -Path $LogDir -Force)
}

[System.IO.File]::WriteAllText($metaFile, (($plan | ConvertTo-Json -Depth 6) + "`n"), $Utf8NoBom)

$savedEnv = @{}
foreach ($key in $effectiveEnv.Keys) {
    $savedEnv[$key] = [System.Environment]::GetEnvironmentVariable($key, 'Process')
    [System.Environment]::SetEnvironmentVariable($key, [string]$effectiveEnv[$key], 'Process')
}

$wprStarted = $false
try {
    if ($EtwSeconds -gt 0) {
        $wprCmd = Get-Command 'wpr' -ErrorAction SilentlyContinue
        if (-not $wprCmd) {
            throw "ETW capture requested (-EtwSeconds $EtwSeconds), but 'wpr' is not on PATH."
        }
        & wpr -start GeneralProfile -start CPU -filemode
        if ($LASTEXITCODE -ne 0) {
            throw "wpr -start failed with exit code $LASTEXITCODE"
        }
        $wprStarted = $true
    }

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $RuntimeExe
    $psi.Arguments = ($formattedArgs -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true

    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()

    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()

    if ($wprStarted) {
        $deadline = [System.DateTime]::UtcNow.AddSeconds($EtwSeconds)
        while ((-not $proc.HasExited) -and ([System.DateTime]::UtcNow -lt $deadline)) {
            [System.Threading.Thread]::Sleep(250)
        }
        & wpr -stop $etwTraceFile
        $wprStarted = $false
    }

    $proc.WaitForExit()
    $combined = $stderrTask.GetAwaiter().GetResult()
    $outText = $stdoutTask.GetAwaiter().GetResult()
    if (-not [string]::IsNullOrEmpty($outText)) {
        $combined = $outText + "`n" + $combined
    }
    [System.IO.File]::WriteAllText($logFile, $combined, $Utf8NoBom)
    exit $proc.ExitCode
}
finally {
    if ($wprStarted) {
        & wpr -cancel 2>$null | Out-Null
    }
    foreach ($key in $savedEnv.Keys) {
        [System.Environment]::SetEnvironmentVariable($key, $savedEnv[$key], 'Process')
    }
}
