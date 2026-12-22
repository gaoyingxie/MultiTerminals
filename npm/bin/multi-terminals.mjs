// Install and launch MultiTerminals — the npm face of a Windows desktop app.
//
//   multi-terminals                  # launch it, installing or upgrading first
//   multi-terminals install          # install, or overwrite an existing install
//   multi-terminals install --silent # unattended install, then launch
//   multi-terminals uninstall        # run the installed uninstaller
//   multi-terminals --dry-run        # print the command lines, touch nothing
//
// This package is a delivery vehicle, not the app. The app is an NSIS installer that
// registers itself in Add/Remove Programs and puts a shortcut in the Start Menu, and
// nothing an npm package does replaces that — so the installer rides along inside the
// tarball and this script runs it.
//
// Upgrades are why the flags below look the way they do. Tauri's NSIS template answers
// "a previous version is installed" with a maintenance page whose default is *uninstall
// first*, which drags the user through the old uninstaller's own dialogs. `/UPDATE` is
// the template's flag for the other path: replace the installation in place. So an
// installed older version is upgraded by asking once here and then running the installer
// with `/S /UPDATE` — no wizard, no uninstall step, and the files the installer owns
// (app, daemon sidecar, uninstaller) are replaced by name, leaving nothing of the old
// version behind. Under `/S` a running window is closed without asking; the terminals
// survive because the daemon is a different process outside the install directory.
//
// Two more installer behaviours shape the rest (both from `utils.nsh` / `installer.nsi`):
//
//   - It offers to launch the app from its finish page, and that page is skipped under
//     `/S`. So only the silent paths need a launch from here; launching after an
//     interactive install would race the finish page and start two windows.
//   - Under `/S` it also creates a desktop shortcut. That is the second reason upgrades
//     pass `/UPDATE` (which creates no shortcuts): an upgrade must not add an icon the
//     user never asked for, and the existing Start Menu shortcut already works.

import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { existsSync, readFileSync, readdirSync } from 'node:fs'
import path from 'node:path'
import { createInterface } from 'node:readline/promises'
import { fileURLToPath } from 'node:url'

const packageRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const { version } = JSON.parse(readFileSync(path.join(packageRoot, 'package.json'), 'utf8'))

/** What the app is called once installed. The GPUI shell is built as `multiterminals.exe`. */
const APP_EXE = 'multiterminals.exe'
const PRODUCT_NAME = 'MultiTerminals'
/** Where the installer registers itself, so a moved install is still found. */
const UNINSTALL_KEY = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MultiTerminals'

const args = process.argv.slice(2)
const flag = (...names) => names.some((name) => args.includes(name))
const command = args.find((arg) => !arg.startsWith('-')) ?? 'run'
const dryRun = flag('--dry-run')

const USAGE = `MultiTerminals ${version} — a Windows workspace for multiple terminal projects

Usage:
  multi-terminals                 Launch the app; install it first if missing, upgrade in place if old
  multi-terminals install         Install, or upgrade an existing install (no uninstall needed)
  multi-terminals install --silent
                                  Unattended install that launches the app when done
  multi-terminals uninstall       Run the installed uninstaller
  multi-terminals --version       Print the version
  multi-terminals --help          Show this text

Options:
  -s, --silent    Skip the installer wizard (same as NSIS /S)
  -y, --yes       Do not ask when an older version is found; upgrade in place
      --dry-run   Print the command line that would run, without running it

Notes:
  Upgrading is an overwrite install: when an older version is found it asks once, then
  runs the package with /S /UPDATE. No manual uninstall, and no files from the old
  version are left behind (app, daemon and uninstaller are replaced by name).
  The installer closes a running MultiTerminals window (it asks first interactively,
  not under --silent).
  Terminals are not interrupted: they live in a separate daemon the installer never touches.
  Workspaces, tabs and layouts stay in %APPDATA%\\MultiTerminals; install, upgrade and
  uninstall never delete them.`

function fail(message, code = 1) {
  console.error(message)
  process.exit(code)
}

/** The installer this package carries. Exactly one, or the tarball is not what we think. */
function findInstaller() {
  const found = readdirSync(packageRoot).filter((name) => name.endsWith('-setup.exe'))
  if (found.length === 0) {
    fail(`${packageRoot} carries no installer; the package is incomplete or was packed without its prepack step`, 1)
  }
  if (found.length > 1) {
    fail(`${packageRoot} carries ${found.length} installers (${found.join(', ')}); refusing to guess which one`, 1)
  }
  return path.join(packageRoot, found[0])
}

/** Where a previous install put the app, or null. Registry first, default location second. */
function installedDir() {
  try {
    const out = execFileSync('reg', ['query', UNINSTALL_KEY, '/v', 'InstallLocation'], { encoding: 'utf8' })
    const match = /InstallLocation\s+REG_SZ\s+(.*)/.exec(out)
    // The value is stored *with* its quotes — `"C:\Users\x\AppData\Local\MultiTerminals"` —
    // so trimming whitespace is not enough and a quoted path will not resolve.
    if (match) return match[1].trim().replace(/^"|"$/g, '')
  } catch {
    // No registry entry: either never installed, or installed by something that did not
    // register. The default location below is what answers the second case.
  }
  const fallback = process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, PRODUCT_NAME) : null
  return fallback && existsSync(fallback) ? fallback : null
}

/** The installed executable, or null. */
function installedApp() {
  const dir = installedDir()
  if (!dir) return null
  const exe = path.join(dir, APP_EXE)
  return existsSync(exe) ? exe : null
}

/** What Add/Remove Programs says is installed, or null when the registry stays quiet. */
function installedVersion() {
  try {
    const out = execFileSync('reg', ['query', UNINSTALL_KEY, '/v', 'DisplayVersion'], { encoding: 'utf8' })
    const match = /DisplayVersion\s+REG_SZ\s+(.*)/.exec(out)
    return match ? match[1].trim() : null
  } catch {
    return null
  }
}

/** Enough semver for `x.y.z`: three numbers, anything unreadable counts as zero. */
function compareVersions(left, right) {
  const parts = (value) =>
    String(value ?? '')
      .split(/[.+-]/)
      .slice(0, 3)
      .map((chunk) => Number.parseInt(chunk, 10) || 0)
  const a = parts(left)
  const b = parts(right)
  for (let i = 0; i < 3; i += 1) {
    if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1
  }
  return 0
}

/**
 * Ask before replacing a working install. Non-interactive callers, `--yes` and
 * `--silent` all mean "yes": a scripted install must not hang on a question.
 */
async function confirmUpgrade(installed) {
  if (dryRun || flag('--yes', '-y') || flag('--silent', '-s') || !process.stdin.isTTY) return true
  const prompt =
    `Detected MultiTerminals ${installed ?? '(unknown version)'}; this package is ${version}.\n` +
    'Installing over it; no manual uninstall needed. The app window is closed and reopened; terminals and workspaces are unaffected.\n' +
    'Continue? [Y/n] '
  const rl = createInterface({ input: process.stdin, output: process.stdout })
  try {
    const answer = (await rl.question(prompt)).trim().toLowerCase()
    return answer === '' || answer.startsWith('y')
  } finally {
    rl.close()
  }
}

/**
 * Run the installer: the wizard for a first install, or the silent in-place overwrite
 * for an upgrade (`update`). Under `/S` NSIS shows no pages at all, which is what makes
 * the upgrade click-free; `/UPDATE` additionally keeps the shortcuts untouched.
 */
function runInstaller({ silent, update = false }) {
  const installer = findInstaller()
  const installerArgs = [...(silent ? ['/S'] : []), ...(update ? ['/UPDATE'] : [])]
  const line = [installer, ...installerArgs].join(' ')
  if (dryRun) {
    console.log(`[dry-run] ${line}`)
    return
  }
  if (update) console.log(`Installing over MultiTerminals ${version} (no uninstall needed)…`)
  else console.log(silent ? 'Installing silently…' : 'Opening the installer wizard…')
  const result = spawnSync(installer, installerArgs, { stdio: 'inherit', windowsHide: false })
  if (result.error) fail(`could not run the installer: ${result.error.message}`)
  // NSIS reports its own failures in a dialog and still exits 0 often enough that the
  // exit code alone proves nothing; the install existing afterwards is the real check,
  // and the caller makes it.
}

/**
 * Install this package's version over the one that is there, with no uninstall step.
 * Returns the installed executable, or null under `--dry-run`.
 */
function overwriteInstall() {
  runInstaller({ silent: true, update: true })
  if (dryRun) return null
  const now = installedApp()
  if (!now) {
    fail('The overwrite install did not seem to finish: MultiTerminals is not in the registry and there is no executable in the default directory. Run it again, or run the installer by hand.', 1)
  }
  return now
}

function launch(exe) {
  if (dryRun) {
    console.log(`[dry-run] ${exe}`)
    return
  }
  const child = spawn(exe, [], { detached: true, stdio: 'ignore' })
  child.unref()
  console.log(`Launched ${exe}`)
}

if (flag('--help', '-h') || command === 'help') {
  console.log(USAGE)
  process.exit(0)
}
if (flag('--version', '-v') || command === 'version') {
  console.log(version)
  process.exit(0)
}

if (process.platform !== 'win32') {
  fail('MultiTerminals is a Windows x64 app; this package cannot be installed on another platform.')
}

switch (command) {
  case 'run': {
    const already = installedApp()
    if (already) {
      const current = installedVersion()
      if (compareVersions(current, version) < 0) {
        console.log(`Detected ${current ?? '(unknown version)'}; upgrading in place to ${version}.`)
        if (!(await confirmUpgrade(current))) {
          console.log('Cancelled; nothing was changed.')
          break
        }
        const now = overwriteInstall()
        if (now) launch(now)
        break
      }
      launch(already)
      break
    }
    // Nothing is installed, so there is no window to close and nobody to race: the
    // wizard can run and its finish page offers the launch.
    runInstaller({ silent: false })
    const now = installedApp()
    if (dryRun) break
    if (!now) fail('The install did not seem to finish: MultiTerminals is not in the registry and there is no executable in the default directory.', 1)
    console.log(`Installed to ${now}\nThe last wizard page can launch it; you can also run multi-terminals again.`)
    break
  }
  case 'install': {
    const silent = flag('--silent', '-s')
    if (installedApp()) {
      const current = installedVersion()
      if (compareVersions(current, version) < 0) {
        console.log(`Detected ${current ?? '(unknown version)'}; upgrading in place to ${version}.`)
      } else if (compareVersions(current, version) > 0) {
        console.log(`${current} is newer than this package (${version}); installing the older version over it.`)
      }
      if (!(await confirmUpgrade(current))) {
        console.log('Cancelled; nothing was changed.')
        break
      }
      const now = overwriteInstall()
      if (now) launch(now)
      break
    }
    runInstaller({ silent })
    if (dryRun) break
    const now = installedApp()
    if (!now) fail('The install did not seem to finish: MultiTerminals is not in the registry and there is no executable in the default directory.', 1)
    // The finish page is skipped under `/S`, so a silent install leaves nothing running.
    if (silent) launch(now)
    else console.log(`Installed to ${now}`)
    break
  }
  case 'uninstall': {
    const dir = installedDir()
    const uninstaller = dir ? path.join(dir, 'uninstall.exe') : null
    if (!uninstaller || !existsSync(uninstaller)) {
      fail('No uninstaller found; MultiTerminals may not be installed.', 2)
    }
    if (dryRun) {
      console.log(`[dry-run] ${uninstaller}`)
      break
    }
    const result = spawnSync(uninstaller, [], { stdio: 'inherit', windowsHide: false })
    if (result.error) fail(`could not run the uninstaller: ${result.error.message}`)
    console.log('Workspaces, tabs and layouts stay in%APPDATA%\\MultiTerminals; delete them by hand if you want them gone.')
    break
  }
  default:
    fail(`Unknown command: ${command}\n\n${USAGE}`, 2)
}
