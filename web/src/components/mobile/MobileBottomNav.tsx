import { memo } from "react";
import { Bell, Home, MessageSquare, Search } from "lucide-react";

export type MobileTab = "home" | "hub" | "activity";

export interface MobileBottomNavProps {
  activeTab: MobileTab;
  onSelectTab: (tab: MobileTab) => void;
  onOpenSearch: () => void;
  hubUnreadCount: number;
  activityBadgeCount: number;
  activityUrgent?: boolean;
  showHub?: boolean;
  hidden?: boolean;
}

function formatBadge(count: number): string {
  return count > 99 ? "99+" : String(count);
}

/**
 * Slack-style iOS bottom tab bar for `< 768px` viewports.
 * Hidden while inside an active conversation, drilled into an Agent Chat,
 * or while the soft keyboard is raised.
 */
export const MobileBottomNav = memo(function MobileBottomNav({
  activeTab,
  onSelectTab,
  onOpenSearch,
  hubUnreadCount,
  activityBadgeCount,
  activityUrgent = false,
  showHub = true,
  hidden = false,
}: MobileBottomNavProps) {
  if (hidden) return null;

  const itemBase =
    "mobile-tap relative flex flex-1 min-h-[48px] flex-col items-center justify-center gap-0.5 pt-1.5 pb-0.5 text-[11px] leading-tight transition-colors duration-100 active:scale-[0.96] cursor-pointer select-none";

  return (
    <nav
      aria-label="Primary mobile navigation"
      data-testid="mobile-bottom-nav"
      className="md:hidden shrink-0 mobile-bottom-nav z-30 flex items-stretch px-1.5"
    >
      <button
        type="button"
        onClick={() => onSelectTab("home")}
        aria-current={activeTab === "home" ? "page" : undefined}
        data-testid="mobile-tab-home"
        className={`${itemBase} ${activeTab === "home" ? "text-brand-400 font-semibold" : "text-text-dim hover:text-text-secondary"}`}
      >
        <span
          className={`relative flex h-7 w-11 items-center justify-center rounded-full transition-colors ${
            activeTab === "home" ? "bg-brand-500/15" : ""
          }`}
        >
          <Home className="h-[20px] w-[20px]" strokeWidth={activeTab === "home" ? 2.25 : 1.8} aria-hidden="true" />
        </span>
        <span>Home</span>
      </button>

      {showHub && (
        <button
          type="button"
          onClick={() => onSelectTab("hub")}
          aria-current={activeTab === "hub" ? "page" : undefined}
          aria-label={hubUnreadCount > 0 ? `Chats, ${hubUnreadCount} unread` : "Agent Chats"}
          data-testid="mobile-tab-hub"
          className={`${itemBase} ${activeTab === "hub" ? "text-brand-400 font-semibold" : "text-text-dim hover:text-text-secondary"}`}
        >
          <span
            className={`relative flex h-7 w-11 items-center justify-center rounded-full transition-colors ${
              activeTab === "hub" ? "bg-brand-500/15" : ""
            }`}
          >
            <MessageSquare
              className="h-[20px] w-[20px]"
              strokeWidth={activeTab === "hub" ? 2.25 : 1.8}
              aria-hidden="true"
            />
            {hubUnreadCount > 0 && (
              <span
                data-testid="mobile-tab-hub-badge"
                className="absolute -right-0.5 -top-0.5 min-w-[18px] h-[18px] px-1 rounded-full bg-brand-500 text-text-on-brand text-[10px] font-bold leading-[18px] text-center tabular-nums shadow-sm"
              >
                {formatBadge(hubUnreadCount)}
              </span>
            )}
          </span>
          <span>Chats</span>
        </button>
      )}

      <button
        type="button"
        onClick={() => onSelectTab("activity")}
        aria-current={activeTab === "activity" ? "page" : undefined}
        aria-label={activityBadgeCount > 0 ? `Activity, ${activityBadgeCount} items` : "Activity"}
        data-testid="mobile-tab-activity"
        className={`${itemBase} ${activeTab === "activity" ? "text-brand-400 font-semibold" : "text-text-dim hover:text-text-secondary"}`}
      >
        <span
          className={`relative flex h-7 w-11 items-center justify-center rounded-full transition-colors ${
            activeTab === "activity" ? "bg-brand-500/15" : ""
          }`}
        >
          <Bell className="h-[20px] w-[20px]" strokeWidth={activeTab === "activity" ? 2.25 : 1.8} aria-hidden="true" />
          {activityBadgeCount > 0 && (
            <span
              data-testid="mobile-tab-activity-badge"
              className={`absolute -right-0.5 -top-0.5 min-w-[18px] h-[18px] px-1 rounded-full text-[10px] font-bold leading-[18px] text-center tabular-nums shadow-sm ${
                activityUrgent ? "bg-status-waiting text-surface-950" : "bg-status-unread text-surface-950"
              }`}
            >
              {formatBadge(activityBadgeCount)}
            </span>
          )}
        </span>
        <span>Activity</span>
      </button>

      <button
        type="button"
        onClick={onOpenSearch}
        aria-label="Search sessions and commands"
        data-testid="mobile-tab-search"
        className={`${itemBase} text-text-dim hover:text-text-secondary`}
      >
        <span className="relative flex h-7 w-11 items-center justify-center rounded-full">
          <Search className="h-[20px] w-[20px]" strokeWidth={1.8} aria-hidden="true" />
        </span>
        <span>Search</span>
      </button>
    </nav>
  );
});
