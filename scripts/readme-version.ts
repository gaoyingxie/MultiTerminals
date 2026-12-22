/**
 * The README's installer lines are the copy of the version a user reads before installing.
 * `scripts/sync-npm-package.mjs` checks them at pack time and `tests/test-readme-version.ts`
 * checks the live README on every test run; the unit cases there pin both directions.
 *
 * Kept in TypeScript so both the plain-Node pack script and the typechecker can import it.
 * Only `MultiTerminals_<v>_x64-setup.exe` and `SHA256-<v>.txt` are matched. The trailing
 * `(?!\d|\.\d)` guard rejects a continuing version (`0.5.5.1`) while accepting a filename
 * suffix (`0.5.5.txt`).
 */

/** Versions named by the README's installer lines, deduped. */
export function installerVersionsIn(readme: string): string[] {
  // `(?!\d|\.\d)` rejects "another digit, or a dot followed by a digit" — that is what
  // separates a continuing version (`0.5.5.1`) from a filename suffix (`0.5.5.txt`).
  // Without it, `MultiTerminals_0.5.5.1_x64-setup.exe` reads as `0.5.5` and then passes
  // a `0.5.5` publish: a four-part Windows version silently accepted as its own prefix.
  return [
    ...new Set(
      [...readme.matchAll(/(?:MultiTerminals_|SHA256-)(\d+\.\d+\.\d+)(?!\d|\.\d)/g)].map((m) => m[1]),
    ),
  ]
}

/**
 * The versions in `readme` that disagree with `version`, in README order.
 * An empty array means the README is consistent (or names no installer at all).
 */
export function conflictingInstallerVersions(readme: string, version: string): string[] {
  return installerVersionsIn(readme).filter((value) => value !== version)
}
