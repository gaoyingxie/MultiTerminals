/**
 * Unit checks for `scripts/readme-version.ts` — the README's installer-version rule.
 *
 * Run: node tests/test-readme-version.ts
 *
 * This file exists because the rule shipped twice in a state where it could not do its
 * job, and neither version failed anything:
 *
 *  1. `/\b(\d+\.\d+\.\d+)\b/g` matched NOTHING in `MultiTerminals_0.5.4_x64-setup.exe`
 *     (`\b` is defined against `\w`, and `_` is a `\w`), so the guard passed on every
 *     input. It was found only by writing a negative case by hand.
 *  2. Loosening it to every bare `\d+\.\d+\.\d+` then fired on LEGITIMATE changelog
 *     history ("0.5.4: fixed the sidebar"), which would block a perfectly good release.
 *
 * Both are the same lesson from opposite sides: the interesting cases are the ones that
 * must fail and the ones that must not, and a guard tested only on "the good input"
 * proves nothing. So both directions are pinned here.
 */

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { check, passedCount } from './check.ts'
import { conflictingInstallerVersions, installerVersionsIn } from '../scripts/readme-version.ts'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const currentVersion = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8')).version
const liveReadme = readFileSync(join(ROOT, 'README.md'), 'utf8')

// ---------------------------------------------------------------- live repository

console.log('\n[live] README.md installer lines match package.json')

check('the live README names exactly the current installer version', () => {
  assert.deepEqual(installerVersionsIn(liveReadme), [currentVersion])
  assert.deepEqual(conflictingInstallerVersions(liveReadme, currentVersion), [])
})
// ---------------------------------------------------------------- what it reads

console.log('\n[read] which versions does the README actually name as an installer')

check('an installer filename gives up its version', () => {
  assert.deepEqual(installerVersionsIn('release/\n  MultiTerminals_0.5.5_x64-setup.exe'), ['0.5.5'])
})

check('the checksum file gives up its version too', () => {
  assert.deepEqual(installerVersionsIn('  SHA256-0.5.5.txt'), ['0.5.5'])
})

check('both lines for one version collapse to one entry', () => {
  const readme = '  MultiTerminals_0.5.5_x64-setup.exe\n  SHA256-0.5.5.txt'
  assert.deepEqual(installerVersionsIn(readme), ['0.5.5'])
})

check('a README with no installer line names nothing', () => {
  assert.deepEqual(installerVersionsIn('# MultiTerminals\n\nInstall with npm.'), [])
})

check('the placeholder form npm/README.md uses names nothing', () => {
  // This is why the drift is structurally impossible there: the package README says
  // `<版本>` rather than a number, so there is no copy left to rot.
  const readme = '  MultiTerminals_<版本>_x64-setup.exe\n  SHA256-<版本>.txt'
  assert.deepEqual(installerVersionsIn(readme), [])
})

// ------------------------------------------------------- what must be reported

console.log('\n[conflict] a version that does not match is reported')

check('a stale installer version conflicts', () => {
  const readme = '  MultiTerminals_0.5.4_x64-setup.exe\n  SHA256-0.5.4.txt'
  assert.deepEqual(conflictingInstallerVersions(readme, '0.5.5'), ['0.5.4'])
})

check('a checksum line alone is enough to conflict', () => {
  assert.deepEqual(conflictingInstallerVersions('  SHA256-0.5.4.txt', '0.5.5'), ['0.5.4'])
})

check('several stale versions are all reported, so one fix does not hide the next', () => {
  const readme = 'MultiTerminals_0.5.3_x64-setup.exe and SHA256-0.5.4.txt'
  assert.deepEqual(conflictingInstallerVersions(readme, '0.5.5'), ['0.5.3', '0.5.4'])
})

// --------------------------------------------- what must NOT be reported (both
// regressions above are pinned here, and they fail in opposite directions)

console.log('\n[quiet] legitimate content is not a stale installer')

check('the matching version is quiet', () => {
  const readme = '  MultiTerminals_0.5.5_x64-setup.exe\n  SHA256-0.5.5.txt'
  assert.deepEqual(conflictingInstallerVersions(readme, '0.5.5'), [])
})

check('a changelog line naming an older version is NOT a conflict', () => {
  // Regression 2: a broad "any three-part number" scan failed this, and it is
  // ordinary, correct content — the version is not claiming to be an installer.
  const readme = '## History\n- 0.5.4: fixed the sidebar\n- 0.5.3: earlier'
  assert.deepEqual(conflictingInstallerVersions(readme, '0.5.5'), [])
})

check('an underscore before the number does not hide it', () => {
  // Regression 1, stated directly: `\b` finds no boundary after `_`, which is the
  // exact reason the first version of this rule matched nothing at all. This case
  // asserts that the number IS seen.
  assert.deepEqual(installerVersionsIn('MultiTerminals_0.5.4_x64-setup.exe'), ['0.5.4'])
})

check('a four-part version is not silently read as its three-part prefix', () => {
  // This was a REAL hole, caught by re-reading the assertion rather than by the test:
  // the first version of this case asserted "no conflict for 0.5.5.1 vs 0.5.5", which
  // passed for the wrong reason — the parser truncated `0.5.5.1` to `0.5.5` and so saw
  // no conflict at all, which is exactly the silent acceptance the case was supposed to
  // forbid. The rule now refuses to stop mid-number, and the assertion below states the
  // behaviour that matters: a four-part version is not mistaken for the three-part one,
  // and a bare `x.y.z` is still read.
  assert.deepEqual(installerVersionsIn('MultiTerminals_0.5.5.1_x64-setup.exe'), [])
  assert.deepEqual(installerVersionsIn('MultiTerminals_0.5.5_x64-setup.exe'), ['0.5.5'])
})

check('a version followed by a FILENAME is still read', () => {
  // The guard that rejects `0.5.5.1` must not also reject `0.5.5.txt`. Tightening the
  // lookahead to `(?![\d.])` did exactly that and silently stopped seeing the checksum
  // line — the test caught it, which is why both shapes are asserted together here.
  assert.deepEqual(installerVersionsIn('SHA256-0.5.5.txt'), ['0.5.5'])
  assert.deepEqual(installerVersionsIn('MultiTerminals_0.5.5_x64-setup.exe'), ['0.5.5'])
})

check('a version inside a path-ish string is still found', () => {
  assert.deepEqual(installerVersionsIn('release\\MultiTerminals_0.5.5_x64-setup.exe'), ['0.5.5'])
})

console.log(`\n${passedCount()} checks passed${process.exitCode ? ' (with failures)' : ''}\n`)
