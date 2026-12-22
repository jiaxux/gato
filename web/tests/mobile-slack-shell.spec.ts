import fs from "node:fs";
import path from "node:path";
import { test, expect } from "./helpers/mockedTest";
import type { Page } from "@playwright/test";

// Use system Chrome when present locally (avoids downloading Playwright's bundled browser),
// while falling back cleanly to Playwright's bundled Chromium in CI environments.
const SYSTEM_CHROME_PATH = "/usr/bin/google-chrome";
if (fs.existsSync(SYSTEM_CHROME_PATH)) {
  test.use({
    launchOptions: {
      executablePath: SYSTEM_CHROME_PATH,
      args: ["--disable-gpu", "--disable-dev-shm-usage"],
    },
  });
}

const SCREENSHOT_DIR = process.env.MOBILE_SLACK_SCREENSHOT_DIR || "";

async function maybeScreenshot(page: Page, filename: string) {
  if (!SCREENSHOT_DIR) return;
  await page.waitForTimeout(150);
  await page.screenshot({
    path: path.join(SCREENSHOT_DIR, filename),
    fullPage: false,
    animations: "disabled",
  });
}

interface MockSession {
  id: string;
  title: string;
  project_path: string;
  main_repo_path: string;
  group_path: string;
  tool: string;
  status: "Running" | "Waiting" | "Idle" | "Stopped" | "Error" | "Starting";
  yolo_mode: boolean;
  created_at: string;
  last_accessed_at: string;
  idle_entered_at?: string | null;
  last_error: string | null;
  branch: string | null;
  is_sandboxed: boolean;
  has_terminal: boolean;
  profile: string;
  workspace_repos: unknown[];
  unread?: boolean;
  urgent?: boolean;
  pinned_at?: string | null;
  chat_unread?: number;
  ssh_host?: string | null;
  remote_machine_host?: string;
  remote_machine_label?: string;
  remote_session_id?: string;
}

interface MockChatMessage {
  seq: number;
  ts: string;
  from_id: string;
  from_title: string;
  from_tool: string;
  to_id?: string | null;
  to_group?: string | null;
  to_title: string;
  reply_to?: number | null;
  kind: "message" | "ask" | "reply" | "broadcast";
  body: string;
  delivered: boolean;
}

function buildRealisticFixtures() {
  const now = Date.now();
  const isoAgo = (minutes: number) => new Date(now - minutes * 60_000).toISOString();

  const liveSessions: MockSession[] = [
    {
      id: "sess-waiting-1",
      title: "Auth middleware fix",
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      group_path: "mobile-redesign",
      tool: "claude",
      status: "Waiting",
      yolo_mode: false,
      created_at: isoAgo(180),
      last_accessed_at: isoAgo(2),
      last_error: null,
      branch: "feat/mobile-slack-pwa",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
      unread: true,
      pinned_at: isoAgo(120),
      chat_unread: 2,
    },
    {
      id: "sess-waiting-2",
      title: "Review API rate limits",
      project_path: "/home/jixing/Code/payment-service",
      main_repo_path: "/home/jixing/Code/payment-service",
      group_path: "backend",
      tool: "codex",
      status: "Waiting",
      yolo_mode: false,
      created_at: isoAgo(210),
      last_accessed_at: isoAgo(5),
      last_error: null,
      branch: "fix/burst-cap",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
    },
    {
      id: "sess-running-1",
      title: "PWA touch drawer polish",
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      group_path: "mobile-redesign",
      tool: "claude",
      status: "Running",
      yolo_mode: false,
      created_at: isoAgo(90),
      last_accessed_at: isoAgo(1),
      last_error: null,
      branch: "feat/swipe-drawer",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
      chat_unread: 1,
    },
    {
      id: "sess-running-2",
      title: "Index migration worker",
      project_path: "/home/jixing/Code/search-engine",
      main_repo_path: "/home/jixing/Code/search-engine",
      group_path: "backend",
      tool: "gemini",
      status: "Running",
      yolo_mode: false,
      created_at: isoAgo(75),
      last_accessed_at: isoAgo(3),
      last_error: null,
      branch: "perf/bm25-index",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
    },
    {
      id: "sess-idle-1",
      title: "Release notes draft",
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      group_path: "mobile-redesign",
      tool: "claude",
      status: "Idle",
      yolo_mode: false,
      created_at: isoAgo(320),
      last_accessed_at: isoAgo(14),
      idle_entered_at: isoAgo(14),
      last_error: null,
      branch: "docs/v0.24",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
      unread: true,
    },
    {
      id: "sess-idle-2",
      title: "Telemetry schema cleanup",
      project_path: "/home/jixing/Code/payment-service",
      main_repo_path: "/home/jixing/Code/payment-service",
      group_path: "backend",
      tool: "codex",
      status: "Idle",
      yolo_mode: false,
      created_at: isoAgo(400),
      last_accessed_at: isoAgo(45),
      idle_entered_at: isoAgo(45),
      last_error: null,
      branch: "chore/schema",
      is_sandboxed: false,
      has_terminal: true,
      profile: "default",
      workspace_repos: [],
    },
  ];

  const repos = [
    "/home/jixing/Code/agents-of-empire",
    "/home/jixing/Code/payment-service",
    "/home/jixing/Code/search-engine",
  ];
  const tools = ["claude", "codex", "gemini"];

  // 56 Stopped / Error sessions (40 Error + 16 Stopped) to prove Home does not drown live agents.
  const inactiveSessions: MockSession[] = [];
  for (let i = 0; i < 40; i++) {
    inactiveSessions.push({
      id: `sess-error-${i}`,
      title: i === 0 ? "Stale worker panic" : `Archived experiment #${i + 1}`,
      project_path: repos[i % repos.length],
      main_repo_path: repos[i % repos.length],
      group_path: "legacy",
      tool: tools[i % tools.length],
      status: "Error",
      yolo_mode: false,
      created_at: isoAgo(600 + i * 35),
      last_accessed_at: isoAgo(300 + i * 25),
      last_error: i === 0 ? "tmux pane exited with status 1" : "process terminated unexpectedly",
      branch: `exp/err-${i + 1}`,
      is_sandboxed: false,
      has_terminal: false,
      profile: "default",
      workspace_repos: [],
    });
  }
  for (let i = 0; i < 16; i++) {
    inactiveSessions.push({
      id: `sess-stopped-${i}`,
      title: i === 0 ? "Old layout prototype" : `Paused branch #${i + 1}`,
      project_path: repos[i % repos.length],
      main_repo_path: repos[i % repos.length],
      group_path: "legacy",
      tool: tools[i % tools.length],
      status: "Stopped",
      yolo_mode: false,
      created_at: isoAgo(900 + i * 40),
      last_accessed_at: isoAgo(500 + i * 20),
      last_error: null,
      branch: `archive/stop-${i + 1}`,
      is_sandboxed: false,
      has_terminal: false,
      profile: "default",
      workspace_repos: [],
    });
  }

  const yesterdayNoon = new Date(now).setHours(12, 0, 0, 0) - 24 * 3_600_000;
  const feedItems = [
    {
      kind: "message",
      role: "user",
      text: "Audit the mobile layout on iPhone 13 (390px) and make sure there is never a double header or horizontal overflow.",
      ts: yesterdayNoon,
    },
    {
      kind: "message",
      role: "agent",
      text: 'I checked the viewport shell and consolidated the session bar into a single **52px** `MobileChannelHeader`.\n\n```ts\nexport const VERY_LONG_CONFIGURATION_IDENTIFIER_FOR_MOBILE_SCROLL_CONTAINMENT_CHECK = "https://workstation.tail2e6fb6.ts.net/api/sessions/sess-waiting-1/feed?limit=60&include_archived=false";\n```',
      ts: yesterdayNoon + 15_000,
    },
    {
      kind: "activity",
      ts: yesterdayNoon + 30_000,
      tools: [
        { name: "Read", detail: "web/src/components/mobile/MobileChannelHeader.tsx", failed: false },
        { name: "Read", detail: "web/src/components/chat/ChatFeedView.tsx", failed: false },
        {
          name: "Bash",
          detail: "npm run test:unit -- src/components/__tests__/MobileMainPane.test.tsx",
          failed: false,
        },
      ],
    },
    {
      kind: "message",
      role: "agent",
      text: "Here is the component coverage summary:\n\n| Surface | Component | Header Height | Overflow Guard |\n| --- | --- | --- | --- |\n| Home | MobileHomeView | 48px workspace bar | mobile-chip-strip |\n| Session | MobileChannelHeader + ChatFeedView | 52px single bar | max-w-full pre/table |\n| Hub | MobileAgentHub + MobileChatTimeline | 52px drill-in | overflow-wrap anywhere |",
      ts: now - 300_000,
    },
    {
      kind: "message",
      role: "user",
      text: "Nice! Also verify that scrolling the message list dismisses the iOS keyboard smoothly.",
      ts: now - 240_000,
    },
    {
      kind: "message",
      role: "agent",
      text: "Wired touch-move dismissal (`|dy| > 12px`) on both `ChatFeedView` and `MobileChatTimeline` scrollers. The composer `<textarea>` stays at `16px` so iOS Safari never auto-zooms.",
      ts: now - 180_000,
    },
    {
      kind: "message",
      role: "user",
      text: "Can you double check the swipe-right menu drawer threshold so code blocks still scroll horizontally?",
      ts: now - 120_000,
    },
    {
      kind: "message",
      role: "agent",
      text: 'Yes — every `<pre>`, table wrapper, chip strip, and terminal layer is stamped with `data-no-swipe-drawer="true"`. Swiping right from the left edge (`x <= 72px`) tracks your finger with `translate3d` and snaps open cleanly. Ready for your review — want me to proceed?',
      ts: now - 60_000,
    },
  ];

  const chatMessages: MockChatMessage[] = [
    {
      seq: 1,
      ts: isoAgo(42),
      from_id: "sess-running-1",
      from_title: "PWA touch drawer polish",
      from_tool: "claude",
      to_id: null,
      to_group: null,
      to_title: "#all-agents",
      reply_to: null,
      kind: "broadcast",
      body: "Landed live finger-tracked `MobileSwipeDrawer` in web/src/components/mobile/MobileSwipeDrawer.tsx. @Auth middleware fix can you confirm z-index against the bottom nav?",
      delivered: true,
    },
    {
      seq: 2,
      ts: isoAgo(38),
      from_id: "sess-waiting-1",
      from_title: "Auth middleware fix",
      from_tool: "claude",
      to_id: "sess-running-1",
      to_group: null,
      to_title: "PWA touch drawer polish",
      reply_to: 1,
      kind: "reply",
      body: "Confirmed — backdrop is z-40 and drawer is z-50, cleanly above z-30 bottom nav.",
      delivered: true,
    },
    {
      seq: 3,
      ts: isoAgo(35),
      from_id: "sess-idle-1",
      from_title: "Release notes draft",
      from_tool: "claude",
      to_id: "sess-running-1",
      to_group: null,
      to_title: "PWA touch drawer polish",
      reply_to: 1,
      kind: "reply",
      body: "Added swipe-drawer and scroll-to-dismiss keyboard highlights to #1 release notes.",
      delivered: true,
    },
    {
      seq: 4,
      ts: isoAgo(28),
      from_id: "sess-waiting-2",
      from_title: "Review API rate limits",
      from_tool: "codex",
      to_id: null,
      to_group: null,
      to_title: "#all-agents",
      reply_to: null,
      kind: "broadcast",
      body: "Rate-limit burst cap tests green across all endpoints; waiting on human sign-off before merge.",
      delivered: true,
    },
    {
      seq: 5,
      ts: isoAgo(22),
      from_id: "sess-running-2",
      from_title: "Index migration worker",
      from_tool: "gemini",
      to_id: null,
      to_group: null,
      to_title: "#all-agents",
      reply_to: null,
      kind: "broadcast",
      body: "BM25 index backfill reached 84% with zero p99 latency regression.",
      delivered: true,
    },
    {
      seq: 6,
      ts: isoAgo(16),
      from_id: "sess-waiting-1",
      from_title: "Auth middleware fix",
      from_tool: "claude",
      to_id: "human",
      to_group: null,
      to_title: "You",
      reply_to: null,
      kind: "ask",
      body: "Should we keep passphrase cookies valid for 30 days on Tailscale PWA installs?",
      delivered: true,
    },
    {
      seq: 7,
      ts: isoAgo(12),
      from_id: "sess-running-1",
      from_title: "PWA touch drawer polish",
      from_tool: "claude",
      to_id: null,
      to_group: "mobile-redesign",
      to_title: "#mobile-redesign",
      reply_to: null,
      kind: "broadcast",
      body: "Verified 16px composer inputs across ChatFeedView, MobileHomeView, and MobileChatComposer.",
      delivered: true,
    },
    {
      seq: 8,
      ts: isoAgo(6),
      from_id: "sess-idle-1",
      from_title: "Release notes draft",
      from_tool: "claude",
      to_id: null,
      to_group: null,
      to_title: "#all-agents",
      reply_to: null,
      kind: "broadcast",
      body: "Drafted v0.24 changelog highlighting the Slack-style mobile shell, 4-tab bar, and Agent Hub.",
      delivered: true,
    },
    {
      seq: 9,
      ts: isoAgo(3),
      from_id: "sess-waiting-1",
      from_title: "Auth middleware fix",
      from_tool: "claude",
      to_id: null,
      to_group: null,
      to_title: "#all-agents",
      reply_to: null,
      kind: "broadcast",
      body: "Ready for Playwright verification at 390x844 and 1280x800 — ping if any gesture threshold feels off.",
      delivered: true,
    },
    {
      seq: 10,
      ts: isoAgo(18),
      from_id: "arch-vision-racing",
      from_title: "vision-racing",
      from_tool: "antigravity",
      to_id: "arch-vision-paper",
      to_group: null,
      to_title: "vision-racing-paper",
      reply_to: null,
      kind: "ask",
      body: "What is the current status of the vision racing paper?",
      delivered: true,
    },
    {
      seq: 11,
      ts: isoAgo(15),
      from_id: "arch-vision-paper",
      from_title: "vision-racing-paper",
      from_tool: "antigravity",
      to_id: "arch-vision-racing",
      to_group: null,
      to_title: "vision-racing",
      reply_to: 10,
      kind: "reply",
      body: "Status summary: 9 pages READY, 0 LaTeX warnings.",
      delivered: true,
    },
    {
      seq: 12,
      ts: isoAgo(4),
      from_id: "human",
      from_title: "You",
      from_tool: "tui",
      to_id: "sess-waiting-1",
      to_group: null,
      to_title: "Auth middleware fix",
      reply_to: null,
      kind: "message",
      body: "[chat with PWA touch drawer polish] confirm header width with the unread badge on 390px",
      delivered: true,
    },
    {
      seq: 13,
      ts: isoAgo(2),
      from_id: "sess-waiting-1",
      from_title: "Auth middleware fix",
      from_tool: "claude",
      to_id: "sess-running-1",
      to_group: null,
      to_title: "PWA touch drawer polish",
      reply_to: null,
      kind: "ask",
      body: "Can you confirm the amber unread pill fits inside 390px beside Diff, Terminal, and More?",
      delivered: true,
    },
    {
      seq: 14,
      ts: isoAgo(1),
      from_id: "sess-running-1",
      from_title: "PWA touch drawer polish",
      from_tool: "claude",
      to_id: "sess-waiting-1",
      to_group: null,
      to_title: "Auth middleware fix",
      reply_to: 13,
      kind: "reply",
      body: "Confirmed on 390x844 — total header width stays <= 390px with zero clipping or overlap.",
      delivered: true,
    },
  ];

  const diffFiles = [
    {
      path: "web/src/components/mobile/MobileSwipeDrawer.tsx",
      old_path: null,
      status: "added",
      additions: 412,
      deletions: 0,
    },
    {
      path: "web/src/components/chat/ChatFeedView.tsx",
      old_path: null,
      status: "modified",
      additions: 138,
      deletions: 44,
    },
    {
      path: "web/src/components/agent-chat/MobileAgentHub.tsx",
      old_path: null,
      status: "added",
      additions: 610,
      deletions: 0,
    },
    {
      path: "src/server/api/feed.rs",
      old_path: null,
      status: "modified",
      additions: 24,
      deletions: 9,
    },
  ];

  const workspaceFiles = [
    "Cargo.toml",
    "src/server/api/feed.rs",
    "web/src/App.tsx",
    "web/src/components/MobileMainPane.tsx",
    "web/src/components/mobile/MobileBottomNav.tsx",
    "web/src/components/mobile/MobileChannelHeader.tsx",
    "web/src/components/mobile/MobileHomeView.tsx",
    "web/src/components/mobile/MobileActivityView.tsx",
    "web/src/components/mobile/MobileSwipeDrawer.tsx",
    "web/src/components/agent-chat/MobileAgentHub.tsx",
  ];

  return {
    sessions: [...liveSessions, ...inactiveSessions],
    feedItems,
    chatMessages,
    diffFiles,
    workspaceFiles,
  };
}

interface MockServerState {
  sessions: MockSession[];
  startedIds: string[];
  sentMessages: Array<{ sessionId: string; message: string }>;
  sentChatPayloads: Array<{
    to?: string;
    group?: string;
    body?: string;
    kind?: string;
    reply_to?: number;
  }>;
}

async function setupMobileShellMocks(page: Page): Promise<MockServerState> {
  const fixtures = buildRealisticFixtures();
  const state: MockServerState = {
    sessions: fixtures.sessions,
    startedIds: [],
    sentMessages: [],
    sentChatPayloads: [],
  };
  const chatMessages = [...fixtures.chatMessages];

  await page.route("**/api/login/status", (r) => r.fulfill({ json: { required: false, authenticated: true } }));
  await page.route("**/api/about", (r) =>
    r.fulfill({
      json: {
        version: "0.24.0",
        build_flavor: "release",
        profile: "default",
        read_only: false,
        cityhall: false,
        acp_show_tool_durations: true,
      },
    }),
  );
  await page.route("**/api/settings*", (r) =>
    r.fulfill({
      json: {
        app_state: {
          has_seen_web_tour: true,
        },
      },
    }),
  );
  await page.route("**/api/settings/schema", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/telemetry/status", (r) =>
    r.fulfill({ json: { responded: true, enabled: false, do_not_track: true } }),
  );
  await page.route("**/api/tips*", (r) => r.fulfill({ json: { enabled: false, tips: [], seen: [] } }));
  await page.route("**/api/system/update-status", (r) => r.fulfill({ json: { update_available: false } }));
  await page.route("**/api/app-state/web-ui-state", (r) => r.fulfill({ json: {} }));
  await page.route("**/api/plugins", (r) => r.fulfill({ json: { plugins: [] } }));
  await page.route("**/api/plugins/ui-state", (r) => r.fulfill({ json: { entries: [] } }));
  await page.route("**/api/plugins/commands", (r) => r.fulfill({ json: { commands: [] } }));
  await page.route("**/api/projects*", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/themes*", (r) => r.fulfill({ json: ["dark"] }));
  await page.route("**/api/theme/current", (r) => r.fulfill({ status: 404, body: "" }));
  await page.route("**/api/agents", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/profiles", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/groups", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/devices", (r) => r.fulfill({ json: [] }));
  await page.route("**/api/docker/status", (r) => r.fulfill({ json: {} }));

  await page.route("**/api/sessions", (r) => {
    if (r.request().method() === "POST") return r.fulfill({ status: 400 });
    return r.fulfill({ json: { sessions: state.sessions, workspace_ordering: [] } });
  });

  await page.route("**/api/sessions/*/ensure", (r) => r.fulfill({ json: { ok: true } }));
  await page.route("**/api/sessions/*/pin", (r) => r.fulfill({ json: { ok: true } }));
  await page.route("**/api/sessions/*/unread", (r) => r.fulfill({ json: { ok: true } }));
  await page.route("**/api/sessions/*/stop", (r) => r.fulfill({ json: { ok: true } }));
  await page.route("**/api/sessions/*/archive", (r) => r.fulfill({ json: { ok: true } }));

  await page.route("**/api/sessions/*/start", (r) => {
    const match = r
      .request()
      .url()
      .match(/\/api\/sessions\/([^/?]+)\/start/);
    const id = match ? decodeURIComponent(match[1]) : "";
    state.startedIds.push(id);
    const target = state.sessions.find((s) => s.id === id);
    if (target) {
      target.status = "Running";
      target.last_error = null;
      return r.fulfill({ json: target });
    }
    return r.fulfill({ status: 404, json: { error: "not found" } });
  });

  await page.route("**/api/sessions/*/feed*", (r) =>
    r.fulfill({
      json: {
        supported: true,
        conversation: "conv-mobile-shell",
        total: fixtures.feedItems.length,
        start: 0,
        items: fixtures.feedItems,
        permission: { allow_always: true },
      },
    }),
  );

  await page.route("**/api/sessions/*/send", (r) => {
    const match = r
      .request()
      .url()
      .match(/\/api\/sessions\/([^/?]+)\/send/);
    const sessionId = match ? decodeURIComponent(match[1]) : "";
    const body = r.request().postDataJSON() as { message?: string };
    state.sentMessages.push({ sessionId, message: body.message ?? "" });
    return r.fulfill({ json: { sent: true } });
  });

  await page.route("**/api/sessions/*/diff/files*", (r) =>
    r.fulfill({
      json: {
        files: fixtures.diffFiles,
        per_repo_bases: [
          {
            base_branch: "main",
            repo_path: "/home/jixing/Code/agents-of-empire",
          },
        ],
        warning: null,
      },
    }),
  );

  await page.route("**/api/sessions/*/acp/files*", (r) => r.fulfill({ json: { files: fixtures.workspaceFiles } }));

  await page.route("**/api/sessions/*/terminal*", (r) => r.fulfill({ status: 200, body: "" }));
  await page.route("**/api/sessions/*/container-terminal*", (r) => r.fulfill({ status: 200, body: "" }));

  await page.route("**/api/chat/peers*", (r) =>
    r.fulfill({
      json: {
        profile: "default",
        peers: state.sessions.map((s) => ({
          id: s.id,
          title: s.title,
          tool: s.tool,
          status: s.status,
          state: s.status === "Stopped" || s.status === "Error" ? "inactive" : "live",
          group: s.group_path,
          path: s.project_path,
          is_self: false,
          is_structured: false,
          unread: s.chat_unread ?? 0,
        })),
      },
    }),
  );

  await page.route("**/api/chat/messages*", (r) => {
    const url = new URL(r.request().url());
    const sinceSeq = Number(url.searchParams.get("since_seq") ?? "0");
    const filtered = sinceSeq > 0 ? chatMessages.filter((m) => m.seq > sinceSeq) : chatMessages;
    const latestSeq = chatMessages.reduce((max, m) => (m.seq > max ? m.seq : max), 0);
    return r.fulfill({
      json: {
        profile: "default",
        messages: filtered,
        latest_seq: latestSeq,
      },
    });
  });

  await page.route("**/api/chat/send", (r) => {
    const body = r.request().postDataJSON() as {
      to?: string;
      group?: string;
      body?: string;
      kind?: string;
      reply_to?: number;
    };
    state.sentChatPayloads.push(body);
    const nextSeq = chatMessages.reduce((max, m) => (m.seq > max ? m.seq : max), 0) + 1;
    const toId = body.to && !body.to.startsWith("@") ? body.to : null;
    const targetSession = toId ? state.sessions.find((s) => s.id === toId) : null;
    const created: MockChatMessage = {
      seq: nextSeq,
      ts: new Date().toISOString(),
      from_id: "human",
      from_title: "You",
      from_tool: "web",
      to_id: toId,
      to_group: body.group ?? null,
      to_title: body.group ? `#${body.group}` : targetSession?.title || body.to || "#all-agents",
      reply_to: body.reply_to ?? null,
      kind: (body.kind as MockChatMessage["kind"]) ?? "message",
      body: body.body ?? "",
      delivered: true,
    };
    chatMessages.push(created);
    return r.fulfill({
      json: {
        ok: true,
        profile: "default",
        message: created,
        delivery: { delivered: true, woke_waiter: false },
      },
    });
  });

  await page.routeWebSocket(/\/sessions\/.*\/(ws|container-ws|live-ws)(\?.*)?$/, (ws) => {
    ws.onMessage(() => {});
  });

  return state;
}

async function assertNoHorizontalOverflow(page: Page, contextLabel: string) {
  const metrics = await page.evaluate(() => ({
    innerWidth: window.innerWidth,
    docScrollWidth: document.documentElement.scrollWidth,
    bodyScrollWidth: document.body.scrollWidth,
  }));
  expect(
    metrics.docScrollWidth,
    `${contextLabel}: documentElement.scrollWidth (${metrics.docScrollWidth}) exceeded innerWidth (${metrics.innerWidth})`,
  ).toBeLessThanOrEqual(metrics.innerWidth);
  expect(
    metrics.bodyScrollWidth,
    `${contextLabel}: body.scrollWidth (${metrics.bodyScrollWidth}) exceeded innerWidth (${metrics.innerWidth})`,
  ).toBeLessThanOrEqual(metrics.innerWidth);
}

/** Dispatch a realistic single-finger touch drag (touchstart -> stepped touchmove -> touchend). */
async function dispatchTouchDrag(
  page: Page,
  opts: {
    selector?: string;
    from: { x: number; y: number };
    to: { x: number; y: number };
    steps?: number;
  },
) {
  const steps = opts.steps ?? 8;
  await page.evaluate(
    async ({ selector, from, to, steps }) => {
      const target = selector
        ? document.querySelector<HTMLElement>(selector)
        : ((document.elementFromPoint(from.x, from.y) as HTMLElement | null) ?? document.body);
      if (!target) throw new Error(`dispatchTouchDrag target not found: ${selector ?? "point"}`);

      const makeTouch = (x: number, y: number) =>
        new Touch({
          identifier: 1,
          target,
          clientX: x,
          clientY: y,
          pageX: x,
          pageY: y,
          screenX: x,
          screenY: y,
          radiusX: 4,
          radiusY: 4,
          rotationAngle: 0,
          force: 1,
        });

      const fire = (type: "touchstart" | "touchmove" | "touchend", x: number, y: number) => {
        const touch = makeTouch(x, y);
        const lifted = type === "touchend";
        target.dispatchEvent(
          new TouchEvent(type, {
            bubbles: true,
            cancelable: true,
            touches: lifted ? [] : [touch],
            targetTouches: lifted ? [] : [touch],
            changedTouches: [touch],
          }),
        );
      };

      fire("touchstart", from.x, from.y);
      for (let i = 1; i <= steps; i++) {
        const t = i / steps;
        fire("touchmove", from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        await new Promise((r) => setTimeout(r, 12));
      }
      fire("touchend", to.x, to.y);
    },
    { selector: opts.selector, from: opts.from, to: opts.to, steps },
  );
}

test.describe("Mobile Slack-like PWA shell (390x844 iPhone 13)", () => {
  test.use({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    colorScheme: "dark",
  });

  test("Home defaults to Active, filters work, 4-tab bar, Activity & Hub navigation, and zero overflow", async ({
    page,
  }) => {
    await setupMobileShellMocks(page);
    await page.goto("/");

    // Home renders with 4-tab bottom bar visible.
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    const bottomNav = page.getByTestId("mobile-bottom-nav");
    await expect(bottomNav).toBeVisible();
    await expect(page.getByTestId("mobile-tab-home")).toBeVisible();
    await expect(page.getByTestId("mobile-tab-hub")).toBeVisible();
    await expect(page.getByTestId("mobile-tab-activity")).toBeVisible();
    await expect(page.getByTestId("mobile-tab-search")).toBeVisible();

    // Home defaults to Active (6 live sessions, NOT drowned by 56 Error/Stopped sessions).
    await expect(page.getByTestId("mobile-home-filter-active")).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("mobile-session-row")).toHaveCount(6);
    const attentionBanner = page.getByTestId("mobile-home-attention-banner");
    await expect(attentionBanner).toBeVisible();
    await expect(page.getByText("Stale worker panic")).toHaveCount(0);

    // Regression guard: "Jump" pill and Activity badge must not be squished to 11px status-dot size.
    const jumpPillBox = await attentionBanner.getByText("Jump", { exact: true }).boundingBox();
    expect(jumpPillBox).not.toBeNull();
    expect(jumpPillBox!.width).toBeGreaterThanOrEqual(40);
    expect(jumpPillBox!.height).toBeGreaterThanOrEqual(20);
    const activityBadgeBox = await page.getByTestId("mobile-tab-activity-badge").boundingBox();
    expect(activityBadgeBox).not.toBeNull();
    expect(activityBadgeBox!.height).toBeGreaterThanOrEqual(17);

    await assertNoHorizontalOverflow(page, "Mobile Home (Active)");
    await maybeScreenshot(page, "home.png");

    // Filter chip: Needs you
    await page.getByTestId("mobile-home-filter-attention").click();
    await expect(page.getByTestId("mobile-home-filter-attention")).toHaveAttribute("aria-selected", "true");
    // 2 Waiting + 1 Running(chat_unread) + 1 Idle(unread) = 4 attention sessions
    await expect(page.getByTestId("mobile-session-row")).toHaveCount(4);

    // Filter chip: All (6 live + 56 inactive = 62)
    await page.getByTestId("mobile-home-filter-all").click();
    await expect(page.getByTestId("mobile-home-filter-all")).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("mobile-session-row")).toHaveCount(62);

    // Filter chip: Stopped & Errors (56 inactive)
    await page.getByTestId("mobile-home-filter-inactive").click();
    await expect(page.getByTestId("mobile-home-filter-inactive")).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("mobile-session-row")).toHaveCount(56);
    await expect(page.getByRole("button", { name: "Resume Old layout prototype" })).toBeVisible();

    // Back to Active
    await page.getByTestId("mobile-home-filter-active").click();
    await expect(page.getByTestId("mobile-session-row")).toHaveCount(6);

    // Switch to Activity tab: 4-tab bar stays visible, Respond pills un-squished, zero overflow.
    await page.getByTestId("mobile-tab-activity").click();
    await expect(page.getByTestId("mobile-activity-view")).toBeVisible();
    await expect(bottomNav).toBeVisible();
    await expect(page.getByText("Waiting for you")).toBeVisible();
    const respondBox = await page
      .getByTestId("mobile-activity-view")
      .getByText("Respond", { exact: true })
      .first()
      .boundingBox();
    expect(respondBox).not.toBeNull();
    expect(respondBox!.width).toBeGreaterThanOrEqual(52);
    expect(respondBox!.height).toBeGreaterThanOrEqual(20);
    await assertNoHorizontalOverflow(page, "Mobile Activity");
    await maybeScreenshot(page, "activity.png");

    // Switch to Chats tab: 4-tab bar visible on directory, defaults to 1-to-1 Chats (no #all-agents clutter).
    await expect(page.getByTestId("mobile-tab-hub")).toContainText("Chats");
    await page.getByTestId("mobile-tab-hub").click();
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-tab-chats")).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("mobile-hub-pair-pair:sess-running-1:sess-waiting-1")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-pair-pair:arch-vision-paper:arch-vision-racing")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-channel-all")).toHaveCount(0);
    await expect(page.getByTestId("mobile-hub-group-mobile-redesign")).toHaveCount(0);
    await expect(bottomNav).toBeVisible();
    await assertNoHorizontalOverflow(page, "Mobile Chats directory");
    await maybeScreenshot(page, "agent-hub.png");

    // Agents tab shows individual peers + collapsed Offline & Error (56).
    await page.getByTestId("mobile-hub-tab-agents").click();
    await expect(page.getByTestId("mobile-hub-toggle-inactive")).toContainText("Offline & Error (56)");

    // Channels tab reveals #all-agents and group channels on demand.
    await page.getByTestId("mobile-hub-tab-channels").click();
    await expect(page.getByTestId("mobile-hub-channel-all")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-group-mobile-redesign")).toBeVisible();

    // Drill into #all-agents -> bottom bar hides, scroll-to-dismiss keyboard works in MobileChatTimeline!
    await page.getByTestId("mobile-hub-channel-all").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-timeline")).toBeVisible();
    await expect(bottomNav).toHaveCount(0);
    await assertNoHorizontalOverflow(page, "Mobile Hub drilled-in channel");

    // Verify 16px composer + scroll text to dismiss keyboard in MobileChatTimeline.
    const hubComposer = page.getByTestId("mobile-chat-input");
    await expect(hubComposer).toBeVisible();
    const hubFontSize = await hubComposer.evaluate((el) => Number.parseFloat(getComputedStyle(el).fontSize));
    expect(hubFontSize).toBeGreaterThanOrEqual(16);

    await hubComposer.focus();
    await expect
      .poll(() => page.evaluate(() => document.activeElement?.getAttribute("data-testid")))
      .toBe("mobile-chat-input");

    const timelineBox = await page.getByTestId("mobile-hub-timeline").boundingBox();
    expect(timelineBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="mobile-hub-timeline"]',
      from: { x: timelineBox!.x + timelineBox!.width / 2, y: timelineBox!.y + timelineBox!.height * 0.65 },
      to: { x: timelineBox!.x + timelineBox!.width / 2, y: timelineBox!.y + timelineBox!.height * 0.65 - 80 },
    });

    await expect
      .poll(() => page.evaluate(() => document.activeElement?.getAttribute("data-testid")))
      .not.toBe("mobile-chat-input");

    // Back to Hub directory -> bottom nav returns.
    await page.getByTestId("mobile-hub-back").click();
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    await expect(bottomNav).toBeVisible();
  });

  test("Left-swipe menu drawer opens on right-swipe, closes on left-swipe and backdrop tap, zero overflow", async ({
    page,
  }) => {
    await setupMobileShellMocks(page);
    await page.goto("/");
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();

    const drawer = page.getByTestId("mobile-swipe-drawer");
    await expect(drawer).toHaveAttribute("data-open", "false");

    // Touch-swipe right from left edge (x: 28 -> 260) opens MobileSwipeDrawer.
    await dispatchTouchDrag(page, {
      from: { x: 28, y: 420 },
      to: { x: 260, y: 424 },
      steps: 10,
    });
    await expect(drawer).toHaveAttribute("data-open", "true");
    // Wait for spring transition to settle before screenshot & box check.
    await expect.poll(async () => (await drawer.boundingBox())?.x ?? -999).toBeGreaterThanOrEqual(-1);
    await assertNoHorizontalOverflow(page, "Mobile Swipe Drawer open");
    await maybeScreenshot(page, "swipe-drawer.png");

    // Touch-swipe left (x: 240 -> 20) closes MobileSwipeDrawer.
    await dispatchTouchDrag(page, {
      from: { x: 240, y: 420 },
      to: { x: 20, y: 422 },
      steps: 10,
    });
    await expect(drawer).toHaveAttribute("data-open", "false");

    // Re-open with right-swipe, then close via backdrop tap.
    await dispatchTouchDrag(page, {
      from: { x: 28, y: 420 },
      to: { x: 260, y: 424 },
      steps: 10,
    });
    await expect(drawer).toHaveAttribute("data-open", "true");
    await page.waitForTimeout(300);

    // Tap the dimmed backdrop on the right side outside the drawer (x=360, y=420).
    await page.getByTestId("mobile-swipe-drawer-backdrop").click({ position: { x: 360, y: 420 }, force: true });
    await expect(drawer).toHaveAttribute("data-open", "false");
  });

  test("Open session has single <=60px header, hidden bottom bar, scroll-to-dismiss keyboard, Diff & Files overflow clean", async ({
    page,
  }) => {
    await setupMobileShellMocks(page);
    await page.goto("/session/sess-waiting-1");

    // Single header <= 60px (no double/triple stacked headers) & bottom bar hidden.
    const channelHeader = page.getByTestId("mobile-channel-header");
    await expect(channelHeader).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    await expect(page.getByTestId("mobile-bottom-nav")).toHaveCount(0);
    await expect(page.getByTestId("chat-feed-show-terminal")).toHaveCount(0);
    await expect(page.getByTestId("mobile-back-to-agent")).toHaveCount(0);

    const visibleHeaders = await page.evaluate(
      () =>
        Array.from(document.querySelectorAll("header")).filter((el) => {
          const r = el.getBoundingClientRect();
          return r.width > 0 && r.height > 0;
        }).length,
    );
    expect(visibleHeaders).toBe(1);

    const headerBox = await channelHeader.boundingBox();
    expect(headerBox).not.toBeNull();
    expect(headerBox!.height).toBeLessThanOrEqual(60);
    expect(headerBox!.width).toBeLessThanOrEqual(390);

    // Every interactive control in MobileChannelHeader (including amber ✦ N pill) must fit strictly inside 390px with zero overlap.
    const headerControlIds = [
      "mobile-channel-back",
      "mobile-header-agent-chat",
      "mobile-header-diff",
      "mobile-header-mode-toggle",
      "mobile-header-actions",
    ];
    const headerBoxes: Array<{ id: string; x: number; width: number }> = [];
    for (const testId of headerControlIds) {
      const box = await page.getByTestId(testId).boundingBox();
      expect(box, `${testId} should have a bounding box`).not.toBeNull();
      expect(box!.x, `${testId} left edge inside viewport`).toBeGreaterThanOrEqual(0);
      expect(box!.x + box!.width, `${testId} right edge inside 390px viewport`).toBeLessThanOrEqual(390);
      headerBoxes.push({ id: testId, x: box!.x, width: box!.width });
    }
    for (let i = 0; i < headerBoxes.length - 1; i++) {
      const cur = headerBoxes[i]!;
      const next = headerBoxes[i + 1]!;
      expect(cur.x + cur.width, `${cur.id} must not overlap ${next.id}`).toBeLessThanOrEqual(next.x + 1);
    }

    // Zero horizontal overflow even with wide code blocks and markdown tables.
    await assertNoHorizontalOverflow(page, "Mobile Session Chat");
    await maybeScreenshot(page, "session-chat.png");

    // Verify 16px composer + scroll text to dismiss keyboard in ChatFeedView.
    const chatComposer = page.getByTestId("chat-composer-input");
    await expect(chatComposer).toBeVisible();
    const chatFontSize = await chatComposer.evaluate((el) => Number.parseFloat(getComputedStyle(el).fontSize));
    expect(chatFontSize).toBeGreaterThanOrEqual(16);

    await chatComposer.focus();
    await expect
      .poll(() => page.evaluate(() => document.activeElement?.getAttribute("data-testid")))
      .toBe("chat-composer-input");

    const scrollerBox = await page.getByTestId("chat-feed-scroller").boundingBox();
    expect(scrollerBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="chat-feed-scroller"]',
      from: { x: scrollerBox!.x + scrollerBox!.width / 2, y: scrollerBox!.y + scrollerBox!.height * 0.6 },
      to: { x: scrollerBox!.x + scrollerBox!.width / 2, y: scrollerBox!.y + scrollerBox!.height * 0.6 - 80 },
    });

    await expect
      .poll(() => page.evaluate(() => document.activeElement?.getAttribute("data-testid")))
      .not.toBe("chat-composer-input");

    // Open Diff view via header Diff pill -> still single header, zero overflow.
    await page.getByTestId("mobile-header-diff").click();
    await expect(page.getByText("MobileSwipeDrawer.tsx")).toBeVisible();
    await expect(page.getByTestId("mobile-back-to-agent")).toHaveCount(0);
    await assertNoHorizontalOverflow(page, "Mobile Diff view");

    // Open Files view via SessionActionsSheet -> zero overflow.
    await page.getByTestId("mobile-header-actions").click();
    await expect(page.getByTestId("session-actions-sheet")).toBeVisible();
    await page.getByTestId("session-action-files").click();
    await expect(page.getByTestId("mobile-files-layer")).toBeVisible();
    await expect(page.getByText("web/src/components/mobile/MobileSwipeDrawer.tsx")).toBeVisible();
    await assertNoHorizontalOverflow(page, "Mobile Files view");
  });

  test("Stopped and Error sessions show 1-tap Resume/Start CTA instead of live text composer", async ({ page }) => {
    const state = await setupMobileShellMocks(page);

    // Stopped session
    await page.goto("/session/sess-stopped-0");
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    await expect(page.getByTestId("chat-composer-stopped")).toBeVisible();
    await expect(page.getByTestId("chat-composer-input")).toHaveCount(0);
    const resumeBtn = page.getByTestId("chat-composer-resume");
    await expect(resumeBtn).toContainText("Resume Session");
    await assertNoHorizontalOverflow(page, "Mobile Stopped session");

    // Tap Resume -> calls POST /api/sessions/:id/start and swaps to live composer.
    await resumeBtn.click();
    await expect.poll(() => state.startedIds).toContain("sess-stopped-0");
    await expect(page.getByTestId("chat-composer-input")).toBeVisible();

    // Error session
    await page.goto("/session/sess-error-0");
    await expect(page.getByTestId("chat-composer-stopped")).toBeVisible();
    await expect(page.getByTestId("chat-composer-input")).toHaveCount(0);
    await expect(page.getByTestId("chat-composer-resume")).toContainText("Start Session");
    await expect(page.getByText("tmux pane exited with status 1")).toBeVisible();
    await assertNoHorizontalOverflow(page, "Mobile Error session");
  });
});

test.describe("Desktop shell preserved (1280x800)", () => {
  test.use({
    viewport: { width: 1280, height: 800 },
    hasTouch: false,
    isMobile: false,
    colorScheme: "dark",
  });

  test("renders desktop TopBar, WorkspaceSidebar, and Dashboard without mobile chrome", async ({ page }) => {
    await setupMobileShellMocks(page);
    await page.goto("/");

    // Desktop TopBar + WorkspaceSidebar + Dashboard are visible.
    await expect(page.getByRole("button", { name: "Toggle sidebar" })).toBeVisible();
    await expect(page.getByLabel("New project session")).toBeVisible();
    await expect(page.getByRole("heading", { name: "gato" })).toBeVisible();
    await expect(page.getByRole("button", { name: /New session Pick a project/i })).toBeVisible();

    // Mobile-only shell elements must NOT render on desktop.
    await expect(page.getByTestId("mobile-bottom-nav")).toHaveCount(0);
    await expect(page.getByTestId("mobile-home-view")).toHaveCount(0);
    await expect(page.getByTestId("mobile-channel-header")).toHaveCount(0);
    await expect(page.getByTestId("mobile-swipe-drawer")).toHaveCount(0);

    // Desktop CommandPalette remains top-anchored (NOT mobile bottom-sheet).
    await page.keyboard.press("Control+k");
    const desktopSheet = page.getByTestId("command-palette-sheet");
    await expect(desktopSheet).toBeVisible();
    const desktopSheetBox = await desktopSheet.boundingBox();
    const desktopInputBox = await page.getByTestId("command-palette-input-bar").boundingBox();
    expect(desktopSheetBox).not.toBeNull();
    expect(desktopInputBox).not.toBeNull();
    expect(desktopSheetBox!.y).toBeLessThan(260);
    expect(desktopInputBox!.y - desktopSheetBox!.y).toBeLessThan(60);
    await page.keyboard.press("Escape");
    await expect(desktopSheet).toHaveCount(0);

    await assertNoHorizontalOverflow(page, "Desktop 1280x800");
  });
});

const IOS_STANDALONE_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_3 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3 Mobile/15E148 Safari/604.1";

async function installIosStandalonePwaEmulation(page: Page, opts: { mockVisualViewport?: boolean } = {}) {
  await page.addInitScript(({ mockVisualViewport }) => {
    Object.defineProperty(window.navigator, "standalone", {
      value: true,
      configurable: true,
    });

    const originalMatchMedia = window.matchMedia.bind(window);
    window.matchMedia = ((query: string) => {
      if (query.includes("display-mode: standalone")) {
        return {
          matches: true,
          media: query,
          onchange: null,
          addListener: () => {},
          removeListener: () => {},
          addEventListener: () => {},
          removeEventListener: () => {},
          dispatchEvent: () => false,
        } as unknown as MediaQueryList;
      }
      return originalMatchMedia(query);
    }) as typeof window.matchMedia;

    if (mockVisualViewport) {
      const target = new EventTarget();
      const state = {
        width: 390,
        height: 844,
        offsetLeft: 0,
        offsetTop: 0,
        pageLeft: 0,
        pageTop: 0,
        scale: 1,
      };
      Object.defineProperties(target, {
        width: { get: () => state.width, configurable: true },
        height: { get: () => state.height, configurable: true },
        offsetLeft: { get: () => state.offsetLeft, configurable: true },
        offsetTop: { get: () => state.offsetTop, configurable: true },
        pageLeft: { get: () => state.pageLeft, configurable: true },
        pageTop: { get: () => state.pageTop, configurable: true },
        scale: { get: () => state.scale, configurable: true },
      });
      Object.defineProperty(window, "visualViewport", {
        value: target,
        configurable: true,
      });
      (
        window as unknown as {
          __setMockVisualViewport?: (next: Partial<typeof state>) => void;
        }
      ).__setMockVisualViewport = (next) => {
        Object.assign(state, next);
        target.dispatchEvent(new Event("resize"));
        target.dispatchEvent(new Event("scroll"));
      };
    }
  }, opts);
}

test.describe("iOS Standalone Home Screen PWA (390x844 resting + 390x450 keyboard)", () => {
  test.use({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    colorScheme: "dark",
    userAgent: IOS_STANDALONE_UA,
  });

  test("Resting Home, Hub (no pb-24 dead void), Activity, and Session Chat sit flush at bottom with zero phantom gap", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    await setupMobileShellMocks(page);
    await page.goto("/");

    // Verify iOS Standalone PWA detection & root lock state while resting.
    const envCheck = await page.evaluate(() => ({
      standalone: (window.navigator as unknown as { standalone?: boolean }).standalone === true,
      displayStandalone: window.matchMedia("(display-mode: standalone)").matches,
      vvLocked: document.documentElement.dataset.mobileVvLocked,
      vvActive: document.documentElement.dataset.mobileVvActive ?? null,
      rootRect: document.getElementById("root")!.getBoundingClientRect().toJSON(),
    }));
    expect(envCheck.standalone).toBe(true);
    expect(envCheck.displayStandalone).toBe(true);
    expect(envCheck.vvLocked).toBe("true");
    expect(envCheck.vvActive).toBeNull();
    expect(envCheck.rootRect.top).toBe(0);
    expect(Math.abs(envCheck.rootRect.height - 844)).toBeLessThanOrEqual(1);

    // 1. Resting Home: bottom nav flush at y = 844 with crisp height, no phantom gap below.
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    const bottomNav = page.getByTestId("mobile-bottom-nav");
    await expect(bottomNav).toBeVisible();
    // Wait for the 150ms mobile-view-enter translate3d(0, 4px, 0) -> 0 animation to settle.
    await expect
      .poll(async () => {
        const homeViewBox = await page.getByTestId("mobile-home-view").boundingBox();
        const homeNavBox = await bottomNav.boundingBox();
        if (!homeViewBox || !homeNavBox) return 999;
        return Math.abs(homeViewBox.y + homeViewBox.height - homeNavBox.y);
      })
      .toBeLessThanOrEqual(1);
    const homeNavBox = await bottomNav.boundingBox();
    expect(homeNavBox).not.toBeNull();
    expect(Math.abs(homeNavBox!.y + homeNavBox!.height - 844)).toBeLessThanOrEqual(1);
    expect(homeNavBox!.height).toBeLessThanOrEqual(64);
    await assertNoHorizontalOverflow(page, "iOS Standalone Resting Home");
    await maybeScreenshot(page, "ios-home.png");

    // 2. Resting Chats directory: meets bottom nav flush (pb-20 clears floating + New Chat FAB on Chats tab; <=20px on Channels/Agents tabs without FAB).
    await page.getByTestId("mobile-tab-hub").click();
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    const hubDir = page.getByTestId("mobile-hub-directory");
    await expect(hubDir).toBeVisible();
    const chatsDirPadBottom = await hubDir.evaluate((el) => Number.parseFloat(getComputedStyle(el).paddingBottom));
    expect(chatsDirPadBottom, "Chats directory must not keep legacy pb-24 (96px) dead void").toBeLessThanOrEqual(84);
    await expect
      .poll(async () => {
        const dirBox = await hubDir.boundingBox();
        const navBox = await bottomNav.boundingBox();
        if (!dirBox || !navBox) return 999;
        return Math.abs(dirBox.y + dirBox.height - navBox.y);
      })
      .toBeLessThanOrEqual(1);
    const hubNavBox = await bottomNav.boundingBox();
    expect(hubNavBox).not.toBeNull();
    expect(Math.abs(hubNavBox!.y + hubNavBox!.height - 844)).toBeLessThanOrEqual(1);
    await assertNoHorizontalOverflow(page, "iOS Standalone Resting Chats");
    await maybeScreenshot(page, "ios-hub.png");

    // Tabs without floating FAB (Channels) keep snug <= 20px bottom padding.
    await page.getByTestId("mobile-hub-tab-channels").click();
    const channelsDirPadBottom = await hubDir.evaluate((el) => Number.parseFloat(getComputedStyle(el).paddingBottom));
    expect(channelsDirPadBottom, "Channels directory without FAB must have <=20px bottom padding").toBeLessThanOrEqual(
      20,
    );

    // 3. Resting Activity: bottom nav flush at y = 844, activity list meets nav flush.
    await page.getByTestId("mobile-tab-activity").click();
    await expect(page.getByTestId("mobile-activity-view")).toBeVisible();
    await expect
      .poll(async () => {
        const actBox = await page.getByTestId("mobile-activity-view").boundingBox();
        const navBox = await bottomNav.boundingBox();
        if (!actBox || !navBox) return 999;
        return Math.abs(actBox.y + actBox.height - navBox.y);
      })
      .toBeLessThanOrEqual(1);
    const activityNavBox = await bottomNav.boundingBox();
    expect(activityNavBox).not.toBeNull();
    expect(Math.abs(activityNavBox!.y + activityNavBox!.height - 844)).toBeLessThanOrEqual(1);
    await assertNoHorizontalOverflow(page, "iOS Standalone Resting Activity");

    // 4. Resting Session Chat: composer sits flush at bottom edge (y = 844) with snug padding.
    await page.goto("/session/sess-waiting-1");
    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    await expect(page.getByTestId("chat-composer-input")).toBeVisible();
    await expect(bottomNav).toHaveCount(0);

    const restingChatMetrics = await page.evaluate(() => {
      const root = document.getElementById("root")!.getBoundingClientRect();
      const header = document.querySelector('[data-testid="mobile-channel-header"]')!.getBoundingClientRect();
      const textarea = document.querySelector('[data-testid="chat-composer-input"]')! as HTMLTextAreaElement;
      const composerWrapper = textarea.parentElement!.parentElement!;
      const composerRect = composerWrapper.getBoundingClientRect();
      const composerPadBottom = Number.parseFloat(getComputedStyle(composerWrapper).paddingBottom);
      return {
        rootBottom: root.bottom,
        headerTop: header.top,
        headerHeight: header.height,
        composerBottom: composerRect.bottom,
        composerPadBottom,
      };
    });
    expect(Math.abs(restingChatMetrics.rootBottom - 844)).toBeLessThanOrEqual(1);
    expect(restingChatMetrics.headerTop).toBeGreaterThanOrEqual(0);
    expect(restingChatMetrics.headerHeight).toBeLessThanOrEqual(60);
    expect(Math.abs(restingChatMetrics.composerBottom - 844)).toBeLessThanOrEqual(1);
    expect(restingChatMetrics.composerPadBottom).toBeLessThanOrEqual(24);
    await assertNoHorizontalOverflow(page, "iOS Standalone Resting Session Chat");
    await maybeScreenshot(page, "ios-chat-resting.png");
  });

  test("Keyboard-open iOS Standalone PWA (390x450, layoutGap=0) locks #root, clears floating < > ✓ bar (>=44px), zero overlap in ChatComposer & MobileChatComposer", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    await setupMobileShellMocks(page);

    // --- Part A: Session ChatComposer ---
    await page.goto("/session/sess-waiting-1");
    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    const chatComposer = page.getByTestId("chat-composer-input");
    await expect(chatComposer).toBeVisible();
    await expect(page.getByText("Claude is waiting for your answer.")).toBeVisible();

    // Focus composer and emulate iOS Standalone keyboard open (visualViewport=450, innerHeight=450, offsetTop=0, layoutGap=0).
    await chatComposer.focus();
    await page.setViewportSize({ width: 390, height: 450 });

    await expect
      .poll(() =>
        page.evaluate(() => ({
          vvActive: document.documentElement.dataset.mobileVvActive ?? null,
          vvHeight: document.documentElement.style.getPropertyValue("--mobile-vv-height"),
          vvTop: document.documentElement.style.getPropertyValue("--mobile-vv-top"),
        })),
      )
      .toEqual({ vvActive: "true", vvHeight: "450px", vvTop: "0px" });

    // Wait one rAF for layout + auto-scroll settle before geometric inspection & screenshot.
    await page.waitForTimeout(180);

    const chatKb = await page.evaluate(() => {
      const rootRect = document.getElementById("root")!.getBoundingClientRect();
      const header = document.querySelector('[data-testid="mobile-channel-header"]')!.getBoundingClientRect();
      const scrollerEl = document.querySelector('[data-testid="chat-feed-scroller"]')!;
      const scroller = scrollerEl.getBoundingClientRect();
      const scrollerDistFromBottom = Math.round(
        scrollerEl.scrollHeight - scrollerEl.scrollTop - scrollerEl.clientHeight,
      );
      const jumpBtnVisible = document.querySelector('[data-testid="chat-feed-jump"]') !== null;
      const feed = document.querySelector('[data-testid="chat-feed"]')!;
      const feedPadBottom = Number.parseFloat(getComputedStyle(feed).paddingBottom);
      const waitingBannerEl = Array.from(feed.children).find((el) =>
        el.textContent?.includes("is waiting for your answer"),
      ) as HTMLElement | undefined;
      const waitingBanner = waitingBannerEl?.getBoundingClientRect() ?? null;
      const chipsEl = document.querySelector('[data-testid="chat-composer-chips"]');
      const chips = chipsEl?.getBoundingClientRect() ?? null;
      const textarea = document.querySelector('[data-testid="chat-composer-input"]')! as HTMLTextAreaElement;
      const textareaRect = textarea.getBoundingClientRect();
      const composerWrapper = textarea.parentElement!.parentElement!;
      const composerRect = composerWrapper.getBoundingClientRect();
      const composerPadBottom = Number.parseFloat(getComputedStyle(composerWrapper).paddingBottom);
      const hitAtTextareaCenter = document.elementFromPoint(
        textareaRect.left + textareaRect.width / 2,
        textareaRect.top + textareaRect.height / 2,
      );

      return {
        rootTop: rootRect.top,
        rootHeight: rootRect.height,
        rootBottom: rootRect.bottom,
        header,
        scroller,
        scrollerDistFromBottom,
        jumpBtnVisible,
        feedPadBottom,
        waitingBanner,
        chips,
        textareaRect,
        composerRect,
        composerPadBottom,
        hitTestId: hitAtTextareaCenter?.getAttribute("data-testid") ?? null,
      };
    });

    // #root strictly locked to 450px visible viewport.
    expect(chatKb.rootTop).toBe(0);
    expect(Math.abs(chatKb.rootHeight - 450)).toBeLessThanOrEqual(1);
    expect(Math.abs(chatKb.rootBottom - 450)).toBeLessThanOrEqual(1);
    // ChatFeedView must NOT add redundant paddingBottom when root is locked.
    expect(chatKb.feedPadBottom).toBe(0);
    // Header stays completely visible at top.
    expect(chatKb.header.top).toBeGreaterThanOrEqual(0);
    expect(chatKb.header.bottom).toBeLessThanOrEqual(60);
    // Strict vertical flex stacking: Header -> Scroller -> Waiting Banner -> Composer -> Textarea (ZERO overlap!).
    expect(chatKb.scroller.top).toBeGreaterThanOrEqual(chatKb.header.bottom - 1);
    expect(chatKb.scroller.height).toBeGreaterThanOrEqual(80);
    expect(chatKb.waitingBanner).not.toBeNull();
    expect(chatKb.waitingBanner!.top).toBeGreaterThanOrEqual(chatKb.scroller.bottom - 1);
    expect(chatKb.composerRect.top).toBeGreaterThanOrEqual(chatKb.waitingBanner!.bottom - 1);
    expect(Math.abs(chatKb.composerRect.bottom - 450)).toBeLessThanOrEqual(1);
    if (chatKb.chips) {
      expect(chatKb.textareaRect.top).toBeGreaterThanOrEqual(chatKb.chips.bottom - 1);
    }
    // Floating iOS standalone < > ✓ accessory bar clearance: >= 44px bottom padding & bottom offset below textarea.
    expect(chatKb.composerPadBottom).toBeGreaterThanOrEqual(44);
    expect(chatKb.textareaRect.top).toBeGreaterThanOrEqual(chatKb.header.bottom);
    expect(chatKb.textareaRect.bottom).toBeLessThanOrEqual(450 - 44);
    expect(chatKb.hitTestId).toBe("chat-composer-input");

    await assertNoHorizontalOverflow(page, "iOS Standalone Session Chat Keyboard 390x450");
    await maybeScreenshot(page, "ios-chat-keyboard.png");

    // When following the bottom of the chat before keyboard opens, shrinking the viewport must keep
    // the latest message pinned above the composer (not lose follow state & pop up jump-to-latest).
    expect(
      chatKb.scrollerDistFromBottom,
      "ChatFeedView scroller should stay pinned to the latest message when keyboard opens",
    ).toBeLessThan(96);
    expect(chatKb.jumpBtnVisible, "ChatFeedView jump-to-latest button should not appear on keyboard open").toBe(false);

    // Typing custom text keeps textarea fully visible & unobstructed inside [0..450].
    await chatComposer.fill("Looks crisp above the iOS accessory bar!");
    const typedCheck = await page.evaluate(() => {
      const textarea = document.querySelector('[data-testid="chat-composer-input"]')! as HTMLTextAreaElement;
      const r = textarea.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return {
        top: r.top,
        bottom: r.bottom,
        hitTestId: hit?.getAttribute("data-testid") ?? null,
        chipsPresent: document.querySelector('[data-testid="chat-composer-chips"]') !== null,
      };
    });
    expect(typedCheck.chipsPresent).toBe(false);
    expect(typedCheck.top).toBeGreaterThanOrEqual(52);
    expect(typedCheck.bottom).toBeLessThanOrEqual(450 - 44);
    expect(typedCheck.hitTestId).toBe("chat-composer-input");

    // Closing keyboard (restore 390x844) cleanly clears html[data-mobile-vv-active].
    await page.setViewportSize({ width: 390, height: 844 });
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.mobileVvActive ?? null)).toBeNull();

    // --- Part B: Hub MobileChatComposer ---
    await page.getByTestId("mobile-channel-back").click();
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    await page.getByTestId("mobile-tab-hub").click();
    await page.getByTestId("mobile-hub-tab-channels").click();
    await expect(page.getByTestId("mobile-hub-channel-all")).toBeVisible();
    await page.getByTestId("mobile-hub-channel-all").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    const hubComposerInput = page.getByTestId("mobile-chat-input");
    await expect(hubComposerInput).toBeVisible();

    // Resting: MobileChatComposer sits flush at bottom (844) with snug resting pad.
    const hubRestingBottom = await page.getByTestId("mobile-chat-composer").boundingBox();
    expect(hubRestingBottom).not.toBeNull();
    expect(Math.abs(hubRestingBottom!.y + hubRestingBottom!.height - 844)).toBeLessThanOrEqual(1);

    // Keyboard open (390x450, layoutGap = 0): reserves >= 44px for iOS standalone < > ✓ bar, zero overlap.
    await hubComposerInput.focus();
    await page.setViewportSize({ width: 390, height: 450 });
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.mobileVvActive ?? null)).toBe("true");
    await page.waitForTimeout(150);

    const hubKb = await page.evaluate(() => {
      const rootRect = document.getElementById("root")!.getBoundingClientRect();
      const channel = document.querySelector('[data-testid="mobile-agent-hub-channel"]')!;
      const header = channel.querySelector("header")!.getBoundingClientRect();
      const timelineEl = document.querySelector('[data-testid="mobile-hub-timeline"]')!;
      const timeline = timelineEl.getBoundingClientRect();
      const timelineDistFromBottom = Math.round(
        timelineEl.scrollHeight - timelineEl.scrollTop - timelineEl.clientHeight,
      );
      const footer = document.querySelector('[data-testid="mobile-chat-composer"]')!;
      const footerRect = footer.getBoundingClientRect();
      const footerPadBottom = Number.parseFloat(getComputedStyle(footer).paddingBottom);
      const textarea = document.querySelector('[data-testid="mobile-chat-input"]')! as HTMLTextAreaElement;
      const textareaRect = textarea.getBoundingClientRect();
      const hit = document.elementFromPoint(
        textareaRect.left + textareaRect.width / 2,
        textareaRect.top + textareaRect.height / 2,
      );
      return {
        rootHeight: rootRect.height,
        header,
        timeline,
        timelineDistFromBottom,
        footerRect,
        footerPadBottom,
        textareaRect,
        hitTestId: hit?.getAttribute("data-testid") ?? null,
      };
    });

    expect(Math.abs(hubKb.rootHeight - 450)).toBeLessThanOrEqual(1);
    expect(hubKb.header.top).toBeGreaterThanOrEqual(0);
    expect(hubKb.timeline.top).toBeGreaterThanOrEqual(hubKb.header.bottom - 1);
    expect(hubKb.footerRect.top).toBeGreaterThanOrEqual(hubKb.timeline.bottom - 1);
    expect(Math.abs(hubKb.footerRect.bottom - 450)).toBeLessThanOrEqual(1);
    expect(hubKb.footerPadBottom).toBeGreaterThanOrEqual(44);
    expect(hubKb.textareaRect.top).toBeGreaterThanOrEqual(hubKb.header.bottom);
    expect(hubKb.textareaRect.bottom).toBeLessThanOrEqual(450 - 44);
    expect(hubKb.hitTestId).toBe("mobile-chat-input");
    expect(
      hubKb.timelineDistFromBottom,
      "MobileChatTimeline should stay pinned to the latest message when keyboard opens",
    ).toBeLessThan(96);
    await assertNoHorizontalOverflow(page, "iOS Standalone Hub Chat Keyboard 390x450");
  });

  test("Does NOT double-lift ChatComposer or MobileChatComposer when keyboardHeight > 0 with root visualViewport lock active", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page, { mockVisualViewport: true });
    await setupMobileShellMocks(page);

    // Session Chat: innerHeight remains 844 while visualViewport shrinks to 450 (layoutGap = 394 -> keyboardHeight > 0).
    await page.goto("/session/sess-waiting-1");
    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();
    const chatInput = page.getByTestId("chat-composer-input");
    await expect(chatInput).toBeVisible();
    await chatInput.focus();

    await page.evaluate(() => {
      (
        window as unknown as {
          __setMockVisualViewport?: (next: { height: number; offsetTop: number }) => void;
        }
      ).__setMockVisualViewport?.({ height: 450, offsetTop: 0 });
    });

    await expect
      .poll(() =>
        page.evaluate(() => ({
          vvActive: document.documentElement.dataset.mobileVvActive ?? null,
          vvHeight: document.documentElement.style.getPropertyValue("--mobile-vv-height"),
        })),
      )
      .toEqual({ vvActive: "true", vvHeight: "450px" });
    await page.waitForTimeout(150);

    const noDoubleLiftChat = await page.evaluate(() => {
      const rootRect = document.getElementById("root")!.getBoundingClientRect();
      const headerRect = document.querySelector('[data-testid="mobile-channel-header"]')!.getBoundingClientRect();
      const feed = document.querySelector('[data-testid="chat-feed"]')!;
      const feedPadBottom = Number.parseFloat(getComputedStyle(feed).paddingBottom);
      const textarea = document.querySelector('[data-testid="chat-composer-input"]')! as HTMLTextAreaElement;
      const textareaRect = textarea.getBoundingClientRect();
      const composerWrapper = textarea.parentElement!.parentElement!;
      const composerRect = composerWrapper.getBoundingClientRect();
      const composerPadBottom = Number.parseFloat(getComputedStyle(composerWrapper).paddingBottom);
      const hit = document.elementFromPoint(
        textareaRect.left + textareaRect.width / 2,
        textareaRect.top + textareaRect.height / 2,
      );
      return {
        rootHeight: rootRect.height,
        headerTop: headerRect.top,
        headerBottom: headerRect.bottom,
        feedPadBottom,
        composerBottom: composerRect.bottom,
        composerPadBottom,
        textareaTop: textareaRect.top,
        textareaBottom: textareaRect.bottom,
        hitTestId: hit?.getAttribute("data-testid") ?? null,
      };
    });

    expect(Math.abs(noDoubleLiftChat.rootHeight - 450)).toBeLessThanOrEqual(1);
    expect(noDoubleLiftChat.headerTop).toBeGreaterThanOrEqual(0);
    // Neither ChatFeedView nor ChatComposer should apply ~394px keyboardHeight padding on top of locked #root!
    expect(noDoubleLiftChat.feedPadBottom).toBe(0);
    expect(noDoubleLiftChat.composerPadBottom).toBeLessThanOrEqual(12);
    expect(Math.abs(noDoubleLiftChat.composerBottom - 450)).toBeLessThanOrEqual(1);
    expect(noDoubleLiftChat.textareaTop).toBeGreaterThanOrEqual(noDoubleLiftChat.headerBottom);
    expect(noDoubleLiftChat.textareaBottom).toBeLessThanOrEqual(450);
    expect(noDoubleLiftChat.hitTestId).toBe("chat-composer-input");

    // Hub MobileChatComposer: same check — zero double-lift when keyboardHeight > 0 with root lock active.
    await page.evaluate(() => {
      (
        window as unknown as {
          __setMockVisualViewport?: (next: { height: number; offsetTop: number }) => void;
        }
      ).__setMockVisualViewport?.({ height: 844, offsetTop: 0 });
    });
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.mobileVvActive ?? null)).toBeNull();
    await page.getByTestId("mobile-channel-back").click();
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    await page.getByTestId("mobile-tab-hub").click();
    await page.getByTestId("mobile-hub-tab-channels").click();
    await page.getByTestId("mobile-hub-channel-all").click();
    const hubInput = page.getByTestId("mobile-chat-input");
    await expect(hubInput).toBeVisible();
    await hubInput.focus();

    await page.evaluate(() => {
      (
        window as unknown as {
          __setMockVisualViewport?: (next: { height: number; offsetTop: number }) => void;
        }
      ).__setMockVisualViewport?.({ height: 450, offsetTop: 0 });
    });
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.mobileVvActive ?? null)).toBe("true");
    await page.waitForTimeout(150);

    const noDoubleLiftHub = await page.evaluate(() => {
      const channel = document.querySelector('[data-testid="mobile-agent-hub-channel"]')!;
      const headerRect = channel.querySelector("header")!.getBoundingClientRect();
      const footer = document.querySelector('[data-testid="mobile-chat-composer"]')!;
      const footerRect = footer.getBoundingClientRect();
      const footerPadBottom = Number.parseFloat(getComputedStyle(footer).paddingBottom);
      const textarea = document.querySelector('[data-testid="mobile-chat-input"]')! as HTMLTextAreaElement;
      const textareaRect = textarea.getBoundingClientRect();
      const hit = document.elementFromPoint(
        textareaRect.left + textareaRect.width / 2,
        textareaRect.top + textareaRect.height / 2,
      );
      return {
        headerTop: headerRect.top,
        headerBottom: headerRect.bottom,
        footerBottom: footerRect.bottom,
        footerPadBottom,
        textareaTop: textareaRect.top,
        textareaBottom: textareaRect.bottom,
        hitTestId: hit?.getAttribute("data-testid") ?? null,
      };
    });

    expect(noDoubleLiftHub.headerTop).toBeGreaterThanOrEqual(0);
    expect(noDoubleLiftHub.footerPadBottom).toBeLessThanOrEqual(12);
    expect(Math.abs(noDoubleLiftHub.footerBottom - 450)).toBeLessThanOrEqual(1);
    expect(noDoubleLiftHub.textareaTop).toBeGreaterThanOrEqual(noDoubleLiftHub.headerBottom);
    expect(noDoubleLiftHub.textareaBottom).toBeLessThanOrEqual(450);
    expect(noDoubleLiftHub.hitTestId).toBe("mobile-chat-input");
  });
});

test.describe("One-handed iPhone thumb-zone UX (390x844 + 390x450)", () => {
  test.use({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    colorScheme: "dark",
    userAgent: IOS_STANDALONE_UA,
  });

  test("Home bottom thumb dock, swipe-left triage + SwipeDrawer coexistence, bottom-anchored drawer, and bottom CommandPalette", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    await setupMobileShellMocks(page);
    await page.goto("/");

    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    const bottomNav = page.getByTestId("mobile-bottom-nav");
    await expect(bottomNav).toBeVisible();

    // Wait for 150ms mobile-view-enter settle before geometry + screenshot checks.
    await expect
      .poll(async () => {
        const hv = await page.getByTestId("mobile-home-view").boundingBox();
        const bn = await bottomNav.boundingBox();
        if (!hv || !bn) return 999;
        return Math.abs(hv.y + hv.height - bn.y);
      })
      .toBeLessThanOrEqual(1);

    // 1. Home bottom thumb dock (+ FAB + floating Jump pill) lives in bottom thumb zone above flush bottom nav.
    const thumbDock = page.getByTestId("mobile-home-thumb-dock");
    await expect(thumbDock).toBeVisible();
    await expect(thumbDock.getByTestId("mobile-new-session-btn")).toBeVisible();
    await expect(thumbDock.getByTestId("mobile-home-attention-banner")).toBeVisible();
    // Top header no longer holds `+` New Session button.
    const homeHeader = page.getByTestId("mobile-home-view").locator("header").first();
    await expect(homeHeader.getByTestId("mobile-new-session-btn")).toHaveCount(0);

    const dockBox = await thumbDock.boundingBox();
    const navBox = await bottomNav.boundingBox();
    expect(dockBox).not.toBeNull();
    expect(navBox).not.toBeNull();
    expect(dockBox!.y).toBeGreaterThan(640);
    expect(dockBox!.y + dockBox!.height).toBeLessThanOrEqual(navBox!.y + 1);
    expect(Math.abs(navBox!.y + navBox!.height - 844)).toBeLessThanOrEqual(1);
    await assertNoHorizontalOverflow(page, "One-Handed Home");
    await maybeScreenshot(page, "onehand-home.png");

    // 2. Swipe-left on a session row reveals triage actions (Pin / Unread / Stop / Archive) cleanly.
    const firstRow = page.getByTestId("mobile-session-row").first();
    const rowBox = await firstRow.boundingBox();
    expect(rowBox).not.toBeNull();
    const rowY = rowBox!.y + rowBox!.height / 2;
    await dispatchTouchDrag(page, {
      from: { x: 320, y: rowY },
      to: { x: 80, y: rowY },
      steps: 10,
    });
    await expect(page.getByTestId("swipe-action-pin")).toBeVisible();
    await expect(page.getByTestId("swipe-action-unread")).toBeVisible();
    await expect(page.getByTestId("swipe-action-stop")).toBeVisible();
    await expect(page.getByTestId("swipe-action-archive")).toBeVisible();

    // Tap Pin action -> closes swipe row cleanly.
    await page.getByTestId("swipe-action-pin").click();
    await expect(page.getByTestId("mobile-swipe-actions")).toHaveCount(0);

    // 3. Left-edge right-swipe STILL opens bottom-anchored MobileSwipeDrawer (zero conflict with MobileSwipeRow).
    const drawer = page.getByTestId("mobile-swipe-drawer");
    await dispatchTouchDrag(page, {
      from: { x: 20, y: 420 },
      to: { x: 260, y: 424 },
      steps: 10,
    });
    await expect(drawer).toHaveAttribute("data-open", "true");
    await expect.poll(async () => (await drawer.boundingBox())?.x ?? -999).toBeGreaterThanOrEqual(-1);

    const drawerDock = page.getByTestId("mobile-drawer-thumb-dock");
    await expect(drawerDock).toBeVisible();
    await expect(drawerDock.getByTestId("mobile-drawer-filter")).toBeVisible();
    await expect(drawerDock.getByTestId("mobile-drawer-new-session")).toBeVisible();
    const drawerDockBox = await drawerDock.boundingBox();
    expect(drawerDockBox).not.toBeNull();
    expect(drawerDockBox!.y).toBeGreaterThan(500);
    expect(Math.abs(drawerDockBox!.y + drawerDockBox!.height - 844)).toBeLessThanOrEqual(2);
    const drawerFilterFont = await drawerDock
      .getByTestId("mobile-drawer-filter")
      .evaluate((el) => Number.parseFloat(getComputedStyle(el).fontSize));
    expect(drawerFilterFont).toBeGreaterThanOrEqual(16);
    await assertNoHorizontalOverflow(page, "One-Handed Bottom-Anchored Drawer");
    await maybeScreenshot(page, "onehand-drawer.png");

    // Close drawer via backdrop tap.
    await page.getByTestId("mobile-swipe-drawer-backdrop").click({ position: { x: 360, y: 420 }, force: true });
    await expect(drawer).toHaveAttribute("data-open", "false");

    // 4. Arc-style bottom-anchored CommandPalette on mobile: >=16px bottom input + swipe-down dismiss.
    await page.getByTestId("mobile-tab-search").click();
    const paletteSheet = page.getByTestId("command-palette-sheet");
    await expect(paletteSheet).toBeVisible();
    const paletteInputBar = page.getByTestId("command-palette-input-bar");
    const paletteHandle = page.getByTestId("command-palette-drag-handle");
    await expect(paletteInputBar).toBeVisible();
    await expect(paletteHandle).toBeVisible();
    // Wait for 280ms animate-sheet-up slide-in to settle at bottom edge.
    await expect
      .poll(async () => {
        const b = await paletteSheet.boundingBox();
        return b ? Math.abs(b.y + b.height - 844) : 999;
      })
      .toBeLessThanOrEqual(2);

    const paletteMetrics = await page.evaluate(() => {
      const sheet = document.querySelector('[data-testid="command-palette-sheet"]')!.getBoundingClientRect();
      const inputBarEl = document.querySelector('[data-testid="command-palette-input-bar"]')!;
      const inputBar = inputBarEl.getBoundingClientRect();
      const input = inputBarEl.querySelector("input")!;
      return {
        sheetTop: sheet.top,
        sheetBottom: sheet.bottom,
        inputBarTop: inputBar.top,
        inputBarBottom: inputBar.bottom,
        inputFontSize: Number.parseFloat(getComputedStyle(input).fontSize),
      };
    });
    expect(Math.abs(paletteMetrics.sheetBottom - 844)).toBeLessThanOrEqual(2);
    expect(paletteMetrics.inputBarTop).toBeGreaterThan(640);
    expect(paletteMetrics.inputFontSize).toBeGreaterThanOrEqual(16);
    await assertNoHorizontalOverflow(page, "One-Handed Bottom CommandPalette");
    await maybeScreenshot(page, "onehand-palette.png");

    // Swipe down on the drag handle to dismiss CommandPalette.
    const handleBox = await paletteHandle.boundingBox();
    expect(handleBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="command-palette-drag-handle"]',
      from: { x: handleBox!.x + handleBox!.width / 2, y: handleBox!.y + handleBox!.height / 2 },
      to: { x: handleBox!.x + handleBox!.width / 2, y: handleBox!.y + handleBox!.height / 2 + 120 },
      steps: 8,
    });
    await expect(paletteSheet).toHaveCount(0);
  });

  test("Session Chat + thumb action tray, Next waiting chip hidden on keyboard, floating ← Chat pill & edge-swipe return from Diff/Files/Terminal", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    await setupMobileShellMocks(page);
    await page.goto("/session/sess-waiting-1");

    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    await expect(page.getByTestId("chat-composer-input")).toBeVisible();

    // Open `+` thumb action tray and verify all session tiles fit in bottom half with zero overflow.
    await page.getByTestId("chat-composer-plus").click();
    const tray = page.getByTestId("chat-composer-action-tray");
    await expect(tray).toBeVisible();
    await expect(tray.getByTestId("chat-composer-attach")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-diff")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-diff-badge")).toHaveText("4");
    await expect(tray.getByTestId("chat-tray-files")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-terminal")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-shell")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-actions")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-channels")).toBeVisible();

    const trayBox = await tray.boundingBox();
    expect(trayBox).not.toBeNull();
    expect(trayBox!.y).toBeGreaterThan(450);
    expect(trayBox!.x).toBeGreaterThanOrEqual(0);
    expect(trayBox!.x + trayBox!.width).toBeLessThanOrEqual(390);
    await assertNoHorizontalOverflow(page, "One-Handed Chat + Action Tray");
    await maybeScreenshot(page, "onehand-chat-tray.png");

    // Resting: Next waiting hop chip must target live Waiting session ("Review API rate limits"), NOT stale Error ("Stale worker panic").
    const nextChip = page.getByTestId("chat-chip-next-attention");
    await expect(nextChip).toBeVisible();
    await expect(nextChip).toContainText("Review API rate limits");

    // Tap Diff tile -> opens Diff view with floating bottom `← Chat` thumb pill (no legacy mobile-back-to-agent).
    await tray.getByTestId("chat-tray-diff").click();
    await expect(tray).toHaveCount(0);
    await expect(page.getByText("MobileSwipeDrawer.tsx")).toBeVisible();
    await expect(page.getByTestId("mobile-back-to-agent")).toHaveCount(0);
    const diffBackPill = page.getByTestId("mobile-thumb-back-to-chat");
    await expect(diffBackPill).toBeVisible();
    const diffPillBox = await diffBackPill.boundingBox();
    expect(diffPillBox).not.toBeNull();
    expect(diffPillBox!.y).toBeGreaterThan(680);

    // Left-edge swipe-right from Diff returns to Chat.
    await dispatchTouchDrag(page, {
      from: { x: 10, y: 420 },
      to: { x: 160, y: 424 },
      steps: 8,
    });
    await expect(page.getByTestId("mobile-thumb-back-to-chat")).toHaveCount(0);
    await expect(page.getByTestId("chat-composer-input")).toBeVisible();

    // Open Files via `+` tray -> tap floating `← Chat` pill -> returns to Chat.
    await page.getByTestId("chat-composer-plus").click();
    await page.getByTestId("chat-tray-files").click();
    await expect(page.getByTestId("mobile-files-layer")).toBeVisible();
    await expect(page.getByTestId("mobile-thumb-back-to-chat")).toBeVisible();
    await page.getByTestId("mobile-thumb-back-to-chat").click();
    await expect(page.getByTestId("mobile-files-layer")).toHaveCount(0);

    // Open Terminal via `+` tray -> floating `← Chat` pill visible -> left-edge swipe-right returns to Chat.
    await page.getByTestId("chat-composer-plus").click();
    await page.getByTestId("chat-tray-terminal").click();
    await expect(page.getByTestId("mobile-thumb-back-to-chat")).toBeVisible();
    await dispatchTouchDrag(page, {
      from: { x: 10, y: 420 },
      to: { x: 160, y: 424 },
      steps: 8,
    });
    await expect(page.getByTestId("mobile-thumb-back-to-chat")).toHaveCount(0);
    await expect(page.getByTestId("chat-composer-input")).toBeVisible();

    // Keyboard open (390x450): `Next waiting` chip hides, accessory clearance >= 44px & follow-tail pin preserved.
    await page.getByTestId("chat-composer-input").focus();
    await page.setViewportSize({ width: 390, height: 450 });
    await expect.poll(() => page.evaluate(() => document.documentElement.dataset.mobileVvActive ?? null)).toBe("true");
    await expect(page.getByTestId("chat-chip-next-attention")).toHaveCount(0);
    const kbMetrics = await page.evaluate(() => {
      const ta = document.querySelector('[data-testid="chat-composer-input"]')! as HTMLTextAreaElement;
      const composerWrapper = ta.parentElement!.parentElement!;
      const scroller = document.querySelector('[data-testid="chat-feed-scroller"]')!;
      return {
        padBottom: Number.parseFloat(getComputedStyle(composerWrapper).paddingBottom),
        distFromBottom: Math.round(scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight),
      };
    });
    expect(kbMetrics.padBottom).toBeGreaterThanOrEqual(44);
    expect(kbMetrics.distFromBottom).toBeLessThan(96);
  });

  test("SessionWizard bottom sheet, MobileThreadSheet swipe-down, Hub left-edge back swipe, and mobile SettingsView bottom bar", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    await setupMobileShellMocks(page);
    await page.goto("/");

    await expect(page.getByTestId("mobile-home-view")).toBeVisible();

    // 1. SessionWizard opens as bottom sheet with drag handle + Cancel and dismisses on swipe-down.
    await page.getByTestId("mobile-new-session-btn").click();
    const wizard = page.getByTestId("session-wizard");
    await expect(wizard).toBeVisible();
    const wizardHandle = page.getByTestId("session-wizard-drag-handle");
    await expect(wizardHandle).toBeVisible();
    await expect(page.getByTestId("session-wizard-cancel")).toBeVisible();
    // Wait for 280ms animate-sheet-up slide-in to settle at bottom edge.
    await expect
      .poll(async () => {
        const b = await wizard.boundingBox();
        return b ? Math.abs(b.y + b.height - 844) : 999;
      })
      .toBeLessThanOrEqual(2);
    await assertNoHorizontalOverflow(page, "One-Handed SessionWizard Bottom Sheet");

    const wizardHandleBox = await wizardHandle.boundingBox();
    expect(wizardHandleBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="session-wizard-drag-handle"]',
      from: { x: wizardHandleBox!.x + wizardHandleBox!.width / 2, y: wizardHandleBox!.y + wizardHandleBox!.height / 2 },
      to: {
        x: wizardHandleBox!.x + wizardHandleBox!.width / 2,
        y: wizardHandleBox!.y + wizardHandleBox!.height / 2 + 120,
      },
      steps: 8,
    });
    await expect(wizard).toHaveCount(0);

    // 2. Mobile SettingsView renders bottom thumb category bar (`mobile-settings-bottom-bar`) + ← Done and supports left-edge back swipe.
    await page.getByTestId("mobile-settings-btn").click();
    const settingsBar = page.getByTestId("mobile-settings-bottom-bar");
    await expect(settingsBar).toBeVisible();
    await expect(page.getByTestId("mobile-settings-done")).toBeVisible();
    const settingsBarBox = await settingsBar.boundingBox();
    expect(settingsBarBox).not.toBeNull();
    expect(settingsBarBox!.y).toBeGreaterThan(720);
    expect(Math.abs(settingsBarBox!.y + settingsBarBox!.height - 844)).toBeLessThanOrEqual(2);
    const backBtnBox = await page.getByRole("button", { name: /Back/ }).boundingBox();
    expect(backBtnBox).not.toBeNull();
    expect(backBtnBox!.height).toBeGreaterThanOrEqual(44);
    await assertNoHorizontalOverflow(page, "One-Handed Mobile SettingsView");
    await maybeScreenshot(page, "onehand-settings.png");

    // Left-edge swipe-right closes Settings back to Home.
    await dispatchTouchDrag(page, {
      from: { x: 10, y: 420 },
      to: { x: 150, y: 424 },
      steps: 8,
    });
    await expect(settingsBar).toHaveCount(0);
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();

    // 3. Hub channel: MobileThreadSheet swipe-down dismiss + MobileChatTimeline left-edge swipe-right back.
    await page.getByTestId("mobile-tab-hub").click();
    await page.getByTestId("mobile-hub-tab-channels").click();
    await expect(page.getByTestId("mobile-hub-channel-all")).toBeVisible();
    await page.getByTestId("mobile-hub-channel-all").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();

    // Open thread on message #1 ("2 replies").
    const repliesBtn = page.getByRole("button", { name: /2 replies/i });
    await expect(repliesBtn).toBeVisible();
    await repliesBtn.click();
    const threadSheet = page.getByTestId("mobile-thread-sheet");
    await expect(threadSheet).toBeVisible();
    const threadHandle = page.getByTestId("mobile-thread-drag-handle");
    await expect(threadHandle).toBeVisible();
    const threadHandleBox = await threadHandle.boundingBox();
    expect(threadHandleBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="mobile-thread-drag-handle"]',
      from: { x: threadHandleBox!.x + threadHandleBox!.width / 2, y: threadHandleBox!.y + threadHandleBox!.height / 2 },
      to: {
        x: threadHandleBox!.x + threadHandleBox!.width / 2,
        y: threadHandleBox!.y + threadHandleBox!.height / 2 + 120,
      },
      steps: 8,
    });
    await expect(threadSheet).toHaveCount(0);

    // Left-edge swipe-right pops Hub channel back to Hub directory.
    await dispatchTouchDrag(page, {
      from: { x: 10, y: 420 },
      to: { x: 150, y: 424 },
      steps: 8,
    });
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    await expect(page.getByTestId("mobile-bottom-nav")).toBeVisible();
  });
});

// ---------------------------------------------------------------------------
// Remote-machine federation (`p16`) + Natural Inline Media (Images, PDF, Video)
// ---------------------------------------------------------------------------

// Real 320x180 faststart H.264 MP4 clip (1s dark slate frame) so Chrome decodes <video> metadata & duration cleanly.
const VALID_MP4_BYTES = Buffer.from(
  "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAANgbW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAAAD6AAAA+gAAQAAAQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAop0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAA+gAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAUAAAAC0AAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAPoAAAQAAABAAAAAAICbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAAAoAAAAKABVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAABrW1pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAAW1zdGJsAAAAqXN0c2QAAAAAAAAAAQAAAJlhdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAUAAtABIAAAASAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAGP//AAAAM2F2Y0MBZAAM/+EAGmdkAAys2UFBn58BEAAAAwAQAAADAKDxQplgAQAGaOvjyyLAAAAAEHBhc3AAAAABAAAAAQAAABhzdHRzAAAAAAAAAAEAAAAFAAAIAAAAABRzdHNzAAAAAAAAAAEAAAABAAAAOGN0dHMAAAAAAAAABQAAAAEAABAAAAAAAQAAKAAAAAABAAAQAAAAAAEAAAAAAAAAAQAACAAAAAAcc3RzYwAAAAAAAAABAAAAAQAAAAUAAAABAAAAKHN0c3oAAAAAAAAAAAAAAAUAAAL0AAAAEAAAAA4AAAAOAAAADgAAABRzdGNvAAAAAAAAAAEAAAOQAAAAYnVkdGEAAABabWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAbWRpcmFwcGwAAAAAAAAAAAAAAAAtaWxzdAAAACWpdG9vAAAAHWRhdGEAAAABAAAAAExhdmY1OC4yOS4xMDAAAAAIZnJlZQAAAzZtZGF0AAACrQYF//+p3EXpvebZSLeWLNgg2SPu73gyNjQgLSBjb3JlIDE1NSByMjkxNyAwYTg0ZDk4IC0gSC4yNjQvTVBFRy00IEFWQyBjb3JlYyAtIENvcHlsZWZ0IDIwMDMtMjAxOCAtIGh0dHA6Ly93d3cudmlkZW9sYW4ub3JnL3gyNjQuaHRtbCAtIG9wdGlvbnM6IGNhYmFjPTEgcmVmPTMgZGVibG9jaz0xOjA6MCBhbmFseXNlPTB4MzoweDExMyBtZT1oZXggc3VibWU9NyBwc3k9MSBwc3lfcmQ9MS4wMDowLjAwIG1peGVkX3JlZj0xIG1lX3JhbmdlPTE2IGNocm9tYV9tZT0xIHRyZWxsaXM9MSA4eDhkY3Q9MSBjcW09MCBkZWFkem9uZT0yMSwxMSBmYXN0X3Bza2lwPTEgY2hyb21hX3FwX29mZnNldD0tMiB0aHJlYWRzPTYgbG9va2FoZWFkX3RocmVhZHM9MSBzbGljZWRfdGhyZWFkcz0wIG5yPTAgZGVjaW1hdGU9MSBpbnRlcmxhY2VkPTAgYmx1cmF5X2NvbXBhdD0wIGNvbnN0cmFpbmVkX2ludHJhPTAgYmZyYW1lcz0zIGJfcHlyYW1pZD0yIGJfYWRhcHQ9MSBiX2JpYXM9MCBkaXJlY3Q9MSB3ZWlnaHRiPTEgb3Blbl9nb3A9MCB3ZWlnaHRwPTIga2V5aW50PTI1MCBrZXlpbnRfbWluPTUgc2NlbmVjdXQ9NDAgaW50cmFfcmVmcmVzaD0wIHJjX2xvb2thaGVhZD00MCByYz1jcmYgbWJ0cmVlPTEgY3JmPTIzLjAgcWNvbXA9MC42MCBxcG1pbj0wIHFwbWF4PTY5IHFwc3RlcD00IGlwX3JhdGlvPTEuNDAgYXE9MToxLjAwAIAAAAA/ZYiEABL//ujJ/MstTSZ00biPOpaccwj0dMOr1HKPkNoxF5REMAAYCKKEjw2yIi9U7A5AAACJg/44tlMlm8aXAAAADEGaJGxD//6plgACBgAAAApBnkJ4gh8AAFTBAAAACgGeYXRD/wAAu4AAAAAKAZ5jakP/AAC7gQ==",
  "base64",
);

const VALID_PNG_BYTES = fs.readFileSync(new URL("../public/icon-512.png", import.meta.url));

const VALID_PDF_BYTES = Buffer.from(
  "%PDF-1.4\n1 0 obj<< /Type /Catalog /Pages 2 0 R >>endobj\n2 0 obj<< /Type /Pages /Kids [3 0 R] /Count 1 >>endobj\n3 0 obj<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] >>endobj\nxref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \ntrailer<< /Size 4 /Root 1 0 R >>\nstartxref\n190\n%%EOF\n",
  "utf8",
);

const REMOTE_P16_WAITING_ID = "remote::p16::fb44b305731d43a2";
const REMOTE_P16_IDLE_UNREAD_ID = "remote::p16::cc88dd2211009988";
const REMOTE_P16_IDLE_ID = "remote::p16::aa99cc1122334455";

interface RemoteMediaMockState {
  sessions: MockSession[];
  pasteImageCalls: Array<{ sessionId: string; contentType: string }>;
  pdfRangeRequests: string[];
}

async function setupRemoteAndMediaMocks(page: Page): Promise<RemoteMediaMockState> {
  const base = await setupMobileShellMocks(page);
  const now = Date.now();
  const isoAgo = (minutes: number) => new Date(now - minutes * 60_000).toISOString();

  const remoteSessions: MockSession[] = [
    {
      id: REMOTE_P16_WAITING_ID,
      title: "Email digest & charts",
      project_path: "/home/jixing/Code/email",
      main_repo_path: "/home/jixing/Code/email",
      group_path: "p16",
      tool: "claude",
      status: "Waiting",
      yolo_mode: false,
      created_at: isoAgo(120),
      last_accessed_at: isoAgo(1),
      last_error: null,
      branch: "feat/inline-media",
      is_sandboxed: false,
      has_terminal: true,
      profile: "remote:p16",
      workspace_repos: [],
      unread: true,
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      remote_session_id: "fb44b305731d43a2",
    },
    {
      id: REMOTE_P16_IDLE_UNREAD_ID,
      title: "Nightly eval report",
      project_path: "/home/jixing/Code/evals",
      main_repo_path: "/home/jixing/Code/evals",
      group_path: "p16",
      tool: "claude",
      status: "Idle",
      yolo_mode: false,
      created_at: isoAgo(80),
      last_accessed_at: isoAgo(6),
      idle_entered_at: isoAgo(6),
      last_error: null,
      branch: "eval/v4",
      is_sandboxed: false,
      has_terminal: true,
      profile: "remote:p16",
      workspace_repos: [],
      unread: true,
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      remote_session_id: "cc88dd2211009988",
    },
    {
      id: REMOTE_P16_IDLE_ID,
      title: "GPU training monitor",
      // Same repo path as workstation local sessions to verify per-machine separation.
      project_path: "/home/jixing/Code/agents-of-empire",
      main_repo_path: "/home/jixing/Code/agents-of-empire",
      group_path: "p16/gpu",
      tool: "codex",
      status: "Idle",
      yolo_mode: false,
      created_at: isoAgo(45),
      last_accessed_at: isoAgo(12),
      idle_entered_at: isoAgo(12),
      last_error: null,
      branch: "exp/cuda-v2",
      is_sandboxed: false,
      has_terminal: true,
      profile: "remote:p16",
      workspace_repos: [],
      remote_machine_host: "p16",
      remote_machine_label: "p16",
      remote_session_id: "aa99cc1122334455",
    },
  ];

  const allSessions: MockSession[] = [...base.sessions.slice(0, 4), ...remoteSessions, ...base.sessions.slice(4)];
  const mockState: RemoteMediaMockState = {
    sessions: allSessions,
    pasteImageCalls: [],
    pdfRangeRequests: [],
  };

  const mediaFeedItems = [
    {
      kind: "message",
      role: "user",
      text: "Share the updated p16 screenshot, architecture PDF, and demo recording.",
      ts: now - 180_000,
    },
    {
      kind: "message",
      role: "agent",
      text: "Artifacts ready on `p16`: `screenshots/ui-preview.png`, `reports/q4-architecture.pdf`, `recordings/demo.mp4` (and missing `missing/ghost-404.png` hides cleanly).",
      ts: now - 60_000,
    },
  ];

  const mediaFiles = [
    "screenshots/ui-preview.png",
    "reports/q4-architecture.pdf",
    "recordings/demo.mp4",
    "src/main.rs",
  ];

  await page.route("**/api/sessions", (r) => {
    if (r.request().method() === "POST") return r.fulfill({ status: 400 });
    return r.fulfill({ json: { sessions: mockState.sessions, workspace_ordering: [] } });
  });

  await page.route("**/api/sessions/*/feed*", (r) =>
    r.fulfill({
      json: {
        supported: true,
        conversation: "conv-remote-media",
        total: mediaFeedItems.length,
        start: 0,
        items: mediaFeedItems,
        permission: { allow_always: true },
      },
    }),
  );

  await page.route("**/api/sessions/*/acp/files*", (r) => r.fulfill({ json: { files: mediaFiles } }));

  await page.route("**/api/sessions/*/paste-image*", (r) => {
    const match = r
      .request()
      .url()
      .match(/\/api\/sessions\/([^/?]+)\/paste-image/);
    const sessionId = match ? decodeURIComponent(match[1]) : "";
    mockState.pasteImageCalls.push({
      sessionId,
      contentType: r.request().headers()["content-type"] ?? "",
    });
    return r.fulfill({ json: { path: "/tmp/p16-upload-01.png" } });
  });

  await page.route("**/api/sessions/*/media*", (r) => {
    const url = new URL(r.request().url());
    const mediaPath = url.searchParams.get("path") ?? "";
    if (mediaPath === "screenshots/ui-preview.png") {
      return r.fulfill({
        status: 200,
        headers: {
          "Content-Type": "image/png",
          "Cache-Control": "private, max-age=60",
        },
        body: VALID_PNG_BYTES,
      });
    }
    if (mediaPath === "recordings/demo.mp4") {
      return r.fulfill({
        status: 200,
        headers: {
          "Content-Type": "video/mp4",
          "Accept-Ranges": "bytes",
          "Content-Length": String(VALID_MP4_BYTES.length),
        },
        body: VALID_MP4_BYTES,
      });
    }
    if (mediaPath === "reports/q4-architecture.pdf") {
      const range = r.request().headers()["range"];
      if (range) {
        mockState.pdfRangeRequests.push(range);
        return r.fulfill({
          status: 206,
          headers: {
            "Content-Type": "application/pdf",
            "Accept-Ranges": "bytes",
            "Content-Range": "bytes 0-0/245760",
            "Content-Length": "1",
          },
          body: VALID_PDF_BYTES.subarray(0, 1),
        });
      }
      return r.fulfill({
        status: 200,
        headers: {
          "Content-Type": "application/pdf",
          "Accept-Ranges": "bytes",
          "Content-Length": String(VALID_PDF_BYTES.length),
        },
        body: VALID_PDF_BYTES,
      });
    }
    return r.fulfill({ status: 404, body: "Not found" });
  });

  return mockState;
}

test.describe("Remote-machine federation (p16) & Natural Inline Media (390x844 iPhone 13)", () => {
  test.use({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    colorScheme: "dark",
  });

  test("Remote p16 collapsible section, Swipe Drawer fixed order, Header <= 390px, and Photo upload enabled", async ({
    page,
  }) => {
    const mockState = await setupRemoteAndMediaMocks(page);
    await page.goto("/");

    await expect(page.getByTestId("mobile-home-view")).toBeVisible();

    // 1. Remote `p16` badge in Active now + collapsible `p16` remote machine section on Home.
    const activeRemoteRow = page.locator(
      `[data-testid="mobile-session-row"][data-session-id="${REMOTE_P16_WAITING_ID}"]`,
    );
    await expect(activeRemoteRow).toBeVisible();
    await expect(activeRemoteRow.getByTestId("mobile-session-remote-badge")).toContainText("p16");

    const remoteSection = page.locator('[data-testid="mobile-home-remote-machine-section"][data-remote-machine="p16"]');
    await remoteSection.scrollIntoViewIfNeeded();
    await expect(remoteSection).toBeVisible();
    await expect(remoteSection.getByTestId("mobile-home-remote-machine-attention")).toHaveText("1");
    await expect(remoteSection.getByTestId("mobile-session-remote-badge")).toHaveCount(2);
    await expect(remoteSection.getByTestId("mobile-session-remote-badge").first()).toContainText("p16");
    await expect(remoteSection.getByText("Nightly eval report")).toBeVisible();
    await expect(remoteSection.getByText("GPU training monitor")).toBeVisible();
    await assertNoHorizontalOverflow(page, "Mobile Home with Remote p16 Section");
    await maybeScreenshot(page, "phone-remote-home.png");

    // Collapsing & re-expanding remote machine section.
    const toggle = remoteSection.getByTestId("mobile-home-remote-machine-toggle");
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(remoteSection.getByText("Nightly eval report")).toHaveCount(0);
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await expect(remoteSection.getByText("Nightly eval report")).toBeVisible();

    // 2. Swipe Drawer: fixed-order `p16` section (newest created_at first, independent of Waiting status).
    await dispatchTouchDrag(page, {
      from: { x: 10, y: 380 },
      to: { x: 240, y: 384 },
      steps: 10,
    });
    const drawer = page.getByTestId("mobile-swipe-drawer");
    await expect(drawer).toBeVisible();
    const drawerRemoteSection = drawer.locator(
      '[data-testid="mobile-drawer-remote-section"][data-remote-machine="p16"]',
    );
    await expect(drawerRemoteSection).toBeVisible();
    const drawerRemoteRows = drawerRemoteSection.getByTestId("mobile-drawer-session-row");
    await expect(drawerRemoteRows).toHaveCount(3);
    // Fixed deterministic order: GPU training monitor (45m ago) -> Nightly eval (80m ago) -> Email digest (120m ago).
    await expect(drawerRemoteRows.nth(0)).toHaveAttribute("data-session-id", REMOTE_P16_IDLE_ID);
    await expect(drawerRemoteRows.nth(1)).toHaveAttribute("data-session-id", REMOTE_P16_IDLE_UNREAD_ID);
    await expect(drawerRemoteRows.nth(2)).toHaveAttribute("data-session-id", REMOTE_P16_WAITING_ID);
    await expect(drawerRemoteSection.getByTestId("mobile-drawer-remote-badge").first()).toContainText("p16");

    // Tap federated remote session row -> enters federated channel.
    await drawerRemoteRows.nth(2).click();
    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();

    // 3. MobileChannelHeader stays <= 390px with `p16` badge + Diff / Terminal / More unclipped.
    const headerBadge = page.getByTestId("mobile-header-remote-badge");
    await expect(headerBadge).toBeVisible();
    await expect(headerBadge).toContainText("p16");

    const headerBounds = await page.evaluate(() => {
      const ids = [
        "mobile-channel-header",
        "mobile-header-remote-badge",
        "mobile-header-diff",
        "mobile-header-mode-toggle",
        "mobile-header-actions",
      ];
      return Object.fromEntries(
        ids.map((id) => {
          const el = document.querySelector(`[data-testid="${id}"]`);
          if (!el) return [id, null];
          const r = el.getBoundingClientRect();
          return [id, { left: r.left, right: r.right, width: r.width, height: r.height }];
        }),
      );
    });
    expect(headerBounds["mobile-channel-header"]!.right).toBeLessThanOrEqual(390);
    expect(headerBounds["mobile-header-diff"]!.width).toBeGreaterThanOrEqual(38);
    expect(headerBounds["mobile-header-diff"]!.right).toBeLessThanOrEqual(390);
    expect(headerBounds["mobile-header-mode-toggle"]!.width).toBeGreaterThanOrEqual(38);
    expect(headerBounds["mobile-header-mode-toggle"]!.right).toBeLessThanOrEqual(390);
    expect(headerBounds["mobile-header-actions"]!.width).toBeGreaterThanOrEqual(38);
    expect(headerBounds["mobile-header-actions"]!.right).toBeLessThanOrEqual(390);

    // 4. `+` Photo upload enabled on federated `remote::p16::...` session.
    await page.getByTestId("chat-composer-plus").click();
    const tray = page.getByTestId("chat-composer-action-tray");
    await expect(tray).toBeVisible();
    await expect(tray.getByTestId("chat-composer-attach")).toBeVisible();
    await expect(tray.getByTestId("chat-composer-attach")).toBeEnabled();

    // Upload an image via file input -> proxies to encoded remote session `/paste-image`.
    await page.locator('input[type="file"][accept="image/*"]').setInputFiles({
      name: "phone-shot.png",
      mimeType: "image/png",
      buffer: VALID_PNG_BYTES,
    });
    await expect.poll(() => mockState.pasteImageCalls.length).toBe(1);
    expect(mockState.pasteImageCalls[0]!.sessionId).toBe(REMOTE_P16_WAITING_ID);
    const attachmentsBar = page.getByTestId("chat-composer-attachments");
    await expect(attachmentsBar).toBeVisible();
    await expect(attachmentsBar).toContainText("phone-shot.png");
    await expect(attachmentsBar).toContainText("Ready");
    await expect(page.getByTestId("chat-composer-send")).toBeEnabled();

    // SessionActionsSheet also displays the `p16` remote badge.
    await page.getByTestId("mobile-header-actions").click();
    await expect(page.getByTestId("session-actions-remote-badge")).toContainText("p16");
    await assertNoHorizontalOverflow(page, "Mobile Remote Session Channel + Actions Sheet");
  });

  test("Natural inline image, video, PDF (Range 0-0), 404 silent hide, WebMediaPreviewModal, and FilesPane media", async ({
    page,
  }) => {
    const mockState = await setupRemoteAndMediaMocks(page);
    await page.goto(`/session/${encodeURIComponent(REMOTE_P16_WAITING_ID)}`);

    const feed = page.getByTestId("chat-feed");
    await expect(feed).toBeVisible();

    // 1. Inline image card loads & decodes cleanly.
    const imageCard = feed
      .locator('[data-testid="inline-image-card"][data-media-path="screenshots/ui-preview.png"]')
      .last();
    await expect(imageCard).toBeVisible();
    await expect
      .poll(() => imageCard.locator("img").evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth > 0))
      .toBe(true);

    // 2. Inline <video controls playsInline> renders natively.
    const videoCard = feed.locator('[data-testid="inline-video-card"][data-media-path="recordings/demo.mp4"]');
    await expect(videoCard).toBeVisible();
    const videoEl = videoCard.locator("video");
    await expect(videoEl).toBeVisible();
    const videoAttrs = await videoEl.evaluate((v: HTMLVideoElement) => ({
      controls: v.controls,
      playsInline: v.playsInline,
    }));
    expect(videoAttrs.controls).toBe(true);
    expect(videoAttrs.playsInline).toBe(true);
    await expect.poll(() => videoEl.evaluate((v: HTMLVideoElement) => v.readyState)).toBeGreaterThanOrEqual(1);

    // 3. Inline PDF card sends `Range: bytes=0-0` probe and displays `240 KB`.
    const pdfCard = feed.locator('[data-testid="inline-pdf-card"][data-media-path="reports/q4-architecture.pdf"]');
    await expect(pdfCard).toBeVisible();
    await expect(pdfCard).toContainText("q4-architecture.pdf");
    await expect(pdfCard).toContainText("240 KB");
    expect(mockState.pdfRangeRequests).toContain("bytes=0-0");

    // 4. Missing 404 image hides silently with zero broken <img> tags.
    await expect(feed.locator('[data-media-path="missing/ghost-404.png"]')).toHaveCount(0);
    const brokenImgs = await feed
      .locator("img")
      .evaluateAll((imgs) => imgs.filter((el) => (el as HTMLImageElement).naturalWidth === 0).length);
    expect(brokenImgs).toBe(0);

    await assertNoHorizontalOverflow(page, "Mobile Federated Chat Feed with Inline Media");
    await feed.getByTestId("chat-feed-scroller").evaluate((el) => {
      el.scrollTop = el.scrollHeight;
    });
    await maybeScreenshot(page, "phone-inline-media.png");

    // 5. Tap inline image card -> WebMediaPreviewModal opens with safe-area styling & swipe-down dismiss.
    await imageCard.click();
    const modal = page.getByTestId("media-preview-modal");
    await expect(modal).toBeVisible();
    await expect(modal).toHaveAttribute("data-no-swipe-drawer", "true");
    await expect(modal.locator("img")).toBeVisible();
    await expect(modal.getByTestId("media-preview-actions")).toBeVisible();
    await expect(modal.getByRole("button", { name: "Zoom in to 2x" })).toBeVisible();
    await expect(modal.getByRole("link", { name: "Download" })).toBeVisible();
    await assertNoHorizontalOverflow(page, "Mobile WebMediaPreviewModal Image");
    await maybeScreenshot(page, "phone-media-modal.png");

    // Swipe down on media stage -> modal dismisses cleanly.
    const stageBox = await modal.getByTestId("media-preview-stage").boundingBox();
    expect(stageBox).not.toBeNull();
    await dispatchTouchDrag(page, {
      selector: '[data-testid="media-preview-stage"]',
      from: { x: stageBox!.x + stageBox!.width / 2, y: stageBox!.y + 120 },
      to: { x: stageBox!.x + stageBox!.width / 2, y: stageBox!.y + 300 },
      steps: 10,
    });
    await expect(modal).toHaveCount(0);

    // 6. Tap inline PDF card -> WebMediaPreviewModal opens with `Open Full PDF` button & iframe.
    await pdfCard.click();
    await expect(modal).toBeVisible();
    await expect(modal.getByRole("link", { name: "Open Full PDF" })).toBeVisible();
    await expect(modal.locator("iframe")).toBeVisible();
    await modal.getByRole("button", { name: "Close media preview" }).click();
    await expect(modal).toHaveCount(0);

    // 7. FilesPane media badges (`IMG`, `PDF`, `VID`) + inline media viewer + 1-tap fullscreen.
    await page.getByTestId("chat-composer-plus").click();
    await page.getByTestId("chat-tray-files").click();
    const filesLayer = page.getByTestId("mobile-files-layer");
    await expect(filesLayer).toBeVisible();
    await expect(filesLayer.getByRole("button", { name: /screenshots\/ui-preview\.png/ })).toContainText("IMG");
    await expect(filesLayer.getByRole("button", { name: /reports\/q4-architecture\.pdf/ })).toContainText("PDF");
    await expect(filesLayer.getByRole("button", { name: /recordings\/demo\.mp4/ })).toContainText("VID");

    await filesLayer.getByRole("button", { name: /screenshots\/ui-preview\.png/ }).click();
    const inlineViewer = filesLayer.getByTestId("inline-media-file-viewer");
    await expect(inlineViewer).toBeVisible();
    await expect(inlineViewer.locator("img")).toBeVisible();
    await inlineViewer.getByRole("button", { name: "Open fullscreen preview" }).click();
    await expect(page.getByTestId("media-preview-modal")).toBeVisible();
    await page.getByTestId("media-preview-modal").getByRole("button", { name: "Close media preview" }).click();
    await expect(page.getByTestId("media-preview-modal")).toHaveCount(0);
    await inlineViewer.getByRole("button", { name: "Back to files" }).click();
    await expect(filesLayer.getByRole("button", { name: /screenshots\/ui-preview\.png/ })).toBeVisible();
  });
});

test.describe("Remote-machine federation (p16) & Natural Inline Media (1280x800 Desktop)", () => {
  test.use({
    viewport: { width: 1280, height: 800 },
    hasTouch: false,
    isMobile: false,
    colorScheme: "dark",
  });

  test("Desktop renders federated p16 session in sidebar and FilesPane inline media preview + modal", async ({
    page,
  }) => {
    await setupRemoteAndMediaMocks(page);
    await page.goto(`/session/${encodeURIComponent(REMOTE_P16_WAITING_ID)}`);

    // Sidebar displays federated remote session link with encoded route.
    await expect(page.locator(`a[href="/session/${encodeURIComponent(REMOTE_P16_WAITING_ID)}"]`).first()).toBeVisible();

    // Open Files pane on desktop -> media badges (IMG/PDF/VID) & inline preview + fullscreen modal work cleanly.
    await page.getByRole("button", { name: "Toggle files pane" }).click();
    await expect(page.getByRole("button", { name: /screenshots\/ui-preview\.png/ })).toContainText("IMG");
    await expect(page.getByRole("button", { name: /reports\/q4-architecture\.pdf/ })).toContainText("PDF");
    await expect(page.getByRole("button", { name: /recordings\/demo\.mp4/ })).toContainText("VID");

    await page.getByRole("button", { name: /screenshots\/ui-preview\.png/ }).click();
    const inlineViewer = page.getByTestId("inline-media-file-viewer");
    await expect(inlineViewer).toBeVisible();
    await expect(inlineViewer.locator("img")).toBeVisible();
    await inlineViewer.getByRole("button", { name: "Open fullscreen preview" }).click();

    const modal = page.getByTestId("media-preview-modal");
    await expect(modal).toBeVisible();
    await expect(modal.locator("img")).toBeVisible();
    await modal.getByRole("button", { name: "Close media preview" }).click();
    await expect(modal).toHaveCount(0);

    await inlineViewer.getByRole("button", { name: "Back to files" }).click();
    await page.getByRole("button", { name: /reports\/q4-architecture\.pdf/ }).click();
    await expect(inlineViewer).toBeVisible();
    await expect(inlineViewer.getByRole("link", { name: "Open Full PDF" })).toBeVisible();
    await assertNoHorizontalOverflow(page, "Desktop Federated Session with Inline Media");
  });
});

test.describe("Agent-to-Agent Chats UX & 1-tap Session Entry (390x844 iOS Standalone PWA)", () => {
  test.use({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    colorScheme: "dark",
    userAgent: IOS_STANDALONE_UA,
  });

  test("Chats naming, 1-to-1 pair directory & timeline, + New Chat picker, in-session entry points, and Home/Drawer ✦ N direct jump", async ({
    page,
  }) => {
    await installIosStandalonePwaEmulation(page);
    const state = await setupMobileShellMocks(page);
    await page.goto("/");

    // 1. Bottom nav, Activity, and Swipe Drawer use `Chats` (never `Hub`).
    const bottomNav = page.getByTestId("mobile-bottom-nav");
    await expect(bottomNav).toBeVisible();
    const chatsTabBtn = page.getByTestId("mobile-tab-hub");
    await expect(chatsTabBtn).toContainText("Chats");
    await expect(chatsTabBtn).not.toContainText("Hub");

    await page.getByTestId("mobile-tab-activity").click();
    const activityView = page.getByTestId("mobile-activity-view");
    await expect(activityView).toBeVisible();
    await expect(activityView.getByRole("tab", { name: /Chats/ })).toBeVisible();
    await expect(activityView.getByText("Agent Chats", { exact: true })).toBeVisible();
    await expect(activityView.getByRole("button", { name: "Open Chats ›" })).toBeVisible();

    // Open Swipe Drawer and confirm nav tile says `Chats`.
    await page.getByTestId("mobile-tab-home").click();
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    const swipeDrawer = page.getByTestId("mobile-swipe-drawer");
    await dispatchTouchDrag(page, {
      from: { x: 20, y: 420 },
      to: { x: 260, y: 424 },
      steps: 10,
    });
    await expect(swipeDrawer).toHaveAttribute("data-open", "true");
    await expect(swipeDrawer.getByTestId("mobile-drawer-nav-hub")).toContainText("Chats");
    await expect(swipeDrawer.getByTestId("mobile-drawer-nav-hub")).not.toContainText("Hub");
    await page.getByTestId("mobile-swipe-drawer-backdrop").click({ position: { x: 360, y: 420 }, force: true });
    await expect(swipeDrawer).toHaveAttribute("data-open", "false");

    // 2. Default `Chats` tab shows 1-to-1 PeerA ↔ PeerB pairs (live + archived/offline) and hides #all-agents / #group.
    await chatsTabBtn.click();
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Agent Chat" })).toBeVisible();
    await expect(page.getByTestId("mobile-hub-tab-chats")).toHaveAttribute("aria-selected", "true");
    await expect(page.getByTestId("mobile-hub-tab-agents")).toHaveAttribute("aria-selected", "false");
    await expect(page.getByTestId("mobile-hub-tab-channels")).toHaveAttribute("aria-selected", "false");

    const livePairRow = page.getByTestId("mobile-hub-pair-pair:sess-running-1:sess-waiting-1");
    const archivedPairRow = page.getByTestId("mobile-hub-pair-pair:arch-vision-paper:arch-vision-racing");
    await expect(livePairRow).toBeVisible();
    await expect(archivedPairRow).toBeVisible();
    await expect(livePairRow).toContainText("Auth middleware fix");
    await expect(livePairRow).toContainText("PWA touch drawer polish");
    await expect(livePairRow).toContainText("↔");
    // Archived/offline pair preserves real peer titles (not raw IDs) and renders overlapping dual avatars.
    await expect(archivedPairRow).toContainText("vision-racing");
    await expect(archivedPairRow).toContainText("vision-racing-paper");
    await expect(archivedPairRow).toContainText("9 pages READY");
    expect(await livePairRow.locator("img").count()).toBe(2);

    // Zero broadcast/group channel clutter on default Chats tab.
    await expect(page.getByTestId("mobile-hub-channel-all")).toHaveCount(0);
    await expect(page.getByTestId("mobile-hub-group-mobile-redesign")).toHaveCount(0);

    // `+ New Chat` bottom-right thumb button sits in thumb zone.
    const newChatBtn = page.getByTestId("mobile-hub-new-chat");
    await expect(newChatBtn).toBeVisible();
    const newChatBox = await newChatBtn.boundingBox();
    expect(newChatBox).not.toBeNull();
    expect(newChatBox!.x).toBeGreaterThan(200);
    expect(newChatBox!.y).toBeGreaterThan(680);

    await assertNoHorizontalOverflow(page, "Agent Chat Default Directory (390x844)");
    await maybeScreenshot(page, "chats-directory.png");

    // Channels tab reveals #all-agents and #mobile-redesign only on demand.
    await page.getByTestId("mobile-hub-tab-channels").click();
    await expect(page.getByTestId("mobile-hub-channel-all")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-group-mobile-redesign")).toBeVisible();
    await page.getByTestId("mobile-hub-tab-chats").click();

    // 3. Tap live pair -> opens pair timeline with dual-avatar header, 1-tap jump-to-session bar, and 2-pill composer switcher.
    await livePairRow.click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(bottomNav).toHaveCount(0);
    const pairTitle = page.getByTestId("mobile-hub-pair-title");
    await expect(pairTitle).toBeVisible();
    await expect(pairTitle).toContainText("Auth middleware fix");
    await expect(pairTitle).toContainText("PWA touch drawer polish");
    await expect(page.getByTestId("mobile-chat-message-13")).toBeVisible();
    await expect(page.getByTestId("mobile-chat-message-14")).toBeVisible();
    await expect(page.getByTestId("mobile-chat-message-10")).toHaveCount(0);

    // Expand 1-tap jump-to-session bar for live pair participants.
    await page.getByTestId("mobile-hub-pair-jump-trigger").click();
    const jumpBar = page.getByTestId("mobile-hub-pair-jump-bar");
    await expect(jumpBar).toBeVisible();
    await expect(jumpBar.getByTestId("mobile-hub-jump-sess-waiting-1")).toBeVisible();
    await expect(jumpBar.getByTestId("mobile-hub-jump-sess-running-1")).toBeVisible();

    // Verify 2-pill `To: PeerA | PeerB` target switcher above 16px composer.
    const targetSwitcher = page.getByTestId("mobile-pair-target-switcher");
    await expect(targetSwitcher).toBeVisible();
    const pillWaiting = page.getByTestId("mobile-pair-target-sess-waiting-1");
    const pillRunning = page.getByTestId("mobile-pair-target-sess-running-1");
    await expect(pillWaiting).toBeVisible();
    await expect(pillRunning).toBeVisible();

    await assertNoHorizontalOverflow(page, "Agent Chat Pair Timeline (390x844)");
    await maybeScreenshot(page, "chats-pair-timeline.png");

    // Toggle composer target to PeerB (`sess-running-1`), send, and confirm routing.
    await pillRunning.click();
    await expect(pillRunning).toHaveAttribute("aria-pressed", "true");
    await page.getByTestId("mobile-chat-input").fill("Double-check safe-area padding on standalone PWA.");
    await page.getByTestId("mobile-chat-send").click();
    await expect.poll(() => state.sentChatPayloads.length).toBe(1);
    expect(state.sentChatPayloads[0]).toMatchObject({
      to: "sess-running-1",
      body: "Double-check safe-area padding on standalone PWA.",
    });
    await expect(page.getByText("Double-check safe-area padding on standalone PWA.")).toBeVisible();

    // Toggle composer target to PeerA (`sess-waiting-1`), send, and confirm routing.
    await pillWaiting.click();
    await expect(pillWaiting).toHaveAttribute("aria-pressed", "true");
    await page.getByTestId("mobile-chat-input").fill("Please re-run auth unit tests.");
    await page.getByTestId("mobile-chat-send").click();
    await expect.poll(() => state.sentChatPayloads.length).toBe(2);
    expect(state.sentChatPayloads[1]).toMatchObject({
      to: "sess-waiting-1",
      body: "Please re-run auth unit tests.",
    });

    // Back to directory and test `+ New Chat` bottom sheet (Direct Chat + Agent Pair).
    await page.getByTestId("mobile-hub-back").click();
    await expect(page.getByTestId("mobile-agent-hub")).toBeVisible();
    await page.getByTestId("mobile-hub-new-chat").click();
    const newChatSheet = page.getByTestId("mobile-hub-new-chat-sheet");
    await expect(newChatSheet).toBeVisible();
    await expect(newChatSheet.getByTestId("mobile-hub-new-chat-mode-dm")).toHaveAttribute("aria-pressed", "true");
    await expect(newChatSheet.getByTestId("mobile-hub-new-chat-mode-pair")).toBeVisible();

    // Create a new Agent Pair via bottom sheet.
    await newChatSheet.getByTestId("mobile-hub-new-chat-mode-pair").click();
    await newChatSheet.getByTestId("mobile-hub-picker-agent-sess-running-2").click();
    await newChatSheet.getByTestId("mobile-hub-picker-agent-sess-waiting-2").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-pair-title")).toContainText("Index migration worker");
    await expect(page.getByTestId("mobile-hub-pair-title")).toContainText("Review API rate limits");
    await page.getByTestId("mobile-hub-back").click();

    // Open Direct Chat via `+ New Chat` sheet.
    await page.getByTestId("mobile-hub-new-chat").click();
    await page.getByTestId("mobile-hub-picker-agent-sess-running-2").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-channel-header")).toContainText("Index migration worker");
    await page.getByTestId("mobile-hub-back").click();

    // 4. Inside an active session (`sess-waiting-1`):
    //    - Header amber `✦ 2` pill fits strictly in <=390px without clipping/overlap of Diff / Terminal / ⋯
    //    - `+` tray shows `Agent Chat` tile with unread badge `2`
    //    - `SessionActionsSheet` (`⋯`) shows `Agent Chat` row with unread badge `2`
    //    - Tapping any of them opens AgentChatDrawer auto-drilled into that agent's conversation & closing returns cleanly.
    await page.goto("/session/sess-waiting-1");
    await expect(page.getByTestId("mobile-channel-header")).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toBeVisible();

    const headerPill = page.getByTestId("mobile-header-agent-chat");
    await expect(headerPill).toBeVisible();
    await expect(headerPill).toContainText("2");

    const headerElBox = await page.getByTestId("mobile-channel-header").boundingBox();
    expect(headerElBox).not.toBeNull();
    expect(headerElBox!.width).toBeLessThanOrEqual(390);
    const rightControlIds = [
      "mobile-header-agent-chat",
      "mobile-header-diff",
      "mobile-header-mode-toggle",
      "mobile-header-actions",
    ];
    const rightBoxes: Array<{ id: string; x: number; width: number }> = [];
    for (const id of rightControlIds) {
      const box = await page.getByTestId(id).boundingBox();
      expect(box, `${id} should render cleanly`).not.toBeNull();
      expect(box!.x).toBeGreaterThanOrEqual(0);
      expect(box!.x + box!.width).toBeLessThanOrEqual(390);
      rightBoxes.push({ id, x: box!.x, width: box!.width });
    }
    for (let i = 0; i < rightBoxes.length - 1; i++) {
      expect(rightBoxes[i]!.x + rightBoxes[i]!.width).toBeLessThanOrEqual(rightBoxes[i + 1]!.x + 1);
    }

    // Expand `+` thumb action tray and verify `Agent Chat` tile + unread badge `2`.
    await page.getByTestId("chat-composer-plus").click();
    const tray = page.getByTestId("chat-composer-action-tray");
    await expect(tray).toBeVisible();
    await expect(tray.getByTestId("chat-tray-agent-chat")).toBeVisible();
    await expect(tray.getByTestId("chat-tray-agent-chat-badge")).toHaveText("2");
    await assertNoHorizontalOverflow(page, "Session Header Pill + Expanded Action Tray (390x844)");
    await maybeScreenshot(page, "chats-session-header-tray.png");

    // Tap `Agent Chat` tile in `+` tray -> opens AgentChatDrawer auto-drilled into `sess-waiting-1`'s pair chat.
    await tray.getByTestId("chat-tray-agent-chat").click();
    const chatDrawer = page.getByTestId("agent-chat-drawer");
    await expect(chatDrawer).toBeVisible();
    await expect(chatDrawer.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(chatDrawer.getByTestId("mobile-hub-pair-title")).toContainText("Auth middleware fix");
    await chatDrawer.getByRole("button", { name: "Close Agent Chat" }).click();
    await expect(chatDrawer).toHaveCount(0);
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    expect(page.url()).toContain("/session/sess-waiting-1");

    // Tap header `✦ 2` pill -> opens AgentChatDrawer auto-drilled -> close returns cleanly to `/session/sess-waiting-1`.
    await headerPill.click();
    await expect(chatDrawer).toBeVisible();
    await expect(chatDrawer.getByTestId("mobile-hub-pair-title")).toContainText("Auth middleware fix");
    await chatDrawer.getByRole("button", { name: "Close Agent Chat" }).click();
    await expect(chatDrawer).toHaveCount(0);
    await expect(page.getByTestId("chat-feed")).toBeVisible();

    // Open `SessionActionsSheet` (`⋯`) -> `Agent Chat` row with unread badge `2` -> opens drawer -> close returns cleanly.
    await page.getByTestId("mobile-header-actions").click();
    const actionsSheet = page.getByTestId("session-actions-sheet");
    await expect(actionsSheet).toBeVisible();
    await expect(actionsSheet.getByTestId("session-action-agent-chat")).toBeVisible();
    await expect(actionsSheet.getByTestId("session-action-agent-chat-badge")).toHaveText("2");
    await actionsSheet.getByTestId("session-action-agent-chat").click();
    await expect(chatDrawer).toBeVisible();
    await expect(chatDrawer.getByTestId("mobile-hub-pair-title")).toContainText("Auth middleware fix");
    await chatDrawer.getByRole("button", { name: "Close Agent Chat" }).click();
    await expect(chatDrawer).toHaveCount(0);
    await expect(page.getByTestId("chat-feed")).toBeVisible();

    // 5. Direct 1-tap `✦ N` pill jump from Home row & Swipe Drawer row (WITHOUT opening session feed/terminal).
    await page.getByTestId("mobile-channel-back").click();
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    const homeRow = page.locator('[data-testid="mobile-session-row"][data-session-id="sess-waiting-1"]');
    await expect(homeRow.getByTestId("mobile-session-chat-pill")).toContainText("2");
    await homeRow.getByTestId("mobile-session-chat-pill").click();
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-pair-title")).toContainText("Auth middleware fix");
    await expect(page.getByTestId("chat-feed")).toHaveCount(0);
    expect(new URL(page.url()).pathname).toBe("/");

    // Return to Home, swipe open drawer, tap `✦ 1` on `sess-running-1` -> drawer closes & jumps straight to conversation.
    await page.getByTestId("mobile-hub-back").click();
    await page.getByTestId("mobile-tab-home").click();
    await expect(page.getByTestId("mobile-home-view")).toBeVisible();
    await dispatchTouchDrag(page, {
      from: { x: 20, y: 420 },
      to: { x: 260, y: 424 },
      steps: 10,
    });
    await expect(swipeDrawer).toHaveAttribute("data-open", "true");
    const drawerRow = swipeDrawer.locator(
      '[data-testid="mobile-drawer-session-row"][data-session-id="sess-running-1"]',
    );
    await expect(drawerRow.getByTestId("mobile-drawer-chat-pill")).toContainText("1");
    await drawerRow.getByTestId("mobile-drawer-chat-pill").click();
    await expect(swipeDrawer).toHaveAttribute("data-open", "false");
    await expect(page.getByTestId("mobile-agent-hub-channel")).toBeVisible();
    await expect(page.getByTestId("mobile-hub-pair-title")).toContainText("PWA touch drawer polish");
    await expect(page.getByTestId("chat-feed")).toHaveCount(0);
  });
});
