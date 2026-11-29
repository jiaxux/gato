/**
 * Slide-over Session Media Drawer for Gato Desktop (`Cmd/Ctrl+Shift+M`).
 *
 * Zero-Kitty replacement for TUI `Shift+M` media browsing:
 * - Anchored right inside `SessionChatPane`, `Esc` to close (respecting an open
 *   fullscreen `MediaLightboxModal` layered above it).
 * - Zero `backdrop-blur` on repeated media cards for smooth 120 FPS scrolling.
 * - Two clearly grouped sections:
 *     1. **In Chat** — deduplicated media paths mentioned in chat turns & tool
 *        calls, enriched with `modifiedMs` / `sizeBytes` when matched against
 *        workspace entries.
 *     2. **In Workspace** — lazy-fetched via `gatoIpc.listSessionMedia` with
 *        manual Refresh (gracefully skipped with an SSH note for remote sessions).
 * - Live-counted filter tabs (`All | Images | PDFs | Videos`) + quick filename /
 *   relative-path search.
 * - Compact visual cards with reactive loopback HTTP thumbnails
 *   (`subscribeMediaServerConfig`), kind/source badges, and quick actions
 *   (Inspect in shared gallery lightbox, Open in Default App, Reveal in Finder,
 *   Copy Path).
 */

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
} from "react";
import {
  Check,
  Copy,
  ExternalLink,
  FileText,
  Film,
  FolderOpen,
  Image as ImageIcon,
  Images,
  Loader2,
  Maximize2,
  RefreshCw,
  Search,
  Server,
  X,
} from "lucide-react";
import { gatoIpc, type WorkspaceMediaEntry } from "../lib/ipc";
import {
  buildGatoMediaUrl,
  detectMediaKind,
  extractMediaFilename,
  formatFileSize,
  isRemoteMediaUrl,
  splitMediaFragment,
  stripFileScheme,
  subscribeMediaServerConfig,
  type MediaKind,
} from "../lib/mediaUrl";

export interface ChatMediaEntry {
  /** Original path or URL (may include `#page=N` fragment). */
  src: string;
  /** Canonical deduplication key (normalized path without fragment or `file://`). */
  canonicalKey: string;
  /** Detected media kind (`image` | `pdf` | `video`). */
  kind: MediaKind;
  /** Basename display title. */
  filename: string;
  /** Clean display path relative to workspace/artifact root when possible. */
  relativePath: string;
  /** Optional origin within chat (`chat` prose vs `tool` call). */
  origin?: "chat" | "tool";
}

export interface SessionMediaDrawerProps {
  open: boolean;
  onClose: () => void;
  sessionRoot: string;
  artifactDir?: string;
  sshHost?: string;
  /** Deduplicated media items extracted from chat messages and tool calls. */
  inChatMedia: ChatMediaEntry[];
  /** Lazy-fetched workspace & artifact media entries. */
  workspaceMedia: WorkspaceMediaEntry[];
  loadingWorkspace: boolean;
  workspaceError: string | null;
  onRefreshWorkspace: () => void;
  /** Open the shared `MediaLightboxModal` gallery at the selected item. */
  onInspectGallery: (src: string) => void;
  /** Whether a lightbox modal is currently open above this drawer (guards Esc). */
  lightboxOpen?: boolean;
  onNotify?: (message: string, tone?: "info" | "success" | "error") => void;
  compact?: boolean;
}

type MediaFilterKind = "all" | MediaKind;

interface ResolvedDrawerItem {
  key: string;
  src: string;
  openPath: string;
  copyPath: string;
  filename: string;
  relativePath: string;
  kind: MediaKind;
  sizeBytes: number;
  modifiedMs?: number;
  sourceLabel: "Chat" | "Artifact" | "Workspace";
  isRemoteUrl: boolean;
  searchBlob: string;
}

const FILTER_TABS: ReadonlyArray<{ id: MediaFilterKind; label: string }> = [
  { id: "all", label: "All" },
  { id: "image", label: "Images" },
  { id: "pdf", label: "PDFs" },
  { id: "video", label: "Videos" },
];

/** Normalize a media path into a stable canonical deduplication key. */
export function canonicalizeMediaPath(
  raw: string,
  sessionRoot?: string,
): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (isRemoteMediaUrl(trimmed)) return trimmed;

  const { path: withoutFrag } = splitMediaFragment(trimmed);
  let clean = stripFileScheme(withoutFrag).trim();
  if (!clean) return "";

  if (clean.startsWith("./")) {
    clean = clean.slice(2);
  }
  clean = clean.replace(/\/{2,}/g, "/");

  const isAbsolute =
    clean.startsWith("/") ||
    clean.startsWith("~/") ||
    /^[A-Za-z]:[\\/]/.test(clean);

  if (!isAbsolute && sessionRoot && sessionRoot.trim().length > 0) {
    const normRoot = sessionRoot.trim().replace(/\/+$/, "");
    return `${normRoot}/${clean}`;
  }
  return clean;
}

/** Produce a clean display path relative to `sessionRoot` or `artifactDir` when possible. */
export function formatDisplayRelativePath(
  raw: string,
  sessionRoot?: string,
  artifactDir?: string,
): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (isRemoteMediaUrl(trimmed)) return trimmed;

  const { path: withoutFrag } = splitMediaFragment(trimmed);
  let clean = stripFileScheme(withoutFrag).trim();
  if (clean.startsWith("./")) {
    clean = clean.slice(2);
  }

  const normRoot = sessionRoot?.trim().replace(/\/+$/, "") ?? "";
  if (normRoot && clean.startsWith(`${normRoot}/`)) {
    return clean.slice(normRoot.length + 1);
  }

  const normArtifact = artifactDir?.trim().replace(/\/+$/, "") ?? "";
  if (normArtifact && clean.startsWith(`${normArtifact}/`)) {
    return clean.slice(normArtifact.length + 1);
  }

  return clean;
}

/** Resolve a local media path to an absolute filesystem path for `openExternal`. */
export function resolveExternalOpenPath(
  raw: string,
  sessionRoot?: string,
): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (isRemoteMediaUrl(trimmed)) return trimmed;

  const { path: withoutFrag } = splitMediaFragment(trimmed);
  let clean = stripFileScheme(withoutFrag).trim();
  if (!clean) return "";
  if (clean.startsWith("./")) {
    clean = clean.slice(2);
  }

  const isAbsolute =
    clean.startsWith("/") ||
    clean.startsWith("~/") ||
    /^[A-Za-z]:[\\/]/.test(clean);

  if (!isAbsolute && sessionRoot && sessionRoot.trim().length > 0) {
    return `${sessionRoot.trim().replace(/\/+$/, "")}/${clean}`;
  }
  return clean;
}

function normalizeEntryKind(kind: string, path: string): MediaKind {
  if (kind === "image" || kind === "pdf" || kind === "video") {
    return kind;
  }
  return detectMediaKind(path) ?? "image";
}

function useMediaServerRevision(enabled: boolean): number {
  const [rev, setRev] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    return subscribeMediaServerConfig(() => {
      setRev((v) => v + 1);
    });
  }, [enabled]);
  return rev;
}

async function copyText(text: string): Promise<boolean> {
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
      const el = document.createElement("textarea");
      el.value = text;
      el.setAttribute("readonly", "");
      el.style.position = "fixed";
      el.style.opacity = "0";
      document.body.appendChild(el);
      el.select();
      const ok = document.execCommand("copy");
      document.body.removeChild(el);
      return ok;
    }
  } catch {
    // Ignore clipboard error
  }
  return false;
}

function sourcePillClass(source: ResolvedDrawerItem["sourceLabel"]): string {
  switch (source) {
    case "Chat":
      return "border-[rgb(var(--gato-accent-rgb)/0.34)] bg-[rgb(var(--gato-accent-rgb)/0.14)] text-[var(--gato-accent)]";
    case "Artifact":
      return "border-[rgb(var(--gato-waiting-rgb)/0.36)] bg-[rgb(var(--gato-waiting-rgb)/0.14)] text-[var(--gato-waiting)]";
    case "Workspace":
    default:
      return "border-[rgb(var(--gato-border-rgb)/0.3)] bg-[rgb(var(--gato-surface-rgb)/0.55)] text-[var(--gato-dimmed)]";
  }
}

interface MediaDrawerCardProps {
  item: ResolvedDrawerItem;
  sessionRoot: string;
  artifactDir?: string;
  sshHost?: string;
  mediaServerRev: number;
  copiedKey: string | null;
  brokenThumb: boolean;
  onThumbError: (key: string) => void;
  onInspect: (item: ResolvedDrawerItem) => void;
  onOpenDefault: (item: ResolvedDrawerItem) => void;
  onRevealFinder: (item: ResolvedDrawerItem) => void;
  onCopyPath: (item: ResolvedDrawerItem) => void;
}

const MediaDrawerCard = memo(function MediaDrawerCard({
  item,
  sessionRoot,
  artifactDir,
  sshHost,
  mediaServerRev,
  copiedKey,
  brokenThumb,
  onThumbError,
  onInspect,
  onOpenDefault,
  onRevealFinder,
  onCopyPath,
}: MediaDrawerCardProps) {
  const isRemoteSsh = Boolean(sshHost && sshHost.trim() && !item.isRemoteUrl);
  const isCopied = copiedKey === item.key;

  const thumbUrl = useMemo(() => {
    if (item.kind !== "image" || isRemoteSsh) return "";
    void mediaServerRev;
    const { path: cleanPath } = splitMediaFragment(item.src);
    return buildGatoMediaUrl(cleanPath, sessionRoot, artifactDir, {
      cacheBust: item.modifiedMs,
    });
  }, [item.kind, item.src, item.modifiedMs, isRemoteSsh, sessionRoot, artifactDir, mediaServerRev]);

  const sizeLabel = item.sizeBytes > 0 ? formatFileSize(item.sizeBytes) : "";
  const subtitlePath =
    item.relativePath && item.relativePath !== item.filename
      ? item.relativePath
      : "";

  const actionBtnClass =
    "inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer";

  const handleActionClick = (
    e: MouseEvent,
    fn: (target: ResolvedDrawerItem) => void,
  ) => {
    e.stopPropagation();
    fn(item);
  };

  if (item.kind === "image") {
    return (
      <div
        data-testid="media-drawer-card"
        data-media-kind="image"
        data-media-source={item.sourceLabel.toLowerCase()}
        onClick={() => {
          if (!isRemoteSsh) onInspect(item);
        }}
        className={`group/mcard overflow-hidden rounded-xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.36)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.44)] ${
          isRemoteSsh ? "" : "cursor-pointer"
        }`}
      >
        {/* Thumbnail Preview Area (zero backdrop-blur for 120 FPS scroll) */}
        <div className="relative flex h-28 w-full items-center justify-center overflow-hidden border-b border-[rgb(var(--gato-border-rgb)/0.16)] gato-checkerboard-bg">
          {!isRemoteSsh && thumbUrl && !brokenThumb ? (
            <img
              src={thumbUrl}
              alt={item.filename}
              loading="lazy"
              onError={() => onThumbError(item.key)}
              className="h-full w-full object-contain p-1"
            />
          ) : (
            <div className="flex flex-col items-center gap-1 text-[var(--gato-dimmed)]">
              <ImageIcon className="h-5 w-5 opacity-70" />
              {isRemoteSsh && sshHost && (
                <span className="inline-flex items-center gap-1 rounded-full border border-[rgb(var(--gato-accent-rgb)/0.35)] bg-[rgb(var(--gato-bg-rgb)/0.85)] px-2 py-0.5 font-mono text-[9.5px] font-medium text-[var(--gato-accent)]">
                  <Server className="h-2.5 w-2.5" />
                  SSH · {sshHost}
                </span>
              )}
            </div>
          )}

          {/* Subtle Kind + Source Overlay Pills */}
          <div className="pointer-events-none absolute top-1.5 left-1.5 flex items-center gap-1">
            <span className="inline-flex items-center gap-1 rounded-md border border-[rgb(var(--gato-border-rgb)/0.34)] bg-[rgb(var(--gato-bg-rgb)/0.84)] px-1.5 py-0.5 font-mono text-[9px] font-semibold uppercase tracking-wider text-[var(--gato-fresh-idle)]">
              IMG
            </span>
            <span
              className={`inline-flex items-center rounded-md border bg-[rgb(var(--gato-bg-rgb)/0.84)] px-1.5 py-0.5 font-mono text-[9px] font-medium ${sourcePillClass(
                item.sourceLabel,
              )}`}
            >
              {item.sourceLabel}
            </span>
          </div>
        </div>

        {/* Metadata + Quick Actions Footer */}
        <div className="flex items-center justify-between gap-2 px-2.5 py-2">
          <div className="min-w-0 flex-1">
            <div
              className="truncate font-mono text-[11.5px] font-medium text-[var(--gato-text)]"
              title={item.copyPath}
            >
              {item.filename}
            </div>
            {(subtitlePath || sizeLabel) && (
              <div className="mt-0.5 flex items-center gap-1.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
                {subtitlePath && (
                  <span className="truncate" title={subtitlePath}>
                    {subtitlePath}
                  </span>
                )}
                {subtitlePath && sizeLabel && (
                  <span aria-hidden="true" className="opacity-50">
                    ·
                  </span>
                )}
                {sizeLabel && (
                  <span className="shrink-0 tabular-nums text-[var(--gato-hint)]">
                    {sizeLabel}
                  </span>
                )}
              </div>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-0.5 opacity-80 transition-opacity group-hover/mcard:opacity-100 focus-within:opacity-100">
            {!isRemoteSsh && (
              <button
                type="button"
                onClick={(e) => handleActionClick(e, onInspect)}
                aria-label={`Inspect ${item.filename}`}
                title="Inspect in lightbox"
                className={actionBtnClass}
              >
                <Maximize2 className="h-3.5 w-3.5" />
              </button>
            )}
            {!isRemoteSsh && (
              <button
                type="button"
                onClick={(e) => handleActionClick(e, onOpenDefault)}
                aria-label={`Open ${item.filename} in default app`}
                title="Open in Default App"
                className={actionBtnClass}
              >
                <ExternalLink className="h-3.5 w-3.5" />
              </button>
            )}
            {!isRemoteSsh && !item.isRemoteUrl && (
              <button
                type="button"
                onClick={(e) => handleActionClick(e, onRevealFinder)}
                aria-label={`Reveal ${item.filename} in Finder`}
                title="Reveal in Finder"
                className={actionBtnClass}
              >
                <FolderOpen className="h-3.5 w-3.5" />
              </button>
            )}
            <button
              type="button"
              onClick={(e) => handleActionClick(e, onCopyPath)}
              aria-label={`Copy path for ${item.filename}`}
              title="Copy Path"
              className={actionBtnClass}
            >
              {isCopied ? (
                <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
              ) : (
                <Copy className="h-3.5 w-3.5" />
              )}
            </button>
          </div>
        </div>
      </div>
    );
  }

  // PDF & Video Compact Visual Card
  const isPdf = item.kind === "pdf";
  return (
    <div
      data-testid="media-drawer-card"
      data-media-kind={item.kind}
      data-media-source={item.sourceLabel.toLowerCase()}
      onClick={() => {
        if (!isRemoteSsh) onInspect(item);
      }}
      className={`group/mcard flex items-center gap-2.5 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.36)] px-2.5 py-2 transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.44)] ${
        isRemoteSsh ? "" : "cursor-pointer"
      }`}
    >
      {/* Stylized Kind Emblem Tile */}
      <div
        className={`flex h-10 w-10 shrink-0 flex-col items-center justify-center rounded-lg border ${
          isPdf
            ? "border-[rgb(var(--gato-error-rgb)/0.32)] bg-[rgb(var(--gato-error-rgb)/0.12)] text-[var(--gato-error)]"
            : "border-[rgb(var(--gato-running-rgb)/0.32)] bg-[rgb(var(--gato-running-rgb)/0.12)] text-[var(--gato-running)]"
        }`}
      >
        {isPdf ? (
          <FileText className="h-4 w-4" />
        ) : (
          <Film className="h-4 w-4" />
        )}
        <span className="mt-0.5 font-mono text-[8px] font-bold leading-none tracking-wider uppercase">
          {isPdf ? "PDF" : "VID"}
        </span>
      </div>

      {/* Metadata Column */}
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <span
            className="truncate font-mono text-[11.5px] font-medium text-[var(--gato-text)]"
            title={item.copyPath}
          >
            {item.filename}
          </span>
          <span
            className={`shrink-0 rounded-md border px-1.5 py-0 font-mono text-[9px] font-medium ${sourcePillClass(
              item.sourceLabel,
            )}`}
          >
            {item.sourceLabel}
          </span>
        </div>
        {(subtitlePath || sizeLabel) && (
          <div className="mt-0.5 flex items-center gap-1.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
            {subtitlePath && (
              <span className="truncate" title={subtitlePath}>
                {subtitlePath}
              </span>
            )}
            {subtitlePath && sizeLabel && (
              <span aria-hidden="true" className="opacity-50">
                ·
              </span>
            )}
            {sizeLabel && (
              <span className="shrink-0 tabular-nums text-[var(--gato-hint)]">
                {sizeLabel}
              </span>
            )}
          </div>
        )}
      </div>

      {/* Quick Hover / Keyboard-Accessible Actions */}
      <div className="flex shrink-0 items-center gap-0.5 opacity-80 transition-opacity group-hover/mcard:opacity-100 focus-within:opacity-100">
        {!isRemoteSsh && (
          <button
            type="button"
            onClick={(e) => handleActionClick(e, onInspect)}
            aria-label={`Inspect ${item.filename}`}
            title="Inspect in lightbox"
            className={actionBtnClass}
          >
            <Maximize2 className="h-3.5 w-3.5" />
          </button>
        )}
        {!isRemoteSsh && (
          <button
            type="button"
            onClick={(e) => handleActionClick(e, onOpenDefault)}
            aria-label={`Open ${item.filename} in default app`}
            title="Open in Default App"
            className={actionBtnClass}
          >
            <ExternalLink className="h-3.5 w-3.5" />
          </button>
        )}
        {!isRemoteSsh && !item.isRemoteUrl && (
          <button
            type="button"
            onClick={(e) => handleActionClick(e, onRevealFinder)}
            aria-label={`Reveal ${item.filename} in Finder`}
            title="Reveal in Finder"
            className={actionBtnClass}
          >
            <FolderOpen className="h-3.5 w-3.5" />
          </button>
        )}
        <button
          type="button"
          onClick={(e) => handleActionClick(e, onCopyPath)}
          aria-label={`Copy path for ${item.filename}`}
          title="Copy Path"
          className={actionBtnClass}
        >
          {isCopied ? (
            <Check className="h-3.5 w-3.5 text-[var(--gato-running)]" />
          ) : (
            <Copy className="h-3.5 w-3.5" />
          )}
        </button>
      </div>
    </div>
  );
});

export const SessionMediaDrawer = memo(function SessionMediaDrawer({
  open,
  onClose,
  sessionRoot,
  artifactDir,
  sshHost,
  inChatMedia,
  workspaceMedia,
  loadingWorkspace,
  workspaceError,
  onRefreshWorkspace,
  onInspectGallery,
  lightboxOpen = false,
  onNotify,
  compact = false,
}: SessionMediaDrawerProps) {
  const [filterKind, setFilterKind] = useState<MediaFilterKind>("all");
  const [query, setQuery] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [brokenThumbs, setBrokenThumbs] = useState<Set<string>>(() => new Set());

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const isRemoteSsh = Boolean(sshHost && sshHost.trim());
  const mediaServerRev = useMediaServerRevision(open && !isRemoteSsh);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  // Reset search/filter when switching workspace root
  useEffect(() => {
    setFilterKind("all");
    setQuery("");
  }, [sessionRoot]);

  // Reset broken thumbnail set when media server upgrades or workspace refreshes
  useEffect(() => {
    setBrokenThumbs((prev) => (prev.size === 0 ? prev : new Set()));
  }, [mediaServerRev, workspaceMedia, open]);

  // Close drawer on Esc (unless a fullscreen lightbox modal is currently open above it)
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (
        lightboxOpen ||
        (typeof document !== "undefined" &&
          document.querySelector('[data-testid="media-lightbox"]'))
      ) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, lightboxOpen, onClose]);

  // Build workspace lookup map so In Chat entries get `modifiedMs` & `sizeBytes`
  const workspaceByCanonical = useMemo(() => {
    const map = new Map<string, WorkspaceMediaEntry>();
    for (const entry of workspaceMedia) {
      const key = canonicalizeMediaPath(entry.path, sessionRoot);
      if (key && !map.has(key)) {
        map.set(key, entry);
      }
    }
    return map;
  }, [workspaceMedia, sessionRoot]);

  // Resolved In Chat items (enriched with workspace metadata when matched)
  const { resolvedChatItems, chatCanonicalKeys } = useMemo(() => {
    const normArtifact = artifactDir?.trim().replace(/\/+$/, "") ?? "";
    const keys = new Set<string>();
    const out: ResolvedDrawerItem[] = [];

    for (const item of inChatMedia) {
      let matched = workspaceByCanonical.get(item.canonicalKey);
      if (!matched && normArtifact && !isRemoteMediaUrl(item.src)) {
        const { path: withoutFrag } = splitMediaFragment(item.src);
        const clean = stripFileScheme(withoutFrag).trim().replace(/^\.\//, "");
        if (clean && !clean.startsWith("/") && !clean.startsWith("~/")) {
          const artCandidate = canonicalizeMediaPath(
            `${normArtifact}/${clean}`,
            sessionRoot,
          );
          matched = workspaceByCanonical.get(artCandidate);
        }
      }

      keys.add(item.canonicalKey);
      if (matched) {
        keys.add(canonicalizeMediaPath(matched.path, sessionRoot));
      }

      const isRemote = isRemoteMediaUrl(item.src);
      const { fragment } = splitMediaFragment(item.src);
      const effectiveSrc = matched
        ? `${matched.path}${fragment}`
        : item.src;
      const openPath = matched
        ? matched.path
        : resolveExternalOpenPath(item.src, sessionRoot);
      const relPath = matched
        ? matched.relativePath
        : item.relativePath ||
          formatDisplayRelativePath(item.src, sessionRoot, artifactDir);
      const filename =
        matched?.filename || item.filename || extractMediaFilename(item.src);

      out.push({
        key: `chat:${item.canonicalKey}`,
        src: effectiveSrc,
        openPath,
        copyPath: openPath || item.src,
        filename,
        relativePath: relPath,
        kind: item.kind,
        sizeBytes: matched?.sizeBytes ?? 0,
        modifiedMs: matched?.modifiedMs,
        sourceLabel: "Chat",
        isRemoteUrl: isRemote,
        searchBlob: `${filename}\0${relPath}\0${openPath}`.toLowerCase(),
      });
    }

    return { resolvedChatItems: out, chatCanonicalKeys: keys };
  }, [inChatMedia, workspaceByCanonical, sessionRoot, artifactDir]);

  // Resolved In Workspace items (excluding entries already pinned in In Chat)
  const resolvedWorkspaceItems = useMemo(() => {
    if (isRemoteSsh) return [];
    const out: ResolvedDrawerItem[] = [];
    for (const entry of workspaceMedia) {
      const canonical = canonicalizeMediaPath(entry.path, sessionRoot);
      if (chatCanonicalKeys.has(canonical)) continue;
      const kind = normalizeEntryKind(entry.kind, entry.path);
      const sourceLabel: "Artifact" | "Workspace" =
        entry.source === "artifact" ? "Artifact" : "Workspace";
      out.push({
        key: `ws:${canonical}`,
        src: entry.path,
        openPath: entry.path,
        copyPath: entry.path,
        filename: entry.filename || extractMediaFilename(entry.path),
        relativePath:
          entry.relativePath ||
          formatDisplayRelativePath(entry.path, sessionRoot, artifactDir),
        kind,
        sizeBytes: entry.sizeBytes,
        modifiedMs: entry.modifiedMs,
        sourceLabel,
        isRemoteUrl: false,
        searchBlob:
          `${entry.filename}\0${entry.relativePath}\0${entry.path}`.toLowerCase(),
      });
    }
    return out;
  }, [isRemoteSsh, workspaceMedia, sessionRoot, artifactDir, chatCanonicalKeys]);

  const normalizedQuery = query.trim().toLowerCase();

  // Search-filtered sets (used to compute live filter tab counts)
  const searchedChatItems = useMemo(() => {
    if (!normalizedQuery) return resolvedChatItems;
    return resolvedChatItems.filter((item) =>
      item.searchBlob.includes(normalizedQuery),
    );
  }, [resolvedChatItems, normalizedQuery]);

  const searchedWorkspaceItems = useMemo(() => {
    if (!normalizedQuery) return resolvedWorkspaceItems;
    return resolvedWorkspaceItems.filter((item) =>
      item.searchBlob.includes(normalizedQuery),
    );
  }, [resolvedWorkspaceItems, normalizedQuery]);

  // Live counts per filter tab
  const filterCounts = useMemo(() => {
    const counts: Record<MediaFilterKind, number> = {
      all: 0,
      image: 0,
      pdf: 0,
      video: 0,
    };
    const countList = (list: ResolvedDrawerItem[]) => {
      for (const item of list) {
        counts.all += 1;
        counts[item.kind] += 1;
      }
    };
    countList(searchedChatItems);
    countList(searchedWorkspaceItems);
    return counts;
  }, [searchedChatItems, searchedWorkspaceItems]);

  const visibleChatItems = useMemo(() => {
    if (filterKind === "all") return searchedChatItems;
    return searchedChatItems.filter((item) => item.kind === filterKind);
  }, [searchedChatItems, filterKind]);

  const visibleWorkspaceItems = useMemo(() => {
    if (filterKind === "all") return searchedWorkspaceItems;
    return searchedWorkspaceItems.filter((item) => item.kind === filterKind);
  }, [searchedWorkspaceItems, filterKind]);

  const totalCount = resolvedChatItems.length + resolvedWorkspaceItems.length;
  const visibleCount = visibleChatItems.length + visibleWorkspaceItems.length;
  const hasActiveFilter = filterKind !== "all" || normalizedQuery.length > 0;

  const handleThumbError = useCallback((key: string) => {
    setBrokenThumbs((prev) => {
      if (prev.has(key)) return prev;
      const next = new Set(prev);
      next.add(key);
      return next;
    });
  }, []);

  const handleInspectItem = useCallback(
    (item: ResolvedDrawerItem) => {
      onInspectGallery(item.src);
    },
    [onInspectGallery],
  );

  const handleOpenDefaultItem = useCallback(
    (item: ResolvedDrawerItem) => {
      if (!item.openPath) return;
      const target = item.isRemoteUrl ? "browser" : "default";
      void gatoIpc.openExternal(item.openPath, target).catch((err) => {
        onNotify?.(
          `Could not open media: ${err instanceof Error ? err.message : String(err)}`,
          "error",
        );
      });
    },
    [onNotify],
  );

  const handleRevealFinderItem = useCallback(
    (item: ResolvedDrawerItem) => {
      if (!item.openPath || item.isRemoteUrl) return;
      void gatoIpc.openExternal(item.openPath, "finder").catch((err) => {
        onNotify?.(
          `Could not reveal in Finder: ${err instanceof Error ? err.message : String(err)}`,
          "error",
        );
      });
    },
    [onNotify],
  );

  const handleCopyPathItem = useCallback(
    (item: ResolvedDrawerItem) => {
      void copyText(item.copyPath).then((ok) => {
        if (ok) {
          setCopiedKey(item.key);
          onNotify?.("Copied media path", "success");
          if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
          copyTimerRef.current = setTimeout(() => setCopiedKey(null), 1500);
        } else {
          onNotify?.("Failed to copy media path", "error");
        }
      });
    },
    [onNotify],
  );

  if (!open) {
    return null;
  }

  const isMacPlatform =
    typeof navigator !== "undefined" && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);
  const shortcutLabel = isMacPlatform ? "⌘⇧M" : "Ctrl+Shift+M";

  return (
    <>
      {/* Click-outside scrim inside SessionChatPane (zero backdrop-blur) */}
      <div
        aria-hidden="true"
        data-testid="session-media-drawer-backdrop"
        onClick={onClose}
        className="absolute inset-0 z-30 bg-black/25"
      />

      {/* Slide-over Drawer Panel anchored right */}
      <aside
        role="region"
        aria-label="Session media"
        data-testid="session-media-drawer"
        className={`absolute inset-y-0 right-0 z-40 flex flex-col border-l border-[var(--glass-edge)] bg-[rgb(var(--gato-bg-rgb)/0.97)] shadow-[-20px_0_44px_-16px_rgba(0,0,0,0.58)] ${
          compact ? "w-[min(94%,340px)]" : "w-[min(92%,392px)]"
        }`}
      >
        {/* Drawer Header */}
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[rgb(var(--gato-border-rgb)/0.24)] bg-[rgb(var(--gato-surface-rgb)/0.45)] px-3.5 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <Images className="h-4 w-4 shrink-0 text-[var(--gato-accent)]" />
            <h2 className="truncate text-[13px] font-semibold tracking-tight text-[var(--gato-text)]">
              Session Media
            </h2>
            <span
              data-testid="media-drawer-total-count"
              className="shrink-0 rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-bg-rgb)/0.65)] px-1.5 py-0.5 font-mono text-[10px] font-medium tabular-nums text-[var(--gato-dimmed)]"
            >
              {totalCount}
            </span>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            <kbd className="gato-kbd hidden sm:inline-flex">{shortcutLabel}</kbd>
            {!isRemoteSsh && (
              <button
                type="button"
                onClick={onRefreshWorkspace}
                disabled={loadingWorkspace}
                aria-label="Refresh workspace media"
                title="Refresh workspace media"
                className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] disabled:opacity-50 cursor-pointer"
              >
                <RefreshCw
                  className={`h-3.5 w-3.5 ${loadingWorkspace ? "animate-spin" : ""}`}
                />
              </button>
            )}
            <button
              type="button"
              onClick={onClose}
              aria-label="Close media drawer"
              title="Close (Esc)"
              className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] transition-colors hover:bg-[var(--glass-hover)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Search Input + Filter Tabs */}
        <div className="shrink-0 space-y-2 border-b border-[rgb(var(--gato-border-rgb)/0.2)] bg-[rgb(var(--gato-surface-rgb)/0.22)] px-3.5 py-2.5">
          {/* Quick Search */}
          <div className="relative flex items-center">
            <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[var(--gato-hint)]" />
            <input
              ref={searchInputRef}
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.stopPropagation();
                  if (query) {
                    setQuery("");
                  } else {
                    onClose();
                  }
                }
              }}
              placeholder="Filter by filename or path…"
              aria-label="Filter session media"
              className="h-8 w-full rounded-xl border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-bg-rgb)/0.65)] pl-8 pr-7 font-mono text-[11.5px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[rgb(var(--gato-accent-rgb)/0.55)] focus:outline-none"
            />
            {query && (
              <button
                type="button"
                onClick={() => setQuery("")}
                aria-label="Clear media filter"
                className="absolute right-2 inline-flex h-4 w-4 items-center justify-center rounded-full text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>

          {/* Filter Tabs: All | Images | PDFs | Videos */}
          <div
            role="tablist"
            aria-label="Filter media by kind"
            className="grid grid-cols-4 gap-1 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.22)] bg-[rgb(var(--gato-bg-rgb)/0.55)] p-0.5"
          >
            {FILTER_TABS.map((tab) => {
              const active = filterKind === tab.id;
              const count = filterCounts[tab.id];
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  data-media-filter={tab.id}
                  onClick={() => setFilterKind(tab.id)}
                  className={`inline-flex items-center justify-center gap-1 rounded-lg px-1.5 py-1 text-[11px] font-medium transition-colors cursor-pointer ${
                    active
                      ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-accent)]"
                      : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <span>{tab.label}</span>
                  <span
                    className={`font-mono text-[9.5px] tabular-nums ${
                      active ? "opacity-90" : "opacity-65"
                    }`}
                  >
                    {count}
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Scrollable Grouped Media Body */}
        <div className="flex-1 overflow-y-auto px-3.5 py-3 space-y-4">
          {totalCount === 0 && !loadingWorkspace && !workspaceError && !isRemoteSsh ? (
            <div
              data-testid="media-drawer-empty"
              className="flex flex-col items-center justify-center py-12 text-center"
            >
              <div className="mb-3 flex h-11 w-11 items-center justify-center rounded-2xl border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-surface-rgb)/0.45)]">
                <Images className="h-5 w-5 text-[var(--gato-dimmed)]" />
              </div>
              <p className="text-[13px] font-medium text-[var(--gato-text)]">
                No media in this session yet
              </p>
              <p className="mt-1 max-w-[260px] text-[11.5px] leading-relaxed text-[var(--gato-dimmed)]">
                Images, PDFs, and videos mentioned in chat, written by tools, or
                saved in your workspace and artifacts will appear here.
              </p>
            </div>
          ) : visibleCount === 0 && hasActiveFilter && !loadingWorkspace ? (
            <div
              data-testid="media-drawer-no-matches"
              className="flex flex-col items-center justify-center py-10 text-center"
            >
              <p className="text-[12.5px] text-[var(--gato-dimmed)]">
                No media matches your current filter.
              </p>
              <button
                type="button"
                onClick={() => {
                  setFilterKind("all");
                  setQuery("");
                }}
                className="mt-2.5 rounded-full border border-[rgb(var(--gato-border-rgb)/0.3)] px-3 py-1 text-[11px] font-medium text-[var(--gato-accent)] transition-colors hover:bg-[var(--glass-hover)] cursor-pointer"
              >
                Reset filters
              </button>
            </div>
          ) : (
            <>
              {/* Section 1: In Chat (pinned at top) */}
              {(visibleChatItems.length > 0 ||
                (!hasActiveFilter && resolvedChatItems.length > 0)) && (
                <section data-testid="media-section-chat" className="space-y-2">
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-1.5">
                      <h3 className="text-[11px] font-semibold uppercase tracking-wider text-[var(--gato-text)]/85">
                        In Chat
                      </h3>
                      <span className="rounded-full border border-[rgb(var(--gato-accent-rgb)/0.32)] bg-[rgb(var(--gato-accent-rgb)/0.14)] px-1.5 py-0 font-mono text-[10px] font-medium tabular-nums text-[var(--gato-accent)]">
                        {visibleChatItems.length}
                      </span>
                    </div>
                  </div>
                  <div className="space-y-2">
                    {visibleChatItems.map((item) => (
                      <MediaDrawerCard
                        key={item.key}
                        item={item}
                        sessionRoot={sessionRoot}
                        artifactDir={artifactDir}
                        sshHost={sshHost}
                        mediaServerRev={mediaServerRev}
                        copiedKey={copiedKey}
                        brokenThumb={brokenThumbs.has(item.key)}
                        onThumbError={handleThumbError}
                        onInspect={handleInspectItem}
                        onOpenDefault={handleOpenDefaultItem}
                        onRevealFinder={handleRevealFinderItem}
                        onCopyPath={handleCopyPathItem}
                      />
                    ))}
                  </div>
                </section>
              )}

              {/* Section 2: In Workspace (lazy-fetched) */}
              <section
                data-testid="media-section-workspace"
                className="space-y-2"
              >
                <div className="flex items-center justify-between">
                  <div className="flex items-center gap-1.5">
                    <h3 className="text-[11px] font-semibold uppercase tracking-wider text-[var(--gato-dimmed)]">
                      In Workspace
                    </h3>
                    {!isRemoteSsh && (
                      <span className="rounded-full border border-[rgb(var(--gato-border-rgb)/0.28)] bg-[rgb(var(--gato-surface-rgb)/0.55)] px-1.5 py-0 font-mono text-[10px] font-medium tabular-nums text-[var(--gato-dimmed)]">
                        {visibleWorkspaceItems.length}
                      </span>
                    )}
                  </div>
                  {loadingWorkspace && !isRemoteSsh && (
                    <Loader2 className="h-3 w-3 animate-spin text-[var(--gato-accent)]" />
                  )}
                </div>

                {isRemoteSsh ? (
                  <div
                    data-testid="media-workspace-ssh-note"
                    className="flex items-start gap-2.5 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.26)] bg-[rgb(var(--gato-surface-rgb)/0.34)] p-3 text-[11.5px] leading-relaxed text-[var(--gato-dimmed)]"
                  >
                    <Server className="mt-0.5 h-4 w-4 shrink-0 text-[var(--gato-accent)]" />
                    <div>
                      <p className="font-medium text-[var(--gato-text)]">
                        Remote SSH session ({sshHost})
                      </p>
                      <p className="mt-0.5 text-[11px] text-[var(--gato-dimmed)]">
                        Local workspace media scanning is skipped for remote SSH
                        hosts. Media paths referenced in chat appear above.
                      </p>
                    </div>
                  </div>
                ) : loadingWorkspace && workspaceMedia.length === 0 ? (
                  <div className="flex items-center gap-2 rounded-xl border border-[rgb(var(--gato-border-rgb)/0.2)] bg-[rgb(var(--gato-surface-rgb)/0.24)] px-3 py-4 text-xs text-[var(--gato-dimmed)]">
                    <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--gato-accent)]" />
                    <span>Scanning workspace &amp; artifacts…</span>
                  </div>
                ) : workspaceError ? (
                  <div className="flex items-center justify-between gap-2 rounded-xl border border-[rgb(var(--gato-error-rgb)/0.32)] bg-[rgb(var(--gato-error-rgb)/0.08)] px-3 py-2.5 text-[11.5px] text-[var(--gato-error)]">
                    <span className="truncate">{workspaceError}</span>
                    <button
                      type="button"
                      onClick={onRefreshWorkspace}
                      className="shrink-0 rounded-full border border-current/35 px-2 py-0.5 text-[10.5px] font-medium hover:bg-current/10 cursor-pointer"
                    >
                      Retry
                    </button>
                  </div>
                ) : visibleWorkspaceItems.length > 0 ? (
                  <div className="space-y-2">
                    {visibleWorkspaceItems.map((item) => (
                      <MediaDrawerCard
                        key={item.key}
                        item={item}
                        sessionRoot={sessionRoot}
                        artifactDir={artifactDir}
                        sshHost={sshHost}
                        mediaServerRev={mediaServerRev}
                        copiedKey={copiedKey}
                        brokenThumb={brokenThumbs.has(item.key)}
                        onThumbError={handleThumbError}
                        onInspect={handleInspectItem}
                        onOpenDefault={handleOpenDefaultItem}
                        onRevealFinder={handleRevealFinderItem}
                        onCopyPath={handleCopyPathItem}
                      />
                    ))}
                  </div>
                ) : resolvedChatItems.length > 0 &&
                  workspaceMedia.length > 0 &&
                  !hasActiveFilter ? (
                  <p className="rounded-xl border border-[rgb(var(--gato-border-rgb)/0.18)] bg-[rgb(var(--gato-surface-rgb)/0.2)] px-3 py-2.5 text-[11px] text-[var(--gato-hint)]">
                    All workspace media is already pinned in Chat above.
                  </p>
                ) : (
                  <p className="rounded-xl border border-[rgb(var(--gato-border-rgb)/0.18)] bg-[rgb(var(--gato-surface-rgb)/0.2)] px-3 py-2.5 text-[11px] text-[var(--gato-hint)]">
                    {hasActiveFilter
                      ? "No matching workspace media."
                      : "No additional media files found in workspace or artifacts."}
                  </p>
                )}
              </section>
            </>
          )}
        </div>
      </aside>
    </>
  );
});

export default SessionMediaDrawer;
