// Unit checks for the executable quality guardrail scanner plus a repository run.
// Pure Node: no cargo, no network.

import assert from 'node:assert/strict'
import {
  analyzeRepository,
  collectRustFiles,
  countProductionLines,
  countProductionUnwrapExpect,
  findBannedPatterns,
  findScrollHandlerReentrancy,
  findRenderSideEffects,
  stripRustCommentsAndStrings,
  isTestOnlyFile,
  productionPart,
} from '../scripts/check-quality.mjs'

let checks = 0
function check(name, fn) {
  fn()
  checks += 1
  console.log(`ok - ${name}`)
}

check('strips comments and string literals but keeps code structure', () => {
  const src = 'fn render() { let s = "sync_session"; /* fs:: */ // File::\n  self.update(cx); }'
  const stripped = stripRustCommentsAndStrings(src)
  assert.ok(!stripped.includes('sync_session'))
  assert.ok(!stripped.includes('fs::'))
  assert.ok(!stripped.includes('File::'))
  assert.ok(stripped.includes('self.update(cx)'))
})

check('detects blocking or disk side effects in render functions', () => {
  const hits = findRenderSideEffects(
    'impl Render for X { fn render(&mut self, cx: &mut Context<Self>) { self.sync_session(0, cx); std::fs::write(p, b); } }',
  )
  assert.deepEqual(
    hits.map((hit) => hit.token).sort(),
    ['std::fs', 'sync_session'],
  )
})

check('allows pure render bodies with calls inside string literals', () => {
  const hits = findRenderSideEffects(
    'impl Render for X { fn render(&mut self) { div().child("sync_session / fs::read_to_string"); } }',
  )
  assert.deepEqual(hits, [])
})

check('finds banned patterns only in code, not comments or strings', () => {
  assert.deepEqual(
    findBannedPatterns('// todo!() plugin_invoke\nfn x() { let a = "dbg!() plugin_invoke"; }'),
    [],
  )
  const hits = findBannedPatterns('fn x() { let g = m.lock().unwrap(); todo!(); plugin_invoke("bots"); }')
  assert.deepEqual(
    hits.map((hit) => hit.pattern).sort(),
    ['.lock().unwrap()', 'plugin_invoke', 'todo!()'],
  )
})

check('scans every workspace member including daemon, protocol and root entry', () => {
  const files = collectRustFiles().map((file) => file.replaceAll('\\', '/'))
  for (const suffix of [
    '/src-tauri/daemon/src/sessions.rs',
    '/src-tauri/protocol/src/lib.rs',
    '/src-tauri/src/main.rs',
    '/src-tauri/plugins/mt-plugin-bots/src/lib.rs',
    '/src-tauri/crates/mt-core/src/state_file.rs',
  ]) {
    assert.ok(files.some((file) => file.endsWith(suffix)), `missing ${suffix}`)
  }
})

check('counts unwrap and expect before the inline test module only', () => {
  const src = 'fn a() { x.unwrap(); y.expect("ok"); }\n#[cfg(test)]\nmod tests { fn t() { z.unwrap(); } }'
  assert.equal(countProductionUnwrapExpect(src), 2)
})

check('repository passes quality budgets and render side-effect checks', () => {
  const result = analyzeRepository()
  assert.equal(result.ok, true, result.violations.join('\n'))
  assert.equal(result.renderSideEffects, 0)
  assert.equal(result.bannedPatterns, 0)
  assert.ok(result.unwrapExpect <= result.unwrapExpectMax)
})

check('detects scroll handlers that touch ListState and would re-entrantly borrow', () => {
  const bad = 'view.list_state.set_scroll_handler(move |event, _window, cx| { entity.update(cx, |this, cx| { let _ = this.list_state.is_scrolled_to_end(); }); });'
  assert.equal(findScrollHandlerReentrancy(bad).length, 1)
  const good = 'view.list_state.set_scroll_handler(move |event, _window, cx| { entity.update(cx, |this, cx| { this.visible = event.is_scrolled; }); });'
  assert.deepEqual(findScrollHandlerReentrancy(good), [])
})

check('treats external *_tests.rs, ported_tests/ and perf_guard.rs modules as test-only', () => {
  assert.equal(isTestOnlyFile('src-tauri/crates/demo/src/view/state_tests.rs'), true)
  assert.equal(isTestOnlyFile('src-tauri/crates/demo/src/tests.rs'), true)
  assert.equal(isTestOnlyFile('src-tauri/crates/mt-gpui-chat/src/ported_tests/mod.rs'), true)
  assert.equal(isTestOnlyFile('src-tauri/crates/mt-gpui-chat/src/ported_tests/case_a.rs'), true)
  assert.equal(isTestOnlyFile('src-tauri/plugins/mt-plugin-bots/src/perf_guard.rs'), true)
  assert.equal(isTestOnlyFile('src-tauri/crates/demo/src/state.rs'), false)
})

check('productionPart masks only test-annotated items and preserves later code', () => {
  const src = [
    'fn before() { x.unwrap(); }',
    '#[cfg(test)] mod tests;',
    'fn after() { y.unwrap(); todo!() }',
    '#[cfg(test)] use std::time::SystemTime;',
    'fn tail() { z.expect("ok"); }',
  ].join('\n')
  assert.equal(productionPart(src).split('\n').length, src.split('\n').length)
  assert.equal(countProductionUnwrapExpect(src), 3)
  assert.deepEqual(findBannedPatterns(src).map((hit) => hit.pattern), ['todo!()'])
})
check('doc comments mentioning cfg(test) do not hide production code', () => {
  const src = '/// mentions #[cfg(test)]\nfn prod() { x.unwrap(); }\n#[cfg(test)]\nfn helper() { y.unwrap(); }\n'
  assert.equal(countProductionUnwrapExpect(src), 1)
  assert.equal(finBannedCount(src), 0)
})
function finBannedCount(src) {
  return findBannedPatterns(src).length
}

check('excludes stacked test attributes and inline test blocks', () => {
  const stacked = '#[cfg(test)]\n#[allow(clippy::too_many_arguments)]\nfn helper() { x.unwrap(); }\nfn prod() { y.unwrap(); }\n'
  assert.equal(countProductionUnwrapExpect(stacked), 1)
  const inline = 'fn f() { #[cfg(test)] { x.todo!(); y.unwrap(); } #[cfg(not(test))] { z.unwrap(); } }\nfn prod() { w.expect("ok"); }\n'
  assert.equal(countProductionUnwrapExpect(inline), 2)
})

check('detects render side effects inside generic render functions', () => {
  const hits = findRenderSideEffects('impl X { fn render_blocks<F>(&self) { self.sync_session(); } }')
  assert.deepEqual(hits.map((hit) => hit.token), ['sync_session'])
})

check('ratchet rejects stale baseline entries and oversized count/max-lines regressions', () => {
  const clean = analyzeRepository()
  assert.equal(clean.ok, true)
  const staleMissing = analyzeRepository(undefined, {
    unwrap_expect_max: 999,
    default_file_lines: 2500,
    max_oversized_files: 99,
    max_file_lines: 99999,
    file_lines: { 'src-tauri/crates/mt-core/src/does_not_exist.rs': 3000 },
  })
  assert.equal(staleMissing.ok, false)
  assert.ok(staleMissing.violations.some((v) => v.includes('stale baseline entry') && v.includes('does_not_exist.rs')))

  const staleUnderDefault = analyzeRepository(undefined, {
    unwrap_expect_max: 999,
    default_file_lines: 2500,
    max_oversized_files: 99,
    max_file_lines: 99999,
    file_lines: { 'src-tauri/src/main.rs': 2600 },
  })
  assert.equal(staleUnderDefault.ok, false)
  assert.ok(staleUnderDefault.violations.some((v) => v.includes('stale baseline entry') && v.includes('main.rs')))

  const tooManyOversized = analyzeRepository(undefined, {
    unwrap_expect_max: 999,
    default_file_lines: 2500,
    max_oversized_files: 0,
    max_file_lines: 99999,
    file_lines: {},
  })
  assert.equal(tooManyOversized.ok, false)
  assert.ok(tooManyOversized.violations.some((v) => v.includes('oversized Rust files count')))
})

check('countProductionLines excludes inline #[cfg(test)] items and their internal blank lines', () => {
  const src = [
    'fn prod_a() {}',
    '',
    'fn prod_b() {',
    '    #[cfg(test)] { let _ = 1; } let _ = 2;',
    '}',
    '#[cfg(test)]',
    'mod tests {',
    '    #[test]',
    '    fn t() {',
    '',
    '        assert!(true);',
    '    }',
    '}',
    '',
  ].join('\n')
  assert.equal(countProductionLines(src), 5)
})

check('max_prod_lines ratchet rejects production line count regressions', () => {
  const clean = analyzeRepository()
  assert.equal(clean.ok, true)
  assert.equal(typeof clean.prodLines, 'number')
  assert.ok(clean.prodLines > 0)
  assert.ok(clean.prodLines <= clean.maxProdLines)

  const overBudget = analyzeRepository(undefined, {
    unwrap_expect_max: 999,
    max_prod_lines: clean.prodLines - 1,
    default_file_lines: 2500,
    max_oversized_files: 99,
    max_file_lines: 99999,
    file_lines: {},
  })
  assert.equal(overBudget.ok, false)
  assert.ok(
    overBudget.violations.some((v) => v.includes('max_prod_lines')),
    `expected max_prod_lines violation, got: ${overBudget.violations.join('; ')}`,
  )
})
console.log(`test-quality: ${checks} checks passed`)
