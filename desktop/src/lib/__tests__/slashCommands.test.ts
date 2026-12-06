import { describe, expect, it } from "vitest";
import {
  applySlashSelection,
  canonicalAgentKey,
  classifySlashInput,
  detectSlashQuery,
  extractTerminalCommandDelta,
  getFallbackSlashCommands,
  rankSlashCommands,
  stepSlashActiveIndex,
  type AgentSlashCommand,
} from "../slashCommands";

describe("slashCommands", () => {
  describe("detectSlashQuery", () => {
    it("triggers at composer start for bare `/` and partial command names", () => {
      expect(detectSlashQuery("/", 1)).toEqual({ start: 0, end: 1, query: "" });
      expect(detectSlashQuery("/sw", 3)).toEqual({ start: 0, end: 3, query: "sw" });
      expect(detectSlashQuery("  /res", 6)).toEqual({
        start: 2,
        end: 6,
        query: "res",
      });
      // Caret inside existing command token captures full token end.
      expect(detectSlashQuery("/resume", 4)).toEqual({
        start: 0,
        end: 7,
        query: "res",
      });
    });

    it("never interferes with file paths, URLs, mid-sentence text, or arguments", () => {
      expect(detectSlashQuery("check /Users/jixing/app.ts", 26)).toBeNull();
      expect(detectSlashQuery("/Users/jixing/foo.png", 21)).toBeNull();
      expect(detectSlashQuery("/Users/jixing/foo.png", 4)).toBeNull();
      expect(detectSlashQuery("https://example.com/status", 26)).toBeNull();
      expect(detectSlashQuery("/swarm build feature", 20)).toBeNull();
      expect(detectSlashQuery("/swarm ", 7)).toBeNull();
      expect(detectSlashQuery("hello\n/status", 13)).toBeNull();
    });
  });

  describe("rankSlashCommands", () => {
    const catalog = getFallbackSlashCommands("antigravity");

    it("ranks exact and prefix matches above fuzzy and description matches", () => {
      const res = rankSlashCommands(catalog, "swarm");
      expect(res[0]?.command).toBe("/swarm");
      expect(res.some((c) => c.command === "/swarm board")).toBe(true);

      const gatoRes = rankSlashCommands(catalog, "gat");
      expect(gatoRes[0]?.command).toBe("/gato");
      expect(gatoRes.some((c) => c.command === "/gato-forever")).toBe(true);
      expect(gatoRes.some((c) => c.command === "/gato-home")).toBe(true);

      expect(rankSlashCommands(catalog, "gato-f")[0]?.command).toBe("/gato-forever");
      expect(rankSlashCommands(catalog, "gato-h")[0]?.command).toBe("/gato-home");

      const resumeRes = rankSlashCommands(catalog, "res");
      expect(resumeRes[0]?.command).toBe("/resume");
    });

    it("supports fuzzy subsequence matching like `gm` -> `/grill-me`", () => {
      const res = rankSlashCommands(catalog, "gm");
      expect(res.some((c) => c.command === "/grill-me")).toBe(true);
    });

    it("steps active index circularly with keyboard navigation", () => {
      expect(stepSlashActiveIndex(0, 1, 3)).toBe(1);
      expect(stepSlashActiveIndex(2, 1, 3)).toBe(0);
      expect(stepSlashActiveIndex(0, -1, 3)).toBe(2);
      expect(stepSlashActiveIndex(0, 1, 0)).toBe(0);
    });
  });

  describe("applySlashSelection", () => {
    const catalog = getFallbackSlashCommands("antigravity");
    const swarm = catalog.find((c) => c.command === "/swarm")!;
    const status = catalog.find((c) => c.command === "/status")!;
    const resume = catalog.find((c) => c.command === "/resume")!;
    const gato = catalog.find((c) => c.command === "/gato")!;

    it("executes no-arg local, info, and optional-arg interactive commands immediately on Enter", () => {
      const q = detectSlashQuery("/st", 3)!;
      expect(applySlashSelection("/st", q, status, "execute")).toEqual({
        text: "/status",
        caret: 7,
        submitImmediately: true,
      });

      const qGato = detectSlashQuery("/ga", 3)!;
      expect(applySlashSelection("/ga", qGato, gato, "execute")).toEqual({
        text: "/gato",
        caret: 5,
        submitImmediately: true,
      });

      const qResume = detectSlashQuery("/res", 4)!;
      expect(applySlashSelection("/res", qResume, resume, "execute")).toEqual({
        text: "/resume",
        caret: 7,
        submitImmediately: true,
      });
    });

    it("completes with trailing space for commands taking required args or Tab mode", () => {
      const qSwarm = detectSlashQuery("/sw", 3)!;
      expect(applySlashSelection("/sw", qSwarm, swarm, "execute")).toEqual({
        text: "/swarm ",
        caret: 7,
        submitImmediately: false,
      });

      const qResume = detectSlashQuery("/res", 4)!;
      expect(applySlashSelection("/res", qResume, resume, "complete")).toEqual({
        text: "/resume ",
        caret: 8,
        submitImmediately: false,
      });
    });
  });

  describe("classifySlashInput", () => {
    const agyCatalog = getFallbackSlashCommands("agy");
    const claudeCatalog = getFallbackSlashCommands("claude");

    it("classifies `/gato`, `/gato-forever`, and `/gato-home` as universal local Rico actions across all agents", () => {
      for (const tool of ["agy", "claude", "codex", "gemini", "opencode"]) {
        const catalog = getFallbackSlashCommands(tool);

        const res = classifySlashInput("/gato", catalog);
        expect(res.isSlash).toBe(true);
        expect(res.command).toBe("/gato");
        expect(res.behavior).toBe("local_action");
        expect(res.localAction).toBe("gato_rico");

        const forever = classifySlashInput("/gato-forever", catalog);
        expect(forever.isSlash).toBe(true);
        expect(forever.command).toBe("/gato-forever");
        expect(forever.behavior).toBe("local_action");
        expect(forever.localAction).toBe("gato_forever");

        const home = classifySlashInput("/gato-home", catalog);
        expect(home.isSlash).toBe(true);
        expect(home.command).toBe("/gato-home");
        expect(home.behavior).toBe("local_action");
        expect(home.localAction).toBe("gato_home");
      }
    });

    it("distinguishes `/swarm board` (interactive) from `/swarm <task>` (prompt)", () => {
      const board = classifySlashInput("/swarm board", agyCatalog);
      expect(board.isSlash).toBe(true);
      expect(board.command).toBe("/swarm board");
      expect(board.behavior).toBe("interactive");

      const task = classifySlashInput("/swarm build a REST API", agyCatalog);
      expect(task.isSlash).toBe(true);
      expect(task.command).toBe("/swarm");
      expect(task.args).toBe("build a REST API");
      expect(task.behavior).toBe("prompt");
      expect(task.captureTerminalConfirmation).toBe(false);

      const bareSwarm = classifySlashInput("/swarm", agyCatalog);
      expect(bareSwarm.behavior).toBe("prompt");
      expect(bareSwarm.captureTerminalConfirmation).toBe(true);
    });

    it("classifies interactive TUI commands, terminal-output commands, and resets accurately", () => {
      const resume = classifySlashInput("/resume", claudeCatalog);
      expect(resume.behavior).toBe("interactive");

      const bareModel = classifySlashInput("/model", claudeCatalog);
      expect(bareModel.behavior).toBe("interactive");

      const explicitModel = classifySlashInput("/model claude-sonnet-4-5", claudeCatalog);
      expect(explicitModel.behavior).toBe("terminal_output");
      expect(explicitModel.args).toBe("claude-sonnet-4-5");

      const status = classifySlashInput("/status", claudeCatalog);
      expect(status.behavior).toBe("terminal_output");

      const clear = classifySlashInput("/clear", claudeCatalog);
      expect(clear.behavior).toBe("prompt");
      expect(clear.clearsConversation).toBe(true);
      expect(clear.captureTerminalConfirmation).toBe(true);

      const fork = classifySlashInput("/fork feature-spike", claudeCatalog);
      expect(fork.behavior).toBe("local_action");
      expect(fork.localAction).toBe("fork_session");
      expect(fork.args).toBe("feature-spike");
    });

    it("ignores absolute file paths and falls back safely for unknown `/foo` commands", () => {
      const filePath = classifySlashInput("/Users/jixing/Desktop/rico.png", agyCatalog);
      expect(filePath.isSlash).toBe(false);

      const unknown = classifySlashInput("/custom-unknown arg1", agyCatalog);
      expect(unknown.isSlash).toBe(true);
      expect(unknown.command).toBe("/custom-unknown");
      expect(unknown.args).toBe("arg1");
      expect(unknown.behavior).toBe("prompt");
      expect(unknown.captureTerminalConfirmation).toBe(true);
    });

    it("respects custom discovered commands in the catalog", () => {
      const custom: AgentSlashCommand[] = [
        ...claudeCatalog,
        {
          command: "/deploy",
          label: "Deploy",
          description: "Deploy branch",
          category: "custom",
          behavior: "prompt",
          takesArgs: true,
          argHint: "<env>",
          agents: ["claude"],
          source: "project",
        },
      ];
      const res = classifySlashInput("/deploy staging", custom);
      expect(res.matched?.source).toBe("project");
      expect(res.behavior).toBe("prompt");
      expect(res.args).toBe("staging");
      expect(res.captureTerminalConfirmation).toBe(false);
    });
  });

  describe("extractTerminalCommandDelta", () => {
    it("extracts only newly printed lines after scrolling and strips ANSI & prompt chrome", () => {
      const before = [
        "line-0",
        "Welcome to Claude Code",
        "──────────────────────────",
        "❯ ",
      ].join("\n");

      const after = [
        "Welcome to Claude Code",
        "──────────────────────────",
        "❯ /status",
        "\x1b[32mVersion:\x1b[0m 2.1.0",
        "\x1b[36mModel:\x1b[0m claude-opus-4-6",
        "Account: jixing@example.com",
        "──────────────────────────",
        "❯ ",
        "? for shortcuts",
      ].join("\n");

      const delta = extractTerminalCommandDelta(before, after, "/status");
      expect(delta.hasMeaningfulOutput).toBe(true);
      expect(delta.text).toBe(
        ["Version: 2.1.0", "Model: claude-opus-4-6", "Account: jixing@example.com"].join(
          "\n",
        ),
      );
      expect(delta.lineCount).toBe(3);
      expect(delta.truncated).toBe(false);
    });

    it("returns empty delta when terminal buffer did not change", () => {
      const snap = "Ready\n❯ ";
      const delta = extractTerminalCommandDelta(snap, snap, "/status");
      expect(delta.hasMeaningfulOutput).toBe(false);
      expect(delta.text).toBe("");
      expect(delta.lineCount).toBe(0);
    });

    it("extracts output cleanly after echoed command on in-place TUI redraw", () => {
      const before = "Old screen line 1\nOld screen line 2\n❯ ";
      const after = "Redrawn header\n❯ /cost\nTotal cost: $0.14\nInput tokens: 12,400\n❯ ";
      const delta = extractTerminalCommandDelta(before, after, "/cost");
      expect(delta.hasMeaningfulOutput).toBe(true);
      expect(delta.text).toBe("Total cost: $0.14\nInput tokens: 12,400");
    });

    it("extracts only the newest output when the same slash command runs twice", () => {
      const before = [
        "❯ /status",
        "Tokens: 1,000",
        "──────────────────",
        "❯ ",
      ].join("\n");
      const after = [
        "❯ /status",
        "Tokens: 1,000",
        "──────────────────",
        "❯ /status",
        "Tokens: 2,500",
        "──────────────────",
        "❯ ",
      ].join("\n");
      const delta = extractTerminalCommandDelta(before, after, "/status");
      expect(delta.hasMeaningfulOutput).toBe(true);
      expect(delta.text).toBe("Tokens: 2,500");
    });
  });

  describe("canonicalAgentKey", () => {
    it("maps common tool aliases cleanly", () => {
      expect(canonicalAgentKey("agy")).toBe("antigravity");
      expect(canonicalAgentKey("claude-code")).toBe("claude");
      expect(canonicalAgentKey("codex-cli")).toBe("codex");
      expect(canonicalAgentKey("gemini-cli")).toBe("gemini");
      expect(canonicalAgentKey("OpenCode")).toBe("opencode");
    });
  });
});
