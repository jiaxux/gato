import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import {
  Check,
  ChevronDown,
  ChevronRight,
  FileCode2,
  FileText,
  Folder,
  FolderGit2,
  GitBranch,
  Globe,
  Laptop,
  Layers,
  Paperclip,
  Plus,
  Server,
  Shield,
  ShieldAlert,
  Sparkles,
  Terminal,
  Upload,
  X,
  Zap,
} from "lucide-react";
import {
  gatoIpc,
  type AgentInfo,
  type CreateSessionPayload,
  type GatoSession,
  type ProjectAction,
  type SshHostEntry,
  type StagedFileResult,
} from "../../lib/ipc";
import {
  GATO_NEW_SESSION_WITH_FILES_EVENT,
  basenameFromPath,
  buildPtyAttachmentInput,
  consumePendingNewSessionFiles,
  formatFileSize,
  getNativeDragHoverSnapshot,
  inferMimeFromFilename,
  isTauriDesktopRuntime,
  readFileAsBase64Payload,
  setPendingSessionAttachments,
  stagedResultToAttachedItem,
  subscribeNativeDragHover,
  type NewSessionWithFilesDetail,
} from "../../lib/chatAttachments";
import { getToolIconPath, type NewSessionModalProps } from "../../lib/uiTypes";

export type NewSessionModalComponentProps = NewSessionModalProps & {
  /** Optional pre-populated OS file paths to stage into the newly created session. */
  initialFiles?: string[];
};

interface PendingInitialBlobFile {
  id: string;
  name: string;
  size: number;
  mimeType: string;
  dataBase64: string;
  previewUrl?: string;
}

interface FsEntry {
  name: string;
  path: string;
  is_dir: boolean;
  is_git_repo: boolean;
}

interface BranchEntry {
  name: string;
  is_current?: boolean;
  remote_only?: boolean;
}

const FALLBACK_LOCAL_AGENTS: AgentInfo[] = [
  { kind: "claude", name: "Claude", binary: "claude", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: false },
  { kind: "codex", name: "Codex", binary: "codex", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: false },
  { kind: "antigravity", name: "Antigravity", binary: "agy", host_only: true, installed: true, install_hint: "", oneshot_capable: false, acp_capable: false, acp_installed: false },
  { kind: "gemini", name: "Gemini", binary: "gemini", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: false },
  { kind: "opencode", name: "OpenCode", binary: "opencode", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: false },
  { kind: "cursor", name: "Cursor", binary: "cursor-agent", host_only: true, installed: true, install_hint: "", oneshot_capable: false, acp_capable: false, acp_installed: false },
];

const FALLBACK_REMOTE_TOOLS = [
  "claude",
  "codex",
  "antigravity",
  "gemini",
  "opencode",
  "cursor",
  "shell",
];

function parseBrowseEntries(raw: unknown): FsEntry[] {
  if (!raw || typeof raw !== "object") return [];
  const list = Array.isArray(raw)
    ? raw
    : Array.isArray((raw as { entries?: unknown }).entries)
      ? ((raw as { entries: unknown[] }).entries)
      : [];
  const out: FsEntry[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const obj = item as Record<string, unknown>;
    if (typeof obj.path === "string" && typeof obj.name === "string") {
      out.push({
        name: obj.name,
        path: obj.path,
        is_dir: obj.is_dir !== false,
        is_git_repo: Boolean(obj.is_git_repo),
      });
    }
  }
  return out;
}

function parseGitBranches(raw: unknown): BranchEntry[] {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === "object" && Array.isArray((raw as { branches?: unknown }).branches)
      ? ((raw as { branches: unknown[] }).branches)
      : [];
  const out: BranchEntry[] = [];
  for (const item of list) {
    if (typeof item === "string") {
      out.push({ name: item });
    } else if (item && typeof item === "object") {
      const obj = item as Record<string, unknown>;
      if (typeof obj.name === "string") {
        out.push({
          name: obj.name,
          is_current: Boolean(obj.is_current),
          remote_only: Boolean(obj.remote_only),
        });
      }
    }
  }
  return out;
}

function splitPathForAutocomplete(input: string): { dir: string; prefix: string } {
  const trimmed = input.trim();
  if (!trimmed || trimmed === "~") {
    return { dir: "~", prefix: "" };
  }
  if (trimmed.endsWith("/")) {
    return { dir: trimmed.length > 1 ? trimmed.slice(0, -1) : "/", prefix: "" };
  }
  const slashIdx = trimmed.lastIndexOf("/");
  if (slashIdx < 0) {
    return { dir: "~", prefix: trimmed };
  }
  const dir = slashIdx === 0 ? "/" : trimmed.slice(0, slashIdx);
  const prefix = trimmed.slice(slashIdx + 1);
  return { dir, prefix };
}

function slugify(value: string): string {
  return value
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
}

function folderBasename(path: string): string {
  const clean = path.trim().replace(/\/+$/, "");
  const parts = clean.split("/").filter(Boolean);
  return parts[parts.length - 1] || "workspace";
}

function formatToolLabel(tool: string): string {
  const map: Record<string, string> = {
    claude: "Claude",
    codex: "Codex",
    antigravity: "Antigravity",
    gemini: "Gemini",
    opencode: "OpenCode",
    cursor: "Cursor",
    copilot: "Copilot",
    kimi: "Kimi",
    qwen: "Qwen",
    shell: "Shell",
  };
  return map[tool.toLowerCase()] ?? tool;
}

export function NewSessionModal(props: NewSessionModalComponentProps) {
  if (!props.open) return null;
  return <NewSessionModalInner {...props} />;
}

function NewSessionModalInner({
  initialRemote = false,
  initialFiles,
  defaultProfile,
  defaultPath,
  defaultYolo = false,
  profiles,
  agents: propAgents,
  sshHosts: propSshHosts,
  remoteSshTools: propRemoteTools,
  existingGroups,
  onClose,
  onCreated,
  onNotify,
}: NewSessionModalComponentProps) {
  const availableAgents = useMemo(
    () => (propAgents.length > 0 ? propAgents : FALLBACK_LOCAL_AGENTS),
    [propAgents],
  );
  const remoteTools = useMemo(() => {
    const base =
      propRemoteTools.length > 0 ? [...propRemoteTools] : [...FALLBACK_REMOTE_TOOLS];
    if (!base.some((t) => t.toLowerCase() === "shell")) {
      base.push("shell");
    }
    return base;
  }, [propRemoteTools]);

  const defaultTool = useMemo(() => {
    const installed = availableAgents.find((a) => a.installed);
    return installed?.kind ?? availableAgents[0]?.kind ?? "claude";
  }, [availableAgents]);

  const initialCompareSelection = useMemo(() => {
    const preferred = ["claude", "codex", "antigravity"];
    const picked: string[] = [];
    for (const kind of preferred) {
      if (availableAgents.some((a) => a.kind === kind && a.installed)) {
        picked.push(kind);
      }
      if (picked.length === 2) break;
    }
    if (picked.length < 2) {
      for (const agent of availableAgents) {
        if (!picked.includes(agent.kind)) picked.push(agent.kind);
        if (picked.length === 2) break;
      }
    }
    return picked;
  }, [availableAgents]);

  const [mode, setMode] = useState<"local" | "remote">(
    initialRemote ? "remote" : "local",
  );
  const [profile, setProfile] = useState<string>(
    defaultProfile ||
      profiles.find((p) => p.is_default)?.name ||
      profiles[0]?.name ||
      "default",
  );
  const [title, setTitle] = useState("");
  const [group, setGroup] = useState("");

  // Local mode state
  const [path, setPath] = useState(defaultPath || "~");
  const [tool, setTool] = useState(defaultTool);
  const [yolo, setYolo] = useState(Boolean(defaultYolo));
  const [scratch, setScratch] = useState(false);
  const [sandbox, setSandbox] = useState(false);
  const [sandboxImage, setSandboxImage] = useState("");

  // Multi-repo `extra_repo_paths` picker (#10)
  const [extraReposOpen, setExtraReposOpen] = useState(false);
  const [extraRepoInput, setExtraRepoInput] = useState("");
  const [extraRepoPaths, setExtraRepoPaths] = useState<string[]>([]);

  // Repo-Hook preview & trust acknowledgement (#10)
  const [repoHooksOpen, setRepoHooksOpen] = useState(false);
  const [detectedRepoActions, setDetectedRepoActions] = useState<ProjectAction[]>(
    [],
  );
  const [trustHooks, setTrustHooks] = useState(false);

  // Initial file attachments (Upload-First + `gato:new-session-with-files`)
  const [initialFilePaths, setInitialFilePaths] = useState<string[]>(() => {
    const merged = new Set<string>();
    for (const p of initialFiles ?? []) {
      const clean = p.trim();
      if (clean) merged.add(clean);
    }
    for (const p of consumePendingNewSessionFiles()) {
      const clean = p.trim();
      if (clean) merged.add(clean);
    }
    return Array.from(merged);
  });
  const [initialBlobFiles, setInitialBlobFiles] = useState<
    PendingInitialBlobFile[]
  >([]);
  const [modalDropActive, setModalDropActive] = useState(false);
  const modalFileInputRef = useRef<HTMLInputElement>(null);

  const nativeDragHover = useSyncExternalStore(
    subscribeNativeDragHover,
    getNativeDragHoverSnapshot,
    getNativeDragHoverSnapshot,
  );
  const isNativeModalDropActive =
    nativeDragHover.active && nativeDragHover.target === "new-session-modal";

  // Worktree disclosure
  const [worktreeOpen, setWorktreeOpen] = useState(false);
  const [worktreeEnabled, setWorktreeEnabled] = useState(false);
  const [worktreeBranch, setWorktreeBranch] = useState("");
  const [createNewBranch, setCreateNewBranch] = useState(true);
  const [baseBranch, setBaseBranch] = useState("");
  const [branches, setBranches] = useState<BranchEntry[]>([]);

  // Orca "Compare multiple agents" parallel launcher
  const [compareMode, setCompareMode] = useState(false);
  const [compareAgents, setCompareAgents] = useState<string[]>(
    initialCompareSelection,
  );
  const [comparePrompt, setComparePrompt] = useState("");

  // Filesystem autocomplete
  const [fsEntries, setFsEntries] = useState<FsEntry[]>([]);
  const [fsDropdownOpen, setFsDropdownOpen] = useState(false);
  const [fsLoading, setFsLoading] = useState(false);
  const [fsActiveIndex, setFsActiveIndex] = useState(0);

  // Remote SSH state
  const [sshHosts, setSshHosts] = useState<SshHostEntry[]>(propSshHosts);
  const [sshHost, setSshHost] = useState("");
  const [sshUser, setSshUser] = useState("");
  const [sshPort, setSshPort] = useState("");
  const [remotePath, setRemotePath] = useState("~");
  const [remoteTool, setRemoteTool] = useState<string>(
    remoteTools[0] ?? "claude",
  );
  const [sshRemoteTmux, setSshRemoteTmux] = useState(false);
  const [sshDropdownOpen, setSshDropdownOpen] = useState(false);
  const [sshActiveIndex, setSshActiveIndex] = useState(0);

  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pathInputRef = useRef<HTMLInputElement>(null);
  const sshHostInputRef = useRef<HTMLInputElement>(null);
  const fsReqSeq = useRef(0);

  // Sync pre-populated initialFiles prop or live `gato:new-session-with-files` events
  useEffect(() => {
    if (!initialFiles || initialFiles.length === 0) return;
    setInitialFilePaths((prev) => {
      const merged = new Set(prev);
      for (const p of initialFiles) {
        const clean = p.trim();
        if (clean) merged.add(clean);
      }
      return Array.from(merged);
    });
  }, [initialFiles]);

  useEffect(() => {
    const onFilesEvent = (ev: Event) => {
      const detail = (ev as CustomEvent<NewSessionWithFilesDetail>).detail;
      const incoming = detail?.paths ?? [];
      const buffered = consumePendingNewSessionFiles();
      const combined = [...incoming, ...buffered]
        .map((p) => p.trim())
        .filter((p) => p.length > 0);
      if (combined.length === 0) return;
      setInitialFilePaths((prev) => {
        const merged = new Set(prev);
        for (const p of combined) merged.add(p);
        return Array.from(merged);
      });
    };
    window.addEventListener(GATO_NEW_SESSION_WITH_FILES_EVENT, onFilesEvent);
    return () => {
      window.removeEventListener(
        GATO_NEW_SESSION_WITH_FILES_EVENT,
        onFilesEvent,
      );
    };
  }, []);

  // Probe project repo actions/hooks for trust preview (debounced)
  useEffect(() => {
    if (mode !== "local" || scratch) {
      setDetectedRepoActions([]);
      return;
    }
    const trimmed = path.trim();
    if (
      !trimmed ||
      trimmed === "~" ||
      typeof gatoIpc.detectProjectActions !== "function"
    ) {
      setDetectedRepoActions([]);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void gatoIpc
        .detectProjectActions(trimmed)
        .then((actions) => {
          if (!cancelled) {
            setDetectedRepoActions(Array.isArray(actions) ? actions : []);
          }
        })
        .catch(() => {
          if (!cancelled) setDetectedRepoActions([]);
        });
    }, 220);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [mode, scratch, path]);

  const handleAddExtraRepo = useCallback(() => {
    const trimmed = extraRepoInput.trim();
    if (!trimmed) return;
    setExtraRepoPaths((prev) =>
      prev.includes(trimmed) ? prev : [...prev, trimmed],
    );
    setExtraRepoInput("");
  }, [extraRepoInput]);

  const handlePickInitialFiles = useCallback(async () => {
    if (
      isTauriDesktopRuntime() &&
      typeof gatoIpc.pickUploadFiles === "function"
    ) {
      try {
        const picked = await gatoIpc.pickUploadFiles();
        if (Array.isArray(picked) && picked.length > 0) {
          setInitialFilePaths((prev) => {
            const merged = new Set(prev);
            for (const p of picked) {
              const clean = p.trim();
              if (clean) merged.add(clean);
            }
            return Array.from(merged);
          });
        }
        return;
      } catch {
        // Fall through to standard file input
      }
    }
    modalFileInputRef.current?.click();
  }, []);

  const attachModalDomFiles = useCallback(async (files: File[]) => {
    if (files.length === 0) return;
    const nextPaths: string[] = [];
    const nextBlobs: PendingInitialBlobFile[] = [];
    for (const file of files) {
      const withPath = file as File & { path?: string };
      if (typeof withPath.path === "string" && withPath.path.trim()) {
        nextPaths.push(withPath.path.trim());
        continue;
      }
      try {
        const { dataBase64, previewUrl } = await readFileAsBase64Payload(file);
        const name = file.name || "attachment";
        nextBlobs.push({
          id: `init-blob-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
          name,
          size: typeof file.size === "number" ? file.size : 0,
          mimeType: file.type || inferMimeFromFilename(name),
          dataBase64,
          previewUrl: previewUrl || undefined,
        });
      } catch {
        // Ignore unreadable files
      }
    }
    if (nextPaths.length > 0) {
      setInitialFilePaths((prev) => {
        const merged = new Set(prev);
        for (const p of nextPaths) merged.add(p);
        return Array.from(merged);
      });
    }
    if (nextBlobs.length > 0) {
      setInitialBlobFiles((prev) => [...prev, ...nextBlobs]);
    }
  }, []);

  const handleModalDrop = useCallback(
    (e: DragEvent<HTMLDivElement>) => {
      if (!e.dataTransfer?.files?.length) return;
      e.preventDefault();
      e.stopPropagation();
      setModalDropActive(false);
      void attachModalDomFiles(Array.from(e.dataTransfer.files));
    },
    [attachModalDomFiles],
  );

  // Stage all attached initial files into a newly created session and seed them into chat composer
  const stageInitialFilesIntoSession = useCallback(
    async (sessionId: string): Promise<StagedFileResult[]> => {
      const stagedAll: StagedFileResult[] = [];
      if (
        initialFilePaths.length > 0 &&
        typeof gatoIpc.stageLocalFiles === "function"
      ) {
        try {
          const staged = await gatoIpc.stageLocalFiles(
            sessionId,
            initialFilePaths,
          );
          if (Array.isArray(staged)) {
            stagedAll.push(...staged);
          }
        } catch {
          // Non-fatal: session is already created
        }
      }
      if (
        initialBlobFiles.length > 0 &&
        typeof gatoIpc.uploadSessionFile === "function"
      ) {
        for (const blob of initialBlobFiles) {
          try {
            const uploaded = await gatoIpc.uploadSessionFile(
              sessionId,
              blob.name,
              blob.dataBase64,
              blob.mimeType,
            );
            if (uploaded?.path) {
              stagedAll.push(uploaded);
            }
          } catch {
            // Non-fatal
          }
        }
      }
      if (stagedAll.length > 0) {
        setPendingSessionAttachments(
          sessionId,
          stagedAll.map((res) => stagedResultToAttachedItem(res)),
        );
      }
      return stagedAll;
    },
    [initialBlobFiles, initialFilePaths],
  );

  // Sync incoming sshHosts or fetch fresh list if empty.
  useEffect(() => {
    if (propSshHosts.length > 0) {
      setSshHosts(propSshHosts);
      return;
    }
    let cancelled = false;
    void gatoIpc
      .listSshHosts()
      .then((list) => {
        if (!cancelled) setSshHosts(list);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [propSshHosts]);

  // Focus appropriate input whenever mode changes.
  useEffect(() => {
    const frame = window.requestAnimationFrame(() => {
      if (mode === "remote") {
        sshHostInputRef.current?.focus();
      } else if (!scratch) {
        pathInputRef.current?.focus();
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [mode, scratch]);

  // Global Ctrl+R shortcut to toggle Local | Remote (SSH) while modal is open.
  useEffect(() => {
    const onWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      if (
        event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        event.key.toLowerCase() === "r"
      ) {
        event.preventDefault();
        event.stopPropagation();
        setMode((prev) => (prev === "local" ? "remote" : "local"));
        setError(null);
      }
    };
    window.addEventListener("keydown", onWindowKeyDown, true);
    return () => window.removeEventListener("keydown", onWindowKeyDown, true);
  }, []);

  // Debounced filesystem autocomplete for Local path input.
  useEffect(() => {
    if (mode !== "local" || scratch || !fsDropdownOpen) return;
    const { dir, prefix } = splitPathForAutocomplete(path);
    const seq = ++fsReqSeq.current;
    setFsLoading(true);
    const timer = window.setTimeout(() => {
      void gatoIpc
        .browseFilesystem(dir, prefix || undefined)
        .then((raw) => {
          if (seq !== fsReqSeq.current) return;
          const entries = parseBrowseEntries(raw).filter((e) => e.is_dir);
          setFsEntries(entries.slice(0, 12));
          setFsActiveIndex(0);
        })
        .catch(() => {
          if (seq === fsReqSeq.current) setFsEntries([]);
        })
        .finally(() => {
          if (seq === fsReqSeq.current) setFsLoading(false);
        });
    }, 140);
    return () => window.clearTimeout(timer);
  }, [mode, scratch, path, fsDropdownOpen]);

  // Load git branches when worktree or compare mode needs base branch choices.
  useEffect(() => {
    if (mode !== "local" || scratch || (!worktreeOpen && !compareMode)) return;
    const trimmed = path.trim();
    if (!trimmed || trimmed === "~") return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void gatoIpc
        .listGitBranches(trimmed)
        .then((raw) => {
          if (cancelled) return;
          const parsed = parseGitBranches(raw);
          setBranches(parsed);
          if (parsed.length > 0) {
            const current = parsed.find((b) => b.is_current) ?? parsed[0];
            if (current) setBaseBranch((prev) => prev || current.name);
          }
        })
        .catch(() => {
          if (!cancelled) setBranches([]);
        });
    }, 200);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [mode, scratch, path, worktreeOpen, compareMode]);

  const filteredSshHosts = useMemo(() => {
    const q = sshHost.trim().toLowerCase();
    const sorted = [...sshHosts].sort((a, b) => Number(b.recent) - Number(a.recent));
    if (!q) return sorted.slice(0, 12);
    return sorted
      .filter((entry) => {
        const hay = `${entry.alias} ${entry.user ?? ""} ${entry.hostname ?? ""} ${entry.label}`.toLowerCase();
        return hay.includes(q);
      })
      .slice(0, 12);
  }, [sshHosts, sshHost]);

  const pickFsEntry = useCallback((entry: FsEntry) => {
    setPath(entry.path);
    setFsDropdownOpen(false);
    setError(null);
    pathInputRef.current?.focus();
  }, []);

  const pickSshEntry = useCallback((entry: SshHostEntry) => {
    setSshHost(entry.alias);
    if (entry.user) setSshUser(entry.user);
    if (entry.port && entry.port !== 22) setSshPort(String(entry.port));
    setSshDropdownOpen(false);
    setError(null);
  }, []);

  const toggleCompareAgent = (kind: string) => {
    setCompareAgents((prev) =>
      prev.includes(kind) ? prev.filter((k) => k !== kind) : [...prev, kind],
    );
  };

  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (submitting) return;
    setError(null);

    if (mode === "remote") {
      const host = sshHost.trim();
      if (!host) {
        setError("Enter an SSH host or pick one from ~/.ssh/config.");
        sshHostInputRef.current?.focus();
        return;
      }
      const parsedPort = sshPort.trim() ? Number(sshPort.trim()) : undefined;
      if (
        parsedPort !== undefined &&
        (!Number.isInteger(parsedPort) || parsedPort < 1 || parsedPort > 65535)
      ) {
        setError("SSH port must be a valid port number (1–65535).");
        return;
      }

      setSubmitting(true);
      try {
        const isShell = remoteTool.toLowerCase() === "shell";
        const payload: CreateSessionPayload = {
          title: title.trim() || undefined,
          path: remotePath.trim() || "~",
          tool: remoteTool,
          group: group.trim() || undefined,
          profile: profile || undefined,
          yolo_mode: isShell ? false : yolo,
          ssh_host: host,
          ssh_user: sshUser.trim() || undefined,
          ssh_port: parsedPort,
          ssh_remote_tmux: sshRemoteTmux,
        };
        const created = await gatoIpc.createSession(payload);
        onCreated([created]);
        onNotify(`Created SSH session "${created.title}" on ${host}`, "success", created.tool);
        onClose();
      } catch (err) {
        setSubmitting(false);
        setError(
          err instanceof Error ? err.message : "Failed to create SSH session",
        );
      }
      return;
    }

    // Local mode
    const trimmedPath = path.trim();
    if (!scratch && !trimmedPath) {
      setError("Choose a project path or enable Scratch mode.");
      pathInputRef.current?.focus();
      return;
    }

    // Orca Compare Multiple Agents (parallel isolated worktree sessions!)
    if (!scratch && compareMode) {
      if (compareAgents.length < 2) {
        setError("Select at least 2 agents to compare in parallel.");
        return;
      }
      setSubmitting(true);
      const baseName = title.trim() || folderBasename(trimmedPath);
      const runTag = Math.random().toString(36).slice(2, 6);
      const branchStem =
        slugify(worktreeBranch.trim() || title.trim() || "compare") || "compare";
      const promptText = comparePrompt.trim();

      const results = await Promise.allSettled(
        compareAgents.map(async (agentKind) => {
          const agentLabel = formatToolLabel(agentKind);
          const payload: CreateSessionPayload = {
            title: `${baseName} · ${agentLabel}`,
            path: trimmedPath,
            tool: agentKind,
            group: group.trim() || undefined,
            profile: profile || undefined,
            yolo_mode: yolo,
            sandbox: sandbox || undefined,
            sandbox_image:
              sandbox && sandboxImage.trim() ? sandboxImage.trim() : undefined,
            extra_repo_paths:
              extraRepoPaths.length > 0 ? extraRepoPaths : undefined,
            trust_hooks: trustHooks || undefined,
            worktree_enabled: true,
            worktree_branch: `${branchStem}-${slugify(agentKind)}-${runTag}`,
            create_new_branch: true,
            base_branch: baseBranch.trim() || undefined,
          };
          const created = await gatoIpc.createSession(payload);
          const staged = await stageInitialFilesIntoSession(created.id);
          const stagedPaths = staged.map((s) => s.path).filter(Boolean);
          const initialInput = buildPtyAttachmentInput(stagedPaths, promptText);
          if (promptText && initialInput) {
            void gatoIpc
              .sendSessionInput(created.id, initialInput, true)
              .catch(() => {});
          }
          return created;
        }),
      );

      const createdSessions: GatoSession[] = [];
      const errors: string[] = [];
      for (const r of results) {
        if (r.status === "fulfilled") {
          createdSessions.push(r.value);
        } else {
          errors.push(
            r.reason instanceof Error ? r.reason.message : String(r.reason),
          );
        }
      }

      if (createdSessions.length > 0) {
        onCreated(createdSessions);
        const msg =
          errors.length === 0
            ? `Launched ${createdSessions.length} isolated worktree sessions in parallel`
            : `Launched ${createdSessions.length}/${compareAgents.length} sessions (${errors.length} failed)`;
        onNotify(
          msg,
          errors.length === 0 ? "success" : "info",
          createdSessions.length === 1 ? createdSessions[0]?.tool : undefined,
        );
        onClose();
      } else {
        setSubmitting(false);
        setError(errors[0] || "Failed to launch comparison sessions");
      }
      return;
    }

    // Standard Local session
    setSubmitting(true);
    try {
      const payload: CreateSessionPayload = {
        title: title.trim() || undefined,
        path: scratch ? undefined : trimmedPath,
        tool,
        group: group.trim() || undefined,
        profile: profile || undefined,
        yolo_mode: yolo,
        scratch,
        sandbox: !scratch && sandbox ? true : undefined,
        sandbox_image:
          !scratch && sandbox && sandboxImage.trim()
            ? sandboxImage.trim()
            : undefined,
        extra_repo_paths:
          !scratch && extraRepoPaths.length > 0 ? extraRepoPaths : undefined,
        trust_hooks: !scratch && trustHooks ? true : undefined,
        worktree_enabled: !scratch && worktreeEnabled,
        worktree_branch:
          !scratch && worktreeEnabled && worktreeBranch.trim()
            ? worktreeBranch.trim()
            : undefined,
        create_new_branch: !scratch && worktreeEnabled ? createNewBranch : undefined,
        base_branch:
          !scratch && worktreeEnabled && baseBranch.trim()
            ? baseBranch.trim()
            : undefined,
      };
      const created = await gatoIpc.createSession(payload);
      const staged = await stageInitialFilesIntoSession(created.id);
      onCreated([created]);
      onNotify(
        staged.length > 0
          ? `Created session "${created.title}" with ${staged.length} staged ${staged.length === 1 ? "file" : "files"}`
          : `Created session "${created.title}"`,
        "success",
        created.tool,
      );
      onClose();
    } catch (err) {
      setSubmitting(false);
      setError(err instanceof Error ? err.message : "Failed to create session");
    }
  };

  const onDialogKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      if (fsDropdownOpen) {
        setFsDropdownOpen(false);
        return;
      }
      if (sshDropdownOpen) {
        setSshDropdownOpen(false);
        return;
      }
      if (!submitting) onClose();
      return;
    }
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      void handleSubmit();
    }
  };

  const isRemoteShell = remoteTool.toLowerCase() === "shell";

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={() => !submitting && onClose()}
      data-testid="new-session-backdrop"
    >
      <form
        role="dialog"
        aria-modal="true"
        aria-labelledby="new-session-title"
        data-drop-target="new-session-modal"
        onSubmit={(e) => void handleSubmit(e)}
        onKeyDown={onDialogKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[88vh] w-[580px] max-w-[95vw] flex-col overflow-hidden rounded-2xl"
      >
        {/* Header + Local | Remote (SSH) Segmented Toggle */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] px-5 py-3.5">
          <div className="flex items-center gap-2.5">
            <div className="flex h-7 w-7 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
              <Plus className="h-4 w-4" />
            </div>
            <h2
              id="new-session-title"
              className="font-mono text-sm font-semibold text-[var(--gato-text)]"
            >
              New Session
            </h2>
          </div>

          {/* Segmented Local | Remote (SSH) toggle */}
          <div
            role="tablist"
            aria-label="Session location"
            className="inline-flex items-center rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] p-0.5 text-xs"
          >
            <button
              type="button"
              role="tab"
              aria-selected={mode === "local"}
              onClick={() => {
                setMode("local");
                setError(null);
              }}
              className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 font-medium transition-colors cursor-pointer ${
                mode === "local"
                  ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-text)] shadow-sm"
                  : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <Laptop className="h-3.5 w-3.5" />
              <span>Local</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "remote"}
              onClick={() => {
                setMode("remote");
                setError(null);
              }}
              className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 font-medium transition-colors cursor-pointer ${
                mode === "remote"
                  ? "bg-[rgb(var(--gato-accent-rgb)/0.22)] text-[var(--gato-text)] shadow-sm"
                  : "text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
              }`}
            >
              <Globe className="h-3.5 w-3.5" />
              <span>Remote (SSH)</span>
              <kbd className="gato-kbd text-[9px]">⌃R</kbd>
            </button>
          </div>

          <button
            type="button"
            onClick={() => !submitting && onClose()}
            disabled={submitting}
            aria-label="Close"
            className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* Scrollable body */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
          {/* Shared Profile / Title / Group row */}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div>
              <label
                htmlFor="new-session-profile"
                className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
              >
                Profile
              </label>
              <div className="relative">
                <select
                  id="new-session-profile"
                  value={profile}
                  onChange={(e) => setProfile(e.target.value)}
                  disabled={submitting}
                  className="w-full cursor-pointer appearance-none rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] py-2 pr-7 pl-2.5 font-mono text-xs text-[var(--gato-text)] outline-none transition-colors focus:border-[var(--gato-accent)]"
                >
                  {profiles.length === 0 ? (
                    <option
                      value={profile}
                      style={{
                        backgroundColor: "var(--gato-surface)",
                        color: "var(--gato-text)",
                      }}
                    >
                      {profile}
                    </option>
                  ) : (
                    profiles.map((p) => (
                      <option
                        key={p.name}
                        value={p.name}
                        style={{
                          backgroundColor: "var(--gato-surface)",
                          color: "var(--gato-text)",
                        }}
                      >
                        {p.name}
                        {p.is_default ? " (default)" : ""}
                      </option>
                    ))
                  )}
                </select>
                <ChevronDown className="pointer-events-none absolute top-1/2 right-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[var(--gato-dimmed)]" />
              </div>
            </div>

            <div>
              <label
                htmlFor="new-session-title-input"
                className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
              >
                Title
              </label>
              <input
                id="new-session-title-input"
                type="text"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                disabled={submitting}
                placeholder="Auto from folder"
                className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
              />
            </div>

            <div>
              <label
                htmlFor="new-session-group-input"
                className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
              >
                Group
              </label>
              <input
                id="new-session-group-input"
                type="text"
                list="gato-existing-groups"
                value={group}
                onChange={(e) => setGroup(e.target.value)}
                disabled={submitting}
                placeholder="Optional group"
                className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
              />
              <datalist id="gato-existing-groups">
                {existingGroups.map((g) => (
                  <option key={g} value={g} />
                ))}
              </datalist>
            </div>
          </div>

          {mode === "local" ? (
            <>
              {/* Local Path with filesystem autocomplete */}
              {!scratch && (
                <div className="relative">
                  <label
                    htmlFor="new-session-path-input"
                    className="mb-1 flex items-center justify-between font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    <span>Project path</span>
                    <span className="normal-case text-[var(--gato-hint)]">
                      Type to autocomplete folders
                    </span>
                  </label>
                  <input
                    id="new-session-path-input"
                    ref={pathInputRef}
                    type="text"
                    value={path}
                    onFocus={() => setFsDropdownOpen(true)}
                    onBlur={() => {
                      window.setTimeout(() => setFsDropdownOpen(false), 140);
                    }}
                    onChange={(e) => {
                      setPath(e.target.value);
                      setFsDropdownOpen(true);
                      if (error) setError(null);
                    }}
                    onKeyDown={(e) => {
                      if (!fsDropdownOpen || fsEntries.length === 0) return;
                      if (e.key === "ArrowDown") {
                        e.preventDefault();
                        setFsActiveIndex((i) => (i + 1) % fsEntries.length);
                      } else if (e.key === "ArrowUp") {
                        e.preventDefault();
                        setFsActiveIndex(
                          (i) => (i - 1 + fsEntries.length) % fsEntries.length,
                        );
                      } else if (e.key === "Tab") {
                        e.preventDefault();
                        const pick = fsEntries[fsActiveIndex];
                        if (pick) pickFsEntry(pick);
                      }
                    }}
                    disabled={submitting}
                    placeholder="/Users/you/Code/project"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 py-2 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />

                  {fsDropdownOpen && (fsEntries.length > 0 || fsLoading) && (
                    <div className="liquid-glass-menu absolute left-0 right-0 top-full z-20 mt-1 max-h-48 overflow-y-auto rounded-xl p-1">
                      {fsLoading && fsEntries.length === 0 ? (
                        <div className="px-3 py-2 font-mono text-[11px] text-[var(--gato-hint)]">
                          Scanning directories…
                        </div>
                      ) : (
                        fsEntries.map((entry, idx) => (
                          <button
                            key={entry.path}
                            type="button"
                            onMouseDown={(e) => {
                              e.preventDefault();
                              pickFsEntry(entry);
                            }}
                            className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left font-mono text-xs transition-colors cursor-pointer ${
                              idx === fsActiveIndex
                                ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)]"
                                : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                            }`}
                          >
                            {entry.is_git_repo ? (
                              <FolderGit2 className="h-3.5 w-3.5 shrink-0 text-[var(--gato-branch)]" />
                            ) : (
                              <Folder className="h-3.5 w-3.5 shrink-0 text-[var(--gato-hint)]" />
                            )}
                            <span className="min-w-0 flex-1 truncate">
                              {entry.path}
                            </span>
                            {entry.is_git_repo && (
                              <span className="shrink-0 rounded-md bg-[rgb(var(--gato-accent-rgb)/0.16)] px-1.5 py-0.5 text-[9px] text-[var(--gato-branch)]">
                                git
                              </span>
                            )}
                          </button>
                        ))
                      )}
                    </div>
                  )}
                </div>
              )}

              {/* Orca "Compare multiple agents" banner toggle */}
              {!scratch && (
                <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-2.5">
                  <div className="flex min-w-0 items-center gap-2.5">
                    <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]">
                      <Layers className="h-3.5 w-3.5" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-xs font-medium text-[var(--gato-text)]">
                        Compare multiple agents
                      </div>
                      <div className="truncate text-[11px] text-[var(--gato-dimmed)]">
                        Launch 2–3 agents side-by-side in isolated git worktrees
                      </div>
                    </div>
                  </div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={compareMode}
                    onClick={() => setCompareMode((v) => !v)}
                    disabled={submitting}
                    className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors cursor-pointer ${
                      compareMode
                        ? "bg-[var(--gato-accent)]"
                        : "bg-[rgb(var(--gato-border-rgb)/0.45)]"
                    }`}
                  >
                    <span
                      className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                        compareMode ? "translate-x-4.5" : "translate-x-1"
                      }`}
                    />
                  </button>
                </div>
              )}

              {/* Tool selector (single vs multi-agent compare) */}
              <div>
                <div className="mb-1.5 flex items-center justify-between">
                  <span className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]">
                    {compareMode && !scratch
                      ? `Select agents to compare (${compareAgents.length} selected)`
                      : "Agent tool"}
                  </span>
                </div>
                <div className="grid grid-cols-2 gap-1.5 sm:grid-cols-3">
                  {availableAgents.map((agent) => {
                    const selected =
                      compareMode && !scratch
                        ? compareAgents.includes(agent.kind)
                        : tool === agent.kind;
                    const iconPath = getToolIconPath(agent.kind);
                    return (
                      <button
                        key={agent.kind}
                        type="button"
                        onClick={() => {
                          if (compareMode && !scratch) {
                            toggleCompareAgent(agent.kind);
                          } else {
                            setTool(agent.kind);
                          }
                        }}
                        disabled={submitting}
                        className={`flex items-center gap-2 rounded-xl border px-2.5 py-2 text-left text-xs transition-all cursor-pointer ${
                          selected
                            ? "border-[rgb(var(--gato-accent-rgb)/0.6)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.35)]"
                            : "border-[var(--glass-edge)] bg-[var(--gato-bg)] text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                        } ${!agent.installed ? "opacity-60" : ""}`}
                      >
                        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-[6px] border border-[var(--glass-edge)] bg-[var(--glass-icon-well)]">
                          {iconPath ? (
                            <img
                              src={iconPath}
                              alt=""
                              className="h-3.5 w-3.5 shrink-0 rounded-[3px] object-contain"
                            />
                          ) : (
                            <span className="font-mono text-[10px] font-bold">
                              {agent.name.slice(0, 1).toUpperCase()}
                            </span>
                          )}
                        </span>
                        <span className="min-w-0 flex-1 truncate font-medium">
                          {agent.name}
                        </span>
                        {compareMode && !scratch ? (
                          <span
                            className={`flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                              selected
                                ? "border-[var(--gato-accent)] bg-[var(--gato-accent)] text-[var(--gato-bg)]"
                                : "border-[var(--glass-edge)]"
                            }`}
                          >
                            {selected && <Check className="h-3 w-3" />}
                          </span>
                        ) : (
                          !agent.installed && (
                            <span className="font-mono text-[9px] text-[var(--gato-hint)]">
                              n/a
                            </span>
                          )
                        )}
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Optional initial prompt for Compare Multiple Agents */}
              {compareMode && !scratch && (
                <div>
                  <label
                    htmlFor="new-session-compare-prompt"
                    className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    Initial prompt (optional — sent to each worktree agent)
                  </label>
                  <textarea
                    id="new-session-compare-prompt"
                    value={comparePrompt}
                    onChange={(e) => setComparePrompt(e.target.value)}
                    rows={2}
                    disabled={submitting}
                    placeholder="e.g. Implement dark mode toggle and add unit tests…"
                    className="w-full resize-y rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 py-2 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>
              )}

              {/* Quick Toggles: YOLO, Scratch & Sandbox (tactile pill switches) */}
              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  role="switch"
                  aria-checked={yolo}
                  disabled={submitting}
                  onClick={() => setYolo((v) => !v)}
                  className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-all cursor-pointer disabled:opacity-50 ${
                    yolo
                      ? "border-[rgb(var(--gato-waiting-rgb)/0.55)] bg-[rgb(var(--gato-waiting-rgb)/0.16)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-waiting-rgb)/0.28)]"
                      : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <Zap
                    className={`h-3.5 w-3.5 ${
                      yolo ? "text-[var(--gato-waiting)]" : "text-[var(--gato-hint)]"
                    }`}
                  />
                  <span>YOLO mode</span>
                  {yolo && <Check className="h-3 w-3 text-[var(--gato-waiting)]" />}
                </button>

                <button
                  type="button"
                  role="switch"
                  aria-checked={scratch}
                  disabled={submitting}
                  onClick={() => {
                    setScratch((prev) => {
                      const next = !prev;
                      if (next) {
                        setCompareMode(false);
                        setWorktreeEnabled(false);
                        setSandbox(false);
                      }
                      return next;
                    });
                  }}
                  className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-all cursor-pointer disabled:opacity-50 ${
                    scratch
                      ? "border-[rgb(var(--gato-accent-rgb)/0.55)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.28)]"
                      : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <Sparkles
                    className={`h-3.5 w-3.5 ${
                      scratch ? "text-[var(--gato-accent)]" : "text-[var(--gato-hint)]"
                    }`}
                  />
                  <span>Scratch workspace</span>
                  {scratch && <Check className="h-3 w-3 text-[var(--gato-accent)]" />}
                </button>

                {!scratch && (
                  <button
                    type="button"
                    role="switch"
                    aria-checked={sandbox}
                    data-testid="new-session-sandbox-toggle"
                    disabled={submitting}
                    onClick={() => setSandbox((v) => !v)}
                    className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-all cursor-pointer disabled:opacity-50 ${
                      sandbox
                        ? "border-[rgb(var(--gato-accent-rgb)/0.55)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.28)]"
                        : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    <Shield
                      className={`h-3.5 w-3.5 ${
                        sandbox
                          ? "text-[var(--gato-sandbox)]"
                          : "text-[var(--gato-hint)]"
                      }`}
                    />
                    <span>Sandbox</span>
                    {sandbox && (
                      <Check className="h-3 w-3 text-[var(--gato-sandbox)]" />
                    )}
                  </button>
                )}
              </div>

              {/* Optional Sandbox container image input */}
              {!scratch && sandbox && (
                <div>
                  <label
                    htmlFor="new-session-sandbox-image"
                    className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    Sandbox container image (optional)
                  </label>
                  <input
                    id="new-session-sandbox-image"
                    type="text"
                    value={sandboxImage}
                    onChange={(e) => setSandboxImage(e.target.value)}
                    disabled={submitting}
                    placeholder="Default configured sandbox image"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>
              )}

              {/* Initial Files Dropzone & Picker (Upload-First + `gato:new-session-with-files`) */}
              <div
                data-testid="new-session-files-dropzone"
                onDragEnter={(e) => {
                  if (!e.dataTransfer?.types?.includes("Files")) return;
                  e.preventDefault();
                  setModalDropActive(true);
                }}
                onDragOver={(e) => {
                  if (!e.dataTransfer?.types?.includes("Files")) return;
                  e.preventDefault();
                  e.dataTransfer.dropEffect = "copy";
                }}
                onDragLeave={(e) => {
                  e.preventDefault();
                  setModalDropActive(false);
                }}
                onDrop={handleModalDrop}
                className={`rounded-xl border border-dashed px-3.5 py-2.5 transition-colors ${
                  modalDropActive || isNativeModalDropActive
                    ? "border-[var(--gato-accent)] bg-[rgb(var(--gato-accent-rgb)/0.14)]"
                    : "border-[var(--glass-edge)] bg-[var(--gato-surface)]"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <div className="flex min-w-0 items-center gap-2 text-xs">
                    <Upload className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
                    <span className="font-medium text-[var(--gato-text)]">
                      Initial files
                    </span>
                    <span className="truncate text-[11px] text-[var(--gato-dimmed)]">
                      Staged into session automatically
                    </span>
                  </div>
                  <button
                    type="button"
                    data-testid="new-session-pick-files-btn"
                    disabled={submitting}
                    onClick={() => void handlePickInitialFiles()}
                    className="liquid-glass-pill inline-flex shrink-0 items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
                  >
                    <Paperclip className="h-3 w-3 text-[var(--gato-accent)]" />
                    <span>Add files</span>
                  </button>
                  <input
                    ref={modalFileInputRef}
                    data-testid="new-session-files-input"
                    type="file"
                    multiple
                    onChange={(e) => {
                      const files = Array.from(e.target.files ?? []);
                      e.target.value = "";
                      void attachModalDomFiles(files);
                    }}
                    className="hidden"
                    aria-hidden="true"
                    tabIndex={-1}
                  />
                </div>

                {(initialFilePaths.length > 0 || initialBlobFiles.length > 0) && (
                  <div className="mt-2 flex flex-wrap items-center gap-1.5">
                    {initialFilePaths.map((fp) => (
                      <span
                        key={fp}
                        data-testid="new-session-initial-file-chip"
                        title={fp}
                        className="inline-flex max-w-[230px] items-center gap-1.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-0.5 font-mono text-[10.5px] text-[var(--gato-text)]"
                      >
                        <FileText className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
                        <span className="truncate">{basenameFromPath(fp)}</span>
                        <button
                          type="button"
                          aria-label={`Remove ${basenameFromPath(fp)}`}
                          onClick={() =>
                            setInitialFilePaths((prev) =>
                              prev.filter((item) => item !== fp),
                            )
                          }
                          className="shrink-0 rounded-full p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                    {initialBlobFiles.map((bf) => (
                      <span
                        key={bf.id}
                        data-testid="new-session-initial-file-chip"
                        title={bf.name}
                        className="inline-flex max-w-[230px] items-center gap-1.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-0.5 font-mono text-[10.5px] text-[var(--gato-text)]"
                      >
                        <FileCode2 className="h-3 w-3 shrink-0 text-[var(--gato-accent)]" />
                        <span className="truncate">{bf.name}</span>
                        {bf.size > 0 && (
                          <span className="shrink-0 text-[9.5px] text-[var(--gato-hint)]">
                            {formatFileSize(bf.size)}
                          </span>
                        )}
                        <button
                          type="button"
                          aria-label={`Remove ${bf.name}`}
                          onClick={() =>
                            setInitialBlobFiles((prev) =>
                              prev.filter((item) => item.id !== bf.id),
                            )
                          }
                          className="shrink-0 rounded-full p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </span>
                    ))}
                  </div>
                )}
              </div>

              {/* Worktree + Branch disclosure */}
              {!scratch && (
                <div className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                  <button
                    type="button"
                    onClick={() => setWorktreeOpen((v) => !v)}
                    className="flex w-full items-center justify-between px-3.5 py-2.5 text-left text-xs font-medium text-[var(--gato-text)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      {worktreeOpen ? (
                        <ChevronDown className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      ) : (
                        <ChevronRight className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      )}
                      <GitBranch className="h-3.5 w-3.5 text-[var(--gato-branch)]" />
                      <span>Worktree &amp; Branch</span>
                    </span>
                    <span className="font-mono text-[10px] text-[var(--gato-dimmed)]">
                      {compareMode
                        ? "auto isolated per agent"
                        : worktreeEnabled
                          ? worktreeBranch || "enabled"
                          : "off"}
                    </span>
                  </button>

                  {worktreeOpen && (
                    <div className="space-y-3 border-t border-[var(--glass-edge)] px-3.5 py-3">
                      {!compareMode && (
                        <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-[var(--gato-text)]">
                          <input
                            type="checkbox"
                            checked={worktreeEnabled}
                            onChange={(e) => setWorktreeEnabled(e.target.checked)}
                            disabled={submitting}
                            className="h-3.5 w-3.5 accent-[var(--gato-branch)] cursor-pointer"
                          />
                          <span>Create isolated git worktree</span>
                        </label>
                      )}

                      {(compareMode || worktreeEnabled) && (
                        <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                          <div>
                            <label
                              htmlFor="new-session-branch"
                              className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                            >
                              {compareMode ? "Branch prefix" : "Branch name"}
                            </label>
                            <input
                              id="new-session-branch"
                              type="text"
                              value={worktreeBranch}
                              onChange={(e) => setWorktreeBranch(e.target.value)}
                              disabled={submitting}
                              placeholder={
                                compareMode ? "feat/compare" : "feat/my-branch"
                              }
                              className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                            />
                          </div>

                          <div>
                            <label
                              htmlFor="new-session-base-branch"
                              className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                            >
                              Base branch
                            </label>
                            <input
                              id="new-session-base-branch"
                              type="text"
                              list="gato-git-branches"
                              value={baseBranch}
                              onChange={(e) => setBaseBranch(e.target.value)}
                              disabled={submitting}
                              placeholder="main"
                              className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                            />
                            <datalist id="gato-git-branches">
                              {branches.map((b) => (
                                <option key={b.name} value={b.name} />
                              ))}
                            </datalist>
                          </div>

                          {!compareMode && (
                            <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-[var(--gato-dimmed)] sm:col-span-2">
                              <input
                                type="checkbox"
                                checked={createNewBranch}
                                onChange={(e) =>
                                  setCreateNewBranch(e.target.checked)
                                }
                                disabled={submitting}
                                className="h-3.5 w-3.5 accent-[var(--gato-branch)] cursor-pointer"
                              />
                              <span>Create new branch from base</span>
                            </label>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              )}

              {/* Multi-Repo `extra_repo_paths` Picker (#10) */}
              {!scratch && (
                <div
                  data-testid="new-session-extra-repos-section"
                  className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]"
                >
                  <button
                    type="button"
                    onClick={() => setExtraReposOpen((v) => !v)}
                    className="flex w-full items-center justify-between px-3.5 py-2.5 text-left text-xs font-medium text-[var(--gato-text)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      {extraReposOpen ? (
                        <ChevronDown className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      ) : (
                        <ChevronRight className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      )}
                      <FolderGit2 className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                      <span>Multi-Repo Workspace</span>
                    </span>
                    <span className="font-mono text-[10px] text-[var(--gato-dimmed)]">
                      {extraRepoPaths.length > 0
                        ? `+${extraRepoPaths.length} ${extraRepoPaths.length === 1 ? "repo" : "repos"}`
                        : "single repo"}
                    </span>
                  </button>

                  {extraReposOpen && (
                    <div className="space-y-2.5 border-t border-[var(--glass-edge)] px-3.5 py-3">
                      <div className="flex items-center gap-1.5">
                        <input
                          type="text"
                          aria-label="Additional repository path"
                          data-testid="new-session-extra-repo-input"
                          value={extraRepoInput}
                          onChange={(e) => setExtraRepoInput(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              handleAddExtraRepo();
                            }
                          }}
                          disabled={submitting}
                          placeholder="/Users/you/Code/shared-lib"
                          className="min-w-0 flex-1 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-1.5 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                        />
                        <button
                          type="button"
                          data-testid="new-session-add-extra-repo-btn"
                          disabled={submitting || !extraRepoInput.trim()}
                          onClick={handleAddExtraRepo}
                          className="liquid-glass-pill inline-flex shrink-0 items-center gap-1 rounded-xl px-2.5 py-1.5 text-xs font-medium text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
                        >
                          <Plus className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                          <span>Add</span>
                        </button>
                      </div>
                      {extraRepoPaths.length > 0 && (
                        <div className="flex flex-wrap items-center gap-1.5">
                          {extraRepoPaths.map((repo) => (
                            <span
                              key={repo}
                              data-testid="new-session-extra-repo-chip"
                              title={repo}
                              className="inline-flex max-w-full items-center gap-1.5 rounded-full border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-0.5 font-mono text-[10.5px] text-[var(--gato-text)]"
                            >
                              <FolderGit2 className="h-3 w-3 shrink-0 text-[var(--gato-branch)]" />
                              <span className="truncate">{repo}</span>
                              <button
                                type="button"
                                aria-label={`Remove repo ${repo}`}
                                onClick={() =>
                                  setExtraRepoPaths((prev) =>
                                    prev.filter((r) => r !== repo),
                                  )
                                }
                                className="shrink-0 rounded-full p-0.5 text-[var(--gato-hint)] hover:text-[var(--gato-text)] cursor-pointer"
                              >
                                <X className="h-3 w-3" />
                              </button>
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              )}

              {/* Repo-Hook Preview & Trust Acknowledgement (#10) */}
              {!scratch && (
                <div
                  data-testid="new-session-repo-hooks"
                  className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]"
                >
                  <button
                    type="button"
                    onClick={() => setRepoHooksOpen((v) => !v)}
                    className="flex w-full items-center justify-between px-3.5 py-2.5 text-left text-xs font-medium text-[var(--gato-text)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2">
                      {repoHooksOpen ? (
                        <ChevronDown className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      ) : (
                        <ChevronRight className="h-3.5 w-3.5 text-[var(--gato-dimmed)]" />
                      )}
                      <ShieldAlert className="h-3.5 w-3.5 text-[var(--gato-waiting)]" />
                      <span>Repository Hooks &amp; Trust</span>
                    </span>
                    <span className="font-mono text-[10px] text-[var(--gato-dimmed)]">
                      {trustHooks
                        ? "trusted"
                        : detectedRepoActions.length > 0
                          ? `${detectedRepoActions.length} detected`
                          : "preview"}
                    </span>
                  </button>

                  {(repoHooksOpen || detectedRepoActions.length > 0) && (
                    <div className="space-y-2.5 border-t border-[var(--glass-edge)] px-3.5 py-3">
                      {detectedRepoActions.length > 0 ? (
                        <div className="space-y-1">
                          <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                            Detected repository actions / hooks
                          </div>
                          <div className="max-h-28 space-y-1 overflow-y-auto rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-bg)] p-2">
                            {detectedRepoActions.slice(0, 6).map((act) => (
                              <div
                                key={act.id}
                                className="flex items-center justify-between gap-2 font-mono text-[10.5px]"
                              >
                                <span className="truncate text-[var(--gato-text)]">
                                  {act.label}:{" "}
                                  <span className="text-[var(--gato-dimmed)]">
                                    {act.command}
                                  </span>
                                </span>
                                <span className="shrink-0 rounded bg-[var(--gato-surface)] px-1.5 py-0.5 text-[9px] text-[var(--gato-hint)]">
                                  {act.source}
                                </span>
                              </div>
                            ))}
                          </div>
                        </div>
                      ) : (
                        <p className="text-[11px] text-[var(--gato-dimmed)]">
                          Repository configs (<code>.agent-of-empires/config.toml</code>,{" "}
                          <code>orca.yaml</code>) may define setup hooks when starting a worktree.
                        </p>
                      )}

                      <label className="inline-flex cursor-pointer items-start gap-2 text-xs text-[var(--gato-text)]">
                        <input
                          type="checkbox"
                          data-testid="new-session-trust-hooks-checkbox"
                          checked={trustHooks}
                          onChange={(e) => setTrustHooks(e.target.checked)}
                          disabled={submitting}
                          className="mt-0.5 h-3.5 w-3.5 accent-[var(--gato-waiting)] cursor-pointer"
                        />
                        <span>
                          Trust and run repository hooks on session start
                        </span>
                      </label>
                    </div>
                  )}
                </div>
              )}
            </>
          ) : (
            /* Remote (SSH) Mode */
            <>
              {/* SSH Host with instant autocomplete */}
              <div className="relative">
                <label
                  htmlFor="new-session-ssh-host"
                  className="mb-1 flex items-center justify-between font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                >
                  <span>SSH Host</span>
                  <span className="normal-case text-[var(--gato-hint)]">
                    ~/.ssh/config + recent hosts
                  </span>
                </label>
                <div className="relative">
                  <Server className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--gato-hint)]" />
                  <input
                    id="new-session-ssh-host"
                    ref={sshHostInputRef}
                    type="text"
                    value={sshHost}
                    onFocus={() => setSshDropdownOpen(true)}
                    onBlur={() => {
                      window.setTimeout(() => setSshDropdownOpen(false), 140);
                    }}
                    onChange={(e) => {
                      setSshHost(e.target.value);
                      setSshDropdownOpen(true);
                      setSshActiveIndex(0);
                      if (error) setError(null);
                    }}
                    onKeyDown={(e) => {
                      if (!sshDropdownOpen || filteredSshHosts.length === 0) return;
                      if (e.key === "ArrowDown") {
                        e.preventDefault();
                        setSshActiveIndex(
                          (i) => (i + 1) % filteredSshHosts.length,
                        );
                      } else if (e.key === "ArrowUp") {
                        e.preventDefault();
                        setSshActiveIndex(
                          (i) =>
                            (i - 1 + filteredSshHosts.length) %
                            filteredSshHosts.length,
                        );
                      } else if (e.key === "Enter" || e.key === "Tab") {
                        const entry = filteredSshHosts[sshActiveIndex];
                        if (entry) {
                          e.preventDefault();
                          pickSshEntry(entry);
                        }
                      }
                    }}
                    disabled={submitting}
                    placeholder="gpu-box or user@host"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] py-2 pl-9 pr-3 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>

                {sshDropdownOpen && filteredSshHosts.length > 0 && (
                  <div className="liquid-glass-menu absolute left-0 right-0 top-full z-20 mt-1 max-h-52 overflow-y-auto rounded-xl p-1">
                    {filteredSshHosts.map((entry, idx) => {
                      const detail =
                        entry.hostname || entry.user
                          ? `${entry.user ? `${entry.user}@` : ""}${entry.hostname ?? entry.alias}${entry.port && entry.port !== 22 ? `:${entry.port}` : ""}`
                          : entry.label;
                      return (
                        <button
                          key={`${entry.alias}-${idx}`}
                          type="button"
                          onMouseDown={(e) => {
                            e.preventDefault();
                            pickSshEntry(entry);
                          }}
                          className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                            idx === sshActiveIndex
                              ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)]"
                              : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                          }`}
                        >
                          <Server className="h-3.5 w-3.5 shrink-0 text-[var(--gato-accent)]" />
                          <span className="font-mono font-medium text-[var(--gato-text)]">
                            {entry.alias}
                          </span>
                          {detail && detail !== entry.alias && (
                            <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-[var(--gato-hint)]">
                              {detail}
                            </span>
                          )}
                          {entry.recent && (
                            <span className="ml-auto shrink-0 rounded-full bg-[rgb(var(--gato-waiting-rgb)/0.18)] px-1.5 py-0.5 font-mono text-[9px] font-semibold uppercase text-[var(--gato-waiting)]">
                              recent
                            </span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Remote Path + optional User/Port overrides */}
              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-4">
                <div className="sm:col-span-2">
                  <label
                    htmlFor="new-session-remote-path"
                    className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    Remote path
                  </label>
                  <input
                    id="new-session-remote-path"
                    type="text"
                    value={remotePath}
                    onChange={(e) => setRemotePath(e.target.value)}
                    disabled={submitting}
                    placeholder="~"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>
                <div>
                  <label
                    htmlFor="new-session-ssh-user"
                    className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    User
                  </label>
                  <input
                    id="new-session-ssh-user"
                    type="text"
                    value={sshUser}
                    onChange={(e) => setSshUser(e.target.value)}
                    disabled={submitting}
                    placeholder="config"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>
                <div>
                  <label
                    htmlFor="new-session-ssh-port"
                    className="mb-1 block font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]"
                  >
                    Port
                  </label>
                  <input
                    id="new-session-ssh-port"
                    type="text"
                    inputMode="numeric"
                    value={sshPort}
                    onChange={(e) => setSshPort(e.target.value)}
                    disabled={submitting}
                    placeholder="22"
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-2.5 py-2 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
                  />
                </div>
              </div>

              {/* Remote SSH tool picker (including shell) */}
              <div>
                <div className="mb-1.5 font-mono text-[10px] uppercase tracking-wider text-[var(--gato-dimmed)]">
                  Remote tool
                </div>
                <div className="grid grid-cols-2 gap-1.5 sm:grid-cols-3">
                  {remoteTools.map((t) => {
                    const selected = remoteTool === t;
                    const iconPath = getToolIconPath(t);
                    const isShell = t.toLowerCase() === "shell";
                    return (
                      <button
                        key={t}
                        type="button"
                        onClick={() => setRemoteTool(t)}
                        disabled={submitting}
                        className={`flex items-center gap-2 rounded-xl border px-2.5 py-2 text-left text-xs transition-all cursor-pointer ${
                          selected
                            ? "border-[rgb(var(--gato-accent-rgb)/0.6)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.35)]"
                            : "border-[var(--glass-edge)] bg-[var(--gato-bg)] text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                        }`}
                      >
                        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-[6px] border border-[var(--glass-edge)] bg-[var(--glass-icon-well)]">
                          {isShell ? (
                            <Terminal className="h-3.5 w-3.5 shrink-0 text-[var(--gato-terminal-active)]" />
                          ) : iconPath ? (
                            <img
                              src={iconPath}
                              alt=""
                              className="h-3.5 w-3.5 shrink-0 rounded-[3px] object-contain"
                            />
                          ) : (
                            <span className="font-mono text-[10px] font-bold">
                              {t.slice(0, 1).toUpperCase()}
                            </span>
                          )}
                        </span>
                        <span className="truncate font-medium">
                          {formatToolLabel(t)}
                        </span>
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Remote Toggles: YOLO (hidden for shell) + Opt-in Remote tmux */}
              <div className="flex flex-wrap items-center gap-2">
                {!isRemoteShell && (
                  <button
                    type="button"
                    role="switch"
                    aria-checked={yolo}
                    disabled={submitting}
                    onClick={() => setYolo((v) => !v)}
                    className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-all cursor-pointer disabled:opacity-50 ${
                      yolo
                        ? "border-[rgb(var(--gato-waiting-rgb)/0.55)] bg-[rgb(var(--gato-waiting-rgb)/0.16)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-waiting-rgb)/0.28)]"
                        : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                    }`}
                  >
                    <Zap
                      className={`h-3.5 w-3.5 ${
                        yolo ? "text-[var(--gato-waiting)]" : "text-[var(--gato-hint)]"
                      }`}
                    />
                    <span>YOLO mode</span>
                    {yolo && <Check className="h-3 w-3 text-[var(--gato-waiting)]" />}
                  </button>
                )}

                <button
                  type="button"
                  role="switch"
                  aria-checked={sshRemoteTmux}
                  disabled={submitting}
                  onClick={() => setSshRemoteTmux((v) => !v)}
                  className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-all cursor-pointer disabled:opacity-50 ${
                    sshRemoteTmux
                      ? "border-[rgb(var(--gato-accent-rgb)/0.55)] bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.28)]"
                      : "liquid-glass-pill text-[var(--gato-dimmed)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <Terminal
                    className={`h-3.5 w-3.5 ${
                      sshRemoteTmux
                        ? "text-[var(--gato-terminal-active)]"
                        : "text-[var(--gato-hint)]"
                    }`}
                  />
                  <span>Remote tmux</span>
                  {sshRemoteTmux && (
                    <Check className="h-3 w-3 text-[var(--gato-accent)]" />
                  )}
                </button>
              </div>
            </>
          )}

          {error && (
            <p
              role="alert"
              className="rounded-xl border border-[rgb(var(--gato-error-rgb)/0.35)] bg-[rgb(var(--gato-error-rgb)/0.12)] px-3 py-2 text-xs text-[var(--gato-error)]"
            >
              {error}
            </p>
          )}
        </div>

        {/* Footer */}
        <footer className="flex shrink-0 items-center justify-between gap-2 border-t border-[var(--glass-edge)] bg-[var(--gato-surface)] px-5 py-3">
          <span className="inline-flex items-center gap-1.5 font-mono text-[10px] text-[var(--gato-hint)]">
            <kbd className="gato-kbd">⌃R</kbd>
            <span>Local/SSH</span>
            <span className="opacity-50">·</span>
            <kbd className="gato-kbd">⌘↵</kbd>
            <span>create</span>
            <span className="opacity-50">·</span>
            <kbd className="gato-kbd">Esc</kbd>
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => !submitting && onClose()}
              disabled={submitting}
              className="liquid-glass-pill rounded-xl px-3.5 py-1.5 text-xs text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={submitting}
              className="inline-flex items-center gap-1.5 rounded-xl bg-[var(--gato-accent)] px-4 py-1.5 text-xs font-semibold text-[var(--gato-bg)] shadow-sm transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-40"
            >
              <Plus className="h-3.5 w-3.5" />
              <span>
                {submitting
                  ? "Creating…"
                  : mode === "local" && !scratch && compareMode
                    ? `Launch ${compareAgents.length} Agents`
                    : mode === "remote"
                      ? "Connect SSH"
                      : "Create Session"}
              </span>
            </button>
          </div>
        </footer>
      </form>
    </div>
  );
}

export default NewSessionModal;
