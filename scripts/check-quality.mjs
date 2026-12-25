// Executable quality guardrails for the GPUI shell and backend crates.
// Pure Node: no cargo, no network, no file writes.
//
// Run: node scripts/check-quality.mjs

import { readFileSync, readdirSync, statSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

// Calls that must never appear inside any render*() function. Rendering is a
// pure projection of state; disk I/O, blocking waits, locking and cross-session
// mutation belong in tasks/effects instead.
const RENDER_SIDE_EFFECTS = [
  'std::fs',
  'fs::',
  'File::',
  'read_to_string',
  'write_all',
  'std::thread::sleep',
  'thread::sleep',
  'block_on',
  'spawn_blocking',
  'lock_or_recover',
  'load_workspace',
  'load_default_workspace',
  'save_now',
  'persist_state',
  'save_state',
  'find_transcript',
  'sync_session',
  'read_dir',
]

const BANNED_PATTERNS = [
  { name: '.lock().unwrap()', re: /\.lock\(\)\s*\.unwrap\(\)/ },
  { name: 'todo!()', re: /\btodo!\s*\(/ },
  { name: 'unimplemented!()', re: /\bunimplemented!\s*\(/ },
  { name: 'dbg!()', re: /\bdbg!\s*\(/ },
  { name: 'plugin_invoke', re: /\bplugin_invoke\b/ },
]

function walkRustFiles(dir, out = []) {
  let entries
  try {
    entries = readdirSync(dir, { withFileTypes: true })
  } catch {
    return out
  }
  for (const entry of entries) {
    if (['target', 'node_modules', '.git'].includes(entry.name)) continue
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) walkRustFiles(full, out)
    else if (entry.name.endsWith('.rs')) out.push(full)
  }
  return out
}

export function collectRustFiles(root = projectRoot) {
  return [
    ...walkRustFiles(path.join(root, 'crates')),
    ...walkRustFiles(path.join(root, 'plugins')),
    ...walkRustFiles(path.join(root, 'src')),
    ...walkRustFiles(path.join(root, 'daemon')),
    ...walkRustFiles(path.join(root, 'protocol')),
  ]
}

/**
 * Replace comments and string/char/raw-string literal contents with spaces while
 * preserving newlines, so brace matching and regex checks only see code tokens.
 */
export function stripRustCommentsAndStrings(src) {
  let out = ''
  let i = 0
  const n = src.length
  while (i < n) {
    const c = src[i]
    const d = src[i + 1]
    if (c === '/' && d === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' '
        i += 1
      }
      continue
    }
    if (c === '/' && d === '*') {
      let depth = 1
      out += '  '
      i += 2
      while (i < n && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') {
          depth += 1
          out += '  '
          i += 2
        } else if (src[i] === '*' && src[i + 1] === '/') {
          depth -= 1
          out += '  '
          i += 2
        } else {
          out += src[i] === '\n' ? '\n' : ' '
          i += 1
        }
      }
      continue
    }
    if (c === 'r' && (d === '"' || d === '#')) {
      let j = i + 1
      let hashes = 0
      while (src[j] === '#') {
        hashes += 1
        j += 1
      }
      if (src[j] === '"') {
        out += ' '.repeat(j - i + 1)
        i = j + 1
        const end = '"' + '#'.repeat(hashes)
        while (i < n) {
          if (src.startsWith(end, i)) {
            out += ' '.repeat(end.length)
            i += end.length
            break
          }
          out += src[i] === '\n' ? '\n' : ' '
          i += 1
        }
        continue
      }
    }
    if (c === '"') {
      out += ' '
      i += 1
      while (i < n) {
        if (src[i] === '\\') {
          out += '  '
          i += 2
          continue
        }
        if (src[i] === '"') {
          out += ' '
          i += 1
          break
        }
        out += src[i] === '\n' ? '\n' : ' '
        i += 1
      }
      continue
    }
    if (c === "'") {
      const next = src[i + 1]
      const isChar = next === '\\' || src[i + 2] === "'"
      if (isChar) {
        out += ' '
        i += 1
        while (i < n && src[i] !== "'") {
          if (src[i] === '\\') {
            out += '  '
            i += 2
          } else {
            out += ' '
            i += 1
          }
        }
        if (src[i] === "'") {
          out += ' '
          i += 1
        }
        continue
      }
    }
    out += c
    i += 1
  }
  return out
}

function findFunctionBodyBounds(stripped, fromIndex) {
  let parens = 0
  let brackets = 0
  for (let i = fromIndex; i < stripped.length; i += 1) {
    const c = stripped[i]
    if (c === '(') parens += 1
    else if (c === ')') parens = Math.max(0, parens - 1)
    else if (c === '[') brackets += 1
    else if (c === ']') brackets = Math.max(0, brackets - 1)
    else if (parens === 0 && brackets === 0) {
      // Bodyless declaration (trait method, extern fn): stop at `;` instead of
      // swallowing the next item's body.
      if (c === ';') return null
      if (c === '{') {
        let depth = 0
        for (let end = i; end < stripped.length; end += 1) {
          if (stripped[end] === '{') depth += 1
          else if (stripped[end] === '}') {
            depth -= 1
            if (depth === 0) return { open: i, end: end + 1 }
          }
        }
        return null
      }
    }
  }
  return null
}

function functionBodies(stripped, namePattern = /fn\s+(render\w*)\s*(?:<[^>]*>)?\s*\(/g) {
  const bodies = []
  const flags = namePattern.flags.includes('g') ? namePattern.flags : `${namePattern.flags}g`
  const re = new RegExp(namePattern.source, flags)
  let match
  while ((match = re.exec(stripped))) {
    const bounds = findFunctionBodyBounds(stripped, match.index)
    if (!bounds) continue
    bodies.push({
      name: match[1],
      offset: match.index,
      open: bounds.open,
      body: stripped.slice(bounds.open, bounds.end),
    })
  }
  return bodies
}

function findSideEffectTokenHits(body) {
  const found = []
  for (const token of RENDER_SIDE_EFFECTS) {
    let from = 0
    while (true) {
      const index = body.indexOf(token, from)
      if (index < 0) break
      found.push({ token, index })
      from = index + token.length
    }
  }
  found.sort((a, b) => a.index - b.index || b.token.length - a.token.length)
  const kept = []
  for (const hit of found) {
    const end = hit.index + hit.token.length
    if (kept.some((other) => hit.index < other.index + other.token.length && other.index < end)) continue
    kept.push(hit)
  }
  return kept
}

export function findRenderSideEffects(src, relPath = '<memory>') {
  const stripped = stripRustCommentsAndStrings(src)
  const hits = []
  for (const { name, offset, body } of functionBodies(stripped)) {
    const line = src.slice(0, offset).split('\n').length
    for (const hit of findSideEffectTokenHits(body)) {
      const bodyLine = body.slice(0, hit.index).split('\n').length
      hits.push({ file: relPath, fn: name, line: line + bodyLine - 1, token: hit.token })
    }
  }
  return hits
}

const SELF_CALL_RE = /\b(?:self\s*\.\s*|Self\s*::\s*)([A-Za-z_]\w*)\s*\(/g

/**
 * Non-blocking one-hop companion to findRenderSideEffects: for `self.helper(...)`
 * or `Self::helper(...)` calls inside production `render*` bodies, check whether a
 * same-file `fn helper` definition (with a body, not named render*) contains render
 * side-effect tokens. Reported at the helper's actual token line; never added to
 * `violations` by analyzeRepository.
 */
export function findIndirectRenderSideEffects(src, relPath = '<memory>') {
  const stripped = stripRustCommentsAndStrings(productionPart(src))
  const renders = functionBodies(stripped)
  if (renders.length === 0) return []

  const helpers = new Map()
  const allFns = functionBodies(stripped, /\bfn\s+([A-Za-z_]\w*)\s*(?:<[^>]*>)?\s*\(/g)
  for (const candidate of allFns) {
    if (candidate.name.startsWith('render')) continue
    if (!helpers.has(candidate.name)) helpers.set(candidate.name, [])
    helpers.get(candidate.name).push(candidate)
  }

  const hits = []
  const seen = new Set()
  for (const render of renders) {
    const callRe = new RegExp(SELF_CALL_RE.source, SELF_CALL_RE.flags)
    let match
    while ((match = callRe.exec(render.body))) {
      const helperName = match[1]
      const candidates = helpers.get(helperName)
      if (!candidates) continue
      for (const helper of candidates) {
        for (const tokenHit of findSideEffectTokenHits(helper.body)) {
          const absoluteIndex = helper.open + tokenHit.index
          const line = src.slice(0, absoluteIndex).split('\n').length
          const key = `${line}:${tokenHit.token}`
          if (seen.has(key)) continue
          seen.add(key)
          hits.push({
            file: relPath,
            fn: `${helperName} (called from ${render.name})`,
            line,
            token: tokenHit.token,
          })
        }
      }
    }
  }
  hits.sort((a, b) => a.line - b.line)
  return hits
}

function skipWhitespace(text, index) {
  let i = index
  while (i < text.length && /\s/.test(text[i])) i += 1
  return i
}

function skipBalancedBrackets(text, openIndex, openChar, closeChar) {
  let depth = 0
  for (let i = openIndex; i < text.length; i += 1) {
    if (text[i] === openChar) depth += 1
    else if (text[i] === closeChar) {
      depth -= 1
      if (depth === 0) return i + 1
    }
  }
  return text.length
}

function skipAttributesAndWhitespace(text, index) {
  let i = index
  while (i < text.length) {
    i = skipWhitespace(text, i)
    if (text[i] !== '#') break
    if (text[i + 1] === '!') i += 2
    else i += 1
    i = skipWhitespace(text, i)
    if (text[i] !== '[') break
    i = skipBalancedBrackets(text, i, '[', ']')
  }
  return i
}

function findRustItemEnd(text, itemStart) {
  let parens = 0
  let brackets = 0
  let angles = 0
  let inWhere = false
  for (let i = itemStart; i < text.length; i += 1) {
    const c = text[i]
    if (c === '(') parens += 1
    else if (c === ')') {
      // A `)` at depth 0 closes a tuple-struct body (field attribute case).
      if (parens === 0 && brackets === 0 && angles === 0 && !inWhere) return i
      parens = Math.max(0, parens - 1)
    } else if (c === '[') brackets += 1
    else if (c === ']') brackets = Math.max(0, brackets - 1)
    else if (c === '<') angles += 1
    else if (c === '>' && text[i - 1] !== '-' && text[i - 1] !== '=') angles = Math.max(0, angles - 1)
    else if (parens === 0 && brackets === 0) {
      if (angles === 0 && !inWhere && c === 'w' && text.startsWith('where', i)) {
        const before = i === 0 ? '' : text[i - 1]
        const after = text[i + 5] || ''
        if (!/[A-Za-z0-9_]/.test(before) && !/[A-Za-z0-9_]/.test(after)) {
          inWhere = true
          i += 4
          continue
        }
      }
      if (angles > 0) {
        // Inside generic arguments/parameters (`<P, S>`, `Result<T, E>`): skip
        // const-generic blocks and ignore their commas/semicolons.
        if (c === '{') i = skipBalancedBrackets(text, i, '{', '}') - 1
        continue
      }
      // Struct field / enum variant / tuple field: stop at `,` so later production
      // fields (or trailing `;` of a tuple struct) are never swallowed.
      if (!inWhere && c === ',') return i + 1
      // Last field of a braced struct/enum without trailing comma: keep the `}`.
      if (!inWhere && c === '}') return i
      if (c === ';') return i + 1
      if (c === '{') {
        const braceEnd = skipBalancedBrackets(text, i, '{', '}')
        const next = skipWhitespace(text, braceEnd)
        return text[next] === ';' ? next + 1 : braceEnd
      }
    }
  }
  return text.length
}

const CFG_TEST_ATTR = /#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]/g

/**
 * Return the production-only view of a Rust source file by masking single
 * items annotated with #[cfg(test)] (after stripping comments/strings so doc
 * comments and literals never look like attributes). Length and newlines are
 * preserved so line numbers stay accurate.
 */
function cfgTestRanges(stripped) {
  const ranges = []
  CFG_TEST_ATTR.lastIndex = 0
  let match
  while ((match = CFG_TEST_ATTR.exec(stripped))) {
    const start = match.index
    const itemStart = skipAttributesAndWhitespace(stripped, start + match[0].length)
    const end = findRustItemEnd(stripped, itemStart)
    ranges.push([start, end])
    if (end > CFG_TEST_ATTR.lastIndex) CFG_TEST_ATTR.lastIndex = end
  }
  return ranges
}

export function productionPart(src) {
  const stripped = stripRustCommentsAndStrings(src)
  const out = src.split('')
  for (const [start, end] of cfgTestRanges(stripped)) {
    for (let i = start; i < end; i += 1) {
      if (out[i] !== '\n') out[i] = ' '
    }
  }
  return out.join('')
}

/**
 * Count production lines in a Rust source file by excluding lines covered
 * exclusively by #[cfg(test)] items (including blank lines inside inline
 * #[cfg(test)] modules).
 */
export function countProductionLines(src) {
  if (!src) return 0
  const stripped = stripRustCommentsAndStrings(src)
  const ranges = cfgTestRanges(stripped)
  let count = 0
  let r = 0
  let pos = 0
  const n = src.length
  while (pos < n) {
    let nl = src.indexOf('\n', pos)
    if (nl < 0) nl = n
    const lineStart = pos
    const lineEnd = nl
    pos = nl + 1
    while (r < ranges.length && ranges[r][1] <= lineStart) r += 1
    if (r >= ranges.length || ranges[r][0] > lineEnd || (ranges[r][0] === lineEnd && lineStart < lineEnd)) {
      count += 1
      continue
    }
    // Line overlaps one or more #[cfg(test)] ranges; count it only if
    // non-whitespace characters exist outside all #[cfg(test)] ranges.
    let cursor = lineStart
    let j = r
    let hasProdCode = false
    while (j < ranges.length && ranges[j][0] < lineEnd) {
      if (ranges[j][0] > cursor && /\S/.test(src.slice(cursor, ranges[j][0]))) {
        hasProdCode = true
        break
      }
      cursor = Math.max(cursor, ranges[j][1])
      j += 1
    }
    if (!hasProdCode && cursor < lineEnd && /\S/.test(src.slice(cursor, lineEnd))) {
      hasProdCode = true
    }
    if (hasProdCode) count += 1
  }
  return count
}

export function countProductionUnwrapExpect(src) {
  return (productionPart(src).match(/\.unwrap\(\)|\.expect\(/g) || []).length
}

export function findBannedPatterns(src, relPath = '<memory>') {
  const stripped = stripRustCommentsAndStrings(productionPart(src))
  const hits = []
  for (const { name, re } of BANNED_PATTERNS) {
    const flags = re.flags.includes('g') ? re.flags : `${re.flags}g`
    const globalRe = new RegExp(re.source, flags)
    let match
    while ((match = globalRe.exec(stripped)) !== null) {
      const line = src.slice(0, match.index).split('\n').length
      hits.push({ file: relPath, line, pattern: name })
      if (match.index === globalRe.lastIndex) globalRe.lastIndex += 1
    }
  }
  hits.sort((a, b) => a.line - b.line)
  return hits
}

export function findScrollHandlerReentrancy(src, relPath = '<memory>') {
  const stripped = stripRustCommentsAndStrings(src)
  const hits = []
  let from = 0
  while (true) {
    const idx = stripped.indexOf('set_scroll_handler', from)
    if (idx < 0) break
    from = idx + 1
    const open = stripped.indexOf('{', idx)
    if (open < 0) continue
    let depth = 0
    let end = open
    for (; end < stripped.length; end += 1) {
      if (stripped[end] === '{') depth += 1
      else if (stripped[end] === '}') {
        depth -= 1
        if (depth === 0) {
          end += 1
          break
        }
      }
    }
    if (depth !== 0) continue
    const body = stripped.slice(open, end)
    if (/\blist_state\b/.test(body)) {
      const line = src.slice(0, idx).split('\n').length
      hits.push({ file: relPath, line })
    }
  }
  return hits
}

export function loadBaseline(root = projectRoot) {
  return JSON.parse(readFileSync(path.join(root, 'scripts', 'quality-baseline.json'), 'utf8'))
}

export function analyzeRepository(root = projectRoot, baseline = loadBaseline(root)) {
  const violations = []
  const files = collectRustFiles(root)
  const seenLines = new Map()
  let unwrapExpect = 0
  let banned = 0
  let render = 0
  const indirectRenderSideEffectDetails = []
  let scrollReentrancy = 0
  let oversizedFiles = 0
  let maxFileLines = 0
  let prodLines = 0
  for (const file of files) {
    const rel = path.relative(root, file).replaceAll('\\', '/')
    const src = readFileSync(file, 'utf8')
    const lines = src.split('\n').length
    seenLines.set(rel, lines)
    if (lines > maxFileLines) maxFileLines = lines
    if (lines > baseline.default_file_lines) oversizedFiles += 1
    const budget = baseline.file_lines[rel] ?? baseline.default_file_lines
    if (lines > budget) {
      violations.push(`${rel}: ${lines} lines exceeds budget ${budget}`)
    }
    if (isTestOnlyFile(rel)) continue
    for (const hit of findRenderSideEffects(src, rel)) {
      render += 1
      violations.push(`${hit.file}:${hit.line}: render side effect ${hit.token} in ${hit.fn}()`)
    }
    for (const hit of findIndirectRenderSideEffects(src, rel)) {
      indirectRenderSideEffectDetails.push(hit)
    }
    for (const hit of findBannedPatterns(src, rel)) {
      banned += 1
      violations.push(`${hit.file}:${hit.line}: banned pattern ${hit.pattern}`)
    }
    for (const hit of findScrollHandlerReentrancy(src, rel)) {
      scrollReentrancy += 1
      violations.push(`${hit.file}:${hit.line}: scroll handler must not touch ListState (re-entrant borrow panic)`)
    }
    prodLines += countProductionLines(src)
    unwrapExpect += countProductionUnwrapExpect(src)
  }
  for (const [rel, budget] of Object.entries(baseline.file_lines)) {
    const actual = seenLines.get(rel)
    if (actual === undefined) {
      violations.push(
        `stale baseline entry ${rel}: file no longer exists (remove from scripts/quality-baseline.json)`,
      )
    } else if (actual <= baseline.default_file_lines) {
      violations.push(
        `stale baseline entry ${rel}: ${actual} lines is within default_file_lines ${baseline.default_file_lines} (remove from scripts/quality-baseline.json)`,
      )
    } else if (budget <= baseline.default_file_lines) {
      violations.push(
        `invalid baseline entry ${rel}: budget ${budget} must exceed default_file_lines ${baseline.default_file_lines}`,
      )
    }
  }
  if (typeof baseline.max_oversized_files === 'number') {
    if (oversizedFiles > baseline.max_oversized_files) {
      violations.push(
        `oversized Rust files count ${oversizedFiles} exceeds ratchet max ${baseline.max_oversized_files}`,
      )
    }
    const baselineEntries = Object.keys(baseline.file_lines).length
    if (baselineEntries > baseline.max_oversized_files) {
      violations.push(
        `baseline file_lines has ${baselineEntries} entries, exceeding ratchet max_oversized_files ${baseline.max_oversized_files}`,
      )
    }
  }
  if (typeof baseline.max_file_lines === 'number' && maxFileLines > baseline.max_file_lines) {
    violations.push(
      `largest Rust file is ${maxFileLines} lines, exceeding ratchet max_file_lines ${baseline.max_file_lines}`,
    )
  }
  if (typeof baseline.max_prod_lines === 'number' && prodLines > baseline.max_prod_lines) {
    violations.push(
      `production Rust lines ${prodLines} exceeds ratchet max_prod_lines ${baseline.max_prod_lines}`,
    )
  }
  if (unwrapExpect > baseline.unwrap_expect_max) {
    violations.push(
      `production .unwrap()/.expect() count ${unwrapExpect} exceeds baseline ${baseline.unwrap_expect_max}`,
    )
  }
  return {
    ok: violations.length === 0,
    files: files.length,
    prodLines,
    maxProdLines: baseline.max_prod_lines,
    oversizedFiles,
    maxFileLines,
    unwrapExpect,
    unwrapExpectMax: baseline.unwrap_expect_max,
    bannedPatterns: banned,
    renderSideEffects: render,
    indirectRenderSideEffects: indirectRenderSideEffectDetails.length,
    indirectRenderSideEffectDetails,
    scrollReentrancy,
    violations,
  }
}

export function isTestOnlyFile(rel) {
  return /(^|\/)(tests?(_[^/]*)?\.rs|([^/]*_)?tests\/|[^/]*_tests?\.rs$|perf_guard\.rs$)/.test(rel)
}

function main() {
  const result = analyzeRepository()
  if (result.ok) {
    console.log(
      `check-quality PASS: ${result.files} Rust files, prod lines ${result.prodLines}${typeof result.maxProdLines === 'number' ? `/${result.maxProdLines}` : ''}, oversized ${result.oversizedFiles}, max lines ${result.maxFileLines}, unwrap/expect ${result.unwrapExpect}/${result.unwrapExpectMax}, render side effects 0, banned patterns 0, indirect render side effects ${result.indirectRenderSideEffects} (non-blocking)`,
    )
    return
  }
  console.error(
    `check-quality FAIL: ${result.violations.length} violation(s); prod lines ${result.prodLines}${typeof result.maxProdLines === 'number' ? `/${result.maxProdLines}` : ''}, unwrap/expect ${result.unwrapExpect}/${result.unwrapExpectMax}, render side effects ${result.renderSideEffects}, banned patterns ${result.bannedPatterns}, indirect render side effects ${result.indirectRenderSideEffects} (non-blocking)`,
  )
  for (const violation of result.violations) console.error(` - ${violation}`)
  process.exitCode = 1
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main()
}
