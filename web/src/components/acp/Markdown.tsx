/* eslint-disable react-refresh/only-export-components */
// Markdown renderer for agent text. Thin wrapper around
// @assistant-ui/react-markdown's MarkdownTextPrimitive; we just plug
// in our shiki-based SyntaxHighlighter and a CodeHeader that matches
// the rest of the dashboard's styling.
//
// The primitive handles:
//   - Streaming-aware rendering (incomplete fenced code blocks during
//     streaming, partial paragraphs, etc.)
//   - Smooth char-budget reveal (built-in `smooth` prop, defaults true)
//   - Standard markdown: paragraphs, lists, headings, links, tables
//
// We previously hand-rolled all of this (~200 lines plus a custom
// useStreamReveal hook). The primitive replaces both.

import * as ReactMarkdownMod from "@assistant-ui/react-markdown";
import type { CodeHeaderProps, MarkdownTextPrimitiveProps, SyntaxHighlighterProps } from "@assistant-ui/react-markdown";
import type { SmoothOptions } from "@assistant-ui/react";

const { MarkdownTextPrimitive } = ReactMarkdownMod;
import * as React from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import remarkBreaks from "remark-breaks";
import remarkGfm from "remark-gfm";

import { ensureThemeLoaded, getHighlighter, langKeyForExt, loadLanguage } from "../../lib/highlighter";
import { makeHighlightCacheKey, readHighlightCache, writeHighlightCache } from "./highlightCache";
import { useShikiTheme } from "../../hooks/useShikiTheme";
import { parseFileRef, resolveArtifactUrl, resolveToRepoRelative } from "../../lib/fileRef";
import { buildSessionMediaUrl, detectMediaKind, isMediaPath } from "../../lib/media";
import { useAcpFileRef } from "./AcpFileRefContext";
import { openArtifactInNewTab } from "../../lib/artifacts";
import { ArtifactImage } from "./artifactMedia";
import { useMediaViewer } from "../MediaViewerContext";
import { InlineImageCard } from "../InlineMediaAttachments";

interface Props {
  /** Optional explicit markdown source. When rendered inside assistant-ui's
   *  `<MessagePrimitive.Parts>`, omit `text` so `MarkdownTextPrimitive` reads
   *  `useMessagePartText()` directly without wrapping a per-render `preprocess`
   *  closure. Pass `text` only when overriding the part text (e.g. standalone
   *  previews or unit tests). */
  text?: string;
  /** Enable the char-budget reveal that paces in newly-streamed
   *  agent tokens. Default off: historical messages (loaded from the
   *  per-session persisted cache on reload, or hydrated from server
   *  replay on session switch) would otherwise type out character-by-
   *  character, which on a long transcript becomes 5-15 seconds of
   *  unusable UI. Only the live streaming tail (an assistant message
   *  whose runtime status is `running`) should pass `smooth={true}` or a
   *  `SmoothOptions` object. See #1132. */
  smooth?: boolean | SmoothOptions;
  /** Defer markdown re-parsing via `useDeferredValue` while streaming so
   *  urgent interactions (scrolling, typing) are never blocked. */
  defer?: boolean;
  /** Treat a single newline as a hard line break (remark-breaks). The
   *  structured view composer is a plain <textarea>, so a lone shift+enter shows
   *  as a visible break while typing; enabling this keeps the sent user
   *  bubble matching that layout. Default off so assistant text keeps
   *  CommonMark soft-break semantics: model-authored markdown is often
   *  hard-wrapped and streamed, and turning every wrap into a <br> would
   *  add jarring mid-sentence breaks and streaming reflow. See #1472. */
  breaks?: boolean;
}

const REMARK_PLUGINS_DEFAULT = [remarkGfm];
const REMARK_PLUGINS_BREAKS = [remarkGfm, remarkBreaks];

/** remark plugin chain for the structured view markdown surface. `breaks` opts
 *  single newlines into hard <br> breaks; see the `breaks` prop on
 *  {@link Markdown}. Exported so the regression tests exercise the exact
 *  chain the component mounts. */
export function remarkPluginsFor(breaks: boolean) {
  return breaks ? REMARK_PLUGINS_BREAKS : REMARK_PLUGINS_DEFAULT;
}

/**
 * Render markdown text. Used for both assistant chunks and user
 * prompts; the smoothing pace, deferral, and single-newline handling are the
 * knobs exposed.
 */
export function Markdown({ text, smooth = false, defer = false, breaks = false }: Props) {
  const remarkPlugins = remarkPluginsFor(breaks);
  const preprocess = useMemo(() => (text !== undefined ? () => text : undefined), [text]);
  return (
    <MarkdownTextPrimitive
      preprocess={preprocess}
      smooth={smooth}
      defer={defer}
      remarkPlugins={remarkPlugins}
      className="acp-markdown acp-markdown-body leading-relaxed"
      components={MARKDOWN_COMPONENTS}
    />
  );
}

/**
 * Transcript link. Three behaviors:
 *
 *  - Local file references (e.g. Codex's `[app.ts](/repo/src/app.ts:42)`)
 *    that resolve to a known repo root are intercepted: clicking opens the
 *    file in the in-app diff/file viewer via the structured view file-ref
 *    handler, keeping the current `/session/<id>` route instead of
 *    navigating the tab to a dead filesystem path. See #1718.
 *  - A local file reference that resolves to no known repo root cannot be
 *    opened in the dashboard: clicking it either dead-ends in a "not inside
 *    this session's repo" toast or routes the tab to the SPA. Render it as
 *    inert, selectable text rather than a link that lies about being
 *    openable. Only decidable when a session is present to resolve against;
 *    without one we keep the interception fallback. See #2587.
 *  - Everything else (docs, CI, repo links) keeps the same-tab-is-bad
 *    treatment from #1714: open in a new tab with the dashboard-standard
 *    safe rel (guards against tabnabbing), so following a link does not
 *    replace the live structured view session.
 *
 * Existing anchor props (href, title, className, children) are forwarded
 * untouched, and the `target`/`rel` fallback is preserved so a
 * non-intercepted link (or a middle-click / "open in new tab") still
 * behaves as before.
 */
function TranscriptLink({ href, onClick, children, ...rest }: React.ComponentPropsWithoutRef<"a">) {
  const { onOpenFileRef, fileRefSession } = useAcpFileRef();
  const media = useMediaViewer();
  const ref = href ? parseFileRef(href) : null;
  const artifactUrl = ref && fileRefSession ? resolveArtifactUrl(ref.path, fileRefSession) : null;

  // A managed session artifact: openable via the authenticated route. Fetch
  // it through the authed global fetch and open the blob so it works in
  // token-auth mode where a bare new-tab navigation would miss the header.
  if (artifactUrl) {
    return (
      <a
        {...rest}
        href={artifactUrl}
        className="acp-artifact-link"
        onClick={(e) => {
          e.preventDefault();
          void openArtifactInNewTab(artifactUrl);
        }}
      >
        {children}
      </a>
    );
  }

  // Local media link (image, PDF, video): open directly in the media preview lightbox
  // when rendered inside a MediaViewerContext provider.
  if (ref && isMediaPath(ref.path) && media.sessionId && media.onOpenMedia) {
    const mediaPath = ref.path;
    const sessionId = media.sessionId;
    const onOpenMedia = media.onOpenMedia;
    return (
      <a
        {...rest}
        href={buildSessionMediaUrl(sessionId, mediaPath)}
        onClick={(e) => {
          e.preventDefault();
          onOpenMedia(mediaPath, sessionId);
        }}
      >
        {children}
      </a>
    );
  }

  // A local file reference that resolves to no known repo root stays inert
  // (#2587): the client cannot tell from the path alone whether the agent
  // touched it, so a link here would lie about being openable for the common
  // never-touched case. An out-of-repo file the agent DID write or read is
  // reachable from its tool card, whose path opens the provenance-confined
  // viewer directly (#3088).
  if (ref && fileRefSession && !resolveToRepoRelative(ref.path, fileRefSession)) {
    return <span className="acp-inert-path">{children}</span>;
  }

  function handleClick(e: React.MouseEvent<HTMLAnchorElement>) {
    if (ref && onOpenFileRef) {
      e.preventDefault();
      onOpenFileRef(ref);
      return;
    }
    onClick?.(e);
  }

  return (
    <a {...rest} href={href} onClick={handleClick} target="_blank" rel="noopener noreferrer">
      {children}
    </a>
  );
}

/**
 * Transcript image. An agent may embed a screenshot with markdown image
 * syntax (`![alt](/aoe/artifacts/shot.png)`); map a path under a session
 * artifact root to the authenticated route and render the fetched bytes
 * inline. Local media images inside a `MediaViewerContext` render inline via
 * `/api/sessions/:id/media` with lightbox support and inert fallback on error.
 * A local path we cannot serve renders as inert text rather than a broken image
 * icon. Everything else keeps default <img> behavior. See #2587.
 */
function TranscriptImage({ src, alt, ...rest }: React.ComponentPropsWithoutRef<"img">) {
  const { fileRefSession } = useAcpFileRef();
  const media = useMediaViewer();
  const ref = typeof src === "string" ? parseFileRef(src) : null;
  const artifactUrl = ref && fileRefSession ? resolveArtifactUrl(ref.path, fileRefSession) : null;

  if (artifactUrl) {
    return <ArtifactImage url={artifactUrl} alt={typeof alt === "string" ? alt : undefined} />;
  }
  if (ref && media.sessionId && detectMediaKind(ref.path) === "image") {
    return (
      <InlineImageCard
        sessionId={media.sessionId}
        mediaPath={ref.path}
        alt={typeof alt === "string" ? alt : undefined}
        onOpen={media.onOpenMedia ? (p) => media.onOpenMedia?.(p, media.sessionId ?? undefined) : undefined}
        fallback={<span className="acp-inert-path">{alt || src}</span>}
        className="my-1.5 max-w-[320px]"
      />
    );
  }
  if (ref && fileRefSession && !resolveToRepoRelative(ref.path, fileRefSession)) {
    return <span className="acp-inert-path">{alt || src}</span>;
  }
  return <img {...rest} src={src} alt={alt} />;
}

/**
 * Blockquote with a "warning callout" variant. When the rendered text
 * starts with the ⚠️ marker (used today by the structured view `context_reset`
 * synthetic message, see AcpRuntime.tsx), apply an amber-tinted
 * variant so the notice stands out from the surrounding transcript.
 * Plain agent-emitted blockquotes keep the default muted style.
 */
function Blockquote({ children, ...rest }: React.ComponentPropsWithoutRef<"blockquote">) {
  const text = childrenText(children);
  const warn = text.trimStart().startsWith("⚠️");
  return (
    <blockquote {...rest} className={warn ? "acp-callout-warn" : undefined}>
      {children}
    </blockquote>
  );
}

function childrenText(children: React.ReactNode): string {
  if (typeof children === "string") return children;
  if (typeof children === "number") return String(children);
  if (Array.isArray(children)) return children.map(childrenText).join("");
  if (React.isValidElement(children)) {
    const props = children.props as { children?: React.ReactNode };
    return childrenText(props.children);
  }
  return "";
}

/**
 * Wrap GFM tables in a scroll container so a real <table> element can
 * keep its native auto-layout (cells distribute to fill the bubble
 * width when content is short, expand and trigger horizontal scroll
 * when content is long). Doing this on the bare <table> via
 * `display: block` breaks column sizing.
 */
function TableWithScroll({ children, ...rest }: React.ComponentPropsWithoutRef<"table">) {
  return (
    <div className="acp-table-wrap">
      <table {...rest}>{children}</table>
    </div>
  );
}

const SHIKI_STREAM_DEBOUNCE_MS = 180;
const SHIKI_MAX_CODE_CHARS = 50_000;

/**
 * Shiki-backed code block. Loads the language module on demand the
 * first time we see it, then renders against the current resolved
 * theme (from useShikiTheme). Falls back to a plain <pre> while the
 * language is loading, while actively streaming (debounced ~180ms),
 * above 50KB, or for unknown languages.
 */
function ShikiSyntaxHighlighter({ language, code }: SyntaxHighlighterProps) {
  const [highlighted, setHighlighted] = useState<{ key: string; html: string } | null>(null);
  const shiki = useShikiTheme();
  const prevCodeRef = useRef<string | null>(null);

  const langKey = language ? (langKeyForExt(language) ?? language) : null;
  const cacheKey = useMemo(
    () =>
      langKey && code.length <= SHIKI_MAX_CODE_CHARS
        ? makeHighlightCacheKey(langKey, shiki.theme, shiki.appearance, code)
        : null,
    [langKey, shiki.theme, shiki.appearance, code],
  );
  const cachedHtml = cacheKey ? readHighlightCache(cacheKey) : undefined;

  useEffect(() => {
    const isStreamingUpdate = prevCodeRef.current !== null && prevCodeRef.current !== code;
    prevCodeRef.current = code;

    if (!langKey || !cacheKey || cachedHtml !== undefined) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const run = async () => {
      try {
        await loadLanguage(langKey);
        const resolvedTheme = await ensureThemeLoaded(shiki.theme, shiki.appearance);
        const hl = await getHighlighter();
        if (cancelled) return;
        const out = hl.codeToHtml(code, { lang: langKey, theme: resolvedTheme });
        writeHighlightCache(cacheKey, out);
        if (!cancelled) setHighlighted({ key: cacheKey, html: out });
      } catch {
        // Unknown lang → fall through to plain rendering.
      }
    };

    if (isStreamingUpdate) {
      timer = setTimeout(() => {
        void run();
      }, SHIKI_STREAM_DEBOUNCE_MS);
    } else {
      void run();
    }

    return () => {
      cancelled = true;
      if (timer !== null) clearTimeout(timer);
    };
  }, [langKey, cacheKey, cachedHtml, code, shiki.theme, shiki.appearance]);

  const html = cachedHtml ?? (cacheKey && highlighted?.key === cacheKey ? highlighted.html : null);

  // `leading-[1.3333]` restores what `text-xs` used to supply here: Tailwind
  // registers `--tw-leading` as `inherits: false`, so the old `text-xs` fell
  // back to its own 1.3333 ratio rather than the root's `leading-relaxed`.
  // The em-based size carries no line-height of its own, so without this the
  // block would inherit 1.625 and code would render noticeably looser.
  if (html) {
    return (
      <div
        className="overflow-x-auto px-3 py-2 text-[0.86em] leading-[1.3333] [&_pre]:!bg-transparent [&_pre]:!m-0 [&_pre]:!p-0"
        dangerouslySetInnerHTML={{ __html: html }}
      />
    );
  }
  return (
    <pre className="overflow-x-auto px-3 py-2 text-[0.86em] leading-[1.3333] font-mono text-text-primary">{code}</pre>
  );
}

/** Header strip above each code block: language label + copy button. */
function CodeHeader({ language, code }: CodeHeaderProps) {
  return (
    <div className="flex items-center justify-between border-b border-surface-800 bg-surface-950 px-3 py-1 text-[0.79em] font-mono uppercase tracking-wider text-text-dim">
      <span>{language ?? "text"}</span>
      <button
        type="button"
        className="rounded px-2 py-0.5 hover:bg-surface-800 hover:text-text-secondary"
        onClick={() => navigator.clipboard?.writeText(code).catch(() => {})}
      >
        copy
      </button>
    </div>
  );
}

function MemoParagraph(props: React.ComponentPropsWithoutRef<"p">) {
  return <p {...props} />;
}
function MemoUl(props: React.ComponentPropsWithoutRef<"ul">) {
  return <ul {...props} />;
}
function MemoOl(props: React.ComponentPropsWithoutRef<"ol">) {
  return <ol {...props} />;
}
function MemoLi(props: React.ComponentPropsWithoutRef<"li">) {
  return <li {...props} />;
}
function MemoH1(props: React.ComponentPropsWithoutRef<"h1">) {
  return <h1 {...props} />;
}
function MemoH2(props: React.ComponentPropsWithoutRef<"h2">) {
  return <h2 {...props} />;
}
function MemoH3(props: React.ComponentPropsWithoutRef<"h3">) {
  return <h3 {...props} />;
}
function MemoH4(props: React.ComponentPropsWithoutRef<"h4">) {
  return <h4 {...props} />;
}
function MemoH5(props: React.ComponentPropsWithoutRef<"h5">) {
  return <h5 {...props} />;
}
function MemoH6(props: React.ComponentPropsWithoutRef<"h6">) {
  return <h6 {...props} />;
}

const RAW_MARKDOWN_COMPONENTS = {
  SyntaxHighlighter: ShikiSyntaxHighlighter,
  CodeHeader,
  table: TableWithScroll,
  blockquote: Blockquote,
  a: TranscriptLink,
  img: TranscriptImage,
  p: MemoParagraph,
  ul: MemoUl,
  ol: MemoOl,
  li: MemoLi,
  h1: MemoH1,
  h2: MemoH2,
  h3: MemoH3,
  h4: MemoH4,
  h5: MemoH5,
  h6: MemoH6,
};

// Hoisted module-level component map wrapped with memoizeMarkdownComponents so
// completed HAST blocks skip React reconciliation during live token streaming.
// Guarded with try/catch so unit tests that partially mock
// `@assistant-ui/react-markdown` without `unstable_memoizeMarkdownComponents`
// fall back cleanly instead of tripping Vitest's missing-export proxy.
const MARKDOWN_COMPONENTS: MarkdownTextPrimitiveProps["components"] = (() => {
  try {
    const memoize = ReactMarkdownMod.unstable_memoizeMarkdownComponents;
    if (typeof memoize === "function") {
      return memoize(RAW_MARKDOWN_COMPONENTS) as MarkdownTextPrimitiveProps["components"];
    }
  } catch {
    // Partial test mock omits unstable_memoizeMarkdownComponents.
  }
  return RAW_MARKDOWN_COMPONENTS;
})();
