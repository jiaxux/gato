import fs from "node:fs";
import { test, expect } from "./helpers/mockedTest";
import { devices, type Page } from "@playwright/test";
import { mockTerminalApis } from "./helpers/terminal-mocks";

// User story: on a phone a terminal agent reads like a messaging app. The
// conversation is a list of messages grouped by sender with tool work folded
// away, a text field sends to the agent, and the live terminal is one tap away.
//
// Mocked (not live): what is asserted is client-side layout, polling and
// touch-sized controls. The feed endpoint itself is covered by the Rust tests
// in `src/session/feed.rs`.
const SYSTEM_CHROME_PATH = "/usr/bin/google-chrome";
const { defaultBrowserType: _unusedBrowserType, ...iphone13 } = devices["iPhone 13"];
test.use({
  ...iphone13,
  ...(fs.existsSync(SYSTEM_CHROME_PATH)
    ? {
        launchOptions: {
          executablePath: SYSTEM_CHROME_PATH,
          args: ["--disable-gpu", "--disable-dev-shm-usage"],
        },
      }
    : {}),
});

type Item = Record<string, unknown>;

const NOW = Date.now();
// Noon yesterday, so the day dividers do not depend on when the test runs.
const YESTERDAY = new Date(NOW).setHours(12, 0, 0, 0) - 24 * 3_600_000;
const HISTORY: Item[] = [
  { kind: "message", role: "user", text: "Why is the retry test flaky?", ts: YESTERDAY },
  { kind: "message", role: "agent", text: "I will reproduce it first.", ts: YESTERDAY + 5000 },
  {
    kind: "activity",
    ts: YESTERDAY + 6000,
    tools: [
      { name: "Bash", detail: "Run the retry tests", failed: true },
      { name: "Read", detail: "net/retry.rs", failed: false },
      { name: "Read", detail: "net/clock.rs", failed: false },
    ],
  },
  { kind: "message", role: "agent", text: "It depends on **real time**.", ts: YESTERDAY + 60_000 },
  { kind: "notice", text: "You interrupted the agent.", ts: NOW },
  { kind: "message", role: "user", text: "Use a fake clock.", ts: NOW },
];

interface Feed {
  items: Item[];
  sent: string[];
  answers: string[];
}

/** Serve `feed.items` the way the server pages a feed, and record what the
 *  page sends back. */
async function mockFeed(page: Page, feed: Feed) {
  await page.route("**/api/sessions/*/feed*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const limit = Number(params.get("limit") ?? 60);
    const total = feed.items.length;
    let start = Math.max(0, total - limit);
    let end = total;
    if (params.has("from")) {
      start = Math.min(Number(params.get("from")), total);
      end = Math.min(start + limit, total);
    } else if (params.has("before")) {
      end = Math.min(Number(params.get("before")), total);
      start = Math.max(0, end - limit);
    }
    return route.fulfill({
      json: {
        supported: true,
        conversation: "conversation-1",
        total,
        start,
        items: feed.items.slice(start, end),
        permission: { allow_always: true },
      },
    });
  });
  await page.route("**/api/sessions/*/send", (route) => {
    feed.sent.push(route.request().postDataJSON().message);
    return route.fulfill({ json: { sent: true } });
  });
  await page.route("**/api/sessions/*/permission", (route) => {
    feed.answers.push(route.request().postDataJSON().choice);
    return route.fulfill({ json: { sent: true } });
  });
}

test.describe("mobile chat feed", () => {
  test("shows the conversation as grouped messages, sends a message, and switches to the terminal and back", async ({
    page,
  }) => {
    const feed: Feed = { items: [...HISTORY], sent: [], answers: [] };
    await mockTerminalApis(page);
    await mockFeed(page, feed);
    await page.goto("/session/pinch-test");

    const view = page.getByTestId("chat-feed");
    await expect(view).toBeVisible();
    await expect(page.getByTestId("chat-feed-user")).toHaveCount(2);
    // The second agent message continues the first one's group: one avatar
    // and name for the run, with the tool work folded between them.
    await expect(page.getByTestId("chat-feed-agent")).toHaveCount(2);
    await expect(page.getByTestId("chat-feed-agent").getByText("Claude", { exact: true })).toHaveCount(1);
    await expect(view.getByRole("separator").filter({ hasText: "Yesterday" })).toBeVisible();
    await expect(view.getByRole("separator").filter({ hasText: "Today" })).toBeVisible();
    await expect(view.getByText("You interrupted the agent.")).toBeVisible();
    await expect(view.locator("strong", { hasText: "real time" })).toBeVisible();

    // Tool calls are one quiet line until tapped.
    const activity = page.getByTestId("chat-feed-activity").getByRole("button");
    await expect(activity).toContainText("Bash · Read ×2");
    await expect(activity).toContainText("1 failed");
    await expect(view.getByText("net/clock.rs")).toBeHidden();
    await activity.click();
    await expect(view.getByText("net/clock.rs")).toBeVisible();

    // Sending: the message shows at once, goes to the agent, and is replaced
    // by the transcript's copy without appearing twice.
    const send = page.getByTestId("chat-composer-send");
    await expect(send).toBeDisabled();
    await page.getByTestId("chat-composer-input").fill("And run it 50 times");
    await send.click();
    await expect(page.getByTestId("chat-feed-pending")).toHaveText(/And run it 50 times/);
    await expect(page.getByTestId("chat-composer-input")).toHaveValue("");
    expect(feed.sent).toEqual(["And run it 50 times"]);
    feed.items.push(
      { kind: "message", role: "user", text: "And run it 50 times", ts: Date.now() },
      { kind: "message", role: "agent", text: "All 50 passed.", ts: Date.now() },
    );
    await expect(view.getByText("All 50 passed.")).toBeVisible();
    await expect(page.getByTestId("chat-feed-pending")).toHaveCount(0);
    await expect(view.getByText("And run it 50 times")).toHaveCount(1);

    // The terminal is one tap away, the choice sticks, and chat is one tap back.
    await page.getByTestId("mobile-header-mode-toggle").click();
    await expect(view).toBeHidden();
    await expect(page.locator("[data-term]")).toBeVisible();
    await page.reload();
    await expect(page.getByTestId("mobile-thumb-back-to-chat")).toBeVisible();
    await page.getByTestId("mobile-thumb-back-to-chat").click();
    await expect(page.getByTestId("chat-feed")).toBeVisible();
  });

  test("offers Allow and Deny only for a pending tool call", async ({ page }) => {
    const feed: Feed = { items: [...HISTORY], sent: [], answers: [] };
    // The agent is waiting on the user.
    await mockTerminalApis(page, { status: "Waiting" });
    await mockFeed(page, feed);
    await page.goto("/session/pinch-test");

    // Its last word was a message, so it asked something: Allow / Deny would
    // pick one of its options blindly.
    await expect(page.getByTestId("chat-feed")).toBeVisible();
    await expect(page.getByText("Claude is waiting for your answer.")).toBeVisible();
    await expect(page.getByTestId("chat-feed-permission")).toHaveCount(0);

    feed.items.push({
      kind: "activity",
      ts: Date.now(),
      tools: [{ name: "Bash", detail: "Push the fix to main", failed: false }],
    });
    const bar = page.getByTestId("chat-feed-permission");
    await expect(bar).toContainText("Bash: Push the fix to main");
    await bar.getByRole("button", { name: "Allow", exact: true }).click();
    await expect.poll(() => feed.answers).toEqual(["allow"]);
    await bar.getByRole("button", { name: "Deny" }).click();
    await expect.poll(() => feed.answers).toEqual(["allow", "deny"]);
  });

  test("falls back to the terminal when the session has no feed", async ({ page }) => {
    await mockTerminalApis(page);
    await page.goto("/session/pinch-test");
    await expect(page.locator("[data-term]")).toBeVisible();
    await expect(page.getByTestId("chat-feed")).toHaveCount(0);
    await expect(page.getByTestId("mobile-show-chat")).toHaveCount(0);
  });
});
