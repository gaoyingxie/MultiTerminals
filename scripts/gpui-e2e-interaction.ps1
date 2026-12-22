# Drive the real GPUI chat composer with OS-level mouse/keyboard input.
#
#   pwsh -NoProfile -File scripts/gpui-e2e-interaction.ps1 -AllowVisibleWindow
#
# Launches the real binary (not MT_HEADLESS / --smoke) with a private fixture
# data dir and MT_GPUI_E2E_CHAT_ECHO=1, clicks the composer, types a message via
# Win32 SendInput, presses Enter, and asserts the controller recorded both the
# submitted message and the rendered assistant echo in MT_GPUI_E2E_TRACE.
#
# Manual owner-only probe: it takes over the foreground window and sends real OS
# input, so it requires the explicit -AllowVisibleWindow opt-in and is never for
# automated workers (use cargo test / npm test / MT_HEADLESS=1 smoke instead).

[CmdletBinding()]
param(
  [switch]$AllowVisibleWindow,
  [switch]$NoBuild,
  [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if (-not $AllowVisibleWindow) {
  Write-Host 'Refusing to launch visible GPUI windows. This is a manual owner script; pass -AllowVisibleWindow to opt in.' -ForegroundColor Yellow
  Write-Host 'Automation/workers: use cargo test, npm test, or MT_HEADLESS=1 headless smoke instead.'
  exit 2
}

$root = Split-Path -Parent $PSScriptRoot
$srcTauri = Join-Path $root 'src-tauri'
$out = if ([string]::IsNullOrWhiteSpace($OutDir)) { Join-Path $root 'docs\gpui-e2e' } else { $OutDir }
$targetDir = if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) { Join-Path $srcTauri 'target' } else { $env:CARGO_TARGET_DIR }
$appExe = Join-Path $targetDir 'debug\multiterminals.exe'
$daemonExe = Join-Path $targetDir 'debug\multiterminals-daemon.exe'

if (-not $NoBuild) {
  Push-Location $srcTauri
  try {
    & cargo build -p multiterminals -p multiterminals-daemon --locked --offline
    $buildCode = $LASTEXITCODE
  } finally { Pop-Location }
  if ($buildCode -ne 0) { throw "cargo build failed (exit $buildCode)" }
}
if (-not (Test-Path -LiteralPath $appExe)) { throw "app binary not found: $appExe" }
if (-not (Test-Path -LiteralPath $daemonExe)) { throw "daemon binary not found: $daemonExe" }
$appExe = (Resolve-Path -LiteralPath $appExe).Path
$daemonExe = (Resolve-Path -LiteralPath $daemonExe).Path
New-Item -ItemType Directory -Path $out -Force | Out-Null

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class MtE2EInput {
  public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, StringBuilder sb, int max);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
  [StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Sequential)] public struct KEYBDINPUT { public ushort wVk, wScan; public uint dwFlags, time; public IntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Explicit)] public struct INPUT { [FieldOffset(0)] public uint type; [FieldOffset(8)] public MOUSEINPUT mi; [FieldOffset(8)] public KEYBDINPUT ki; }
  [DllImport("user32.dll", SetLastError = true)] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
  public static IntPtr FindGpuiWindow(uint pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p != pid) return true;
      var cls = new StringBuilder(256); GetClassName(h, cls, 256);
      if (cls.ToString() == "Zed::Window" && IsWindowVisible(h)) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static void Click(int x, int y) {
    SetCursorPos(x, y);
    System.Threading.Thread.Sleep(150);
    mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
    System.Threading.Thread.Sleep(50);
    mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
  }
  static INPUT Key(ushort vk, ushort scan, uint flags) {
    var input = new INPUT { type = 1 };
    input.ki = new KEYBDINPUT { wVk = vk, wScan = scan, dwFlags = flags };
    return input;
  }
  public static uint TypeChar(char ch) {
    var inputs = new INPUT[] {
      Key(0, (ushort)ch, 0x0004),
      Key(0, (ushort)ch, 0x0004 | 0x0002)
    };
    return SendInput((uint)inputs.Length, inputs, Marshal.SizeOf(typeof(INPUT)));
  }
  public static uint PressKey(ushort vk) {
    var inputs = new INPUT[] { Key(vk, 0, 0), Key(vk, 0, 0x0002) };
    return SendInput((uint)inputs.Length, inputs, Marshal.SizeOf(typeof(INPUT)));
  }
}
'@
[void][MtE2EInput]::SetProcessDPIAware()

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ("mt-gpui-e2e-input-" + $PID + "-" + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
$dataDir = Join-Path $tempRoot 'data'
$trace = Join-Path $tempRoot 'trace.log'
$projectsRoot = Join-Path $tempRoot 'projects'
$shotPath = Join-Path $out 'chat-interaction.png'
New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $projectsRoot 'atlas-shell') -Force | Out-Null
$state = [ordered]@{
  version = 2
  workspaces = @([ordered]@{ id = 'ws_e2e'; name = 'E2E Fixture'; collapsed = $false })
  projects = @([ordered]@{ id = 'p_atlas'; name = 'Atlas Shell'; path = (Join-Path $projectsRoot 'atlas-shell'); collapsed = $false; workspaceId = 'ws_e2e' })
  sessions = @()
  activeProjectId = 'p_atlas'
  activeSessionId = $null
  settings = [ordered]@{
    fontSize = 14.5; scrollback = 10000; sidebarWidth = 258; sidebarVisible = $true
    theme = 'dark'; defaultSurface = 'chat'
    plugins = [ordered]@{ bots = $true; groups = $true; workflows = $true }
  }
}
[IO.File]::WriteAllText((Join-Path $dataDir 'workspace.json'), ($state | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))

$env:MT_USER_DATA_DIR = $dataDir
$env:MT_DAEMON_EXE = $daemonExe
$env:MT_GPUI_E2E_FIXTURE = '1'
$env:MT_GPUI_E2E_TAB = 'chat'
$env:MT_GPUI_E2E_CHAT_DEMO = '1'
$env:MT_GPUI_E2E_CHAT_ECHO = '1'
$env:MT_GPUI_E2E_TRACE = $trace
Remove-Item Env:MT_HEADLESS -ErrorAction SilentlyContinue

$proc = $null
$exitCode = 0
try {
  $proc = Start-Process -FilePath $appExe -PassThru
  $deadline = (Get-Date).AddSeconds(25)
  $hwnd = [IntPtr]::Zero
  while ((Get-Date) -lt $deadline) {
    $proc.Refresh()
    if ($proc.HasExited) { throw "app exited early with code $($proc.ExitCode)" }
    $hwnd = [MtE2EInput]::FindGpuiWindow([uint32]$proc.Id)
    if ($hwnd -ne [IntPtr]::Zero) { break }
    Start-Sleep -Milliseconds 150
  }
  if ($hwnd -eq [IntPtr]::Zero) { throw 'GPUI window (Zed::Window) never appeared' }
  Start-Sleep -Milliseconds 2000

  $rect = New-Object MtE2EInput+RECT
  [void][MtE2EInput]::GetWindowRect($hwnd, [ref]$rect)
  $width = $rect.Right - $rect.Left
  $height = $rect.Bottom - $rect.Top
  Write-Host ("INTERACTION window rect: {0}x{1} at {2},{3}" -f $width, $height, $rect.Left, $rect.Top)

  [void][MtE2EInput]::ShowWindow($hwnd, 9)
  [void][MtE2EInput]::SetForegroundWindow($hwnd)
  Start-Sleep -Milliseconds 300
  # Composer sits at the bottom of the chat surface in the 1296x828 layout.
  $clickX = $rect.Left + [int](600 * $width / 1296)
  $clickY = $rect.Top + [int](752 * $height / 828)
  [MtE2EInput]::Click($clickX, $clickY)
  Start-Sleep -Milliseconds 300

  $message = 'hello gpui'
  foreach ($ch in $message.ToCharArray()) {
    [void][MtE2EInput]::TypeChar($ch)
    Start-Sleep -Milliseconds 35
  }
  Start-Sleep -Milliseconds 150
  [void][MtE2EInput]::PressKey(0x0D)

  $sent = $false
  $rendered = $false
  $traceDeadline = (Get-Date).AddSeconds(8)
  while ((Get-Date) -lt $traceDeadline) {
    if (Test-Path -LiteralPath $trace) {
      $lines = Get-Content -LiteralPath $trace -ErrorAction SilentlyContinue
      if ($lines -contains "sent:$message") { $sent = $true }
      if ($lines -contains 'rendered:assistant-echo') { $rendered = $true }
      if ($sent -and $rendered) { break }
    }
    Start-Sleep -Milliseconds 150
  }
  $lines = if (Test-Path -LiteralPath $trace) { Get-Content -LiteralPath $trace } else { @() }
  Write-Host ("INTERACTION trace lines: {0}" -f ($lines -join ' | '))

  # Capture the resulting window for the E2E report.
  $bmp = New-Object System.Drawing.Bitmap($width, $height)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $hdc = $g.GetHdc()
  try { [void][MtE2EInput]::PrintWindow($hwnd, $hdc, 2) } finally { $g.ReleaseHdc($hdc); $g.Dispose() }
  $bmp.Save($shotPath, [System.Drawing.Imaging.ImageFormat]::Png)
  $bmp.Dispose()

  if (-not ($sent -and $rendered)) {
    throw "keyboard/mouse round-trip failed: sent=$sent rendered=$rendered"
  }
  Write-Host 'GPUI_E2E_INTERACTION_PASS'
} catch {
  Write-Host ("INTERACTION FAILED: {0}" -f $_.Exception.Message)
  $exitCode = 1
} finally {
  if ($null -ne $proc -and -not $proc.HasExited) {
    try { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } catch { }
    try { $proc.WaitForExit(5000) | Out-Null } catch { }
  }
  $record = Join-Path $dataDir 'daemon.json'
  if (Test-Path -LiteralPath $record) {
    try {
      $rec = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json
      if ($rec.pid) { & taskkill /PID $rec.pid /T /F 2>$null | Out-Null }
    } catch { }
  }
  Start-Sleep -Milliseconds 200
  Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
}
if ($exitCode -ne 0) { Write-Host 'GPUI_E2E_INTERACTION_FAIL' }
exit $exitCode
