/**
 * Lightweight injected inspector & console/network bridge helpers for
 * LocalhostPreviewPane's Design Mode (Pointer-to-Code) and Error Drawer.
 */

export interface CapturedElementRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface CapturedElementInfo {
  selector: string;
  tagName: string;
  outerHTML: string;
  computedStyles: Record<string, string>;
  rect: CapturedElementRect;
  pageUrl?: string;
}

export interface DesignAnnotation extends CapturedElementInfo {
  id: string;
  note: string;
  createdAt: number;
}

export type PreviewErrorKind = "console" | "runtime" | "promise" | "network";

export interface PreviewCapturedError {
  id: string;
  kind: PreviewErrorKind;
  message: string;
  source?: string;
  status?: number;
  url?: string;
  stack?: string;
  timestamp: number;
}

export const PREVIEW_ELEMENT_PICKED_MSG = "gato:preview-element-picked" as const;
export const PREVIEW_ERROR_MSG = "gato:preview-error" as const;

const INTERESTING_STYLE_PROPS = [
  "display",
  "position",
  "width",
  "height",
  "color",
  "backgroundColor",
  "fontSize",
  "fontFamily",
  "fontWeight",
  "padding",
  "margin",
  "borderRadius",
  "gap",
] as const;

const OVERLAY_ATTR = "data-gato-design-overlay";

/**
 * Compute a concise, unique CSS selector for a DOM element.
 */
export function computeElementSelector(el: Element): string {
  const tag = el.tagName.toLowerCase();
  const id = el.getAttribute("id");
  if (id && /^[A-Za-z_][\w-]*$/.test(id)) {
    return `#${id}`;
  }

  const parts: string[] = [];
  let cur: Element | null = el;
  let depth = 0;

  while (cur && depth < 5) {
    const curTag = cur.tagName.toLowerCase();
    if (curTag === "html" || curTag === "body") {
      parts.unshift(curTag);
      break;
    }
    const curId = cur.getAttribute("id");
    if (curId && /^[A-Za-z_][\w-]*$/.test(curId)) {
      parts.unshift(`#${curId}`);
      break;
    }

    let segment = curTag;
    const classList = Array.from(cur.classList)
      .filter((c) => c && !c.startsWith("gato-"))
      .slice(0, 2);
    if (classList.length > 0) {
      segment += `.${classList.join(".")}`;
    }

    const parent: Element | null = cur.parentElement;
    if (parent) {
      const sameTagSiblings = Array.from(parent.children).filter(
        (child) => child.tagName === cur!.tagName,
      );
      if (sameTagSiblings.length > 1) {
        const index = sameTagSiblings.indexOf(cur) + 1;
        segment += `:nth-of-type(${index})`;
      }
    }

    parts.unshift(segment);
    cur = parent;
    depth += 1;
  }

  return parts.join(" > ") || tag;
}

/**
 * Extract structured design-mode metadata from a live DOM element.
 */
export function captureDomElementInfo(
  el: Element,
  win: Window,
): CapturedElementInfo {
  const rectObj = el.getBoundingClientRect();
  const computedStyles: Record<string, string> = {};
  try {
    const cs = win.getComputedStyle(el);
    for (const prop of INTERESTING_STYLE_PROPS) {
      const val = cs[prop as keyof CSSStyleDeclaration];
      if (typeof val === "string" && val.trim().length > 0) {
        computedStyles[prop] = val.trim();
      }
    }
  } catch {
    // Ignore computed style failure in detached environments
  }

  const rawHtml = el.outerHTML || `<${el.tagName.toLowerCase()} />`;
  const outerHTML =
    rawHtml.length > 1500 ? `${rawHtml.slice(0, 1500)}…` : rawHtml;

  return {
    selector: computeElementSelector(el),
    tagName: el.tagName.toLowerCase(),
    outerHTML,
    computedStyles,
    rect: {
      x: Math.round(rectObj.x),
      y: Math.round(rectObj.y),
      width: Math.round(rectObj.width),
      height: Math.round(rectObj.height),
    },
    pageUrl: (() => {
      try {
        return win.location?.href || undefined;
      } catch {
        return undefined;
      }
    })(),
  };
}

/**
 * Build a self-contained script injected into a Tauri Child Webview via
 * `preview_webview_eval` to toggle Design Mode pointer-to-code inspection.
 */
export function buildDesignInspectorScript(enabled: boolean): string {
  if (!enabled) {
    return `(function(){try{if(window.__gatoDesignCleanup){window.__gatoDesignCleanup();window.__gatoDesignCleanup=null;}}catch(e){}})();`;
  }

  return `(function(){
  try {
    if (window.__gatoDesignCleanup) { window.__gatoDesignCleanup(); window.__gatoDesignCleanup = null; }
    var doc = document;
    var box = doc.createElement('div');
    box.setAttribute('${OVERLAY_ATTR}', 'box');
    box.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #7e9cd8;background:rgba(126,156,216,0.14);box-sizing:border-box;display:none;';
    var tag = doc.createElement('div');
    tag.setAttribute('${OVERLAY_ATTR}', 'label');
    tag.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;background:#1f1f28;color:#dcd7ba;border:1px solid #7e9cd8;font:11px/1.3 ui-monospace,monospace;padding:2px 6px;border-radius:4px;display:none;white-space:nowrap;';
    (doc.body || doc.documentElement).appendChild(box);
    (doc.body || doc.documentElement).appendChild(tag);

    function getSelector(el) {
      if (!el || !el.tagName) return '';
      if (el.id) return '#' + el.id;
      var parts = [];
      var cur = el;
      var d = 0;
      while (cur && d < 5) {
        var t = cur.tagName.toLowerCase();
        if (t === 'body' || t === 'html') { parts.unshift(t); break; }
        if (cur.id) { parts.unshift('#' + cur.id); break; }
        var seg = t;
        if (cur.classList && cur.classList.length) {
          seg += '.' + Array.prototype.slice.call(cur.classList, 0, 2).join('.');
        }
        parts.unshift(seg);
        cur = cur.parentElement;
        d++;
      }
      return parts.join(' > ');
    }

    function onMove(ev) {
      var target = ev.target;
      if (!target || !target.getBoundingClientRect || target.getAttribute && target.getAttribute('${OVERLAY_ATTR}')) return;
      var r = target.getBoundingClientRect();
      box.style.display = 'block';
      box.style.left = r.left + 'px';
      box.style.top = r.top + 'px';
      box.style.width = r.width + 'px';
      box.style.height = r.height + 'px';
      tag.style.display = 'block';
      tag.textContent = getSelector(target) + ' (' + Math.round(r.width) + 'x' + Math.round(r.height) + ')';
      tag.style.left = Math.max(4, r.left) + 'px';
      tag.style.top = Math.max(4, r.top - 22) + 'px';
    }

    function onClick(ev) {
      var target = ev.target;
      if (!target || (target.getAttribute && target.getAttribute('${OVERLAY_ATTR}'))) return;
      ev.preventDefault();
      ev.stopPropagation();
      var r = target.getBoundingClientRect();
      var cs = window.getComputedStyle(target);
      var props = ${JSON.stringify(INTERESTING_STYLE_PROPS)};
      var styles = {};
      for (var i = 0; i < props.length; i++) {
        var k = props[i];
        if (cs[k]) styles[k] = cs[k];
      }
      var html = target.outerHTML || '';
      if (html.length > 1500) html = html.slice(0, 1500) + '…';
      var payload = {
        selector: getSelector(target),
        tagName: target.tagName.toLowerCase(),
        outerHTML: html,
        computedStyles: styles,
        rect: { x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height) },
        pageUrl: window.location.href
      };
      try { window.parent.postMessage({ type: '${PREVIEW_ELEMENT_PICKED_MSG}', payload: payload }, '*'); } catch (_) {}
      try { window.dispatchEvent(new CustomEvent('${PREVIEW_ELEMENT_PICKED_MSG}', { detail: payload })); } catch (_) {}
    }

    doc.addEventListener('mousemove', onMove, true);
    doc.addEventListener('click', onClick, true);
    window.__gatoDesignCleanup = function() {
      doc.removeEventListener('mousemove', onMove, true);
      doc.removeEventListener('click', onClick, true);
      if (box.parentNode) box.parentNode.removeChild(box);
      if (tag.parentNode) tag.parentNode.removeChild(tag);
    };
  } catch (e) {}
})();`;
}

/**
 * Build an idempotent error-capture bridge script for Console errors,
 * uncaught runtime errors, unhandled promise rejections, and failed fetch/XHR calls.
 */
export function buildErrorBridgeScript(): string {
  return `(function(){
  try {
    if (window.__gatoErrorBridgeInstalled) return;
    window.__gatoErrorBridgeInstalled = true;

    function emit(payload) {
      try { window.parent.postMessage({ type: '${PREVIEW_ERROR_MSG}', payload: payload }, '*'); } catch (_) {}
      try { window.dispatchEvent(new CustomEvent('${PREVIEW_ERROR_MSG}', { detail: payload })); } catch (_) {}
    }

    var origErr = console.error;
    console.error = function() {
      try {
        var msg = Array.prototype.map.call(arguments, function(a){
          if (a instanceof Error) return a.message || String(a);
          if (typeof a === 'object' && a !== null) { try { return JSON.stringify(a); } catch(_) { return String(a); } }
          return String(a);
        }).join(' ');
        emit({ kind: 'console', message: msg, timestamp: Date.now() });
      } catch (_) {}
      return origErr.apply(console, arguments);
    };

    window.addEventListener('error', function(ev) {
      emit({
        kind: 'runtime',
        message: ev.message || 'Uncaught error',
        source: ev.filename ? (ev.filename + ':' + ev.lineno) : undefined,
        stack: ev.error && ev.error.stack ? String(ev.error.stack) : undefined,
        timestamp: Date.now()
      });
    });

    window.addEventListener('unhandledrejection', function(ev) {
      var reason = ev.reason;
      emit({
        kind: 'promise',
        message: reason instanceof Error ? reason.message : String(reason || 'Unhandled promise rejection'),
        stack: reason instanceof Error && reason.stack ? String(reason.stack) : undefined,
        timestamp: Date.now()
      });
    });

    if (typeof window.fetch === 'function') {
      var origFetch = window.fetch;
      window.fetch = function(input, init) {
        var reqUrl = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
        return origFetch.apply(this, arguments).then(function(res) {
          if (res && !res.ok && res.status >= 400) {
            emit({ kind: 'network', message: 'HTTP ' + res.status + ' ' + (res.statusText || ''), status: res.status, url: reqUrl, timestamp: Date.now() });
          }
          return res;
        }, function(err) {
          emit({ kind: 'network', message: 'Fetch failed: ' + (err && err.message ? err.message : String(err)), url: reqUrl, timestamp: Date.now() });
          throw err;
        });
      };
    }
  } catch (e) {}
})();`;
}

/**
 * Attach Design Mode overlay directly to a same-origin iframe document.
 * Returns a cleanup callback, or `null` if cross-origin access is blocked.
 */
export function attachIframeDesignInspector(
  iframe: HTMLIFrameElement,
  onPick: (info: CapturedElementInfo) => void,
): (() => void) | null {
  try {
    const win = iframe.contentWindow;
    const doc = iframe.contentDocument;
    if (!win || !doc || !doc.documentElement) return null;

    const box = doc.createElement("div");
    box.setAttribute(OVERLAY_ATTR, "box");
    box.style.cssText =
      "position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #7e9cd8;background:rgba(126,156,216,0.14);box-sizing:border-box;display:none;";

    const label = doc.createElement("div");
    label.setAttribute(OVERLAY_ATTR, "label");
    label.style.cssText =
      "position:fixed;pointer-events:none;z-index:2147483647;background:#1f1f28;color:#dcd7ba;border:1px solid #7e9cd8;font:11px/1.3 ui-monospace,monospace;padding:2px 6px;border-radius:4px;display:none;white-space:nowrap;";

    const mountRoot = doc.body || doc.documentElement;
    mountRoot.appendChild(box);
    mountRoot.appendChild(label);

    const onMove = (ev: MouseEvent) => {
      const target = ev.target as Element | null;
      if (!target || target.getAttribute?.(OVERLAY_ATTR)) return;
      const r = target.getBoundingClientRect();
      box.style.display = "block";
      box.style.left = `${r.left}px`;
      box.style.top = `${r.top}px`;
      box.style.width = `${r.width}px`;
      box.style.height = `${r.height}px`;

      label.style.display = "block";
      label.textContent = `${computeElementSelector(target)} (${Math.round(r.width)}×${Math.round(r.height)})`;
      label.style.left = `${Math.max(4, r.left)}px`;
      label.style.top = `${Math.max(4, r.top - 22)}px`;
    };

    const onClick = (ev: MouseEvent) => {
      const target = ev.target as Element | null;
      if (!target || target.getAttribute?.(OVERLAY_ATTR)) return;
      ev.preventDefault();
      ev.stopPropagation();
      const info = captureDomElementInfo(target, win);
      onPick(info);
    };

    doc.addEventListener("mousemove", onMove, true);
    doc.addEventListener("click", onClick, true);

    return () => {
      try {
        doc.removeEventListener("mousemove", onMove, true);
        doc.removeEventListener("click", onClick, true);
        box.remove();
        label.remove();
      } catch {
        // Ignore teardown if iframe navigated away
      }
    };
  } catch {
    return null;
  }
}

/**
 * Attach Console & Network Error listeners directly to a same-origin iframe window.
 * Returns cleanup callback, or `null` if cross-origin access is blocked.
 */
export function attachIframeErrorBridge(
  iframe: HTMLIFrameElement,
  onError: (err: Omit<PreviewCapturedError, "id">) => void,
): (() => void) | null {
  try {
    const win = iframe.contentWindow as (Window & {
      console: Console;
      fetch: typeof fetch;
    }) | null;
    if (!win) return null;
    // Trigger same-origin check
    void iframe.contentDocument?.location;

    const origConsoleError = win.console.error.bind(win.console);
    win.console.error = (...args: unknown[]) => {
      const msg = args
        .map((a) => {
          if (a instanceof Error) return a.message || String(a);
          if (typeof a === "object" && a !== null) {
            try {
              return JSON.stringify(a);
            } catch {
              return String(a);
            }
          }
          return String(a);
        })
        .join(" ");
      onError({ kind: "console", message: msg, timestamp: Date.now() });
      origConsoleError(...args);
    };

    const onRuntimeError = (ev: ErrorEvent) => {
      onError({
        kind: "runtime",
        message: ev.message || "Uncaught error",
        source: ev.filename ? `${ev.filename}:${ev.lineno}` : undefined,
        stack: ev.error instanceof Error ? ev.error.stack : undefined,
        timestamp: Date.now(),
      });
    };

    const onUnhandledRejection = (ev: PromiseRejectionEvent) => {
      const reason = ev.reason;
      onError({
        kind: "promise",
        message:
          reason instanceof Error
            ? reason.message
            : String(reason ?? "Unhandled promise rejection"),
        stack: reason instanceof Error ? reason.stack : undefined,
        timestamp: Date.now(),
      });
    };

    win.addEventListener("error", onRuntimeError);
    win.addEventListener("unhandledrejection", onUnhandledRejection);

    const origFetch =
      typeof win.fetch === "function" ? win.fetch.bind(win) : null;
    if (origFetch) {
      win.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const reqUrl =
          typeof input === "string"
            ? input
            : input instanceof URL
              ? input.toString()
              : input.url;
        try {
          const res = await origFetch(input, init);
          if (!res.ok && res.status >= 400) {
            onError({
              kind: "network",
              message: `HTTP ${res.status} ${res.statusText || ""}`.trim(),
              status: res.status,
              url: reqUrl,
              timestamp: Date.now(),
            });
          }
          return res;
        } catch (err) {
          onError({
            kind: "network",
            message: `Fetch failed: ${err instanceof Error ? err.message : String(err)}`,
            url: reqUrl,
            timestamp: Date.now(),
          });
          throw err;
        }
      }) as typeof fetch;
    }

    return () => {
      try {
        win.console.error = origConsoleError;
        win.removeEventListener("error", onRuntimeError);
        win.removeEventListener("unhandledrejection", onUnhandledRejection);
        if (origFetch) win.fetch = origFetch;
      } catch {
        // Ignore teardown if iframe navigated
      }
    };
  } catch {
    return null;
  }
}

/**
 * Format Design Mode element annotations into a crisp agent prompt.
 */
export function formatAnnotationsForAgent(
  annotations: DesignAnnotation[],
  pageUrl: string,
): string {
  const lines: string[] = [
    `Please apply these UI/design updates captured from the live preview (${pageUrl || "localhost preview"}):`,
  ];

  annotations.forEach((item, idx) => {
    lines.push("");
    lines.push(
      `### ${idx + 1}. \`<${item.tagName}>\` (\`${item.selector}\`)`,
    );
    if (item.note.trim()) {
      lines.push(`**Requested change:** ${item.note.trim()}`);
    }
    lines.push(
      `- **Bounds:** x=${item.rect.x}, y=${item.rect.y}, ${item.rect.width}×${item.rect.height}px`,
    );
    const styleEntries = Object.entries(item.computedStyles);
    if (styleEntries.length > 0) {
      const styleSummary = styleEntries
        .map(([k, v]) => `${k}: ${v}`)
        .join("; ");
      lines.push(`- **Computed styles:** \`${styleSummary}\``);
    }
    if (item.outerHTML) {
      lines.push("```html");
      lines.push(item.outerHTML);
      lines.push("```");
    }
  });

  return lines.join("\n");
}

/**
 * Format captured Console & Network errors into an agent debugging prompt.
 */
export function formatPreviewErrorsForAgent(
  errors: PreviewCapturedError[],
  pageUrl: string,
): string {
  const lines: string[] = [
    `The live preview (${pageUrl || "localhost preview"}) encountered ${errors.length} console/network ${
      errors.length === 1 ? "error" : "errors"
    }. Please investigate and fix:`,
  ];

  errors.forEach((err, idx) => {
    const tag =
      err.kind === "network" && err.status
        ? `NETWORK ${err.status}`
        : err.kind.toUpperCase();
    lines.push("");
    lines.push(`${idx + 1}. **[${tag}]** ${err.message}`);
    if (err.url) lines.push(`   - URL: \`${err.url}\``);
    if (err.source) lines.push(`   - Source: \`${err.source}\``);
    if (err.stack) {
      lines.push("   ```");
      lines.push(`   ${err.stack.slice(0, 800)}`);
      lines.push("   ```");
    }
  });

  return lines.join("\n");
}
