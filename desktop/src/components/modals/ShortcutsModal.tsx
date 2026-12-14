import { useEffect, useMemo, useRef, useState } from "react";
import { Keyboard, Search, X } from "lucide-react";

export interface ShortcutsModalProps {
  open: boolean;
  isMac?: boolean;
  onClose: () => void;
}

interface ShortcutItem {
  id: string;
  category: string;
  label: string;
  description: string;
  macKeys: string[];
  otherKeys: string[];
  keywords?: string;
}

export const KEYBOARD_SHORTCUTS: readonly ShortcutItem[] = [
  // Navigation & Focus
  {
    id: "focus-left",
    category: "Navigation & Focus",
    label: "Focus Left Pane",
    description: "Move keyboard focus left (Split → Primary → Sidebar)",
    macKeys: ["⌃", "H"],
    otherKeys: ["Ctrl", "H"],
    keywords: "vim pane left sidebar",
  },
  {
    id: "focus-right",
    category: "Navigation & Focus",
    label: "Focus Right Pane",
    description: "Move keyboard focus right (Sidebar → Primary → Split)",
    macKeys: ["⌃", "L"],
    otherKeys: ["Ctrl", "L"],
    keywords: "vim pane right split",
  },
  {
    id: "next-session",
    category: "Navigation & Focus",
    label: "Next Session",
    description: "Step down through visible sessions in sidebar order",
    macKeys: ["⌃", "J"],
    otherKeys: ["Ctrl", "J"],
    keywords: "vim down session switch",
  },
  {
    id: "prev-session",
    category: "Navigation & Focus",
    label: "Previous Session",
    description: "Step up through visible sessions in sidebar order",
    macKeys: ["⌃", "K"],
    otherKeys: ["Alt", "K"],
    keywords: "vim up session switch",
  },
  {
    id: "quick-jump-digits",
    category: "Navigation & Focus",
    label: "Quick Jump to Session 1–9",
    description: "Jump straight to the N-th active session in sidebar order",
    macKeys: ["⌘", "⌥", "1–9"],
    otherKeys: ["Ctrl", "Alt", "1–9"],
    keywords: "quick jump switch number digit",
  },
  {
    id: "activity-jump",
    category: "Navigation & Focus",
    label: "Activity Jump Palette",
    description: "Open quick jump overlay ranked by Waiting, Error & Running sessions",
    macKeys: ["⌘", "⇧", "J"],
    otherKeys: ["Ctrl", "Shift", "J"],
    keywords: "activity jump waiting running switch",
  },
  {
    id: "next-attention",
    category: "Navigation & Focus",
    label: "Jump to Next Attention",
    description: "Cycle directly to the next Waiting, Error, or Unread session",
    macKeys: ["⌘", "⇧", "U"],
    otherKeys: ["Ctrl", "Shift", "U"],
    keywords: "attention waiting error unread",
  },
  {
    id: "toggle-sidebar",
    category: "Navigation & Focus",
    label: "Toggle Sidebar",
    description: "Collapse or expand the workspace sidebar",
    macKeys: ["⌘", "B"],
    otherKeys: ["Ctrl", "B"],
    keywords: "sidebar panel collapse",
  },

  // Stage & Splits
  {
    id: "toggle-split",
    category: "Stage & Splits",
    label: "Toggle Right Split Dock",
    description: "Open or close the side-by-side companion pane",
    macKeys: ["⌘", "\\"],
    otherKeys: ["Ctrl", "\\"],
    keywords: "split pane right horizontal",
  },
  {
    id: "workspace-folder-browser",
    category: "Stage & Splits",
    label: "Toggle Workspace Folder Browser",
    description:
      "Browse the active workspace folders and subfolders alongside chat",
    macKeys: ["⌘", "⇧", "E"],
    otherKeys: ["Ctrl", "Shift", "E"],
    keywords: "files folder explorer tree browser workspace sidebar",
  },
  {
    id: "agent-chat-view",
    category: "Stage & Splits",
    label: "Focus Agent Chat",
    description: "Return primary pane to structured Agent Chat",
    macKeys: ["⌘", "1"],
    otherKeys: ["Ctrl", "1"],
    keywords: "chat agent primary",
  },
  {
    id: "toggle-raw-terminal",
    category: "Stage & Splits",
    label: "Toggle Raw PTY Terminal",
    description: "Flip between modern Agent Chat and live Raw PTY terminal",
    macKeys: ["⌘", "2"],
    otherKeys: ["Ctrl", "2"],
    keywords: "raw pty terminal shell",
  },
  {
    id: "toggle-lazygit",
    category: "Stage & Splits",
    label: "Toggle Lazygit",
    description: "Open or close Lazygit in split view from anywhere",
    macKeys: ["⌃", "G"],
    otherKeys: ["Ctrl", "G"],
    keywords: "git lazygit diff",
  },
  {
    id: "quick-file-open",
    category: "Stage & Splits",
    label: "Quick Open File",
    description: "Fuzzy-search workspace files to preview or @mention",
    macKeys: ["⌘", "P"],
    otherKeys: ["Ctrl", "P"],
    keywords: "file search preview open",
  },

  // Sessions & Terminal
  {
    id: "new-session",
    category: "Sessions & Terminal",
    label: "New Session",
    description: "Launch a new local agent worktree or terminal session",
    macKeys: ["⌘", "N"],
    otherKeys: ["Ctrl", "N"],
    keywords: "create new worktree session",
  },
  {
    id: "new-remote-session",
    category: "Sessions & Terminal",
    label: "New Remote SSH Session",
    description: "Launch a session on a remote SSH host",
    macKeys: ["⌘", "⇧", "N"],
    otherKeys: ["Ctrl", "Shift", "N"],
    keywords: "ssh remote host session",
  },
  {
    id: "peer-chat",
    category: "Sessions & Terminal",
    label: "Toggle Peer Agent Chat",
    description: "Open the multi-agent peer communication drawer",
    macKeys: ["⌘", "Y"],
    otherKeys: ["Ctrl", "Y"],
    keywords: "peers chat drawer broadcast",
  },
  {
    id: "quote-to-chat",
    category: "Sessions & Terminal",
    label: "Quote Selection to Chat",
    description: "Attach highlighted chat text as a quoted block in composer",
    macKeys: ["⌘", "L"],
    otherKeys: ["Ctrl", "L"],
    keywords: "quote selection composer",
  },
  {
    id: "side-question",
    category: "Sessions & Terminal",
    label: "Ask Side Question (/btw)",
    description: "Open a non-blocking side question alongside the active session",
    macKeys: ["⌘", "E"],
    otherKeys: ["Ctrl", "E"],
    keywords: "btw side question",
  },
  {
    id: "reset-terminal",
    category: "Sessions & Terminal",
    label: "Reset Terminal Modes",
    description: "Clear wedged mouse/bracketed-paste/alt-screen modes in active PTY",
    macKeys: ["⌘", "⌥", "R"],
    otherKeys: ["Ctrl", "Alt", "R"],
    keywords: "reset terminal wedged tui mouse",
  },
  {
    id: "terminal-zoom",
    category: "Sessions & Terminal",
    label: "Terminal Font Zoom",
    description: "Increase, decrease, or reset terminal font size",
    macKeys: ["⌘", "+ / - / 0"],
    otherKeys: ["Ctrl", "+ / - / 0"],
    keywords: "zoom font size terminal",
  },

  // Hub, Settings & Help
  {
    id: "command-palette",
    category: "Hub, Settings & Help",
    label: "Command Palette",
    description: "Search sessions, actions, profiles, and live theme previews",
    macKeys: ["⌘", "K"],
    otherKeys: ["Ctrl", "K"],
    keywords: "command palette search themes",
  },
  {
    id: "control-center",
    category: "Hub, Settings & Help",
    label: "Control Center",
    description: "Open Settings, Notification Sounds, MCP Servers, Skills, Plugins & Fleet Ops",
    macKeys: ["⌘", ","],
    otherKeys: ["Ctrl", ","],
    keywords: "settings control center mcp skills plugins fleet sounds",
  },
  {
    id: "font-settings",
    category: "Hub, Settings & Help",
    label: "Fonts & Typography",
    description: "Customize terminal & UI font families, sizes, and line height",
    macKeys: ["⌘", "⇧", ","],
    otherKeys: ["Ctrl", "Shift", ","],
    keywords: "fonts typography family",
  },
  {
    id: "shortcuts-help",
    category: "Hub, Settings & Help",
    label: "Keyboard Shortcuts",
    description: "Open this searchable keyboard shortcuts cheatsheet",
    macKeys: ["?"],
    otherKeys: ["?"],
    keywords: "help cheatsheet keys shortcuts",
  },
];

export function ShortcutsModal({
  open,
  isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform),
  onClose,
}: ShortcutsModalProps) {
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    const timer = window.setTimeout(() => {
      inputRef.current?.focus();
    }, 0);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, onClose]);

  const grouped = useMemo(() => {
    const q = query.trim().toLowerCase();
    const filtered = q
      ? KEYBOARD_SHORTCUTS.filter((item) => {
          const keys = (isMac ? item.macKeys : item.otherKeys).join(" ");
          const haystack = `${item.category} ${item.label} ${item.description} ${keys} ${item.keywords ?? ""}`.toLowerCase();
          return haystack.includes(q);
        })
      : KEYBOARD_SHORTCUTS;

    const map = new Map<string, ShortcutItem[]>();
    for (const item of filtered) {
      const list = map.get(item.category);
      if (list) list.push(item);
      else map.set(item.category, [item]);
    }
    return Array.from(map.entries());
  }, [query, isMac]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-[96] flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={onClose}
      data-testid="shortcuts-modal-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="shortcuts-modal-title"
        data-testid="shortcuts-modal"
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[85vh] w-[680px] max-w-[95vw] flex-col overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
              <Keyboard className="h-4 w-4" aria-hidden="true" />
            </div>
            <div className="min-w-0">
              <h2
                id="shortcuts-modal-title"
                className="truncate text-sm font-semibold text-[var(--gato-text)]"
              >
                Keyboard Shortcuts
              </h2>
              <p className="truncate text-[11px] text-[var(--gato-dimmed)]">
                Quick reference for navigation, split panes, workspace browser, terminals, and tools
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <kbd className="gato-kbd">?</kbd>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close shortcuts"
              title="Close (Esc)"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </header>

        {/* Search bar */}
        <div className="shrink-0 border-b border-[var(--glass-edge)] px-5 py-2.5 bg-[var(--gato-surface)]">
          <div className="relative flex items-center">
            <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[var(--gato-hint)]" />
            <input
              ref={inputRef}
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Search shortcuts by action, pane, or key…"
              aria-label="Search keyboard shortcuts"
              className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] py-1.5 pl-8 pr-8 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[var(--gato-accent)] focus:outline-none"
            />
            {query && (
              <button
                type="button"
                onClick={() => setQuery("")}
                aria-label="Clear shortcut search"
                className="absolute right-2 rounded p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        </div>

        {/* Grouped shortcut list */}
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4 space-y-5 bg-[var(--gato-elevated)]">
          {grouped.length === 0 ? (
            <div className="py-10 text-center text-xs text-[var(--gato-dimmed)]">
              No shortcuts match &ldquo;{query}&rdquo;.
            </div>
          ) : (
            grouped.map(([category, items]) => (
              <section key={category}>
                <h3 className="mb-2 font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                  {category}
                </h3>
                <div className="divide-y divide-[var(--glass-edge)] rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                  {items.map((item) => {
                    const keys = isMac ? item.macKeys : item.otherKeys;
                    return (
                      <div
                        key={item.id}
                        className="flex items-center justify-between gap-4 px-3.5 py-2.5"
                      >
                        <div className="min-w-0">
                          <div className="text-xs font-medium text-[var(--gato-text)]">
                            {item.label}
                          </div>
                          <div className="text-[11px] text-[var(--gato-dimmed)]">
                            {item.description}
                          </div>
                        </div>
                        <div className="flex shrink-0 items-center gap-1">
                          {keys.map((k, idx) => (
                            <kbd key={`${item.id}-${idx}`} className="gato-kbd">
                              {k}
                            </kbd>
                          ))}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            ))
          )}
        </div>

        {/* Footer */}
        <footer className="flex shrink-0 items-center justify-between border-t border-[var(--glass-edge)] bg-[var(--gato-surface)] px-5 py-2.5 text-[11px] text-[var(--gato-dimmed)]">
          <span>
            Showing {grouped.reduce((sum, [, items]) => sum + items.length, 0)} of{" "}
            {KEYBOARD_SHORTCUTS.length} shortcuts
          </span>
          <span className="inline-flex items-center gap-1.5">
            Press <kbd className="gato-kbd">Esc</kbd> to close
          </span>
        </footer>
      </div>
    </div>
  );
}

export default ShortcutsModal;
