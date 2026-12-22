@echo off
setlocal

rem One-click launcher for development.
rem
rem Double-click this file (or pin it), and it builds + runs the GPUI desktop shell
rem in the project directory (cargo run -p multiterminals). Everything below exists to keep the console
rem window readable: without the pause, a failure scrolls past and the window
rem closes before you can read it, and without the cd the working directory
rem depends on where you happened to launch it from.

rem %~dp0 is this file's own directory, with a trailing backslash. /d also
rem switches drive, which matters because the project lives on G:.
cd /d "%~dp0"

title MultiTerminals - dev

where npm.cmd >nul 2>nul
if errorlevel 1 (
  echo.
  echo   npm was not found on PATH.
  echo.
  echo   Install Node.js 22.12 or newer from https://nodejs.org/ and try again.
  echo.
  pause
  exit /b 1
)

rem rustup puts cargo's shims in %USERPROFILE%\.cargo\bin. The installer adds that
rem to the user PATH, so a shell started from Explorer normally has it — but not
rem always (a PATH edited after this console's parent process started, for one),
rem and "cargo is not recognized" from a launcher that only mentions npm is a
rem confusing way to find that out. Added rather than checked, so the check below
rem is about cargo really being there.
set "PATH=%PATH%;%USERPROFILE%\.cargo\bin"

where cargo.exe >nul 2>nul
if errorlevel 1 (
  echo.
  echo   cargo was not found on PATH, and the shell cannot be built without it.
  echo.
  echo   Install the Rust toolchain from https://rustup.rs/ and try again.
  echo   ^(Expected the shims in %USERPROFILE%\.cargo\bin.^)
  echo.
  pause
  exit /b 1
)

if not exist "package.json" (
  echo.
  echo   package.json is missing next to this file.
  echo   Expected it in: %CD%
  echo.
  pause
  exit /b 1
)

where node.exe >nul 2>nul
if errorlevel 1 (
  echo.
  echo   node was not found on PATH, even though npm was.
  echo.
  pause
  exit /b 1
)

rem Dev gets a data directory of its own. The shell allows ONE instance per data
rem directory (src-tauri/crates/mt-core/src/single_instance.rs), and dev used to take
rem the default profile — the same one the installed app uses. With MultiTerminals
rem already running, a dev launch found that profile claimed, asked the existing
rem window to come forward and exited 0. The separate profile also keeps a dev
rem session from overwriting the real workspace.json and settings.
rem
rem Left alone when MT_USER_DATA_DIR is already set, so `set MT_USER_DATA_DIR=...`
rem in a cmd window is still how you point dev at some other profile.
if "%MT_USER_DATA_DIR%"=="" set "MT_USER_DATA_DIR=%~dp0.cache\dev-profile"

echo.
echo   Starting MultiTerminals in dev mode...
echo   The app window opens on its own. Close it (or press Ctrl+C here) to stop.
echo   Closing THIS console window also stops the app.
echo.
echo   The first run compiles the Rust dependencies and takes a few minutes;
echo   after that it is a few seconds. Re-run this file to pick up UI edits;
echo   terminals survive because they live in the separate daemon.
echo.
echo   Data directory: %MT_USER_DATA_DIR%
echo   That is the dev profile: its projects, tabs and settings are separate from
echo   the installed app's, so both can be open at once. Delete the directory to
echo   start dev over from nothing.
echo.

rem An empty workspace is a window with an empty sidebar, and the first launch of
rem a fresh profile has nothing at all. Seed this checkout once; the script refuses
rem to overwrite anything that is already there, so this only ever runs the first
rem time. A seed failure is not fatal: the app still starts.
if not exist "%MT_USER_DATA_DIR%\workspace.json" (
  echo   Seeding a dev workspace...
  call node.exe "scripts\seed-dev-state.mjs" --dir "%MT_USER_DATA_DIR%"
  echo.
)

rem `call` matters: without it, control never returns to this script and the
rem error check below would never run.
call cargo.exe run -p multiterminals --manifest-path src-tauri\Cargo.toml
set "code=%ERRORLEVEL%"

echo.
if not "%code%"=="0" (
  echo   The app exited with code %code%. The messages above say why.
) else (
  echo   The app stopped.
  echo.
  echo   If the log above says "another instance owns this workspace", a window on
  echo   this profile is already open: bring it up from the taskbar, or close it and
  echo   start again. The data directory is printed above.
)
echo.
pause
endlocal
