<#
GPUI performance harness for four release-build gates:
  1. Cold start first frame <= 400 ms   (release multiterminals.exe --smoke, MT_HEADLESS=1)
  2. 14 idle terminals private memory <= 120 MB  (examples/perf_terminals.exe)
  3. Full-speed ANSI stream >= 60 FPS, marker intact  (examples/perf_ansi_frames.exe)
  4. 1000-message Chat scroll >= 60 FPS  (examples/perf_chat_scroll.exe)

Usage:
  pwsh -NoProfile -File scripts/gpui-perf.ps1 -AllowVisibleWindow
  pwsh -NoProfile -File scripts/gpui-perf.ps1 -AllowVisibleWindow -NoBuild
  pwsh -NoProfile -File scripts/gpui-perf.ps1 -AllowVisibleWindow -FpsAttempts 3

Manual owner-only harness: the perf examples open real visible GPUI windows.
Automation/workers must use cargo test, npm test, or MT_HEADLESS=1 headless smoke
instead; this script refuses to run without the explicit -AllowVisibleWindow opt-in.

Every cargo command runs offline with --locked --offline against the existing
workspace dependencies. Prints a summary table and exits 0 with
GPUI_PERF_PASS only when every gate passes; otherwise prints the measured
values and exits 1.

Methodology:
  * Cold start: runs -SmokeAttempts (default 3) launches and gates on the
    fastest clean run; every run is printed.
  * Memory: samples PrivateMemorySize64 / WorkingSet64 500 ms after the
    example reports PERF_TERMINALS_READY (settled idle state) and asserts
    PrivateMemorySize64 <= 120 MB. That is the process private bytes figure
    exposed by Get-Process; WorkingSet64 is printed next to it.
  * FPS gates: each example opens a real GPUI window, drives frames with
    window.request_animation_frame(), and counts Render calls. Up to
    -FpsAttempts (default 3) attempts ride out shared-desktop scheduling
    noise; every attempt is printed and the gate uses the best attempt.
  * The perf examples open real GPUI windows for a few seconds; do not run
    them while another build/instance is competing for the same binaries.
#>

[CmdletBinding()]
param(
  [switch]$AllowVisibleWindow,
  [switch]$NoBuild,
  [int]$SmokeAttempts = 3,
  [int]$FpsAttempts = 3,
  [int]$MemorySettleMs = 500,
  [int]$ExampleTimeoutSec = 120
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if (-not $AllowVisibleWindow) {
  Write-Host 'Refusing to launch visible GPUI windows. This is a manual owner script; pass -AllowVisibleWindow to opt in.' -ForegroundColor Yellow
  Write-Host 'Automation/workers: use cargo test, npm test, or MT_HEADLESS=1 headless smoke instead.'
  exit 2
}

$root = Split-Path -Parent $PSScriptRoot
$tauri = Join-Path $root 'src-tauri'

if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
  $targetDir = Join-Path $tauri 'target'
} elseif ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
  $targetDir = $env:CARGO_TARGET_DIR
} else {
  $targetDir = Join-Path $tauri $env:CARGO_TARGET_DIR
}
$releaseDir = Join-Path $targetDir 'release'
$examplesDir = Join-Path $releaseDir 'examples'
$appExe = Join-Path $releaseDir 'multiterminals.exe'
$perfTerminals = Join-Path $examplesDir 'perf_terminals.exe'
$perfAnsi = Join-Path $examplesDir 'perf_ansi_frames.exe'
$perfChat = Join-Path $examplesDir 'perf_chat_scroll.exe'

function Start-CapturedProcess {
  param(
    [string]$FilePath,
    [string]$Arguments = ''
  )
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $FilePath
  if ($Arguments) { $psi.Arguments = $Arguments }
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $proc = New-Object System.Diagnostics.Process
  $proc.StartInfo = $psi
  [void]$proc.Start()
  $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
  $stderrTask = $proc.StandardError.ReadToEndAsync()
  return [pscustomobject]@{
    Process = $proc
    StdoutTask = $stdoutTask
    StderrTask = $stderrTask
  }
}

function Stop-ProcessQuiet($proc) {
  if ($null -eq $proc) { return }
  try {
    if (-not $proc.HasExited) { $proc.Kill() }
  } catch { }
}

function Wait-Captured($cap, [int]$timeoutMs) {
  $exited = $cap.Process.WaitForExit($timeoutMs)
  if (-not $exited) {
    Stop-ProcessQuiet $cap.Process
    return $null
  }
  try { $cap.Process.WaitForExit() } catch { }
  $stdout = ''
  $stderr = ''
  try { $stdout = $cap.StdoutTask.Result } catch { }
  try { $stderr = $cap.StderrTask.Result } catch { }
  return [pscustomobject]@{
    ExitCode = $cap.Process.ExitCode
    StdOut = if ($null -eq $stdout) { '' } else { $stdout }
    StdErr = if ($null -eq $stderr) { '' } else { $stderr }
  }
}

if (-not $NoBuild) {
  Write-Host 'Building release app and perf examples (offline, locked)...'
  Push-Location $tauri
  try {
    & cargo build --release -p multiterminals --locked --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo build -p multiterminals failed (exit $LASTEXITCODE)" }
    & cargo build --release -p mt-gpui-app --examples --locked --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo build -p mt-gpui-app --examples failed (exit $LASTEXITCODE)" }
  } finally {
    Pop-Location
  }
}

foreach ($exe in @($appExe, $perfTerminals, $perfAnsi, $perfChat)) {
  if (-not (Test-Path -LiteralPath $exe)) {
    throw "required release binary missing: $exe (run without -NoBuild)"
  }
}

# ---------------------------------------------------------------------------
# Gate 1: cold start first frame <= 400 ms
# ---------------------------------------------------------------------------
function Invoke-SmokeOnce {
  $savedHeadless = $env:MT_HEADLESS
  $env:MT_HEADLESS = '1'
  try {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $cap = Start-CapturedProcess -FilePath $appExe -Arguments '--smoke'
    $res = Wait-Captured $cap 20000
    $sw.Stop()
    if ($null -eq $res) {
      return [pscustomobject]@{ FirstFrameMs = $null; ExitCode = -1; WallMs = $sw.ElapsedMilliseconds; Lines = 'timed out after 20s' }
    }
    $text = $res.StdOut
    $first = $null
    $m = [regex]::Match($text, 'first render at (\d+) ms')
    if ($m.Success) {
      $first = [int]$m.Groups[1].Value
    } else {
      $m = [regex]::Match($text, 'first frame rendered at (\d+) ms')
      if ($m.Success) { $first = [int]$m.Groups[1].Value }
    }
    $lines = (($text -split "`r?`n") | Where-Object { $_ -match '\[frame\]|first frame rendered|timed out' }) -join ' | '
    return [pscustomobject]@{
      FirstFrameMs = $first
      ExitCode = $res.ExitCode
      WallMs = $sw.ElapsedMilliseconds
      Lines = $lines
    }
  } finally {
    if ($null -eq $savedHeadless) { Remove-Item Env:MT_HEADLESS -ErrorAction SilentlyContinue } else { $env:MT_HEADLESS = $savedHeadless }
  }
}

Write-Host ''
Write-Host '--- Gate 1: cold start first frame (<= 400 ms) ---'
$smokeRuns = @()
for ($i = 1; $i -le [Math]::Max(1, $SmokeAttempts); $i++) {
  $run = Invoke-SmokeOnce
  $smokeRuns += $run
  if ($null -eq $run.FirstFrameMs) {
    Write-Host ("  attempt {0}: FAIL no first-frame line (exit={1}) {2}" -f $i, $run.ExitCode, $run.Lines)
  } else {
    Write-Host ("  attempt {0}: first_frame_ms={1} wall_ms={2} exit={3} {4}" -f $i, $run.FirstFrameMs, $run.WallMs, $run.ExitCode, $run.Lines)
  }
}
$smokeValid = @($smokeRuns | Where-Object { $null -ne $_.FirstFrameMs -and $_.ExitCode -eq 0 })
$smokeBest = if ($smokeValid.Count -gt 0) { ($smokeValid | Measure-Object -Property FirstFrameMs -Minimum).Minimum } else { $null }
$smokePass = ($null -ne $smokeBest) -and ($smokeBest -le 400)

# ---------------------------------------------------------------------------
# Gate 2: 14 idle terminals private memory <= 120 MB
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host '--- Gate 2: 14 idle terminals private memory (<= 120 MB) ---'
$termLine = $null
$termFrames = $null
$termPrivateMb = $null
$termWsMb = $null
$termNote = ''
$termProc = $null
try {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $perfTerminals
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $termProc = New-Object System.Diagnostics.Process
  $termProc.StartInfo = $psi
  [void]$termProc.Start()
  $stderrTask = $termProc.StandardError.ReadToEndAsync()
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $pendingLine = $termProc.StandardOutput.ReadLineAsync()
  while ($sw.ElapsedMilliseconds -lt 20000) {
    if ($pendingLine.Wait(40)) {
      $line = $pendingLine.Result
      if ($null -eq $line) { break }
      $m = [regex]::Match($line, 'PERF_TERMINALS_READY pid=(\d+) frames=(\d+)')
      if ($m.Success) {
        $termLine = $line.Trim()
        $termFrames = [int]$m.Groups[2].Value
        break
      }
      $pendingLine = $termProc.StandardOutput.ReadLineAsync()
    }
    if ($termProc.HasExited) { break }
  }
  if ($null -eq $termLine) {
    $termNote = 'no PERF_TERMINALS_READY line'
    if ($termProc.HasExited) { $termNote += " (exit=$($termProc.ExitCode))" }
  } else {
    # Settled idle reading: D3D/font buffers from startup settle within a frame or two.
    Start-Sleep -Milliseconds $MemorySettleMs
    $proc = Get-Process -Id $termProc.Id -ErrorAction Stop
    $termPrivateMb = [math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
    $termWsMb = [math]::Round($proc.WorkingSet64 / 1MB, 2)
    $proc.Refresh()
    $termPrivateMb = [math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
    $termWsMb = [math]::Round($proc.WorkingSet64 / 1MB, 2)
  }
  if (-not $termProc.WaitForExit(15000)) {
    Stop-ProcessQuiet $termProc
    $termNote += ' (process killed after keep-alive timeout)'
  }
  try { $termNote += ' ' + $stderrTask.Result.Trim() } catch { }
} catch {
  $termNote = "error: $($_.Exception.Message)"
  Stop-ProcessQuiet $termProc
}
$termNote = $termNote.Trim()
$termPass = ($null -ne $termPrivateMb) -and ($termPrivateMb -le 120.0)
if ($null -ne $termPrivateMb) {
  Write-Host ("  ready='{0}' frames={1} settled_ms={2} PrivateMemorySize64={3} MB WorkingSet64={4} MB {5}" -f $termLine, $termFrames, $MemorySettleMs, $termPrivateMb, $termWsMb, $termNote)
} else {
  Write-Host ("  FAIL {0}" -f $termNote)
}

# ---------------------------------------------------------------------------
# Gate 3: full-speed ANSI stream >= 60 FPS, marker intact
# ---------------------------------------------------------------------------
function Invoke-AnsiOnce {
  $cap = Start-CapturedProcess -FilePath $perfAnsi
  $res = Wait-Captured $cap ($ExampleTimeoutSec * 1000)
  if ($null -eq $res) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "timed out after ${ExampleTimeoutSec}s" }
  }
  $lines = ($res.StdOut -split "`r?`n")
  $line = ($lines | Where-Object { $_ -match '\[perf\] ansi_frames ' } | Select-Object -First 1)
  $diag = ($lines | Where-Object { $_ -match '\[perf\] ansi_deltas ' } | Select-Object -First 1)
  $exit = $res.ExitCode
  if (-not $line) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "no ansi_frames line (exit=$exit) err=$($res.StdErr.Trim())" }
  }
  $m = [regex]::Match($line, 'bytes=(\d+) frames=(\d+) elapsed_ms=(\d+) fps=([0-9.]+) marker=(\w+)')
  if (-not $m.Success) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "unparsable line: $line" }
  }
  $bytes = [int64]$m.Groups[1].Value
  $frames = [int]$m.Groups[2].Value
  $elapsed = [int]$m.Groups[3].Value
  $fps = [double]::Parse($m.Groups[4].Value, [Globalization.CultureInfo]::InvariantCulture)
  $marker = $m.Groups[5].Value -eq 'true'
  $ok = ($exit -eq 0) -and $marker -and ($fps -ge 60.0)
  return [pscustomobject]@{
    Fps = $fps; Ok = $ok; Bytes = $bytes; Frames = $frames; ElapsedMs = $elapsed; Marker = $marker
    Detail = ("$line " + $diag).Trim()
    ExitCode = $exit
  }
}

Write-Host ''
Write-Host '--- Gate 3: full-speed ANSI stream (>= 60 FPS, marker intact) ---'
$ansiRuns = @()
for ($i = 1; $i -le [Math]::Max(1, $FpsAttempts); $i++) {
  $run = Invoke-AnsiOnce
  $ansiRuns += $run
  if ($null -ne $run.Fps) {
    Write-Host ("  attempt {0}: fps={1:F1} frames={2} bytes={3} elapsed_ms={4} marker={5} exit={6}" -f $i, $run.Fps, $run.Frames, $run.Bytes, $run.ElapsedMs, $run.Marker, $run.ExitCode)
  } else {
    Write-Host ("  attempt {0}: FAIL {1}" -f $i, $run.Detail)
  }
  if ($run.Ok) { break }
}
$ansiValid = @($ansiRuns | Where-Object { $null -ne $_.Fps })
$ansiBestRun = if ($ansiValid.Count -gt 0) { $ansiValid | Sort-Object Fps -Descending | Select-Object -First 1 } else { $null }
$ansiPass = ($null -ne $ansiBestRun) -and $ansiBestRun.Marker -and ($ansiBestRun.ExitCode -eq 0) -and ($ansiBestRun.Fps -ge 60.0)

# ---------------------------------------------------------------------------
# Gate 4: 1000-message Chat scroll >= 60 FPS
# ---------------------------------------------------------------------------
function Invoke-ChatOnce {
  $cap = Start-CapturedProcess -FilePath $perfChat
  $res = Wait-Captured $cap ($ExampleTimeoutSec * 1000)
  if ($null -eq $res) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "timed out after ${ExampleTimeoutSec}s" }
  }
  $lines = ($res.StdOut -split "`r?`n")
  $line = ($lines | Where-Object { $_ -match '\[perf\] chat_scroll ' } | Select-Object -First 1)
  $diag = ($lines | Where-Object { $_ -match '\[perf\] chat_deltas ' } | Select-Object -First 1)
  $exit = $res.ExitCode
  if (-not $line) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "no chat_scroll line (exit=$exit) err=$($res.StdErr.Trim())" }
  }
  $m = [regex]::Match($line, 'messages=(\d+) frames=(\d+) elapsed_ms=(\d+) fps=([0-9.]+)')
  if (-not $m.Success) {
    return [pscustomobject]@{ Fps = $null; Ok = $false; Detail = "unparsable line: $line" }
  }
  $messages = [int]$m.Groups[1].Value
  $frames = [int]$m.Groups[2].Value
  $elapsed = [int]$m.Groups[3].Value
  $fps = [double]::Parse($m.Groups[4].Value, [Globalization.CultureInfo]::InvariantCulture)
  $ok = ($exit -eq 0) -and ($messages -eq 1000) -and ($fps -ge 60.0)
  return [pscustomobject]@{
    Fps = $fps; Ok = $ok; Messages = $messages; Frames = $frames; ElapsedMs = $elapsed
    Detail = ("$line " + $diag).Trim()
    ExitCode = $exit
  }
}

Write-Host ''
Write-Host '--- Gate 4: 1000-message Chat scroll (>= 60 FPS) ---'
$chatRuns = @()
for ($i = 1; $i -le [Math]::Max(1, $FpsAttempts); $i++) {
  $run = Invoke-ChatOnce
  $chatRuns += $run
  if ($null -ne $run.Fps) {
    Write-Host ("  attempt {0}: fps={1:F1} frames={2} elapsed_ms={3} messages={4} exit={5}" -f $i, $run.Fps, $run.Frames, $run.ElapsedMs, $run.Messages, $run.ExitCode)
  } else {
    Write-Host ("  attempt {0}: FAIL {1}" -f $i, $run.Detail)
  }
  if ($run.Ok) { break }
}
$chatValid = @($chatRuns | Where-Object { $null -ne $_.Fps })
$chatBestRun = if ($chatValid.Count -gt 0) { $chatValid | Sort-Object Fps -Descending | Select-Object -First 1 } else { $null }
$chatPass = ($null -ne $chatBestRun) -and ($chatBestRun.ExitCode -eq 0) -and ($chatBestRun.Fps -ge 60.0)

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
$summary = @(
  [pscustomobject]@{ Gate = 'Cold start first frame'; Limit = '<= 400 ms'; Actual = if ($null -ne $smokeBest) { "$smokeBest ms" } else { 'n/a' }; Pass = $smokePass }
  [pscustomobject]@{ Gate = '14 terminals private memory'; Limit = '<= 120 MB'; Actual = if ($null -ne $termPrivateMb) { "$termPrivateMb MB (WS $termWsMb MB)" } else { 'n/a' }; Pass = $termPass }
  [pscustomobject]@{ Gate = 'ANSI stream FPS + marker'; Limit = '>= 60 FPS, marker=true'; Actual = if ($null -ne $ansiBestRun) { ("{0:F1} FPS, marker={1}" -f $ansiBestRun.Fps, $ansiBestRun.Marker) } else { 'n/a' }; Pass = $ansiPass }
  [pscustomobject]@{ Gate = 'Chat 1000-message scroll FPS'; Limit = '>= 60 FPS'; Actual = if ($null -ne $chatBestRun) { ("{0:F1} FPS" -f $chatBestRun.Fps) } else { 'n/a' }; Pass = $chatPass }
)

Write-Host ''
Write-Host '=== GPUI Phase 5 Performance Summary ==='
foreach ($row in $summary) {
  $status = if ($row.Pass) { 'PASS' } else { 'FAIL' }
  Write-Host ("  [{0}] {1,-30} actual={2,-28} limit={3}" -f $status, $row.Gate, $row.Actual, $row.Limit)
}

$allPass = $smokePass -and $termPass -and $ansiPass -and $chatPass
if ($allPass) {
  Write-Host 'GPUI_PERF_PASS'
  exit 0
} else {
  $failed = @($summary | Where-Object { -not $_.Pass } | ForEach-Object { "$($_.Gate)=$($_.Actual)" }) -join '; '
  Write-Host "GPUI_PERF_FAIL: $failed"
  exit 1
}
