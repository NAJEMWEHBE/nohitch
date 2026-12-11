# UI smoke test for the Control Deck's real Launch path (Windows PowerShell 5.1+).
#
# Starts the Control Deck with its own empty app storage (so a title someone picked
# earlier is never reused), picks a harmless stand-in .exe (a copy of Windows'
# hostname.exe) in the real file dialog, checks the Deck shows exactly that path,
# then presses Launch Runtime and waits for the Runtime's real stop state.
#
# Pass: the Deck shows "Runtime stopped (exit code N)" or "Runtime closed normally"
# for the stand-in. The stand-in is not a supported title, so the Runtime is
# expected to stop with an error; the test checks the Deck reports it.
#
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/ui-smoke-launch.ps1 -DeckDir <folder with NoHitch-Control-Deck.exe and nohitch-runtime.exe> [-Report <file>]
param(
  [Parameter(Mandatory = $true)][string]$DeckDir,
  [string]$Report = ''
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -Namespace NoHitchSmoke -Name Msg -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern System.IntPtr SendMessageW(System.IntPtr h, uint m, System.IntPtr w, string l);
[DllImport("user32.dll")]
public static extern System.IntPtr SendMessageW(System.IntPtr h, uint m, System.IntPtr w, System.IntPtr l);
'@
$A = [System.Windows.Automation.AutomationElement]
$T = [System.Windows.Automation.TreeScope]
$lines = New-Object System.Collections.Generic.List[string]
function Say([string]$m) { $lines.Add("$(Get-Date -Format HH:mm:ss.fff) $m"); Write-Host $m }

function Find-First($root, $scope, $prop, $value, [int]$timeoutS) {
  $until = (Get-Date).AddSeconds($timeoutS)
  $cond = New-Object System.Windows.Automation.PropertyCondition($prop, $value)
  do {
    $e = $root.FindFirst($scope, $cond)
    if ($e) { return $e }
    Start-Sleep -Milliseconds 250
  } while ((Get-Date) -lt $until)
  return $null
}
function Find-NameMatch($root, [string]$pattern, [int]$timeoutS) {
  $until = (Get-Date).AddSeconds($timeoutS)
  do {
    foreach ($e in $root.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
      if ($e.Current.Name -match $pattern) { return $e }
    }
    Start-Sleep -Milliseconds 250
  } while ((Get-Date) -lt $until)
  return $null
}
function All-Names($root) {
  $names = @()
  foreach ($e in $root.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
    if ($e.Current.Name) { $names += $e.Current.Name }
  }
  return $names
}
function Invoke-El($e) { $e.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke() }

$deckExe = Join-Path $DeckDir 'NoHitch-Control-Deck.exe'
if (-not (Test-Path -LiteralPath $deckExe)) { throw "Control Deck not found: $deckExe" }

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("nohitch-ui-smoke-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$storage = Join-Path $work 'webview-storage'
New-Item -ItemType Directory -Force -Path $storage | Out-Null
$standIn = Join-Path $work 'stand-in-title.exe'
Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\hostname.exe') -Destination $standIn

$verdict = 'FAIL'
$proc = $null
try {
  # Own app storage: the Deck cannot see a title picked in any earlier session.
  $env:WEBVIEW2_USER_DATA_FOLDER = $storage
  $proc = Start-Process -FilePath $deckExe -WorkingDirectory $DeckDir -PassThru
  Remove-Item Env:\WEBVIEW2_USER_DATA_FOLDER

  $deck = Find-First $A::RootElement $T::Children $A::NameProperty 'NoHitch Control Deck' 30
  if (-not $deck) { throw 'Control Deck window did not appear' }
  Say "Deck window up (process $($proc.Id)), isolated storage in use"

  $pick = Find-NameMatch $deck '^(Pick|Change) title' 20
  if (-not $pick) { throw 'Pick title button not found' }
  Invoke-El $pick
  $dlg = Find-First $A::RootElement $T::Descendants $A::NameProperty 'Pick the title .exe to run with NoHitch' 15
  if (-not $dlg) { throw 'file picker did not open' }
  $c1 = New-Object System.Windows.Automation.PropertyCondition($A::AutomationIdProperty, '1148')
  $c2 = New-Object System.Windows.Automation.PropertyCondition($A::ClassNameProperty, 'Edit')
  $edit = $dlg.FindFirst($T::Descendants, (New-Object System.Windows.Automation.AndCondition($c1, $c2)))
  $o1 = New-Object System.Windows.Automation.PropertyCondition($A::AutomationIdProperty, '1')
  $o2 = New-Object System.Windows.Automation.PropertyCondition($A::ClassNameProperty, 'Button')
  $open = $dlg.FindFirst($T::Descendants, (New-Object System.Windows.Automation.AndCondition($o1, $o2)))
  if (-not $edit -or -not $open) { throw 'file name box or Open button not found in the picker' }
  # The common file dialog exposes these as plain Win32 controls: set text and click by message.
  [void][NoHitchSmoke.Msg]::SendMessageW([System.IntPtr]$edit.Current.NativeWindowHandle, 0x000C, [System.IntPtr]::Zero, $standIn)
  [void][NoHitchSmoke.Msg]::SendMessageW([System.IntPtr]$open.Current.NativeWindowHandle, 0x00F5, [System.IntPtr]::Zero, [System.IntPtr]::Zero)
  Say 'Picked the stand-in in the real file dialog'

  # Guard: launch only when the Deck shows exactly the stand-in as its title.
  $until = (Get-Date).AddSeconds(10)
  do { $shown = All-Names $deck; Start-Sleep -Milliseconds 250 } while (($shown -notcontains $standIn) -and ((Get-Date) -lt $until))
  if ($shown -notcontains $standIn) { throw 'Deck does not show the stand-in as the title; refusing to press Launch' }
  Say 'Deck shows the stand-in as the title'

  $launch = Find-NameMatch $deck '^Launch Runtime$' 10
  if (-not $launch) { throw 'Launch Runtime button not found' }
  Invoke-El $launch
  Say 'Pressed Launch Runtime'

  $until = (Get-Date).AddSeconds(90)
  $final = $null
  do {
    $final = (All-Names $deck) | Where-Object { $_ -match '^Runtime (stopped|closed normally)' } | Select-Object -First 1
    if (-not $final) { Start-Sleep -Milliseconds 500 }
  } while (-not $final -and (Get-Date) -lt $until)
  if (-not $final) { throw 'no final Runtime state shown within 90 s' }
  Say "Deck shows: $final"
  $verdict = 'PASS'
}
catch {
  Say "FAIL: $($_.Exception.Message)"
}
finally {
  if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
  Get-Process -Name 'nohitch-runtime' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith($DeckDir, [System.StringComparison]::OrdinalIgnoreCase) } |
    Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
  Say "VERDICT: $verdict"
  if ($Report) { $lines | Set-Content -Encoding UTF8 -LiteralPath $Report }
}
if ($verdict -ne 'PASS') { exit 1 }
