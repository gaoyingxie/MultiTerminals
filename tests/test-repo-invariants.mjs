// Executable repository invariants: architecture boundaries, version pins and
// release-script safety. Pure Node; no cargo, network or file writes.
//
// These replace prose in AGENTS.md that an agent had to remember. The parser is
// intentionally small and dependency-free because the manifests use only plain
// TOML tables and inline dependency values.

import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('..', import.meta.url))

let checks = 0
function check(name, fn) {
  fn()
  checks += 1
  console.log(`ok - ${name}`)
}

/** Parse the subset of Cargo.toml this repository uses. */
export function parseCargoManifest(text) {
  const lines = text.split(/\r?\n/)
  const sections = new Map()
  const deps = new Map()
  let section = ''

  const addSection = (name) => {
    if (!sections.has(name)) sections.set(name, [])
    return sections.get(name)
  }

  for (const rawLine of lines) {
    const line = rawLine.trim()
    if (!line || line.startsWith('#')) continue
    const header = /^\[([^\]]+)\]$/.exec(line)
    if (header) {
      section = header[1].trim()
      addSection(section)
      continue
    }
    addSection(section).push(line)
    if (/(^|\.)(dependencies|dev-dependencies|build-dependencies)$/.test(section)) {
      const dep = /^([A-Za-z0-9_-]+)\s*=\s*(.*)$/.exec(line)
      if (dep) {
        const depValue = dep[2].trim()
        const version =
          /(?:^|[{,]\s*)version\s*=\s*"([^"]+)"/.exec(depValue)?.[1] ??
          /^"([^"]+)"$/.exec(depValue)?.[1]
        deps.set(dep[1], { version, raw: dep[2] })
      }
    }
  }

  const workspace = sections.get('workspace') ?? []
  const memberText = workspace.join('\n')
  const members = [...memberText.matchAll(/"([^"]+)"/g)].map((match) => match[1])
  const field = (sectionName, key) => {
    const line = (sections.get(sectionName) ?? []).find((item) => new RegExp(`^${key}\\s*=`).test(item))
    return line ? /^[^=]+=\s*"([^"]*)"/.exec(line)?.[1] : undefined
  }
  const inlineDeps = new Map([...deps].map(([name, rest]) => [name, rest.version]))
  const release = sections.get('profile.release') ?? []
  return {
    packageName: field('package', 'name'),
    packageVersion: field('package', 'version'),
    members,
    dependencies: inlineDeps,
    dependencyDetails: deps,
    releaseSetting: (key) => {
      const line = release.find((item) => new RegExp(`^${key}\\s*=`).test(item))
      return line ? /=\s*(.+)$/.exec(line)?.[1].trim() : undefined
    },
  }
}

function read(rel) {
  return readFileSync(path.join(ROOT, rel), 'utf8')
}

const trackedFiles = execFileSync('git', ['ls-files'], { cwd: ROOT, encoding: 'utf8' })
  .split(/\r?\n/)
  .filter(Boolean)

const rootManifest = parseCargoManifest(read('Cargo.toml'))
const memberManifests = new Map(
  rootManifest.members.map((member) => {
    const rel = `${member}/Cargo.toml`
    return [member, parseCargoManifest(read(rel))]
  }),
)
const manifest = (member) => {
  const found = memberManifests.get(member)
  assert.ok(found, `missing workspace member ${member}`)
  return found
}
const keysOf = (member) => [...manifest(member).dependencies.keys()]
const hasDepMatching = (member, pattern) => keysOf(member).some((name) => pattern.test(name))

const UI_DEP = /^(?:gpui|gpui-component|gpui-kit|gpui-webview|wry|tauri)$/
const LEGACY_DEP = /^(?:tauri|@tauri-apps\/.*|electron|vite|vite-plugin-.*)$/

check('manifest parser reads package, members, dependency versions and profile', () => {
  const parsed = parseCargoManifest(`[workspace]
members = ["a", "b"]
[package]
name = "demo"
version = "1.2.3"
[dependencies]
serde = "1"
gpui = { version = "0.3.0", features = ["x"] }
[profile.release]
lto = true
`)
  assert.deepEqual(parsed.members, ['a', 'b'])
  assert.equal(parsed.packageName, 'demo')
  assert.equal(parsed.packageVersion, '1.2.3')
  assert.equal(parsed.dependencies.get('serde'), '1')
  assert.equal(parsed.dependencies.get('gpui'), '0.3.0')
  assert.equal(parsed.releaseSetting('lto'), 'true')
  assert.equal(parsed.releaseSetting('panic'), undefined)
})


check('root package depends only on mt-gpui-app and never enables panic=abort', () => {
  assert.deepEqual([...rootManifest.dependencies.keys()], ['mt-gpui-app'])
  assert.equal(rootManifest.releaseSetting('panic'), undefined)
})

check('the retired Tauri / Electron / renderer stack has no tracked files or deps', () => {
  for (const file of trackedFiles) {
    assert.ok(!/^(?:src\/(?:renderer|plugins|shared)\/|src-tauri\/|vite\.config\.)/.test(file), `retired path tracked: ${file}`)
    assert.ok(!/\.(?:tsx|vue)$/.test(file), `retired UI source tracked: ${file}`)
  }
  const rootPkg = JSON.parse(read('package.json'))
  for (const name of [...Object.keys(rootPkg.dependencies ?? {}), ...Object.keys(rootPkg.devDependencies ?? {})]) {
    assert.ok(!LEGACY_DEP.test(name), `legacy dependency in package.json: ${name}`)
  }
  for (const [member, parsed] of [['root', rootManifest], ...memberManifests]) {
    for (const name of parsed.dependencies.keys()) {
      assert.ok(!LEGACY_DEP.test(name), `legacy dependency in ${member}: ${name}`)
    }
  }
})

check('daemon and protocol stay UI-free and daemon only links protocol', () => {
  const internal = (name) => /^(?:mt-|multiterminals(?:$|-))/.test(name)
  assert.deepEqual(keysOf('daemon').filter(internal), ['multiterminals-protocol'])
  assert.deepEqual(keysOf('protocol').filter(internal), [])
  for (const member of ['daemon', 'protocol']) {
    assert.ok(!hasDepMatching(member, UI_DEP), `${member} gained a UI dependency`)
  }
})

check('backend crates, plugins and the shell model keep UI crates out', () => {
  assert.ok(hasDepMatching('crates/mt-core', /^mt-host$/))
  assert.ok(hasDepMatching('crates/mt-core', /^multiterminals-protocol$/))
  assert.ok(!hasDepMatching('crates/mt-core', UI_DEP))
  assert.ok(!hasDepMatching('crates/mt-core', /^(?:mt-gpui|mt-plugin)/))
  assert.ok(!hasDepMatching('crates/mt-host', UI_DEP))
  assert.ok(!hasDepMatching('crates/mt-host', /^(?:mt-(?!host)|mt-gpui|mt-plugin|multiterminals-daemon)/))
  assert.ok(!hasDepMatching('crates/mt-workspace-model', /^(?:mt-|multiterminals-|gpui|wry|tauri)/))
  assert.ok(!hasDepMatching('crates/mt-gpui-shell', /^(?:gpui|gpui-component|gpui-kit|gpui-webview|wry|tauri)/))
  assert.ok(!hasDepMatching('crates/mt-gpui-chat-model', /^(?:gpui|gpui-component|gpui-kit|gpui-webview|wry|tauri|mt-gpui-|syntect|pulldown-cmark|image)/), 'mt-gpui-chat-model must stay UI-free')
  for (const member of [
    'plugins/mt-plugin-bots',
    'plugins/mt-plugin-groups',
    'plugins/mt-plugin-workflows',
    'plugins/mt-plugin-pptx-reviewer',
  ]) {
    assert.ok(hasDepMatching(member, /^mt-host$/), `${member} must build on mt-host`)
    assert.ok(!hasDepMatching(member, UI_DEP), `${member} must not depend on UI`)
    assert.ok(!hasDepMatching(member, /^(?:mt-core|mt-gpui-|multiterminals-daemon)/), `${member} crossed a layer boundary`)
  }
})

check('only mt-gpui-visual, mt-gpui-browser and mt-gpui-reviewer may link WebView (gpui-webview / wry)', () => {
  for (const [member] of memberManifests) {
    const allowed =
      member === 'crates/mt-gpui-visual' ||
      member === 'crates/mt-gpui-browser' ||
      member === 'crates/mt-gpui-reviewer'
    const usesWebView = hasDepMatching(member, /^(?:gpui-webview|wry)$/)
    assert.equal(usesWebView, allowed, `${member} has unexpected WebView dependency`)
  }
})

check('GPUI crate versions are pinned consistently across every manifest', () => {
  const wanted = { gpui: '0.3.0', 'gpui-component': '1.0.0', 'gpui-kit': '1.0.0' }
  for (const [crate, version] of Object.entries(wanted)) {
    const users = [...memberManifests]
      .filter(([, parsed]) => parsed.dependencies.has(crate))
      .map(([member, parsed]) => [member, parsed.dependencies.get(crate)])
    assert.ok(users.length > 0, `no manifest pins ${crate}`)
    for (const [member, actual] of users) {
      assert.equal(actual, version, `${member} uses ${crate} ${actual ?? '(no version)'}`)
    }
  }
})

check('rust-toolchain.toml is the single toolchain pin', () => {
  assert.match(read('rust-toolchain.toml'), /^channel\s*=\s*"1\.100\.1"\s*$/m)
})

check('every node target referenced by package.json scripts exists and chained npm scripts resolve', () => {
  const pkg = JSON.parse(read('package.json'))
  for (const [name, command] of Object.entries(pkg.scripts)) {
    for (const match of command.matchAll(/\bnpm run ([A-Za-z0-9:_-]+)/g)) {
      assert.ok(match[1] in pkg.scripts, `script ${name} calls missing npm script ${match[1]}`)
    }
    for (const match of command.matchAll(/node\s+(?:--experimental-strip-types\s+)?((?:scripts|tests)\/[^\s'"]+)/g)) {
      assert.ok(existsSync(path.join(ROOT, match[1])), `script ${name} calls missing file ${match[1]}`)
    }
  }
})

check('release:npm is pack-only while release:npm:publish is the explicit publish entry', () => {
  const pkg = JSON.parse(read('package.json'))
  assert.equal(pkg.scripts['release:npm'], 'node scripts/release-npm.mjs')
  assert.equal(pkg.scripts['release:npm:publish'], 'node scripts/release-npm.mjs --publish')
  const script = read('scripts/release-npm.mjs')
  const dryExit = script.indexOf('if (!publish)')
  const publishCall = script.indexOf("npm(['publish'")
  assert.ok(dryExit > 0 && publishCall > dryExit, 'release script must exit before publishing unless --publish was passed')
  assert.ok(script.includes("process.argv.includes('--publish')"))
})

check('owner-only visible-window scripts refuse to run without -AllowVisibleWindow', () => {
  for (const name of ['gpui-e2e-screenshots.ps1', 'gpui-e2e-interaction.ps1', 'gpui-perf.ps1']) {
    const script = read(`scripts/${name}`)
    assert.match(script, /\[switch\]\$AllowVisibleWindow\b/, `${name} is missing the opt-in switch`)
    const gate = script.indexOf('if (-not $AllowVisibleWindow)')
    const exit = script.indexOf('exit 2', gate)
    assert.ok(gate >= 0 && exit > gate, `${name} must exit 2 when the opt-in is absent`)
  }
})

console.log(`\ntest-repo-invariants: ${checks} checks OK`)
