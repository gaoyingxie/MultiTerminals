# Bump the one version that the manifests and READMEs have to agree on.
#
#   ..\bump-version.bat                 # +0.01: 0.7.7 -> 0.7.8, 0.7.9 -> 0.8.0
#   ..\bump-version.bat --dry-run       # print the edits, write nothing
#   ..\bump-version.bat 1.0.0           # set an explicit version
#
# Driven by ..\bump-version.bat; call that unless you are already in a shell.
#
# WHY DECIMAL, NOT semver patch+1. The version is read as a three-part decimal
# number, so 0.7.9 + 0.01 rolls into 0.8.0 and the last part never grows a second
# digit. That is what "+0.01" means here; `-Version` exists for the cases the
# rule does not cover (a 1.0.0, a jump past a rewrite).
#
# WHY THESE FILES. `scripts/sync-npm-package.mjs` refuses to pack while
# package.json / src-tauri/Cargo.toml / src-tauri/crates/mt-gpui-app/Cargo.toml
# disagree, so bumping one of them alone is a release that cannot be built.
# npm/package.json is the manifest that is actually published, and it carries its
# own copy. mt-gpui-shell and mt-core carry the version the update check and
# runtime report, and src-tauri/Cargo.lock holds all four package versions: cargo
# writes them back on the next build, so leaving them alone turns one bump into
# two unrelated diffs.
#
# All or nothing. Every pattern is matched and counted before a single byte is
# written, so a failed run cannot leave a half-bumped tree behind: the failure
# mode that matters, because the three-manifest check only fires at pack time.
#
# README.md and README.zh-CN.md name the current installer and checksum files,
# so both are updated here as well. npm/CHANGELOG.md is history and is not
# touched. Changing the version is the whole job: the changelog entry, the
# commit and the build stay human steps.

[CmdletBinding()]
param(
  [string] $Version,
  [switch] $DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# One message instead of a PowerShell stack trace. Both things that throw here
# are user-facing: a malformed or already-current version, and a manifest that
# disagrees with the others. The second one is the failure this script exists
# to make visible, so it must read like a sentence, not like a parser dump.
trap {
  Write-Host ''
  Write-Host "  $($_.Exception.Message)" -ForegroundColor Red
  exit 1
}

# $PSScriptRoot is scripts\ while the manifests live one level up.
$root = Split-Path -Parent $PSScriptRoot

function Read-JsonVersion([string] $path) {
  $text = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
  $match = [regex]::Match($text, '(?m)^\s*"version"\s*:\s*"(\d+\.\d+\.\d+)"')
  if (-not $match.Success) { throw "no top-level `"version`" field in $path" }
  return $match.Groups[1].Value
}

# 0.7.7 -> 0.7.8, 0.7.9 -> 0.8.0, 0.9.9 -> 1.0.0.
function Add-Hundredth([string] $current) {
  $parts = $current.Split('.')
  $major = [int] $parts[0]
  $minor = [int] $parts[1]
  $patch = [int] $parts[2]
  if ($patch -ge 9) {
    $patch = 0
    $minor += 1
  } else {
    $patch += 1
  }
  if ($minor -ge 10) {
    $minor = 0
    $major += 1
  }
  return "$major.$minor.$patch"
}

$packagePath = Join-Path $root 'package.json'
$old = Read-JsonVersion $packagePath
$new = if ($Version) { $Version } else { Add-Hundredth $old }

if ($new -notmatch '^\d+\.\d+\.\d+$') {
  throw "'$new' is not a three-part version like 1.0.0"
}
if ($new -eq $old) {
  throw "already at $old; nothing to bump"
}

# [regex]::Escape because the dots are wildcards: 0.7.7 would otherwise match
# any 0x7x7 text. Every pattern captures the text around the old version so each
# edit can check that it matched exactly once and leave the rest of the file alone.
$escaped = [regex]::Escape($old)
$json = '(?m)^(\s*"version"\s*:\s*")' + $escaped + '"'
$cargo = '(?m)(\[package\][\s\S]*?^\s*version\s*=\s*")' + $escaped + '"'
$manifestReplacement = '${1}' + $new + '"'
$readmeReplacement = '${1}' + $new + '${2}'
$installerPattern = '(MultiTerminals_)' + $escaped + '(_x64-setup\.exe)'
$checksumPattern = '(SHA256-)' + $escaped + '(\.txt)'
$edits = @(
  @{ File = 'package.json';                              Pattern = $json;              Replacement = $manifestReplacement }
  @{ File = 'npm/package.json';                          Pattern = $json;              Replacement = $manifestReplacement }
  @{ File = 'src-tauri/Cargo.toml';                      Pattern = $cargo;             Replacement = $manifestReplacement }
  @{ File = 'src-tauri/crates/mt-gpui-app/Cargo.toml';   Pattern = $cargo;             Replacement = $manifestReplacement }
  @{ File = 'src-tauri/crates/mt-gpui-shell/Cargo.toml'; Pattern = $cargo;             Replacement = $manifestReplacement }
  @{ File = 'src-tauri/crates/mt-core/Cargo.toml';       Pattern = $cargo;             Replacement = $manifestReplacement }
  @{ File = 'src-tauri/Cargo.lock'; Pattern = '(name = "multiterminals"\r?\nversion = ")' + $escaped + '"'; Replacement = $manifestReplacement }
  @{ File = 'src-tauri/Cargo.lock'; Pattern = '(name = "mt-core"\r?\nversion = ")' + $escaped + '"'; Replacement = $manifestReplacement }
  @{ File = 'src-tauri/Cargo.lock'; Pattern = '(name = "mt-gpui-app"\r?\nversion = ")' + $escaped + '"'; Replacement = $manifestReplacement }
  @{ File = 'src-tauri/Cargo.lock'; Pattern = '(name = "mt-gpui-shell"\r?\nversion = ")' + $escaped + '"'; Replacement = $manifestReplacement }
  @{ File = 'README.md';          Pattern = $installerPattern; Replacement = $readmeReplacement }
  @{ File = 'README.md';          Pattern = $checksumPattern;  Replacement = $readmeReplacement }
  @{ File = 'README.zh-CN.md';    Pattern = $installerPattern; Replacement = $readmeReplacement }
  @{ File = 'README.zh-CN.md';    Pattern = $checksumPattern;  Replacement = $readmeReplacement }
)
$pending = @()
$byFile = [ordered]@{}

foreach ($edit in $edits) {
  $key = $edit.File
  if (-not $byFile.Contains($key)) {
    $path = Join-Path $root $key
    if (-not (Test-Path -LiteralPath $path)) { throw "missing: $key" }
    $byFile[$key] = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
  }
  $text = $byFile[$key]
  $regex = [regex]::new($edit.Pattern)
  $matches = $regex.Matches($text)
  if ($matches.Count -ne 1) {
    throw "${key}: expected exactly one $old for $($edit.Pattern), found $($matches.Count); another file may say a different version"
  }
  $byFile[$key] = $regex.Replace($text, $edit.Replacement, 1)
}

foreach ($key in $byFile.Keys) {
  $pending += [pscustomobject]@{
    File    = $key
    Path    = Join-Path $root $key
    Updated = $byFile[$key]
  }
}

Write-Host ''
Write-Host "  MultiTerminals version  $old -> $new"
Write-Host ''
foreach ($item in $pending) {
  Write-Host "  $($item.File)"
}

if ($DryRun) {
  Write-Host ''
  Write-Host '  Dry run: nothing written.'
  exit 0
}

# UTF-8 without BOM, the encoding Node writes these manifests in. PowerShell's
# Set-Content would add a BOM on 5.1 and silently change all five files.
$utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
foreach ($item in $pending) {
  [IO.File]::WriteAllText($item.Path, $item.Updated, $utf8)
}

Write-Host ''
Write-Host '  Version manifests updated. Nothing is built, committed or published.'
Write-Host "  Next: npm run typecheck, then git commit -am `"chore(release): $new`""
exit 0
