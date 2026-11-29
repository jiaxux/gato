/**
 * Lazy-loaded publication-grade KaTeX math renderer (`<InlineMath>` & `<DisplayMath>`).
 *
 * Performance & safety guarantees:
 * - Zero cold-start bloat: `katex` JS, `katex.min.css`, and KaTeX `.woff2` fonts
 *   are loaded on demand via dynamic `import()` the first time a message contains math.
 * - Module-level singleton cache (`loadKatex()`) ensures subsequent math mounts
 *   render synchronously with zero layout jump.
 * - Strict `trust: false`, capped `maxSize` & `maxExpand`, and graceful calm
 *   monospace fallback during streaming or on structural parse errors (never crashes,
 *   never flashes harsh red error boxes).
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Check, Copy } from "lucide-react";

type KatexModule = typeof import("katex").default;

let cachedKatex: KatexModule | null = null;
let katexLoadPromise: Promise<KatexModule> | null = null;

/** Synchronously returns KaTeX if already loaded, otherwise `null`. */
export function getCachedKatex(): KatexModule | null {
  return cachedKatex;
}

/**
 * Dynamically loads KaTeX and its stylesheet once per session and caches the module.
 * Ensures 0 kB of KaTeX JS/CSS/fonts enter the initial startup bundle.
 */
export function loadKatex(): Promise<KatexModule> {
  if (cachedKatex) {
    return Promise.resolve(cachedKatex);
  }
  if (!katexLoadPromise) {
    katexLoadPromise = Promise.all([
      import("katex"),
      import("katex/dist/katex.min.css"),
    ])
      .then(([katexMod]) => {
        const api = (katexMod.default ?? katexMod) as KatexModule;
        cachedKatex = api;
        return api;
      })
      .catch((err) => {
        katexLoadPromise = null;
        throw err;
      });
  }
  return katexLoadPromise;
}

const KATEX_ERROR_SPAN_RE = /^<span\s+class="katex-error"/;

/**
 * Strip a single outer `$$ ... $$` or `\[ ... \]` delimiter wrapper from fenced
 * `math`/`latex` blocks so authors who wrap fenced snippets still get clean output.
 */
export function stripOuterMathDelimiters(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.length > 4 && trimmed.startsWith("$$") && trimmed.endsWith("$$")) {
    return trimmed.slice(2, -2).trim();
  }
  if (trimmed.length > 4 && trimmed.startsWith("\\[") && trimmed.endsWith("\\]")) {
    return trimmed.slice(2, -2).trim();
  }
  return trimmed;
}

/**
 * Normalize LaTeX math environments that KaTeX does not define natively
 * (`multline`, `multline*`, `eqnarray`, `eqnarray*`) into equivalent KaTeX
 * environments while preserving the original TeX source for Copy LaTeX.
 */
export function prepareTexForKatex(tex: string): string {
  let out = tex;
  if (out.includes("multline")) {
    out = out
      .replace(/\\begin\{multline\*\}/g, "\\begin{gather*}")
      .replace(/\\end\{multline\*\}/g, "\\end{gather*}")
      .replace(/\\begin\{multline\}/g, "\\begin{gather}")
      .replace(/\\end\{multline\}/g, "\\end{gather}");
  }
  if (out.includes("eqnarray")) {
    out = out
      .replace(/\\begin\{eqnarray\*\}/g, "\\begin{align*}")
      .replace(/\\end\{eqnarray\*\}/g, "\\end{align*}")
      .replace(/\\begin\{eqnarray\}/g, "\\begin{align}")
      .replace(/\\end\{eqnarray\}/g, "\\end{align}");
  }
  return out;
}

function renderMathHtml(
  katex: KatexModule,
  tex: string,
  displayMode: boolean,
): string | null {
  const trimmed = tex.trim();
  if (!trimmed) return null;
  try {
    const html = katex.renderToString(prepareTexForKatex(trimmed), {
      displayMode,
      throwOnError: false,
      errorColor: "var(--gato-dimmed)",
      strict: "ignore",
      trust: false,
      output: "htmlAndMathml",
      maxSize: 10,
      maxExpand: 1000,
      macros: {
        "\\label": "\\@firstoftwo{}",
      },
    });
    if (!html || KATEX_ERROR_SPAN_RE.test(html)) {
      return null;
    }
    return html;
  } catch {
    return null;
  }
}

async function copyLatexToClipboard(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to execCommand fallback
  }
  try {
    if (typeof document !== "undefined") {
      const textarea = document.createElement("textarea");
      textarea.value = text;
      textarea.setAttribute("readonly", "");
      textarea.style.position = "fixed";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(textarea);
      return ok;
    }
  } catch {
    // Ignore clipboard error
  }
  return false;
}

function useKatex(): KatexModule | null {
  const [katex, setKatex] = useState<KatexModule | null>(() => getCachedKatex());

  useEffect(() => {
    if (katex) return;
    let cancelled = false;
    void loadKatex()
      .then((mod) => {
        if (!cancelled) {
          setKatex(mod);
        }
      })
      .catch(() => {
        // Stay on calm monospace fallback if dynamic import fails
      });
    return () => {
      cancelled = true;
    };
  }, [katex]);

  return katex;
}

export interface InlineMathProps {
  tex: string;
}

export const InlineMath = memo(function InlineMath({ tex }: InlineMathProps) {
  const katex = useKatex();
  const html = useMemo(
    () => (katex ? renderMathHtml(katex, tex, false) : null),
    [katex, tex],
  );

  if (!html) {
    return (
      <code
        data-math-inline="true"
        data-math-fallback="true"
        className="gato-math-fallback rounded-[5px] border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-[1px] font-mono text-[12.5px] text-[var(--gato-dimmed)]"
      >
        {tex}
      </code>
    );
  }

  return (
    <span
      data-math-inline="true"
      data-math-rendered="true"
      className="gato-math-inline"
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
});

export interface DisplayMathProps {
  tex: string;
  copyText?: string;
  streaming?: boolean;
  headerAction?: ReactNode;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
  className?: string;
}

export const DisplayMath = memo(function DisplayMath({
  tex,
  copyText,
  streaming = false,
  headerAction,
  onNotify,
  className,
}: DisplayMathProps) {
  const katex = useKatex();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  const html = useMemo(
    () => (katex ? renderMathHtml(katex, tex, true) : null),
    [katex, tex],
  );

  const rawToCopy = copyText ?? tex;

  const handleCopy = useCallback(() => {
    void copyLatexToClipboard(rawToCopy).then((ok) => {
      if (ok) {
        setCopied(true);
        onNotify?.("Copied LaTeX", "success");
        if (timerRef.current) clearTimeout(timerRef.current);
        timerRef.current = setTimeout(() => setCopied(false), 1600);
      } else {
        onNotify?.("Failed to copy LaTeX", "error");
      }
    });
  }, [rawToCopy, onNotify]);

  return (
    <div
      data-math-display="true"
      data-math-rendered={html ? "true" : undefined}
      data-math-fallback={!html ? "true" : undefined}
      data-math-streaming={streaming ? "true" : undefined}
      className={`gato-math-display group/math relative my-3 rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.16)] bg-[rgb(var(--gato-surface-rgb)/0.18)] transition-colors duration-150 hover:border-[rgb(var(--gato-border-rgb)/0.3)] hover:bg-[rgb(var(--gato-surface-rgb)/0.26)] ${className ?? ""}`}
    >
      <div
        className={`absolute top-2 right-2 z-[1] flex items-center gap-1 transition-opacity duration-150 ${
          copied
            ? "opacity-100"
            : "opacity-0 group-hover/math:opacity-100 focus-within:opacity-100"
        }`}
      >
        {headerAction}
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            handleCopy();
          }}
          aria-label="Copy LaTeX"
          title="Copy LaTeX"
          className="inline-flex h-6 items-center gap-1 rounded-full border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-bg-rgb)/0.86)] px-2 text-[10.5px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.4)] hover:text-[var(--gato-text)] cursor-pointer"
        >
          {copied ? (
            <>
              <Check className="h-3 w-3 text-[var(--gato-running)]" />
              <span>Copied</span>
            </>
          ) : (
            <>
              <Copy className="h-3 w-3" />
              <span>Copy LaTeX</span>
            </>
          )}
        </button>
      </div>

      {html ? (
        <div className="gato-math-scroll overflow-x-auto px-5 py-3.5">
          <div
            className="gato-math-display-inner mx-auto min-w-full w-max"
            dangerouslySetInnerHTML={{ __html: html }}
          />
        </div>
      ) : (
        <div className="gato-math-scroll overflow-x-auto px-5 py-3.5">
          <pre
            data-math-fallback-code="true"
            className="m-0 font-mono text-[12.5px] leading-[1.6] text-[var(--gato-dimmed)]"
          >
            <code>{tex}</code>
          </pre>
        </div>
      )}
    </div>
  );
});
