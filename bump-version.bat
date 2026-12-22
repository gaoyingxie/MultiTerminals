@echo off
setlocal EnableExtensions

rem One-click version bump for MultiTerminals.
rem
rem   bump-version.bat               add 0.01: 0.7.7 -> 0.7.8, 0.7.9 -> 0.8.0
rem   bump-version.bat --dry-run     print the edits, write nothing
rem   bump-version.bat 1.0.0         set an explicit version
rem   bump-version.bat --no-pause    do not wait for a key at the end
rem
rem It rewrites the version only, in the files that have to agree:
rem package.json, npm\package.json, src-tauri\Cargo.toml,
rem src-tauri\crates\mt-gpui-app\Cargo.toml, mt-gpui-shell and mt-core
rem Cargo.toml plus their entries in src-tauri\Cargo.lock, and the installer
rem filenames in README.md and README.zh-CN.md. Nothing is built, committed or
rem published: the changelog, commit and build stay manual steps.
rem
rem The edits live in scripts\bump-version.ps1: a .bat cannot read a JSON field
rem or rewrite a Cargo manifest, and PowerShell 5.1 is the one scripting host
rem present on every Windows box. scripts\ already holds two .ps1 files that
rem the wrappers call the same way.

rem Every argument is parsed below, including --no-pause when it is not first.
rem %~dp0 is this file's own directory, with a trailing backslash. /d also
rem switches drive, which matters because the project can live off C:.
cd /d "%~dp0"

title MultiTerminals - bump version

where powershell.exe >nul 2>nul
if errorlevel 1 (
  echo.
  echo   powershell.exe was not found on PATH.
  echo   Windows always ships it; something removed it from the PATH.
  echo.
  call :wait
  exit /b 1
)

if not exist "scripts\bump-version.ps1" (
  echo.
  echo   scripts\bump-version.ps1 is missing next to this file.
  echo   Expected it in: %CD%
  echo.
  call :wait
  exit /b 1
)

set "ARG_VERSION="
set "NOPAUSE="
set "DRY="

:parse_args
if "%~1"=="" goto args_done
if /i "%~1"=="--no-pause" (
  set "NOPAUSE=1"
  shift
  goto parse_args
)
if /i "%~1"=="--dry-run" (
  set "DRY=1"
  shift
  goto parse_args
)
if /i "%~1"=="--help" goto usage
if /i "%~1"=="-h" goto usage
if /i "%~1"=="/?" goto usage
rem Anything else is a version. The format check is in the .ps1, so an empty
rem or malformed argument fails once, with the same message the validator owns.
set "ARG_VERSION=%~1"
shift
goto parse_args

:args_done
set "PS_ARGS="
if defined DRY set "PS_ARGS=%PS_ARGS% -DryRun"
if defined ARG_VERSION set "PS_ARGS=%PS_ARGS% -Version "%ARG_VERSION%""

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\bump-version.ps1"%PS_ARGS%
set "code=%ERRORLEVEL%"

if not "%code%"=="0" (
  echo.
  echo   Version bump failed with exit code %code%.
  echo   No file was written: every edit is checked before the first one lands.
  echo.
  call :wait
  exit /b %code%
)

call :wait
exit /b 0

:usage
echo.
echo   Usage:
echo     bump-version.bat               add 0.01 (0.7.7 -^> 0.7.8, 0.7.9 -^> 0.8.0)
echo     bump-version.bat ^<version^>     set an explicit version, e.g. 1.0.0
echo     bump-version.bat --dry-run     print the edits without writing them
echo     bump-version.bat --no-pause    skip the final "press any key"
echo.
echo   Files touched: package.json, npm\package.json, src-tauri\Cargo.toml,
echo   src-tauri\crates\mt-gpui-app\Cargo.toml, mt-gpui-shell/Cargo.toml,
echo   mt-core/Cargo.toml, src-tauri\Cargo.lock, README.md, README.zh-CN.md.
echo.
call :wait
exit /b 0

:wait
if not defined NOPAUSE pause
exit /b 0
