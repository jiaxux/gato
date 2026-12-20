import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { RepoBase, RichDiffFile } from "../../lib/types";
import type { BranchInfo } from "../../lib/api";
import { buildDiffTree, type DiffTreeNode } from "../../lib/diffTree";
import { useWebSettings } from "../../hooks/useWebSettings";
import { fetchBranches, setSessionDiffBase } from "../../lib/api";
import { CopyPathContextMenu, type PathMenuState } from "./CopyPathContextMenu";
import { STATUS_COLORS } from "./statusStyles";

interface Props {
  files: RichDiffFile[];
  /** One entry per repo whose diff was computed. Single-repo sessions
   *  get a one-element array; workspace sessions get one per member.
   *  See #1047. */
  perRepoBases: RepoBase[];
  warning: string | null;
  selectedPath: string | null;
  selectedRepoName: string | undefined;
  loading: boolean;
  onSelectFile: (path: string, repoName?: string) => void;
  /** Session id used by the `vs <ref>` chip popover to PATCH the
   *  per-session base-branch override. `null` hides the picker. */
  sessionId?: string | null;
  /** Repo path used to populate the branch typeahead in the picker.
   *  `null` hides the picker. */
  repoPath?: string | null;
  /** Current persisted override (also reflected in `perRepoBases[0].base_branch`
   *  on next refetch). Used to label the "Reset" affordance and to
   *  pre-fill the typeahead. */
  baseBranchOverride?: string | null;
  /** Called after a successful PATCH so the parent re-fetches the diff
   *  against the new base. */
  onBaseBranchChanged?: () => void;
}

const STATUS_LETTERS: Record<string, string> = {
  added: "A",
  modified: "M",
  deleted: "D",
  renamed: "R",
  copied: "C",
  untracked: "?",
  conflicted: "U",
};

// Unique key for a tree node (dir path or file path)
function nodeKey(node: DiffTreeNode): string {
  return node.kind === "dir" ? `dir:${node.path}` : node.file.path;
}

function FlatList({
  files,
  selectedPath,
  selectedRepoName,
  onSelectFile,
  focusedIndex,
  onFocusIndex,
  indexOffset = 0,
  paddingClass = "px-3",
  repoNameForSelect,
}: {
  files: RichDiffFile[];
  selectedPath: string | null;
  selectedRepoName: string | undefined;
  onSelectFile: (path: string, repoName?: string) => void;
  focusedIndex: number;
  onFocusIndex: (i: number) => void;
  indexOffset?: number;
  paddingClass?: string;
  repoNameForSelect?: string;
}) {
  return (
    <>
      {files.map((file, i) => {
        const idx = indexOffset + i;
        const parts = file.path.split("/");
        const fileName = parts.pop() || file.path;
        const dirPath = parts.length > 0 ? parts.join("/") + "/" : "";
        const isSelected = file.path === selectedPath && file.repo_name === selectedRepoName;
        const isFocused = idx === focusedIndex;

        return (
          <button
            key={`${file.repo_name ?? ""}::${file.path}`}
            type="button"
            data-index={idx}
            data-path={file.path}
            onClick={() => onSelectFile(file.path, repoNameForSelect ?? file.repo_name)}
            onMouseEnter={() => onFocusIndex(idx)}
            className={`w-full text-left ${paddingClass} min-h-[44px] md:min-h-0 py-2.5 md:py-1.5 cursor-pointer touch-manipulation transition-colors flex items-center gap-2 ${
              isSelected
                ? "bg-surface-850 text-text-primary"
                : "text-text-secondary hover:bg-surface-800/50 active:bg-surface-800/80 md:active:bg-surface-800/50"
            } ${isFocused ? "outline outline-1 outline-brand-600/60 -outline-offset-1" : ""}`}
          >
            <span
              className={`shrink-0 font-mono text-[13px] md:text-[12px] w-3 text-center ${STATUS_COLORS[file.status] ?? "text-text-muted"}`}
            >
              {STATUS_LETTERS[file.status] ?? "?"}
            </span>
            <span className="truncate min-w-0 flex-1">
              {dirPath && <span className="font-mono text-xs md:text-[11px] text-text-dim">{dirPath}</span>}
              <span className="font-mono text-[13px] md:text-[12px]">{fileName}</span>
            </span>
            <span className="shrink-0 font-mono text-xs md:text-[11px] flex items-center gap-1">
              {file.additions > 0 && <span className="text-status-running">+{file.additions}</span>}
              {file.deletions > 0 && <span className="text-status-error">-{file.deletions}</span>}
            </span>
          </button>
        );
      })}
    </>
  );
}

function TreeView({
  nodes,
  selectedPath,
  selectedRepoName,
  onSelectFile,
  onToggleDir,
  focusedIndex,
  onFocusIndex,
  indexOffset = 0,
  indentOffset = 0,
  repoNameForSelect,
}: {
  nodes: DiffTreeNode[];
  selectedPath: string | null;
  selectedRepoName: string | undefined;
  onSelectFile: (path: string, repoName?: string) => void;
  onToggleDir: (dirPath: string) => void;
  focusedIndex: number;
  onFocusIndex: (i: number) => void;
  indexOffset?: number;
  /** Extra left padding in px applied to every row. Multi-repo passes
   *  a non-zero value so tree rows nest visually under the repo
   *  header. */
  indentOffset?: number;
  /** When set, file rows pass this as the `repoName` argument to
   *  `onSelectFile`. Multi-repo uses it so the right pane knows which
   *  repo the file belongs to; single-repo leaves it `undefined`. */
  repoNameForSelect?: string;
}) {
  return (
    <>
      {nodes.map((node, i) => {
        const idx = indexOffset + i;
        const isFocused = idx === focusedIndex;
        const focusRing = isFocused ? "outline outline-1 outline-brand-600/60 -outline-offset-1" : "";

        if (node.kind === "dir") {
          return (
            <button
              key={nodeKey(node)}
              type="button"
              data-index={idx}
              data-path={node.path}
              onClick={() => onToggleDir(node.path)}
              onMouseEnter={() => onFocusIndex(idx)}
              aria-expanded={!node.collapsed}
              className={`w-full text-left min-h-[44px] md:min-h-0 py-2.5 md:py-1.5 cursor-pointer touch-manipulation transition-colors flex items-center gap-1.5 text-text-muted hover:bg-surface-800/50 active:bg-surface-800/80 md:active:bg-surface-800/50 ${focusRing}`}
              style={{
                paddingLeft: `${node.depth * 16 + 12 + indentOffset}px`,
                paddingRight: 12,
              }}
            >
              <svg
                className={`w-3 h-3 shrink-0 text-text-dim transition-transform duration-75 ${
                  node.collapsed ? "-rotate-90" : ""
                }`}
                viewBox="0 0 16 16"
                fill="currentColor"
              >
                <path d="M4 6l4 4 4-4" />
              </svg>
              <span className="font-mono text-[13px] md:text-[12px] truncate flex-1">{node.name}</span>
              <span className="shrink-0 font-mono text-xs md:text-[10px] text-text-dim">{node.fileCount}</span>
              <span className="shrink-0 font-mono text-xs md:text-[11px] flex items-center gap-1">
                {node.additions > 0 && <span className="text-status-running">+{node.additions}</span>}
                {node.deletions > 0 && <span className="text-status-error">-{node.deletions}</span>}
              </span>
            </button>
          );
        }

        const file = node.file;
        const fileName = file.path.split("/").pop() || file.path;
        const isSelected = file.path === selectedPath && file.repo_name === selectedRepoName;

        return (
          <button
            key={`${file.repo_name ?? ""}::${file.path}`}
            type="button"
            data-index={idx}
            data-path={file.path}
            onClick={() => onSelectFile(file.path, repoNameForSelect ?? file.repo_name)}
            onMouseEnter={() => onFocusIndex(idx)}
            className={`w-full text-left min-h-[44px] md:min-h-0 py-2.5 md:py-1.5 cursor-pointer touch-manipulation transition-colors flex items-center gap-2 ${
              isSelected
                ? "bg-surface-850 text-text-primary"
                : "text-text-secondary hover:bg-surface-800/50 active:bg-surface-800/80 md:active:bg-surface-800/50"
            } ${focusRing}`}
            style={{
              paddingLeft: `${node.depth * 16 + 12 + indentOffset}px`,
              paddingRight: 12,
            }}
          >
            <span
              className={`shrink-0 font-mono text-[13px] md:text-[12px] w-3 text-center ${STATUS_COLORS[file.status] ?? "text-text-muted"}`}
            >
              {STATUS_LETTERS[file.status] ?? "?"}
            </span>
            <span className="font-mono text-[13px] md:text-[12px] truncate flex-1">{fileName}</span>
            <span className="shrink-0 font-mono text-xs md:text-[11px] flex items-center gap-1">
              {file.additions > 0 && <span className="text-status-running">+{file.additions}</span>}
              {file.deletions > 0 && <span className="text-status-error">-{file.deletions}</span>}
            </span>
          </button>
        );
      })}
    </>
  );
}

function scrollToIndex(container: HTMLDivElement | null, index: number) {
  container?.querySelector(`[data-index="${index}"]`)?.scrollIntoView({ block: "nearest" });
}

export function DiffFileList({
  files,
  perRepoBases,
  warning,
  selectedPath,
  selectedRepoName,
  loading,
  onSelectFile,
  sessionId,
  repoPath,
  baseBranchOverride,
  onBaseBranchChanged,
}: Props) {
  const isMultiRepo = perRepoBases.length > 1;
  // Multi-repo workspaces compose multiple `(name, base_branch)` pairs;
  // single-repo sessions get one entry and we don't show a per-repo
  // header at all. See #1047.
  const singleBaseBranch = perRepoBases[0]?.base_branch ?? "main";
  const [collapsedRepos, setCollapsedRepos] = useState<Set<string>>(() => new Set());
  const toggleRepo = useCallback((name: string) => {
    setCollapsedRepos((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  }, []);
  const filesByRepo = useMemo(() => {
    const map = new Map<string, RichDiffFile[]>();
    for (const f of files) {
      const key = f.repo_name ?? "";
      const arr = map.get(key);
      if (arr) arr.push(f);
      else map.set(key, [f]);
    }
    return map;
  }, [files]);
  const { settings, update } = useWebSettings();
  const viewMode = settings.diffViewMode;
  const collapsedDirs = useMemo(() => new Set(settings.collapsedDiffDirs), [settings.collapsedDiffDirs]);
  const [focusedIndex, setFocusedIndex] = useState(-1);
  const listRef = useRef<HTMLDivElement>(null);

  const totalAdditions = files.reduce((sum, f) => sum + f.additions, 0);
  const totalDeletions = files.reduce((sum, f) => sum + f.deletions, 0);

  const treeNodes = useMemo(
    () => (isMultiRepo ? [] : buildDiffTree(files, collapsedDirs)),
    [isMultiRepo, files, collapsedDirs],
  );

  const multiRepoLayout = useMemo(() => {
    if (!isMultiRepo) return null;
    const groups: MultiRepoGroupLayout[] = [];
    const navItems: MultiRepoNavItem[] = [];
    for (const repo of perRepoBases) {
      const name = repo.repo_name ?? "";
      const repoFiles = filesByRepo.get(name) ?? [];
      const collapsed = collapsedRepos.has(name);
      const adds = repoFiles.reduce((s, f) => s + f.additions, 0);
      const dels = repoFiles.reduce((s, f) => s + f.deletions, 0);
      const ns = `${name}${REPO_NS_SEP}`;
      const headerIndex = navItems.length;
      navItems.push({ kind: "repo", name, collapsed });
      const bodyOffset = navItems.length;
      let repoTreeNodes: DiffTreeNode[] = [];
      if (!collapsed && repoFiles.length > 0) {
        if (viewMode === "tree") {
          const localCollapsed = new Set<string>();
          for (const k of collapsedDirs) {
            if (k.startsWith(ns)) localCollapsed.add(k.slice(ns.length));
          }
          repoTreeNodes = buildDiffTree(repoFiles, localCollapsed);
          for (const node of repoTreeNodes) {
            if (node.kind === "dir") {
              navItems.push({ kind: "dir", dirKey: `${ns}${node.path}`, collapsed: node.collapsed });
            } else {
              navItems.push({ kind: "file", path: node.file.path, repoName: name || node.file.repo_name });
            }
          }
        } else {
          for (const f of repoFiles) {
            navItems.push({ kind: "file", path: f.path, repoName: f.repo_name ?? (name || undefined) });
          }
        }
      }
      groups.push({
        repo,
        name,
        repoFiles,
        collapsed,
        adds,
        dels,
        ns,
        headerIndex,
        bodyOffset,
        treeNodes: repoTreeNodes,
      });
    }
    return { groups, navItems };
  }, [isMultiRepo, perRepoBases, filesByRepo, collapsedRepos, viewMode, collapsedDirs]);

  const toggleDir = useCallback(
    (dirPath: string) => {
      const next = new Set(settings.collapsedDiffDirs);
      if (next.has(dirPath)) {
        next.delete(dirPath);
      } else {
        next.add(dirPath);
      }
      update({ collapsedDiffDirs: [...next] });
    },
    [settings.collapsedDiffDirs, update],
  );

  const toggleViewMode = useCallback(() => {
    const next = viewMode === "flat" ? "tree" : "flat";
    update({ diffViewMode: next });
    setFocusedIndex(-1);
  }, [viewMode, update]);

  // Total number of visible items for keyboard nav
  const itemCount = multiRepoLayout
    ? multiRepoLayout.navItems.length
    : viewMode === "tree"
      ? treeNodes.length
      : files.length;

  // Clamp focused index when item count shrinks
  const clampedFocusedIndex = focusedIndex >= itemCount ? -1 : focusedIndex;

  // Keyboard navigation
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (itemCount === 0) return;

      switch (e.key) {
        case "ArrowDown": {
          e.preventDefault();
          const next = clampedFocusedIndex < itemCount - 1 ? clampedFocusedIndex + 1 : clampedFocusedIndex;
          setFocusedIndex(next);
          scrollToIndex(listRef.current, next);
          break;
        }
        case "ArrowUp": {
          e.preventDefault();
          const next = clampedFocusedIndex > 0 ? clampedFocusedIndex - 1 : 0;
          setFocusedIndex(next);
          scrollToIndex(listRef.current, next);
          break;
        }
        case "ArrowRight": {
          if (multiRepoLayout) {
            const item = multiRepoLayout.navItems[clampedFocusedIndex];
            if (item?.kind === "repo" && item.collapsed) {
              e.preventDefault();
              toggleRepo(item.name);
            } else if (item?.kind === "dir" && item.collapsed) {
              e.preventDefault();
              toggleDir(item.dirKey);
            }
          } else {
            const rNode = viewMode === "tree" ? treeNodes[clampedFocusedIndex] : undefined;
            if (rNode?.kind === "dir" && rNode.collapsed) {
              e.preventDefault();
              toggleDir(rNode.path);
            }
          }
          break;
        }
        case "ArrowLeft": {
          if (multiRepoLayout) {
            const item = multiRepoLayout.navItems[clampedFocusedIndex];
            if (item?.kind === "repo" && !item.collapsed) {
              e.preventDefault();
              toggleRepo(item.name);
            } else if (item?.kind === "dir" && !item.collapsed) {
              e.preventDefault();
              toggleDir(item.dirKey);
            }
          } else {
            const lNode = viewMode === "tree" ? treeNodes[clampedFocusedIndex] : undefined;
            if (lNode?.kind === "dir" && !lNode.collapsed) {
              e.preventDefault();
              toggleDir(lNode.path);
            }
          }
          break;
        }
        case "Enter":
        case " ": {
          e.preventDefault();
          if (clampedFocusedIndex < 0) break;
          if (multiRepoLayout) {
            const item = multiRepoLayout.navItems[clampedFocusedIndex];
            if (item?.kind === "repo") {
              toggleRepo(item.name);
            } else if (item?.kind === "dir") {
              toggleDir(item.dirKey);
            } else if (item?.kind === "file") {
              onSelectFile(item.path, item.repoName);
            }
          } else if (viewMode === "tree") {
            const eNode = treeNodes[clampedFocusedIndex];
            if (eNode?.kind === "dir") {
              toggleDir(eNode.path);
            } else if (eNode?.kind === "file") {
              onSelectFile(eNode.file.path, eNode.file.repo_name);
            }
          } else {
            const eFile = files[clampedFocusedIndex];
            if (eFile) onSelectFile(eFile.path, eFile.repo_name);
          }
          break;
        }
      }
    },
    [itemCount, clampedFocusedIndex, multiRepoLayout, viewMode, treeNodes, files, toggleRepo, toggleDir, onSelectFile],
  );

  const [pathMenu, setPathMenu] = useState<PathMenuState | null>(null);
  const handleContextMenu = useCallback((e: React.MouseEvent) => {
    const el = (e.target as HTMLElement).closest<HTMLElement>("[data-path]");
    const path = el?.getAttribute("data-path");
    if (!path) return; // not on a file/folder row: let the native menu show
    e.preventDefault();
    setPathMenu({ x: e.clientX, y: e.clientY, path });
  }, []);
  const closePathMenu = useCallback(() => setPathMenu(null), []);

  return (
    <div className="flex flex-col h-full bg-surface-900 overflow-hidden" onContextMenu={handleContextMenu}>
      <CopyPathContextMenu menu={pathMenu} onClose={closePathMenu} />
      {/* Header */}
      <div className="px-3 py-2 border-b border-surface-700/20 shrink-0">
        <div className="flex items-center gap-2 flex-wrap">
          <span className="font-mono text-[11px] uppercase tracking-wider text-text-dim">Changes</span>
          {isMultiRepo ? (
            <span className="font-mono text-[10px] px-1.5 py-px rounded bg-surface-800 text-text-muted">
              {perRepoBases.length} repos
            </span>
          ) : sessionId && repoPath ? (
            <BasePicker
              sessionId={sessionId}
              repoPath={repoPath}
              currentBase={singleBaseBranch}
              hasOverride={Boolean(baseBranchOverride)}
              onChanged={onBaseBranchChanged}
            />
          ) : (
            <span className="font-mono text-[10px] px-1.5 py-px rounded bg-surface-800 text-text-muted">
              vs {singleBaseBranch}
            </span>
          )}
          {files.length > 0 && (
            <>
              <span className="font-mono text-[11px] text-text-muted">
                {files.length} file{files.length !== 1 ? "s" : ""}
              </span>
              <span className="font-mono text-[11px]">
                <span className="text-status-running">+{totalAdditions}</span>{" "}
                <span className="text-status-error">-{totalDeletions}</span>
              </span>
            </>
          )}
          {/* View mode toggle. In multi-repo mode the tree/flat choice
              applies inside each per-repo group; the repo-header row
              itself is always the top-level container regardless. */}
          {files.length > 0 && (
            <button
              onClick={toggleViewMode}
              className="ml-auto shrink-0 min-h-[36px] min-w-[36px] md:min-h-0 md:min-w-0 grid place-items-center p-2 md:p-1 rounded text-text-dim hover:text-text-muted hover:bg-surface-800/50 transition-colors cursor-pointer touch-manipulation"
              title={viewMode === "flat" ? "Switch to tree view" : "Switch to flat list"}
            >
              {viewMode === "flat" ? (
                // Tree icon
                <svg className="w-3.5 h-3.5" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5">
                  <path d="M2 3h12M5 7h9M5 11h9M2 7l1.5 1L2 9M2 11l1.5 1L2 13" />
                </svg>
              ) : (
                // List icon
                <svg className="w-3.5 h-3.5" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5">
                  <path d="M2 3h12M2 7h12M2 11h12" />
                </svg>
              )}
            </button>
          )}
        </div>
        {warning && <p className="text-[11px] text-status-waiting mt-1">{warning}</p>}
      </div>

      {/* File list */}
      <div ref={listRef} className="flex-1 overflow-y-auto" tabIndex={0} onKeyDown={handleKeyDown}>
        {loading && files.length === 0 ? (
          <div className="flex items-center justify-center h-full text-text-dim">
            <span className="text-xs">Loading files...</span>
          </div>
        ) : files.length === 0 && !isMultiRepo ? (
          // Single-repo empty: name the base so a clean tree reads as
          // "checked, nothing to show" rather than a broken diff (#2152).
          // Multi-repo empty falls through to MultiRepoGroups below, which
          // already lists every member with its base and a per-repo note.
          <div className="flex items-center justify-center h-full text-text-dim text-xs">
            No changes vs <span className="font-mono ml-1">{singleBaseBranch}</span>
          </div>
        ) : multiRepoLayout ? (
          <MultiRepoGroups
            groups={multiRepoLayout.groups}
            selectedPath={selectedPath}
            selectedRepoName={selectedRepoName}
            onToggleRepo={toggleRepo}
            onSelectFile={onSelectFile}
            viewMode={viewMode}
            onToggleDir={toggleDir}
            focusedIndex={clampedFocusedIndex}
            onFocusIndex={setFocusedIndex}
            sessionId={sessionId}
            onBaseBranchChanged={onBaseBranchChanged}
          />
        ) : viewMode === "tree" ? (
          <TreeView
            nodes={treeNodes}
            selectedPath={selectedPath}
            selectedRepoName={selectedRepoName}
            onSelectFile={onSelectFile}
            onToggleDir={toggleDir}
            focusedIndex={clampedFocusedIndex}
            onFocusIndex={setFocusedIndex}
          />
        ) : (
          <FlatList
            files={files}
            selectedPath={selectedPath}
            selectedRepoName={selectedRepoName}
            onSelectFile={onSelectFile}
            focusedIndex={clampedFocusedIndex}
            onFocusIndex={setFocusedIndex}
          />
        )}
      </div>
    </div>
  );
}

// Sentinel separating the repo namespace from the dir path inside the
// shared `collapsedDirs` set. NUL is impossible in a real file path
// and avoids collisions with directory names that contain `::`.
const REPO_NS_SEP = "\u0000";

type MultiRepoNavItem =
  | { kind: "repo"; name: string; collapsed: boolean }
  | { kind: "dir"; dirKey: string; collapsed: boolean }
  | { kind: "file"; path: string; repoName?: string };

interface MultiRepoGroupLayout {
  repo: RepoBase;
  name: string;
  repoFiles: RichDiffFile[];
  collapsed: boolean;
  adds: number;
  dels: number;
  ns: string;
  headerIndex: number;
  bodyOffset: number;
  treeNodes: DiffTreeNode[];
}

function MultiRepoGroups({
  groups,
  selectedPath,
  selectedRepoName,
  onToggleRepo,
  onSelectFile,
  viewMode,
  onToggleDir,
  focusedIndex,
  onFocusIndex,
  sessionId,
  onBaseBranchChanged,
}: {
  groups: MultiRepoGroupLayout[];
  selectedPath: string | null;
  selectedRepoName: string | undefined;
  onToggleRepo: (name: string) => void;
  onSelectFile: (path: string, repoName?: string) => void;
  viewMode: "flat" | "tree";
  onToggleDir: (dirPath: string) => void;
  focusedIndex: number;
  onFocusIndex: (i: number) => void;
  sessionId?: string | null;
  onBaseBranchChanged?: () => void;
}) {
  return (
    <>
      {groups.map(({ repo, name, repoFiles, collapsed, adds, dels, ns, headerIndex, bodyOffset, treeNodes }) => {
        const isHeaderFocused = headerIndex === focusedIndex;
        return (
          <div key={name || "_default"} className="border-b border-surface-700/20 last:border-b-0">
            {/* The row is a container rather than one big button so each repo's
                base picker gets its own click target; nesting a button inside a
                button is invalid. See #3329. */}
            <div
              className={`w-full px-3 min-h-[44px] md:min-h-0 py-2.5 md:py-1.5 transition-colors flex items-center gap-1.5 bg-surface-850 hover:bg-surface-800 text-text-secondary ${
                isHeaderFocused ? "outline outline-1 outline-brand-600/60 -outline-offset-1" : ""
              }`}
            >
              <button
                type="button"
                data-index={headerIndex}
                onClick={() => onToggleRepo(name)}
                onMouseEnter={() => onFocusIndex(headerIndex)}
                aria-expanded={!collapsed}
                className="min-w-0 flex-1 text-left cursor-pointer touch-manipulation flex items-center gap-1.5"
              >
                <svg
                  className={`w-3 h-3 shrink-0 text-text-dim transition-transform duration-75 ${
                    collapsed ? "-rotate-90" : ""
                  }`}
                  viewBox="0 0 16 16"
                  fill="currentColor"
                >
                  <path d="M4 6l4 4 4-4" />
                </svg>
                <span className="font-mono text-[13px] md:text-[12px] truncate">{repo.repo_name ?? "(default)"}</span>
              </button>
              {sessionId ? (
                <BasePicker
                  sessionId={sessionId}
                  repoPath={repo.repo_path}
                  repoName={repo.repo_name}
                  currentBase={repo.base_branch}
                  hasOverride={Boolean(repo.base_override)}
                  onChanged={onBaseBranchChanged}
                />
              ) : (
                <span className="font-mono text-xs md:text-[10px] text-text-dim">vs {repo.base_branch}</span>
              )}
              <span className="font-mono text-xs md:text-[11px] text-text-muted">{repoFiles.length}</span>
              <span className="font-mono text-xs md:text-[11px] flex items-center gap-1">
                {adds > 0 && <span className="text-status-running">+{adds}</span>}
                {dels > 0 && <span className="text-status-error">-{dels}</span>}
              </span>
            </div>
            {!collapsed && repoFiles.length === 0 && (
              <div className="px-3 py-2 text-[11px] text-text-dim italic">No changes in this repo.</div>
            )}
            {!collapsed && repoFiles.length > 0 && (
              <RepoBody
                repoName={name}
                ns={ns}
                files={repoFiles}
                treeNodes={treeNodes}
                viewMode={viewMode}
                selectedPath={selectedPath}
                selectedRepoName={selectedRepoName}
                onToggleDir={onToggleDir}
                onSelectFile={onSelectFile}
                indexOffset={bodyOffset}
                focusedIndex={focusedIndex}
                onFocusIndex={onFocusIndex}
              />
            )}
          </div>
        );
      })}
    </>
  );
}

function RepoBody({
  repoName,
  ns,
  files,
  treeNodes,
  viewMode,
  selectedPath,
  selectedRepoName,
  onToggleDir,
  onSelectFile,
  indexOffset,
  focusedIndex,
  onFocusIndex,
}: {
  repoName: string;
  ns: string;
  files: RichDiffFile[];
  treeNodes: DiffTreeNode[];
  viewMode: "flat" | "tree";
  selectedPath: string | null;
  selectedRepoName: string | undefined;
  onToggleDir: (dirPath: string) => void;
  onSelectFile: (path: string, repoName?: string) => void;
  indexOffset: number;
  focusedIndex: number;
  onFocusIndex: (i: number) => void;
}) {
  const localToggle = useCallback((p: string) => onToggleDir(`${ns}${p}`), [onToggleDir, ns]);

  if (viewMode === "tree") {
    return (
      <TreeView
        nodes={treeNodes}
        selectedPath={selectedPath}
        selectedRepoName={selectedRepoName}
        onSelectFile={onSelectFile}
        onToggleDir={localToggle}
        focusedIndex={focusedIndex}
        onFocusIndex={onFocusIndex}
        indexOffset={indexOffset}
        indentOffset={12}
        repoNameForSelect={repoName || undefined}
      />
    );
  }
  return (
    <FlatList
      files={files}
      selectedPath={selectedPath}
      selectedRepoName={selectedRepoName}
      onSelectFile={onSelectFile}
      focusedIndex={focusedIndex}
      onFocusIndex={onFocusIndex}
      indexOffset={indexOffset}
      paddingClass="px-6"
      repoNameForSelect={repoName || undefined}
    />
  );
}

interface BasePickerProps {
  sessionId: string;
  repoPath: string;
  currentBase: string;
  hasOverride: boolean;
  /** Workspace repo this picker sets the base for. Omitted on a single-repo
   *  session, whose only entry is its own checkout. See #3329. */
  repoName?: string;
  onChanged?: () => void;
}

/// Clickable chip + typeahead popover for one repo's diff base.
/// Persists via `PATCH /api/sessions/{id}/diff-base`; the parent
/// triggers a diff refetch on success. See #970, #3329.
function BasePicker({ sessionId, repoPath, currentBase, hasOverride, repoName, onChanged }: BasePickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [branches, setBranches] = useState<BranchInfo[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [highlightIdx, setHighlightIdx] = useState(0);
  const containerRef = useRef<HTMLDivElement>(null);
  const pickerKey = `${sessionId}:${repoPath}:${repoName ?? ""}`;
  const [handledPickerKey, setHandledPickerKey] = useState(pickerKey);
  if (pickerKey !== handledPickerKey) {
    setHandledPickerKey(pickerKey);
    setOpen(false);
    setQuery("");
    setBranches(null);
    setBusy(false);
    setHighlightIdx(0);
  }

  const applyGenRef = useRef(0);
  useEffect(() => {
    const gen = ++applyGenRef.current;
    return () => {
      if (applyGenRef.current === gen) {
        applyGenRef.current += 1;
      }
    };
  }, [sessionId, repoPath, repoName]);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    fetchBranches(repoPath, true).then((rows) => {
      if (!cancelled) setBranches(rows ?? []);
    });
    return () => {
      cancelled = true;
    };
  }, [open, repoPath]);

  // Close the popover on outside click.
  useEffect(() => {
    if (!open) return;
    const onDocPointer = (e: PointerEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener("pointerdown", onDocPointer);
    return () => document.removeEventListener("pointerdown", onDocPointer);
  }, [open]);

  const q = query.trim().toLowerCase();
  const suggestions = (branches ?? []).filter((b) => !q || b.name.toLowerCase().includes(q)).slice(0, 8);

  const apply = async (value: string | null) => {
    const gen = applyGenRef.current;
    setBusy(true);
    const ok = await setSessionDiffBase(sessionId, value, repoName);
    if (applyGenRef.current !== gen) return;
    setBusy(false);
    if (ok) {
      setOpen(false);
      setQuery("");
      onChanged?.();
    }
  };

  return (
    <div ref={containerRef} className="relative">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        aria-label={`Change diff base (current: ${currentBase})`}
        title="Change diff base"
        className={`font-mono text-[10px] px-1.5 py-px rounded cursor-pointer transition-colors ${
          hasOverride
            ? "bg-brand-600/15 text-brand-500 hover:bg-brand-600/25"
            : "bg-surface-800 text-text-muted hover:bg-surface-700"
        }`}
      >
        vs {currentBase}
      </button>
      {open && (
        <div className="absolute left-0 top-full z-20 mt-1 w-64 bg-surface-900 border border-surface-700/60 rounded-lg shadow-lg p-2">
          <input
            type="text"
            autoFocus
            value={query}
            placeholder="Search branches..."
            onChange={(e) => {
              setQuery(e.target.value);
              setHighlightIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown") {
                e.preventDefault();
                if (suggestions.length > 0) {
                  setHighlightIdx((i) => Math.min(i + 1, suggestions.length - 1));
                }
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setHighlightIdx((i) => Math.max(i - 1, 0));
              } else if (e.key === "Enter") {
                e.preventDefault();
                const pick = suggestions[highlightIdx];
                if (pick) void apply(pick.name);
                else if (query.trim()) void apply(query.trim());
              } else if (e.key === "Escape") {
                setOpen(false);
              }
            }}
            disabled={busy}
            className="w-full bg-surface-950 border border-surface-700/60 rounded px-2 py-1.5 text-[16px] md:text-xs font-mono text-text-primary placeholder:text-text-dim focus:border-brand-600 focus:outline-none"
          />
          {hasOverride && (
            <button
              type="button"
              onClick={() => void apply(null)}
              disabled={busy}
              className="mt-1.5 w-full text-left px-2 py-1 rounded text-[11px] text-text-dim hover:bg-surface-800 hover:text-text-secondary cursor-pointer"
            >
              ↺ Reset to auto-detected
            </button>
          )}
          <ul role="listbox" aria-label="Branch suggestions" className="mt-1 max-h-56 overflow-y-auto">
            {suggestions.length === 0 && (
              <li className="px-2 py-1 text-[11px] text-text-dim italic">
                {branches === null ? "Loading branches..." : "No matches."}
              </li>
            )}
            {suggestions.map((b, i) => (
              <li
                key={`${b.name}-${b.remote_only ? "r" : "l"}`}
                role="option"
                aria-selected={i === highlightIdx}
                onMouseEnter={() => setHighlightIdx(i)}
                onMouseDown={(e) => {
                  e.preventDefault();
                  void apply(b.name);
                }}
                className={`flex items-center justify-between gap-2 px-2 min-h-[40px] md:min-h-0 py-2 md:py-1 text-xs font-mono cursor-pointer touch-manipulation rounded ${
                  i === highlightIdx ? "bg-surface-800 text-text-primary" : "text-text-secondary"
                }`}
              >
                <span className="truncate">{b.name}</span>
                <span className="text-[10px] uppercase tracking-wider text-text-dim shrink-0">
                  {b.is_current ? "current" : b.remote_only ? "remote" : "local"}
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}
