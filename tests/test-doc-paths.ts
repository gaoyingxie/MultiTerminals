/**
 * Living-document facts: every repository path, relative link and command the
 * active docs name must exist. Frozen release history (CHANGELOG) is excluded.
 *
 * Run: node --experimental-strip-types tests/test-doc-paths.ts
 */

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { join, normalize, posix } from 'node:path'
import { fileURLToPath } from 'node:url'
import { check, passedCount } from './check.ts'

const HISTORICAL = '当时的路径'

/** A path-shaped token in prose: repository paths, root files, and root-level batch scripts. */
const PATH_IN_PROSE =
  /(?:^|[\s`([<*])(?:\.\\)?((?:src|src-tauri|tests|scripts|docs|npm|\.agent|\.claude)\/[A-Za-z0-9._/-]+|(?:package\.json|package-lock\.json|rust-toolchain\.toml|LICENSE|[A-Za-z0-9_-]+\.bat))/g

/** Paths produced by the build, so a clean checkout does not have them. */
const GENERATED = /^(?:src-tauri\/target|src-tauri\/\.cache|\.cache|node_modules|release|dist)\//

export function stalePathsIn(
  doc: string,
  text: string,
  known: (token: string) => boolean,
): string[] {
  const found: string[] = []
  text.split(/\r?\n/).forEach((line, index) => {
    if (line.includes(HISTORICAL)) return
    for (const match of line.matchAll(PATH_IN_PROSE)) {
      const token = match[1].replace(/[.,;:)\]]+$/, '')
      if (/[*<>…${}]/.test(token) || /[-/]$/.test(token)) continue
      if (GENERATED.test(token)) continue
      if (!known(token)) found.push(`${doc}:${index + 1}  ${token}`)
    }
  })
  return found
}

/** Every `npm run <script>` mention whose script is not in package.json. */
export function missingNpmScriptsIn(doc: string, text: string, scripts: Set<string>): string[] {
  const missing: string[] = []
  text.split(/\r?\n/).forEach((line, index) => {
    for (const match of line.matchAll(/\bnpm run ([A-Za-z][A-Za-z0-9:_-]*)/g)) {
      if (!scripts.has(match[1])) missing.push(`${doc}:${index + 1}  npm run ${match[1]}`)
    }
  })
  return missing
}

/** Relative Markdown/HTML links and image sources whose target file is absent. */
export function brokenLinksIn(
  doc: string,
  text: string,
  exists: (repoPath: string) => boolean,
): string[] {
  const broken: string[] = []
  const base = posix.dirname(doc.replaceAll('\\', '/'))
  const check = (index: number, raw: string) => {
    if (/^(?:https?:|mailto:|#)/i.test(raw)) return
    const target = raw.split('#')[0].split('?')[0]
    if (!target) return
    const resolved = target.startsWith('/')
      ? target.slice(1)
      : posix.normalize(posix.join(base === '.' ? '' : base, target))
    if (!exists(resolved)) broken.push(`${doc}:${index + 1}  ${raw}`)
  }
  text.split(/\r?\n/).forEach((line, index) => {
    for (const match of line.matchAll(/!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g)) {
      check(index, match[1])
    }
    // GitHub renders <picture>/<img> and <a href> natively; keep those paths honest too.
    for (const match of line.matchAll(/\b(href|src|srcset)\s*=\s*"([^"]+)"/gi)) {
      const attr = match[1].toLowerCase()
      const value = match[2]
      const raws =
        attr === 'srcset'
          ? value
              .split(',')
              .map((part) => part.trim().split(/\s+/)[0])
              .filter(Boolean)
          : [value]
      for (const raw of raws) check(index, raw)
    }
  })
  return broken
}

/** `cargo ... -p <package>` mentions that are not workspace packages. */
export function missingCargoPackagesIn(
  doc: string,
  text: string,
  packages: Set<string>,
): string[] {
  const missing: string[] = []
  text.split(/\r?\n/).forEach((line, index) => {
    for (const match of line.matchAll(/\bcargo\s+[^\n`]*?-p\s+([A-Za-z0-9_-]+)/g)) {
      if (!packages.has(match[1])) missing.push(`${doc}:${index + 1}  cargo -p ${match[1]}`)
    }
  })
  return missing
}

const ROOT = fileURLToPath(new URL('..', import.meta.url))

/** Active documents whose facts are checked on every test run. */
const LIVING_DOCS = ['README.md', 'README.zh-CN.md', 'AGENTS.md', 'npm/README.md'] as const
/** Historical release notes are append-only and exempt from living-fact checks. */
const FROZEN_DOCS = new Set(['npm/CHANGELOG.md'])

function known(refs: string[]): (token: string) => boolean {
  const ignored = new Set<string>()
  if (refs.length > 0) {
    try {
      const out = execFileSync('git', ['check-ignore', '--stdin'], {
        cwd: ROOT,
        input: refs.join('\n'),
        encoding: 'utf8',
      })
      for (const line of out.split('\n')) if (line.trim()) ignored.add(line.trim())
    } catch {
      // git check-ignore exits non-zero when nothing matched.
    }
  }
  return (token) => ignored.has(token) || existsSync(join(ROOT, token))
}

const texts = LIVING_DOCS.map((doc) => [doc, readFileSync(join(ROOT, doc), 'utf8')] as const)
const named = texts.flatMap(([, text]) =>
  [...text.matchAll(PATH_IN_PROSE)].map((m) => m[1].replace(/[.,;:)\]]+$/, '')),
)
const knownToken = known(named)
const stale = texts.flatMap(([doc, text]) => stalePathsIn(doc, text, knownToken))
const packageJson = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8'))
const scriptNames = new Set(Object.keys(packageJson.scripts))
const missingScripts = texts.flatMap(([doc, text]) => missingNpmScriptsIn(doc, text, scriptNames))
const brokenLinks = texts.flatMap(([doc, text]) =>
  brokenLinksIn(doc, text, (repoPath) => existsSync(join(ROOT, normalize(repoPath)))),
)
const rootCargo = readFileSync(join(ROOT, 'src-tauri', 'Cargo.toml'), 'utf8')
const memberList = /members\s*=\s*\[([^\]]+)\]/s.exec(rootCargo)?.[1] ?? ''
const cargoPackages = new Set(['multiterminals'])
for (const match of memberList.matchAll(/"([^"]+)"/g)) {
  const manifest = readFileSync(join(ROOT, 'src-tauri', match[1], 'Cargo.toml'), 'utf8')
  const name = /^name\s*=\s*"([^"]+)"/m.exec(manifest)?.[1]
  if (name) cargoPackages.add(name)
}
const missingCargoPackages = texts.flatMap(([doc, text]) =>
  missingCargoPackagesIn(doc, text, cargoPackages),
)

const trackedDocs = execFileSync('git', ['ls-files', '--cached', '--others', '--exclude-standard', '*.md'], {
  cwd: ROOT,
  encoding: 'utf8',
})
  .split(/\r?\n/)
  .filter((file) => file && existsSync(join(ROOT, file)))
  .map((file) => file.replaceAll('\\', '/'))

check('every Markdown file is classified as living or frozen', () => {
  const allowed = new Set([...LIVING_DOCS, ...FROZEN_DOCS])
  const undocumented = trackedDocs.filter((file) => !allowed.has(file))
  assert.deepEqual(undocumented, [], `classify these docs in test-doc-paths.ts: ${undocumented.join(', ')}`)
})

check('every path the living documents name exists', () =>
  assert.deepEqual(stale, [], `${stale.length} dead:\n${stale.join('\n')}`),
)

check('every npm script the living documents name exists', () =>
  assert.deepEqual(missingScripts, [], `${missingScripts.length} missing:\n${missingScripts.join('\n')}`),
)

check('every relative Markdown link resolves', () =>
  assert.deepEqual(brokenLinks, [], `${brokenLinks.length} broken:\n${brokenLinks.join('\n')}`),
)

check('every cargo package the living documents name exists', () =>
  assert.deepEqual(
    missingCargoPackages,
    [],
    `${missingCargoPackages.length} missing:\n${missingCargoPackages.join('\n')}`,
  ),
)

// Both directions, pinned, because a check tested only against good input proves nothing.
const spy = (token: string) => {
  const seen: string[] = []
  return {
    seen,
    known: (candidate: string) => {
      seen.push(candidate)
      return candidate === token
    },
  }
}
check('a path that exists is not reported, and was actually looked up', () => {
  const probe = spy('src-tauri/src/main.rs')
  assert.deepEqual(stalePathsIn('d.md', 'see `src-tauri/src/main.rs:12`', probe.known), [])
  assert.deepEqual(probe.seen, ['src-tauri/src/main.rs'])
})
check('root-level batch scripts are reported and present ones are looked up', () => {
  const probe = spy('publish-npm.bat')
  assert.deepEqual(stalePathsIn('d.md', 'run `.\\publish-npm.bat`', probe.known), [])
  assert.deepEqual(probe.seen, ['publish-npm.bat'])
  assert.deepEqual(stalePathsIn('d.md', 'run `missing.bat`', () => false), ['d.md:1  missing.bat'])
})
check('a path that does not exist is reported, with its line', () =>
  assert.deepEqual(stalePathsIn('d.md', 'one\ntwo `src/renderer/gone.ts`.', () => false), [
    'd.md:2  src/renderer/gone.ts',
  ]),
)
check('a generated path is skipped while prose paths are still checked', () =>
  assert.deepEqual(
    stalePathsIn(
      'd.md',
      'src-tauri/target/release/multiterminals.exe\nsrc-tauri/gone.rs',
      () => false,
    ),
    ['d.md:2  src-tauri/gone.rs'],
  ),
)
check('a URL and a Windows path are not repository paths', () =>
  assert.deepEqual(
    stalePathsIn(
      'd.md',
      'https://example.com/src/a.ts and C:\\src\\a.ts\nsrc-tauri/gone.rs',
      () => false,
    ),
    ['d.md:2  src-tauri/gone.rs'],
  ),
)
check('missing npm scripts are reported and present ones are quiet', () => {
  const scripts = new Set(['test', 'typecheck'])
  assert.deepEqual(missingNpmScriptsIn('d.md', '`npm run test` and `npm run typecheck`', scripts), [])
  assert.deepEqual(missingNpmScriptsIn('d.md', 'x\n`npm run ui:check`', scripts), ['d.md:2  npm run ui:check'])
})
check('relative links resolve against the document directory', () => {
  const seen: string[] = []
  assert.deepEqual(
    brokenLinksIn('docs/a.md', '![x](img.png) [b](../README.md)', (repoPath) => {
      seen.push(repoPath)
      return true
    }),
    [],
  )
  assert.deepEqual(seen, ['docs/img.png', 'README.md'])
  assert.deepEqual(brokenLinksIn('docs/a.md', 'see [gone](missing.png) and [web](https://x.test/y)', (p) => p !== 'docs/missing.png'), [
    'docs/a.md:1  missing.png',
  ])
})
check('HTML image, srcset and link paths resolve relative to the document', () => {
  const seen: string[] = []
  const html =
    '<picture><source srcset="img/dark.png 1x"><img src="img/light.png"></picture> <a href="../README.md">x</a>'
  assert.deepEqual(
    brokenLinksIn('docs/a.md', html, (repoPath) => {
      seen.push(repoPath)
      return true
    }),
    [],
  )
  assert.deepEqual(seen, ['docs/img/dark.png', 'docs/img/light.png', 'README.md'])
  assert.deepEqual(brokenLinksIn('README.md', '<img src="missing.png">', () => false), [
    'README.md:1  missing.png',
  ])
})

check('cargo package flags are checked against workspace package names', () => {
  const packages = new Set(['multiterminals', 'multiterminals-daemon'])
  assert.deepEqual(missingCargoPackagesIn('d.md', 'cargo run -p multiterminals', packages), [])
  assert.deepEqual(missingCargoPackagesIn('d.md', 'cargo test -p ghost-crate', packages), [
    'd.md:1  cargo -p ghost-crate',
  ])
})

console.log(`\n${passedCount()} passed`)
