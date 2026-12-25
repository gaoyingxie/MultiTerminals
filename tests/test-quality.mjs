// Unit checks for the executable quality guardrail scanner plus a repository run.
// Pure Node: no cargo, no network, no file writes.

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import {
  analyzeRepository,
  collectRustFiles,
  countProductionLines,
  countProductionUnwrapExpect,
  findBannedPatterns,
  findIndirectRenderSideEffects,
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
    '/daemon/src/sessions.rs',
    '/protocol/src/lib.rs',
    '/src/main.rs',
    '/plugins/mt-plugin-bots/src/lib.rs',
    '/crates/mt-core/src/state_file.rs',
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
  assert.equal(isTestOnlyFile('crates/demo/src/view/state_tests.rs'), true)
  assert.equal(isTestOnlyFile('crates/demo/src/tests.rs'), true)
  assert.equal(isTestOnlyFile('crates/mt-gpui-chat/src/ported_tests/mod.rs'), true)
  assert.equal(isTestOnlyFile('crates/mt-gpui-chat/src/ported_tests/case_a.rs'), true)
  assert.equal(isTestOnlyFile('plugins/mt-plugin-bots/src/perf_guard.rs'), true)
  assert.equal(isTestOnlyFile('crates/demo/src/state.rs'), false)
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
    file_lines: { 'crates/mt-core/src/does_not_exist.rs': 3000 },
  })
  assert.equal(staleMissing.ok, false)
  assert.ok(staleMissing.violations.some((v) => v.includes('stale baseline entry') && v.includes('does_not_exist.rs')))

  const staleUnderDefault = analyzeRepository(undefined, {
    unwrap_expect_max: 999,
    default_file_lines: 2500,
    max_oversized_files: 99,
    max_file_lines: 99999,
    file_lines: { 'src/main.rs': 2600 },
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

check('package.json verify runs npm test, typecheck and cargo check --all-targets', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
  const verify = pkg.scripts.verify
  assert.ok(verify.includes('npm test'), `verify must still run npm test: ${verify}`)
  assert.ok(verify.includes('npm run typecheck'), `verify must still run typecheck: ${verify}`)
  assert.ok(
    verify.includes('cargo check --workspace --all-targets --locked'),
    `verify must check all Rust targets including tests: ${verify}`,
  )
  assert.ok(verify.indexOf('npm test') < verify.indexOf('cargo check'), 'fast node tests run before cargo check')
})

check('findBannedPatterns reports every occurrence, not just the first per pattern', () => {
  const src = [
    'fn first() { dbg!(1); }',
    'fn second() { dbg!(2); }',
    '#[cfg(test)] fn test_only() { dbg!(3); todo!(); }',
    'fn third() { todo!(); todo!("later"); }',
  ].join('\n')
  const hits = findBannedPatterns(src, 'demo/src/lib.rs')
  const dbgHits = hits.filter((hit) => hit.pattern === 'dbg!()')
  assert.equal(dbgHits.length, 2, `expected two dbg! hits outside tests, got ${JSON.stringify(hits)}`)
  assert.deepEqual(dbgHits.map((hit) => hit.line), [1, 2])
  assert.ok(dbgHits.every((hit) => hit.file === 'demo/src/lib.rs'))

  const todoHits = hits.filter((hit) => hit.pattern === 'todo!()')
  assert.equal(todoHits.length, 2, `two todo! on one production line must both be reported: ${JSON.stringify(hits)}`)
  assert.deepEqual(todoHits.map((hit) => hit.line), [4, 4])
})

check('findIndirectRenderSideEffects flags self.helper() IO and points at the token line', () => {
  const src = [
    'impl Foo {',
    '  fn render_foo(&mut self) {',
    '    self.load_stuff();',
    '  }',
    '  fn load_stuff(&self) {',
    '    let _s = std::fs::read_to_string("a");',
    '  }',
    '}',
  ].join('\n')
  assert.deepEqual(findRenderSideEffects(src), [], 'direct scan alone misses the helper call')
  const hits = findIndirectRenderSideEffects(src, 'crates/demo/src/view.rs')
  assert.ok(hits.length >= 1, `expected indirect side effect hits, got ${JSON.stringify(hits)}`)
  assert.ok(hits.some((hit) => hit.token === 'read_to_string'))
  for (const hit of hits) {
    assert.deepEqual(Object.keys(hit).sort(), ['file', 'fn', 'line', 'token'])
    assert.equal(hit.file, 'crates/demo/src/view.rs')
    assert.equal(hit.line, 6, `token line should be the read_to_string line (6), got ${hit.line}`)
    assert.ok(hit.fn.includes('load_stuff') && hit.fn.includes('render_foo'), hit.fn)
  }
})

check('findIndirectRenderSideEffects handles Self::helper() associated calls', () => {
  const src = [
    'impl Foo {',
    '  fn render_list(&self) {',
    '    Self::read_cache();',
    '  }',
    '  fn read_cache() -> String {',
    '    std::thread::sleep(std::time::Duration::from_millis(1));',
    '    String::new()',
    '  }',
    '}',
  ].join('\n')
  const hits = findIndirectRenderSideEffects(src, 'view.rs')
  assert.ok(hits.length >= 1)
  assert.ok(hits.every((hit) => hit.line === 6))
  assert.ok(hits.some((hit) => hit.token === 'thread::sleep' || hit.token === 'std::thread::sleep'))
})

check('findIndirectRenderSideEffects ignores non-self receivers and uncalled helpers', () => {
  const otherReceiver = [
    'impl Foo {',
    '  fn render_foo(&mut self, other: &Bar) {',
    '    other.load_stuff();',
    '  }',
    '  fn load_stuff(&self) { std::fs::read_to_string("a"); }',
    '}',
  ].join('\n')
  assert.deepEqual(findIndirectRenderSideEffects(otherReceiver), [])

  const uncalledHelper = [
    'impl Foo {',
    '  fn render_foo(&mut self) { self.helper2(); }',
    '  fn helper(&self) { std::fs::read_to_string("a"); }',
    '  fn helper2(&self) -> u32 { 42 }',
    '}',
  ].join('\n')
  assert.deepEqual(findIndirectRenderSideEffects(uncalledHelper), [])
})

check('findIndirectRenderSideEffects skips bodyless fn declarations, render* helpers and test code', () => {
  // A bodyless `fn load_stuff(&self);` must NOT borrow the body of the next function.
  const traitDecl = [
    'trait Loader {',
    '  fn load_stuff(&self);',
    '}',
    'fn unrelated() { std::fs::read_to_string("x"); }',
    'impl Foo { fn render_foo(&self) { self.load_stuff(); } }',
  ].join('\n')
  assert.deepEqual(findIndirectRenderSideEffects(traitDecl), [])

  // Calls to render* helpers are already scanned directly; indirect scan must not duplicate them.
  const renderChain = [
    'impl Foo {',
    '  fn render_outer(&self) { self.render_inner(); }',
    '  fn render_inner(&self) { std::fs::read_to_string("x"); }',
    '}',
  ].join('\n')
  assert.deepEqual(findIndirectRenderSideEffects(renderChain), [])
  const directHits = findRenderSideEffects(renderChain)
  assert.ok(directHits.length >= 1 && directHits.every((hit) => hit.fn === 'render_inner'))

  // Helpers annotated with #[cfg(test)] are not production helpers, and comments/strings never match.
  const testHelperAndComments = [
    '#[cfg(test)] fn load_fixture(&self) { std::fs::read_to_string("x"); }',
    'impl Foo {',
    '  fn render_foo(&self) {',
    '    // self.load_stuff();',
    '    let _s = "self.load_stuff()";',
    '    self.load_fixture();',
    '  }',
    '  fn load_stuff(&self) { std::fs::read_to_string("x"); }',
    '}',
  ].join('\n')
  assert.deepEqual(findIndirectRenderSideEffects(testHelperAndComments), [])
})

check('analyzeRepository exposes non-blocking indirectRenderSideEffects fields', () => {
  const result = analyzeRepository()
  assert.ok(Number.isInteger(result.indirectRenderSideEffects) && result.indirectRenderSideEffects >= 0)
  assert.ok(Array.isArray(result.indirectRenderSideEffectDetails))
  assert.equal(result.indirectRenderSideEffectDetails.length, result.indirectRenderSideEffects)
  for (const hit of result.indirectRenderSideEffectDetails) {
    assert.deepEqual(Object.keys(hit).sort(), ['file', 'fn', 'line', 'token'])
  }
  assert.equal(result.ok, result.violations.length === 0)
  for (const detail of result.indirectRenderSideEffectDetails) {
    const formatted = `${detail.file}:${detail.line}: render side effect ${detail.token} in ${detail.fn}()`
    assert.ok(!result.violations.includes(formatted), 'indirect hits must not be pushed into violations')
  }
})

check('countProductionUnwrapExpect and productionPart respect exact cfg(test) boundaries', () => {
  // #[cfg(test)] module masked completely; code after it still production.
  const modTest = [
    'impl Foo {',
    '  fn a(&self) -> u32 { self.v.unwrap() }',
    '}',
    '#[cfg(test)]',
    'mod tests {',
    '  fn t() { x.unwrap(); y.expect("t"); }',
    '}',
    'fn tail() { z.unwrap(); }',
  ].join('\n')
  assert.equal(countProductionUnwrapExpect(modTest), 2)
  const maskedMod = productionPart(modTest)
  assert.ok(!maskedMod.includes('mod tests'))
  assert.ok(maskedMod.includes('fn tail() { z.unwrap(); }'))

  // Plain impl method unwrap counts.
  assert.equal(countProductionUnwrapExpect('impl Bar { pub fn get(&self) -> u32 { self.x.unwrap() } }'), 1)

  // cfg(not(test)) must never be treated as cfg(test).
  assert.equal(countProductionUnwrapExpect('#[cfg(not(test))]\nfn prod() { x.unwrap(); y.expect("e"); }'), 2)

  // Compound cfg expressions containing test do NOT match pure #[cfg(test)] and stay production.
  for (const attr of [
    '#[cfg(all(test, feature = "x"))]',
    '#[cfg(any(test, feature = "y"))]',
    '#[cfg(test, feature = "z")]',
    '#[cfg_attr(test, allow(dead_code))]',
    '#[ cfg ( test , feature = "w" ) ]',
  ]) {
    const src = `${attr}\nfn item() { x.unwrap(); }`
    assert.equal(countProductionUnwrapExpect(src), 1, `${attr} must not hide production code`)
  }

  // Pure #[cfg(test)] with varied whitespace is still masked.
  assert.equal(countProductionUnwrapExpect('# [ cfg ( test ) ]\nfn helper() { x.unwrap(); }'), 0)
})

check('productionPart handles cfg(test) on struct fields, where-clause commas and macros cleanly', () => {
  const fieldCase = [
    'struct Config {',
    '  #[cfg(test)]',
    '  pub override_cache: Option<String>,',
    '  pub real_path: String,',
    '}',
    'fn prod() { x.unwrap(); y.expect("ok"); }',
  ].join('\n')
  assert.equal(countProductionUnwrapExpect(fieldCase), 2)
  const prodFieldPart = productionPart(fieldCase)
  assert.ok(prodFieldPart.includes('pub real_path: String,'), 'sibling field must remain in productionPart')
  assert.ok(!prodFieldPart.includes('override_cache'), 'cfg(test) field itself is masked')
  assert.ok(prodFieldPart.includes('struct Config {'), 'enclosing struct header is kept')

  const genericFieldCase = [
    'struct MapHolder {',
    '  #[cfg(test)] a: HashMap<String, u32>, b: u32,',
    '}',
    '#[cfg(test)] struct TupleOnly(#[cfg(test)] u32, u32);',
  ].join('\n')
  const genericPart = productionPart(genericFieldCase)
  assert.ok(genericPart.includes('b: u32,'), 'generic type comma inside <...> must not end field mask early')

  const whereCase = [
    '#[cfg(test)]',
    'fn helper<T: Clone>(x: T) -> Result<Vec<String>, String>',
    'where',
    '  T: std::fmt::Debug,',
    '  T: Send,',
    '{',
    '  x.unwrap();',
    '}',
    'fn prod() { y.unwrap(); }',
  ].join('\n')
  assert.equal(countProductionUnwrapExpect(whereCase), 1, 'where-clause comma must not split fn item early')

  const macroCase = [
    '#[cfg(test)]',
    'thread_local! {',
    '  static COUNTER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };',
    '}',
    'fn prod() { z.unwrap(); }',
  ].join('\n')
  assert.equal(countProductionUnwrapExpect(macroCase), 1)
  assert.ok(!productionPart(macroCase).includes('COUNTER'))
})
console.log(`test-quality: ${checks} checks passed`)
