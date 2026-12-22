// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

const mockKeyboard = vi.hoisted(() => ({
  isMobile: true,
  keyboardOpen: false,
  keyboardHeight: 0,
  viewportHeight: 844,
  viewportOffsetTop: 0,
  iosPwaAccessoryOverlap: false,
}));

vi.mock("../../../hooks/useMobileKeyboard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../hooks/useMobileKeyboard")>();
  return {
    ...actual,
    useMobileKeyboard: () => mockKeyboard,
  };
});

vi.mock("../../../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../lib/api")>();
  return {
    ...actual,
    fetchAgents: vi.fn().mockResolvedValue([]),
    fetchGroups: vi.fn().mockResolvedValue([]),
    fetchDockerStatus: vi.fn().mockResolvedValue({ available: false }),
    fetchProfiles: vi.fn().mockResolvedValue([{ name: "default", is_default: true }]),
    fetchPlugins: vi.fn().mockResolvedValue({ plugins: [], load_errors: [] }),
    fetchSettings: vi.fn().mockResolvedValue({}),
    getSettingsSchema: vi.fn().mockResolvedValue([]),
    fetchIsGitRepo: vi.fn().mockResolvedValue(false),
    fetchThemes: vi.fn().mockResolvedValue([]),
  };
});

import { MobileSwipeDrawer } from "../MobileSwipeDrawer";
import { CommandPalette } from "../../command-palette/CommandPalette";
import { SessionWizard } from "../../session-wizard/SessionWizard";
import { MobileThreadSheet } from "../../agent-chat/MobileThreadSheet";
import { MobileChatTimeline } from "../../agent-chat/MobileChatTimeline";
import { SettingsView } from "../../SettingsView";
import type { SessionResponse } from "../../../lib/types";
import type { ChatMessage } from "../../../lib/api";

afterEach(() => {
  cleanup();
  mockKeyboard.isMobile = true;
  mockKeyboard.keyboardOpen = false;
  mockKeyboard.keyboardHeight = 0;
  mockKeyboard.viewportHeight = 844;
  mockKeyboard.viewportOffsetTop = 0;
  mockKeyboard.iosPwaAccessoryOverlap = false;
});

function makeSession(overrides: Partial<SessionResponse> = {}): SessionResponse {
  return {
    id: "sess-1",
    title: "API refactor",
    project_path: "/home/dev/repo",
    group_path: "dev",
    tool: "claude",
    status: "Running",
    yolo_mode: false,
    created_at: new Date().toISOString(),
    last_accessed_at: new Date().toISOString(),
    last_error: null,
    branch: "main",
    main_repo_path: "/home/dev/repo",
    is_sandboxed: false,
    has_terminal: true,
    profile: "default",
    workspace_repos: [],
    ...overrides,
  } as SessionResponse;
}

function makeChatMessage(overrides: Partial<ChatMessage> = {}): ChatMessage {
  return {
    seq: 1,
    ts: new Date().toISOString(),
    from_id: "agent-1",
    from_title: "Agent One",
    from_tool: "claude",
    to_id: null,
    to_group: null,
    to_title: "#all-agents",
    reply_to: null,
    kind: "broadcast",
    body: "Ready for review",
    delivered: true,
    ...overrides,
  };
}

function touchGesture(el: HTMLElement, start: { x: number; y: number }, move: { x: number; y: number }) {
  fireEvent.touchStart(el, { touches: [{ clientX: start.x, clientY: start.y }] });
  fireEvent.touchMove(el, { touches: [{ clientX: move.x, clientY: move.y }] });
  fireEvent.touchEnd(el, { changedTouches: [{ clientX: move.x, clientY: move.y }] });
}

describe("Track 2: One-handed bottom-anchored sheets, drawer, hub & settings", () => {
  describe("MobileSwipeDrawer bottom-anchored thumb dock", () => {
    it("places filter input, nav tiles, and + New / Search / Settings inside the bottom thumb dock", () => {
      const onNewSession = vi.fn();
      const onOpenChange = vi.fn();
      render(
        <MobileSwipeDrawer
          open
          onOpenChange={onOpenChange}
          swipeEnabled
          sessions={[makeSession()]}
          activeSessionId="sess-1"
          activeTab="home"
          hubUnreadCount={2}
          activityBadgeCount={1}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={onNewSession}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      const dock = screen.getByTestId("mobile-drawer-thumb-dock");
      expect(dock.contains(screen.getByTestId("mobile-drawer-filter"))).toBe(true);
      expect(dock.contains(screen.getByTestId("mobile-drawer-new-session"))).toBe(true);
      const chatsTile = screen.getByTestId("mobile-drawer-nav-hub");
      expect(dock.contains(chatsTile)).toBe(true);
      expect(chatsTile.textContent).toContain("Chats");
      expect(chatsTile.getAttribute("aria-label")).toBe("Chats, 2 unread");
      expect(screen.getByTestId("mobile-swipe-drawer-close")).toBeTruthy();

      fireEvent.click(screen.getByTestId("mobile-drawer-new-session"));
      expect(onOpenChange).toHaveBeenCalledWith(false);
      expect(onNewSession).toHaveBeenCalledOnce();
    });

    it("makes the ✦ N pill on drawer rows directly tappable to open that agent's chats without opening the session", () => {
      const onOpenChange = vi.fn();
      const onSelectSession = vi.fn();
      const onOpenAgentChat = vi.fn();
      const sessions = [
        makeSession({ id: "vr-1", title: "vision-racing", chat_unread: 2, created_at: "2026-04-01T12:00:00Z" }),
        makeSession({ id: "vr-2", title: "clean-agent", chat_unread: 0, created_at: "2026-04-01T11:00:00Z" }),
      ];

      render(
        <MobileSwipeDrawer
          open
          onOpenChange={onOpenChange}
          swipeEnabled
          sessions={sessions}
          activeSessionId="vr-2"
          activeTab="home"
          hubUnreadCount={2}
          activityBadgeCount={0}
          onSelectSession={onSelectSession}
          onSelectTab={vi.fn()}
          onOpenAgentChat={onOpenAgentChat}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      const pills = screen.getAllByTestId("mobile-drawer-chat-pill");
      expect(pills).toHaveLength(1);
      expect(pills[0]!.textContent).toBe("2");

      fireEvent.click(pills[0]!);
      expect(onOpenChange).toHaveBeenCalledWith(false);
      expect(onOpenAgentChat).toHaveBeenCalledWith("vr-1");
      expect(onSelectSession).not.toHaveBeenCalled();

      // Tapping the rest of the row opens the session normally.
      fireEvent.click(screen.getByText("vision-racing"));
      expect(onSelectSession).toHaveBeenCalledWith("vr-1");
    });

    it("hides nav tiles and footer action row while soft keyboard is raised for filtering", () => {
      mockKeyboard.keyboardOpen = true;
      render(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={[makeSession()]}
          activeSessionId="sess-1"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      expect(screen.getByTestId("mobile-drawer-filter")).toBeTruthy();
      expect(screen.queryByTestId("mobile-drawer-new-session")).toBeNull();
    });

    it("keeps active channels in a strictly fixed order when status, unread, chat_unread, urgent, or last_activity change", () => {
      const baseSessions = [
        makeSession({
          id: "sess-oldest",
          title: "Oldest channel",
          status: "Idle",
          created_at: "2026-04-01T10:00:00Z",
          last_accessed_at: "2026-04-01T10:05:00Z",
          idle_entered_at: "2026-04-01T10:05:00Z",
          unread: false,
          chat_unread: 0,
        }),
        makeSession({
          id: "sess-middle",
          title: "Middle channel",
          status: "Running",
          created_at: "2026-04-01T11:00:00Z",
          last_accessed_at: "2026-04-01T11:05:00Z",
          unread: false,
          chat_unread: 0,
        }),
        makeSession({
          id: "sess-newest",
          title: "Newest channel",
          status: "Idle",
          created_at: "2026-04-01T12:00:00Z",
          last_accessed_at: "2026-04-01T12:01:00Z",
          unread: false,
          chat_unread: 0,
        }),
      ];

      const rowOrder = () =>
        screen.getAllByTestId("mobile-drawer-session-row").map((el) => el.getAttribute("data-session-id"));

      const { rerender } = render(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={baseSessions}
          activeSessionId="sess-middle"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      // Fixed newest-first creation order, unaffected by Middle being Running.
      expect(rowOrder()).toEqual(["sess-newest", "sess-middle", "sess-oldest"]);

      // Mutate Oldest -> Waiting + unread + chat_unread + urgent + freshest last_accessed_at,
      // and flip Middle -> Idle and Newest -> Running: order MUST NOT move at all.
      const mutatedSessions = [
        {
          ...baseSessions[0]!,
          status: "Waiting" as const,
          unread: true,
          chat_unread: 4,
          urgent: true,
          last_accessed_at: "2026-04-01T15:00:00Z",
          idle_entered_at: "2026-04-01T15:00:00Z",
        },
        {
          ...baseSessions[1]!,
          status: "Idle" as const,
          unread: true,
          last_accessed_at: "2026-04-01T14:00:00Z",
        },
        {
          ...baseSessions[2]!,
          status: "Running" as const,
          unread: false,
          chat_unread: 0,
          last_accessed_at: "2026-04-01T12:01:00Z",
        },
      ];

      rerender(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={mutatedSessions}
          activeSessionId="sess-oldest"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      expect(rowOrder()).toEqual(["sess-newest", "sess-middle", "sess-oldest"]);

      // Transition Oldest -> Running and Newest -> Waiting: still exact same slots.
      const secondMutation = [
        { ...mutatedSessions[0]!, status: "Running" as const, unread: false, chat_unread: 0 },
        { ...mutatedSessions[1]!, status: "Starting" as const, last_accessed_at: "2026-04-01T16:00:00Z" },
        { ...mutatedSessions[2]!, status: "Waiting" as const, unread: true, chat_unread: 2 },
      ];

      rerender(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={secondMutation}
          activeSessionId="sess-newest"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      expect(rowOrder()).toEqual(["sess-newest", "sess-middle", "sess-oldest"]);
    });

    it("respects explicit pinned and workspaceOrdering without reshuffling on activity or stopped last_accessed_at", () => {
      const sessions = [
        makeSession({
          id: "sess-a",
          title: "Alpha",
          branch: "feat/a",
          status: "Idle",
          created_at: "2026-04-01T10:00:00Z",
          last_accessed_at: "2026-04-01T10:00:00Z",
        }),
        makeSession({
          id: "sess-b",
          title: "Beta",
          branch: "feat/b",
          status: "Waiting",
          unread: true,
          chat_unread: 3,
          created_at: "2026-04-01T12:00:00Z",
          last_accessed_at: "2026-04-01T15:00:00Z",
        }),
        makeSession({
          id: "sess-pinned",
          title: "Pinned",
          branch: "feat/pin",
          status: "Idle",
          pinned_at: "2026-04-01T09:00:00Z",
          created_at: "2026-04-01T09:00:00Z",
          last_accessed_at: "2026-04-01T09:00:00Z",
        }),
        makeSession({
          id: "sess-stop-old",
          title: "Stopped old",
          branch: "feat/stop-old",
          status: "Stopped",
          created_at: "2026-04-01T08:00:00Z",
          last_accessed_at: "2026-04-01T16:00:00Z",
        }),
        makeSession({
          id: "sess-stop-new",
          title: "Stopped new",
          branch: "feat/stop-new",
          status: "Error",
          created_at: "2026-04-01T11:00:00Z",
          last_accessed_at: "2026-04-01T11:00:00Z",
        }),
      ];

      render(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={sessions}
          workspaceOrdering={["/home/dev/repo::feat/a", "/home/dev/repo::feat/b"]}
          activeSessionId="sess-a"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      // Pinned stays first; manual workspaceOrdering keeps Alpha ahead of Waiting+unread Beta.
      expect(
        screen.getAllByTestId("mobile-drawer-session-row").map((el) => el.getAttribute("data-session-id")),
      ).toEqual(["sess-pinned", "sess-a", "sess-b"]);

      // Expand Stopped & Errors: newest-created stays ahead of older-created with newer last_accessed_at.
      fireEvent.click(screen.getByText(/Stopped & Errors/));
      expect(
        screen.getAllByTestId("mobile-drawer-session-row").map((el) => el.getAttribute("data-session-id")),
      ).toEqual(["sess-stop-new", "sess-stop-old", "sess-pinned", "sess-a", "sess-b"]);
    });

    it("renders deterministic per-machine remote sections, scopes workspaceOrdering per machine, filters by host, and never reshuffles on activity", () => {
      const baseSessions = [
        makeSession({
          id: "local-a",
          title: "Local alpha",
          project_path: "/home/dev/repo",
          main_repo_path: "/home/dev/repo",
          branch: "main",
          status: "Idle",
          created_at: "2026-04-01T10:00:00Z",
          last_accessed_at: "2026-04-01T10:00:00Z",
        }),
        makeSession({
          id: "remote::p16::old",
          title: "P16 older",
          project_path: "/home/dev/repo",
          main_repo_path: "/home/dev/repo",
          branch: "main",
          status: "Idle",
          created_at: "2026-04-01T09:00:00Z",
          last_accessed_at: "2026-04-01T09:00:00Z",
          remote_machine_host: "p16",
          remote_machine_label: "p16",
          remote_session_id: "old",
        }),
        makeSession({
          id: "remote::p16::new",
          title: "P16 newer",
          project_path: "/home/dev/other",
          main_repo_path: "/home/dev/other",
          branch: "feat/gpu",
          status: "Running",
          created_at: "2026-04-01T12:00:00Z",
          last_accessed_at: "2026-04-01T12:00:00Z",
          remote_machine_host: "p16",
          remote_machine_label: "p16",
          remote_session_id: "new",
        }),
        makeSession({
          id: "remote::alpha-box::s1",
          title: "Alpha box task",
          project_path: "/home/dev/repo",
          main_repo_path: "/home/dev/repo",
          branch: "main",
          status: "Idle",
          created_at: "2026-04-01T08:00:00Z",
          remote_machine_host: "alpha-box",
          remote_machine_label: "alpha-box",
          remote_session_id: "s1",
        }),
      ];

      const rowOrder = () =>
        screen.getAllByTestId("mobile-drawer-session-row").map((el) => el.getAttribute("data-session-id"));

      const { rerender } = render(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={baseSessions}
          // Local workspaceOrdering for /home/dev/repo::main must NOT pull remote::p16::old ahead of remote::p16::new.
          workspaceOrdering={["/home/dev/repo::main"]}
          activeSessionId="local-a"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );

      // Remote machine sections are rendered separately in deterministic alphabetical order: alpha-box, then p16.
      const remoteSections = screen.getAllByTestId("mobile-drawer-remote-section");
      expect(remoteSections.map((el) => el.getAttribute("data-remote-machine"))).toEqual(["alpha-box", "p16"]);

      // Local first, then alpha-box, then p16 (newest-created ahead of older-created even though older shares local path).
      expect(rowOrder()).toEqual(["local-a", "remote::alpha-box::s1", "remote::p16::new", "remote::p16::old"]);

      // Compact machine pill renders on remote drawer rows and not on local row.
      const badges = screen.getAllByTestId("mobile-drawer-remote-badge");
      expect(badges.map((b) => b.textContent)).toEqual(["alpha-box", "p16", "p16"]);

      // Mutating remote::p16::old to Waiting + unread + chat_unread + freshest last_accessed_at MUST NOT reshuffle sections or rows.
      const mutated = [
        baseSessions[0]!,
        {
          ...baseSessions[1]!,
          status: "Waiting" as const,
          unread: true,
          chat_unread: 5,
          urgent: true,
          last_accessed_at: "2026-04-01T18:00:00Z",
        },
        { ...baseSessions[2]!, status: "Idle" as const, last_accessed_at: "2026-04-01T12:00:00Z" },
        baseSessions[3]!,
      ];
      rerender(
        <MobileSwipeDrawer
          open
          onOpenChange={vi.fn()}
          swipeEnabled
          sessions={mutated}
          workspaceOrdering={["/home/dev/repo::main"]}
          activeSessionId="remote::p16::old"
          activeTab="home"
          hubUnreadCount={0}
          activityBadgeCount={0}
          onSelectSession={vi.fn()}
          onSelectTab={vi.fn()}
          onNewSession={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenSearch={vi.fn()}
        />,
      );
      expect(rowOrder()).toEqual(["local-a", "remote::alpha-box::s1", "remote::p16::new", "remote::p16::old"]);

      // Filtering by remote machine host/label narrows cleanly to p16 rows.
      fireEvent.change(screen.getByTestId("mobile-drawer-filter"), { target: { value: "p16" } });
      expect(rowOrder()).toEqual(["remote::p16::new", "remote::p16::old"]);
    });

    it("suppresses iOS left-edge navigation on non-interactive touchstart while keeping interactive controls and body right-swipe working", () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 390, configurable: true, writable: true });

      try {
        const onOpenChange = vi.fn();
        render(
          <MobileSwipeDrawer
            open={false}
            onOpenChange={onOpenChange}
            swipeEnabled
            sessions={[makeSession()]}
            activeSessionId="sess-1"
            activeTab="home"
            hubUnreadCount={0}
            activityBadgeCount={0}
            onSelectSession={vi.fn()}
            onSelectTab={vi.fn()}
            onNewSession={vi.fn()}
            onOpenSettings={vi.fn()}
            onOpenSearch={vi.fn()}
          />,
        );

        const surface = document.createElement("div");
        const button = document.createElement("button");
        const input = document.createElement("input");
        const textarea = document.createElement("textarea");
        document.body.append(surface, button, input, textarea);

        const sendTouchStart = (target: EventTarget, clientX: number) => {
          const ev = new Event("touchstart", { bubbles: true, cancelable: true }) as Event & {
            touches: Array<{ clientX: number; clientY: number }>;
          };
          ev.touches = [{ clientX, clientY: 300 }];
          target.dispatchEvent(ev);
          return ev;
        };

        // Left edge on non-interactive surface -> prevented (cancels iOS native swipe-back)
        expect(sendTouchStart(surface, 12).defaultPrevented).toBe(true);
        // Away from left edge -> NOT prevented
        expect(sendTouchStart(surface, 48).defaultPrevented).toBe(false);
        // Interactive elements at left edge -> NOT prevented so taps & focus stay intact
        expect(sendTouchStart(button, 12).defaultPrevented).toBe(false);
        expect(sendTouchStart(input, 12).defaultPrevented).toBe(false);
        expect(sendTouchStart(textarea, 12).defaultPrevented).toBe(false);

        // Clean right-swipe from body (well away from the 24px bezel) opens the drawer
        const startEv = new Event("touchstart", { bubbles: true, cancelable: true }) as Event & {
          touches: Array<{ clientX: number; clientY: number }>;
        };
        startEv.touches = [{ clientX: 80, clientY: 320 }];
        surface.dispatchEvent(startEv);

        const moveEv = new Event("touchmove", { bubbles: true, cancelable: true }) as Event & {
          touches: Array<{ clientX: number; clientY: number }>;
        };
        moveEv.touches = [{ clientX: 220, clientY: 324 }];
        surface.dispatchEvent(moveEv);
        expect(moveEv.defaultPrevented).toBe(true);

        const endEv = new Event("touchend", { bubbles: true, cancelable: true }) as Event & {
          touches: Array<{ clientX: number; clientY: number }>;
        };
        endEv.touches = [];
        surface.dispatchEvent(endEv);
        expect(onOpenChange).toHaveBeenCalledWith(true);

        // When open, a stationary tap on the far-right 24px backdrop strip still closes the drawer
        // even though the iOS edge guard prevents touchstart to cancel native forward-swipe.
        cleanup();
        const onClose = vi.fn();
        render(
          <MobileSwipeDrawer
            open
            onOpenChange={onClose}
            swipeEnabled
            sessions={[makeSession()]}
            activeSessionId="sess-1"
            activeTab="home"
            hubUnreadCount={0}
            activityBadgeCount={0}
            onSelectSession={vi.fn()}
            onSelectTab={vi.fn()}
            onNewSession={vi.fn()}
            onOpenSettings={vi.fn()}
            onOpenSearch={vi.fn()}
          />,
        );
        const backdrop = screen.getByTestId("mobile-swipe-drawer-backdrop");
        const edgeBackdropStart = sendTouchStart(backdrop, 380);
        expect(edgeBackdropStart.defaultPrevented).toBe(true);
        const edgeBackdropEnd = new Event("touchend", { bubbles: true, cancelable: true }) as Event & {
          touches: Array<{ clientX: number; clientY: number }>;
        };
        edgeBackdropEnd.touches = [];
        backdrop.dispatchEvent(edgeBackdropEnd);
        expect(onClose).toHaveBeenCalledWith(false);

        surface.remove();
        button.remove();
        input.remove();
        textarea.remove();
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true, writable: true });
      }
    });
  });

  describe("CommandPalette mobile bottom-anchored sheet", () => {
    it("anchors search input at the bottom on < md with 16px no-zoom text and dismisses on swipe-down", () => {
      const onClose = vi.fn();
      render(
        <CommandPalette
          open
          onClose={onClose}
          actions={[{ id: "a1", title: "Jump to waiting", group: "Actions", perform: vi.fn() }]}
        />,
      );

      const backdrop = screen.getByTestId("command-palette-backdrop");
      expect(backdrop.className).toContain("items-end");
      expect(backdrop.style.top).toBe("var(--mobile-vv-top, 0px)");

      const inputBar = screen.getByTestId("command-palette-input-bar");
      expect(inputBar.className).toContain("order-4");
      expect(inputBar.className).toContain("md:order-1");

      const input = screen.getByPlaceholderText("Search actions, sessions, settings…");
      expect(input.className).toContain("text-[16px]");

      // Short drag (< 56px) does not close
      const sheet = screen.getByTestId("command-palette-sheet");
      expect(sheet.className).toContain("animate-sheet-up");
      expect(sheet.className).not.toContain("animate-slide-up");
      touchGesture(sheet, { x: 180, y: 300 }, { x: 180, y: 330 });
      expect(onClose).not.toHaveBeenCalled();

      // Drag >= 56px closes
      touchGesture(sheet, { x: 180, y: 300 }, { x: 180, y: 390 });
      expect(onClose).toHaveBeenCalledOnce();
    });

    it("keeps desktop animate-slide-up (not mobile sheet-up) when isMobile is false", () => {
      mockKeyboard.isMobile = false;
      render(
        <CommandPalette
          open
          onClose={vi.fn()}
          actions={[{ id: "a1", title: "New session", group: "Actions", perform: vi.fn() }]}
        />,
      );
      const sheet = screen.getByTestId("command-palette-sheet");
      expect(sheet.className).toContain("animate-slide-up");
      expect(sheet.className).not.toContain("animate-sheet-up");
    });

    it("provides a mobile Cancel button that closes the palette", () => {
      const onClose = vi.fn();
      render(
        <CommandPalette
          open
          onClose={onClose}
          actions={[{ id: "a1", title: "New session", group: "Actions", perform: vi.fn() }]}
        />,
      );
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      expect(onClose).toHaveBeenCalledOnce();
    });
  });

  describe("SessionWizard mobile bottom sheet", () => {
    it("supports swipe-down dismissal and bottom Cancel while keeping accessible Close", () => {
      const onClose = vi.fn();
      render(<SessionWizard onClose={onClose} onCreated={vi.fn()} nameOnly />);

      const wizard = screen.getByTestId("session-wizard");
      expect(screen.getByTestId("session-wizard-drag-handle")).toBeTruthy();
      expect(screen.getByRole("button", { name: "Close" })).toBeTruthy();

      // Short drag stays open
      touchGesture(wizard, { x: 160, y: 200 }, { x: 160, y: 230 });
      expect(onClose).not.toHaveBeenCalled();

      // Swipe-down >= 56px closes
      touchGesture(wizard, { x: 160, y: 200 }, { x: 160, y: 290 });
      expect(onClose).toHaveBeenCalledTimes(1);

      // Mobile thumb Cancel closes
      fireEvent.click(screen.getByTestId("session-wizard-cancel"));
      expect(onClose).toHaveBeenCalledTimes(2);
    });
  });

  describe("MobileThreadSheet 1:1 swipe-down dismissal", () => {
    it("closes on swipe-down from drag handle / top and ignores short drags", () => {
      const onClose = vi.fn();
      const rootMsg = makeChatMessage({ seq: 10 });
      render(
        <MobileThreadSheet
          rootMessage={rootMsg}
          replies={[]}
          channel={{ kind: "all" }}
          peers={[]}
          groups={[]}
          activePeerCount={1}
          readOnly={false}
          feedback={null}
          onSendThreadReply={vi.fn()}
          onRetryOptimistic={vi.fn()}
          onDismissOptimistic={vi.fn()}
          onJumpToMessage={vi.fn()}
          onClose={onClose}
        />,
      );

      const sheet = screen.getByTestId("mobile-thread-sheet");
      expect(screen.getByTestId("mobile-thread-drag-handle")).toBeTruthy();

      touchGesture(sheet, { x: 180, y: 120 }, { x: 180, y: 150 });
      expect(onClose).not.toHaveBeenCalled();

      touchGesture(sheet, { x: 180, y: 120 }, { x: 180, y: 210 });
      expect(onClose).toHaveBeenCalledOnce();
    });
  });

  describe("MobileChatTimeline left-edge swipe-right back", () => {
    it("pops back to Hub directory on left-edge right swipe and ignores mid-screen swipes", () => {
      const onBack = vi.fn();
      const msg = makeChatMessage({ seq: 1 });
      const { container } = render(
        <MobileChatTimeline
          channel={{ kind: "all" }}
          selectedDmPeer={null}
          selectedGroup={null}
          activePeerCount={1}
          otherUnreadCount={0}
          messages={[msg]}
          allMessagesBySeq={new Map([[1, msg]])}
          peersById={new Map()}
          liveSessionIds={new Set()}
          threadIndex={{
            rootBySeq: new Map(),
            membersByRoot: new Map(),
            replyCountByRoot: new Map(),
            participantsByRoot: new Map(),
          }}
          loading={false}
          refreshing={false}
          loadError={null}
          readOnly={false}
          onBack={onBack}
          onRefresh={vi.fn()}
          onOpenThread={vi.fn()}
          onStartReply={vi.fn()}
          onMentionClick={vi.fn()}
          onRetryOptimistic={vi.fn()}
          onDismissOptimistic={vi.fn()}
        />,
      );

      const root = container.firstElementChild as HTMLElement;
      expect(root.getAttribute("data-no-swipe-drawer")).toBe("true");

      // Mid-screen right swipe does NOT pop back
      touchGesture(root, { x: 160, y: 400 }, { x: 260, y: 405 });
      expect(onBack).not.toHaveBeenCalled();

      // Left-edge right swipe (>= 64px) pops back
      touchGesture(root, { x: 12, y: 400 }, { x: 110, y: 405 });
      expect(onBack).toHaveBeenCalledOnce();
    });
  });

  describe("SettingsView bottom thumb dock and left-edge swipe-back", () => {
    it("renders bottom thumb category bar with ← Done, hides while keyboard is open, and closes on left-edge swipe", () => {
      const onClose = vi.fn();
      const { container, rerender } = render(
        <SettingsView tab="theme" onClose={onClose} onSelectTab={vi.fn()} onServerAboutRefresh={vi.fn()} />,
      );

      expect(screen.getByTestId("mobile-settings-bottom-bar")).toBeTruthy();
      expect(screen.getByRole("button", { name: /Back/ }).className).toContain("min-h-[44px]");

      fireEvent.click(screen.getByTestId("mobile-settings-done"));
      expect(onClose).toHaveBeenCalledTimes(1);

      const root = container.firstElementChild as HTMLElement;
      touchGesture(root, { x: 10, y: 420 }, { x: 110, y: 425 });
      expect(onClose).toHaveBeenCalledTimes(2);

      // Hide bottom thumb bar while keyboard is open
      mockKeyboard.keyboardOpen = true;
      rerender(<SettingsView tab="theme" onClose={onClose} onSelectTab={vi.fn()} onServerAboutRefresh={vi.fn()} />);
      expect(screen.queryByTestId("mobile-settings-bottom-bar")).toBeNull();
    });
  });
});
