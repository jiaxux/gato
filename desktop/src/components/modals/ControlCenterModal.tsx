import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  AlertTriangle,
  BookOpen,
  CheckCircle2,
  Coffee,
  Cpu,
  Play,
  Plug,
  Puzzle,
  RefreshCw,
  Search,
  Settings,
  ShieldAlert,
  Sliders,
  Type,
  Volume2,
  X,
} from "lucide-react";
import {
  hubIpc,
  saveSelectedNotificationSound,
  type CaffeinateStatus,
  type FleetStatusReport,
  type McpConflictEntry,
  type McpServerEntry,
  type McpServersResponse,
  type PluginEntry,
  type PluginsResponse,
  type SettingsFieldDescriptor,
  type SkillEntry,
  type SkillsResponse,
} from "../../lib/ipcHub";
import type { NotifyFn } from "../../lib/uiTypes";

export type ControlCenterTab =
  | "settings"
  | "mcp"
  | "skills"
  | "plugins"
  | "fleet";

export interface ControlCenterModalProps {
  open: boolean;
  initialTab?: ControlCenterTab;
  isMac?: boolean;
  caffeinateStatus?: CaffeinateStatus;
  onToggleCaffeinate?: () => void;
  selectedSound?: string;
  onSelectedSoundChange?: (sound: string) => void;
  onOpenFontSettings?: () => void;
  onNotify?: NotifyFn;
  onClose: () => void;
}

const TABS: ReadonlyArray<{
  id: ControlCenterTab;
  label: string;
  description: string;
}> = [
  { id: "settings", label: "Settings", description: "Daemon config & notification sounds" },
  { id: "mcp", label: "MCP Servers", description: "Effective servers, provenance & drift" },
  { id: "skills", label: "Skills", description: "Discovered agent skill libraries" },
  { id: "plugins", label: "Plugins", description: "Installed extensions & capabilities" },
  { id: "fleet", label: "Fleet Ops", description: "Conflict radar, budget & campaigns" },
];

const FALLBACK_SOUNDS = ["none", "Glass", "Ping", "Pop", "Hero", "Submarine"];

function formatErr(err: unknown): string {
  if (typeof err === "string") return err;
  if (err && typeof err === "object" && "message" in err) {
    return String((err as { message: unknown }).message);
  }
  return String(err ?? "Daemon unavailable");
}

function parseSettingsSchemaPayload(raw: unknown): {
  fields: SettingsFieldDescriptor[];
  values: Record<string, unknown>;
} {
  const values: Record<string, unknown> = {};
  let rawFields: unknown[] = [];

  if (Array.isArray(raw)) {
    rawFields = raw;
  } else if (raw && typeof raw === "object") {
    const obj = raw as Record<string, unknown>;
    if (Array.isArray(obj.fields)) rawFields = obj.fields;
    else if (Array.isArray(obj.schema)) rawFields = obj.schema;
    if (obj.values && typeof obj.values === "object" && !Array.isArray(obj.values)) {
      Object.assign(values, obj.values as Record<string, unknown>);
    }
  }

  const fields: SettingsFieldDescriptor[] = [];
  for (const item of rawFields) {
    if (!item || typeof item !== "object") continue;
    const f = item as Partial<SettingsFieldDescriptor>;
    if (typeof f.section !== "string" || typeof f.field !== "string") continue;
    const path = `${f.section}.${f.field}`;
    if (f.value !== undefined && !(path in values)) {
      values[path] = f.value;
    } else if (f.default !== undefined && !(path in values)) {
      values[path] = f.default;
    }
    fields.push({
      section: f.section,
      field: f.field,
      category: typeof f.category === "string" && f.category ? f.category : f.section,
      label: typeof f.label === "string" && f.label ? f.label : f.field,
      description: typeof f.description === "string" ? f.description : "",
      widget: f.widget && typeof f.widget === "object" ? f.widget : { kind: "text" },
      web_write: f.web_write,
      profile_overridable: f.profile_overridable,
      advanced: Boolean(f.advanced),
      default: f.default,
      value: f.value,
    });
  }

  return { fields, values };
}

function parseMcpPayload(raw: unknown): {
  agent: string | null;
  effective: McpServerEntry[];
  keptOnRemoval: McpServerEntry[];
  conflicts: McpConflictEntry[];
  driftPaused: boolean;
} {
  if (Array.isArray(raw)) {
    return {
      agent: null,
      effective: raw as McpServerEntry[],
      keptOnRemoval: [],
      conflicts: [],
      driftPaused: false,
    };
  }
  if (!raw || typeof raw !== "object") {
    return {
      agent: null,
      effective: [],
      keptOnRemoval: [],
      conflicts: [],
      driftPaused: false,
    };
  }
  const obj = raw as McpServersResponse;
  const effective = Array.isArray(obj.effective)
    ? obj.effective
    : Array.isArray(obj.servers)
      ? obj.servers
      : [];
  const keptOnRemoval = Array.isArray(obj.keptOnRemoval) ? obj.keptOnRemoval : [];
  const conflicts = Array.isArray(obj.conflicts) ? obj.conflicts : [];
  return {
    agent: typeof obj.agent === "string" ? obj.agent : null,
    effective,
    keptOnRemoval,
    conflicts,
    driftPaused: Boolean(obj.driftPaused),
  };
}

function parseSkillsPayload(raw: unknown): {
  skills: SkillEntry[];
  roots: string[];
} {
  if (Array.isArray(raw)) {
    return { skills: raw as SkillEntry[], roots: [] };
  }
  if (!raw || typeof raw !== "object") {
    return { skills: [], roots: [] };
  }
  const obj = raw as SkillsResponse;
  const skills = Array.isArray(obj.skills) ? obj.skills : [];
  const roots = Array.isArray(obj.roots)
    ? obj.roots
        .map((r) => {
          if (typeof r === "string") return r;
          if (r && typeof r === "object") {
            const rec = r as Record<string, unknown>;
            return String(rec.label ?? rec.id ?? rec.name ?? rec.path ?? "");
          }
          return "";
        })
        .filter(Boolean)
    : [];
  return { skills, roots };
}

function parsePluginsPayload(raw: unknown): {
  plugins: PluginEntry[];
  loadErrors: string[];
} {
  if (Array.isArray(raw)) {
    return { plugins: raw as PluginEntry[], loadErrors: [] };
  }
  if (!raw || typeof raw !== "object") {
    return { plugins: [], loadErrors: [] };
  }
  const obj = raw as PluginsResponse;
  const plugins = Array.isArray(obj.plugins) ? obj.plugins : [];
  const loadErrors = Array.isArray(obj.load_errors)
    ? obj.load_errors.map((e) =>
        typeof e === "string" ? e : JSON.stringify(e)
      )
    : [];
  return { plugins, loadErrors };
}

function parseFleetPayload(raw: unknown): FleetStatusReport | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  return raw as FleetStatusReport;
}

function TabIcon({ tab, className }: { tab: ControlCenterTab; className?: string }) {
  switch (tab) {
    case "settings":
      return <Sliders className={className} />;
    case "mcp":
      return <Plug className={className} />;
    case "skills":
      return <BookOpen className={className} />;
    case "plugins":
      return <Puzzle className={className} />;
    case "fleet":
      return <Activity className={className} />;
  }
}

export function ControlCenterModal(props: ControlCenterModalProps) {
  if (!props.open) return null;
  return <ControlCenterModalInner {...props} />;
}

function ControlCenterModalInner({
  initialTab = "settings",
  isMac = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform),
  caffeinateStatus,
  onToggleCaffeinate,
  selectedSound: selectedSoundProp,
  onSelectedSoundChange,
  onOpenFontSettings,
  onNotify,
  onClose,
}: Omit<ControlCenterModalProps, "open">) {
  const [activeTab, setActiveTab] = useState<ControlCenterTab>(initialTab);
  const [search, setSearch] = useState("");
  const [showAdvanced, setShowAdvanced] = useState(false);

  // Settings + Sounds state
  const [settingsLoading, setSettingsLoading] = useState(false);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [schemaFields, setSchemaFields] = useState<SettingsFieldDescriptor[]>([]);
  const [settingValues, setSettingValues] = useState<Record<string, unknown>>({});
  const [savingKey, setSavingKey] = useState<string | null>(null);

  const [sounds, setSounds] = useState<string[]>(FALLBACK_SOUNDS);
  const [selectedSound, setSelectedSound] = useState<string>(
    selectedSoundProp ?? ""
  );
  const [playingSound, setPlayingSound] = useState(false);

  // MCP state
  const [mcpLoading, setMcpLoading] = useState(false);
  const [mcpError, setMcpError] = useState<string | null>(null);
  const [mcpData, setMcpData] = useState<ReturnType<typeof parseMcpPayload> | null>(
    null
  );

  // Skills state
  const [skillsLoading, setSkillsLoading] = useState(false);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillsData, setSkillsData] = useState<ReturnType<
    typeof parseSkillsPayload
  > | null>(null);

  // Plugins state
  const [pluginsLoading, setPluginsLoading] = useState(false);
  const [pluginsError, setPluginsError] = useState<string | null>(null);
  const [pluginsData, setPluginsData] = useState<ReturnType<
    typeof parsePluginsPayload
  > | null>(null);

  // Fleet state
  const [fleetLoading, setFleetLoading] = useState(false);
  const [fleetError, setFleetError] = useState<string | null>(null);
  const [fleetData, setFleetData] = useState<FleetStatusReport | null>(null);

  useEffect(() => {
    setActiveTab(initialTab);
  }, [initialTab]);

  useEffect(() => {
    if (selectedSoundProp !== undefined) {
      setSelectedSound(selectedSoundProp);
    }
  }, [selectedSoundProp]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose]);

  const loadSettingsTab = useCallback(async () => {
    setSettingsLoading(true);
    setSettingsError(null);
    const [schemaRes, soundsRes] = await Promise.allSettled([
      hubIpc.getSettingsSchema(),
      hubIpc.listNotificationSounds(),
    ]);

    if (schemaRes.status === "fulfilled") {
      const parsed = parseSettingsSchemaPayload(schemaRes.value);
      setSchemaFields(parsed.fields);
      setSettingValues((prev) => ({ ...parsed.values, ...prev }));
    } else {
      setSchemaFields([]);
      setSettingsError(formatErr(schemaRes.reason));
    }

    if (soundsRes.status === "fulfilled" && soundsRes.value) {
      const resp = soundsRes.value;
      if (Array.isArray(resp.sounds) && resp.sounds.length > 0) {
        const merged = resp.sounds.includes("none")
          ? resp.sounds
          : ["none", ...resp.sounds];
        setSounds(merged);
      }
      if (typeof resp.selected === "string" && !selectedSoundProp) {
        setSelectedSound(resp.selected);
      }
    }
    setSettingsLoading(false);
  }, [selectedSoundProp]);

  const loadMcpTab = useCallback(async () => {
    setMcpLoading(true);
    setMcpError(null);
    try {
      const raw = await hubIpc.listMcpServers();
      setMcpData(parseMcpPayload(raw));
    } catch (err) {
      setMcpData(null);
      setMcpError(formatErr(err));
    } finally {
      setMcpLoading(false);
    }
  }, []);

  const loadSkillsTab = useCallback(async () => {
    setSkillsLoading(true);
    setSkillsError(null);
    try {
      const raw = await hubIpc.listSkills();
      setSkillsData(parseSkillsPayload(raw));
    } catch (err) {
      setSkillsData(null);
      setSkillsError(formatErr(err));
    } finally {
      setSkillsLoading(false);
    }
  }, []);

  const loadPluginsTab = useCallback(async () => {
    setPluginsLoading(true);
    setPluginsError(null);
    try {
      const raw = await hubIpc.listPlugins();
      setPluginsData(parsePluginsPayload(raw));
    } catch (err) {
      setPluginsData(null);
      setPluginsError(formatErr(err));
    } finally {
      setPluginsLoading(false);
    }
  }, []);

  const loadFleetTab = useCallback(async () => {
    setFleetLoading(true);
    setFleetError(null);
    try {
      const raw = await hubIpc.getFleetStatus();
      setFleetData(parseFleetPayload(raw));
    } catch (err) {
      setFleetData(null);
      setFleetError(formatErr(err));
    } finally {
      setFleetLoading(false);
    }
  }, []);

  // Lazily fetch the active tab whenever switched
  useEffect(() => {
    setSearch("");
    if (activeTab === "settings") {
      void loadSettingsTab();
    } else if (activeTab === "mcp") {
      void loadMcpTab();
    } else if (activeTab === "skills") {
      void loadSkillsTab();
    } else if (activeTab === "plugins") {
      void loadPluginsTab();
    } else if (activeTab === "fleet") {
      void loadFleetTab();
    }
  }, [
    activeTab,
    loadFleetTab,
    loadMcpTab,
    loadPluginsTab,
    loadSettingsTab,
    loadSkillsTab,
  ]);

  const handleRefreshActive = useCallback(() => {
    if (activeTab === "settings") void loadSettingsTab();
    else if (activeTab === "mcp") void loadMcpTab();
    else if (activeTab === "skills") void loadSkillsTab();
    else if (activeTab === "plugins") void loadPluginsTab();
    else if (activeTab === "fleet") void loadFleetTab();
  }, [
    activeTab,
    loadFleetTab,
    loadMcpTab,
    loadPluginsTab,
    loadSettingsTab,
    loadSkillsTab,
  ]);

  const handleUpdateSetting = useCallback(
    async (key: string, value: unknown) => {
      setSettingValues((prev) => ({ ...prev, [key]: value }));
      setSavingKey(key);
      try {
        const res = await hubIpc.updateSetting(key, value);
        if (res && res.ok === false) {
          onNotify?.(`Could not update ${key}`, "error");
        } else {
          onNotify?.(`Saved ${key}`, "success");
        }
      } catch (err) {
        onNotify?.(`Failed to save ${key}: ${formatErr(err)}`, "error");
      } finally {
        setSavingKey((cur) => (cur === key ? null : cur));
      }
    },
    [onNotify]
  );

  const handleSelectSound = useCallback(
    async (sound: string) => {
      setSelectedSound(sound);
      saveSelectedNotificationSound(sound);
      onSelectedSoundChange?.(sound);
      try {
        await hubIpc.updateSetting("notifications.sound", sound);
      } catch {
        // Local preference still persists cleanly when daemon is offline
      }
    },
    [onSelectedSoundChange]
  );

  const handleTestSound = useCallback(async () => {
    const target = selectedSound.trim();
    if (target.toLowerCase() === "none" || target.toLowerCase() === "off") {
      onNotify?.("Notification sound is muted (none)", "info");
      return;
    }
    setPlayingSound(true);
    try {
      await hubIpc.playNotificationSound(target || undefined);
    } catch (err) {
      onNotify?.(`Could not play sound: ${formatErr(err)}`, "error");
    } finally {
      setPlayingSound(false);
    }
  }, [onNotify, selectedSound]);

  const groupedSettings = useMemo(() => {
    const q = search.trim().toLowerCase();
    const filtered = schemaFields.filter((f) => {
      if (!q && f.advanced && !showAdvanced) return false;
      if (!q) return true;
      return `${f.category} ${f.section} ${f.field} ${f.label} ${f.description}`
        .toLowerCase()
        .includes(q);
    });
    const map = new Map<string, SettingsFieldDescriptor[]>();
    for (const field of filtered) {
      const key = field.category || field.section;
      const list = map.get(key);
      if (list) list.push(field);
      else map.set(key, [field]);
    }
    return Array.from(map.entries());
  }, [schemaFields, search, showAdvanced]);

  const advancedCount = useMemo(
    () => schemaFields.filter((f) => f.advanced).length,
    [schemaFields]
  );

  const filteredSkills = useMemo(() => {
    const list = skillsData?.skills ?? [];
    const q = search.trim().toLowerCase();
    if (!q) return list;
    return list.filter((s) =>
      `${s.name} ${s.directory} ${s.description ?? ""} ${s.provenanceLabel ?? ""}`
        .toLowerCase()
        .includes(q)
    );
  }, [search, skillsData]);

  const filteredPlugins = useMemo(() => {
    const list = pluginsData?.plugins ?? [];
    const q = search.trim().toLowerCase();
    if (!q) return list;
    return list.filter((p) =>
      `${p.name} ${p.id} ${p.description ?? ""} ${(p.capabilities ?? []).join(" ")}`
        .toLowerCase()
        .includes(q)
    );
  }, [pluginsData, search]);

  const isLoading =
    (activeTab === "settings" && settingsLoading) ||
    (activeTab === "mcp" && mcpLoading) ||
    (activeTab === "skills" && skillsLoading) ||
    (activeTab === "plugins" && pluginsLoading) ||
    (activeTab === "fleet" && fleetLoading);

  const mod = isMac ? "⌘" : "Ctrl+";

  return (
    <div
      className="fixed inset-0 z-[95] flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={onClose}
      data-testid="control-center-backdrop"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="control-center-title"
        data-testid="control-center-modal"
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex h-[82vh] max-h-[760px] w-[860px] max-w-[96vw] flex-col overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
              <Settings className="h-4 w-4" aria-hidden="true" />
            </div>
            <div className="min-w-0">
              <h2
                id="control-center-title"
                className="truncate text-sm font-semibold text-[var(--gato-text)]"
              >
                Control Center
              </h2>
              <p className="truncate text-[11px] text-[var(--gato-dimmed)]">
                {TABS.find((t) => t.id === activeTab)?.description}
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={handleRefreshActive}
              disabled={isLoading}
              aria-label="Refresh active tab"
              title="Refresh"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer disabled:opacity-50"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${isLoading ? "animate-spin" : ""}`}
              />
            </button>
            <kbd className="gato-kbd">{mod},</kbd>
            <button
              type="button"
              onClick={onClose}
              aria-label="Close Control Center"
              title="Close (Esc)"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </header>

        {/* Body: Left Tab Rail + Content Pane */}
        <div className="flex min-h-0 flex-1 overflow-hidden">
          <nav
            aria-label="Control Center sections"
            role="tablist"
            className="w-[184px] shrink-0 overflow-y-auto border-r border-[var(--glass-edge)] bg-[var(--gato-sidebar-bg)] p-2 space-y-1"
          >
            {TABS.map((tab) => {
              const selected = activeTab === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  data-testid={`control-center-tab-${tab.id}`}
                  onClick={() => setActiveTab(tab.id)}
                  className={`flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-xs font-medium transition-colors cursor-pointer ${
                    selected
                      ? "bg-[rgb(var(--gato-accent-rgb)/0.2)] text-[var(--gato-text)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.38)]"
                      : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <TabIcon
                    tab={tab.id}
                    className={`h-3.5 w-3.5 shrink-0 ${
                      selected
                        ? "text-[var(--gato-accent)]"
                        : "text-[var(--gato-dimmed)]"
                    }`}
                  />
                  <span className="truncate">{tab.label}</span>
                </button>
              );
            })}
          </nav>

          <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-[var(--gato-bg)]">
            {/* Contextual Search Bar for searchable tabs */}
            {(activeTab === "settings" ||
              activeTab === "skills" ||
              activeTab === "plugins") && (
              <div className="shrink-0 border-b border-[var(--glass-edge)] bg-[var(--gato-surface)] px-4 py-2.5">
                <div className="relative flex items-center">
                  <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[var(--gato-hint)]" />
                  <input
                    type="text"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    placeholder={`Filter ${activeTab}…`}
                    aria-label={`Filter ${activeTab}`}
                    className="w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] py-1.5 pl-8 pr-3 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] focus:border-[var(--gato-accent)] focus:outline-none"
                  />
                </div>
              </div>
            )}

            <div className="min-h-0 flex-1 overflow-y-auto p-4 space-y-4">
              {/* ============================================================ */}
              {/* TAB 1: SETTINGS + NOTIFICATION SOUND PICKER                  */}
              {/* ============================================================ */}
              {activeTab === "settings" && (
                <>
                  {/* Notification Sounds & Desktop Quick Controls */}
                  <section
                    aria-label="Notification sounds and desktop preferences"
                    className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-3"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <Volume2 className="h-4 w-4 text-[var(--gato-accent)]" />
                        <div>
                          <div className="text-xs font-semibold text-[var(--gato-text)]">
                            Notification Sound
                          </div>
                          <div className="text-[11px] text-[var(--gato-dimmed)]">
                            Played when an unmuted session transitions to Waiting or Done
                          </div>
                        </div>
                      </div>

                      <div className="flex items-center gap-2">
                        <select
                          aria-label="Notification sound"
                          data-testid="notification-sound-select"
                          value={selectedSound}
                          onChange={(e) => void handleSelectSound(e.target.value)}
                          className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2.5 py-1 text-xs text-[var(--gato-text)] focus:border-[var(--gato-accent)] focus:outline-none"
                        >
                          {sounds.map((s) => (
                            <option key={s} value={s}>
                              {s === "none" ? "Muted (none)" : s}
                            </option>
                          ))}
                        </select>
                        <button
                          type="button"
                          onClick={() => void handleTestSound()}
                          disabled={playingSound}
                          data-testid="test-notification-sound-btn"
                          className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-text)] hover:border-[var(--gato-accent)] cursor-pointer disabled:opacity-50"
                        >
                          <Play className="h-3 w-3" />
                          <span>Test</span>
                        </button>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--glass-edge)] pt-2.5">
                      {onToggleCaffeinate && (
                        <button
                          type="button"
                          onClick={onToggleCaffeinate}
                          className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-text)] cursor-pointer"
                        >
                          <Coffee
                            className="h-3.5 w-3.5"
                            style={{
                              color: caffeinateStatus?.enabled
                                ? "var(--gato-running)"
                                : "var(--gato-dimmed)",
                            }}
                          />
                          <span>
                            Keep Awake (Caffeinate):{" "}
                            {caffeinateStatus?.enabled
                              ? caffeinateStatus.active
                                ? "Active"
                                : "Armed"
                              : "Off"}
                          </span>
                        </button>
                      )}

                      {onOpenFontSettings && (
                        <button
                          type="button"
                          onClick={() => {
                            onClose();
                            onOpenFontSettings();
                          }}
                          className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-accent)] cursor-pointer"
                        >
                          <Type className="h-3.5 w-3.5" />
                          <span>Fonts &amp; Typography…</span>
                        </button>
                      )}
                    </div>
                  </section>

                  {/* Dynamic Daemon Settings Schema */}
                  {settingsLoading && schemaFields.length === 0 ? (
                    <LoadingState label="Loading settings schema…" />
                  ) : settingsError && schemaFields.length === 0 ? (
                    <EmptyOrOfflineState
                      title="Daemon settings unavailable"
                      detail={settingsError}
                      hint="Start `gato serve` or reconnect the daemon to edit live settings."
                      onRetry={() => void loadSettingsTab()}
                    />
                  ) : groupedSettings.length === 0 ? (
                    <EmptyOrOfflineState
                      title={
                        search
                          ? `No settings match "${search}"`
                          : "No configurable settings returned"
                      }
                      hint="Adjust your search filter or refresh to reload from the daemon."
                    />
                  ) : (
                    <div className="space-y-4">
                      {groupedSettings.map(([category, fields]) => (
                        <section key={category} className="space-y-2">
                          <h3 className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                            {category}
                          </h3>
                          <div className="divide-y divide-[var(--glass-edge)] rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                            {fields.map((field) => {
                              const key = `${field.section}.${field.field}`;
                              const curVal = settingValues[key];
                              const isLocalOnly =
                                field.web_write?.policy === "local_only";
                              const isSaving = savingKey === key;

                              return (
                                <div
                                  key={key}
                                  data-testid={`setting-row-${key}`}
                                  className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                                >
                                  <div className="min-w-0 flex-1">
                                    <div className="flex items-center gap-2">
                                      <span className="text-xs font-medium text-[var(--gato-text)]">
                                        {field.label}
                                      </span>
                                      <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                                        {key}
                                      </span>
                                      {isLocalOnly && (
                                        <span className="rounded px-1.5 py-0.5 font-mono text-[9.5px] bg-[var(--gato-pill-bg)] text-[var(--gato-hint)]">
                                          local-only
                                        </span>
                                      )}
                                      {isSaving && (
                                        <span className="text-[10px] text-[var(--gato-accent)]">
                                          Saving…
                                        </span>
                                      )}
                                    </div>
                                    {field.description && (
                                      <p className="mt-0.5 text-[11px] text-[var(--gato-dimmed)]">
                                        {field.description}
                                      </p>
                                    )}
                                  </div>

                                  <div className="shrink-0">
                                    <SettingWidgetControl
                                      field={field}
                                      settingKey={key}
                                      value={curVal}
                                      disabled={isLocalOnly || isSaving}
                                      onCommit={(val) =>
                                        void handleUpdateSetting(key, val)
                                      }
                                    />
                                  </div>
                                </div>
                              );
                            })}
                          </div>
                        </section>
                      ))}

                      {advancedCount > 0 && !search && (
                        <button
                          type="button"
                          onClick={() => setShowAdvanced((v) => !v)}
                          className="text-[11px] font-medium text-[var(--gato-accent)] hover:underline cursor-pointer"
                        >
                          {showAdvanced
                            ? "Hide advanced settings"
                            : `Show ${advancedCount} advanced setting${advancedCount === 1 ? "" : "s"}`}
                        </button>
                      )}
                    </div>
                  )}
                </>
              )}

              {/* ============================================================ */}
              {/* TAB 2: MCP SERVERS                                           */}
              {/* ============================================================ */}
              {activeTab === "mcp" && (
                <>
                  {mcpLoading && !mcpData ? (
                    <LoadingState label="Resolving MCP servers…" />
                  ) : mcpError ? (
                    <EmptyOrOfflineState
                      title="Could not load MCP servers"
                      detail={mcpError}
                      hint="Ensure the Gato daemon is running to inspect effective MCP configurations."
                      onRetry={() => void loadMcpTab()}
                    />
                  ) : !mcpData ||
                    (mcpData.effective.length === 0 &&
                      mcpData.conflicts.length === 0 &&
                      mcpData.keptOnRemoval.length === 0) ? (
                    <EmptyOrOfflineState
                      title="No MCP servers configured"
                      hint="Add MCP servers in your agent config or ~/.config/gato/mcp.json to see them here."
                      onRetry={() => void loadMcpTab()}
                    />
                  ) : (
                    <div className="space-y-4">
                      <div className="flex flex-wrap items-center gap-2 text-[11px]">
                        {mcpData.agent && (
                          <span className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2.5 py-1 font-mono text-[var(--gato-text)]">
                            Agent: {mcpData.agent}
                          </span>
                        )}
                        <span className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2.5 py-1 text-[var(--gato-dimmed)]">
                          {mcpData.effective.length} effective
                        </span>
                        {mcpData.driftPaused && (
                          <span className="rounded-lg border border-[rgb(var(--gato-waiting-rgb)/0.45)] bg-[var(--gato-surface)] px-2.5 py-1 text-[var(--gato-waiting)]">
                            Drift paused
                          </span>
                        )}
                      </div>

                      {mcpData.conflicts.length > 0 && (
                        <section className="space-y-2">
                          <h3 className="flex items-center gap-1.5 font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-waiting)]">
                            <AlertTriangle className="h-3 w-3" />
                            <span>Config Conflicts ({mcpData.conflicts.length})</span>
                          </h3>
                          <div className="space-y-2">
                            {mcpData.conflicts.map((conflict, idx) => (
                              <div
                                key={`${conflict.name}-${idx}`}
                                className="rounded-xl border border-[rgb(var(--gato-waiting-rgb)/0.45)] bg-[var(--gato-surface)] p-3 text-xs"
                              >
                                <div className="font-semibold text-[var(--gato-text)]">
                                  {conflict.name}
                                </div>
                                <div className="mt-1 text-[11px] text-[var(--gato-dimmed)]">
                                  Native config diverged from Gato&apos;s snapshot
                                  {conflict.agent ? ` (${conflict.agent})` : ""}.
                                </div>
                              </div>
                            ))}
                          </div>
                        </section>
                      )}

                      <section className="space-y-2">
                        <h3 className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                          Effective Servers ({mcpData.effective.length})
                        </h3>
                        <div className="divide-y divide-[var(--glass-edge)] rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                          {mcpData.effective.map((srv, idx) => (
                            <div
                              key={`${srv.name}-${idx}`}
                              className="flex items-start justify-between gap-3 px-3.5 py-2.5"
                            >
                              <div className="min-w-0">
                                <div className="flex items-center gap-2">
                                  <span className="text-xs font-semibold text-[var(--gato-text)]">
                                    {srv.name}
                                  </span>
                                  {srv.transport && (
                                    <span className="rounded px-1.5 py-0.5 font-mono text-[10px] bg-[var(--gato-pill-bg)] text-[var(--gato-dimmed)]">
                                      {srv.transport}
                                    </span>
                                  )}
                                </div>
                                {(srv.command || srv.url) && (
                                  <div className="mt-0.5 truncate font-mono text-[11px] text-[var(--gato-dimmed)]">
                                    {srv.command || srv.url}
                                  </div>
                                )}
                              </div>
                              {(srv.provenance || srv.source || srv.layer) && (
                                <span className="shrink-0 rounded-md border border-[var(--glass-edge)] bg-[var(--gato-elevated)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                                  {String(srv.provenance ?? srv.source ?? srv.layer)}
                                </span>
                              )}
                            </div>
                          ))}
                        </div>
                      </section>

                      {mcpData.keptOnRemoval.length > 0 && (
                        <section className="space-y-2">
                          <h3 className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                            Kept on Removal ({mcpData.keptOnRemoval.length})
                          </h3>
                          <div className="divide-y divide-[var(--glass-edge)] rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                            {mcpData.keptOnRemoval.map((srv, idx) => (
                              <div
                                key={`kept-${srv.name}-${idx}`}
                                className="px-3.5 py-2 text-xs text-[var(--gato-dimmed)]"
                              >
                                {srv.name}
                              </div>
                            ))}
                          </div>
                        </section>
                      )}
                    </div>
                  )}
                </>
              )}

              {/* ============================================================ */}
              {/* TAB 3: SKILLS                                                */}
              {/* ============================================================ */}
              {activeTab === "skills" && (
                <>
                  {skillsLoading && !skillsData ? (
                    <LoadingState label="Discovering installed skills…" />
                  ) : skillsError ? (
                    <EmptyOrOfflineState
                      title="Could not load skills"
                      detail={skillsError}
                      hint="Ensure the Gato daemon is running to inspect discovered host skills."
                      onRetry={() => void loadSkillsTab()}
                    />
                  ) : filteredSkills.length === 0 ? (
                    <EmptyOrOfflineState
                      title={
                        search
                          ? `No skills match "${search}"`
                          : "No skills discovered"
                      }
                      hint="Install skills under ~/.agents/skills or ~/.config/gato/skills."
                      onRetry={() => void loadSkillsTab()}
                    />
                  ) : (
                    <div className="space-y-3">
                      {skillsData && skillsData.roots.length > 0 && (
                        <div className="flex flex-wrap items-center gap-1.5 text-[10.5px] text-[var(--gato-dimmed)]">
                          <span className="font-mono uppercase text-[var(--gato-hint)]">
                            Roots:
                          </span>
                          {skillsData.roots.map((root) => (
                            <span
                              key={root}
                              className="rounded-md border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-2 py-0.5 font-mono"
                            >
                              {root}
                            </span>
                          ))}
                        </div>
                      )}

                      <div className="divide-y divide-[var(--glass-edge)] rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)]">
                        {filteredSkills.map((skill) => (
                          <div
                            key={`${skill.provenanceLabel ?? "root"}-${skill.directory}`}
                            className="flex items-start justify-between gap-3 px-3.5 py-2.5"
                          >
                            <div className="min-w-0">
                              <div className="flex items-center gap-2">
                                <span className="text-xs font-semibold text-[var(--gato-text)]">
                                  {skill.name || skill.directory}
                                </span>
                                <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                                  {skill.directory}
                                </span>
                              </div>
                              {skill.description && (
                                <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--gato-dimmed)]">
                                  {skill.description}
                                </p>
                              )}
                            </div>
                            <div className="flex shrink-0 items-center gap-1.5">
                              {skill.provenanceLabel && (
                                <span className="rounded-md border border-[var(--glass-edge)] bg-[var(--gato-elevated)] px-2 py-0.5 font-mono text-[10px] text-[var(--gato-accent)]">
                                  {skill.provenanceLabel}
                                </span>
                              )}
                              {skill.writable && (
                                <span className="rounded-md bg-[var(--gato-pill-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-running)]">
                                  managed
                                </span>
                              )}
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </>
              )}

              {/* ============================================================ */}
              {/* TAB 4: PLUGINS                                               */}
              {/* ============================================================ */}
              {activeTab === "plugins" && (
                <>
                  {pluginsLoading && !pluginsData ? (
                    <LoadingState label="Loading plugin registry…" />
                  ) : pluginsError ? (
                    <EmptyOrOfflineState
                      title="Could not load plugins"
                      detail={pluginsError}
                      hint="Ensure the Gato daemon is running to inspect installed plugins."
                      onRetry={() => void loadPluginsTab()}
                    />
                  ) : filteredPlugins.length === 0 ? (
                    <EmptyOrOfflineState
                      title={
                        search
                          ? `No plugins match "${search}"`
                          : "No plugins installed"
                      }
                      hint="Use `gato plugin install` to add community or local plugins."
                      onRetry={() => void loadPluginsTab()}
                    />
                  ) : (
                    <div className="space-y-3">
                      {pluginsData && pluginsData.loadErrors.length > 0 && (
                        <div className="rounded-xl border border-[rgb(var(--gato-error-rgb)/0.45)] bg-[var(--gato-surface)] p-3 text-xs text-[var(--gato-error)]">
                          <div className="font-semibold">
                            {pluginsData.loadErrors.length} plugin load warning(s)
                          </div>
                          <ul className="mt-1 list-disc pl-4 text-[11px] text-[var(--gato-dimmed)]">
                            {pluginsData.loadErrors.slice(0, 5).map((e, i) => (
                              <li key={i} className="truncate">
                                {e}
                              </li>
                            ))}
                          </ul>
                        </div>
                      )}

                      <div className="space-y-2">
                        {filteredPlugins.map((plugin) => (
                          <div
                            key={plugin.id}
                            className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-2"
                          >
                            <div className="flex items-start justify-between gap-3">
                              <div className="min-w-0">
                                <div className="flex flex-wrap items-center gap-2">
                                  <span className="text-xs font-semibold text-[var(--gato-text)]">
                                    {plugin.name}
                                  </span>
                                  <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                                    v{plugin.version}
                                  </span>
                                  {plugin.validation && (
                                    <span className="rounded px-1.5 py-0.5 font-mono text-[9.5px] bg-[var(--gato-pill-bg)] text-[var(--gato-dimmed)]">
                                      {plugin.validation}
                                    </span>
                                  )}
                                </div>
                                {plugin.description && (
                                  <p className="mt-0.5 text-[11px] text-[var(--gato-dimmed)]">
                                    {plugin.description}
                                  </p>
                                )}
                              </div>

                              <span
                                className="shrink-0 rounded-full px-2 py-0.5 font-mono text-[10px] font-medium"
                                style={{
                                  backgroundColor: plugin.enabled
                                    ? "rgb(var(--gato-running-rgb) / 0.16)"
                                    : "var(--gato-pill-bg)",
                                  color: plugin.enabled
                                    ? "var(--gato-running)"
                                    : "var(--gato-dimmed)",
                                }}
                              >
                                {plugin.enabled ? "Enabled" : "Disabled"}
                              </span>
                            </div>

                            {plugin.needs_reapproval && (
                              <div className="inline-flex items-center gap-1.5 rounded-lg border border-[rgb(var(--gato-waiting-rgb)/0.45)] px-2 py-1 text-[10.5px] text-[var(--gato-waiting)]">
                                <ShieldAlert className="h-3 w-3" />
                                <span>Awaiting capability approval</span>
                              </div>
                            )}

                            {plugin.capabilities && plugin.capabilities.length > 0 && (
                              <div className="flex flex-wrap gap-1">
                                {plugin.capabilities.map((cap) => (
                                  <span
                                    key={cap}
                                    className="rounded-md border border-[var(--glass-edge)] bg-[var(--gato-elevated)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--gato-dimmed)]"
                                  >
                                    {cap}
                                  </span>
                                ))}
                              </div>
                            )}
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </>
              )}

              {/* ============================================================ */}
              {/* TAB 5: FLEET OPS (CONFLICT RADAR, BUDGET, CAMPAIGNS/TRIALS)  */}
              {/* ============================================================ */}
              {activeTab === "fleet" && (
                <>
                  {fleetLoading && !fleetData ? (
                    <LoadingState label="Building Fleet Operations snapshot…" />
                  ) : fleetError ? (
                    <EmptyOrOfflineState
                      title="Fleet Operations unavailable"
                      detail={fleetError}
                      hint="Start `gato serve` to inspect live Conflict Radar, Budget Governor, and Campaigns."
                      onRetry={() => void loadFleetTab()}
                    />
                  ) : !fleetData ? (
                    <EmptyOrOfflineState
                      title="No Fleet Operations data yet"
                      hint="Launch one or more agent worktrees to populate Fleet Ops telemetry."
                      onRetry={() => void loadFleetTab()}
                    />
                  ) : (
                    <div className="space-y-4">
                      {/* Summary KPI Strip */}
                      <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                        <FleetKpiCard
                          label="Sessions"
                          value={String(fleetData.sessions ?? 0)}
                        />
                        <FleetKpiCard
                          label="Active Workers"
                          value={
                            fleetData.budget
                              ? fleetData.budget.max_active_workers
                                ? `${fleetData.budget.active_workers} / ${fleetData.budget.max_active_workers}`
                                : String(fleetData.budget.active_workers)
                              : "0"
                          }
                        />
                        <FleetKpiCard
                          label="File Conflicts"
                          value={String(fleetData.conflicts?.length ?? 0)}
                          tone={
                            (fleetData.conflicts?.length ?? 0) > 0
                              ? "warning"
                              : "success"
                          }
                        />
                        <FleetKpiCard
                          label="Attention"
                          value={String(fleetData.attention?.length ?? 0)}
                          tone={
                            (fleetData.attention?.length ?? 0) > 0
                              ? "warning"
                              : "neutral"
                          }
                        />
                      </div>

                      {/* Budget Governor */}
                      {fleetData.budget && (
                        <section className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-2">
                          <div className="flex items-center justify-between">
                            <h3 className="flex items-center gap-1.5 text-xs font-semibold text-[var(--gato-text)]">
                              <Cpu className="h-3.5 w-3.5 text-[var(--gato-accent)]" />
                              <span>Budget Governor</span>
                            </h3>
                            <span className="font-mono text-[11px] text-[var(--gato-dimmed)]">
                              {fleetData.budget.active_workers} active
                              {fleetData.budget.max_active_workers
                                ? ` / ${fleetData.budget.max_active_workers} cap`
                                : ""}
                            </span>
                          </div>
                          {fleetData.budget.max_active_workers ? (
                            <div className="h-2 w-full overflow-hidden rounded-full bg-[var(--gato-elevated)]">
                              <div
                                className="h-full rounded-full transition-all"
                                style={{
                                  width: `${Math.min(
                                    100,
                                    Math.round(
                                      (fleetData.budget.active_workers /
                                        Math.max(1, fleetData.budget.max_active_workers)) *
                                        100
                                    )
                                  )}%`,
                                  backgroundColor:
                                    fleetData.budget.active_workers >=
                                    fleetData.budget.max_active_workers
                                      ? "var(--gato-waiting)"
                                      : "var(--gato-running)",
                                }}
                              />
                            </div>
                          ) : null}
                          <div className="flex flex-wrap gap-3 text-[11px] text-[var(--gato-dimmed)]">
                            {fleetData.budget.active_weight !== undefined && (
                              <span>Weight: {fleetData.budget.active_weight}</span>
                            )}
                            {fleetData.budget.reported_tokens != null && (
                              <span>
                                Tokens:{" "}
                                {fleetData.budget.reported_tokens.toLocaleString()}
                              </span>
                            )}
                          </div>
                          {fleetData.budget.rejected &&
                            fleetData.budget.rejected.length > 0 && (
                              <div className="rounded-lg border border-[rgb(var(--gato-error-rgb)/0.4)] p-2 text-[11px] text-[var(--gato-error)]">
                                Throttled: {fleetData.budget.rejected.join(", ")}
                              </div>
                            )}
                        </section>
                      )}

                      {/* Conflict Radar */}
                      <section className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-2">
                        <h3 className="flex items-center gap-1.5 text-xs font-semibold text-[var(--gato-text)]">
                          <AlertTriangle
                            className="h-3.5 w-3.5"
                            style={{
                              color:
                                (fleetData.conflicts?.length ?? 0) > 0
                                  ? "var(--gato-waiting)"
                                  : "var(--gato-running)",
                            }}
                          />
                          <span>Conflict Radar</span>
                        </h3>
                        {!fleetData.conflicts || fleetData.conflicts.length === 0 ? (
                          <div className="flex items-center gap-2 text-[11.5px] text-[var(--gato-running)]">
                            <CheckCircle2 className="h-3.5 w-3.5" />
                            <span>No overlapping dirty files across active worktrees.</span>
                          </div>
                        ) : (
                          <div className="divide-y divide-[var(--glass-edge)] rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-elevated)]">
                            {fleetData.conflicts.map((c, idx) => (
                              <div
                                key={`${c.repository}-${c.path}-${idx}`}
                                className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
                              >
                                <div className="min-w-0">
                                  <div className="truncate font-mono text-[11.5px] text-[var(--gato-text)]">
                                    {c.path}
                                  </div>
                                  <div className="truncate text-[10.5px] text-[var(--gato-dimmed)]">
                                    {c.repository}
                                  </div>
                                </div>
                                <div className="flex flex-wrap gap-1">
                                  {c.sessions.map((s) => (
                                    <span
                                      key={s}
                                      className="rounded-md bg-[rgb(var(--gato-waiting-rgb)/0.2)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-waiting)]"
                                    >
                                      {s}
                                    </span>
                                  ))}
                                </div>
                              </div>
                            ))}
                          </div>
                        )}
                      </section>

                      {/* Campaigns & Trials Overview */}
                      <section className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-2.5">
                        <h3 className="text-xs font-semibold text-[var(--gato-text)]">
                          Campaigns &amp; Trials
                        </h3>
                        {fleetData.campaign ? (
                          <div className="flex flex-wrap gap-2 text-[11px] font-mono">
                            <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-text)]">
                              Total: {fleetData.campaign.total}
                            </span>
                            <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-running)]">
                              Running: {fleetData.campaign.running}
                            </span>
                            <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-accent)]">
                              Ready: {fleetData.campaign.ready}
                            </span>
                            <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-dimmed)]">
                              Completed: {fleetData.campaign.completed}
                            </span>
                            {fleetData.campaign.failed > 0 && (
                              <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-error)]">
                                Failed: {fleetData.campaign.failed}
                              </span>
                            )}
                            {fleetData.campaign.blocked > 0 && (
                              <span className="rounded-md bg-[var(--gato-elevated)] px-2 py-1 text-[var(--gato-waiting)]">
                                Blocked: {fleetData.campaign.blocked}
                              </span>
                            )}
                          </div>
                        ) : (
                          <p className="text-[11px] text-[var(--gato-dimmed)]">
                            No active multi-task campaigns.
                          </p>
                        )}

                        {fleetData.trials && fleetData.trials.length > 0 ? (
                          <div className="space-y-1">
                            <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
                              Recent Trials ({fleetData.trials.length})
                            </div>
                            <div className="divide-y divide-[var(--glass-edge)] rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-elevated)]">
                              {fleetData.trials.slice(0, 6).map((t, idx) => (
                                <div
                                  key={String(t.id ?? idx)}
                                  className="flex items-center justify-between gap-2 px-3 py-1.5 text-[11.5px]"
                                >
                                  <span className="truncate font-medium text-[var(--gato-text)]">
                                    {String(t.title ?? t.name ?? t.id ?? `Trial #${idx + 1}`)}
                                  </span>
                                  <span className="shrink-0 font-mono text-[10px] text-[var(--gato-dimmed)]">
                                    {t.winner
                                      ? `Winner: ${t.winner}`
                                      : String(t.status ?? "recorded")}
                                  </span>
                                </div>
                              ))}
                            </div>
                          </div>
                        ) : (
                          <p className="text-[11px] text-[var(--gato-dimmed)]">
                            No benchmark trials recorded yet.
                          </p>
                        )}
                      </section>

                      {/* Readiness & Attention */}
                      {fleetData.readiness && fleetData.readiness.length > 0 && (
                        <section className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] p-3.5 space-y-2">
                          <h3 className="text-xs font-semibold text-[var(--gato-text)]">
                            Session Readiness ({fleetData.readiness.length})
                          </h3>
                          <div className="divide-y divide-[var(--glass-edge)] rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-elevated)]">
                            {fleetData.readiness.map((item) => (
                              <div
                                key={item.session_id}
                                className="flex items-center justify-between gap-2 px-3 py-2 text-xs"
                              >
                                <span className="truncate font-medium text-[var(--gato-text)]">
                                  {item.title}
                                </span>
                                <span
                                  className="shrink-0 rounded-full px-2 py-0.5 font-mono text-[10px]"
                                  style={{
                                    color:
                                      item.verdict === "ready"
                                        ? "var(--gato-running)"
                                        : item.verdict === "blocked"
                                          ? "var(--gato-error)"
                                          : "var(--gato-waiting)",
                                    backgroundColor: "var(--gato-surface)",
                                  }}
                                >
                                  {item.verdict}
                                </span>
                              </div>
                            ))}
                          </div>
                        </section>
                      )}
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

function SettingWidgetControl({
  field,
  settingKey,
  value,
  disabled,
  onCommit,
}: {
  field: SettingsFieldDescriptor;
  settingKey: string;
  value: unknown;
  disabled: boolean;
  onCommit: (next: unknown) => void;
}) {
  const [draft, setDraft] = useState(() =>
    value === null || value === undefined ? "" : String(value)
  );

  useEffect(() => {
    setDraft(value === null || value === undefined ? "" : String(value));
  }, [value]);

  const kind = field.widget.kind;

  if (kind === "toggle") {
    const checked = Boolean(value);
    return (
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-label={field.label}
        disabled={disabled}
        onClick={() => onCommit(!checked)}
        className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors ${
          disabled ? "opacity-50 cursor-not-allowed" : "cursor-pointer"
        }`}
        style={{
          backgroundColor: checked
            ? "var(--gato-accent)"
            : "var(--gato-input-bg)",
          borderColor: checked
            ? "var(--gato-accent)"
            : "var(--glass-edge)",
        }}
      >
        <span
          className={`inline-block h-3.5 w-3.5 rounded-full bg-[var(--gato-bg)] transition-transform ${
            checked ? "translate-x-[18px]" : "translate-x-[2px]"
          }`}
        />
      </button>
    );
  }

  if (kind === "select" && Array.isArray(field.widget.options)) {
    const opts = field.widget.options as Array<{ value: string; label: string }>;
    return (
      <select
        aria-label={field.label}
        disabled={disabled}
        value={String(value ?? opts[0]?.value ?? "")}
        onChange={(e) => onCommit(e.target.value)}
        className="rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2.5 py-1 text-xs text-[var(--gato-text)] focus:border-[var(--gato-accent)] focus:outline-none disabled:opacity-50"
      >
        {opts.map((opt) => (
          <option key={opt.value} value={opt.value}>
            {opt.label}
          </option>
        ))}
      </select>
    );
  }

  if (kind === "number" || kind === "slider") {
    return (
      <div className="flex items-center gap-1.5">
        <input
          type="number"
          aria-label={field.label}
          disabled={disabled}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={() => {
            const parsed = Number(draft);
            if (Number.isFinite(parsed) && parsed !== value) {
              onCommit(parsed);
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              const parsed = Number(draft);
              if (Number.isFinite(parsed)) onCommit(parsed);
            }
          }}
          className="w-24 rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2 py-1 font-mono text-xs text-[var(--gato-text)] focus:border-[var(--gato-accent)] focus:outline-none disabled:opacity-50"
        />
      </div>
    );
  }

  return (
    <div className="flex items-center gap-1.5">
      <input
        type="text"
        aria-label={field.label}
        data-setting-key={settingKey}
        disabled={disabled}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => {
          const normalized =
            kind === "optional_text" && draft.trim() === "" ? null : draft;
          if (normalized !== value) {
            onCommit(normalized);
          }
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            const normalized =
              kind === "optional_text" && draft.trim() === "" ? null : draft;
            onCommit(normalized);
          }
        }}
        className="w-44 rounded-lg border border-[var(--glass-edge)] bg-[var(--gato-input-bg)] px-2.5 py-1 text-xs text-[var(--gato-text)] focus:border-[var(--gato-accent)] focus:outline-none disabled:opacity-50"
      />
    </div>
  );
}

function FleetKpiCard({
  label,
  value,
  tone = "neutral",
}: {
  label: string;
  value: string;
  tone?: "neutral" | "success" | "warning";
}) {
  const color =
    tone === "success"
      ? "var(--gato-running)"
      : tone === "warning"
        ? "var(--gato-waiting)"
        : "var(--gato-text)";
  return (
    <div className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3 py-2.5">
      <div className="font-mono text-[10px] uppercase tracking-wider text-[var(--gato-hint)]">
        {label}
      </div>
      <div className="mt-1 font-mono text-base font-semibold" style={{ color }}>
        {value}
      </div>
    </div>
  );
}

function LoadingState({ label }: { label: string }) {
  return (
    <div className="flex items-center justify-center gap-2 rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] py-10 text-xs text-[var(--gato-dimmed)]">
      <RefreshCw className="h-3.5 w-3.5 animate-spin text-[var(--gato-accent)]" />
      <span>{label}</span>
    </div>
  );
}

function EmptyOrOfflineState({
  title,
  detail,
  hint,
  onRetry,
}: {
  title: string;
  detail?: string;
  hint?: string;
  onRetry?: () => void;
}) {
  return (
    <div className="flex flex-col items-center justify-center rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-6 py-10 text-center">
      <div className="text-xs font-semibold text-[var(--gato-text)]">{title}</div>
      {detail && (
        <div className="mt-1 max-w-md truncate font-mono text-[11px] text-[var(--gato-waiting)]">
          {detail}
        </div>
      )}
      {hint && (
        <p className="mt-1.5 max-w-md text-[11px] text-[var(--gato-dimmed)]">
          {hint}
        </p>
      )}
      {onRetry && (
        <button
          type="button"
          onClick={onRetry}
          className="liquid-glass-pill mt-3 inline-flex items-center gap-1.5 rounded-lg px-3 py-1 text-[11px] font-medium text-[var(--gato-text)] cursor-pointer"
        >
          <RefreshCw className="h-3 w-3" />
          <span>Retry</span>
        </button>
      )}
    </div>
  );
}

export default ControlCenterModal;
