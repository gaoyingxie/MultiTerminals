// Install-shape acceptance for the current GPUI distribution.
//
//   node scripts/package-gpui.mjs --skip-build   # stage binaries + build the NSIS installer
//   npm run test:install
//
// Pure Node, headless, no admin/registry writes, and no UI automation. What is checked:
//   1. the NSIS installer for the current version exists in release/ and its
//      SHA256-<version>.txt matches the bytes on disk;
//   2. the staged install layout under target/release/nsis/gpui (and a fake
//      install directory copied from it) carries the exact file set the
//      installer owns: MultiTerminals.exe, daemon.exe, conpty/{conpty.dll,
//      OpenConsole.exe, NOTICE.txt};
//   3. the staged MultiTerminals.exe is the release build of the
//      `multiterminals` package (target/release/multiterminals.exe), not a
//      stale mt-gpui-app binary;
//   4. the npm CLI reports the same version, carries the installer, and its
//      --dry-run resolves the armed installer without touching the registry;
//   5. the private daemon copy contract (mt-core::runtime, shared by the GPUI
//      shell) still matches the installed layout; its executable behaviour is
//      covered by `cargo test -p mt-core runtime`.

import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  statSync,
} from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { INSTALL_FILES } from '../scripts/package-gpui.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const projectRoot = path.resolve(here, '..')
const version = JSON.parse(readFileSync(path.join(projectRoot, 'package.json'), 'utf8')).version
const installerName = `MultiTerminals_${version}_x64-setup.exe`

const release = path.join(projectRoot, 'src-tauri', 'target', 'release')
const stage = path.join(release, 'nsis', 'gpui')
const releaseDir = path.join(projectRoot, 'release')
const installer = path.join(releaseDir, installerName)
const shaFile = path.join(releaseDir, `SHA256-${version}.txt`)

const root = path.join(process.env.TEMP ?? os.tmpdir(), 'mt-install-check')
const installDir = path.join(root, 'install')
if (path.resolve(root).toLowerCase() !== path.resolve(os.tmpdir(), 'mt-install-check').toLowerCase()) {
  throw new Error(`Refusing to reset unexpected install fixture: ${root}`)
}

let checks = 0
let failures = 0
function check(name, ok, detail = '') {
  checks += 1
  if (!ok) failures += 1
  console.log(`${ok ? 'ok  ' : 'FAIL'} - ${name}${detail ? ` (${detail})` : ''}`)
}

function sha256(file) {
  return createHash('sha256').update(readFileSync(file)).digest('hex')
}

function nonEmpty(file) {
  return existsSync(file) && statSync(file).size > 0
}

console.log(`install check fixture: ${root}`)
console.log(`version: ${version}`)
rmSync(root, { recursive: true, force: true })
mkdirSync(root, { recursive: true })

// ---- 1. staged layout --------------------------------------------------------
const missingStage = INSTALL_FILES.filter((name) => !nonEmpty(path.join(stage, name)))
check(
  'staged install layout carries every installed file',
  missingStage.length === 0,
  missingStage.length > 0 ? `missing: ${missingStage.join(', ')}` : INSTALL_FILES.join(', '),
)

const builtApp = path.join(release, 'multiterminals.exe')
const builtDaemon = path.join(release, 'multiterminals-daemon.exe')
check(
  'staged MultiTerminals.exe is the release multiterminals.exe',
  nonEmpty(builtApp) &&
    nonEmpty(path.join(stage, 'MultiTerminals.exe')) &&
    sha256(builtApp) === sha256(path.join(stage, 'MultiTerminals.exe')),
  builtApp,
)
check(
  'staged daemon.exe is the release multiterminals-daemon.exe',
  nonEmpty(builtDaemon) &&
    nonEmpty(path.join(stage, 'daemon.exe')) &&
    sha256(builtDaemon) === sha256(path.join(stage, 'daemon.exe')),
  builtDaemon,
)

// ---- 2. fake install layout --------------------------------------------------
if (missingStage.length === 0) {
  for (const name of INSTALL_FILES) {
    const destination = path.join(installDir, name)
    mkdirSync(path.dirname(destination), { recursive: true })
    copyFileSync(path.join(stage, name), destination)
  }
  const missingInstall = INSTALL_FILES.filter((name) => !nonEmpty(path.join(installDir, name)))
  check(
    'fake install directory has app, daemon and conpty/',
    missingInstall.length === 0,
    installDir,
  )
}

// ---- 3. release installer + checksum ----------------------------------------
check('release installer exists', nonEmpty(installer), installer)
if (nonEmpty(installer)) {
  const bytes = readFileSync(installer)
  check('release installer is a Windows PE executable', bytes[0] === 0x4d && bytes[1] === 0x5a, `${bytes.length} bytes`)
  check('release checksum file exists', nonEmpty(shaFile), shaFile)
  if (nonEmpty(shaFile)) {
    const lines = readFileSync(shaFile, 'utf8').trim().split(/\r?\n/)
    const expected = lines.find((line) => line.endsWith(`  ${installerName}`))
    const actual = sha256(installer)
    check(
      `SHA256-${version}.txt matches ${installerName}`,
      Boolean(expected) && expected.split(/\s+/)[0].toLowerCase() === actual,
      actual,
    )
  }
}

// ---- 4. npm CLI + prepack sync ----------------------------------------------
const sync = spawnSync(process.execPath, [path.join(projectRoot, 'scripts', 'sync-npm-package.mjs')], {
  cwd: projectRoot,
  encoding: 'utf8',
})
check(`prepack sync accepts the ${version} manifests, README and changelog`, sync.status === 0, sync.stderr.trim())

const cli = path.join(projectRoot, 'npm', 'bin', 'multi-terminals.mjs')
const cliVersion = spawnSync(process.execPath, [cli, '--version'], { encoding: 'utf8' })
check('npm CLI --version reports the app version', cliVersion.status === 0 && cliVersion.stdout.trim() === version, cliVersion.stdout.trim())

const cliHelp = spawnSync(process.execPath, [cli, '--help'], { encoding: 'utf8' })
check('npm CLI --help names MultiTerminals and the version', cliHelp.status === 0 && cliHelp.stdout.includes(`MultiTerminals ${version}`))

const cliDryRun = spawnSync(process.execPath, [cli, 'install', '--dry-run'], { encoding: 'utf8' })
const dryOut = `${cliDryRun.stdout ?? ''}${cliDryRun.stderr ?? ''}`
check(
  'npm CLI --dry-run resolves the current installer',
  cliDryRun.status === 0 && dryOut.includes(installerName),
  dryOut.trim().split(/\r?\n/)[0] ?? '',
)

const cliSource = readFileSync(cli, 'utf8')
check(
  'npm CLI app exe matches the installed MultiTerminals.exe (case-insensitive Windows)',
  /const APP_EXE = 'multiterminals\.exe'/.test(cliSource),
)
check(
  'npm CLI resolves the HKCU MultiTerminals install location',
  cliSource.includes('HKCU\\\\Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\MultiTerminals'),
)

// ---- 5. private daemon copy contract (mt-core::runtime) ----------------------
const runtimeSource = readFileSync(path.join(projectRoot, 'src-tauri', 'crates', 'mt-core', 'src', 'runtime.rs'), 'utf8')
check(
  'mt-core runtime still copies daemon.exe + conpty/ into <data>/runtime/<version>/',
  runtimeSource.includes('const BUNDLED_NAME: &str = "daemon.exe"') &&
    runtimeSource.includes('const CONPTY_DIR: &str = "conpty"') &&
    runtimeSource.includes('.join("runtime").join(env!("CARGO_PKG_VERSION"))') &&
    runtimeSource.includes('const PRIVATE_NAME: &str = "multiterminals-daemon.exe"'),
)
check(
  'mt-core runtime keeps private-copy unit tests (cargo test -p mt-core runtime)',
  /fn .*(copy|conpty|sweep|override)/.test(runtimeSource),
)

// ---- 6. self-update shutdown/kill/replace contract --------------------------
const updateSource = readFileSync(path.join(projectRoot, 'src-tauri', 'crates', 'mt-core', 'src', 'update.rs'), 'utf8')
check(
  'update helper waits for the current PID and keeps a failed install staged for retry',
  updateSource.includes('Wait-Process -Id {pid} -Timeout 30') &&
    !updateSource.split('#[cfg(test)]')[0].includes('Start-Sleep -Milliseconds 2500') &&
    updateSource.includes('installer failed with exit code $($p.ExitCode); keeping staged installer') &&
    updateSource.includes('if ($ok) {{') &&
    updateSource.includes('try {{ Start-Process -FilePath {app} }} catch {{ "restart failed: $_" }}'),
)
const utilsNsh = readFileSync(path.join(projectRoot, 'src-tauri', 'nsis', 'utils.nsh'), 'utf8')
const installerNsi = readFileSync(path.join(projectRoot, 'src-tauri', 'nsis', 'installer.nsi'), 'utf8')
check(
  'NSIS app check retries taskkill instead of aborting after one 500ms poll',
  utilsNsh.includes('kill_loop_${UniqueID}') &&
    utilsNsh.includes('${If} $R4 < 60') &&
    utilsNsh.includes('taskkill.exe') &&
    utilsNsh.includes('find.exe'),
)
check(
  'NSIS install waits for the old exe to unlock and aborts on a failed main-exe write',
  installerNsi.includes('wait_app_file_unlocked:') &&
    installerNsi.includes('SetFileAttributes "$INSTDIR\\${MAINBINARYNAME}.exe" NORMAL') &&
    installerNsi.includes('IfErrors 0 +2') &&
    installerNsi.includes('Abort "Could not write ${MAINBINARYNAME}.exe"'),
)
const appSource = readFileSync(path.join(projectRoot, 'src-tauri', 'crates', 'mt-gpui-app', 'src', 'app.rs'), 'utf8')
check(
  'update worker finishes its spawn_blocking task once Installing is handed to the UI',
  appSource.includes('let installing = matches!(phase, UpdatePhase::Installing { .. });') &&
    appSource.includes('if out.send(AppMessage::UpdatePhase(phase)).is_err() || installing {'),
)

rmSync(root, { recursive: true, force: true })
console.log(`\n=== test-install: ${failures === 0 ? 'ALL PASS' : `${failures} FAILURE(S)`} (${checks} checks) ===`)
if (failures > 0) {
  console.log('hint: run `node scripts/package-gpui.mjs --skip-build` after `cargo build --release -p multiterminals` and `-p multiterminals-daemon`.')
}
process.exit(failures === 0 ? 0 : 1)
