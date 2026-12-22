@echo off
setlocal EnableExtensions

rem One-click packaging for MultiTerminals.
rem
rem Double-click this file: it runs `npm run build`, which builds the GPUI
rem release app, the daemon and the standalone NSIS installer, then
rem copies the installer plus SHA256-<version>.txt into release/.
rem
rem Pass --no-pause to skip the final "press any key" (useful from scripts).

if /i "%~1"=="--no-pause" set "NOPAUSE=1"

rem %~dp0 is this file's own directory, with a trailing backslash. /d also
rem switches drive, which matters because the project lives on G:.
cd /d "%~dp0"

title MultiTerminals - package

where npm.cmd >nul 2>nul
if errorlevel 1 (
  echo.
  echo   npm was not found on PATH.
  echo.
  echo   Install Node.js 22.12 or newer from https://nodejs.org/ and try again.
  echo.
  call :wait
  exit /b 1
)

where node.exe >nul 2>nul
if errorlevel 1 (
  echo.
  echo   node was not found on PATH, even though npm was.
  echo   Reinstall Node.js from https://nodejs.org/ and try again.
  echo.
  call :wait
  exit /b 1
)

rem rustup puts cargo's shims in %USERPROFILE%\.cargo\bin. The installer adds that
rem to the user PATH, so a shell started from Explorer normally has it — but not
rem always, and "cargo is not recognized" from a packaging script is a confusing
rem way to find that out. Added rather than checked, so the check below is about
rem cargo really being there.
set "PATH=%PATH%;%USERPROFILE%\.cargo\bin"

where cargo.exe >nul 2>nul
if errorlevel 1 (
  echo.
  echo   cargo was not found on PATH, and the installer cannot be built without it.
  echo.
  echo   Install the Rust toolchain from https://rustup.rs/ and try again.
  echo   ^(Expected the shims in %USERPROFILE%\.cargo\bin.^)
  echo.
  call :wait
  exit /b 1
)

if not exist "package.json" (
  echo.
  echo   package.json is missing next to this file.
  echo   Expected it in: %CD%
  echo.
  call :wait
  exit /b 1
)

echo.
echo   Packaging MultiTerminals...
echo   This builds the GPUI release app, the daemon and the NSIS installer.
echo   The first build takes several minutes; later ones are faster. The
echo   installer is written to release\ when the build succeeds.
echo.

rem `call` matters: without it, control never returns to this script and the
rem checks below would never run.
call npm.cmd run build
set "code=%ERRORLEVEL%"

if not "%code%"=="0" (
  echo.
  echo   Build failed with exit code %code%. release\ was not updated.
  echo   Read the messages above for the cause.
  echo.
  call :wait
  exit /b %code%
)

rem Newest installer first; this run's artifact was copied in just now.
set "INSTALLER="
for /f "delims=" %%f in ('dir /b /o-d "release\MultiTerminals_*_x64-setup.exe" 2^>nul') do if not defined INSTALLER set "INSTALLER=%%f"

if not defined INSTALLER (
  echo.
  echo   The build succeeded, but release\ has no installer for this version.
  echo   Inspect scripts\collect-release.mjs.
  echo.
  call :wait
  exit /b 1
)

for /f "tokens=2 delims=_" %%v in ("%INSTALLER%") do set "VERSION=%%v"

echo.
echo   Package ready:
echo     %CD%\release\%INSTALLER%
for %%f in ("release\%INSTALLER%") do echo     %%~zf bytes
if exist "release\SHA256-%VERSION%.txt" (
  echo     %CD%\release\SHA256-%VERSION%.txt
  type "release\SHA256-%VERSION%.txt"
) else (
  echo   Warning: release\SHA256-%VERSION%.txt is missing.
)
echo.
echo   The installer is NOT installed; it is only written to release\.
echo.
call :wait
exit /b 0

:wait
if not defined NOPAUSE pause
exit /b 0
