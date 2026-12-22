@echo off
setlocal EnableExtensions

rem One-click npm publish for MultiTerminals.
rem
rem   publish-npm.bat             preflight, confirm, then publish
rem   publish-npm.bat --yes       skip the confirmation prompt (automation)
rem   publish-npm.bat --build     run package-release.bat when the installer is missing
rem   publish-npm.bat --no-pause  do not wait for a key at the end
rem
rem Publishing is irreversible: npm will not let a published version be replaced.
rem The actual work is `npm run release:npm:publish`, which packs npm/, checks that
rem the tarball carries no source and exactly one current-version installer, installs
rem it into a throwaway prefix and runs the CLI before calling `npm publish`.

set "ASSUME_YES="
set "BUILD_FIRST="
set "NOPAUSE="
set "USAGE_BAD="

:parse_args
if "%~1"=="" goto args_done
if /i "%~1"=="--yes" (
  set "ASSUME_YES=1"
  shift
  goto parse_args
)
if /i "%~1"=="-y" (
  set "ASSUME_YES=1"
  shift
  goto parse_args
)
if /i "%~1"=="--build" (
  set "BUILD_FIRST=1"
  shift
  goto parse_args
)
if /i "%~1"=="--no-pause" (
  set "NOPAUSE=1"
  shift
  goto parse_args
)
if /i "%~1"=="--help" goto usage
if /i "%~1"=="-h" goto usage
if /i "%~1"=="/?" goto usage
echo   Unknown option: %~1
set "USAGE_BAD=1"
goto usage

:args_done
cd /d "%~dp0"
title MultiTerminals - publish npm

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

if not exist "package.json" (
  echo.
  echo   package.json is missing next to this file.
  echo   Expected it in: %CD%
  echo.
  call :wait
  exit /b 1
)

set "VERSION="
for /f "delims=" %%v in ('node -p "JSON.parse(require('fs').readFileSync('package.json','utf8')).version"') do set "VERSION=%%v"
if not defined VERSION (
  echo.
  echo   Could not read the version from package.json.
  echo.
  call :wait
  exit /b 1
)

set "INSTALLER_NAME=MultiTerminals_%VERSION%_x64-setup.exe"

if not exist "release\%INSTALLER_NAME%" (
  if defined BUILD_FIRST (
    echo.
    echo   release\%INSTALLER_NAME% is missing; building it first...
    echo.
    call "%~dp0package-release.bat" --no-pause
    if errorlevel 1 (
      echo.
      echo   Packaging failed; nothing was published.
      echo.
      call :wait
      exit /b 1
    )
  )
)

if not exist "release\%INSTALLER_NAME%" (
  echo.
  echo   release\%INSTALLER_NAME% is missing.
  echo.
  echo   Run package-release.bat first, or retry with --build to package now.
  echo.
  call :wait
  exit /b 1
)

set "EXPECTED_HASH="
if exist "release\SHA256-%VERSION%.txt" (
  for /f "tokens=1" %%h in ('type "release\SHA256-%VERSION%.txt"') do if not defined EXPECTED_HASH set "EXPECTED_HASH=%%h"
)
if not defined EXPECTED_HASH (
  echo.
  echo   release\SHA256-%VERSION%.txt is missing or empty.
  echo   Re-run package-release.bat so the installer and manifest are written together.
  echo.
  call :wait
  exit /b 1
)

set "ACTUAL_HASH="
for /f "delims=" %%h in ('node -p "require('crypto').createHash('sha256').update(require('fs').readFileSync('release/%INSTALLER_NAME%')).digest('hex')"') do set "ACTUAL_HASH=%%h"
if /i not "%ACTUAL_HASH%"=="%EXPECTED_HASH%" (
  echo.
  echo   SHA256 mismatch for release\%INSTALLER_NAME%:
  echo     manifest: %EXPECTED_HASH%
  echo     actual:   %ACTUAL_HASH%
  echo   Re-run package-release.bat; never publish an installer you cannot verify.
  echo.
  call :wait
  exit /b 1
)

set "NPM_USER="
for /f "delims=" %%u in ('npm.cmd whoami 2^>nul') do set "NPM_USER=%%u"
if not defined NPM_USER (
  echo.
  echo   npm is not logged in on this machine.
  echo   Run `npm login` once, then retry. npm may still ask for a 2FA code when publishing.
  echo.
  call :wait
  exit /b 1
)

set "REGISTRY="
for /f "delims=" %%r in ('npm.cmd config get registry 2^>nul') do set "REGISTRY=%%r"
if not defined REGISTRY set "REGISTRY=https://registry.npmjs.org/"

set "ON_NPM="
for /f "delims=" %%p in ('npm.cmd view multi-terminals@%VERSION% version 2^>nul') do set "ON_NPM=%%p"
if /i "%ON_NPM%"=="%VERSION%" (
  echo.
  echo   multi-terminals@%VERSION% is already published at %REGISTRY%.
  echo   Bump package.json, src-tauri/Cargo.toml and src-tauri/crates/mt-gpui-app/Cargo.toml first.
  echo.
  call :wait
  exit /b 1
)

echo.
echo   Ready to publish:
echo     package:   multi-terminals@%VERSION%
echo     installer: %CD%\release\%INSTALLER_NAME%
echo     sha256:    %ACTUAL_HASH%
echo     registry:  %REGISTRY%
echo     account:   %NPM_USER%
echo.
if defined ASSUME_YES goto publish

set "ANSWER="
set /p "ANSWER=Publish multi-terminals@%VERSION% now? [y/N] "
if /i "%ANSWER%"=="y" goto publish
if /i "%ANSWER%"=="yes" goto publish
echo.
echo   Cancelled; nothing was published.
echo.
call :wait
exit /b 0

:publish
echo.
echo   Packing, verifying and publishing...
echo.
call npm.cmd run release:npm:publish
set "code=%ERRORLEVEL%"

if not "%code%"=="0" (
  echo.
  echo   Publish failed with exit code %code%. The npm output above says why.
  echo   Common causes: E401/E403 login or token scope; EOTP 2FA code when npm asks;
  echo   EPUBLISHCONFLICT version already exists; missing or mismatched installer.
  echo.
  call :wait
  exit /b %code%
)

echo.
echo   Published multi-terminals@%VERSION%
echo     https://www.npmjs.com/package/multi-terminals/v/%VERSION%
echo     npm i -g multi-terminals@%VERSION%
echo.
call :wait
exit /b 0

:usage
echo.
echo   Usage: publish-npm.bat [--yes] [--build] [--no-pause]
echo.
echo     --yes       skip the publish confirmation prompt
echo     --build     run package-release.bat if release\ lacks the installer
echo     --no-pause  do not wait for a key at the end
echo     --help      show this help
echo.
if defined USAGE_BAD (
  call :wait
  exit /b 1
)
exit /b 0

:wait
if not defined NOPAUSE pause
exit /b 0
