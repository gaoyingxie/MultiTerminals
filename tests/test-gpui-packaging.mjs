// Invariants for the production GPUI NSIS packaging path (Phase 5 cutover, v1.0.0).
// Pure Node: no makensis, no cargo, no network.

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  INSTALL_FILES,
  PRODUCT_NAME,
  installerName,
  nsisString,
  prepareLanguageFile,
  renderDefines,
  versionWithBuild,
} from '../scripts/package-gpui.mjs'

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const read = (...parts) => readFileSync(path.join(projectRoot, ...parts), 'utf8')
const currentVersion = JSON.parse(read('package.json')).version
const escapeRegExp = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
const nsi = read('src-tauri', 'nsis', 'installer.nsi')
const utils = read('src-tauri', 'nsis', 'utils.nsh')
const npmCli = read('npm', 'bin', 'multi-terminals.mjs')

let checks = 0
function check(name, fn) {
  fn()
  checks += 1
  console.log(`ok - ${name}`)
}

check('installer name matches the npm/collect-release contract', () => {
  assert.equal(PRODUCT_NAME, 'MultiTerminals')
  assert.equal(installerName('0.9.9'), 'MultiTerminals_0.9.9_x64-setup.exe')
  assert.equal(installerName('1.0.0'), 'MultiTerminals_1.0.0_x64-setup.exe')
})

check('VIProductVersion uses four numeric components', () => {
  assert.equal(versionWithBuild('0.9.9'), '0.9.9.0')
  assert.equal(versionWithBuild('1.2.3.4'), '1.2.3.4')
  assert.equal(versionWithBuild('1.0.0-beta.1'), '1.0.0.0')
  assert.throws(() => versionWithBuild('1.2'))
  assert.throws(() => versionWithBuild('1.2.3.70000'))
})

check('NSIS define escaping keeps $ literal', () => {
  assert.equal(nsisString('C:\\out\\$dir'), 'C:\\out\\$$dir')
  assert.throws(() => nsisString('bad"quote'))
})

check('renderDefines carries version, staged layout and output path', () => {
  const defines = renderDefines({ version: '0.9.9', outFile: 'C:\\out\\MultiTerminals_0.9.9_x64-setup.exe' })
  assert.match(defines, /!define VERSION "0\.9\.9"/)
  assert.match(defines, /!define VERSIONWITHBUILD "0\.9\.9\.0"/)
  assert.match(defines, /!define MAINBINARYSRCPATH "MultiTerminals\.exe"/)
  assert.match(defines, /!define DAEMONSRCPATH "daemon\.exe"/)
  assert.match(defines, /!define CONPTYDIR "conpty"/)
  assert.match(defines, /!define INSTALLERICON "icon\.ico"/)
  assert.match(defines, /!define OUTFILE "C:\\out\\MultiTerminals_0\.9\.9_x64-setup\.exe"/)
})

check('installed file set matches mt-core runtime and test-install', () => {
  assert.deepEqual(INSTALL_FILES, [
    'MultiTerminals.exe',
    'daemon.exe',
    'conpty/conpty.dll',
    'conpty/OpenConsole.exe',
    'conpty/NOTICE.txt',
  ])
  for (const name of ['conpty.dll', 'OpenConsole.exe', 'NOTICE.txt']) {
    assert.ok(nsi.includes(`/oname=conpty\\${name}`), `installer is missing conpty\\${name}`)
  }
  assert.ok(nsi.includes('/oname=daemon.exe'))
  assert.ok(nsi.includes('/oname=${MAINBINARYNAME}.exe'))
  assert.ok(nsi.includes('WriteUninstaller "$INSTDIR\\uninstall.exe"'))
})

check('template is self-contained (no Tauri CLI render, plugins, or WebView2 bootstrap)', () => {
  assert.ok(nsi.includes('!include "${MT_DEFINES}"'))
  assert.ok(nsi.includes('!include "English.nsh"'))
  assert.ok(nsi.includes('!include "SimpChinese.nsh"'))
  assert.ok(nsi.includes('!include "utils.nsh"'))
  assert.ok(!/nsis_tauri_utils::|!addplugindir|downloadBootstrapper|WEBVIEW2APPGUID|NSISdl/.test(nsi))
  assert.ok(!/nsis_tauri_utils::|!addplugindir/.test(utils))
  assert.ok(utils.includes('tasklist') && utils.includes('taskkill'))
  assert.ok(!/[A-Za-z]:\\/.test(nsi), 'installer.nsi must not contain machine paths')
  assert.ok(!/[A-Za-z]:\\/.test(utils), 'utils.nsh must not contain machine paths')
})

check('installer keeps currentUser registry, shortcuts, silent and /UPDATE contract', () => {
  assert.ok(nsi.includes('RequestExecutionLevel user'))
  assert.ok(nsi.includes('!define INSTALLMODE "currentUser"'))
  assert.ok(nsi.includes('Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${PRODUCTNAME}'))
  assert.ok(['DisplayName', 'DisplayIcon', 'DisplayVersion', 'Publisher', 'InstallLocation', 'UninstallString'].every((key) => nsi.includes(`"${key}"`)))
  assert.ok(nsi.includes('${GetOptions} $CMDLINE "/UPDATE" $UpdateMode'))
  assert.ok(nsi.includes('${If} $UpdateMode = 1'))
  assert.ok(nsi.includes('${If} $UpdateMode <> 1'))
  assert.ok(nsi.includes('${Silent}'))
  assert.ok(nsi.includes('CreateShortcut "$SMPROGRAMS\\${PRODUCTNAME}.lnk"'))
  assert.ok(nsi.includes('CreateShortcut "$DESKTOP\\${PRODUCTNAME}.lnk"'))
  assert.ok(nsi.includes('Function un.onInit'))
  assert.ok(nsi.includes('Section Uninstall'))
})

check('installer waits out a lingering app and retries the main exe replacement', () => {
  assert.ok(utils.includes('kill_loop_${UniqueID}'))
  assert.ok(utils.includes('IntOp $R4 $R4 + 1'))
  assert.ok(utils.includes('${If} $R4 < 60'))
  assert.ok(utils.includes(`'"$SYSDIR\\taskkill.exe" /IM "\${executableName}" /F'`))
  assert.ok(utils.includes(`'cmd /c tasklist /FI "IMAGENAME eq \${executableName}" /NH | "$SYSDIR\\find.exe" /I "\${executableName}" >nul'`))
  assert.ok(nsi.includes('wait_app_file_unlocked:'))
  assert.ok(nsi.includes('SetFileAttributes "$INSTDIR\\${MAINBINARYNAME}.exe" NORMAL'))
  assert.ok(nsi.includes('IfErrors 0 +2'))
  assert.ok(nsi.includes('Abort "Could not write ${MAINBINARYNAME}.exe"'))
})

check('update helper waits for the app PID and preserves a failed staging directory', () => {
  const update = read('src-tauri', 'crates', 'mt-core', 'src', 'update.rs')
  assert.ok(update.includes('Wait-Process -Id {pid} -Timeout 30'))
  assert.ok(!update.split('#[cfg(test)]')[0].includes('Start-Sleep -Milliseconds 2500'))
  assert.ok(update.includes('installer failed with exit code $($p.ExitCode); keeping staged installer'))
  assert.ok(update.includes('if ($ok) {{'))
  assert.ok(update.includes('try {{ Start-Process -FilePath {app} }} catch {{ "restart failed: $_" }}'))
  const app = read('src-tauri', 'crates', 'mt-gpui-app', 'src', 'app.rs')
  assert.ok(app.includes('let installing = matches!(phase, UpdatePhase::Installing { .. });'))
  assert.ok(app.includes('if out.send(AppMessage::UpdatePhase(phase)).is_err() || installing {'))
})

check('installed app exe matches npm CLI APP_EXE case-insensitively', () => {
  const mainName = /!define MAINBINARYNAME "([^"]+)"/.exec(nsi)?.[1]
  const appExe = /const APP_EXE = '([^']+)'/.exec(npmCli)?.[1]
  assert.ok(mainName && appExe)
  assert.equal(`${mainName}.exe`.toLowerCase(), appExe.toLowerCase())
  assert.equal(mainName.toLowerCase(), appExe.replace(/\.exe$/, '').toLowerCase())
  assert.ok(npmCli.includes('HKCU\\\\Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\MultiTerminals'))
})

check('language staging fills placeholder and adds exactly one BOM', () => {
  const source = '; comment\nLangString appRunning ${LANG_ENGLISH} "{{product_name}} is running!"\n'
  const once = prepareLanguageFile(source)
  assert.ok(once.startsWith('\uFEFF'))
  assert.ok(once.includes('"MultiTerminals is running!"'))
  assert.ok(!once.includes('{{product_name}}'))
  assert.equal(prepareLanguageFile(once), once)
  // The checked-in language files stay BOM-less; only the staged copies get the BOM.
  assert.ok(!read('src-tauri', 'nsis', 'English.nsh').startsWith('\uFEFF'))
  assert.ok(!read('src-tauri', 'nsis', 'SimpChinese.nsh').startsWith('\uFEFF'))
})


check('package-gpui builds the default multiterminals binary and stages it as MultiTerminals.exe', () => {
  const script = read('scripts', 'package-gpui.mjs')
  assert.ok(script.includes("'build', '--release', '-p', 'multiterminals'"))
  assert.ok(script.includes("path.join(releaseDir, 'multiterminals.exe')"))
  assert.ok(script.includes("path.join(stageDir, 'MultiTerminals.exe')"))
  assert.ok(script.includes("'build', '--release', '-p', 'multiterminals-daemon'"))
  assert.ok(!script.includes("'mt-gpui-app', '--bin', 'multiterminals-gpui'"))
})

check('root multiterminals package is a thin GPUI entry with no Tauri deps', () => {
  const manifest = read('src-tauri', 'Cargo.toml')
  const pkgSection = manifest.slice(manifest.indexOf('[package]'), manifest.indexOf('[dependencies]'))
  assert.match(pkgSection, /name = "multiterminals"/)
  assert.ok(pkgSection.includes(`version = "${currentVersion}"`))
  const nonComment = manifest.split(/\r?\n/).filter((line) => !/^\s*#/.test(line)).join('\n')
  assert.ok(!/tauri/i.test(nonComment), 'src-tauri/Cargo.toml still depends on tauri')
  assert.ok(manifest.includes('mt-gpui-app = { path = "crates/mt-gpui-app" }'))
  const main = read('src-tauri', 'src', 'main.rs')
  assert.ok(main.includes('mt_gpui_app::app::run'))
  assert.ok(main.includes('"usage: multiterminals [--smoke]"'))
  assert.ok(main.includes('--smoke'))
})

check('root package.json build script is GPUI packaging and has no Tauri deps', () => {
  const pkg = JSON.parse(read('package.json'))
  assert.equal(pkg.scripts.build, 'node scripts/package-gpui.mjs')
  const deps = { ...(pkg.dependencies ?? {}), ...(pkg.devDependencies ?? {}) }
  assert.ok(!Object.keys(deps).some((name) => name.startsWith('@tauri-apps/') || name === 'vite'))
  assert.ok(!Object.keys(pkg.scripts).some((name) => /^ui:|^tauri$|^build:web$|^build:shim$/.test(name)))
})

check('version manifests agree across package.json, npm, Cargo and changelog', () => {
  const readVersion = (file) => {
    const text = read(...file.split('/'))
    const match = /^version = "([^"]+)"/m.exec(text)
    const json = /"version": "([^"]+)"/.exec(text)
    return match?.[1] ?? json?.[1]
  }
  const version = escapeRegExp(currentVersion)
  assert.match(currentVersion, /^\d+\.\d+\.\d+$/)
  assert.equal(JSON.parse(read('npm', 'package.json')).version, currentVersion)
  assert.equal(readVersion('src-tauri/Cargo.toml'), currentVersion)
  assert.equal(readVersion('src-tauri/crates/mt-gpui-app/Cargo.toml'), currentVersion)
  assert.equal(readVersion('src-tauri/crates/mt-gpui-shell/Cargo.toml'), currentVersion)
  assert.equal(readVersion('src-tauri/crates/mt-core/Cargo.toml'), currentVersion)
  assert.match(
    read('src-tauri', 'Cargo.lock'),
    new RegExp(`\\[\\[package\\]\\]\\r?\\nname = "multiterminals"\\r?\\nversion = "${version}"`),
  )
  assert.equal(JSON.parse(read('package-lock.json')).version, currentVersion)
  assert.match(read('npm', 'CHANGELOG.md'), new RegExp(`^## ${version}$`, 'm'))
})

check('src-tauri/icons/icon.ico is a valid multi-size Windows icon (16/32/48/256)', () => {
  const ico = readFileSync(path.join(projectRoot, 'src-tauri', 'icons', 'icon.ico'))
  assert.ok(ico.length >= 6, 'icon.ico is truncated')
  assert.equal(ico.readUInt16LE(0), 0, 'ICONDIR reserved must be 0')
  assert.equal(ico.readUInt16LE(2), 1, 'ICONDIR type must be 1 (ICO)')
  const count = ico.readUInt16LE(4)
  assert.ok(count >= 4, `icon.ico should contain multiple sizes, got ${count}`)
  assert.ok(ico.length >= 6 + count * 16, 'icon.ico truncated inside directory')
  const sizes = new Set()
  for (let i = 0; i < count; i += 1) {
    const off = 6 + i * 16
    const w = ico[off] || 256
    const h = ico[off + 1] || 256
    const bytesInRes = ico.readUInt32LE(off + 8)
    const imgOff = ico.readUInt32LE(off + 12)
    assert.equal(w, h, `icon frame ${i} should be square (${w}x${h})`)
    assert.ok(bytesInRes > 0 && imgOff + bytesInRes <= ico.length, `icon frame ${i} bounds invalid`)
    sizes.add(w)
  }
  for (const required of [16, 32, 48, 256]) {
    assert.ok(sizes.has(required), `icon.ico is missing ${required}x${required} frame`)
  }
})

check('src-tauri/build.rs embeds icons/icon.ico as RT_GROUP_ICON (ID 1) into multiterminals.exe', () => {
  const buildRs = read('src-tauri', 'build.rs')
  assert.ok(buildRs.includes('cargo:rerun-if-changed=icons/icon.ico'))
  assert.ok(buildRs.includes('const RT_ICON: u16 = 3'))
  assert.ok(buildRs.includes('const RT_GROUP_ICON: u16 = 14'))
  assert.ok(buildRs.includes('const APP_ICON_GROUP_ID: u16 = 1'))
  assert.ok(buildRs.includes('cargo:rustc-link-arg-bin=multiterminals='))
})

check('mt-gpui-app sets runtime Win32 window icons via WM_SETICON (ICON_BIG/ICON_SMALL)', () => {
  const winIcon = read('src-tauri', 'crates', 'mt-gpui-app', 'src', 'app', 'win_icon.rs')
  assert.ok(winIcon.includes('APP_ICON_RESOURCE_ID: u16 = 1'))
  assert.ok(winIcon.includes('LoadImageW'))
  assert.ok(winIcon.includes('WM_SETICON'))
  assert.ok(winIcon.includes('ICON_BIG'))
  assert.ok(winIcon.includes('ICON_SMALL'))
  assert.ok(winIcon.includes('SetClassLongPtrW'))
  const appRs = read('src-tauri', 'crates', 'mt-gpui-app', 'src', 'app.rs')
  assert.ok(appRs.includes('mod win_icon;'))
  assert.ok(appRs.includes('win_icon::apply_window_icon'))
})

console.log(`\ntest-gpui-packaging: ${checks} checks OK`)
