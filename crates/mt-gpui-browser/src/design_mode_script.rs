//! Self-contained page injection scripts for WebView2 Design Mode.
//!
//! Creates a closed Shadow DOM overlay with a blue highlight box and
//! selector/dimension pill, drills into open Shadow DOM and same-origin
//! iframes, intercepts clicks, extracts React `_debugSource`, and tags every
//! `window.ipc.postMessage` payload with the active 16-byte nonce.

/// Build the self-contained IIFE injected into the page when Design Mode turns on.
pub fn build_enable_script(nonce: &str) -> String {
    let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    let template = r##"(function() {
  var KEY = '__mtDesignModeCtrl';
  if (window[KEY] && typeof window[KEY].teardown === 'function') {
    window[KEY].teardown();
  }
  var NONCE = __MT_NONCE__;
  var host = document.createElement('div');
  host.setAttribute('data-mt-design-overlay', '1');
  host.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;margin:0;padding:0;border:0;';
  var shadow = host.attachShadow({ mode: 'closed' });
  var style = document.createElement('style');
  style.textContent = [
    '.box{position:fixed;box-sizing:border-box;border:2px solid #3b82f6;background:rgba(59,130,246,0.14);border-radius:2px;pointer-events:none;display:none;}',
    '.tip{position:fixed;max-width:420px;padding:3px 7px;border-radius:4px;background:rgba(15,23,42,0.94);color:#f8fafc;font:600 11px/1.35 ui-monospace,SFMono-Regular,Consolas,monospace;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;box-shadow:0 4px 12px rgba(0,0,0,0.35);pointer-events:none;display:none;}'
  ].join('');
  var box = document.createElement('div');
  box.className = 'box';
  var tip = document.createElement('div');
  tip.className = 'tip';
  shadow.appendChild(style);
  shadow.appendChild(box);
  shadow.appendChild(tip);
  (document.documentElement || document.body).appendChild(host);

  var currentHit = null;
  var prevCursor = document.documentElement ? document.documentElement.style.cursor : '';
  if (document.documentElement) { document.documentElement.style.cursor = 'crosshair'; }

  function cssEscapeIdent(str) {
    if (window.CSS && typeof window.CSS.escape === 'function') { return window.CSS.escape(str); }
    return String(str).replace(/[^a-zA-Z0-9_-]/g, '\\$&');
  }

  function isShadowRootNode(node) {
    if (!node) return false;
    if (typeof ShadowRoot === 'function' && node instanceof ShadowRoot) return true;
    return node.nodeType === 11 && Boolean(node.host);
  }

  function isInShadowDom(el) {
    if (!el || typeof el.getRootNode !== 'function') return false;
    return isShadowRootNode(el.getRootNode());
  }

  function buildLocalSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    if (el.id) return '#' + cssEscapeIdent(el.id);
    var parts = [];
    var node = el;
    var depth = 0;
    while (node && node.nodeType === 1 && depth < 5) {
      var seg = node.tagName.toLowerCase();
      if (node.id) {
        parts.unshift('#' + cssEscapeIdent(node.id));
        break;
      }
      var cls = Array.prototype.slice.call(node.classList || []).filter(Boolean).slice(0, 2);
      if (cls.length) {
        seg += '.' + cls.map(cssEscapeIdent).join('.');
      }
      var parent = node.parentElement;
      if (parent) {
        var same = 0, idx = 0;
        for (var i = 0; i < parent.children.length; i++) {
          var sib = parent.children[i];
          if (sib.tagName === node.tagName) {
            same++;
            if (sib === node) idx = same;
          }
        }
        if (same > 1 && idx > 0) { seg += ':nth-of-type(' + idx + ')'; }
      }
      parts.unshift(seg);
      node = parent;
      depth++;
    }
    return parts.join(' > ');
  }

  function buildSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    var chain = [];
    var cur = el;
    var guard = 0;
    while (cur && cur.nodeType === 1 && guard < 8) {
      var local = buildLocalSelector(cur);
      if (local) chain.unshift(local);
      var root = typeof cur.getRootNode === 'function' ? cur.getRootNode() : null;
      if (isShadowRootNode(root) && root.host) {
        cur = root.host;
        guard++;
        continue;
      }
      break;
    }
    return chain.join(' >> ');
  }

  function resolveDeepElement(x, y) {
    var doc = document;
    var offX = 0, offY = 0;
    var lx = x, ly = y;
    var el = null;
    for (var guard = 0; guard < 12; guard++) {
      var hit = doc.elementFromPoint(lx, ly);
      if (!hit || hit === host) break;
      el = hit;
      while (el && el.shadowRoot && typeof el.shadowRoot.elementFromPoint === 'function') {
        var inner = el.shadowRoot.elementFromPoint(lx, ly);
        if (!inner || inner === el) break;
        el = inner;
      }
      if (el && el.tagName === 'IFRAME') {
        try {
          var fdoc = el.contentDocument;
          if (!fdoc) break;
          var fr = el.getBoundingClientRect();
          offX += fr.left;
          offY += fr.top;
          lx -= fr.left;
          ly -= fr.top;
          doc = fdoc;
          continue;
        } catch (_e) {
          break;
        }
      }
      break;
    }
    if (!el || el === host) return null;
    var r = el.getBoundingClientRect();
    return {
      el: el,
      rect: { x: r.left + offX, y: r.top + offY, width: r.width, height: r.height }
    };
  }

  function extractReactSource(el) {
    var cur = el;
    for (var hop = 0; cur && hop < 8; hop++) {
      var keys = Object.keys(cur);
      for (var i = 0; i < keys.length; i++) {
        var k = keys[i];
        if (k.indexOf('__reactFiber$') === 0 || k.indexOf('__reactInternalInstance$') === 0) {
          var fiber = cur[k];
          var comp = null;
          for (var step = 0; fiber && step < 16; step++) {
            if (!comp && fiber.type && (typeof fiber.type === 'function' || typeof fiber.type === 'object')) {
              comp = fiber.type.displayName || fiber.type.name || null;
            }
            if (fiber._debugSource && fiber._debugSource.fileName) {
              return {
                fileName: String(fiber._debugSource.fileName),
                lineNumber: Number(fiber._debugSource.lineNumber) || 0,
                columnNumber: Number(fiber._debugSource.columnNumber) || 0,
                componentName: comp
              };
            }
            fiber = fiber.return;
          }
        }
      }
      cur = cur.parentElement;
    }
    return null;
  }

  function extractStyles(el) {
    var out = {};
    var view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
    if (!view || typeof view.getComputedStyle !== 'function') return out;
    var cs = view.getComputedStyle(el);
    var keys = ['display','position','color','background-color','font-family','font-size','font-weight','line-height','padding','margin','border','border-radius'];
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      var val = cs.getPropertyValue(k);
      if (!val) continue;
      if (k === 'background-color' && (val === 'rgba(0, 0, 0, 0)' || val === 'transparent')) continue;
      if ((k === 'padding' || k === 'margin' || k === 'border-radius') && val === '0px') continue;
      if (k === 'border' && val.indexOf('0px none') === 0) continue;
      out[k] = val;
    }
    return out;
  }

  function updateOverlay(hit) {
    if (!hit) {
      box.style.display = 'none';
      tip.style.display = 'none';
      return;
    }
    var r = hit.rect;
    box.style.display = 'block';
    box.style.left = Math.round(r.x) + 'px';
    box.style.top = Math.round(r.y) + 'px';
    box.style.width = Math.max(1, Math.round(r.width)) + 'px';
    box.style.height = Math.max(1, Math.round(r.height)) + 'px';
    var sel = buildSelector(hit.el) || hit.el.tagName.toLowerCase();
    tip.textContent = sel + ' · ' + Math.round(r.width) + '×' + Math.round(r.height);
    tip.style.left = '0px';
    tip.style.display = 'block';
    var tipWidth = tip.offsetWidth || 220;
    var tipTop = r.y > 28 ? r.y - 26 : Math.min(window.innerHeight - 26, r.y + r.height + 6);
    var tipLeft = Math.max(6, Math.min(window.innerWidth - tipWidth - 6, r.x));
    tip.style.left = Math.round(tipLeft) + 'px';
    tip.style.top = Math.round(Math.max(4, tipTop)) + 'px';
  }

  function post(payload) {
    if (window.ipc && typeof window.ipc.postMessage === 'function') {
      window.ipc.postMessage(JSON.stringify(payload));
    }
  }

  function onMove(ev) {
    currentHit = resolveDeepElement(ev.clientX, ev.clientY);
    updateOverlay(currentHit);
  }

  function swallow(ev) {
    ev.preventDefault();
    ev.stopPropagation();
    ev.stopImmediatePropagation();
  }

  function onClick(ev) {
    swallow(ev);
    var hit = resolveDeepElement(ev.clientX, ev.clientY) || currentHit;
    if (!hit || !hit.el) return;
    host.style.visibility = 'hidden';
    var el = hit.el;
    var text = '';
    try { text = (el.innerText || el.textContent || '').trim().slice(0, 600); } catch (_e) {}
    post({
      channel: 'mt-design-mode',
      nonce: NONCE,
      type: 'pick',
      url: String(window.location && window.location.href || ''),
      selector: buildSelector(el) || el.tagName.toLowerCase(),
      inShadowDom: isInShadowDom(el),
      tag: el.tagName.toLowerCase(),
      id: el.id || null,
      classes: Array.prototype.slice.call(el.classList || []).slice(0, 12),
      rect: {
        x: hit.rect.x,
        y: hit.rect.y,
        width: hit.rect.width,
        height: hit.rect.height,
        dpr: window.devicePixelRatio || 1,
        viewportWidth: window.innerWidth || 1,
        viewportHeight: window.innerHeight || 1
      },
      styles: extractStyles(el),
      text: text,
      reactSource: extractReactSource(el)
    });
  }

  function onKeyDown(ev) {
    if (ev.key === 'Escape') {
      swallow(ev);
      teardown();
      post({ channel: 'mt-design-mode', nonce: NONCE, type: 'exit' });
    }
  }

  function teardown() {
    window.removeEventListener('pointermove', onMove, true);
    window.removeEventListener('mousemove', onMove, true);
    window.removeEventListener('pointerdown', swallow, true);
    window.removeEventListener('mousedown', swallow, true);
    window.removeEventListener('click', onClick, true);
    window.removeEventListener('keydown', onKeyDown, true);
    if (document.documentElement) { document.documentElement.style.cursor = prevCursor; }
    if (host && host.parentNode) { host.parentNode.removeChild(host); }
    delete window[KEY];
  }

  window.addEventListener('pointermove', onMove, true);
  window.addEventListener('mousemove', onMove, true);
  window.addEventListener('pointerdown', swallow, true);
  window.addEventListener('mousedown', swallow, true);
  window.addEventListener('click', onClick, true);
  window.addEventListener('keydown', onKeyDown, true);

  window[KEY] = {
    teardown: teardown,
    setVisible: function(v) { host.style.visibility = v ? 'visible' : 'hidden'; }
  };
})();"##;
    template.replace("__MT_NONCE__", &nonce_json)
}

/// Build an idempotent teardown script that removes the Design Mode overlay.
pub fn build_disable_script() -> &'static str {
    "(function(){var c=window.__mtDesignModeCtrl;if(c&&typeof c.teardown==='function'){c.teardown();}})();"
}

/// Toggle overlay visibility around CDP screenshot capture so the blue frame is
/// never baked into the captured PNG.
pub fn build_set_overlay_visible_script(visible: bool) -> &'static str {
    if visible {
        "(function(){var c=window.__mtDesignModeCtrl;if(c&&typeof c.setVisible==='function'){c.setVisible(true);}})();"
    } else {
        "(function(){var c=window.__mtDesignModeCtrl;if(c&&typeof c.setVisible==='function'){c.setVisible(false);}})();"
    }
}
