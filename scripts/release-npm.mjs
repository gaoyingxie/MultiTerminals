// Pack the npm package, prove the tarball works, and — only with `--publish` — publish it.
//
//   npm run release:npm             # pack, list what is inside, install it into a
//                                   # throwaway prefix and run the CLI from there
//   npm run release:npm:publish     # the same, then `npm publish`
//
// Everything the package needs is put in place by its own `prepack`
// (`scripts/sync-npm-package.mjs`), which npm runs from inside `npm/` on both `pack` and
// `publish`. This script orchestrates around that rather than duplicating it, so there is
// exactly one place that knows how the package is assembled. If `prepack` turned out not
// to run, the assertion below about a missing installer is what says so.
//
// The tarball is installed for real before publishing, because the failure this catches —
// a package that installs but cannot run — is invisible from the outside and cannot be
// fixed afterwards. It goes into a throwaway prefix, never into the global one: the
// machine running this already has the app installed, and the CLI is not what is on trial.
//
// Two ways this can still fail at the last step, both about credentials rather than code:
// an access token that may not bypass 2FA (`EOTP`), or a granular token scoped too
// narrowly to create the package. Neither needs a code change; `npm login` interactively
// and re-running is the way out.

import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import path from 'node:path'
import os from 'node:os'
import { fileURLToPath } from 'node:url'

const projectRoot = fileURLToPath(new URL('../', import.meta.url))
const { version } = JSON.parse(readFileSync(path.join(projectRoot, 'package.json'), 'utf8'))
const publish = process.argv.includes('--publish')

const isWindows = process.platform === 'win32'
/** cmd.exe is in the way on Windows, so an argument with a space needs its own quotes. */
const quote = (arg) => (isWindows && /[\s"]/.test(arg) ? `"${arg}"` : arg)
const npm = (args, options = {}) =>
  spawnSync('npm', args.map(quote), { shell: true, encoding: 'utf8', cwd: projectRoot, ...options })

const root = path.join(os.tmpdir(), 'mt-npm-check')
// Same guard as tests/test-install.mjs: this directory gets emptied, so refuse to touch
// it unless it is unambiguously the fixture and not something a variable pointed at.
if (path.resolve(root).toLowerCase() !== path.resolve(os.tmpdir(), 'mt-npm-check').toLowerCase()) {
  throw new Error(`Refusing to reset unexpected fixture: ${root}`)
}
rmSync(root, { recursive: true, force: true })
mkdirSync(root, { recursive: true })

// ---- pack -------------------------------------------------------------------
// `prepack` is what assembles the package (`scripts/sync-npm-package.mjs`), and npm runs
// it on `pack` and `publish` alike. Running it here first means a missing installer, or
// three manifests disagreeing about the version, fails immediately and readably instead
// of arriving as prose mixed into the machine-readable report below. That is also why
// the scripts are then skipped: they have already done their job, and their chatter is
// not JSON. `prepack` staying in `npm/package.json` is what keeps a bare
// `npm publish ./npm` assembling correctly without going through this script.
execFileSync(process.execPath, ['scripts/sync-npm-package.mjs'], { stdio: 'inherit', cwd: projectRoot })

const packed = npm(['pack', './npm', '--pack-destination', root, '--json', '--ignore-scripts'])
if (packed.status !== 0) {
  console.error(packed.stderr || packed.stdout)
  process.exit(1)
}

const [report] = JSON.parse(packed.stdout.slice(packed.stdout.indexOf('['), packed.stdout.lastIndexOf(']') + 1))
console.log(`\n=== ${report.filename} (${report.size} bytes packed, ${report.unpackedSize} unpacked) ===`)
for (const file of report.files) console.log(`  ${String(file.size).padStart(9)}  ${file.path}`)

// The whole reason this package is a subdirectory and not the repository root: the
// tarball should carry the app, not the source that builds it. Assert it rather than
// trusting the `files` field, since a stray entry stays silent until someone looks.
const unwanted = report.files.filter((file) => /^(src|crates|plugins|daemon|protocol|extensions|conpty|icons|nsis|tests|docs|scripts|\.agent|\.claude)\//.test(file.path))
if (unwanted.length > 0) {
  console.error(`\nrefusing to publish: the tarball carries source paths (${unwanted.map((f) => f.path).join(', ')})`)
  process.exit(1)
}

const installer = report.files.find((file) => file.path.endsWith('-setup.exe'))
if (!installer) {
  console.error('\nrefusing to publish: the tarball carries no installer')
  process.exit(1)
}
if (!installer.path.includes(version)) {
  console.error(`\nrefusing to publish: the installer is ${installer.path}, which is not version ${version}`)
  process.exit(1)
}

// ---- install it somewhere real and run it -----------------------------------
const prefix = path.join(root, 'prefix')
const installed = npm(['install', '--global', '--prefix', prefix, path.join(root, report.filename)])
if (installed.status !== 0) {
  console.error(installed.stderr || installed.stdout)
  process.exit(1)
}

// The `bin` field is what makes `multi-terminals` a command at all, and a wrong path in
// it produces a package that installs cleanly and does nothing. The shim existing is the
// whole check, and it is cheaper than working out how cmd.exe would go about running it.
const shim = path.join(prefix, isWindows ? 'multi-terminals.cmd' : 'multi-terminals')
if (!existsSync(shim)) {
  console.error(`\nrefusing to publish: no \`multi-terminals\` command was created in ${prefix} (found: ${readdirSync(prefix).join(', ')})`)
  process.exit(1)
}
console.log(`\ncommand shim: ${shim}`)

const cli = path.join(prefix, 'node_modules', 'multi-terminals', 'bin', 'multi-terminals.mjs')
console.log('\n=== the CLI, run from the installed package ===')
for (const probe of [['--version'], ['--dry-run']]) {
  const result = spawnSync(process.execPath, [cli, ...probe], { encoding: 'utf8' })
  console.log(`\n$ multi-terminals ${probe.join(' ')}`)
  process.stdout.write(result.stdout ?? '')
  if (result.status !== 0) {
    console.error(result.stderr || `exited ${result.status}`)
    process.exit(1)
  }
}

// ---- publish ----------------------------------------------------------------
if (!publish) {
  console.log(`\nthe package is sound and NOT published. To publish ${version} for real:\n  npm run release:npm:publish`)
  process.exit(0)
}

console.log(`\n=== publishing multi-terminals@${version} ===`)
const published = npm(['publish', './npm', '--ignore-scripts'], { stdio: 'inherit' })
process.exit(published.status ?? 1)
