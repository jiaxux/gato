import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  ArrowLeft,
  Bell,
  Check,
  Columns2,
  ExternalLink,
  FileCode2,
  FolderOpen,
  GitBranch,
  GitCompareArrows,
  GitFork,
  Globe,
  MessageSquare,
  MessageSquareText,
  Palette,
  Plus,
  Search,
  Server,
  Terminal,
  Type,
  UserCircle2,
} from "lucide-react";
import type { GatoSession, ThemeSummary } from "../../lib/ipc";
import {
  canForkSession,
  getToolIconPath,
  type CommandPaletteProps,
} from "../../lib/uiTypes";

type PaletteSection = "Sessions" | "Actions" | "Profiles" | "Themes";

interface PaletteItem {
  id: string;
  section: PaletteSection;
  label: string;
  subtitle?: string;
  keywords?: string;
  shortcut?: string;
  icon: ReactNode;
  trailing?: ReactNode;
  onSelect: () => void;
}

function fuzzyScore(query: string, target: string): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const t = target.toLowerCase();
  if (t === q) return 1000;
  if (t.startsWith(q)) return 600 - (t.length - q.length);
  const idx = t.indexOf(q);
  if (idx >= 0) return 350 - idx;

  // Subsequence match with word-boundary bonus.
  let qi = 0;
  let score = 0;
  let consecutive = 0;
  for (let ti = 0; ti < t.length && qi < q.length; ti += 1) {
    if (t[ti] === q[qi]) {
      consecutive += 1;
      const boundary =
        ti === 0 || /[\s/_.:-]/.test(t[ti - 1] ?? "");
      score += 10 + consecutive * 6 + (boundary ? 18 : 0);
      qi += 1;
    } else {
      consecutive = 0;
    }
  }
  return qi === q.length ? score : -1;
}

function statusDotColor(status: string): string {
  switch (status.toLowerCase()) {
    case "running":
    case "starting":
      return "var(--gato-running)";
    case "waiting":
      return "var(--gato-waiting)";
    case "error":
      return "var(--gato-error)";
    default:
      return "var(--gato-idle)";
  }
}

export function CommandPalette(props: CommandPaletteProps) {
  if (!props.open) return null;
  return <CommandPaletteInner {...props} />;
}

function CommandPaletteInner({
  sessions,
  selectedSessionId,
  activeSession,
  profiles,
  selectedProfile,
  themes,
  activeThemeName,
  attentionCount,
  isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform),
  forkingSessionId = null,
  onClose,
  onSelectSession,
  onSelectProfile,
  onSelectTheme,
  onOpenNewSession,
  onForkSession,
  onJumpToNextAttention,
  onToggleSplit,
  onOpenStageTab,
  onOpenSplitTab,
  onToggleRawTerminal,
  onToggleLazygit,
  onOpenQuickFile,
  onOpenChat,
  onOpenFontSettings,
  onOpenRemoteMachines,
  onOpenExternal,
}: CommandPaletteProps) {
  const [query, setQuery] = useState("");
  const [subMode, setSubMode] = useState<"all" | "themes">("all");
  const [activeIndex, setActiveIndex] = useState(0);

  const inputRef = useRef<HTMLInputElement>(null);
  const itemRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const originalThemeRef = useRef(activeThemeName);
  const previewedThemeRef = useRef<string | null>(null);
  const onSelectThemeRef = useRef(onSelectTheme);
  onSelectThemeRef.current = onSelectTheme;

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  // Ensure any unconfirmed live theme preview reverts even if closed externally (e.g. Cmd+K toggle).
  useEffect(() => {
    return () => {
      if (
        previewedThemeRef.current &&
        previewedThemeRef.current !== originalThemeRef.current
      ) {
        onSelectThemeRef.current(originalThemeRef.current, false);
        previewedThemeRef.current = null;
      }
    };
  }, []);

  const revertThemePreviewIfNeeded = () => {
    if (
      previewedThemeRef.current &&
      previewedThemeRef.current !== originalThemeRef.current
    ) {
      onSelectTheme(originalThemeRef.current, false);
      previewedThemeRef.current = null;
    }
  };

  const handleClose = () => {
    revertThemePreviewIfNeeded();
    onClose();
  };

  const enterThemePicker = () => {
    originalThemeRef.current = activeThemeName;
    setSubMode("themes");
    setQuery("");
    setActiveIndex(0);
    inputRef.current?.focus();
  };

  const exitThemePicker = () => {
    revertThemePreviewIfNeeded();
    setSubMode("all");
    setQuery("");
    setActiveIndex(0);
    inputRef.current?.focus();
  };

  const commitTheme = (themeName: string) => {
    previewedThemeRef.current = null;
    originalThemeRef.current = themeName;
    onSelectTheme(themeName, true);
    onClose();
  };

  const filteredThemes = useMemo(() => {
    const q = query.trim();
    if (!q) return themes;
    return themes
      .map((t) => ({
        theme: t,
        score: fuzzyScore(q, `${t.name} ${t.appearance}`),
      }))
      .filter((x) => x.score > 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.theme);
  }, [themes, query]);

  // Live theme preview as user navigates in Theme Picker mode.
  useEffect(() => {
    if (subMode !== "themes") return;
    const target = filteredThemes[activeIndex];
    if (!target) return;
    if (previewedThemeRef.current !== target.name) {
      previewedThemeRef.current = target.name;
      onSelectTheme(target.name, false);
    }
  }, [subMode, activeIndex, filteredThemes, onSelectTheme]);

  const hasQuery = query.trim().length > 0;

  const allItems = useMemo<PaletteItem[]>(() => {
    const items: PaletteItem[] = [];

    // 1. Sessions
    const visibleSessions: GatoSession[] = sessions.filter((s) => !s.trashed_at);
    for (const s of visibleSessions) {
      const iconPath = getToolIconPath(s.tool);
      items.push({
        id: `session:${s.id}`,
        section: "Sessions",
        label: s.title,
        subtitle: s.ssh_host
          ? `ssh:${s.ssh_host} · ${s.tool}`
          : [s.branch, s.group_path, s.tool].filter(Boolean).join(" · "),
        keywords: `${s.title} ${s.tool} ${s.branch ?? ""} ${s.group_path} ${s.ssh_host ?? ""} ${s.project_path}`,
        icon: (
          <div className="relative flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-[rgb(var(--gato-surface-rgb)/0.85)]">
            {iconPath ? (
              <img
                src={iconPath}
                alt=""
                className="h-4 w-4 rounded-sm object-contain"
              />
            ) : (
              <span className="font-mono text-[10px] font-bold text-[var(--gato-accent)]">
                {s.tool.slice(0, 1).toUpperCase()}
              </span>
            )}
            <span
              className="absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full ring-2 ring-[var(--gato-bg)]"
              style={{ backgroundColor: statusDotColor(s.status) }}
            />
          </div>
        ),
        trailing: (
          <div className="flex items-center gap-1.5">
            {s.ssh_host && (
              <span className="inline-flex items-center gap-1 rounded-full border border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.65)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                <Server className="h-2.5 w-2.5" />
                ssh:{s.ssh_host}
              </span>
            )}
            {s.chat_unread > 0 && (
              <span className="rounded-full bg-[rgb(var(--gato-waiting-rgb)/0.2)] px-1.5 py-0.5 font-mono text-[10px] font-semibold text-[var(--gato-waiting)]">
                ✦{s.chat_unread}
              </span>
            )}
            {s.id === selectedSessionId && (
              <span className="rounded-md bg-[rgb(var(--gato-accent-rgb)/0.18)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                active
              </span>
            )}
          </div>
        ),
        onSelect: () => {
          onSelectSession(s.id);
          onClose();
        },
      });
    }

    // 2. Actions
    const actions: Omit<PaletteItem, "section">[] = [
      {
        id: "action:new-session",
        label: "New Session",
        subtitle: "Launch a local agent or compare multiple agents",
        keywords: "create add agent worktree compare",
        shortcut: "⌘N",
        icon: <Plus className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          onClose();
          onOpenNewSession(false);
        },
      },
      {
        id: "action:new-ssh",
        label: "New Remote SSH Session",
        subtitle: "Connect to a host from ~/.ssh/config or recent hosts",
        keywords: "remote ssh server connect",
        shortcut: "⌃R",
        icon: <Globe className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          onClose();
          onOpenNewSession(true);
        },
      },
      ...(onOpenRemoteMachines
        ? [
            {
              id: "action:remote-machines",
              label: "Remote Machines — Connect & Auto-Sync Gato",
              subtitle:
                "Auto-connect over SSH and mirror every remote Gato TUI session",
              keywords:
                "remote machine host ssh auto connect sync daemon tui seamless server",
              icon: <Server className="h-4 w-4 text-[var(--gato-running)]" />,
              onSelect: () => {
                onClose();
                onOpenRemoteMachines();
              },
            },
          ]
        : []),
      ...(activeSession && onForkSession && canForkSession(activeSession)
        ? [
            {
              id: "action:fork-session",
              label:
                forkingSessionId === activeSession.id
                  ? "Forking Session…"
                  : "Fork Session",
              subtitle: `Branch conversation from "${activeSession.title}" into a new session`,
              keywords: `fork branch clone duplicate conversation ${activeSession.title} ${activeSession.tool}`,
              icon: <GitFork className="h-4 w-4 text-[var(--gato-accent)]" />,
              onSelect: () => {
                if (forkingSessionId !== null) return;
                onForkSession(activeSession.id);
                onClose();
              },
            },
          ]
        : []),
      {
        id: "action:next-attention",
        label: "Jump to next waiting agent",
        subtitle:
          attentionCount > 0
            ? `${attentionCount} session${attentionCount === 1 ? "" : "s"} awaiting attention`
            : "Cycle through waiting, unread, or error agents",
        keywords: "inbox attention waiting unread next",
        shortcut: "⌘⇧U",
        icon: <Bell className="h-4 w-4 text-[var(--gato-waiting)]" />,
        trailing:
          attentionCount > 0 ? (
            <span className="rounded-full bg-[rgb(var(--gato-waiting-rgb)/0.22)] px-1.5 py-0.5 font-mono text-[10px] font-semibold text-[var(--gato-waiting)]">
              {attentionCount}
            </span>
          ) : undefined,
        onSelect: () => {
          onJumpToNextAttention();
          onClose();
        },
      },
      {
        id: "action:session-chat",
        label: "Switch to Session Chat",
        subtitle: "Unified Agent chat with GFM tables, activity timeline & inline media",
        keywords: "agent session chat modern orca transcript markdown conversation view",
        shortcut: isMac ? "⌘1" : "Ctrl+1",
        icon: <MessageSquareText className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          onOpenStageTab("chat");
          onClose();
        },
      },
      {
        id: "action:toggle-raw-terminal",
        label: "Toggle Raw Terminal",
        subtitle: "Flip between unified Agent Chat and the raw Agent PTY terminal",
        keywords: "raw agent terminal pty toggle console xterm switch",
        shortcut: isMac ? "⌘2" : "Ctrl+2",
        icon: <Terminal className="h-4 w-4 text-[var(--gato-terminal-active)]" />,
        onSelect: () => {
          if (onToggleRawTerminal) {
            onToggleRawTerminal();
          } else {
            onOpenStageTab("agent");
          }
          onClose();
        },
      },
      {
        id: "action:split-raw-terminal",
        label: "Split Raw Terminal Side-by-Side",
        subtitle: "View Raw Agent PTY alongside the unified Agent Chat",
        keywords: "split raw terminal pty side by side dual view agent chat",
        icon: <Columns2 className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          if (onOpenSplitTab) {
            onOpenSplitTab("agent");
          } else {
            onToggleSplit();
            onOpenStageTab("agent");
          }
          onClose();
        },
      },
      {
        id: "action:split-chat",
        label: "Split Chat Side-by-Side",
        subtitle: "View Agent Chat alongside the Raw Agent PTY terminal",
        keywords: "split chat side by side dual view terminal orca",
        icon: <Columns2 className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          if (onOpenSplitTab) {
            onOpenSplitTab("chat");
          } else {
            onToggleSplit();
            onOpenStageTab("chat");
          }
          onClose();
        },
      },
      {
        id: "action:toggle-split",
        label: "Toggle Split Pane",
        subtitle: "Show or hide right-hand split view alongside Agent Chat",
        keywords: "split pane side by side",
        shortcut: "⌘\\",
        icon: <Columns2 className="h-4 w-4 text-[var(--gato-dimmed)]" />,
        onSelect: () => {
          onToggleSplit();
          onClose();
        },
      },
      {
        id: "action:diff-review",
        label: "Open Diff Review",
        subtitle: "Inspect git changes and click lines to send feedback",
        keywords: "git diff review comments patch",
        icon: <GitCompareArrows className="h-4 w-4 text-[var(--gato-diff-add)]" />,
        onSelect: () => {
          onOpenStageTab("diff");
          onClose();
        },
      },
      {
        id: "action:quick-file",
        label: "Quick Open File",
        subtitle: "Fuzzy open a workspace file or insert @path in agent",
        keywords: "file open preview fuzzy search",
        shortcut: "⌘P",
        icon: <FileCode2 className="h-4 w-4 text-[var(--gato-fresh-idle)]" />,
        onSelect: () => {
          onClose();
          onOpenQuickFile();
        },
      },
      {
        id: "action:agent-chat",
        label: "Open Agent Chat",
        subtitle: "Live multi-agent message bus & broadcast composer",
        keywords: "chat drawer messages peers broadcast",
        shortcut: "⌘Y",
        icon: <MessageSquare className="h-4 w-4 text-[var(--gato-accent)]" />,
        onSelect: () => {
          onClose();
          onOpenChat();
        },
      },
      ...(activeSession &&
      (!activeSession.ssh_host || Boolean(activeSession.remote_machine_host))
        ? [
            {
              id: "action:lazygit",
              label: "Open Lazygit",
              subtitle: "Launch interactive Lazygit TUI for the active session",
              keywords: "git lazygit stage commit",
              shortcut: isMac ? "⌃G" : "Ctrl+G",
              icon: <GitBranch className="h-4 w-4 text-[var(--gato-branch)]" />,
              onSelect: () => {
                if (onToggleLazygit) {
                  onToggleLazygit();
                } else {
                  onOpenStageTab("lazygit");
                }
                onClose();
              },
            },
          ]
        : []),
      {
        id: "action:switch-theme",
        label: "Switch Theme",
        subtitle: `Current: ${activeThemeName} (${themes.length} themes — live preview)`,
        keywords: "theme color palette dark light appearance kanagawa dracula nord",
        icon: <Palette className="h-4 w-4 text-[var(--gato-group)]" />,
        trailing: (
          <span className="rounded-md border border-[var(--glass-edge)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
            {activeThemeName}
          </span>
        ),
        onSelect: enterThemePicker,
      },
      ...(onOpenFontSettings
        ? [
            {
              id: "action:font-settings",
              label: "Configure Fonts & Typography",
              subtitle: "Terminal font family, size, line height & UI font",
              keywords:
                "font fonts typography typeface monospace nerd terminal ui size line height",
              shortcut: isMac ? "⌘," : "Ctrl+,",
              icon: <Type className="h-4 w-4 text-[var(--gato-accent)]" />,
              onSelect: () => {
                onClose();
                onOpenFontSettings();
              },
            },
          ]
        : []),
    ];

    if (activeSession && !activeSession.ssh_host && activeSession.project_path) {
      const targetPath = activeSession.project_path;
      const openTargets: Array<{
        id: string;
        label: string;
        target: "cursor" | "vscode" | "zed" | "finder" | "terminal";
        icon: ReactNode;
      }> = [
        {
          id: "open-cursor",
          label: "Open in Cursor",
          target: "cursor",
          icon: <ExternalLink className="h-4 w-4 text-[var(--gato-dimmed)]" />,
        },
        {
          id: "open-vscode",
          label: "Open in VS Code",
          target: "vscode",
          icon: <ExternalLink className="h-4 w-4 text-[var(--gato-dimmed)]" />,
        },
        {
          id: "open-zed",
          label: "Open in Zed",
          target: "zed",
          icon: <ExternalLink className="h-4 w-4 text-[var(--gato-dimmed)]" />,
        },
        {
          id: "open-finder",
          label: "Open in Finder",
          target: "finder",
          icon: <FolderOpen className="h-4 w-4 text-[var(--gato-dimmed)]" />,
        },
        {
          id: "open-terminal",
          label: "Open in Terminal",
          target: "terminal",
          icon: <Terminal className="h-4 w-4 text-[var(--gato-terminal-active)]" />,
        },
      ];
      for (const ext of openTargets) {
        actions.push({
          id: `action:${ext.id}`,
          label: ext.label,
          subtitle: targetPath,
          keywords: `open external editor ${ext.target} ${activeSession.title}`,
          icon: ext.icon,
          onSelect: () => {
            onOpenExternal(targetPath, ext.target);
            onClose();
          },
        });
      }
    }

    for (const act of actions) {
      items.push({ ...act, section: "Actions" });
    }

    // 3. Profiles
    for (const p of profiles) {
      items.push({
        id: `profile:${p.name}`,
        section: "Profiles",
        label: p.name,
        subtitle:
          p.description || (p.is_default ? "Default profile" : "Switch profile"),
        keywords: `profile ${p.name} ${p.description ?? ""}`,
        icon: <UserCircle2 className="h-4 w-4 text-[var(--gato-group)]" />,
        trailing:
          p.name === selectedProfile ? (
            <Check className="h-4 w-4 text-[var(--gato-accent)]" />
          ) : undefined,
        onSelect: () => {
          onSelectProfile(p.name);
          onClose();
        },
      });
    }

    // 4. Direct theme matches when user actively types a query
    if (hasQuery) {
      for (const t of themes) {
        items.push({
          id: `theme-inline:${t.name}`,
          section: "Themes",
          label: `Theme: ${t.name}`,
          subtitle: `${t.appearance} · ${t.builtin ? "built-in" : "custom"}`,
          keywords: `theme switch palette ${t.name} ${t.appearance}`,
          icon: <ThemeSwatch theme={t} />,
          trailing:
            t.name === activeThemeName ? (
              <Check className="h-4 w-4 text-[var(--gato-accent)]" />
            ) : undefined,
          onSelect: () => commitTheme(t.name),
        });
      }
    }

    return items;
  }, [
    sessions,
    selectedSessionId,
    activeSession,
    profiles,
    selectedProfile,
    themes,
    activeThemeName,
    attentionCount,
    isMac,
    forkingSessionId,
    hasQuery,
    onClose,
    onSelectSession,
    onSelectProfile,
    onOpenNewSession,
    onForkSession,
    onJumpToNextAttention,
    onToggleSplit,
    onOpenStageTab,
    onOpenSplitTab,
    onToggleRawTerminal,
    onToggleLazygit,
    onOpenQuickFile,
    onOpenChat,
    onOpenFontSettings,
    onOpenRemoteMachines,
    onOpenExternal,
  ]);

  const filteredItems = useMemo(() => {
    const q = query.trim();
    if (!q) return allItems;
    return allItems
      .map((item) => ({
        item,
        score: Math.max(
          fuzzyScore(q, item.label),
          fuzzyScore(q, item.subtitle ?? "") * 0.7,
          fuzzyScore(q, item.keywords ?? "") * 0.6,
        ),
      }))
      .filter((x) => x.score > 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.item);
  }, [allItems, query]);

  // Group filtered items preserving section order.
  const groupedSections = useMemo(() => {
    const order: PaletteSection[] = ["Sessions", "Actions", "Profiles", "Themes"];
    const groups = new Map<PaletteSection, PaletteItem[]>();
    for (const item of filteredItems) {
      const list = groups.get(item.section);
      if (list) list.push(item);
      else groups.set(item.section, [item]);
    }
    return order
      .filter((sec) => (groups.get(sec)?.length ?? 0) > 0)
      .map((sec) => ({ section: sec, items: groups.get(sec)! }));
  }, [filteredItems]);

  const flatOrderedItems = useMemo(
    () => groupedSections.flatMap((g) => g.items),
    [groupedSections],
  );

  const listLength =
    subMode === "themes" ? filteredThemes.length : flatOrderedItems.length;

  const clampedIndex = listLength > 0 ? Math.min(activeIndex, listLength - 1) : 0;

  useEffect(() => {
    const id =
      subMode === "themes"
        ? filteredThemes[clampedIndex]?.name
        : flatOrderedItems[clampedIndex]?.id;
    if (!id) return;
    const node = itemRefs.current.get(id);
    if (node && typeof node.scrollIntoView === "function") {
      node.scrollIntoView({ block: "nearest" });
    }
  }, [clampedIndex, subMode, filteredThemes, flatOrderedItems]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    const ctrlOnly =
      event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
    const lowerKey = event.key.toLowerCase();
    if (event.key === "Escape") {
      event.preventDefault();
      if (subMode === "themes") {
        exitThemePicker();
      } else {
        handleClose();
      }
      return;
    }
    if (
      (event.key === "Backspace" || (ctrlOnly && lowerKey === "h")) &&
      subMode === "themes" &&
      query === ""
    ) {
      event.preventDefault();
      exitThemePicker();
      return;
    }
    if (
      event.key === "ArrowDown" ||
      (ctrlOnly && (lowerKey === "j" || lowerKey === "n"))
    ) {
      event.preventDefault();
      if (listLength > 0) setActiveIndex((i) => (i + 1) % listLength);
      return;
    }
    if (
      event.key === "ArrowUp" ||
      (ctrlOnly && (lowerKey === "k" || lowerKey === "p"))
    ) {
      event.preventDefault();
      if (listLength > 0)
        setActiveIndex((i) => (i - 1 + listLength) % listLength);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      if (subMode === "themes") {
        const picked = filteredThemes[clampedIndex];
        if (picked) commitTheme(picked.name);
      } else {
        const picked = flatOrderedItems[clampedIndex];
        if (picked) picked.onSelect();
      }
    }
  };

  let flatCursor = 0;

  return (
    <div
      className="fixed inset-0 z-[100] flex items-start justify-center bg-[var(--glass-backdrop)] px-4 pt-[12vh]"
      onMouseDown={handleClose}
      data-testid="command-palette-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={subMode === "themes" ? "Switch theme" : "Command palette"}
        onKeyDown={onKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[68vh] w-[620px] max-w-[94vw] flex-col overflow-hidden rounded-2xl"
      >
        {/* Spotlight Search Input */}
        <div className="flex shrink-0 items-center gap-2.5 border-b border-[var(--glass-edge)] px-4 py-3">
          {subMode === "themes" ? (
            <button
              type="button"
              onClick={exitThemePicker}
              className="liquid-glass-pill flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              title="Back to commands"
            >
              <ArrowLeft className="h-3.5 w-3.5" />
            </button>
          ) : (
            <Search className="h-4 w-4 shrink-0 text-[var(--gato-accent)]" />
          )}
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            placeholder={
              subMode === "themes"
                ? "Filter Gato themes (live preview on ↑/↓)…"
                : "Search sessions, actions, themes, or profiles…"
            }
            aria-label="Spotlight search"
            className="min-w-0 flex-1 bg-transparent text-sm text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none"
          />
          {subMode === "all" && onOpenFontSettings && (
            <button
              type="button"
              onClick={() => {
                handleClose();
                onOpenFontSettings();
              }}
              title={`Configure Fonts & Typography (${isMac ? "⌘," : "Ctrl+,"})`}
              aria-label="Configure Fonts & Typography"
              className="liquid-glass-pill hidden items-center rounded-lg px-2 py-1 text-[10.5px] font-semibold text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] sm:inline-flex cursor-pointer"
            >
              <span className="text-[var(--gato-accent)]">Aa</span>
            </button>
          )}
          {subMode === "all" && (
            <button
              type="button"
              onClick={enterThemePicker}
              title="Switch Theme"
              className="liquid-glass-pill hidden items-center gap-1.5 rounded-lg px-2 py-1 font-mono text-[10px] text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] sm:inline-flex cursor-pointer"
            >
              <Palette className="h-3 w-3 text-[var(--gato-group)]" />
              <span>{activeThemeName}</span>
            </button>
          )}
          <kbd className="gato-kbd">Esc</kbd>
        </div>

        {/* Results */}
        <div className="min-h-0 flex-1 overflow-y-auto p-2">
          {subMode === "themes" ? (
            filteredThemes.length === 0 ? (
              <div className="py-10 text-center text-xs text-[var(--gato-hint)]">
                No matching themes.
              </div>
            ) : (
              <div className="space-y-0.5">
                {filteredThemes.map((t, idx) => {
                  const selected = idx === clampedIndex;
                  const isCurrent = t.name === originalThemeRef.current;
                  return (
                    <button
                      key={t.name}
                      ref={(node) => {
                        if (node) itemRefs.current.set(t.name, node);
                        else itemRefs.current.delete(t.name);
                      }}
                      type="button"
                      onMouseEnter={() => setActiveIndex(idx)}
                      onClick={() => commitTheme(t.name)}
                      className={`flex w-full items-center gap-3 rounded-[10px] px-3 py-2 text-left transition-colors cursor-pointer ${
                        selected
                          ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                          : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)]"
                      }`}
                    >
                      <ThemeSwatch theme={t} />
                      <div className="min-w-0 flex-1">
                        <div className="truncate font-mono text-xs font-medium text-[var(--gato-text)]">
                          {t.name}
                        </div>
                        <div className="font-mono text-[10px] text-[var(--gato-hint)]">
                          {t.appearance} · {t.builtin ? "built-in" : "custom"}
                        </div>
                      </div>
                      {isCurrent && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-[rgb(var(--gato-accent-rgb)/0.16)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                          <Check className="h-3 w-3" />
                          saved
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            )
          ) : groupedSections.length === 0 ? (
            <div className="py-10 text-center text-xs text-[var(--gato-hint)]">
              No matching sessions, actions, or profiles.
            </div>
          ) : (
            <div className="space-y-2.5">
              {groupedSections.map((group) => (
                <div key={group.section}>
                  <div className="px-2.5 pb-1 font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                    {group.section}
                  </div>
                  <div className="space-y-0.5">
                    {group.items.map((item) => {
                      const idx = flatCursor++;
                      const selected = idx === clampedIndex;
                      return (
                        <button
                          key={item.id}
                          ref={(node) => {
                            if (node) itemRefs.current.set(item.id, node);
                            else itemRefs.current.delete(item.id);
                          }}
                          type="button"
                          onMouseEnter={() => setActiveIndex(idx)}
                          onClick={item.onSelect}
                          className={`flex w-full items-center gap-3 rounded-[10px] px-3 py-2 text-left transition-colors cursor-pointer ${
                            selected
                              ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)] ring-1 ring-inset ring-[rgb(var(--gato-accent-rgb)/0.45)]"
                              : "text-[var(--gato-dimmed)] hover:bg-[var(--glass-hover)]"
                          }`}
                        >
                          <span className="flex shrink-0 items-center justify-center">
                            {item.icon}
                          </span>
                          <div className="min-w-0 flex-1">
                            <div className="truncate text-xs font-medium text-[var(--gato-text)]">
                              {item.label}
                            </div>
                            {item.subtitle && (
                              <div className="truncate font-mono text-[10px] text-[var(--gato-hint)]">
                                {item.subtitle}
                              </div>
                            )}
                          </div>
                          {item.trailing}
                          {item.shortcut && (
                            <kbd className="gato-kbd shrink-0">
                              {item.shortcut}
                            </kbd>
                          )}
                        </button>
                      );
                    })}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Footer */}
        <footer className="flex shrink-0 items-center justify-between border-t border-[var(--glass-edge)] bg-[rgb(var(--gato-surface-rgb)/0.38)] px-4 py-2 font-mono text-[10px] text-[var(--gato-hint)]">
          <span className="inline-flex items-center gap-1.5">
            {subMode === "themes" ? (
              <>
                <kbd className="gato-kbd">↑↓</kbd>
                <span>live preview</span>
                <span className="opacity-50">·</span>
                <kbd className="gato-kbd">↵</kbd>
                <span>save</span>
                <span className="opacity-50">·</span>
                <kbd className="gato-kbd">Esc</kbd>
                <span>revert</span>
              </>
            ) : (
              <>
                <kbd className="gato-kbd">↑↓</kbd>
                <span>navigate</span>
                <span className="opacity-50">·</span>
                <kbd className="gato-kbd">↵</kbd>
                <span>select</span>
                <span className="opacity-50">·</span>
                <kbd className="gato-kbd">Esc</kbd>
                <span>close</span>
              </>
            )}
          </span>
          <span>
            {subMode === "themes"
              ? `${filteredThemes.length} themes`
              : `${flatOrderedItems.length} results`}
          </span>
        </footer>
      </div>
    </div>
  );
}

export default CommandPalette;

function ThemeSwatch({ theme }: { theme: ThemeSummary }) {
  return (
    <span
      className="flex h-6 w-6 shrink-0 items-center justify-center overflow-hidden rounded-lg border border-[var(--glass-edge)] shadow-inner"
      style={{ backgroundColor: theme.background }}
      aria-hidden="true"
    >
      <span
        className="h-2.5 w-2.5 rounded-full"
        style={{ backgroundColor: theme.accent }}
      />
    </span>
  );
}
