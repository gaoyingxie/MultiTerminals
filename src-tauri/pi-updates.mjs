/**
 * The two update notices pi's terminal prints, asked of pi's own code.
 *
 * # Why this exists
 *
 * A terminal pi opens with two boxes when something is out of date:
 *
 *     Update Available
 *     New version 1.6.0 is available. Run pi update
 *     Changelog: https://pi.dev/changelog
 *
 *     Package Updates Available
 *     Package updates are available. Run pi update --extensions
 *     Packages: - pi-goal-x  - @ssk_dev/pi-subagents-lean  …
 *
 * Both answers come from code inside pi: `checkForNewPiVersion` reads
 * `https://pi.dev/api/latest-version` and compares with the installed version, and
 * `DefaultPackageManager.checkForAvailableUpdates` resolves the packages named in
 * the user's and the project's settings against npm and git. Re-implementing either
 * in the app would be a second set of rules that drifts (the app would have to know
 * which packages are version-pinned, which are local paths, which scope wins) — so
 * the app asks pi itself, the same way `pi-resources.mjs` asks it for the loaded
 * resource lists.
 *
 * # Why nobody is blocked on it
 *
 * Measured 2026-11-25 on pi 1.5.2 with four configured packages: 1.9 s to import
 * pi, 0.6 s for the version check, 4.7 s for the package check — 7.2 s in total,
 * most of it network. The chat card draws without it and fills the boxes in when
 * the answer lands, so this only ever delays itself.
 *
 * # Usage
 *
 *     node pi-updates.mjs <pi-shim> <cwd>
 *
 * Everything pi itself honours is honoured here for free: `PI_OFFLINE` makes the
 * package check return nothing and `PI_SKIP_VERSION_CHECK` silences the version
 * check, because those tests live inside the functions being called.
 *
 * The package check is allowed to fail on its own: an unreachable registry costs
 * the package list, never the version line. A failure to import pi at all is fatal
 * (exit 1) and the card simply shows no boxes.
 */

const [shim, cwd] = process.argv.slice(2)
if (!shim || !cwd) {
  process.stderr.write('usage: pi-updates.mjs <pi-shim> <cwd>\n')
  process.exit(2)
}

const MARKER = '__PI_UPDATES__'

const { createRequire } = await import('node:module')
const { pathToFileURL } = await import('node:url')

/**
 * The package behind the shim.
 *
 * Same rule as `pi-resources.mjs`: `require.resolve` follows whatever install
 * layout the shim came from, and the neighbour lookup covers this package's
 * `import`-only export map, which `require.resolve` refuses. The two probes are
 * separate processes with separate timings, so the few lines are duplicated rather
 * than shared — keeping the one that runs is cheaper to read than a third file.
 */
function packageEntry() {
  try {
    return createRequire(shim).resolve('@earendil-works/pi-coding-agent')
  } catch {
    const { dirname, join } = createRequire(import.meta.url)('node:path')
    return join(dirname(shim), 'node_modules', '@earendil-works', 'pi-coding-agent', 'dist', 'index.js')
  }
}

const entry = packageEntry()
const pi = await import(pathToFileURL(entry).href).catch((error) => {
  process.stderr.write(`pi-updates: cannot load ${entry}: ${error.message}\n`)
  process.exit(1)
})

/**
 * `checkForNewPiVersion`, from the file pi keeps it in.
 *
 * It is not in the package's export map, so it is addressed relative to the entry
 * this probe already resolved (which works for a global npm install and for a
 * portable one alike). The rest of the module — the offline and skip switches, the
 * `User-Agent` pi sends, the semver comparison — is pi's, not a copy of it.
 */
const { dirname, join } = await import('node:path')
const versionCheck = await import(pathToFileURL(join(dirname(entry), 'utils', 'version-check.js')).href).catch(
  (error) => {
    process.stderr.write(`pi-updates: cannot load pi's version check: ${error.message}\n`)
    return null
  }
)

// A network error inside the check is already swallowed by pi (it returns
// undefined); a missing module is not, hence the null above.
const release = versionCheck === null ? undefined : await versionCheck.checkForNewPiVersion(pi.VERSION)

let packages = []
try {
  const agentDir = pi.getAgentDir()
  // The project's settings name packages too, and pi's default is to trust the
  // project — the same reading its terminal does before it loads anything.
  const settingsManager = pi.SettingsManager.create(cwd, agentDir)
  const manager = new pi.DefaultPackageManager({ cwd, agentDir, settingsManager })
  packages = (await manager.checkForAvailableUpdates()).map((update) => ({
    // The terminal prints `displayName`: the package name without the `npm:` prefix
    // and without a version range, which is the name a user can look up.
    name: update.displayName,
    type: update.type,
    scope: update.scope
  }))
} catch (error) {
  process.stderr.write(`pi-updates: package check failed: ${error.message}\n`)
}

const answer = {
  /** The pi this probe loaded — the version the boxes are relative to. */
  version: typeof pi.VERSION === 'string' ? pi.VERSION : '',
  /** The newest published version, when it is newer than `version`. */
  latest: typeof release?.version === 'string' ? release.version : null,
  packages
}

process.stdout.write(`${MARKER}${JSON.stringify(answer)}\n`)
