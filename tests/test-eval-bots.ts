/**
 * Smoke test for the manual offline Bots eval harness (`scripts/eval-bots.mjs`).
 *
 * Strictly uses `--help` and `--dry-run` so running this test NEVER invokes
 * any real LLM CLI or consumes model quota.
 *
 * Run: node --experimental-strip-types tests/test-eval-bots.ts
 */

import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { existsSync, readdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { check, passedCount } from './check.ts'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const SCRIPT = join(ROOT, 'scripts', 'eval-bots.mjs')

function listEvalTempEntries(): string[] {
  return readdirSync(tmpdir()).filter((name) => name.startsWith('mt-eval-bots-'))
}

function runEval(args: string[]) {
  return spawnSync(process.execPath, [SCRIPT, ...args], {
    cwd: ROOT,
    encoding: 'utf8',
    timeout: 30_000,
  })
}

console.log('test-eval-bots (dry-run smoke):')

check('--help prints usage and exits 0', () => {
  const res = runEval(['--help'])
  assert.equal(res.status, 0, res.stderr)
  assert.match(res.stdout, /--dry-run/)
  assert.match(res.stdout, /look-around/)
  assert.match(res.stdout, /item-worker/)
  assert.match(res.stdout, /group-relay/)
  assert.match(res.stdout, /NOT included in `npm test`/)
})

check('--dry-run --suite all passes all 3 suites and leaves zero temp residue', () => {
  const beforeTemp = new Set(listEvalTempEntries())
  const res = runEval(['--dry-run', '--suite', 'all', '--json'])
  assert.equal(res.status, 0, `expected exit 0, got ${res.status}\nstderr: ${res.stderr}\nstdout: ${res.stdout}`)

  const report = JSON.parse(res.stdout) as {
    ok: boolean
    dryRun: boolean
    results: Array<{
      suite: string
      passed: boolean
      sandboxDir: string
      checks: Array<{ name: string; passed: boolean }>
    }>
  }

  assert.equal(report.ok, true)
  assert.equal(report.dryRun, true)
  assert.deepEqual(
    report.results.map((r) => r.suite),
    ['look-around', 'item-worker', 'group-relay'],
  )
  for (const r of report.results) {
    assert.equal(r.passed, true, `suite ${r.suite} failed`)
    assert.equal(existsSync(r.sandboxDir), false, `sandbox leaked: ${r.sandboxDir}`)
    assert.ok(
      r.checks.some((c) => c.name === 'sandbox_cleanup_no_residue' && c.passed),
      `suite ${r.suite} missing cleanup check`,
    )
  }

  const leaked = listEvalTempEntries().filter((name) => !beforeTemp.has(name))
  assert.deepEqual(leaked, [], `unexpected temp dirs left in tmpdir: ${leaked.join(', ')}`)
})

check('invalid CLI flags exit non-zero', () => {
  const badSuite = runEval(['--dry-run', '--suite', 'nonexistent'])
  assert.notEqual(badSuite.status, 0)
  const badAgent = runEval(['--dry-run', '--agent', 'unknown-agent'])
  assert.notEqual(badAgent.status, 0)
})

console.log(`\n${passedCount()} checks passed${process.exitCode ? ' (with failures)' : ''}`)
