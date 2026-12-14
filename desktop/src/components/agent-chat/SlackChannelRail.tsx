import { memo, useMemo, useState } from "react";
import {
  ArrowLeftRight,
  ExternalLink,
  GitBranch,
  Hash,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import { getToolIconPath } from "../../lib/uiTypes";
import {
  isWorkingStatus,
  senderInitial,
  statusDotColor,
} from "./helpers";
import type {
  ChannelSelection,
  EnrichedPeer,
  GroupChannelSummary,
} from "./types";

interface SlackChannelRailProps {
  profile: string;
  peers: EnrichedPeer[];
  groups: GroupChannelSummary[];
  activePeerCount: number;
  loading: boolean;
  selectedChannel: ChannelSelection;
  unreadByChannel: Record<string, number>;
  latestSnippetByPeer: Map<string, string>;
  liveSessionIds: Set<string>;
  compact: boolean;
  onSelectChannel: (channel: ChannelSelection) => void;
  onSelectSession: (sessionId: string) => void;
  onOpenAskAgent?: () => void;
}

export const SlackChannelRail = memo(function SlackChannelRail({
  profile,
  peers,
  groups,
  activePeerCount,
  loading,
  selectedChannel,
  unreadByChannel,
  latestSnippetByPeer,
  liveSessionIds,
  compact,
  onSelectChannel,
  onSelectSession,
  onOpenAskAgent,
}: SlackChannelRailProps) {
  const [railQuery, setRailQuery] = useState("");

  const normalizedQuery = railQuery.trim().toLowerCase();

  const filteredGroups = useMemo(() => {
    if (!normalizedQuery) return groups;
    return groups.filter((g) => g.name.toLowerCase().includes(normalizedQuery));
  }, [groups, normalizedQuery]);

  const filteredPeers = useMemo(() => {
    if (!normalizedQuery) return peers;
    return peers.filter((p) => {
      const hay = `${p.title} ${p.tool} ${p.branch ?? ""} ${p.group} ${p.status}`.toLowerCase();
      return hay.includes(normalizedQuery);
    });
  }, [peers, normalizedQuery]);

  const anyPeerWorking = useMemo(
    () => peers.some((p) => isWorkingStatus(p.status) || p.chatActive),
    [peers],
  );

  const allUnread = unreadByChannel.all ?? 0;
  const isAllSelected = selectedChannel.kind === "all";

  return (
    <aside
      aria-label="Agent chat channels and direct messages"
      data-testid="agent-chat-rail"
      className={`flex shrink-0 flex-col border-r border-[var(--glass-edge)] bg-[var(--gato-sidebar-bg)] ${
        compact ? "w-[180px]" : "w-[214px]"
      }`}
    >
      {/* Workspace Header */}
      <div className="shrink-0 border-b border-[var(--glass-edge)] px-3 py-2.5">
        <div className="flex items-center gap-2">
          <div className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-[rgb(var(--gato-accent-rgb)/0.16)] text-[var(--gato-accent)] ring-1 ring-[rgb(var(--gato-accent-rgb)/0.3)]">
            <Sparkles className="h-3.5 w-3.5" aria-hidden="true" />
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5">
              <span className="truncate text-xs font-semibold tracking-tight text-[var(--gato-text)]">
                Agent Hub
              </span>
              {profile && (
                <span className="shrink-0 rounded bg-[var(--gato-surface)] px-1 py-[1px] font-mono text-[9.5px] text-[var(--gato-dimmed)] border border-[var(--gato-border-subtle)]">
                  {profile}
                </span>
              )}
            </div>
            <p
              className="flex items-center gap-1.5 text-[10.5px] text-[var(--gato-dimmed)]"
              data-testid="agent-chat-peer-count"
            >
              <span
                className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                  anyPeerWorking ? "animate-pulse" : ""
                }`}
                style={{
                  backgroundColor:
                    activePeerCount > 0
                      ? "var(--gato-running)"
                      : "var(--gato-idle)",
                }}
              />
              <span className="truncate">
                {loading && peers.length === 0
                  ? "Loading peers…"
                  : `${activePeerCount} active peer${activePeerCount === 1 ? "" : "s"}`}
              </span>
            </p>
          </div>
        </div>

        {/* Compact Rail Filter */}
        {peers.length > 3 && (
          <div className="relative mt-2 flex items-center">
            <Search className="pointer-events-none absolute left-2 h-3 w-3 text-[var(--gato-hint)]" />
            <input
              type="text"
              value={railQuery}
              onChange={(e) => setRailQuery(e.target.value)}
              placeholder="Filter agents…"
              aria-label="Filter channels and agents"
              className="h-6 w-full rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-input-bg)] pl-6 pr-5 text-[11px] text-[var(--gato-text)] placeholder:text-[var(--gato-hint)] outline-none focus:border-[var(--gato-accent)]"
            />
            {railQuery && (
              <button
                type="button"
                onClick={() => setRailQuery("")}
                aria-label="Clear rail filter"
                className="absolute right-1.5 rounded text-[var(--gato-dimmed)] hover:text-[var(--gato-text)] cursor-pointer"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
        )}
      </div>

      {/* Scrollable Channels & Direct Messages */}
      <div
        role="tablist"
        aria-label="Filter messages by peer"
        aria-orientation="vertical"
        className="gato-chat-scroll min-h-0 flex-1 overflow-y-auto px-2 py-2 space-y-3"
      >
        {/* Channels Section */}
        <section aria-label="Channels">
          <div className="px-2 pb-1 text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
            Channels
          </div>
          <div className="space-y-0.5">
            <button
              type="button"
              role="tab"
              aria-selected={isAllSelected}
              data-testid="slack-channel-all"
              data-channel-key="all"
              onClick={() => onSelectChannel({ kind: "all" })}
              className={`flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                isAllSelected
                  ? "bg-[var(--gato-active-bg)] font-semibold text-[var(--gato-text)]"
                  : allUnread > 0
                    ? "font-semibold text-[var(--gato-text)] hover:bg-[var(--gato-hover)]"
                    : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
              }`}
            >
              <Hash
                className={`h-3.5 w-3.5 shrink-0 ${
                  isAllSelected
                    ? "text-[var(--gato-accent)]"
                    : "text-[var(--gato-hint)]"
                }`}
                aria-hidden="true"
              />
              <span className="min-w-0 flex-1 truncate">all-agents</span>
              {anyPeerWorking && allUnread === 0 && (
                <span
                  className="h-1.5 w-1.5 shrink-0 rounded-full animate-pulse"
                  style={{ backgroundColor: "var(--gato-running)" }}
                  title="Agents active"
                />
              )}
              {allUnread > 0 && (
                <span
                  data-testid="channel-unread-all"
                  aria-label={`${allUnread} unread`}
                  className="shrink-0 rounded-full bg-[var(--gato-accent)] px-1.5 py-[1px] font-mono text-[10px] font-semibold leading-tight text-[var(--gato-bg)] tabular-nums"
                >
                  {allUnread > 99 ? "99+" : allUnread}
                </span>
              )}
            </button>

            {filteredGroups.map((group) => {
              const gKey = `group:${group.name}`;
              const active =
                selectedChannel.kind === "group" &&
                selectedChannel.groupName === group.name;
              const unread = unreadByChannel[gKey] ?? 0;
              return (
                <button
                  key={group.name}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  data-testid={`slack-channel-group-${group.name}`}
                  data-channel-key={gKey}
                  onClick={() =>
                    onSelectChannel({ kind: "group", groupName: group.name })
                  }
                  className={`flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors cursor-pointer ${
                    active
                      ? "bg-[var(--gato-active-bg)] font-semibold text-[var(--gato-text)]"
                      : unread > 0
                        ? "font-semibold text-[var(--gato-text)] hover:bg-[var(--gato-hover)]"
                        : "text-[var(--gato-dimmed)] hover:bg-[var(--gato-hover)] hover:text-[var(--gato-text)]"
                  }`}
                >
                  <Hash
                    className={`h-3.5 w-3.5 shrink-0 ${
                      active
                        ? "text-[var(--gato-branch)]"
                        : "text-[var(--gato-hint)]"
                    }`}
                    aria-hidden="true"
                  />
                  <span className="min-w-0 flex-1 truncate">{group.name}</span>
                  {unread > 0 ? (
                    <span
                      data-testid={`channel-unread-${gKey}`}
                      aria-label={`${unread} unread`}
                      className="shrink-0 rounded-full bg-[var(--gato-accent)] px-1.5 py-[1px] font-mono text-[10px] font-semibold leading-tight text-[var(--gato-bg)] tabular-nums"
                    >
                      {unread > 99 ? "99+" : unread}
                    </span>
                  ) : (
                    group.memberCount > 0 && (
                      <span className="shrink-0 font-mono text-[10px] text-[var(--gato-hint)]">
                        {group.memberCount}
                      </span>
                    )
                  )}
                </button>
              );
            })}
          </div>
        </section>

        {/* Direct Messages Section */}
        <section aria-label="Direct Messages">
          <div className="flex items-center justify-between px-2 pb-1">
            <span className="text-[10px] font-semibold uppercase tracking-wider text-[var(--gato-hint)]">
              Direct Messages
            </span>
            <span className="font-mono text-[10px] text-[var(--gato-hint)]">
              {peers.length}
            </span>
          </div>

          {filteredPeers.length === 0 ? (
            <p className="px-2 py-2 text-[11px] text-[var(--gato-hint)]">
              {peers.length === 0 ? "No active agents yet." : "No matching agents."}
            </p>
          ) : (
            <div className="space-y-0.5">
              {filteredPeers.map((peer) => {
                const dmKey = `dm:${peer.id}`;
                const active =
                  selectedChannel.kind === "dm" &&
                  selectedChannel.peerId === peer.id;
                const unread = unreadByChannel[dmKey] ?? 0;
                const iconPath = getToolIconPath(peer.tool);
                const working = isWorkingStatus(peer.status);
                const canJump = liveSessionIds.has(peer.id);
                const planTitle = peer.planSummary?.current_step_title;
                const snippet = latestSnippetByPeer.get(peer.id);

                return (
                  <div
                    key={peer.id}
                    className={`group/dm relative flex items-center rounded-lg transition-colors ${
                      active
                        ? "bg-[var(--gato-active-bg)]"
                        : "hover:bg-[var(--gato-hover)]"
                    }`}
                  >
                    <button
                      type="button"
                      role="tab"
                      aria-selected={active}
                      aria-label={`${peer.title} (${peer.tool} · ${peer.status})${
                        unread > 0 ? ` · ${unread} unread` : ""
                      }`}
                      data-testid={`slack-dm-${peer.id}`}
                      data-channel-key={dmKey}
                      onClick={() =>
                        onSelectChannel({ kind: "dm", peerId: peer.id })
                      }
                      title={`${peer.title} · ${peer.tool} · ${peer.status}${
                        peer.branch ? ` · ${peer.branch}` : ""
                      }`}
                      className="flex min-w-0 flex-1 items-start gap-2 px-2 py-1.5 text-left cursor-pointer"
                    >
                      {/* Avatar + Live Status Dot */}
                      <span className="relative mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)]">
                        {iconPath ? (
                          <img
                            src={iconPath}
                            alt=""
                            className="h-3.5 w-3.5 rounded-sm object-contain"
                          />
                        ) : (
                          <span className="font-mono text-[10px] font-semibold text-[var(--gato-dimmed)]">
                            {senderInitial(peer.title, peer.tool, peer.id)}
                          </span>
                        )}
                        <span
                          data-testid={`peer-status-dot-${peer.id}`}
                          data-peer-status={peer.status}
                          className={`absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full ring-2 ring-[var(--gato-sidebar-bg)] ${
                            working ? "animate-pulse" : ""
                          }`}
                          style={{
                            backgroundColor: statusDotColor(peer.status),
                          }}
                        />
                      </span>

                      {/* Name + Branch / Task Subtitle */}
                      <span className="min-w-0 flex-1">
                        <span className="flex items-center gap-1">
                          <span
                            className={`truncate text-xs leading-tight ${
                              active || unread > 0
                                ? "font-semibold text-[var(--gato-text)]"
                                : "font-medium text-[var(--gato-text)]"
                            }`}
                          >
                            {peer.title}
                          </span>
                          <span className="shrink-0 font-mono text-[9.5px] text-[var(--gato-hint)]">
                            {peer.tool}
                          </span>
                        </span>
                        <span
                          className={`mt-0.5 flex items-center gap-1 truncate text-[10.5px] leading-tight ${
                            planTitle
                              ? "text-[var(--gato-running)]"
                              : "text-[var(--gato-dimmed)]"
                          }`}
                        >
                          {planTitle ? (
                            <span className="truncate">{planTitle}</span>
                          ) : snippet ? (
                            <span className="truncate">{snippet}</span>
                          ) : peer.branch ? (
                            <>
                              <GitBranch
                                className="h-2.5 w-2.5 shrink-0 text-[var(--gato-branch)]"
                                aria-hidden="true"
                              />
                              <span className="truncate font-mono text-[10px]">
                                {peer.branch}
                              </span>
                            </>
                          ) : (
                            <span className="truncate">{peer.status}</span>
                          )}
                        </span>
                      </span>

                      {/* Human Unread Pill */}
                      {unread > 0 && (
                        <span
                          data-testid={`channel-unread-dm-${peer.id}`}
                          aria-label={`${unread} unread`}
                          className="mt-0.5 shrink-0 rounded-full bg-[var(--gato-unread)] px-1.5 py-[1px] font-mono text-[10px] font-semibold leading-tight text-[var(--gato-bg)] tabular-nums"
                        >
                          {unread > 99 ? "99+" : unread}
                        </span>
                      )}
                    </button>

                    {/* Quick Jump-to-Session hover action */}
                    {canJump && (
                      <button
                        type="button"
                        onClick={(event) => {
                          event.stopPropagation();
                          onSelectSession(peer.id);
                        }}
                        title={`Focus ${peer.title} in main stage`}
                        aria-label={`Focus ${peer.title}`}
                        className={`mr-1 flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-[var(--gato-dimmed)] transition-opacity hover:bg-[var(--gato-surface)] hover:text-[var(--gato-accent)] cursor-pointer ${
                          active
                            ? "opacity-90"
                            : "opacity-0 group-hover/dm:opacity-100 focus:opacity-100"
                        }`}
                      >
                        <ExternalLink className="h-3 w-3" />
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>

      {/* Optional Agent-to-Agent Handoff Footer */}
      {onOpenAskAgent && peers.length >= 2 && (
        <div className="shrink-0 border-t border-[var(--glass-edge)] p-2">
          <button
            type="button"
            onClick={onOpenAskAgent}
            className="flex w-full items-center justify-center gap-1.5 rounded-lg border border-[var(--gato-border-subtle)] bg-[var(--gato-surface)] px-2.5 py-1.5 text-[11px] font-medium text-[var(--gato-dimmed)] transition-colors hover:border-[var(--gato-accent)] hover:text-[var(--gato-text)] cursor-pointer"
          >
            <ArrowLeftRight className="h-3 w-3 text-[var(--gato-accent)]" />
            <span>Handoff (A → B)</span>
          </button>
        </div>
      )}
    </aside>
  );
});
