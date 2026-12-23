//! Pure JavaScript builders and CDP `Runtime.evaluate` payload helpers for
//! `snapshot`, `click`, `type`, and `eval`.

use serde_json::{json, Value};

/// Build the JSON parameter string for CDP `Runtime.evaluate`.
pub fn build_runtime_eval_params(expression: &str, await_promise: bool) -> String {
    json!({
        "expression": expression,
        "returnByValue": true,
        "awaitPromise": await_promise,
        "userGesture": true,
    })
    .to_string()
}

/// Parse the raw JSON returned by CDP `Runtime.evaluate`, surfacing JS exceptions cleanly.
pub fn extract_eval_result(cdp_json: &str) -> Result<Value, String> {
    let root: Value = serde_json::from_str(cdp_json)
        .map_err(|e| format!("invalid CDP Runtime.evaluate JSON: {e}"))?;
    if let Some(exc) = root.get("exceptionDetails") {
        let desc = exc
            .get("exception")
            .and_then(|e| e.get("description"))
            .and_then(Value::as_str)
            .or_else(|| exc.get("text").and_then(Value::as_str))
            .unwrap_or("JavaScript evaluation threw an exception");
        return Err(desc.to_string());
    }
    let Some(result) = root.get("result") else {
        return Ok(Value::Null);
    };
    if let Some(val) = result.get("value") {
        return Ok(val.clone());
    }
    if let Some(unserializable) = result.get("unserializableValue").and_then(Value::as_str) {
        return Ok(Value::String(unserializable.to_string()));
    }
    if let Some(desc) = result.get("description").and_then(Value::as_str) {
        return Ok(Value::String(desc.to_string()));
    }
    Ok(Value::Null)
}

/// Resolve an element reference (`e1` or `@e1`) to a `[data-mt-ref="e1"]` selector,
/// or pass through a CSS selector untouched.
pub fn resolve_selector_or_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    let candidate = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if let Some(digits) = candidate.strip_prefix('e') {
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return format!("[data-mt-ref=\"{candidate}\"]");
        }
    }
    trimmed.to_string()
}

/// Build a read-only JS expression that returns a compact, bounded interactive
/// DOM/a11y snapshot with stable `ref` (`e1`..`eN`) and CSS `selector` locators.
pub fn build_snapshot_expression(max_elements: usize) -> String {
    format!(
        r#"(() => {{
  const MAX = {max_elements};
  const esc = (s) => (window.CSS && CSS.escape) ? CSS.escape(s) : String(s).replace(/([^a-zA-Z0-9_-])/g, '\\$1');
  const cssPath = (el) => {{
    if (el.id) return '#' + esc(el.id);
    const testId = el.getAttribute && el.getAttribute('data-testid');
    if (testId) return '[data-testid="' + String(testId).replace(/"/g, '\\"') + '"]';
    const tag = (el.tagName || 'div').toLowerCase();
    const name = el.getAttribute && el.getAttribute('name');
    if (name && ['input','textarea','select','button'].includes(tag)) {{
      return tag + '[name="' + String(name).replace(/"/g, '\\"') + '"]';
    }}
    const parts = [];
    let cur = el;
    for (let depth = 0; cur && cur.nodeType === 1 && depth < 4; depth++) {{
      const t = cur.tagName.toLowerCase();
      if (cur.id) {{ parts.unshift('#' + esc(cur.id)); break; }}
      let idx = 1;
      let sib = cur.previousElementSibling;
      while (sib) {{ if (sib.tagName === cur.tagName) idx++; sib = sib.previousElementSibling; }}
      parts.unshift(t + ':nth-of-type(' + idx + ')');
      cur = cur.parentElement;
    }}
    return parts.join(' > ') || tag;
  }};
  const isVisible = (el) => {{
    const st = window.getComputedStyle(el);
    if (!st || st.display === 'none' || st.visibility === 'hidden' || Number(st.opacity) === 0) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }};
  const query = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="tab"],[role="textbox"],[role="checkbox"],[role="switch"],[contenteditable="true"],[onclick]';
  const nodes = Array.from(document.querySelectorAll(query));
  const elements = [];
  let truncated = false;
  let refIdx = 0;
  for (const el of nodes) {{
    if (!isVisible(el)) continue;
    if (elements.length >= MAX) {{ truncated = true; break; }}
    refIdx += 1;
    const ref = 'e' + refIdx;
    try {{ el.setAttribute('data-mt-ref', ref); }} catch (_) {{}}
    const tag = (el.tagName || '').toLowerCase();
    const inputType = tag === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : null;
    const rawVal = (tag === 'input' || tag === 'textarea' || tag === 'select') ? String(el.value ?? '') : null;
    const value = rawVal === null ? null : (inputType === 'password' ? '[redacted]' : rawVal.slice(0, 120));
    const rect = el.getBoundingClientRect();
    const text = String(el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 120);
    elements.push({{
      ref,
      selector: cssPath(el),
      tag,
      role: el.getAttribute('role') || null,
      text,
      ariaLabel: el.getAttribute('aria-label') || null,
      placeholder: el.getAttribute('placeholder') || null,
      inputType,
      value,
      disabled: Boolean(el.disabled || el.getAttribute('aria-disabled') === 'true'),
      checked: typeof el.checked === 'boolean' ? el.checked : null,
      href: tag === 'a' ? (el.getAttribute('href') || null) : null,
      rect: {{
        x: Math.round(rect.x),
        y: Math.round(rect.y),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      }},
    }});
  }}
  const bodyText = String((document.body && document.body.innerText) || '').replace(/\s+/g, ' ').trim().slice(0, 4000);
  return {{
    url: window.location.href,
    title: document.title || '',
    readyState: document.readyState || '',
    viewport: {{ width: window.innerWidth, height: window.innerHeight }},
    textSummary: bodyText,
    elementCount: elements.length,
    truncated,
    elements,
  }};
}})()"#
    )
}

/// Build a JS expression to locate and click an element by CSS selector or snapshot ref.
pub fn build_click_expression(selector: &str) -> String {
    let resolved = resolve_selector_or_ref(selector);
    let sel_json = serde_json::to_string(&resolved).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const sel = {sel_json};
  let el;
  try {{ el = document.querySelector(sel); }} catch (e) {{
    return {{ ok: false, error: 'Invalid CSS selector: ' + (e && e.message ? e.message : String(e)) }};
  }}
  if (!el) return {{ ok: false, error: 'Element not found for selector: ' + sel }};
  if (el.disabled || el.getAttribute('aria-disabled') === 'true') {{
    return {{ ok: false, error: 'Element is disabled: ' + sel }};
  }}
  try {{ el.scrollIntoView({{ block: 'center', inline: 'center' }}); }} catch (_) {{}}
  if (typeof el.focus === 'function') el.focus();
  el.click();
  return {{
    ok: true,
    selector: sel,
    tag: (el.tagName || '').toLowerCase(),
    text: String(el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 120),
  }};
}})()"#
    )
}

/// Build a JS expression to focus and type text into an input/textarea/contenteditable element.
pub fn build_type_expression(selector: &str, text: &str, clear: bool, submit: bool) -> String {
    let resolved = resolve_selector_or_ref(selector);
    let sel_json = serde_json::to_string(&resolved).unwrap_or_else(|_| "\"\"".to_string());
    let text_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const sel = {sel_json};
  const text = {text_json};
  const shouldClear = {clear};
  const shouldSubmit = {submit};
  let el;
  try {{ el = document.querySelector(sel); }} catch (e) {{
    return {{ ok: false, error: 'Invalid CSS selector: ' + (e && e.message ? e.message : String(e)) }};
  }}
  if (!el) return {{ ok: false, error: 'Element not found for selector: ' + sel }};
  if (el.disabled || el.readOnly) {{
    return {{ ok: false, error: 'Element is disabled or read-only: ' + sel }};
  }}
  try {{ el.scrollIntoView({{ block: 'center', inline: 'center' }}); }} catch (_) {{}}
  if (typeof el.focus === 'function') el.focus();
  const tag = (el.tagName || '').toLowerCase();
  if (tag === 'input' || tag === 'textarea') {{
    const proto = tag === 'textarea' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    const nextVal = shouldClear ? text : (String(el.value ?? '') + text);
    if (setter) setter.call(el, nextVal); else el.value = nextVal;
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }} else if (el.isContentEditable) {{
    el.textContent = shouldClear ? text : ((el.textContent || '') + text);
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  }} else {{
    return {{ ok: false, error: 'Target element is not editable (<' + tag + '>): ' + sel }};
  }}
  if (shouldSubmit) {{
    el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));
    el.dispatchEvent(new KeyboardEvent('keyup', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));
    if (el.form && typeof el.form.requestSubmit === 'function') {{
      try {{ el.form.requestSubmit(); }} catch (_) {{}}
    }}
  }}
  return {{ ok: true, selector: sel, tag, length: text.length }};
}})()"#
    )
}
