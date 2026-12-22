# Manual owner-only capture of real GPUI windows for the Phase 5 E2E report.
#
#   pwsh -NoProfile -File scripts/gpui-e2e-screenshots.ps1 -AllowVisibleWindow
#   pwsh -NoProfile -File scripts/gpui-e2e-screenshots.ps1 -AllowVisibleWindow -NoBuild
#   pwsh -NoProfile -File scripts/gpui-e2e-screenshots.ps1 -AllowVisibleWindow -Only terminal,chat
#   pwsh -NoProfile -File scripts/gpui-e2e-screenshots.ps1 -AllowVisibleWindow -Only terminal,chat -WorkspaceRoot C:\Users\Public\workspace
# -WorkspaceRoot keeps the fixture project paths neutral (default: under the
# run's private temp root); the script removes what it created on exit.
#
# Every shot launches the real GPUI binary (no MT_HEADLESS, no --smoke) with a
# private MT_USER_DATA_DIR temp fixture: its own workspace.json, its own daemon
# data dir (MT_DAEMON_EXE points at the built daemon; the daemon's discovery file
# lives in the temp dir) and an isolated plugin fixture via the env-gated
# MT_GPUI_E2E_FIXTURE hook. Nothing under the owner's %APPDATA%\MultiTerminals is
# read or written, and teardown only kills the processes started here plus the
# daemon whose pid is recorded in the temp daemon.json.
#
# This script intentionally opens visible windows and is NOT part of automated
# tests. Workers/automation must use cargo test, npm test, or MT_HEADLESS=1
# smoke runs; the explicit -AllowVisibleWindow switch is the manual opt-in.

[CmdletBinding()]
param(
  [switch]$AllowVisibleWindow,
  [switch]$NoBuild,
  [string]$OutDir = '',
  [string]$Only = '',
  [string]$WorkspaceRoot = ''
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
$targetDir = if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
  Join-Path $srcTauri 'target'
} elseif ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
  $env:CARGO_TARGET_DIR
} else {
  Join-Path $srcTauri $env:CARGO_TARGET_DIR
}
$appExe = if ([string]::IsNullOrWhiteSpace($env:MT_GPUI_APP_EXE)) { Join-Path $targetDir 'debug\multiterminals.exe' } else { $env:MT_GPUI_APP_EXE }
$daemonExe = if ([string]::IsNullOrWhiteSpace($env:MT_DAEMON_EXE)) { Join-Path $targetDir 'debug\multiterminals-daemon.exe' } else { $env:MT_DAEMON_EXE }

if (-not $NoBuild) {
  Write-Host 'Building multiterminals + multiterminals-daemon (debug)...'
  Push-Location $srcTauri
  try {
    & cargo build -p multiterminals -p multiterminals-daemon --locked --offline
    $buildCode = $LASTEXITCODE
  } finally {
    Pop-Location
  }
  if ($buildCode -ne 0) { throw "cargo build failed (exit $buildCode)" }
}
if (-not (Test-Path -LiteralPath $appExe)) { throw "app binary not found: $appExe (run without -NoBuild or set MT_GPUI_APP_EXE)" }
if (-not (Test-Path -LiteralPath $daemonExe)) { throw "daemon binary not found: $daemonExe (run without -NoBuild or set MT_DAEMON_EXE)" }
$appExe = (Resolve-Path -LiteralPath $appExe).Path
$daemonExe = (Resolve-Path -LiteralPath $daemonExe).Path

New-Item -ItemType Directory -Path $out -Force | Out-Null

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class MtWin32Cap {
  [StructLayout(LayoutKind.Sequential)]
  public struct RECT { public int Left, Top, Right, Bottom; }
  public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdcBlt, uint nFlags);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, StringBuilder sb, int maxCount);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder sb, int maxCount);
  public static bool IsGpuiWindow(IntPtr h, uint pid) {
    uint p; GetWindowThreadProcessId(h, out p);
    if (p != pid) return false;
    var cls = new StringBuilder(256); GetClassName(h, cls, 256);
    return cls.ToString() == "Zed::Window" && IsWindowVisible(h);
  }
  public static IntPtr FindGpuiWindowByTitle(uint pid, string needle) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      if (!IsGpuiWindow(h, pid)) return true;
      var sb = new StringBuilder(512); GetWindowText(h, sb, 512);
      if (sb.ToString().IndexOf(needle, StringComparison.OrdinalIgnoreCase) >= 0) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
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
  public static void HideConsole(uint pid) {
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p != pid) return true;
      var cls = new StringBuilder(256); GetClassName(h, cls, 256);
      if (cls.ToString() == "ConsoleWindowClass") ShowWindow(h, 0);
      return true;
    }, IntPtr.Zero);
  }
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Sequential)] public struct KEYBDINPUT { public ushort wVk, wScan; public uint dwFlags, time; public IntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Explicit)] public struct INPUT { [FieldOffset(0)] public uint type; [FieldOffset(8)] public MOUSEINPUT mi; [FieldOffset(8)] public KEYBDINPUT ki; }
  [DllImport("user32.dll", SetLastError = true)] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
  public static void Click(int x, int y) {
    SetCursorPos(x, y);
    System.Threading.Thread.Sleep(120);
    mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
    System.Threading.Thread.Sleep(50);
    mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
  }
  public static void Wheel(int x, int y, int notches) {
    SetCursorPos(x, y);
    System.Threading.Thread.Sleep(120);
    for (int i = 0; i < Math.Abs(notches); i++) {
      mouse_event(0x0800, 0, 0, unchecked((uint)(notches < 0 ? -120 : 120)), UIntPtr.Zero);
      System.Threading.Thread.Sleep(60);
    }
  }
  static INPUT Key(ushort vk, ushort scan, uint flags) {
    var input = new INPUT { type = 1 };
    input.ki = new KEYBDINPUT { wVk = vk, wScan = scan, dwFlags = flags };
    return input;
  }
  public static void TypeText(string text) {
    foreach (char ch in text) {
      var inputs = new INPUT[] {
        Key(0, (ushort)ch, 0x0004),
        Key(0, (ushort)ch, 0x0004 | 0x0002)
      };
      SendInput((uint)inputs.Length, inputs, Marshal.SizeOf(typeof(INPUT)));
      System.Threading.Thread.Sleep(35);
    }
  }
  public static void PressKey(ushort vk) {
    var inputs = new INPUT[] { Key(vk, 0, 0), Key(vk, 0, 0x0002) };
    SendInput((uint)inputs.Length, inputs, Marshal.SizeOf(typeof(INPUT)));
  }
}
'@
[void][MtWin32Cap]::SetProcessDPIAware()

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ("mt-gpui-e2e-shots-" + $PID + "-" + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
$projectsRoot = if ([string]::IsNullOrWhiteSpace($WorkspaceRoot)) { Join-Path $tempRoot 'projects' } else { [IO.Path]::GetFullPath($WorkspaceRoot) }
$workspaceRootCreated = $false
if (-not (Test-Path -LiteralPath $projectsRoot)) {
  New-Item -ItemType Directory -Path $projectsRoot -Force | Out-Null
  $workspaceRootCreated = $true
}
$createdProjectDirs = @()
foreach ($p in @('atlas-shell', 'beacon-api', 'cinder-ui')) {
  $dir = Join-Path $projectsRoot $p
  if (-not (Test-Path -LiteralPath $dir)) {
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $createdProjectDirs += $dir
  }
}
$projects = @(
  [ordered]@{ id = 'p_atlas'; name = 'Atlas Shell'; path = (Join-Path $projectsRoot 'atlas-shell'); collapsed = $false; workspaceId = 'ws_e2e' },
  [ordered]@{ id = 'p_beacon'; name = 'Beacon API'; path = (Join-Path $projectsRoot 'beacon-api'); collapsed = $false; workspaceId = 'ws_e2e' },
  [ordered]@{ id = 'p_cinder'; name = 'Cinder UI'; path = (Join-Path $projectsRoot 'cinder-ui'); collapsed = $false; workspaceId = 'ws_e2e' }
)

function Get-FixtureChatSessions([switch]$enabled) {
  # `,@()` keeps an empty array intact: a bare `return @()` unrolls to $null.
  if (-not $enabled) { return ,@() }
  $atlasCwd = Join-Path $projectsRoot 'atlas-shell'
  return ,@(
    [ordered]@{ id = 's_chat_alpha'; projectId = 'p_atlas'; cwd = $atlasCwd; title = 'Release readiness'; command = 'pi'; surface = 'chat'; titleAuto = $false },
    [ordered]@{ id = 's_chat_beta'; projectId = 'p_atlas'; cwd = $atlasCwd; title = 'Latency audit'; command = 'pi'; surface = 'chat'; titleAuto = $false }
  )
}

function Write-FixtureWorkspace([string]$dataDir, [string]$theme, [switch]$ChatSessions) {
  $state = [ordered]@{
    version = 2
    workspaces = @(
      [ordered]@{ id = 'ws_e2e'; name = 'E2E Fixture'; collapsed = $false }
    )
    projects = $projects
    sessions = (Get-FixtureChatSessions -enabled:$ChatSessions)
    activeProjectId = 'p_atlas'
    activeSessionId = $(if ($ChatSessions) { 's_chat_alpha' } else { $null })
    settings = [ordered]@{
      fontSize = 14.5
      scrollback = 10000
      sidebarWidth = 258
      sidebarVisible = $true
      theme = $theme
      defaultSurface = 'chat'
      plugins = [ordered]@{ bots = $true; groups = $true; workflows = $true }
    }
  }
  $json = $state | ConvertTo-Json -Depth 10
  [IO.File]::WriteAllText((Join-Path $dataDir 'workspace.json'), $json, [Text.UTF8Encoding]::new($false))
}

function Write-FixtureTaskThreads([string]$dataDir) {
  $ids = @('a', 'b')
  $titles = @(
    'Task: restore agent startup version info',
    'Task: fix Main title rename warning'
  )
  $workers = @()
  for ($i = 0; $i -lt $ids.Count; $i++) {
    $suffix = $ids[$i]
    $workers += [ordered]@{
      id = "wrk-e2e-$suffix"
      parentSessionId = 'sess_alpha'
      tabId = "orch-wrk-e2e-$suffix"
      sessionId = "conv-wrk-e2e-$suffix"
      title = $titles[$i]
      task = $titles[$i]
      agent = 'pi'
      cwd = (Join-Path $projectsRoot 'atlas-shell')
      model = $null
      permission = 'acceptEdits'
      status = 'running'
      createdAt = 3000 + ($i * 1000)
      updatedAt = 3000 + ($i * 1000)
      summary = $null
      artifacts = @()
      pendingQuestion = $null
      depth = 1
    }
  }
  $workers += [ordered]@{
    id = 'wrk-e2e-cancelled'
    parentSessionId = 'sess_alpha'
    tabId = 'orch-wrk-e2e-cancelled'
    sessionId = 'conv-wrk-e2e-cancelled'
    title = 'Task: cancelled worker must stay hidden'
    task = 'Task: cancelled worker must stay hidden'
    agent = 'pi'
    cwd = (Join-Path $projectsRoot 'atlas-shell')
    model = $null
    permission = 'acceptEdits'
    status = 'cancelled'
    stopReason = 'cancelled'
    createdAt = 2800
    updatedAt = 2800
    finishedAt = 2800
    summary = $null
    artifacts = @()
    pendingQuestion = $null
    depth = 1
  }
  $orch = [ordered]@{ version = 1; workers = $workers; runs = @(); tasks = @() }
  $json = $orch | ConvertTo-Json -Depth 10
  [IO.File]::WriteAllText((Join-Path $dataDir 'orchestration.json'), $json, [Text.UTF8Encoding]::new($false))
}

function Write-FixtureTaskTranscript([string]$shotRoot) {
  $piDir = Join-Path $shotRoot 'pi-sessions'
  $piProj = Join-Path $piDir 'fixture-task'
  New-Item -ItemType Directory -Path $piProj -Force | Out-Null
  $atlasCwd = Join-Path $projectsRoot 'atlas-shell'
  $sessionId = 'conv-wrk-e2e-a'
  $head = [ordered]@{
    type = 'session'
    version = 3
    id = $sessionId
    timestamp = '2026-12-18T03:43:37.000Z'
    cwd = $atlasCwd
  } | ConvertTo-Json -Compress
  $user = [ordered]@{
    type = 'message'
    id = 'm00001'
    parentId = $null
    timestamp = '2026-12-18T03:43:44.000Z'
    message = [ordered]@{
      role = 'user'
      content = @([ordered]@{
        type = 'text'
        text = 'Task: restore agent startup version info'
      })
    }
  } | ConvertTo-Json -Compress -Depth 10
  $assistant = [ordered]@{
    type = 'message'
    id = 'm00002'
    parentId = 'm00001'
    timestamp = '2026-12-18T03:43:46.000Z'
    message = [ordered]@{
      role = 'assistant'
      content = @([ordered]@{
        type = 'text'
        text = 'Worker transcript loaded: the orchestration worker tab is live and streaming.'
      })
    }
  } | ConvertTo-Json -Compress -Depth 10
  $file = Join-Path $piProj ("2026-12-18T03-43-37-000Z_" + $sessionId + '.jsonl')
  [IO.File]::WriteAllText($file, ($head + "`n" + $user + "`n" + $assistant + "`n"), [Text.UTF8Encoding]::new($false))
}

function Get-BitmapSignature([System.Drawing.Bitmap]$bmp) {
  $stepX = [Math]::Max(1, [int]($bmp.Width / 48))
  $stepY = [Math]::Max(1, [int]($bmp.Height / 30))
  $hash = New-Object System.Text.StringBuilder
  $colors = New-Object 'System.Collections.Generic.HashSet[int]'
  $sum = 0.0
  $count = 0
  $min = 255
  $max = 0
  for ($y = 0; $y -lt $bmp.Height; $y += $stepY) {
    for ($x = 0; $x -lt $bmp.Width; $x += $stepX) {
      $c = $bmp.GetPixel($x, $y)
      $lum = [int](0.299 * $c.R + 0.587 * $c.G + 0.114 * $c.B)
      [void]$colors.Add($c.ToArgb())
      $sum += $lum
      $count++
      if ($lum -lt $min) { $min = $lum }
      if ($lum -gt $max) { $max = $lum }
      [void]$hash.Append($c.R).Append(',').Append($c.G).Append(',').Append($c.B).Append(';')
    }
  }
  [pscustomobject]@{
    Hash = $hash.ToString().GetHashCode()
    UniqueColors = $colors.Count
    AvgLuma = [Math]::Round($sum / [Math]::Max(1, $count), 1)
    MinLuma = $min
    MaxLuma = $max
    Samples = $count
  }
}

function Save-WindowCapture([IntPtr]$hwnd, [string]$path) {
  $rect = New-Object MtWin32Cap+RECT
  if (-not [MtWin32Cap]::GetWindowRect($hwnd, [ref]$rect)) { throw 'GetWindowRect failed' }
  $w = $rect.Right - $rect.Left
  $h = $rect.Bottom - $rect.Top
  if ($w -lt 100 -or $h -lt 100) { throw "window rect too small: ${w}x${h}" }
  $bmp = New-Object System.Drawing.Bitmap($w, $h)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $hdc = $g.GetHdc()
  $ok = $false
  try {
    $ok = [MtWin32Cap]::PrintWindow($hwnd, $hdc, 2)
  } finally {
    $g.ReleaseHdc($hdc)
    $g.Dispose()
  }
  $sig = Get-BitmapSignature $bmp
  if (-not $ok -or $sig.UniqueColors -le 2 -or $sig.MaxLuma -lt 8) {
    # PrintWindow can come back black on some DWM/GPU combinations; fall back to
    # an on-screen blit of the same window rect while it is in the foreground.
    [void][MtWin32Cap]::ShowWindow($hwnd, 9)
    [void][MtWin32Cap]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 400
    $bmp.Dispose()
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    try {
      $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size($w, $h)))
    } finally {
      $g.Dispose()
    }
    $sig = Get-BitmapSignature $bmp
  }
  $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
  $bmp.Dispose()
  $sig | Add-Member -NotePropertyName Width -NotePropertyValue $w
  $sig | Add-Member -NotePropertyName Height -NotePropertyValue $h
  $sig | Add-Member -NotePropertyName PrintWindowOk -NotePropertyValue $ok
  return $sig
}

function Stop-PrivateDaemon([string]$dataDir) {
  $record = Join-Path $dataDir 'daemon.json'
  if (Test-Path -LiteralPath $record) {
    try {
      $rec = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json
      if ($rec.pid) {
        $proc = Get-Process -Id ([int]$rec.pid) -ErrorAction SilentlyContinue
        if ($proc -and $proc.ProcessName -like 'multiterminals-daemon*') {
          & taskkill /PID $rec.pid /T /F 2>$null | Out-Null
          Start-Sleep -Milliseconds 250
        }
      }
    } catch {
      # best effort; the retry loop below still removes the temp dir
    }
  }
}

function Remove-TempDir([string]$dir) {
  if (-not (Test-Path -LiteralPath $dir)) { return $true }
  for ($i = 0; $i -lt 50; $i++) {
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
    if (-not (Test-Path -LiteralPath $dir)) { return $true }
    Start-Sleep -Milliseconds 100
  }
  return $false
}

$savedEnv = @{}
$envKeys = @('MT_USER_DATA_DIR', 'MT_DAEMON_EXE', 'MT_GPUI_E2E_FIXTURE', 'MT_GPUI_E2E_FIXTURE_CONTENT', 'MT_GPUI_E2E_FIXTURE_TASK_THREADS', 'MT_GPUI_E2E_FIXTURE_TASK_CWD', 'MT_GPUI_E2E_FIXTURE_WORKING_ON', 'MT_GPUI_E2E_TAB', 'MT_GPUI_E2E_SETTINGS', 'MT_GPUI_E2E_TERMINAL_CMD', 'MT_GPUI_E2E_CHAT_DEMO', 'MT_GPUI_E2E_CHAT_SHEET', 'MT_GPUI_E2E_VISUAL', 'MT_GPUI_E2E_CHAT_ECHO', 'MT_GPUI_E2E_TRACE', 'MT_GPUI_E2E_BOTS_TAB', 'MT_GPUI_E2E_BOTS_ITEM', 'MT_GPUI_E2E_BOTS_RICH', 'MT_GPUI_E2E_OPEN_BOT_THREAD', 'MT_GPUI_E2E_HEADLESS_WORKER', 'MT_HEADLESS', 'PI_CODING_AGENT_SESSION_DIR')
foreach ($k in $envKeys) { $savedEnv[$k] = [Environment]::GetEnvironmentVariable($k, 'Process') }

$shots = @(
  @{ Name = 'dark-settings'; Tab = 'settings'; Settings = $false; Theme = 'dark'; Cmd = ''; WaitMs = 2600; Desc = 'Dark theme, Settings panel open' },
  @{ Name = 'light-settings'; Tab = 'settings'; Settings = $false; Theme = 'light'; Cmd = ''; WaitMs = 2600; Desc = 'Light theme, Settings panel open' },
  @{ Name = 'terminal'; Tab = 'terminal'; Settings = $false; Theme = 'dark'; Cmd = 'echo GPUI_E2E_TERMINAL_READY'; WaitMs = 5000; Desc = 'Real daemon shell prompt + command output' },
  @{ Name = 'terminal-empty'; Tab = 'terminal'; Settings = $false; Theme = 'dark'; Cmd = ''; WaitMs = 3200; Desc = 'Empty project: no terminals yet (dark)' },
  @{ Name = 'terminal-empty-light'; Tab = 'terminal'; Settings = $false; Theme = 'light'; Cmd = ''; WaitMs = 3200; Desc = 'Empty project: no terminals yet (light)' },
  @{ Name = 'terminal-empty-menu'; Tab = 'terminal'; Settings = $false; Theme = 'dark'; Cmd = ''; Input = @('empty-menu'); WaitMs = 3200; Desc = 'Empty project: corner + opens the shell and agent menu (dark)' },
  @{ Name = 'chat'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; WaitMs = 3000; Desc = 'Chat workspace with seeded conversation, visual card and subagent row' },
  @{ Name = 'chat-subagent'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; ChatSheet = $true; WaitMs = 3000; Desc = 'Chat Subagent Sheet open' },
  @{ Name = 'bots'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; WaitMs = 3500; Desc = 'Bots fixture backend' },
  @{ Name = 'bots-task-threads'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; Threads = $true; WaitMs = 3500; Desc = 'Bots sidebar with mirrored Task Threads and live workers (no duplicates)' },
  @{ Name = 'bots-task-thread-chat'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; Threads = $true; TaskThreadChat = $true; WaitMs = 4500; Desc = 'Bots Task Thread chat attaches to the live worker and shows its transcript' },
  @{ Name = 'bots-working-on'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; WorkingOn = $true; WaitMs = 3500; Desc = 'Bots Working on dedupes 2 linked workers and 2 working items' },
  @{ Name = 'groups'; Tab = 'groups'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; WaitMs = 3500; Desc = 'Groups fixture with seeded conversation' },
  @{ Name = 'workflows'; Tab = 'workflows'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; WaitMs = 3500; Desc = 'Workflows fixture with seeded run and canvas' },
  @{ Name = 'visual-preview'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; Visual = $true; Window = 'preview'; WaitMs = 4800; Desc = 'Plan B Visual Preview window (real WebView2)' },
  @{ Name = 'chat-resume'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; PiSessions = $true; Input = @('resume'); WaitMs = 3000; Desc = 'Chat /resume opens the session picker (no repeated system hint)' },
  @{ Name = 'chat-side'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; Input = @('new-chat', 'side-chat'); WaitMs = 3000; Desc = 'Side chat from the second chat tab stays on that tab and opens Side 1' }
,
  @{ Name = 'chat-light'; Tab = 'chat'; Settings = $false; Theme = 'light'; Cmd = ''; Content = $true; ChatDemo = $true; WaitMs = 3000; Desc = 'Chat workspace with the trimmed toolbar (light)' },
  @{ Name = 'chat-tabs'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; ChatSessions = $true; WaitMs = 4000; Desc = 'Chat tab strip: the new-chat + follows the last tab' },
  @{ Name = 'chat-tabs-light'; Tab = 'chat'; Settings = $false; Theme = 'light'; Cmd = ''; Content = $true; ChatDemo = $true; ChatSessions = $true; WaitMs = 4000; Desc = 'Chat tab strip: the new-chat + follows the last tab (light)' },
  @{ Name = 'chat-history'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; PiSessions = $true; Input = @('history'); WaitMs = 3000; Desc = 'Toolbar history button opens the resume picker' },
  @{ Name = 'chat-history-light'; Tab = 'chat'; Settings = $false; Theme = 'light'; Cmd = ''; Content = $true; ChatDemo = $true; PiSessions = $true; Input = @('history'); WaitMs = 3000; Desc = 'Toolbar history button opens the resume picker (light)' },

  @{ Name = 'chat-mcp'; Tab = 'chat'; Settings = $false; Theme = 'dark'; Cmd = ''; Content = $true; ChatDemo = $true; Input = @('capabilities'); WaitMs = 3000; Desc = 'Merged MCP servers + skills panel opened from the toolbar' },
  @{ Name = 'chat-mcp-light'; Tab = 'chat'; Settings = $false; Theme = 'light'; Cmd = ''; Content = $true; ChatDemo = $true; Input = @('capabilities'); WaitMs = 3000; Desc = 'Merged MCP servers + skills panel opened from the toolbar (light)' },
  @{ Name = 'bots-automations'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'automations'; BotsRich = $true; WaitMs = 4000; Desc = 'Bots Automations workspace (light, rich fixture)' },
  @{ Name = 'bots-automations-dark'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; BotsTab = 'automations'; BotsRich = $true; WaitMs = 4000; Desc = 'Bots Automations workspace (dark, rich fixture)' },
  @{ Name = 'bots-items'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'items'; BotsRich = $true; WaitMs = 4000; Desc = 'Bots Items workspace (light, rich fixture)' },
  @{ Name = 'bots-items-dark'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; BotsTab = 'items'; BotsRich = $true; WaitMs = 4000; Desc = 'Bots Items workspace (dark, rich fixture)' },
  @{ Name = 'bots-items-detail'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'items'; BotsItem = 'item_need'; BotsRich = $true; WaitMs = 4000; Desc = 'Bots Items workspace with an expanded item (light)' },
  @{ Name = 'bots-automations-list'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'automations'; BotsRich = $true; Input = @('scroll'); WaitMs = 4000; Desc = 'Bots Automations list + run history (light, scrolled)' },
  @{ Name = 'bots-automations-list-dark'; Tab = 'bots'; Settings = $false; Theme = 'dark'; Cmd = ''; BotsTab = 'automations'; BotsRich = $true; Input = @('scroll'); WaitMs = 4000; Desc = 'Bots Automations list + run history (dark, scrolled)' },
  @{ Name = 'bots-items-list'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'items'; BotsRich = $true; Input = @('scroll'); WaitMs = 4000; Desc = 'Bots Items groups and cards (light, scrolled)' },
  @{ Name = 'bots-items-detail-scrolled'; Tab = 'bots'; Settings = $false; Theme = 'light'; Cmd = ''; BotsTab = 'items'; BotsItem = 'item_need'; BotsRich = $true; Input = @('scroll'); WaitMs = 4000; Desc = 'Bots Items expanded detail panel (light, scrolled)' }
)
if (-not [string]::IsNullOrWhiteSpace($Only)) {
  $wanted = $Only.Split(',') | ForEach-Object { $_.Trim().ToLowerInvariant() }
  $shots = $shots | Where-Object { $wanted -contains $_.Name.ToLowerInvariant() }
}

$results = New-Object System.Collections.Generic.List[object]
$exitCode = 0
try {
  foreach ($shot in $shots) {
    $name = $shot.Name
    $dataDir = Join-Path $tempRoot ("shots\" + $name + "\data")
    New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
    $chatSessions = $shot.ContainsKey('ChatSessions') -and $shot.ChatSessions
    Write-FixtureWorkspace -dataDir $dataDir -theme $shot.Theme -ChatSessions:$chatSessions
    if ($shot.ContainsKey('Threads') -and $shot.Threads) { Write-FixtureTaskThreads -dataDir $dataDir }
    $proc = $null
    $finalPath = Join-Path $out ($name + '.png')
    $tmpPath = Join-Path $out ($name + '.tmp.png')
    try {
      $env:MT_USER_DATA_DIR = $dataDir
      $env:MT_DAEMON_EXE = $daemonExe
      $env:MT_GPUI_E2E_FIXTURE = '1'
      $env:MT_GPUI_E2E_TAB = $shot.Tab
      if ($shot.Settings) { $env:MT_GPUI_E2E_SETTINGS = '1' } else { Remove-Item Env:MT_GPUI_E2E_SETTINGS -ErrorAction SilentlyContinue }
      if (-not [string]::IsNullOrWhiteSpace($shot.Cmd)) { $env:MT_GPUI_E2E_TERMINAL_CMD = $shot.Cmd } else { Remove-Item Env:MT_GPUI_E2E_TERMINAL_CMD -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('Content') -and $shot.Content) { $env:MT_GPUI_E2E_FIXTURE_CONTENT = '1' } else { Remove-Item Env:MT_GPUI_E2E_FIXTURE_CONTENT -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('Threads') -and $shot.Threads) { $env:MT_GPUI_E2E_FIXTURE_TASK_THREADS = '1' } else { Remove-Item Env:MT_GPUI_E2E_FIXTURE_TASK_THREADS -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('TaskThreadChat') -and $shot.TaskThreadChat) {
        $taskRoot = Join-Path $tempRoot ("shots\" + $name)
        $taskCwd = Join-Path $projectsRoot 'atlas-shell'
        Write-FixtureTaskTranscript -shotRoot $taskRoot
        $env:MT_GPUI_E2E_FIXTURE_TASK_CWD = $taskCwd
        $env:MT_GPUI_E2E_OPEN_BOT_THREAD = 'bot_alpha|conv-wrk-e2e-a'
        $env:MT_GPUI_E2E_HEADLESS_WORKER = "orch-wrk-e2e-a|wrk-e2e-a|conv-wrk-e2e-a|$taskCwd"
      } else {
        Remove-Item Env:MT_GPUI_E2E_FIXTURE_TASK_CWD -ErrorAction SilentlyContinue
        Remove-Item Env:MT_GPUI_E2E_OPEN_BOT_THREAD -ErrorAction SilentlyContinue
        Remove-Item Env:MT_GPUI_E2E_HEADLESS_WORKER -ErrorAction SilentlyContinue
      }
      if ($shot.ContainsKey('WorkingOn') -and $shot.WorkingOn) { $env:MT_GPUI_E2E_FIXTURE_WORKING_ON = '1' } else { Remove-Item Env:MT_GPUI_E2E_FIXTURE_WORKING_ON -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('ChatDemo') -and $shot.ChatDemo) { $env:MT_GPUI_E2E_CHAT_DEMO = '1' } else { Remove-Item Env:MT_GPUI_E2E_CHAT_DEMO -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('ChatSheet') -and $shot.ChatSheet) { $env:MT_GPUI_E2E_CHAT_SHEET = '1' } else { Remove-Item Env:MT_GPUI_E2E_CHAT_SHEET -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('Visual') -and $shot.Visual) { $env:MT_GPUI_E2E_VISUAL = '1' } else { Remove-Item Env:MT_GPUI_E2E_VISUAL -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('BotsTab') -and -not [string]::IsNullOrWhiteSpace($shot.BotsTab)) { $env:MT_GPUI_E2E_BOTS_TAB = $shot.BotsTab } else { Remove-Item Env:MT_GPUI_E2E_BOTS_TAB -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('BotsItem') -and -not [string]::IsNullOrWhiteSpace($shot.BotsItem)) { $env:MT_GPUI_E2E_BOTS_ITEM = $shot.BotsItem } else { Remove-Item Env:MT_GPUI_E2E_BOTS_ITEM -ErrorAction SilentlyContinue }
      if ($shot.ContainsKey('BotsRich') -and $shot.BotsRich) { $env:MT_GPUI_E2E_BOTS_RICH = '1' } else { Remove-Item Env:MT_GPUI_E2E_BOTS_RICH -ErrorAction SilentlyContinue }
      Remove-Item Env:MT_GPUI_E2E_CHAT_ECHO -ErrorAction SilentlyContinue
      Remove-Item Env:MT_GPUI_E2E_TRACE -ErrorAction SilentlyContinue
      Remove-Item Env:MT_HEADLESS -ErrorAction SilentlyContinue
      if ($shot.ContainsKey('PiSessions') -and $shot.PiSessions) {
        $piDir = Join-Path $tempRoot ("shots\" + $name + "\pi-sessions")
        $piProj = Join-Path $piDir 'fixture'
        New-Item -ItemType Directory -Path $piProj -Force | Out-Null
        $atlasCwd = Join-Path $projectsRoot 'atlas-shell'
        $piHead = [ordered]@{ type = 'session'; id = 'fixture-resume-session'; cwd = $atlasCwd } | ConvertTo-Json -Compress
        $piMsg = [ordered]@{ type = 'message'; message = [ordered]@{ role = 'user'; content = 'Resume fixture conversation' } } | ConvertTo-Json -Compress
        $piFile = Join-Path $piProj 'fixture-resume-session.jsonl'
        [IO.File]::WriteAllText($piFile, ($piHead + "`n" + $piMsg + "`n"), [Text.UTF8Encoding]::new($false))
        $env:PI_CODING_AGENT_SESSION_DIR = $piDir
      } else {
        Remove-Item Env:PI_CODING_AGENT_SESSION_DIR -ErrorAction SilentlyContinue
      }
      if ($shot.ContainsKey('TaskThreadChat') -and $shot.TaskThreadChat) {
        $env:PI_CODING_AGENT_SESSION_DIR = Join-Path (Join-Path $tempRoot ("shots\" + $name)) 'pi-sessions'
      }

      $proc = Start-Process -FilePath $appExe -PassThru
      $deadline = (Get-Date).AddSeconds(25)
      $hwnd = [IntPtr]::Zero
      while ((Get-Date) -lt $deadline) {
        $proc.Refresh()
        if ($proc.HasExited) { throw "app exited early with code $($proc.ExitCode)" }
        [MtWin32Cap]::HideConsole([uint32]$proc.Id)
        $hwnd = [MtWin32Cap]::FindGpuiWindow([uint32]$proc.Id)
        if ($hwnd -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 150
      }
      if ($hwnd -eq [IntPtr]::Zero) { throw 'GPUI window (Zed::Window) never appeared' }

      $captureHwnd = $hwnd
      if ($shot.ContainsKey('Window') -and $shot.Window -eq 'preview') {
        $previewHwnd = [IntPtr]::Zero
        $previewDeadline = (Get-Date).AddSeconds(15)
        while ((Get-Date) -lt $previewDeadline) {
          $proc.Refresh()
          if ($proc.HasExited) { throw "app exited early with code $($proc.ExitCode)" }
          [MtWin32Cap]::HideConsole([uint32]$proc.Id)
          $previewHwnd = [MtWin32Cap]::FindGpuiWindowByTitle([uint32]$proc.Id, 'Visual Preview')
          if ($previewHwnd -ne [IntPtr]::Zero) { break }
          Start-Sleep -Milliseconds 200
        }
        if ($previewHwnd -eq [IntPtr]::Zero) { throw 'Visual Preview window never appeared' }
        $captureHwnd = $previewHwnd
      }

      Start-Sleep -Milliseconds $shot.WaitMs
      if ($shot.ContainsKey('Input')) {
        [void][MtWin32Cap]::ShowWindow($captureHwnd, 9)
        [void][MtWin32Cap]::SetForegroundWindow($captureHwnd)
        Start-Sleep -Milliseconds 250
        $inRect = New-Object MtWin32Cap+RECT
        [void][MtWin32Cap]::GetWindowRect($captureHwnd, [ref]$inRect)
        $inW = $inRect.Right - $inRect.Left
        $inH = $inRect.Bottom - $inRect.Top
        foreach ($action in $shot.Input) {
          [void][MtWin32Cap]::ShowWindow($captureHwnd, 9)
          [void][MtWin32Cap]::SetForegroundWindow($captureHwnd)
          Start-Sleep -Milliseconds 200
          switch ($action) {
            'resume' {
              $cx = $inRect.Left + [int](600 * $inW / 1296)
              $cy = $inRect.Top + [int](752 * $inH / 828)
              [MtWin32Cap]::Click($cx, $cy)
              Start-Sleep -Milliseconds 250
              [MtWin32Cap]::TypeText('/resume')
              Start-Sleep -Milliseconds 250
              [MtWin32Cap]::PressKey(0x0D)
              Start-Sleep -Milliseconds 350
              [MtWin32Cap]::PressKey(0x0D)
              Start-Sleep -Milliseconds 900
            }
            'history' {
              # The toolbar's clock button: same picker as `/resume`.
              $hx = $inRect.Left + [int](1148 * $inW / 1296)
              $hy = $inRect.Top + [int](57 * $inH / 828)
              [MtWin32Cap]::Click($hx, $hy)
              Start-Sleep -Milliseconds 900
            }
            'capabilities' {
              # The merged MCP servers + skills panel (the only MCP entry).
              $mx = $inRect.Left + [int](1226 * $inW / 1296)
              $my = $inRect.Top + [int](57 * $inH / 828)
              [MtWin32Cap]::Click($mx, $my)
              Start-Sleep -Milliseconds 900
            }
            'new-chat' {
              # The `+` closes the title-bar tab strip, right after the last chip.
              $nx = $inRect.Left + [int](290 * $inW / 1296)
              $ny = $inRect.Top + [int](18 * $inH / 828)
              [MtWin32Cap]::Click($nx, $ny)
              Start-Sleep -Milliseconds 1000
            }
            'side-chat' {
              $px = $inRect.Left + [int](1200 * $inW / 1296)
              $py = $inRect.Top + [int](57 * $inH / 828)
              [MtWin32Cap]::Click($px, $py)
              Start-Sleep -Milliseconds 1000
            }
            'scroll' {
              # Wheel over the centre column so page bodies scroll, not sidebars.
              $sx = $inRect.Left + [int](620 * $inW / 1296)
              $sy = $inRect.Top + [int](420 * $inH / 828)
              [MtWin32Cap]::Wheel($sx, $sy, -14)
              Start-Sleep -Milliseconds 700
            }
            'scroll-more' {
              $sx = $inRect.Left + [int](620 * $inW / 1296)
              $sy = $inRect.Top + [int](420 * $inH / 828)
              [MtWin32Cap]::Wheel($sx, $sy, -22)
              Start-Sleep -Milliseconds 700
            }
            'empty-menu' {
              # The `+` an empty project gets where a pane's tab bar would be:
              # the shell and agent menu 0.9.9 kept out of the centred stack.
              $ex = $inRect.Left + [int](287 * $inW / 1296)
              $ey = $inRect.Top + [int](57 * $inH / 828)
              [MtWin32Cap]::Click($ex, $ey)
              Start-Sleep -Milliseconds 500
              # Park the pointer off the button so its tooltip does not cover
              # the first row of the menu it just opened.
              [MtWin32Cap]::SetCursorPos($inRect.Left + [int](900 * $inW / 1296), $inRect.Top + [int](620 * $inH / 828))
              Start-Sleep -Milliseconds 700
            }
          }
        }
        Start-Sleep -Milliseconds 400
      }

      # Wait for two consecutive identical sampled captures so the shot is painted
      # and settled (terminal output, plugin fixture load, theme application).
      $prevSig = $null
      $stable = 0
      $lastSig = $null
      for ($attempt = 0; $attempt -lt 25; $attempt++) {
        $sig = Save-WindowCapture -hwnd $captureHwnd -path $tmpPath
        $lastSig = $sig
        if ($null -ne $prevSig -and $sig.Hash -eq $prevSig.Hash -and $sig.UniqueColors -gt 2) {
          $stable = 2
          break
        }
        $prevSig = $sig
        Start-Sleep -Milliseconds 350
      }
      Move-Item -LiteralPath $tmpPath -Destination $finalPath -Force
      $size = (Get-Item -LiteralPath $finalPath).Length
      $row = [pscustomobject]@{
        Name = $name
        File = $finalPath
        Theme = $shot.Theme
        View = $shot.Desc
        Width = $lastSig.Width
        Height = $lastSig.Height
        Bytes = $size
        AvgLuma = $lastSig.AvgLuma
        UniqueColors = $lastSig.UniqueColors
        MinLuma = $lastSig.MinLuma
        MaxLuma = $lastSig.MaxLuma
        Stable = ($stable -eq 2)
        PrintWindowOk = $lastSig.PrintWindowOk
      }
      $results.Add($row)
      Write-Host ("SHOT {0}: {1}x{2} {3} bytes luma={4} colors={5} stable={6} printWindow={7}" -f $name, $row.Width, $row.Height, $row.Bytes, $row.AvgLuma, $row.UniqueColors, $row.Stable, $row.PrintWindowOk)
    } catch {
      Write-Host ("SHOT {0} FAILED: {1}" -f $name, $_.Exception.Message)
      $exitCode = 1
    } finally {
      if ($null -ne $proc -and -not $proc.HasExited) {
        try { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } catch { }
        try { $proc.WaitForExit(5000) | Out-Null } catch { }
      }
      Stop-PrivateDaemon $dataDir
      [void](Remove-TempDir $dataDir)
      if (Test-Path -LiteralPath $tmpPath) { Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue }
    }
  }
} finally {
  if (Test-Path -LiteralPath $tempRoot) {
    # Any daemon still listed under the temp tree was started by this script.
    Get-ChildItem -Path (Join-Path $tempRoot 'shots') -Recurse -Filter 'daemon.json' -ErrorAction SilentlyContinue | ForEach-Object {
      try {
        $rec = Get-Content -LiteralPath $_.FullName -Raw | ConvertFrom-Json
        if ($rec.pid) { Stop-PrivateDaemon $_.DirectoryName }
      } catch { }
    }
    # One-shot pi probes/agents may briefly outlive the app while holding this
    # run's private temp root as their working directory. Stop only processes
    # whose command line names this script's temp root.
    Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
      Where-Object {
        $_.ProcessId -ne $PID -and $_.CommandLine -and
        $_.CommandLine.IndexOf($tempRoot, [StringComparison]::OrdinalIgnoreCase) -ge 0
      } |
      ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 250
    if (-not (Remove-TempDir $tempRoot)) {
      Write-Host "WARN: could not remove temp root $tempRoot"
      $exitCode = 1
    }
  }
  if (-not [string]::IsNullOrWhiteSpace($WorkspaceRoot)) {
    if ($workspaceRootCreated) {
      if (-not (Remove-TempDir $projectsRoot)) {
        Write-Host "WARN: could not remove workspace root $projectsRoot"
        $exitCode = 1
      }
    } else {
      foreach ($dir in $createdProjectDirs) { [void](Remove-TempDir $dir) }
    }
  }
  foreach ($k in $envKeys) {
    if ($null -eq $savedEnv[$k]) {
      Remove-Item "Env:$k" -ErrorAction SilentlyContinue
    } else {
      [Environment]::SetEnvironmentVariable($k, $savedEnv[$k], 'Process')
    }
  }
}

if ($results.Count -gt 0) {
  Write-Host ''
  Write-Host '| File | View | Theme | Dimensions | Bytes | Avg luma | Sampled colors | Stable |'
  Write-Host '|---|---|---|---|---:|---:|---:|---|'
  foreach ($r in $results) {
    Write-Host ("| {0} | {1} | {2} | {3}x{4} | {5} | {6} | {7} | {8} |" -f (Split-Path -Leaf $r.File), $r.View, $r.Theme, $r.Width, $r.Height, $r.Bytes, $r.AvgLuma, $r.UniqueColors, $r.Stable)
  }
}

if ($exitCode -eq 0) {
  Write-Host 'GPUI_E2E_SCREENSHOTS_PASS'
} else {
  Write-Host 'GPUI_E2E_SCREENSHOTS_FAIL'
}
exit $exitCode
