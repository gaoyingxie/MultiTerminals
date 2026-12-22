/**
 * The one assertion helper the pure-function suites share.
 *
 * PASS/FAIL per line: a thrown assertion is a FAIL and sets `process.exitCode` rather
 * than throwing out of the suite, so later checks still report. Each suite keeps its
 * own trailing summary line and uses `passedCount()` for the shared count.
 *
 * Imported with an explicit `.ts` extension: `node --experimental-strip-types` does
 * not resolve extensionless relative paths, and `tests/tsconfig.json` sets
 * `allowImportingTsExtensions`. Type-only imports must use `import type` because the
 * loader drops imports without checking whether they were types.
 */

let passed = 0

/**
 * Run one check.
 *
 * A thrown assertion is a FAIL, and it sets the process exit code — but it does
 * not stop the suite, so one red check still lets every check after it report.
 * A `check` that rethrew would hide all of them.
 */
export function check(label: string, fn: () => void): void {
  try {
    fn()
    passed += 1
    console.log(`  PASS  ${label}`)
  } catch (err) {
    console.error(`  FAIL  ${label}`)
    console.error(`        ${(err as Error).message}`)
    process.exitCode = 1
  }
}


/**
 * Run one asynchronous check, awaiting it before counting it.
 *
 * `check` cannot await: an async callback would report PASS and then fail as an
 * unhandled rejection, which is a red suite that looks green. Suites over
 * promise-returning code use this one.
 */
export async function acheck(label: string, fn: () => Promise<void>): Promise<void> {
  try {
    await fn()
    passed += 1
    console.log(`  PASS  ${label}`)
  } catch (err) {
    console.error(`  FAIL  ${label}`)
    console.error(`        ${(err as Error).message}`)
    process.exitCode = 1
  }
}
/** How many checks have passed, for the suite's own summary line. */
export function passedCount(): number {
  return passed
}
