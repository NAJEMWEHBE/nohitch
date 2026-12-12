<#
.SYNOPSIS
    Single-variable A/B FPS profiling launcher for NoHitch Runtime.

.DESCRIPTION
    Windows PowerShell 5.1+ and PowerShell 7+ compatible launcher that snapshots
    every inherited Env:LARP_* variable into meta.json (inheritedLarpEnv), removes
    every inherited LARP_* variable except an explicit runtime asset-path preserve
    list (LARP_MNK_BINDINGS, LARP_STREAMLINE_DIR, LARP_DLSS_PATH, LARP_FSR_PATH),
    then sets ONLY LARP_FRAME_TIMELINE=1 plus optional -Resolution/-FrameRate and
    the single named A/B variant toggle (the fg-off-async-on / fg-on-async-off
    pair sets two keys each). When -Variant custom is selected, all
    keys passed via -CustomEnv are applied without single-variable enforcement.
    On exit, every LARP_* variable added during the run is removed with
    Remove-Item and all snapshotted caller variables are restored cleanly.

    Use -DryRun to emit the resolved launch plan, inherited snapshot, effective
    environment, and single-variable diff as JSON without launching any process
    or touching disk.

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
        'feed-stripes',
        'fg-off-async-on',
        'fg-on-async-off',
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

$RuntimeExe = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($RuntimeExe)
$TitleExe = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($TitleExe)
$LogDir = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($LogDir)

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

$PreservedLarpEnvNames = @(
    'LARP_DLSS_PATH',
    'LARP_FSR_PATH',
    'LARP_MNK_BINDINGS',
    'LARP_STREAMLINE_DIR'
)

function Set-ProcessEnvVar {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Name,
        [AllowNull()]
        [object]$Value
    )
    if ($null -eq $Value -or ([string]$Value) -eq '') {
        Remove-Item -LiteralPath "Env:\$Name" -ErrorAction SilentlyContinue
    }
    else {
        [System.Environment]::SetEnvironmentVariable($Name, [string]$Value, 'Process')
    }
}

function Get-BaselineEnv {
    $envMap = [ordered]@{
        'LARP_FRAME_TIMELINE' = '1'
    }
    return $envMap
}

function Copy-OrderedHashtable {
    param([System.Collections.IDictionary]$Source)
    $copy = [ordered]@{}
    foreach ($key in $Source.Keys) {
        $val = $Source[$key]
        $copy[$key] = if ($null -eq $val) { $null } else { [string]$val }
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

$inheritedLarpEnv = [ordered]@{}
$rawLarpEntries = @(Get-ChildItem -Path 'Env:LARP_*' -ErrorAction SilentlyContinue)
if ($rawLarpEntries.Count -gt 0) {
    $rawLarpEntries = @($rawLarpEntries | Sort-Object Name)
}
foreach ($entry in $rawLarpEntries) {
    $inheritedLarpEnv[[string]$entry.Name] = [string]$entry.Value
}

$preservedLarpEnv = [ordered]@{}
$clearedLarpEnvNames = @()
foreach ($name in $inheritedLarpEnv.Keys) {
    $isPreserved = $false
    foreach ($p in $PreservedLarpEnvNames) {
        if ($name -ieq $p) {
            $isPreserved = $true
            break
        }
    }
    if ($isPreserved) {
        $preservedLarpEnv[$name] = $inheritedLarpEnv[$name]
    }
    else {
        $clearedLarpEnvNames += $name
    }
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
    'feed-stripes' {
        $effectiveEnv['LARP_FEED_STRIPES'] = '1'
    }
    # A pair: frame generation against async submit. Each side sets both keys,
    # so the two runs differ only in which one is on. Frame generation needs
    # DLSS or FSR upscaling from the caller's settings; 2x is the lowest step.
    'fg-off-async-on' {
        $effectiveEnv['LARP_FRAME_GENERATION'] = 'off'
        $effectiveEnv['LARP_ASYNC_SUBMIT'] = '1'
    }
    'fg-on-async-off' {
        $effectiveEnv['LARP_FRAME_GENERATION'] = '2x'
        $effectiveEnv['LARP_ASYNC_SUBMIT'] = '0'
    }
    'custom' {
        if ($null -ne $CustomEnv) {
            $sortedCustomKeys = @($CustomEnv.Keys | Sort-Object)
            foreach ($k in $sortedCustomKeys) {
                $val = $CustomEnv[$k]
                $effectiveEnv[[string]$k] = if ($null -eq $val) { $null } else { [string]$val }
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
    $baseVal = if ($hasBase) { $baselineEnv[$key] } else { $null }
    $curVal = $effectiveEnv[$key]
    $same = ($null -eq $baseVal -and $null -eq $curVal) -or ($null -ne $baseVal -and $null -ne $curVal -and ([string]$baseVal -ceq [string]$curVal))
    if ((-not $hasBase) -or (-not $same)) {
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
    dryRun            = [bool]$DryRun
    variant           = $Variant
    runtimeExe        = $RuntimeExe
    titleExe          = $TitleExe
    logDir            = $LogDir
    logFile           = $logFile
    metaFile          = $metaFile
    arguments         = $arguments
    commandLine       = $commandLine
    etwSeconds        = $EtwSeconds
    etwTraceFile      = $etwTraceFile
    etwCommands       = $etwCommands
    preservedLarpKeys = @($PreservedLarpEnvNames)
    inheritedLarpEnv  = $inheritedLarpEnv
    preservedLarpEnv  = $preservedLarpEnv
    clearedLarpEnv    = @($clearedLarpEnvNames)
    baselineEnv       = $baselineEnv
    env               = $effectiveEnv
    envDiff           = $envDiff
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

$savedNonLarpEnv = @{}
foreach ($key in $effectiveEnv.Keys) {
    if ($key -notmatch '^LARP_') {
        if (Test-Path -LiteralPath "Env:\$key") {
            $savedNonLarpEnv[$key] = (Get-Item -LiteralPath "Env:\$key").Value
        }
        else {
            $savedNonLarpEnv[$key] = $null
        }
    }
}

$wprStarted = $false
$etwCaptured = $null
$etwError = $null
$etwStopExitCode = 0
try {
    foreach ($name in $clearedLarpEnvNames) {
        Remove-Item -LiteralPath "Env:\$name" -ErrorAction SilentlyContinue
    }
    foreach ($key in $effectiveEnv.Keys) {
        Set-ProcessEnvVar -Name $key -Value $effectiveEnv[$key]
    }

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
        $prevStopEap = $ErrorActionPreference
        $stopExitCode = 0
        $stopException = $null
        try {
            $ErrorActionPreference = 'Continue'
            $global:LASTEXITCODE = 0
            & wpr -stop $etwTraceFile
            $stopExitCode = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { 0 }
        }
        catch {
            $stopException = $_.Exception.Message
            $stopExitCode = if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { [int]$LASTEXITCODE } else { 1 }
        }
        finally {
            $ErrorActionPreference = $prevStopEap
        }

        $traceCreated = Test-Path -LiteralPath $etwTraceFile -PathType Leaf
        if ($stopExitCode -ne 0 -or -not $traceCreated) {
            $reasons = @()
            if ($stopExitCode -ne 0) {
                $reasons += "wpr -stop exited with code $stopExitCode"
            }
            if (-not $traceCreated) {
                $reasons += "trace file was not created: $etwTraceFile"
            }
            if ($null -ne $stopException) {
                $reasons += $stopException
            }
            $etwError = ($reasons -join '; ')
            $etwCaptured = $false
            $etwStopExitCode = if ($stopExitCode -ne 0) { $stopExitCode } else { 1 }
            $plan['etwTraceFile'] = $null

            $prevCancelEap = $ErrorActionPreference
            try {
                $ErrorActionPreference = 'Continue'
                & wpr -cancel 2>&1 | Out-Null
            }
            catch {
                # Ignore wpr -cancel errors so log capture and env restore still complete.
            }
            finally {
                $ErrorActionPreference = $prevCancelEap
            }
            $wprStarted = $false

            [Console]::Error.WriteLine("WARNING: ETW capture failed ($etwError)")
        }
        else {
            $etwCaptured = $true
            $etwError = $null
            $wprStarted = $false
        }
        $plan['etwCaptured'] = $etwCaptured
        $plan['etwError'] = $etwError
        [System.IO.File]::WriteAllText($metaFile, (($plan | ConvertTo-Json -Depth 6) + "`n"), $Utf8NoBom)
    }

    $proc.WaitForExit()
    $combined = $stderrTask.GetAwaiter().GetResult()
    $outText = $stdoutTask.GetAwaiter().GetResult()
    if (-not [string]::IsNullOrEmpty($outText)) {
        $combined = $outText + "`n" + $combined
    }
    [System.IO.File]::WriteAllText($logFile, $combined, $Utf8NoBom)
    $exitCode = $proc.ExitCode
    if ($exitCode -eq 0 -and $etwCaptured -eq $false) {
        $exitCode = $etwStopExitCode
    }
    exit $exitCode
}
finally {
    if ($wprStarted) {
        $prevEap = $ErrorActionPreference
        try {
            $ErrorActionPreference = 'Continue'
            & wpr -cancel 2>&1 | Out-Null
        }
        catch {
            # Ignore wpr -cancel errors so caller env vars are always restored.
        }
        finally {
            $ErrorActionPreference = $prevEap
        }
    }
    $currentLarpEntries = @(Get-ChildItem -Path 'Env:LARP_*' -ErrorAction SilentlyContinue)
    foreach ($entry in $currentLarpEntries) {
        Remove-Item -LiteralPath "Env:\$($entry.Name)" -ErrorAction SilentlyContinue
    }
    foreach ($key in $inheritedLarpEnv.Keys) {
        Set-ProcessEnvVar -Name $key -Value $inheritedLarpEnv[$key]
    }
    foreach ($key in $savedNonLarpEnv.Keys) {
        Set-ProcessEnvVar -Name $key -Value $savedNonLarpEnv[$key]
    }
}
