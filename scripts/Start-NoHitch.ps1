<#
.SYNOPSIS
    NoHitch One-Click Portable Quick-Start Launcher and Doctor Wrapper.

.DESCRIPTION
    Portable, offline-only launcher for NoHitch built-in CLI diagnostics and
    verification tools. Checks portable folder safety (OneDrive and Program
    Files warnings), verifies Node.js availability, and orchestrates:
      - tools/setup-doctor.mjs  (doctor)
      - tools/profile-cli.mjs   (autotune)
      - tools/diag-bundle.mjs   (diag)
      - tools/verify-all.mjs    (verify)

    Safety guarantees:
      - Never deletes user saves or user files.
      - Never modifies Windows registry or system settings.
      - Never phones home or makes network requests.
      - Windows PowerShell 5.1 strict compatible, pure ASCII.

.PARAMETER Mode
    Workflow to run: doctor, autotune, diag, verify, or all. Default: doctor.

.PARAMETER StateDir
    Optional state directory path. Defaults to the folder the Runtime and
    the Control Deck use: NOHITCH_STATE_DIR when set and not empty, else
    %LOCALAPPDATA%\NoHitch. The legacy KEROSENE_STATE_DIR is not read.

.PARAMETER AppRoot
    Optional NoHitch portable root folder. Defaults to the launcher directory.

.PARAMETER DryRun
    Validate environment and plan commands without executing CLI tools.

.PARAMETER Json
    Emit a single structured JSON summary instead of the ASCII table.
#>

[CmdletBinding()]
param(
    [ValidateSet('doctor', 'autotune', 'diag', 'verify', 'all')]
    [string]$Mode = 'doctor',

    [string]$StateDir = '',

    [string]$AppRoot = '',

    [switch]$DryRun,

    [switch]$Json
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function ConvertTo-AsciiSafe {
    param(
        [AllowEmptyString()]
        [string]$Text
    )

    if ([string]::IsNullOrEmpty($Text)) {
        return ''
    }

    $sb = New-Object System.Text.StringBuilder
    for ($i = 0; $i -lt $Text.Length; $i++) {
        $ch = $Text[$i]
        $code = [int][char]$ch
        if (($code -ge 32 -and $code -le 126) -or $code -eq 9) {
            [void]$sb.Append($ch)
        }
        elseif ($code -eq 10 -or $code -eq 13) {
            [void]$sb.Append(' ')
        }
    }
    return $sb.ToString().Trim()
}

function Test-PathSafe {
    param(
        [AllowEmptyString()]
        [string]$LiteralTarget
    )

    if ([string]::IsNullOrWhiteSpace($LiteralTarget)) {
        return $false
    }

    try {
        return [bool](Test-Path -LiteralPath $LiteralTarget -ErrorAction SilentlyContinue)
    }
    catch {
        return $false
    }
}

function Resolve-PortablePath {
    param(
        [AllowEmptyString()]
        [string]$CandidatePath,

        [string]$FallbackPath
    )

    $chosen = $CandidatePath
    if ([string]::IsNullOrWhiteSpace($chosen)) {
        $chosen = $FallbackPath
    }

    if (Test-PathSafe -LiteralTarget $chosen) {
        return (Resolve-Path -LiteralPath $chosen).ProviderPath
    }

    if (-not [System.IO.Path]::IsPathRooted($chosen)) {
        return [System.IO.Path]::GetFullPath([System.IO.Path]::Combine((Get-Location).ProviderPath, $chosen))
    }

    return [System.IO.Path]::GetFullPath($chosen)
}

function Get-RuntimeStateDir {
    # The state folder the Runtime writes telemetry.v1.json and stall.v1.json
    # to (crates/larp-core/src/telemetry.rs resolve_state_dir, and
    # tools/runtime-contract.mjs): NOHITCH_STATE_DIR when set and not empty,
    # else %LOCALAPPDATA%\NoHitch. With neither (not a normal Windows
    # session) the Runtime writes nothing; fall back to <FallbackRoot>\state.
    param(
        [string]$FallbackRoot
    )

    $explicit = [System.Environment]::GetEnvironmentVariable('NOHITCH_STATE_DIR')
    if (-not [string]::IsNullOrEmpty($explicit)) {
        return $explicit
    }

    $localAppData = [System.Environment]::GetEnvironmentVariable('LOCALAPPDATA')
    if (-not [string]::IsNullOrEmpty($localAppData)) {
        return [System.IO.Path]::Combine($localAppData, 'NoHitch')
    }

    return [System.IO.Path]::Combine($FallbackRoot, 'state')
}

function Test-PortableFolderSafety {
    param(
        [string]$RootPath,
        [string]$StatePath
    )

    $warnings = New-Object System.Collections.ArrayList
    $seenCodes = @{}

    $targets = @(
        [ordered]@{ name = 'appRoot'; path = $RootPath },
        [ordered]@{ name = 'stateDir'; path = $StatePath }
    )

    foreach ($item in $targets) {
        $targetName = [string]$item.name
        $targetPath = [string]$item.path
        if ([string]::IsNullOrWhiteSpace($targetPath)) {
            continue
        }

        if ($targetPath -imatch '(^|[\\/])OneDrive([^\\/]*|$)') {
            if (-not $seenCodes.ContainsKey('UNSAFE_ONEDRIVE')) {
                $seenCodes['UNSAFE_ONEDRIVE'] = $true
                [void]$warnings.Add([ordered]@{
                    code           = 'UNSAFE_ONEDRIVE'
                    severity       = 'warning'
                    target         = $targetName
                    path           = $targetPath
                    message        = 'Portable folder or state directory is inside OneDrive. Cloud sync can lock or conflict with local state files.'
                    recommendation = 'Move NoHitch to a local non-synced folder such as C:\NoHitch or D:\NoHitch.'
                })
            }
        }

        if ($targetPath -imatch '(^|[\\/])Program Files( \(x86\))?([\\/]|$)') {
            if (-not $seenCodes.ContainsKey('UNSAFE_PROGRAM_FILES')) {
                $seenCodes['UNSAFE_PROGRAM_FILES'] = $true
                [void]$warnings.Add([ordered]@{
                    code           = 'UNSAFE_PROGRAM_FILES'
                    severity       = 'warning'
                    target         = $targetName
                    path           = $targetPath
                    message        = 'Portable folder or state directory is inside Program Files. Windows UAC restricts writes there and can break portable mode.'
                    recommendation = 'Move NoHitch to a user-writable local folder such as C:\NoHitch or D:\NoHitch.'
                })
            }
        }
    }

    $warningArray = [object[]]$warnings.ToArray()
    return [ordered]@{
        safe     = ($warningArray.Count -eq 0)
        warnings = $warningArray
    }
}

function Format-ProcessArgument {
    param(
        [AllowEmptyString()]
        [string]$Value
    )

    if ([string]::IsNullOrEmpty($Value)) {
        return '""'
    }

    if ($Value -notmatch '[\s"]') {
        return $Value
    }

    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append('"')
    $backslashes = 0

    for ($i = 0; $i -lt $Value.Length; $i++) {
        $c = $Value[$i]
        if ($c -eq '\') {
            $backslashes++
        }
        elseif ($c -eq '"') {
            if ($backslashes -gt 0) {
                [void]$sb.Append(('\' * ($backslashes * 2)))
                $backslashes = 0
            }
            [void]$sb.Append('\"')
        }
        else {
            if ($backslashes -gt 0) {
                [void]$sb.Append(('\' * $backslashes))
                $backslashes = 0
            }
            [void]$sb.Append($c)
        }
    }

    if ($backslashes -gt 0) {
        [void]$sb.Append(('\' * ($backslashes * 2)))
    }
    [void]$sb.Append('"')
    return $sb.ToString()
}

function Invoke-ExternalProcess {
    param(
        [string]$FilePath,
        [string[]]$ArgumentList,
        [string]$WorkingDirectory
    )

    $quotedArgs = New-Object System.Collections.ArrayList
    foreach ($arg in $ArgumentList) {
        [void]$quotedArgs.Add((Format-ProcessArgument -Value $arg))
    }

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    $psi.Arguments = ($quotedArgs.ToArray() -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8

    if (-not [string]::IsNullOrWhiteSpace($WorkingDirectory) -and (Test-PathSafe -LiteralTarget $WorkingDirectory)) {
        $psi.WorkingDirectory = $WorkingDirectory
    }

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi

    try {
        [void]$proc.Start()
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()
        $proc.WaitForExit()
        $sw.Stop()

        return [ordered]@{
            exitCode   = [int]$proc.ExitCode
            stdout     = [string]$stdoutTask.GetAwaiter().GetResult()
            stderr     = [string]$stderrTask.GetAwaiter().GetResult()
            durationMs = [int]$sw.ElapsedMilliseconds
        }
    }
    finally {
        $proc.Dispose()
    }
}

function Get-NodeStatus {
    $installHint = 'Node.js is required to run NoHitch CLI tools. Install Node.js LTS (v20 or newer) from https://nodejs.org/ or run "winget install OpenJS.NodeJS.LTS", then open a new PowerShell window and run Start-NoHitch.ps1 again.'

    $cmd = Get-Command -Name 'node' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $cmd) {
        return [ordered]@{
            available   = $false
            version     = ''
            executable  = ''
            installHint = $installHint
        }
    }

    try {
        $probe = Invoke-ExternalProcess -FilePath $cmd.Source -ArgumentList @('--version') -WorkingDirectory ''
        $verText = ConvertTo-AsciiSafe -Text $probe.stdout
        if ($probe.exitCode -eq 0 -and $verText -match '^v\d+\.\d+\.\d+') {
            return [ordered]@{
                available   = $true
                version     = $verText
                executable  = $cmd.Source
                installHint = ''
            }
        }
    }
    catch {
        # Handled cleanly below without exposing raw stack traces.
    }

    return [ordered]@{
        available   = $false
        version     = ''
        executable  = $cmd.Source
        installHint = $installHint
    }
}

function Get-CleanStepSummary {
    param(
        [AllowEmptyString()]
        [string]$StdOut,

        [AllowEmptyString()]
        [string]$StdErr,

        [int]$ExitCode,

        [string]$Fallback
    )

    if (-not [string]::IsNullOrWhiteSpace($StdOut)) {
        $trimmed = $StdOut.Trim()
        if ($trimmed.StartsWith('{') -and $trimmed.EndsWith('}')) {
            try {
                $parsed = $trimmed | ConvertFrom-Json
                if ($null -ne $parsed) {
                    $propNames = @($parsed.PSObject.Properties | ForEach-Object { $_.Name })
                    foreach ($key in @('summary', 'message', 'error', 'status')) {
                        if ($propNames -contains $key) {
                            $val = [string]$parsed.$key
                            $cleanVal = ConvertTo-AsciiSafe -Text $val
                            if (-not [string]::IsNullOrWhiteSpace($cleanVal)) {
                                if ($cleanVal.Length -gt 140) {
                                    return $cleanVal.Substring(0, 137) + '...'
                                }
                                return $cleanVal
                            }
                        }
                    }
                }
            }
            catch {
                # Fall through to plain line extraction.
            }
        }
    }

    $rawBlock = $StdOut
    if ($ExitCode -ne 0 -and -not [string]::IsNullOrWhiteSpace($StdErr)) {
        $rawBlock = $StdErr + "`n" + $StdOut
    }

    if (-not [string]::IsNullOrWhiteSpace($rawBlock)) {
        $lines = $rawBlock -split "`r?`n"
        foreach ($line in $lines) {
            $candidate = ConvertTo-AsciiSafe -Text $line
            if ([string]::IsNullOrWhiteSpace($candidate)) {
                continue
            }
            if ($candidate -match '^\s*at\s+') {
                continue
            }
            if ($candidate -match '^Node\.js\s+v\d+') {
                continue
            }
            if ($candidate -match '^(file:///|[A-Za-z]:\\.+:\d+)') {
                continue
            }
            if ($candidate -match '^[\^\~]+$') {
                continue
            }
            if ($candidate -match '^throw\s+') {
                continue
            }
            if ($candidate -match 'System\.Management\.Automation') {
                continue
            }
            if ($candidate.Length -gt 140) {
                return $candidate.Substring(0, 137) + '...'
            }
            return $candidate
        }
    }

    return $Fallback
}

function Get-StepPlan {
    param(
        [string]$SelectedMode,
        [string]$RootPath,
        [string]$StatePath,
        [bool]$IncludeJsonFlag
    )

    $catalog = [ordered]@{
        doctor = [ordered]@{
            id             = 'doctor'
            label          = 'Setup Doctor'
            relativeScript = 'tools/setup-doctor.mjs'
            subcommand     = ''
            extraArgs      = @('--work-dir', $RootPath)
        }
        autotune = [ordered]@{
            id             = 'autotune'
            label          = 'Auto-Tune Profiles'
            relativeScript = 'tools/profile-cli.mjs'
            subcommand     = 'list'
            extraArgs      = @()
        }
        diag = [ordered]@{
            id             = 'diag'
            label          = 'Diagnostic Bundle'
            relativeScript = 'tools/diag-bundle.mjs'
            subcommand     = ''
            extraArgs      = @('--state-dir', $StatePath, '--out', ([System.IO.Path]::Combine($StatePath, 'nohitch-diag-bundle.json')))
        }
        verify = [ordered]@{
            id             = 'verify'
            label          = 'Verify All'
            relativeScript = 'tools/verify-all.mjs'
            subcommand     = ''
            extraArgs      = @('--root', $RootPath, '--no-build')
        }
    }

    $selectedKeys = @()
    if ($SelectedMode -eq 'all') {
        $selectedKeys = @('doctor', 'autotune', 'diag', 'verify')
    }
    else {
        $selectedKeys = @($SelectedMode)
    }

    $plan = New-Object System.Collections.ArrayList
    $toolsDir = [System.IO.Path]::Combine($RootPath, 'tools')

    foreach ($key in $selectedKeys) {
        $entry = $catalog[$key]
        $fileName = [System.IO.Path]::GetFileName($entry.relativeScript)
        $scriptPath = [System.IO.Path]::Combine($toolsDir, $fileName)

        $argList = New-Object System.Collections.ArrayList
        [void]$argList.Add($scriptPath)
        if (-not [string]::IsNullOrWhiteSpace($entry.subcommand)) {
            [void]$argList.Add($entry.subcommand)
        }
        foreach ($extra in $entry.extraArgs) {
            [void]$argList.Add($extra)
        }
        if ($IncludeJsonFlag) {
            [void]$argList.Add('--json')
        }

        [void]$plan.Add([ordered]@{
            id             = $entry.id
            label          = $entry.label
            relativeScript = $entry.relativeScript
            scriptPath     = $scriptPath
            args           = [string[]]$argList.ToArray()
        })
    }

    return [object[]]$plan.ToArray()
}

function Write-HumanReport {
    param(
        [System.Collections.IDictionary]$Report
    )

    $modeSuffix = ''
    if ($Report.dryRun) {
        $modeSuffix = ' (DRY RUN)'
    }

    Write-Output '========================================================================'
    Write-Output 'NoHitch Portable Quick-Start Launcher & Doctor Wrapper'
    Write-Output '========================================================================'
    Write-Output ('Mode      : ' + $Report.mode + $modeSuffix)
    Write-Output ('App Root  : ' + $Report.appRoot)
    Write-Output ('State Dir : ' + $Report.stateDir)

    if ($Report.node.available) {
        Write-Output ('Node.js   : ' + $Report.node.version + ' (' + $Report.node.executable + ')')
    }
    else {
        Write-Output 'Node.js   : MISSING'
        Write-Output ('Hint      : ' + $Report.node.installHint)
    }

    $warnings = @($Report.portableSafety.warnings)
    if ($warnings.Count -gt 0) {
        Write-Output ''
        Write-Output 'Portable Folder Warnings:'
        foreach ($w in $warnings) {
            Write-Output ('  [WARN] ' + $w.code + ': ' + $w.message)
            Write-Output ('         Action: ' + $w.recommendation)
        }
    }

    Write-Output ''
    Write-Output ('{0,-10} {1,-24} {2,-9} {3,-5} {4}' -f 'STEP', 'TOOL', 'STATUS', 'EXIT', 'SUMMARY')
    Write-Output ('{0,-10} {1,-24} {2,-9} {3,-5} {4}' -f '----------', '------------------------', '---------', '-----', '----------------------------------------')

    foreach ($step in @($Report.steps)) {
        Write-Output ('{0,-10} {1,-24} {2,-9} {3,-5} {4}' -f $step.id, $step.script, $step.status.ToUpperInvariant(), $step.exitCode, $step.summary)
    }

    Write-Output ''
    $resultText = 'OK'
    if (-not $Report.ok) {
        $resultText = 'FAILED'
    }
    elseif ($Report.dryRun) {
        $resultText = 'DRY RUN OK'
    }

    Write-Output ('Result    : ' + $resultText + ' (steps: ' + $Report.summary.total + ', pass: ' + $Report.summary.passed + ', fail: ' + $Report.summary.failed + ', missing: ' + $Report.summary.missing + ', warnings: ' + $Report.summary.warnings + ')')
    Write-Output 'Guarantee : No user saves deleted. No registry changes. Offline only.'
}

$exitCode = 0

try {
    $scriptDir = $PSScriptRoot
    if ([string]::IsNullOrWhiteSpace($scriptDir)) {
        $scriptDir = (Get-Location).ProviderPath
    }

    $defaultRoot = $scriptDir
    $scriptToolsDir = [System.IO.Path]::Combine($scriptDir, 'tools')
    if (-not (Test-PathSafe -LiteralTarget $scriptToolsDir)) {
        $parentDir = Split-Path -Parent $scriptDir
        if (-not [string]::IsNullOrWhiteSpace($parentDir)) {
            $parentToolsDir = [System.IO.Path]::Combine($parentDir, 'tools')
            if (Test-PathSafe -LiteralTarget $parentToolsDir) {
                $defaultRoot = $parentDir
            }
        }
    }

    $resolvedAppRoot = Resolve-PortablePath -CandidatePath $AppRoot -FallbackPath $defaultRoot
    $defaultStateDir = Get-RuntimeStateDir -FallbackRoot $resolvedAppRoot
    $resolvedStateDir = Resolve-PortablePath -CandidatePath $StateDir -FallbackPath $defaultStateDir

    $safety = Test-PortableFolderSafety -RootPath $resolvedAppRoot -StatePath $resolvedStateDir
    $nodeStatus = Get-NodeStatus
    $plan = Get-StepPlan -SelectedMode $Mode -RootPath $resolvedAppRoot -StatePath $resolvedStateDir -IncludeJsonFlag ([bool]$Json)

    $stepResults = New-Object System.Collections.ArrayList
    $passedCount = 0
    $failedCount = 0
    $missingCount = 0
    $dryRunCount = 0

    foreach ($item in $plan) {
        $exists = Test-PathSafe -LiteralTarget $item.scriptPath
        $stepStatus = 'pending'
        $stepExecuted = $false
        $stepExit = 0
        $stepDuration = 0
        $stepSummary = ''

        if ($DryRun) {
            $stepStatus = 'dry-run'
            $dryRunCount++
            if (-not $nodeStatus.available) {
                $stepSummary = 'Dry run: would run ' + $item.relativeScript + ' (Node.js missing; install Node.js LTS first)'
            }
            elseif ($exists) {
                $stepSummary = 'Dry run: would run ' + $item.relativeScript
            }
            else {
                $stepSummary = 'Dry run: planned ' + $item.relativeScript + ' (script not present at target root)'
            }
        }
        elseif (-not $nodeStatus.available) {
            $stepStatus = 'blocked'
            $stepExit = 1
            $failedCount++
            $stepSummary = 'Skipped: Node.js is not available on PATH.'
        }
        elseif (-not $exists) {
            $stepStatus = 'missing'
            $stepExit = 2
            $missingCount++
            $stepSummary = 'Built-in tool not found: ' + $item.relativeScript + '. Run from the NoHitch portable folder.'
        }
        else {
            $stepExecuted = $true
            $run = Invoke-ExternalProcess -FilePath $nodeStatus.executable -ArgumentList $item.args -WorkingDirectory $resolvedAppRoot
            $stepExit = $run.exitCode
            $stepDuration = $run.durationMs

            if ($stepExit -eq 0) {
                $stepStatus = 'pass'
                $passedCount++
                $stepSummary = Get-CleanStepSummary -StdOut $run.stdout -StdErr $run.stderr -ExitCode $stepExit -Fallback ($item.label + ' completed.')
            }
            else {
                $stepStatus = 'fail'
                $failedCount++
                $stepSummary = Get-CleanStepSummary -StdOut $run.stdout -StdErr $run.stderr -ExitCode $stepExit -Fallback ($item.label + ' failed with exit code ' + $stepExit + '.')
            }
        }

        [void]$stepResults.Add([ordered]@{
            id           = $item.id
            label        = $item.label
            script       = $item.relativeScript
            scriptPath   = $item.scriptPath
            scriptExists = $exists
            args         = [string[]]$item.args
            status       = $stepStatus
            executed     = $stepExecuted
            exitCode     = $stepExit
            durationMs   = $stepDuration
            summary      = $stepSummary
        })
    }

    $overallOk = $true
    if ($DryRun) {
        $overallOk = $true
    }
    elseif (-not $nodeStatus.available -or $failedCount -gt 0 -or $missingCount -gt 0) {
        $overallOk = $false
    }

    $stepsArray = [object[]]$stepResults.ToArray()
    $warningsCount = @($safety.warnings).Count

    $report = [ordered]@{
        tool           = 'Start-NoHitch'
        version        = '1.0.0'
        mode           = $Mode
        dryRun         = [bool]$DryRun
        ok             = $overallOk
        appRoot        = $resolvedAppRoot
        stateDir       = $resolvedStateDir
        guarantees     = [ordered]@{
            modifiesRegistry = $false
            deletesUserSaves = $false
            phonesHome       = $false
        }
        portableSafety = $safety
        node           = $nodeStatus
        steps          = $stepsArray
        summary        = [ordered]@{
            total    = $stepsArray.Count
            passed   = $passedCount
            failed   = $failedCount
            missing  = $missingCount
            dryRun   = $dryRunCount
            warnings = $warningsCount
        }
    }

    if ($Json) {
        Write-Output ($report | ConvertTo-Json -Depth 6)
    }
    else {
        Write-HumanReport -Report $report
    }

    if (-not $overallOk) {
        $exitCode = 1
    }
}
catch {
    $errMsg = ConvertTo-AsciiSafe -Text $_.Exception.Message
    if ([string]::IsNullOrWhiteSpace($errMsg)) {
        $errMsg = 'Unexpected launcher error.'
    }

    if ($Json) {
        $errReport = [ordered]@{
            tool    = 'Start-NoHitch'
            version = '1.0.0'
            mode    = $Mode
            dryRun  = [bool]$DryRun
            ok      = $false
            error   = $errMsg
        }
        Write-Output ($errReport | ConvertTo-Json -Depth 4)
    }
    else {
        Write-Output ('[ERROR] Start-NoHitch failed: ' + $errMsg)
    }

    $exitCode = 1
}

exit $exitCode
