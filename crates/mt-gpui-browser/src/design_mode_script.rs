//! Self-contained page injection scripts for WebView2 Design Mode.
//!
//! Creates a closed Shadow DOM overlay with a blue highlight box and
//! selector/dimension pill, drills into open Shadow DOM and same-origin
//! iframes (binding listeners on every reachable same-origin `window`, watching
//! DOM mutations and iframe `load` events), ignores synthetic untrusted clicks
//! via `Event.isTrusted`, and tags `window.ipc.postMessage` payloads with the
//! active 16-byte nonce. Capture of native `postMessage`/`JSON.stringify`
//! references plus `isTrusted` gating prevents page scripts from forging picks.

/// Build the self-contained IIFE injected into the page when Design Mode turns on.
pub fn build_enable_script(nonce: &str) -> String {
    let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    let template = r##"(function() {
  var KEY = '__mtDesignModeCtrl';
  if (window[KEY] && typeof window[KEY].teardown === 'function') {
    window[KEY].teardown();
  }
  var NONCE = __MT_NONCE__;
  // Capture native references up front so later page monkey-patching cannot
  // redirect our IPC channel or serializer. `isTrusted` below remains the
  // unforgeable gate even if the page wrapped these before injection.
  var ipcHost = window.ipc;
  var postMessageNative = (ipcHost && typeof ipcHost.postMessage === 'function')
    ? ipcHost.postMessage.bind(ipcHost)
    : null;
  var jsonStringify = JSON.stringify;
  var arraySlice = Array.prototype.slice;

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

  var boundWindows = [];
  var boundWindowSet = new Set();
  var boundFrames = [];
  var observer = null;
  var tornDown = false;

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
      var cls = arraySlice.call(node.classList || []).filter(Boolean).slice(0, 2);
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

  function buildShadowChainSelector(el) {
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

  // Build a selector that encodes any same-origin iframe chain using ' >>> '
  // between frame segments and ' >> ' between shadow-root segments inside one
  // document, so `querySelectorByChain` below round-trips it unambiguously.
  function buildSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    var localChain = buildShadowChainSelector(el);
    var frameChain = [];
    try {
      var win = (el.ownerDocument && el.ownerDocument.defaultView) || null;
      var guard = 0;
      while (win && win !== window && guard < 8) {
        var fe = win.frameElement;
        if (!fe) break;
        var seg = buildShadowChainSelector(fe);
        if (seg) frameChain.unshift(seg);
        win = win.parent;
        guard++;
      }
    } catch (_e) {}
    return frameChain.length ? frameChain.join(' >>> ') + ' >>> ' + localChain : localChain;
  }

  function queryShadowSegments(segment, rootDoc) {
    var parts = String(segment || '').split(' >> ');
    var scopes = [rootDoc];
    for (var i = 0; i < parts.length; i++) {
      var sel = parts[i].trim();
      if (!sel) continue;
      var nextScopes = [];
      for (var s = 0; s < scopes.length; s++) {
        var scope = scopes[s];
        if (!scope || typeof scope.querySelectorAll !== 'function') continue;
        try {
          var found = scope.querySelectorAll(sel);
          for (var j = 0; j < found.length; j++) nextScopes.push(found[j]);
        } catch (_e) {}
      }
      if (!nextScopes.length) return null;
      if (i === parts.length - 1) return nextScopes[0];
      scopes = [];
      for (var k = 0; k < nextScopes.length; k++) {
        if (nextScopes[k].shadowRoot) scopes.push(nextScopes[k].shadowRoot);
      }
      if (!scopes.length) return null;
    }
    return scopes.length ? scopes[0] : null;
  }

  // Consumer counterpart to `buildSelector`: walks ' >>> ' iframe boundaries via
  // same-origin `contentDocument` and ' >> ' shadow-root boundaries.
  function querySelectorByChain(selector, startDoc) {
    if (!selector) return null;
    var frames = String(selector).split(' >>> ');
    var doc = startDoc || document;
    for (var i = 0; i < frames.length; i++) {
      var node = queryShadowSegments(frames[i], doc);
      if (!node) return null;
      if (i < frames.length - 1) {
        if (node.tagName !== 'IFRAME') return null;
        try {
          doc = node.contentDocument;
          if (!doc) return null;
        } catch (_e) {
          return null;
        }
      } else {
        return node;
      }
    }
    return null;
  }

  // Convert (clientX, clientY) local to `win` into top-level viewport coordinates
  // by walking frameElement rects from inner to outer browsing contexts.
  function viewportOffsetOf(win) {
    var x = 0, y = 0;
    var cur = win;
    for (var i = 0; i < 12 && cur && cur !== window; i++) {
      try {
        var fe = cur.frameElement;
        if (!fe) break;
        var r = fe.getBoundingClientRect();
        x += r.left + (fe.clientLeft || 0);
        y += r.top + (fe.clientTop || 0);
        cur = cur.parent;
      } catch (_e) {
        break;
      }
    }
    return { x: x, y: y };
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
    if (postMessageNative) {
      postMessageNative(jsonStringify(payload));
    }
  }

  function eventTopCoords(ev) {
    var off = viewportOffsetOf(ev.currentTarget || window);
    return { x: (ev.clientX || 0) + off.x, y: (ev.clientY || 0) + off.y };
  }

  function onMove(ev) {
    if (!ev) return;
    var pt = eventTopCoords(ev);
    currentHit = resolveDeepElement(pt.x, pt.y);
    updateOverlay(currentHit);
  }

  function swallow(ev) {
    if (!ev) return;
    ev.preventDefault();
    ev.stopPropagation();
    ev.stopImmediatePropagation();
  }

  function onPointerDown(ev) {
    // Record trusted user gesture; synthetic events never confirm a gesture.
    if (ev && ev.isTrusted === true) {
      swallow(ev);
    }
  }

  function onClick(ev) {
    // Core anti-forgery gate: Event.isTrusted cannot be set by page JavaScript,
    // so dispatchEvent(new MouseEvent('click')) never produces a pick.
    if (!ev || ev.isTrusted !== true) {
      return;
    }
    swallow(ev);
    var pt = eventTopCoords(ev);
    var hit = resolveDeepElement(pt.x, pt.y) || currentHit;
    if (!hit || !hit.el) return;
    host.style.visibility = 'hidden';
    var el = hit.el;
    var text = '';
    try { text = (el.innerText || el.textContent || '').trim().slice(0, 600); } catch (_e) {}
    var docUrl = '';
    try { docUrl = String((el.ownerDocument && el.ownerDocument.location && el.ownerDocument.location.href) || ''); } catch (_e1) {}
    post({
      channel: 'mt-design-mode',
      nonce: NONCE,
      type: 'pick',
      url: docUrl || String(window.location && window.location.href || ''),
      selector: buildSelector(el) || el.tagName.toLowerCase(),
      inShadowDom: isInShadowDom(el),
      tag: el.tagName.toLowerCase(),
      id: el.id || null,
      classes: arraySlice.call(el.classList || []).slice(0, 12),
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
    if (ev.key === 'Escape' && ev.isTrusted !== false) {
      swallow(ev);
      teardown();
      post({ channel: 'mt-design-mode', nonce: NONCE, type: 'exit' });
    }
  }

  var LISTENERS = [
    ['pointermove', onMove],
    ['mousemove', onMove],
    ['pointerdown', onPointerDown],
    ['mousedown', onPointerDown],
    ['click', onClick],
    ['keydown', onKeyDown],
    ['mouseover', onMove]
  ];

  function scanFramesInDocument(doc) {
    if (!doc || typeof doc.querySelectorAll !== 'function') return;
    var frames = doc.querySelectorAll('iframe');
    for (var i = 0; i < frames.length; i++) {
      bindIframe(frames[i]);
    }
  }

  function bindIframe(frameEl) {
    if (!frameEl || frameEl.tagName !== 'IFRAME') return;
    for (var i = 0; i < boundFrames.length; i++) {
      if (boundFrames[i].el === frameEl) {
        // Re-bind new document/window after in-place iframe navigation.
        try { attachToWindow(frameEl.contentWindow); } catch (_e0) {}
        return;
      }
    }
    var onFrameLoad = function() {
      bindIframe(frameEl);
    };
    try {
      frameEl.addEventListener('load', onFrameLoad, false);
      boundFrames.push({ el: frameEl, handler: onFrameLoad });
    } catch (_e1) {}
    try {
      attachToWindow(frameEl.contentWindow);
    } catch (_e2) {}
  }

  function attachToWindow(win) {
    if (!win || boundWindowSet.has(win)) return;
    var doc = null;
    try {
      // Cross-origin iframe access throws SecurityError here; skip safely.
      doc = win.document;
      if (!doc) return;
    } catch (_e) {
      return;
    }
    for (var i = 0; i < LISTENERS.length; i++) {
      try {
        win.addEventListener(LISTENERS[i][0], LISTENERS[i][1], true);
      } catch (_e2) {}
    }
    boundWindowSet.add(win);
    boundWindows.push(win);
    if (observer && doc) {
      try { observer.observe(doc, { childList: true, subtree: true }); } catch (_e3) {}
    }
    try { scanFramesInDocument(doc); } catch (_e4) {}
  }

  function teardown() {
    if (tornDown) return;
    tornDown = true;
    if (observer) {
      try { observer.disconnect(); } catch (_e) {}
      observer = null;
    }
    for (var i = 0; i < boundWindows.length; i++) {
      var w = boundWindows[i];
      for (var j = 0; j < LISTENERS.length; j++) {
        try { w.removeEventListener(LISTENERS[j][0], LISTENERS[j][1], true); } catch (_e2) {}
      }
    }
    boundWindows = [];
    boundWindowSet.clear();
    for (var k = 0; k < boundFrames.length; k++) {
      var item = boundFrames[k];
      try { item.el.removeEventListener('load', item.handler, false); } catch (_e3) {}
    }
    boundFrames = [];
    if (document.documentElement) { document.documentElement.style.cursor = prevCursor; }
    if (host && host.parentNode) { host.parentNode.removeChild(host); }
    try { delete window[KEY]; } catch (_e4) { window[KEY] = null; }
  }

  if (typeof MutationObserver === 'function') {
    observer = new MutationObserver(function(mutations) {
      for (var i = 0; i < mutations.length; i++) {
        var added = mutations[i].addedNodes;
        if (!added) continue;
        for (var j = 0; j < added.length; j++) {
          var node = added[j];
          if (!node || node.nodeType !== 1) continue;
          if (node.tagName === 'IFRAME') { bindIframe(node); }
          if (typeof node.querySelectorAll === 'function') { scanFramesInDocument(node); }
        }
      }
    });
  }

  attachToWindow(window);

  window[KEY] = {
    teardown: teardown,
    setVisible: function(v) { host.style.visibility = v ? 'visible' : 'hidden'; },
    query: querySelectorByChain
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
