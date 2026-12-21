import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import {
  AlertCircle,
  AlertTriangle,
  Check,
  Copy,
  Loader2,
  Plug,
  PlugZap,
  RefreshCw,
  Server,
  ShieldAlert,
  Trash2,
  Unplug,
  X,
} from "lucide-react";
import type { RemoteMachineStatus } from "../../lib/ipc";
import type { RemoteMachinesModalProps } from "../../lib/uiTypes";

function isNeedsLogin(machine: RemoteMachineStatus): boolean {
  return machine.status === "needs_login" || Boolean(machine.needs_login);
}

function statusColor(status: string, needsLogin?: boolean): string {
  if (status === "needs_login" || needsLogin) {
    return "var(--gato-waiting)";
  }
  switch (status) {
    case "connected":
      return "var(--gato-running)";
    case "connecting":
      return "var(--gato-waiting)";
    case "error":
      return "var(--gato-error)";
    default:
      return "var(--gato-hint)";
  }
}

function statusSummary(machine: RemoteMachineStatus): string {
  if (isNeedsLogin(machine)) {
    return "Interactive login / MFA required";
  }
  if (machine.status === "connected") {
    const count =
      machine.session_count === 1
        ? "1 session"
        : `${machine.session_count} sessions`;
    const modeLabel =
      machine.mode === "daemon"
        ? "live tunnel"
        : machine.mode === "cli"
          ? "cli sync"
          : "synced";
    return `Connected · ${count} · ${modeLabel}`;
  }
  if (machine.status === "connecting") {
    return "Connecting & discovering sessions…";
  }
  if (machine.status === "error") {
    return machine.error || "Connection failed";
  }
  return "Disconnected";
}

export function RemoteMachinesModal(props: RemoteMachinesModalProps) {
  if (!props.open) return null;
  return <RemoteMachinesModalInner {...props} />;
}

function RemoteMachinesModalInner({
  machines,
  sshHosts,
  onClose,
  onConnect,
  onDisconnect,
  onRemove,
  onSetAutoConnect,
  onSyncAll,
  onRefreshSshHosts,
}: RemoteMachinesModalProps) {
  const [hostInput, setHostInput] = useState("");
  const [labelInput, setLabelInput] = useState("");
  const [autoConnectInput, setAutoConnectInput] = useState(true);
  const [busyHosts, setBusyHosts] = useState<Record<string, boolean>>({});
  const [busyAutoHosts, setBusyAutoHosts] = useState<Record<string, boolean>>({});
  const [copiedLoginHost, setCopiedLoginHost] = useState<string | null>(null);
  const [syncingAll, setSyncingAll] = useState(false);

  const hostInputRef = useRef<HTMLInputElement>(null);
  const inFlightHostsRef = useRef<Set<string>>(new Set());
  const inFlightAutoHostsRef = useRef<Set<string>>(new Set());
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const handleCopyLoginCommand = (host: string) => {
    const command = `gato ssh login ${host}`;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(command).catch(() => {});
    }
    setCopiedLoginHost(host);
    if (copyTimerRef.current) {
      clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = setTimeout(() => {
      setCopiedLoginHost((cur) => (cur === host ? null : cur));
    }, 1800);
  };

  useEffect(() => {
    hostInputRef.current?.focus();
    if (onRefreshSshHosts) {
      void onRefreshSshHosts();
    }
  }, [onRefreshSshHosts]);

  useEffect(() => {
    const onWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onWindowKeyDown, true);
    return () => window.removeEventListener("keydown", onWindowKeyDown, true);
  }, [onClose]);

  const onDialogKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  const configuredHostsSet = useMemo(
    () => new Set(machines.map((m) => m.host.trim().toLowerCase())),
    [machines]
  );

  const availableSshHosts = useMemo(
    () =>
      sshHosts.filter(
        (h) => !configuredHostsSet.has(h.alias.trim().toLowerCase())
      ),
    [sshHosts, configuredHostsSet]
  );

  const connectedCount = useMemo(
    () => machines.filter((m) => m.status === "connected").length,
    [machines]
  );

  const totalSyncedSessions = useMemo(
    () =>
      machines.reduce(
        (sum, m) => sum + (m.status === "connected" ? m.session_count : 0),
        0
      ),
    [machines]
  );

  const runForHost = async <T,>(
    host: string,
    fn: () => Promise<T>
  ): Promise<{ ran: boolean; result?: T }> => {
    if (inFlightHostsRef.current.has(host)) {
      return { ran: false };
    }
    inFlightHostsRef.current.add(host);
    setBusyHosts((prev) => (prev[host] ? prev : { ...prev, [host]: true }));
    try {
      const result = await fn();
      return { ran: true, result };
    } finally {
      inFlightHostsRef.current.delete(host);
      setBusyHosts((prev) => {
        if (!prev[host]) return prev;
        const next = { ...prev };
        delete next[host];
        return next;
      });
    }
  };

  const runAutoToggleForHost = async (host: string, nextAutoConnect: boolean) => {
    if (inFlightHostsRef.current.has(host) || inFlightAutoHostsRef.current.has(host)) {
      return;
    }
    inFlightAutoHostsRef.current.add(host);
    setBusyAutoHosts((prev) => (prev[host] ? prev : { ...prev, [host]: true }));
    try {
      await onSetAutoConnect(host, nextAutoConnect);
    } finally {
      inFlightAutoHostsRef.current.delete(host);
      setBusyAutoHosts((prev) => {
        if (!prev[host]) return prev;
        const next = { ...prev };
        delete next[host];
        return next;
      });
    }
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const trimmedHost = hostInput.trim();
    if (!trimmedHost || inFlightHostsRef.current.has(trimmedHost)) return;
    const trimmedLabel = labelInput.trim() || undefined;
    const { ran, result } = await runForHost(trimmedHost, () =>
      onConnect(trimmedHost, trimmedLabel, autoConnectInput)
    );
    if (!ran) return;
    // Only clear form inputs on a successful connect and only if the user hasn't
    // already started typing a different host/label while waiting.
    if (result && result.status === "connected") {
      setHostInput((cur) => (cur.trim() === trimmedHost ? "" : cur));
      setLabelInput((cur) =>
        (cur.trim() || undefined) === trimmedLabel ? "" : cur
      );
    }
  };

  const handleQuickConnect = async (alias: string) => {
    await runForHost(alias, () =>
      onConnect(alias, alias, autoConnectInput)
    );
  };

  const handleSyncAll = async () => {
    if (syncingAll) return;
    setSyncingAll(true);
    try {
      await onSyncAll();
    } finally {
      setSyncingAll(false);
    }
  };

  const submittingNew =
    hostInput.trim().length > 0 && Boolean(busyHosts[hostInput.trim()]);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--glass-backdrop)] p-4"
      onMouseDown={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="remote-machines-title"
        data-testid="remote-machines-modal"
        onKeyDown={onDialogKeyDown}
        onMouseDown={(e) => e.stopPropagation()}
        className="liquid-glass-menu flex max-h-[86vh] w-[620px] max-w-[95vw] flex-col overflow-hidden rounded-2xl outline-none"
      >
        {/* Header */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-edge)] px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-xl bg-[rgb(var(--gato-accent-rgb)/0.18)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.34)]">
              <Server className="h-4 w-4" aria-hidden="true" />
            </div>
            <div className="min-w-0">
              <h2
                id="remote-machines-title"
                className="truncate text-sm font-semibold text-[var(--gato-text)]"
              >
                Remote Machines
              </h2>
              <p className="truncate text-[11px] text-[var(--gato-dimmed)]">
                Auto-connect over SSH &amp; sync every remote Gato session seamlessly
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            {machines.length > 0 && (
              <button
                type="button"
                onClick={handleSyncAll}
                disabled={syncingAll}
                className="liquid-glass-pill inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-text)] transition-colors hover:text-[var(--gato-accent)] disabled:opacity-50 cursor-pointer"
                title="Reconnect auto-connect machines & refresh all remote sessions"
              >
                <RefreshCw
                  className={`h-3 w-3 ${syncingAll ? "animate-spin" : ""}`}
                />
                <span>Sync</span>
              </button>
            )}
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              title="Close (Esc)"
              className="liquid-glass-pill flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </header>

        {/* Scrollable Body */}
        <div className="min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
          {/* Add / Connect Form */}
          <form onSubmit={handleSubmit} className="space-y-3">
            <div className="flex items-center justify-between">
              <span className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                Add &amp; Connect Machine
              </span>
              {connectedCount > 0 && (
                <span className="font-mono text-[10.5px] text-[var(--gato-running)]">
                  {connectedCount} connected · {totalSyncedSessions}{" "}
                  {totalSyncedSessions === 1 ? "session" : "sessions"}
                </span>
              )}
            </div>

            <div className="grid grid-cols-1 gap-2 sm:grid-cols-[1.4fr_1fr]">
              <input
                ref={hostInputRef}
                type="text"
                value={hostInput}
                onChange={(e) => setHostInput(e.target.value)}
                placeholder="SSH host (e.g. gpu-box or user@host:2222)"
                aria-label="SSH host"
                className="h-9 w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 font-mono text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[rgb(var(--gato-accent-rgb)/0.6)]"
              />
              <input
                type="text"
                value={labelInput}
                onChange={(e) => setLabelInput(e.target.value)}
                placeholder="Group name / label (optional)"
                aria-label="Machine label"
                className="h-9 w-full rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-3 text-xs text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[rgb(var(--gato-accent-rgb)/0.6)]"
              />
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2">
              <label className="inline-flex select-none items-center gap-2 text-xs text-[var(--gato-dimmed)] cursor-pointer">
                <input
                  type="checkbox"
                  checked={autoConnectInput}
                  onChange={(e) => setAutoConnectInput(e.target.checked)}
                  className="h-3.5 w-3.5 rounded accent-[var(--gato-accent)] cursor-pointer"
                />
                <span>Auto-connect on launch</span>
              </label>

              <button
                type="submit"
                disabled={!hostInput.trim() || submittingNew}
                className="liquid-glass-pill inline-flex h-8 items-center gap-1.5 rounded-xl px-3.5 text-xs font-semibold transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45 cursor-pointer"
                style={{
                  backgroundColor: "rgb(var(--gato-accent-rgb) / 0.24)",
                  borderColor: "rgb(var(--gato-accent-rgb) / 0.52)",
                  color: "var(--gato-text)",
                }}
              >
                {submittingNew ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <PlugZap className="h-3.5 w-3.5" />
                )}
                <span>Connect &amp; Sync</span>
              </button>
            </div>
          </form>

          {/* Quick-Pick from ~/.ssh/config */}
          {availableSshHosts.length > 0 && (
            <section aria-label="SSH config hosts" className="space-y-2">
              <div className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
                Quick Connect from ~/.ssh/config
              </div>
              <div className="flex flex-wrap gap-1.5">
                {availableSshHosts.map((entry) => {
                  const busy = Boolean(busyHosts[entry.alias]);
                  return (
                    <button
                      key={entry.alias}
                      type="button"
                      disabled={busy}
                      onClick={() => void handleQuickConnect(entry.alias)}
                      title={
                        entry.hostname
                          ? `${entry.user ? `${entry.user}@` : ""}${entry.hostname}${entry.port ? `:${entry.port}` : ""}`
                          : entry.alias
                      }
                      className="liquid-glass-pill inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 font-mono text-[11px] text-[var(--gato-text)] transition-colors hover:border-[rgb(var(--gato-accent-rgb)/0.55)] hover:text-[var(--gato-accent)] disabled:opacity-50 cursor-pointer"
                    >
                      {busy ? (
                        <Loader2 className="h-3 w-3 animate-spin text-[var(--gato-accent)]" />
                      ) : (
                        <Plug className="h-3 w-3 text-[var(--gato-accent)]" />
                      )}
                      <span>{entry.alias}</span>
                    </button>
                  );
                })}
              </div>
            </section>
          )}

          {/* Configured Machines */}
          <section aria-label="Configured remote machines" className="space-y-2">
            <div className="font-mono text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
              Configured Machines ({machines.length})
            </div>

            {machines.length === 0 ? (
              <div className="rounded-xl border border-dashed border-[var(--glass-edge)] bg-[var(--gato-bg)] px-4 py-5 text-center">
                <p className="text-xs font-medium text-[var(--gato-text)]">
                  No remote machines connected yet
                </p>
                <p className="mt-1.5 text-[11.5px] leading-relaxed text-[var(--gato-dimmed)]">
                  Add any SSH host running <code className="font-mono text-[var(--gato-accent)]">gato</code>.
                  Gato Desktop tunnels to its daemon and automatically syncs all TUI sessions
                  into your sidebar — making GUI ↔ TUI transitions seamless.
                </p>
              </div>
            ) : (
              <div className="space-y-2">
                {machines.map((machine) => {
                  const isBusy =
                    Boolean(busyHosts[machine.host]) ||
                    machine.status === "connecting";
                  const isAutoBusy = isBusy || Boolean(busyAutoHosts[machine.host]);
                  const isConnected = machine.status === "connected";
                  const needsLogin = isNeedsLogin(machine);
                  const hasError = !needsLogin && machine.status === "error";
                  const loginCommand = `gato ssh login ${machine.host}`;
                  const lingerWarning = machine.linger_warning?.trim() || null;

                  return (
                    <div
                      key={machine.host}
                      data-testid={`remote-machine-row-${machine.host}`}
                      className="rounded-xl border border-[var(--glass-edge)] bg-[var(--gato-surface)] px-3.5 py-3 transition-colors"
                    >
                      <div className="flex items-start justify-between gap-3">
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{
                                backgroundColor: statusColor(
                                  machine.status,
                                  needsLogin
                                ),
                              }}
                              aria-hidden="true"
                            />
                            <span className="truncate text-xs font-semibold text-[var(--gato-text)]">
                              {machine.label || machine.host}
                            </span>
                            {machine.label && machine.label !== machine.host && (
                              <span className="rounded-md border border-[var(--glass-edge)] bg-[var(--gato-bg)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--gato-dimmed)]">
                                ssh:{machine.host}
                              </span>
                            )}
                            {machine.remote_hostname && (
                              <span className="font-mono text-[10px] text-[var(--gato-hint)]">
                                ({machine.remote_hostname})
                              </span>
                            )}
                          </div>

                          <div
                            className={`mt-1 flex items-center gap-1.5 text-[11px] ${
                              needsLogin
                                ? "text-[var(--gato-waiting)]"
                                : hasError
                                  ? "text-[var(--gato-error)]"
                                  : isConnected
                                    ? "text-[var(--gato-running)]"
                                    : "text-[var(--gato-dimmed)]"
                            }`}
                          >
                            {isBusy && (
                              <Loader2 className="h-3 w-3 shrink-0 animate-spin" />
                            )}
                            {needsLogin && !isBusy && (
                              <ShieldAlert className="h-3 w-3 shrink-0" />
                            )}
                            {hasError && (
                              <AlertCircle className="h-3 w-3 shrink-0" />
                            )}
                            <span className="truncate">
                              {statusSummary(machine)}
                            </span>
                          </div>
                        </div>

                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            role="switch"
                            aria-checked={machine.auto_connect}
                            aria-label={`Auto-connect ${machine.host}`}
                            title="Automatically connect & sync on app launch"
                            disabled={isAutoBusy}
                            onClick={() =>
                              void runAutoToggleForHost(
                                machine.host,
                                !machine.auto_connect
                              )
                            }
                            className={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-[10.5px] font-medium transition-colors disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer ${
                              machine.auto_connect
                                ? "border-[rgb(var(--gato-accent-rgb)/0.45)] bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)]"
                                : "border-[var(--glass-edge)] bg-transparent text-[var(--gato-hint)] hover:text-[var(--gato-text)]"
                            }`}
                          >
                            <span>Auto</span>
                          </button>

                          {isConnected ? (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={() =>
                                void runForHost(machine.host, () =>
                                  onDisconnect(machine.host)
                                )
                              }
                              className="liquid-glass-pill inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-text)] hover:text-[var(--gato-waiting)] disabled:opacity-50 cursor-pointer"
                            >
                              <Unplug className="h-3 w-3" />
                              <span>Disconnect</span>
                            </button>
                          ) : (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={() =>
                                void runForHost(machine.host, () =>
                                  onConnect(
                                    machine.host,
                                    machine.label,
                                    machine.auto_connect
                                  )
                                )
                              }
                              className="liquid-glass-pill inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-[11px] font-medium text-[var(--gato-accent)] hover:opacity-90 disabled:opacity-50 cursor-pointer"
                            >
                              {isBusy ? (
                                <Loader2 className="h-3 w-3 animate-spin" />
                              ) : (
                                <PlugZap className="h-3 w-3" />
                              )}
                              <span>Connect</span>
                            </button>
                          )}

                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() =>
                              void runForHost(machine.host, () =>
                                onRemove(machine.host)
                              )
                            }
                            aria-label={`Remove ${machine.host}`}
                            title="Remove machine"
                            className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--gato-hint)] transition-colors hover:bg-[rgb(var(--gato-error-rgb)/0.16)] hover:text-[var(--gato-error)] disabled:opacity-50 cursor-pointer"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      </div>

                      {needsLogin && (
                        <div
                          data-testid={`remote-machine-login-hint-${machine.host}`}
                          className="mt-2.5 flex items-center justify-between gap-2 rounded-lg border border-[rgb(var(--gato-waiting-rgb)/0.42)] bg-[rgb(var(--gato-waiting-rgb)/0.1)] px-2.5 py-1.5 text-[11px] text-[var(--gato-waiting)]"
                        >
                          <div className="min-w-0 leading-snug">
                            <span>Authenticate in a terminal: </span>
                            <code className="rounded bg-[var(--gato-bg)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--gato-text)]">
                              {loginCommand}
                            </code>
                            <span className="ml-1.5 text-[10.5px] opacity-85">
                              (auto-reconnects once signed in)
                            </span>
                          </div>
                          <button
                            type="button"
                            onClick={() => handleCopyLoginCommand(machine.host)}
                            aria-label={`Copy login command for ${machine.host}`}
                            title={`Copy: ${loginCommand}`}
                            className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-[rgb(var(--gato-waiting-rgb)/0.45)] bg-[var(--gato-bg)] px-2 font-mono text-[10px] text-[var(--gato-waiting)] transition-opacity hover:opacity-90 cursor-pointer"
                          >
                            {copiedLoginHost === machine.host ? (
                              <>
                                <Check className="h-3 w-3" />
                                <span>Copied</span>
                              </>
                            ) : (
                              <>
                                <Copy className="h-3 w-3" />
                                <span>Copy</span>
                              </>
                            )}
                          </button>
                        </div>
                      )}

                      {lingerWarning && (
                        <div
                          data-testid={`remote-machine-linger-warning-${machine.host}`}
                          className="mt-2 flex items-start gap-2 rounded-lg border border-[rgb(var(--gato-waiting-rgb)/0.38)] bg-[rgb(var(--gato-waiting-rgb)/0.08)] px-2.5 py-1.5 text-[11px] leading-snug text-[var(--gato-waiting)]"
                        >
                          <AlertTriangle
                            className="mt-0.5 h-3.5 w-3.5 shrink-0"
                            aria-hidden="true"
                          />
                          <span className="min-w-0 break-words">
                            {lingerWarning}
                          </span>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
