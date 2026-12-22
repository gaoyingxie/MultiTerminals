// Put the installer and the version where the npm package needs them, at pack time.
//
//   npm run release:npm              # runs it for you
//   npm pack ./npm --dry-run         # or let npm run it as `prepack`
//
// The package published from `npm/` is a delivery vehicle: a small manifest, the CLI,
// and one NSIS installer. Only the manifest, the CLI and the README are committed — the
// installer is a build artifact, and `release/` is gitignored. So something has to move
// it into the package before the tarball is made, and something has to keep the published
// version equal to the app's. This is both, in one place, because npm runs it at exactly
// the moment that matters and there is then no second copy of the logic to drift.
//
// It refuses to pack rather than pack something wrong. Both failures it guards are quiet
// otherwise: a missing installer publishes a package that installs nothing, and three
// manifests disagreeing about the version publishes a number that does not describe the
// binary inside it.

import { copyFileSync, existsSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
// The rule lives in `scripts/readme-version.ts` so `tests/test-readme-version.ts` can
// pin it without building anything. The extension is explicit and load-bearing: this
// script is plain Node (no bundler), and `--experimental-strip-types` does not resolve an
// extensionless relative path. Node 22.12+ strips the types at import.
import { conflictingInstallerVersions } from './readme-version.ts'

const projectRoot = fileURLToPath(new URL('../', import.meta.url))
const packageDir = path.join(projectRoot, 'npm')
const releaseDir = path.join(projectRoot, 'release')

const readJson = (file) => JSON.parse(readFileSync(file, 'utf8'))

/** The `[package]` version of a Cargo manifest, not a workspace member's. */
function cargoVersion(file) {
  let section = ''
  for (const line of readFileSync(file, 'utf8').split('\n')) {
    const header = /^\s*\[([^\]]+)\]/.exec(line)
    if (header) {
      section = header[1]
      continue
    }
    if (section !== 'package') continue
    const match = /^\s*version\s*=\s*"([^"]+)"/.exec(line)
    if (match) return match[1]
  }
  return null
}

// The version lives in three manifests that all have to agree, and each one is load
// bearing: `package.json` names the installer, `src-tauri/Cargo.toml` is the
// `multiterminals` binary's manifest (and what `mt-core::runtime` / the update check
// report at runtime), and `mt-gpui-app/Cargo.toml` is the GPUI shell binary.
// (The old Tauri `tauri.conf.json` retired in Phase 5.)
const manifests = [
  ['package.json', readJson(path.join(projectRoot, 'package.json')).version],
  ['src-tauri/Cargo.toml', cargoVersion(path.join(projectRoot, 'src-tauri', 'Cargo.toml'))],
  [
    'src-tauri/crates/mt-gpui-app/Cargo.toml',
    cargoVersion(path.join(projectRoot, 'src-tauri', 'crates', 'mt-gpui-app', 'Cargo.toml')),
  ],
]

// The README names the installer in the one place a user reads before installing, so it
// is a fourth copy of the version — and the only one with no other guard on it. The three
// manifests above are all load bearing at runtime; this one is load bearing for a human,
// which is exactly the kind of copy that rots silently (0.5.5 shipped with a README that
// still said 0.5.4).
//
// The rule lives in `scripts/readme-version.ts` so `tests/test-readme-version.ts` can
// pin it without building anything. This guard alone is not enough: it only runs at pack
// time, so a stale README would survive every ordinary `npm test`; the unit test is what
// makes it fail routinely.
const readme = readFileSync(path.join(projectRoot, 'README.md'), 'utf8')
const readmeConflicts = conflictingInstallerVersions(readme, manifests[0][1])
if (readmeConflicts.length > 0) {
  throw new Error(
    'README.md names an installer for a version that is not the one being published:\n' +
      `  README.md: ${readmeConflicts.join(', ')}\n` +
      `  ${manifests[0][0]}: ${manifests[0][1]}\n` +
      'Update the installer lines in README.md (they are the ones users copy).',
  )
}
const version = manifests[0][1]
const disagree = manifests.filter(([, value]) => value !== version)
if (disagree.length > 0) {
  throw new Error(
    'the version is not the same everywhere, so there is no single answer to publish:\n' +
      manifests.map(([file, value]) => `  ${file}: ${value ?? '(not found)'}`).join('\n'),
  )
}

// The changelog is what `Check for updates` shows, so a version published without its
// section is a dialog that says "there is a new version" and then lists nothing. It rides
// in the tarball (`files`), which is why the check belongs here as well: the file has to
// be IN the package, not just in the repo. `mt-core::update` pins the same rule for
// `cargo test`; this is the copy that runs at the moment of publishing.
const changelogPath = path.join(packageDir, 'CHANGELOG.md')
const changelog = existsSync(changelogPath) ? readFileSync(changelogPath, 'utf8') : ''
if (!new RegExp(`^## ${version.replace(/\./g, '\\.')}\\s*$`, 'm').test(changelog)) {
  throw new Error(
    `npm/CHANGELOG.md has no \`## ${version}\` section, so the update dialog would list nothing.\n` +
      'Add the section at the top (one line per user-visible change), then pack again.',
  )
}
const installerName = `MultiTerminals_${version}_x64-setup.exe`
const installer = path.join(releaseDir, installerName)
if (!existsSync(installer)) {
  throw new Error(
    `${installer} is missing; run \`node scripts/package-gpui.mjs\` (or \`npm run build\`) first so it exports the installer into release/.`,
  )
}

// Clear out installers from earlier versions first. The CLI refuses to guess between two
// of them, so a leftover would turn into a failure at the user's end rather than ours.
for (const name of readdirSync(packageDir)) {
  if (name.endsWith('-setup.exe') && name !== installerName) {
    rmSync(path.join(packageDir, name))
    console.log(`removed the leftover installer ${name}`)
  }
}

copyFileSync(installer, path.join(packageDir, installerName))
console.log(`installer: ${installerName} (${statSync(installer).size} bytes)`)

const manifestPath = path.join(packageDir, 'package.json')
const manifest = readJson(manifestPath)
if (manifest.version !== version) {
  manifest.version = version
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`)
  console.log(`version: ${version} (written into npm/package.json)`)
} else {
  console.log(`version: ${version}`)
}
