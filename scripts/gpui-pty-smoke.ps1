# Real daemon/PTY end-to-end smoke for mt-gpui-terminal.
#
#   pwsh -NoProfile -File scripts/gpui-pty-smoke.ps1
#   pwsh -NoProfile -File scripts/gpui-pty-smoke.ps1 -NoBuild
#
# Builds `multiterminals-daemon` from src-tauri/ (or uses MT_DAEMON_EXE), then runs
# the `daemon_pty_smoke` integration test against an isolated daemon whose data
# directory and shell cwd live under a private temp root. The test must observe
# GPUI_PTY_OK parsed from real PTY output and print GPUI_PTY_SMOKE_PASS.
#
# The real user data directory is never touched, and the daemon + temp root are
# always torn down in finally (with a taskkill fallback if the test wedged).

[CmdletBinding()]
param(
  [switch]$NoBuild
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$root = Split-Path -Parent $PSScriptRoot
$tauri = Join-Path $root 'src-tauri'
$exitCode = 1
$tmpRoot = Join-Path ([IO.Path]::GetTempPath()) ("mt-gpui-pty-smoke-" + $PID + "-" + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
$savedDaemon = $env:MT_DAEMON_EXE
$savedTmp = $env:MT_GPUI_SMOKE_TMP
$savedRequire = $env:MT_DAEMON_REQUIRE

try {
  $daemon = $env:MT_DAEMON_EXE
  if ([string]::IsNullOrWhiteSpace($daemon)) {
    $targetDir = if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
      Join-Path $tauri 'target'
    } elseif ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
      $env:CARGO_TARGET_DIR
    } else {
      Join-Path $tauri $env:CARGO_TARGET_DIR
    }
    $daemon = Join-Path $targetDir 'debug\multiterminals-daemon.exe'

    if (-not $NoBuild) {
      Write-Host "Building multiterminals-daemon..."
      Push-Location $tauri
      try {
        & cargo build -p multiterminals-daemon
        $buildCode = $LASTEXITCODE
      } finally {
        Pop-Location
      }
      if ($buildCode -ne 0) {
        throw "cargo build -p multiterminals-daemon failed (exit $buildCode)"
      }
    }
    if (-not (Test-Path -LiteralPath $daemon)) {
      throw "daemon binary not found at $daemon (run without -NoBuild or set MT_DAEMON_EXE)"
    }
  } else {
    Write-Host "Using MT_DAEMON_EXE=$daemon"
    if (-not (Test-Path -LiteralPath $daemon)) {
      throw "MT_DAEMON_EXE does not exist: $daemon"
    }
  }

  New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null
  $env:MT_DAEMON_EXE = (Resolve-Path -LiteralPath $daemon).Path
  $env:MT_GPUI_SMOKE_TMP = $tmpRoot
  $env:MT_DAEMON_REQUIRE = '1'

  Write-Host "Running daemon_pty_smoke against $($env:MT_DAEMON_EXE) (tmp $tmpRoot)"
  $lines = New-Object System.Collections.Generic.List[string]
  Push-Location $tauri
  try {
    & cargo test -p mt-gpui-terminal --test daemon_pty_smoke -- --nocapture --test-threads=1 2>&1 | ForEach-Object {
      $line = "$_"
      $lines.Add($line)
      Write-Host $line
    }
    $testCode = $LASTEXITCODE
  } finally {
    Pop-Location
  }

  $text = $lines -join "`n"
  if ($testCode -ne 0) {
    throw "cargo test -p mt-gpui-terminal --test daemon_pty_smoke exited with code $testCode"
  }
  if ($text -notmatch 'GPUI_PTY_SMOKE_PASS') {
    throw "smoke test passed but printed no GPUI_PTY_SMOKE_PASS marker"
  }
  if ($text -notmatch 'GPUI_PTY_OK') {
    throw "smoke test output did not include the observed GPUI_PTY_OK marker"
  }
  $exitCode = 0
} catch {
  Write-Host "GPUI PTY SMOKE ERROR: $($_.Exception.Message)"
  $exitCode = 1
} finally {
  $record = Join-Path $tmpRoot 'data\daemon.json'
  if (Test-Path -LiteralPath $record) {
    try {
      $rec = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json
      if ($rec.pid) {
        $proc = Get-Process -Id ([int]$rec.pid) -ErrorAction SilentlyContinue
        if ($proc) {
          & taskkill /PID $rec.pid /T /F 2>$null | Out-Null
          Start-Sleep -Milliseconds 200
        }
      }
    } catch {
      # Best-effort daemon cleanup; the temp-dir removal below still runs.
    }
  }

  if ($tmpRoot -and (Test-Path -LiteralPath $tmpRoot)) {
    $removed = $false
    for ($i = 0; $i -lt 50; $i++) {
      Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
      if (-not (Test-Path -LiteralPath $tmpRoot)) {
        $removed = $true
        break
      }
      Start-Sleep -Milliseconds 100
    }
    if (-not $removed) {
      Write-Host "GPUI PTY SMOKE ERROR: temp dir not removed: $tmpRoot"
      $exitCode = 1
    }
  }

  if ($null -eq $savedDaemon) {
    Remove-Item Env:MT_DAEMON_EXE -ErrorAction SilentlyContinue
  } else {
    $env:MT_DAEMON_EXE = $savedDaemon
  }
  if ($null -eq $savedTmp) {
    Remove-Item Env:MT_GPUI_SMOKE_TMP -ErrorAction SilentlyContinue
  } else {
    $env:MT_GPUI_SMOKE_TMP = $savedTmp
  }
  if ($null -eq $savedRequire) {
    Remove-Item Env:MT_DAEMON_REQUIRE -ErrorAction SilentlyContinue
  } else {
    $env:MT_DAEMON_REQUIRE = $savedRequire
  }
}

if ($exitCode -eq 0) {
  Write-Host "PASS: GPUI PTY smoke (exit 0)"
} else {
  Write-Host "FAIL: GPUI PTY smoke (exit $exitCode)"
}
exit $exitCode
