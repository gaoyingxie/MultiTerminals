// Builds ../editor/index.html: one self-contained file, because the editor frame's CSP allows only
// inline scripts and styles, data: images and fonts, with no network, workers or eval. Also writes
// ../THIRD_PARTY_NOTICES.txt from the packages that end up in the bundle.
// Usage: npm ci --ignore-scripts && node build.mjs
import { build, transform } from 'esbuild'
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import vm from 'node:vm'
import { gzipSync } from 'node:zlib'

const HERE = import.meta.dirname
const OUT_GZ = path.join(HERE, 'index.html.gz')
const NOTICES = path.join(HERE, 'THIRD_PARTY_NOTICES.txt')

const result = await build({
  entryPoints: [path.join(HERE, 'src', 'editor.js')],
  bundle: true,
  write: false,
  format: 'iife',
  platform: 'browser',
  mainFields: ['module', 'main'],
  target: 'chrome120',
  minify: true,
  legalComments: 'none',
  metafile: true,
  logLevel: 'warning',
  absWorkingDir: HERE,
  define: { 'process.env.NODE_ENV': '"production"' },
  alias: {
    setimmediate: path.join(HERE, 'src', 'set-immediate.js'),
    'readable-stream': path.join(HERE, 'src', 'no-node-stream.js'),
    stream: path.join(HERE, 'src', 'no-node-stream.js')
  },
  // JSZip's browser field selects a prebundled file that carries the setImmediate polyfill with its
  // new Function fallback. Bundle its original entry so the CSP-safe alias above applies instead.
  plugins: [{
    name: 'jszip-source',
    setup(builder) {
      builder.onResolve({ filter: /^jszip$/ }, () => ({
        path: path.join(HERE, 'node_modules', 'jszip', 'lib', 'index.js'), namespace: 'jszip-source'
      }))
      builder.onLoad({ filter: /.*/, namespace: 'jszip-source' }, ({ path: file }) => ({
        contents: readFileSync(file, 'utf8'), loader: 'js', resolveDir: path.dirname(file)
      }))
    }
  }]
})
const css = (
  await transform(readFileSync(path.join(HERE, 'src', 'editor.css'), 'utf8'), { loader: 'css', minify: true })
).code.trim()

// Why: `<!--` then `<script` inside an inline script puts the HTML parser in a state where `</script>`
// no longer ends it. Every occurrence is inside a string or regex literal, where `\x3C` reads the same.
const js = result.outputFiles[0].text.replace(/<(!--|script)/gi, '\\x3C$1').trim()
new vm.Script(js)
if (/<\/script/i.test(js) || /<\/style/i.test(css)) {
  throw new Error('the bundle contains a closing script or style tag; it cannot be inlined')
}
if (/\beval\(|new Function\(/.test(js)) {
  throw new Error('the bundle contains eval or new Function; the frame CSP refuses both')
}

const html = `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>Presentation Reviewer</title>
<style>${css}</style>
<!--MT_REVIEWER_HEAD-->
</head>
<body>
<div class="app">
<div class="search-bar" id="search-bar" role="search" hidden><input id="search" type="search" placeholder="Find in presentation" aria-label="Find in presentation" autocomplete="off" spellcheck="false"><span id="search-count" class="search-count" aria-live="polite"></span><button id="search-prev" type="button" class="icon" title="Previous match (Shift+Enter)" aria-label="Previous match"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 15 6-6 6 6"/></svg></button><button id="search-next" type="button" class="icon" title="Next match (Enter)" aria-label="Next match"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></button><button id="close-search" type="button" title="Close (Esc)" aria-label="Close find">×</button></div>
<div class="main">
<nav class="thumbs" id="thumbs" aria-label="Slides" hidden></nav>
<div class="content">
<div class="viewport" id="viewport" tabindex="0" aria-label="Presentation preview"><div class="slides" id="slides"></div></div>
<div class="message" id="message" role="status"></div>
<div class="review-layer" id="review-layer" aria-hidden="true">
<div class="rv-hover" id="rv-hover" hidden></div>
<div class="rv-drag" id="rv-drag" hidden></div>
<div class="rv-covered" id="rv-covered"></div>
<div class="rv-anchors" id="rv-anchors"></div>
<div class="review-bubble" id="review-bubble" hidden>
<div class="rb-head"><span class="rb-title" id="rb-title"></span><span class="rb-meta" id="rb-meta"></span><button id="rb-close" type="button" class="rb-close" title="Cancel (Esc)" aria-label="Cancel comment">×</button></div>
<textarea id="rb-text" rows="3" placeholder="Write a comment…" aria-label="Comment text"></textarea>
<div class="rb-actions"><span class="rb-hint">Ctrl+Enter to save · Esc to cancel</span><button id="rb-save" type="button" class="rb-primary">Save</button></div>
</div>
</div>
</div>
<aside class="review-panel" id="review-panel" aria-label="Review comments" hidden>
<div class="rp-header">
<div class="rp-title-row"><span class="rp-title">Reviews</span><span class="rp-total" id="rp-count">0</span></div>
<div class="rp-file" id="rp-file" data-tone="muted">Open a presentation to identify the file</div>
<input id="rp-file-hint" class="rp-file-hint" type="text" placeholder="File path or name (optional when unmatched)" aria-label="File path or name" autocomplete="off" spellcheck="false" hidden>
<div class="rp-target-row">
<select id="rp-terminal" aria-label="Send target"></select>
<button id="rp-refresh-targets" type="button" class="icon" title="Refresh chats and terminals" aria-label="Refresh send targets"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><path d="M21 3v6h-6"/></svg></button>
</div>
<button id="rp-send-all" type="button" class="rp-send">Send pending (0)</button>
<div class="rp-status" id="rp-status" role="status" hidden></div>
</div>
<div class="rp-filters">
<div class="rp-seg" role="group" aria-label="Filter by slide">
<button type="button" data-filter-slide="current" aria-pressed="true">Current slide</button>
<button type="button" data-filter-slide="all" aria-pressed="false">All</button>
</div>
<div class="rp-seg" role="group" aria-label="Filter by status">
<button type="button" data-filter-status="pending" aria-pressed="true">Pending (0)</button>
<button type="button" data-filter-status="sent" aria-pressed="false">Sent (0)</button>
<button type="button" data-filter-status="any" aria-pressed="false">All (0)</button>
</div>
</div>
<div class="rp-tools">
<label class="rp-toggle"><input id="rp-show-sent" type="checkbox">Show sent on canvas</label>
<div class="rp-batch">
<button id="rp-resolve-sent" type="button" class="rp-link" disabled>Resolve all sent (0)</button>
<button id="rp-clear-resolved" type="button" class="rp-link" disabled>Clear resolved (0)</button>
</div>
</div>
<div class="rp-list" id="rp-list"></div>
</aside>
</div>
<section class="notes" id="notes" aria-labelledby="notes-title" hidden><div class="notes-title" id="notes-title">Notes</div><div class="notes-text" id="notes-text"></div></section>
<div class="link-bar" id="link-bar" hidden><label for="link">Copy link address</label><input id="link" readonly aria-label="Link address"><button id="close-link" type="button" aria-label="Close link address">×</button></div>
<div class="footer">
<button id="toggle-thumbs" type="button" class="icon" title="Slide thumbnails" aria-label="Slide thumbnails" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/></svg></button>
<span class="separator"></span>
<button id="prev" type="button" title="Previous slide" aria-label="Previous slide">‹</button>
<span class="slide-nav"><input id="slide-input" class="slide-input" inputmode="numeric" autocomplete="off" aria-label="Go to slide number"><span id="slide-total" class="slide-total"></span></span>
<button id="next" type="button" title="Next slide" aria-label="Next slide">›</button>
<span class="separator"></span>
<button id="out" type="button" title="Zoom out (Ctrl −)" aria-label="Zoom out">−</button>
<button id="fit" type="button" title="Fit to width (Ctrl 0)" aria-label="Fit to width">Fit</button>
<button id="page" type="button" title="Fit whole slide" aria-label="Fit whole slide">Page</button>
<button id="in" type="button" title="Zoom in (Ctrl +)" aria-label="Zoom in">+</button>
<span id="percent" class="percent">100%</span>
<span class="separator"></span>
<button id="toggle-search" type="button" class="icon" title="Find (Ctrl F)" aria-label="Find" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg></button>
<button id="toggle-notes" type="button" class="icon" title="Speaker notes" aria-label="Speaker notes" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 3h9l4 4v14H6z"/><path d="M9 11h7M9 15h7"/></svg></button>
<span class="separator"></span>
<button id="toggle-review" type="button" title="Review mode (C): click an element or drag a region to comment" aria-label="Review mode" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><path d="M12 8v6M9 11h6"/></svg><span class="button-text">Review</span><span id="review-count" class="footer-badge" hidden>0</span></button>
<button id="toggle-reviews" type="button" class="icon" title="Review comments" aria-label="Review comments" aria-pressed="false"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/></svg></button>
<span id="status" class="status" role="status" hidden></span>
<span class="label">Presentation · Read only</span>
<span id="count" class="visually-hidden" aria-live="polite"></span>
</div>
</div>
<script>${js}</script>
</body>
</html>
`
mkdirSync(path.dirname(OUT_GZ), { recursive: true })
const gz = gzipSync(Buffer.from(html, 'utf8'), { level: 9 })
writeFileSync(OUT_GZ, gz)

// Notices: every npm package with code in the bundle, with the licence text it ships.
const packages = new Map()
for (const rawInput of Object.keys(result.metafile.inputs)) {
  const input = rawInput.replace(/^jszip-source:/, '')
  const at = input.lastIndexOf('node_modules/')
  if (at === -1) continue
  const name = /^(?:@[^/]+\/)?[^/]+/.exec(input.slice(at + 'node_modules/'.length))[0]
  const dir = path.resolve(HERE, input.slice(0, at), 'node_modules', name)
  packages.set(dir, { ...JSON.parse(readFileSync(path.join(dir, 'package.json'), 'utf8')), dir })
}
const licenceText = (pkg) => {
  const file = readdirSync(pkg.dir).find((entry) => /^(licen[cs]e|copying)(\.|$)/i.test(entry))
  if (!file) throw new Error(`${pkg.name} ships no licence file`)
  const text = readFileSync(path.join(pkg.dir, file), 'utf8').replace(/\r\n/g, '\n').trim()
  // Apache-2.0 asks redistributions to carry the package's NOTICE file along with its licence.
  const notice = readdirSync(pkg.dir).find((entry) => /^notice(\.|$)/i.test(entry))
  return notice ? `${text}\n\n${readFileSync(path.join(pkg.dir, notice), 'utf8').replace(/\r\n/g, '\n').trim()}` : text
}
const sections = [...packages.values()]
  .sort((a, b) => a.name.localeCompare(b.name))
  .map((pkg) => `${pkg.name}@${pkg.version} (${pkg.license})\n${pkg.homepage ?? ''}\n\n${licenceText(pkg)}`)
writeFileSync(
  NOTICES,
  `Presentation Reviewer's editor/index.html bundles the following software.\n\n` +
    `${sections.join(`\n\n${'='.repeat(78)}\n\n`)}\n`
)

console.log(`editor/index.html.gz: ${gz.byteLength} bytes (raw ${Buffer.byteLength(html)} bytes), ${packages.size} packages`)