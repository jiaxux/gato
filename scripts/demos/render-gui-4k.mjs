#!/usr/bin/env node
/**
 * Render Gato Desktop (`Gato.app`) 4K (3840x2160 @ 60fps) flagship showcase
 * videos directly from the REAL built React/Vite bundle (`desktop/dist`),
 * framed in an Apple Liquid Glass macOS studio stage.
 *
 * Uses headless Google Chrome via playwright-core at 1920x1080 @ deviceScaleFactor 2
 * (= exact 3840x2160 RGBA) with a hybrid virtual animation clock so CSS keyframes
 * (`LiveThinkingRow` spinner/shimmer, `RicoWalkOverlay` 4-frame NY12 sprite trot,
 * transitions) step at locked 60.000fps with zero dropped frames, piped directly
 * into ffmpeg libx264 (-crf 17, yuv420p, +faststart).
 *
 * Usage:
 *   node scripts/demos/render-gui-4k.mjs [--only desktop-chat-media] [--fps 60]
 */

import { createRequire } from "node:module";
import { createServer } from "node:http";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "..", "..");
const DESKTOP_DIST = join(REPO_ROOT, "desktop", "dist");
const WEBSITE_GATO_DIR = "/Users/jixing/Code/website/jiaxux.ing/assets/img/gato";
const README_DEMOS_DIR = join(REPO_ROOT, "assets", "demos");
const FIXTURE_DIR = process.env.GATO_FIXTURE_DIR || "/tmp/gato-demo-fixtures";
const QA_DIR = "/tmp/gato-demo-qa";
const CHROME_PATH = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

const require = createRequire(import.meta.url);
const { chromium } = require(join(REPO_ROOT, "web", "node_modules", "playwright-core"));

const cliArgs = process.argv.slice(2);
const getArg = (flag, fallback) => {
  const idx = cliArgs.indexOf(flag);
  return idx >= 0 && cliArgs[idx + 1] ? cliArgs[idx + 1] : fallback;
};
const ONLY = getArg("--only", "");
const FPS = Number(getArg("--fps", "60"));
const DT_MS = 1000 / FPS;

mkdirSync(README_DEMOS_DIR, { recursive: true });
mkdirSync(WEBSITE_GATO_DIR, { recursive: true });
mkdirSync(QA_DIR, { recursive: true });

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".svg": "image/svg+xml",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".pdf": "application/pdf",
  ".mp4": "video/mp4",
};

const MEDIA_FILES = {
  "paper.pdf": join(FIXTURE_DIR, "paper.pdf"),
  "/workspace/ml-evals/paper.pdf": join(FIXTURE_DIR, "paper.pdf"),
  "figures/loss.png": join(FIXTURE_DIR, "figures", "loss.png"),
  "/workspace/ml-evals/figures/loss.png": join(FIXTURE_DIR, "figures", "loss.png"),
  "demos/rollout-sheet.png": join(FIXTURE_DIR, "demos", "rollout-sheet.png"),
  "rico-icon.png": join(REPO_ROOT, "desktop", "public", "icons", "rico-icon.png"),
  "/workspace/ml-evals/rico-icon.png": join(REPO_ROOT, "desktop", "public", "icons", "rico-icon.png"),
};

function resolveFixtureMedia(rawPath) {
  const clean = (rawPath || "").replace(/^file:\/\//, "").split("#")[0].trim();
  if (MEDIA_FILES[clean] && existsSync(MEDIA_FILES[clean])) return MEDIA_FILES[clean];
  const base = clean.split("/").pop();
  for (const [k, v] of Object.entries(MEDIA_FILES)) {
    if ((k.endsWith("/" + base) || k === base) && existsSync(v)) return v;
  }
  return null;
}

function buildStudioHtml() {
  return `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 1920px;
    height: 1080px;
    overflow: hidden;
    background: #0b0c12;
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter", sans-serif;
    -webkit-font-smoothing: antialiased;
  }
  .studio {
    position: relative;
    width: 1920px;
    height: 1080px;
    display: flex;
    align-items: center;
    justify-content: center;
    background:
      radial-gradient(1120px 720px at 14% 12%, rgba(126, 156, 216, 0.18), transparent 62%),
      radial-gradient(960px 640px at 88% 86%, rgba(230, 195, 132, 0.12), transparent 64%),
      radial-gradient(780px 540px at 84% 14%, rgba(149, 127, 184, 0.13), transparent 60%),
      linear-gradient(155deg, #11121c 0%, #0b0c12 52%, #121420 100%);
  }
  .macos-window {
    position: relative;
    width: 1808px;
    height: 996px;
    border-radius: 16px;
    overflow: hidden;
    background: #1f1f28;
    border: 1px solid rgba(220, 215, 186, 0.16);
    box-shadow:
      0 44px 120px rgba(0, 0, 0, 0.76),
      0 0 0 1px rgba(0, 0, 0, 0.55),
      0 0 96px rgba(126, 156, 216, 0.14),
      inset 0 1px 0 rgba(255, 255, 255, 0.10);
  }
  .traffic-lights {
    position: absolute;
    left: 15px;
    top: 14px;
    z-index: 40;
    display: flex;
    align-items: center;
    gap: 8px;
    pointer-events: none;
  }
  .tl-dot {
    width: 12px;
    height: 12px;
    border-radius: 50%;
    box-shadow: inset 0 0 0 0.75px rgba(0, 0, 0, 0.28);
  }
  .tl-r { background: #ff5f57; }
  .tl-y { background: #febc2e; }
  .tl-g { background: #28c840; }
  #app-frame {
    width: 1808px;
    height: 996px;
    border: none;
    display: block;
    background: #1f1f28;
  }
  #cursor {
    position: absolute;
    left: 0;
    top: 0;
    width: 28px;
    height: 28px;
    pointer-events: none;
    z-index: 90;
    filter: drop-shadow(0 4px 10px rgba(0, 0, 0, 0.58));
    opacity: 0;
    will-change: transform, opacity;
  }
  #click-ring {
    position: absolute;
    width: 44px;
    height: 44px;
    border-radius: 50%;
    border: 2.5px solid #e6c384;
    pointer-events: none;
    z-index: 85;
    opacity: 0;
    transform: translate(-50%, -50%) scale(0.35);
  }
  #hud-pill {
    position: absolute;
    right: 76px;
    bottom: 62px;
    z-index: 80;
    display: inline-flex;
    align-items: center;
    gap: 10px;
    padding: 8px 16px;
    border-radius: 12px;
    background: rgba(22, 22, 29, 0.90);
    border: 1px solid rgba(230, 195, 132, 0.42);
    box-shadow: 0 14px 36px rgba(0, 0, 0, 0.55);
    backdrop-filter: blur(14px);
    font-size: 13.5px;
    font-weight: 500;
    color: #dcd7ba;
    opacity: 0;
    transform: translateY(8px);
    pointer-events: none;
  }
  #hud-pill kbd {
    padding: 3px 9px;
    border-radius: 6px;
    background: #2a2a37;
    border: 1px solid rgba(230, 195, 132, 0.45);
    color: #e6c384;
    font-family: "JetBrains Mono", "SF Mono", monospace;
    font-weight: 700;
    font-size: 12.5px;
  }
</style>
</head>
<body>
  <div class="studio">
    <div class="macos-window" id="win-frame">
      <div class="traffic-lights">
        <span class="tl-dot tl-r"></span>
        <span class="tl-dot tl-y"></span>
        <span class="tl-dot tl-g"></span>
      </div>
      <iframe id="app-frame" src="/index.html"></iframe>
    </div>
    <div id="click-ring"></div>
    <div id="cursor">
      <svg viewBox="0 0 28 28" width="28" height="28" xmlns="http://www.w3.org/2000/svg">
        <path d="M5 3.2 L5 23.2 L10.2 18.2 L14.4 25.4 L17.4 23.8 L13.1 16.5 L20.4 16.2 Z"
              fill="#FFFFFF" stroke="#14141C" stroke-width="1.8" stroke-linejoin="round"/>
      </svg>
    </div>
    <div id="hud-pill"></div>
  </div>
  <script>
    window.__studioWinOffset = { x: 56, y: 42 };
    window.__setCursor = function(x, y, opacity) {
      const el = document.getElementById("cursor");
      el.style.opacity = String(opacity);
      el.style.transform = "translate(" + x.toFixed(1) + "px, " + y.toFixed(1) + "px)";
    };
    window.__setClickRing = function(x, y, progress) {
      const el = document.getElementById("click-ring");
      if (progress <= 0 || progress >= 1) { el.style.opacity = "0"; return; }
      const e = 1 - Math.pow(1 - progress, 3);
      el.style.left = x.toFixed(1) + "px";
      el.style.top = y.toFixed(1) + "px";
      el.style.opacity = String((1 - e) * 0.9);
      el.style.transform = "translate(-50%, -50%) scale(" + (0.3 + e * 1.1).toFixed(3) + ")";
    };
    window.__setHud = function(key, label, alpha) {
      const el = document.getElementById("hud-pill");
      if (alpha <= 0.01) { el.style.opacity = "0"; return; }
      el.innerHTML = (key ? "<kbd>" + key + "</kbd>" : "") + "<span>" + label + "</span>";
      el.style.opacity = String(Math.max(0, Math.min(1, alpha)));
      el.style.transform = "translateY(" + ((1 - Math.max(0, Math.min(1, alpha))) * 8).toFixed(1) + "px)";
    };
  </script>
</body>
</html>`;
}

const DEMO_ORIGIN = "https://gato-demo.local";

async function installOfflineRouteHandler(context) {
  await context.route(`${DEMO_ORIGIN}/**`, async (route) => {
    const req = route.request();
    const u = new URL(req.url());
    if (u.pathname === "/__studio.html") {
      await route.fulfill({
        status: 200,
        contentType: "text/html; charset=utf-8",
        body: buildStudioHtml(),
      });
      return;
    }

    if (u.pathname === "/media") {
      const rawPath = u.searchParams.get("path") || "";
      const resolved = resolveFixtureMedia(rawPath);
      if (!resolved) {
        await route.fulfill({ status: 404, body: "Not found" });
        return;
      }
      const data = readFileSync(resolved);
      const ct = MIME[extname(resolved).toLowerCase()] || "application/octet-stream";
      const range = req.headers()["range"];
      if (range) {
        const m = /bytes=(\d+)-(\d*)/.exec(range);
        const start = m ? Number(m[1]) : 0;
        const end = m && m[2] ? Math.min(Number(m[2]), data.length - 1) : data.length - 1;
        await route.fulfill({
          status: 206,
          contentType: ct,
          headers: {
            "Content-Range": `bytes ${start}-${end}/${data.length}`,
            "Accept-Ranges": "bytes",
            "Access-Control-Allow-Origin": "*",
            "Cache-Control": "no-cache",
          },
          body: data.subarray(start, end + 1),
        });
      } else {
        await route.fulfill({
          status: 200,
          contentType: ct,
          headers: {
            "Accept-Ranges": "bytes",
            "Access-Control-Allow-Origin": "*",
            "Cache-Control": "no-cache",
          },
          body: data,
        });
      }
      return;
    }

    const relPath = u.pathname === "/" ? "/index.html" : u.pathname;
    const diskPath = join(DESKTOP_DIST, relPath);
    if (existsSync(diskPath) && statSync(diskPath).isFile()) {
      const ct = MIME[extname(diskPath).toLowerCase()] || "application/octet-stream";
      await route.fulfill({
        status: 200,
        contentType: ct,
        headers: { "Access-Control-Allow-Origin": "*" },
        body: readFileSync(diskPath),
      });
      return;
    }
    await route.fulfill({ status: 404, body: "Not found" });
  });
}

// ============================================================================
// Mock Tauri v2 Runtime + Hybrid Virtual Animation Clock (injected via initScript)
// ============================================================================
function buildTauriMockInitScript(baseUrl, scenarioName) {
  const lossBytes = statSync(join(FIXTURE_DIR, "figures", "loss.png")).size;
  const pdfBytes = statSync(join(FIXTURE_DIR, "paper.pdf")).size;
  const ricoBytes = statSync(join(REPO_ROOT, "desktop", "public", "icons", "rico-icon.png")).size;

  return `
(() => {
  if (window.location.pathname === "/__studio.html") return;

  // --------------------------------------------------------------------------
  // 1. Hybrid Virtual Clock for locked 60fps CSS + long-timer animation capture
  // --------------------------------------------------------------------------
  const origDateNow = Date.now.bind(Date);
  const origSetTimeout = window.setTimeout.bind(window);
  const origClearTimeout = window.clearTimeout.bind(window);
  const origSetInterval = window.setInterval.bind(window);
  const origClearInterval = window.clearInterval.bind(window);

  let virtualMs = 0;
  let baseWallEpoch = origDateNow();
  let nextTimerId = 100000;
  const virtualTimers = new Map();
  const animStarts = new WeakMap();
  const VIRTUAL_THRESHOLD_MS = 450;

  Date.now = () => baseWallEpoch + Math.floor(virtualMs);

  window.setTimeout = (fn, delay = 0, ...args) => {
    const ms = Number(delay) || 0;
    if (ms >= VIRTUAL_THRESHOLD_MS && typeof fn === "function") {
      const id = nextTimerId++;
      virtualTimers.set(id, { fn, args, due: virtualMs + ms, interval: 0 });
      return id;
    }
    return origSetTimeout(fn, ms, ...args);
  };
  window.clearTimeout = (id) => {
    if (virtualTimers.has(id)) { virtualTimers.delete(id); return; }
    origClearTimeout(id);
  };
  window.setInterval = (fn, delay = 0, ...args) => {
    const ms = Number(delay) || 0;
    if (ms >= VIRTUAL_THRESHOLD_MS && typeof fn === "function") {
      const id = nextTimerId++;
      virtualTimers.set(id, { fn, args, due: virtualMs + ms, interval: ms });
      return id;
    }
    return origSetInterval(fn, ms, ...args);
  };
  window.clearInterval = (id) => {
    if (virtualTimers.has(id)) { virtualTimers.delete(id); return; }
    origClearInterval(id);
  };

  function syncAnimations() {
    if (!document.getAnimations) return;
    const anims = document.getAnimations({ subtree: true });
    for (const anim of anims) {
      if (!animStarts.has(anim)) {
        animStarts.set(anim, virtualMs);
      }
      try {
        anim.pause();
        const elapsed = Math.max(0, virtualMs - animStarts.get(anim));
        anim.currentTime = elapsed;
      } catch (_) {}
    }
  }

  window.__advanceDemoFrame = (dtMs) => {
    virtualMs += dtMs;
    const toFire = [];
    for (const [id, t] of virtualTimers.entries()) {
      if (t.due <= virtualMs) {
        toFire.push([id, t]);
      }
    }
    for (const [id, t] of toFire) {
      if (!virtualTimers.has(id)) continue;
      if (t.interval > 0) {
        t.due += t.interval;
      } else {
        virtualTimers.delete(id);
      }
      try { t.fn(...t.args); } catch (e) { console.error("vtimer err", e); }
    }
    syncAnimations();
  };

  // --------------------------------------------------------------------------
  // 2. Realistic Fixture Data & Mutable Demo State
  // --------------------------------------------------------------------------
  const BASE_URL = ${JSON.stringify(baseUrl)};
  const SCENARIO = ${JSON.stringify(scenarioName)};
  const NOW_ISO = new Date(baseWallEpoch - 25000).toISOString();

  const THEME = {
    name: "kanagawa-wave",
    appearance: "dark",
    background: "#1f1f28",
    border: "#54546d",
    terminal_border: "#7e9cd8",
    selection: "#2d4f67",
    session_selection: "#2a2a37",
    title: "#7e9cd8",
    text: "#dcd7ba",
    dimmed: "#938aa9",
    hint: "#727169",
    running: "#98bb6c",
    waiting: "#e6c384",
    fresh_idle: "#7fb4ca",
    idle: "#727169",
    unread: "#ffa066",
    error: "#e46876",
    terminal_active: "#7aa89f",
    group: "#957fb8",
    search: "#ff9e3b",
    accent: "#7e9cd8",
    diff_add: "#98bb6c",
    diff_delete: "#e46876",
    diff_modified: "#e6c384",
    diff_header: "#7fb4ca",
    help_key: "#ffa066",
    branch: "#7aa89f",
    sandbox: "#d27e99",
    ansi: [
      "#16161d","#c34043","#76946a","#c0a36e","#7e9cd8","#957fb8","#6a9589","#c8c093",
      "#727169","#e82424","#98bb6c","#e6c384","#7fb4ca","#938aa9","#7aa89f","#dcd7ba"
    ],
    cursor: "#c8c093",
    cursor_text: "#1f1f28"
  };

  const cleanupDefaults = {
    delete_worktree: false,
    delete_branch: false,
    delete_sandbox: false,
    delete_to_trash: true
  };

  const sessions = [
    {
      id: "sess-train-v3",
      title: "train-v3",
      project_path: "/workspace/ml-evals",
      artifact_dir: "/workspace/ml-evals",
      group_path: "ml-evals",
      tool: "claude",
      status: "Idle",
      dormant: false,
      yolo_mode: false,
      created_at: new Date(baseWallEpoch - 1200000).toISOString(),
      last_accessed_at: NOW_ISO,
      idle_entered_at: NOW_ISO,
      last_error: null,
      branch: "feat/ricoflow-cfm",
      main_repo_path: "/workspace/ml-evals",
      base_branch: "main",
      base_branch_override: null,
      is_sandboxed: false,
      ssh_host: null,
      ssh_remote_tmux: false,
      scratch: false,
      favorited: true,
      color: null,
      urgent: false,
      pinned_at: null,
      archived_at: null,
      snoozed_until: null,
      trashed_at: null,
      unread: false,
      has_managed_worktree: true,
      has_cleanable_worktree: false,
      tie_workdir_to_name: false,
      default_name: false,
      has_terminal: true,
      profile: "default",
      cleanup_defaults: cleanupDefaults,
      remote_owner: null,
      remote_owner_key: null,
      view: "structured",
      acp_capable: true,
      acp_can_fork: true,
      acp_session_id: "acp-train-v3",
      acp_agent: "claude",
      claude_fullscreen: false,
      workspace_repos: [],
      warnings: [],
      plan_summary: null,
      chat_unread: 0,
      chat_active: true,
      swarm_active: false
    },
    {
      id: "sess-auth-refactor",
      title: "auth-refactor",
      project_path: "/workspace/core-api",
      artifact_dir: "/workspace/core-api",
      group_path: "core-api",
      tool: "antigravity",
      status: "Running",
      dormant: false,
      yolo_mode: false,
      created_at: new Date(baseWallEpoch - 900000).toISOString(),
      last_accessed_at: new Date(baseWallEpoch - 15000).toISOString(),
      idle_entered_at: null,
      last_error: null,
      branch: "feat/oauth-v2",
      main_repo_path: "/workspace/core-api",
      base_branch: "main",
      base_branch_override: null,
      is_sandboxed: false,
      ssh_host: null,
      ssh_remote_tmux: false,
      scratch: false,
      favorited: false,
      color: null,
      urgent: false,
      pinned_at: null,
      archived_at: null,
      snoozed_until: null,
      trashed_at: null,
      unread: false,
      has_managed_worktree: true,
      has_cleanable_worktree: false,
      tie_workdir_to_name: false,
      default_name: false,
      has_terminal: true,
      profile: "default",
      cleanup_defaults: cleanupDefaults,
      remote_owner: null,
      remote_owner_key: null,
      view: "structured",
      acp_capable: true,
      acp_can_fork: true,
      acp_session_id: "acp-auth",
      acp_agent: "antigravity",
      claude_fullscreen: false,
      workspace_repos: [],
      warnings: [],
      plan_summary: null,
      chat_unread: 2,
      chat_active: true,
      swarm_active: true
    },
    {
      id: "sess-paper-review",
      title: "paper-review",
      project_path: "/workspace/ml-evals",
      artifact_dir: "/workspace/ml-evals",
      group_path: "ml-evals",
      tool: "gemini",
      status: "Waiting",
      dormant: false,
      yolo_mode: false,
      created_at: new Date(baseWallEpoch - 1800000).toISOString(),
      last_accessed_at: new Date(baseWallEpoch - 120000).toISOString(),
      idle_entered_at: null,
      last_error: null,
      branch: "arxiv/ricoflow",
      main_repo_path: "/workspace/ml-evals",
      base_branch: "main",
      base_branch_override: null,
      is_sandboxed: false,
      ssh_host: null,
      ssh_remote_tmux: false,
      scratch: false,
      favorited: false,
      color: null,
      urgent: false,
      pinned_at: null,
      archived_at: null,
      snoozed_until: null,
      trashed_at: null,
      unread: false,
      has_managed_worktree: false,
      has_cleanable_worktree: false,
      tie_workdir_to_name: false,
      default_name: false,
      has_terminal: true,
      profile: "default",
      cleanup_defaults: cleanupDefaults,
      remote_owner: null,
      remote_owner_key: null,
      view: "structured",
      acp_capable: true,
      acp_can_fork: false,
      acp_session_id: null,
      acp_agent: null,
      claude_fullscreen: false,
      workspace_repos: [],
      warnings: [],
      plan_summary: null,
      chat_unread: 0,
      chat_active: false,
      swarm_active: false
    },
    {
      id: "sess-lua-config",
      title: "lua-config",
      project_path: "/workspace/core-api",
      artifact_dir: "/workspace/core-api",
      group_path: "core-api",
      tool: "codex",
      status: "Idle",
      dormant: false,
      yolo_mode: false,
      created_at: new Date(baseWallEpoch - 3600000).toISOString(),
      last_accessed_at: new Date(baseWallEpoch - 240000).toISOString(),
      idle_entered_at: new Date(baseWallEpoch - 240000).toISOString(),
      last_error: null,
      branch: "main",
      main_repo_path: "/workspace/core-api",
      base_branch: "main",
      base_branch_override: null,
      is_sandboxed: false,
      ssh_host: null,
      ssh_remote_tmux: false,
      scratch: false,
      favorited: false,
      color: null,
      urgent: false,
      pinned_at: null,
      archived_at: null,
      snoozed_until: null,
      trashed_at: null,
      unread: false,
      has_managed_worktree: false,
      has_cleanable_worktree: false,
      tie_workdir_to_name: false,
      default_name: false,
      has_terminal: true,
      profile: "default",
      cleanup_defaults: cleanupDefaults,
      remote_owner: null,
      remote_owner_key: null,
      view: "structured",
      acp_capable: true,
      acp_can_fork: false,
      acp_session_id: null,
      acp_agent: null,
      claude_fullscreen: false,
      workspace_repos: [],
      warnings: [],
      plan_summary: null,
      chat_unread: 0,
      chat_active: false,
      swarm_active: false
    }
  ];

  // Timelines per session
  let timelineSeq = 1;
  const timelines = {
    "sess-train-v3": {
      agentRunning: false,
      items: [
        {
          id: "m-init-user",
          role: "user",
          markdown: "Summarize the 100k-step **RicoFlow v3** run on 8×A100.",
          thinking: null,
          toolCalls: [],
          timestamp: new Date(baseWallEpoch - 45000).toISOString(),
          turnId: "t-1",
          streaming: false
        },
        {
          id: "m-init-asst",
          role: "assistant",
          markdown: "Evaluation completed across 5 seeds with **96.4% zero-shot success** and **1.8 ms** 2-step midpoint ODE latency (perplexity dropped **31.2%** vs DDIM-16). Ready to inspect the contraction derivation and preprint figures.",
          thinking: "Checked checkpoint metrics across all 8 A100 workers and verified FP16 TensorRT latency.",
          toolCalls: [
            {
              id: "tc-eval",
              name: "run_eval_suite",
              status: "done",
              inputSummary: "eval.py --ckpt ricoflow-v3.pt --seeds 5",
              outputPreview: "success=96.4% ppl=1.28 latency=1.8ms",
              filePath: null
            }
          ],
          timestamp: new Date(baseWallEpoch - 32000).toISOString(),
          turnId: "t-1",
          streaming: false
        }
      ]
    },
    "sess-auth-refactor": {
      agentRunning: false,
      items: [
        {
          id: "a-u1",
          role: "user",
          markdown: "Migrate token verification to **Ed25519 JWKS rotation** with constant-time key lookup and verify with \`cargo test\`.",
          thinking: null,
          toolCalls: [],
          timestamp: new Date(baseWallEpoch - 60000).toISOString(),
          turnId: "at-1",
          streaming: false
        },
        {
          id: "a-m1",
          role: "assistant",
          markdown: "Refactored \`src/auth/token_service.rs\` and \`src/routes/oauth_v2.rs\` with zero-downtime key-set rotation and PKCE S256 verification.\\n\\n- **48 / 48** unit & integration tests passing in \`0.41s\`\\n- Verified zero allocation overhead on the hot \`verify_bearer()\` path\\n- Confirmed \`POST /api/v2/token\` compatibility with \`train-v3\` via **Agent Chat**",
          thinking: "Audited JWKS cache invalidation under concurrent refresh bursts and verified Ed25519 signature verification latency.",
          toolCalls: [
            {
              id: "tc-edit-1",
              name: "edit_file",
              status: "done",
              inputSummary: "src/auth/token_service.rs (+42 -11)",
              outputPreview: "Updated verify_bearer() with Ed25519 JWKS ring",
              filePath: "src/auth/token_service.rs"
            },
            {
              id: "tc-test-1",
              name: "cargo_test",
              status: "done",
              inputSummary: "cargo test --package core-api --lib",
              outputPreview: "test result: ok. 48 passed; 0 failed",
              filePath: null
            }
          ],
          timestamp: new Date(baseWallEpoch - 18000).toISOString(),
          turnId: "at-1",
          streaming: false
        }
      ]
    }
  };

  const SLASH_COMMANDS = [
    { command: "/swarm", label: "/swarm", description: "Coordinate parallel worker agents on the shared board", category: "workflow", behavior: "prompt", takesArgs: true, argHint: "<goal>", agents: ["claude", "antigravity"], source: "builtin" },
    { command: "/resume", label: "/resume", description: "Resume a previous agent conversation interactively", category: "interactive", behavior: "interactive", takesArgs: false, argHint: null, agents: ["claude", "codex"], source: "builtin" },
    { command: "/status", label: "/status", description: "Show active model, context window & hook status", category: "info", behavior: "terminal_output", takesArgs: false, argHint: null, agents: ["claude", "antigravity"], source: "builtin" },
    { command: "/model", label: "/model", description: "Switch active reasoning model interactively", category: "interactive", behavior: "interactive", takesArgs: false, argHint: null, agents: ["claude", "codex", "gemini"], source: "builtin" },
    { command: "/gato", label: "/gato", description: "Summon Rico to trot across the workspace", category: "session", behavior: "local_action", takesArgs: false, argHint: null, agents: ["claude", "antigravity", "codex", "gemini"], source: "builtin" },
    { command: "/compact", label: "/compact", description: "Summarize conversation context to free tokens", category: "session", behavior: "prompt", takesArgs: false, argHint: null, agents: ["claude"], source: "builtin" },
  ];

  const DIFF_FILES = [
    { path: "src/auth/token_service.rs", old_path: null, status: "modified", additions: 24, deletions: 6, repo_name: "core-api" },
    { path: "src/routes/oauth_v2.rs", old_path: null, status: "modified", additions: 18, deletions: 4, repo_name: "core-api" },
    { path: "tests/pkce_rotation.rs", old_path: null, status: "added", additions: 31, deletions: 0, repo_name: "core-api" },
  ];

  const TOKEN_PATCH = [
    "@@ -42,14 +42,26 @@ impl TokenService {",
    "     pub async fn verify_bearer(&self, raw: &str) -> Result<Claims, AuthError> {",
    "         let header = decode_header(raw).map_err(|_| AuthError::MalformedHeader)?;",
    "-        let key = self.legacy_hmac_key();",
    "-        let mut validation = Validation::new(Algorithm::HS256);",
    "+        let kid = header.kid.as_deref().ok_or(AuthError::MissingKeyId)?;",
    "+        let jwk = self.jwks_ring.resolve_active(kid).await?;",
    "+        let mut validation = Validation::new(Algorithm::EdDSA);",
    "+        validation.leeway = 30;",
    "+        validation.set_audience(&[\\"gato-api-v2\\"]);",
    " ",
    "-        decode::<Claims>(raw, &key, &validation)",
    "-            .map(|data| data.claims)",
    "-            .map_err(|_| AuthError::InvalidSignature)",
    "+        let token_data = decode::<Claims>(raw, &jwk.decoding_key, &validation)",
    "+            .map_err(|err| AuthError::VerificationFailed(err.to_string()))?;",
    "+        if token_data.claims.pkce_bound && !jwk.supports_pkce() {",
    "+            return Err(AuthError::KeyDowngradeRejected);",
    "+        }",
    "+        Ok(token_data.claims)",
    "     }",
    " }",
  ].join("\\n");

  const CHAT_PEERS = [
    { id: "sess-auth-refactor", title: "auth-refactor", tool: "antigravity", status: "Running", state: "live", group: "core-api", path: "/workspace/core-api", is_self: true, is_structured: true, unread: 0 },
    { id: "sess-train-v3", title: "train-v3", tool: "claude", status: "Idle", state: "live", group: "ml-evals", path: "/workspace/ml-evals", is_self: false, is_structured: true, unread: 0 },
    { id: "sess-lua-config", title: "lua-config", tool: "codex", status: "Idle", state: "live", group: "core-api", path: "/workspace/core-api", is_self: false, is_structured: true, unread: 0 },
    { id: "sess-paper-review", title: "paper-review", tool: "gemini", status: "Waiting", state: "live", group: "ml-evals", path: "/workspace/ml-evals", is_self: false, is_structured: true, unread: 0 },
  ];

  const CHAT_MESSAGES = [
    {
      seq: 14,
      ts: new Date(baseWallEpoch - 95000).toISOString(),
      from_id: "sess-auth-refactor",
      from_title: "auth-refactor",
      from_tool: "antigravity",
      to_id: "sess-train-v3",
      to_group: null,
      to_title: "train-v3",
      reply_to: null,
      kind: "ask",
      body: "Does the 8×A100 checkpoint uploader expect \`POST /api/v2/token\` with Ed25519 JWKS?",
      delivered: true
    },
    {
      seq: 15,
      ts: new Date(baseWallEpoch - 52000).toISOString(),
      from_id: "sess-train-v3",
      from_title: "train-v3",
      from_tool: "claude",
      to_id: "sess-auth-refactor",
      to_group: null,
      to_title: "auth-refactor",
      reply_to: 14,
      kind: "reply",
      body: "Confirmed! Switched uploader to \`POST /api/v2/token\` — p99 token verification measured at **0.42 ms** with zero retries.",
      delivered: true
    },
    {
      seq: 16,
      ts: new Date(baseWallEpoch - 16000).toISOString(),
      from_id: "sess-lua-config",
      from_title: "lua-config",
      from_tool: "codex",
      to_id: null,
      to_group: null,
      to_title: "@all",
      reply_to: null,
      kind: "broadcast",
      body: "Schema v2 frozen across all worktrees — CI checks green across Rust, TUI, and Gato Desktop ✓",
      delivered: true
    }
  ];

  // Crisp ANSI shell snapshot for xterm.js TerminalPane (SF Mono Light 300!)
  const SHELL_ANSI = [
    "\\x1b[38;2;126;156;216m❯\\x1b[0m \\x1b[38;2;220;215;186mcargo test --package core-api --lib\\x1b[0m\\r\\n",
    "\\x1b[38;2;147;138;169m   Compiling core-api v2.4.0 (/workspace/core-api)\\x1b[0m\\r\\n",
    "\\x1b[38;2;147;138;169m    Finished \`test\` profile [unoptimized + debuginfo] in 0.84s\\x1b[0m\\r\\n",
    "\\x1b[38;2;152;187;108m     Running unittests src/lib.rs (48 tests)\\x1b[0m\\r\\n\\r\\n",
    "  test auth::jwks::rotates_ed25519_keyset ... \\x1b[38;2;152;187;108mok\\x1b[0m\\r\\n",
    "  test auth::jwks::rejects_downgraded_alg ... \\x1b[38;2;152;187;108mok\\x1b[0m\\r\\n",
    "  test auth::pkce::verifies_s256_challenge ... \\x1b[38;2;152;187;108mok\\x1b[0m\\r\\n",
    "  test routes::oauth_v2::issues_bearer_jwt ... \\x1b[38;2;152;187;108mok\\x1b[0m\\r\\n\\r\\n",
    "\\x1b[38;2;152;187;108mtest result: ok.\\x1b[0m 48 passed; 0 failed; 0 ignored; finished in 0.41s\\r\\n\\r\\n",
    "\\x1b[38;2;126;156;216m❯\\x1b[0m \\x1b[38;2;220;215;186mgato chat peers\\x1b[0m\\r\\n",
    "\\x1b[38;2;122;168;159m  ● auth-refactor\\x1b[0m  antigravity  feat/oauth-v2   \\x1b[38;2;152;187;108mRunning\\x1b[0m\\r\\n",
    "\\x1b[38;2;122;168;159m  ○ train-v3     \\x1b[0m  claude       a100-cluster    \\x1b[38;2;114;113;105mIdle\\x1b[0m\\r\\n",
    "\\x1b[38;2;122;168;159m  ◉ paper-review \\x1b[0m  gemini       arxiv/ricoflow  \\x1b[38;2;230;195;132mWaiting\\x1b[0m\\r\\n",
    "\\x1b[38;2;122;168;159m  ○ lua-config   \\x1b[0m  codex        main            \\x1b[38;2;114;113;105mIdle\\x1b[0m\\r\\n\\r\\n",
    "\\x1b[38;2;126;156;216m❯\\x1b[0m "
  ].join("");

  function toBase64(str) {
    const bytes = new TextEncoder().encode(str);
    let bin = "";
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin);
  }

  // --------------------------------------------------------------------------
  // 3. Tauri v2 Internals Mock
  // --------------------------------------------------------------------------
  let nextCbId = 1;
  const callbacks = new Map();
  const eventListeners = new Map();

  function emitTauriEvent(eventName, payload) {
    const list = eventListeners.get(eventName) || [];
    for (const cbId of list) {
      const fn = callbacks.get(cbId);
      if (fn) {
        try { fn({ event: eventName, id: cbId, payload }); } catch (_) {}
      }
    }
  }

  function resolveMediaInfo(path) {
    const clean = (path || "").split("#")[0].trim();
    const fname = clean.split("/").pop() || clean;
    if (fname === "paper.pdf") {
      return { exists: true, kind: "pdf", mime: "application/pdf", sizeBytes: ${pdfBytes}, resolvedPath: "/workspace/ml-evals/paper.pdf", filename: "paper.pdf", modifiedMs: baseWallEpoch };
    }
    if (fname === "loss.png") {
      return { exists: true, kind: "image", mime: "image/png", sizeBytes: ${lossBytes}, resolvedPath: "/workspace/ml-evals/figures/loss.png", filename: "loss.png", modifiedMs: baseWallEpoch };
    }
    if (fname === "rico-icon.png") {
      return { exists: true, kind: "image", mime: "image/png", sizeBytes: ${ricoBytes}, resolvedPath: "/workspace/ml-evals/rico-icon.png", filename: "rico-icon.png", modifiedMs: baseWallEpoch };
    }
    return { exists: false, kind: null, mime: null, sizeBytes: 0, resolvedPath: null, filename: fname, modifiedMs: null };
  }

  const initialSelectedId = SCENARIO === "desktop-split-review" ? "sess-auth-refactor" : "sess-train-v3";

  window.__demoControl = {
    startThinking(sessionId, promptText) {
      const s = sessions.find(x => x.id === sessionId);
      if (s) s.status = "Running";
      const tl = timelines[sessionId];
      if (tl) {
        tl.agentRunning = true;
        tl.items.push({
          id: "u-" + (++timelineSeq),
          role: "user",
          markdown: promptText,
          thinking: null,
          toolCalls: [],
          timestamp: new Date(Date.now()).toISOString(),
          turnId: "t-live",
          streaming: false
        });
        tl.items.push({
          id: "a-stream-" + timelineSeq,
          role: "assistant",
          markdown: "",
          thinking: "Verifying Grönwall contraction inequality and compiling preprint & training curve at Retina DPI…",
          toolCalls: [
            {
              id: "tc-live-1",
              name: "compile_latex_paper",
              status: "running",
              inputSummary: "pdflatex preprint && render validation plot",
              outputPreview: null,
              filePath: null
            }
          ],
          timestamp: new Date(Date.now()).toISOString(),
          turnId: "t-live",
          streaming: true
        });
      }
      emitTauriEvent("gato:sessions-changed", { reason: "running" });
    },
    finishMathAndPdfResponse(sessionId) {
      const s = sessions.find(x => x.id === sessionId);
      if (s) s.status = "Idle";
      const tl = timelines[sessionId];
      if (tl) {
        tl.agentRunning = false;
        // Replace streaming placeholder with a brand-new immutable item so React & lastAssistantSig update cleanly
        const withoutStreaming = tl.items.filter(it => !it.streaming);
        withoutStreaming.push({
          id: "a-final-" + (++timelineSeq),
          role: "assistant",
          markdown: [
            "Here is the **RicoFlow** conditional flow-matching objective with Jacobian contraction regularization:",
            "",
            "$$",
            "\\\\mathcal{L}_{\\\\mathrm{CFM}}(\\\\theta) = \\\\mathbb{E}_{t,\\\\,\\\\mathbf{x}_0,\\\\,\\\\mathbf{x}_1}\\\\!\\\\left[ \\\\left\\\\| \\\\mathbf{v}_\\\\theta(\\\\psi_t(\\\\mathbf{x}_0), t \\\\mid \\\\mathbf{o}) - (\\\\mathbf{x}_1 - \\\\mathbf{x}_0) \\\\right\\\\|_2^2 \\\\right] + \\\\lambda_{\\\\mathrm{J}} \\\\, \\\\mathbb{E}\\\\!\\\\left[ \\\\| \\\\nabla_{\\\\mathbf{x}} \\\\mathbf{v}_\\\\theta \\\\|_F^2 \\\\right]",
            "$$",
            "",
            "By Grönwall's inequality on $V(t) = \\\\tfrac{1}{2}\\\\|\\\\tilde{\\\\mathbf{x}}_t - \\\\mathbf{x}_t\\\\|_2^2$, perturbed rollouts contract exponentially: $\\\\|\\\\tilde{\\\\mathbf{x}}_t - \\\\mathbf{x}_t\\\\|_2 \\\\le e^{-\\\\alpha t}\\\\|\\\\tilde{\\\\mathbf{x}}_0 - \\\\mathbf{x}_0\\\\|_2 + \\\\frac{\\\\epsilon_{\\\\mathrm{ode}}}{\\\\alpha}(1 - e^{-\\\\alpha t})$.",
            "",
            "- [RicoFlow Preprint](/workspace/ml-evals/paper.pdf)",
            "- [Validation Loss Curve](/workspace/ml-evals/figures/loss.png)",
          ].join("\\n"),
          thinking: "Verified optimal-transport velocity path, Grönwall contraction bound, and compiled 3-page paper.pdf.",
          toolCalls: [
            {
              id: "tc-live-done",
              name: "compile_latex_paper",
              status: "done",
              inputSummary: "pdflatex preprint && render validation plot",
              outputPreview: "Compiled 3-page preprint and 1600×960 training curve",
              filePath: null
            }
          ],
          timestamp: new Date(Date.now()).toISOString(),
          turnId: "t-live-final",
          streaming: false
        });
        tl.items = withoutStreaming;
      }
      emitTauriEvent("gato:sessions-changed", { reason: "idle" });
    }
  };

  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener(event, id) {
      const list = eventListeners.get(event);
      if (list) {
        const idx = list.indexOf(id);
        if (idx >= 0) list.splice(idx, 1);
      }
    }
  };

  window.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: { label: "main" },
      currentWebview: { label: "main" }
    },
    transformCallback(cb, once = false) {
      const id = nextCbId++;
      callbacks.set(id, (arg) => {
        if (once) callbacks.delete(id);
        return cb(arg);
      });
      return id;
    },
    unregisterCallback(id) {
      callbacks.delete(id);
    },
    convertFileSrc(path) {
      return BASE_URL + "/media?token=demo-token&path=" + encodeURIComponent(path);
    },
    async invoke(cmd, args = {}) {
      switch (cmd) {
        case "plugin:event|listen": {
          const list = eventListeners.get(args.event) || [];
          list.push(args.handler);
          eventListeners.set(args.event, list);
          return args.handler;
        }
        case "plugin:event|unlisten":
          return null;
        case "bootstrap":
          return {
            app_dir: "/Users/jixing/.gato",
            platform: "macos",
            daemon_url: null,
            daemon_running: true,
            daemon_error: null,
            gato_binary: "/Users/jixing/.local/bin/gato",
            default_profile: "default",
            tmux_socket: null,
            mux_backend: "native",
            mux_vt_engine: "libghostty-vt",
            mux_daemon_running: true,
            tmux_available: true,
            active_theme: THEME,
            available_themes: [{ name: "kanagawa-wave", appearance: "dark", background: "#1f1f28", accent: "#7e9cd8", text: "#dcd7ba", builtin: true }],
            config: {
              default_profile: "default",
              theme_name: "kanagawa-wave",
              theme_overrides: {},
              tmux_socket_name: null,
              mux_backend: "native",
              mux_vt_engine: "libghostty-vt",
              unread_indicator: true,
              favorites_first: true,
              delete_to_trash: true,
              yolo_mode_default: false,
              snooze_duration_minutes: 30,
              row_tag: "branch",
              idle_decay_minutes: 15,
              archived_section_collapsed: true,
              inactive_section_collapsed: true,
              recent_ssh_hosts: ["a100-cluster"]
            },
            remote_ssh_tools: ["claude", "codex", "gemini"],
            initial_sessions: sessions,
            initial_workspace_ordering: ["ml-evals", "core-api"],
            initial_profiles: [{ name: "default", is_default: true, description: "Primary fleet" }],
            media_server_url: BASE_URL,
            media_server_token: "demo-token",
            initial_resume_state: JSON.stringify({
              version: 1,
              selectedProfile: "default",
              selectedSessionId: initialSelectedId,
              globalLayout: { sidebarWidth: 272, sidebarCollapsed: false },
              sessions: {
                "sess-train-v3": { stageTab: "chat", splitOpen: false },
                "sess-auth-refactor": { stageTab: "chat", splitOpen: false }
              }
            })
          };
        case "load_desktop_resume_state":
          return null;
        case "save_desktop_resume_state":
          return null;
        case "get_active_theme":
          return THEME;
        case "list_available_themes":
          return [{ name: "kanagawa-wave", appearance: "dark", background: "#1f1f28", accent: "#7e9cd8", text: "#dcd7ba", builtin: true }];
        case "list_sessions":
          return { sessions, workspace_ordering: ["ml-evals", "core-api"] };
        case "list_profiles":
          return [{ name: "default", is_default: true, description: "Primary fleet" }];
        case "list_agents":
          return [
            { kind: "claude", name: "Claude Code", binary: "claude", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: true },
            { kind: "antigravity", name: "Antigravity", binary: "agy", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: true },
            { kind: "codex", name: "Codex CLI", binary: "codex", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: true },
            { kind: "gemini", name: "Gemini CLI", binary: "gemini", host_only: false, installed: true, install_hint: "", oneshot_capable: true, acp_capable: true, acp_installed: true },
          ];
        case "list_groups":
          return [];
        case "list_ssh_hosts":
          return [{ alias: "a100-cluster", hostname: "a100.lab.internal", user: "jixing", port: 22, recent: true, label: "a100-cluster" }];
        case "get_git_quick_status":
          if ((args.projectPath || "").includes("core-api")) {
            return { is_git_repo: true, branch: "feat/oauth-v2", base_branch: "main", dirty_count: 3, insertions: 73, deletions: 10, ahead: 4, behind: 0, merged_into_base: false, pr: { number: 142, title: "Ed25519 JWKS rotation", url: "https://github.com/jiaxux/gato/pull/142", state: "open", is_draft: false, review_decision: "APPROVED", checks_status: "success" } };
          }
          return { is_git_repo: true, branch: "feat/ricoflow-cfm", base_branch: "main", dirty_count: 2, insertions: 148, deletions: 19, ahead: 2, behind: 0, merged_into_base: false, pr: null };
        case "detect_project_actions":
          return [{ id: "test", label: "cargo test", command: "cargo test --lib", source: "Cargo.toml" }];
        case "get_session_chat_timeline": {
          const tl = timelines[args.id] || { agentRunning: false, items: [] };
          const last = tl.items[tl.items.length - 1];
          const fp = args.id + ":" + tl.items.length + ":" + (tl.agentRunning ? "1" : "0") + ":" + (last?.id || "") + ":" + (last?.markdown?.length || 0);
          return {
            sessionId: args.id,
            source: "acp",
            viewMode: "structured",
            fingerprint: fp,
            unchanged: args.sinceFingerprint === fp,
            items: JSON.parse(JSON.stringify(tl.items)),
            canSendAcp: true,
            canCancel: tl.agentRunning,
            agentRunning: tl.agentRunning,
            artifactDir: "/workspace/ml-evals",
            transcriptPath: "/workspace/ml-evals/transcript.jsonl",
            savedAtMs: Date.now()
          };
        }
        case "send_acp_prompt":
        case "send_session_input": {
          const text = args.prompt || args.message || "";
          if (args.id === "sess-train-v3" && text && !text.startsWith("/")) {
            window.__demoControl.startThinking(args.id, text);
          }
          return { ok: true };
        }
        case "list_agent_slash_commands":
          return SLASH_COMMANDS;
        case "send_slash_command":
          return { ok: true };
        case "resolve_local_media":
          return resolveMediaInfo(args.path);
        case "list_session_media":
          return [
            { path: "/workspace/ml-evals/paper.pdf", relativePath: "paper.pdf", filename: "paper.pdf", kind: "pdf", mime: "application/pdf", sizeBytes: ${pdfBytes}, modifiedMs: baseWallEpoch, source: "workspace" },
            { path: "/workspace/ml-evals/figures/loss.png", relativePath: "figures/loss.png", filename: "loss.png", kind: "image", mime: "image/png", sizeBytes: ${lossBytes}, modifiedMs: baseWallEpoch, source: "workspace" },
            { path: "/workspace/ml-evals/rico-icon.png", relativePath: "rico-icon.png", filename: "rico-icon.png", kind: "image", mime: "image/png", sizeBytes: ${ricoBytes}, modifiedMs: baseWallEpoch, source: "artifact" },
          ];
        case "list_diff_files":
          return {
            files: DIFF_FILES,
            per_repo_bases: [{ repo_name: "core-api", base_branch: "main", repo_path: "/workspace/core-api", base_override: null }],
            warning: null
          };
        case "get_diff_file":
          return {
            file: DIFF_FILES.find(f => f.path === args.path) || DIFF_FILES[0],
            old_content: "",
            new_content: "",
            patch: TOKEN_PATCH,
            is_binary: false,
            truncated: false
          };
        case "list_git_branches":
          return [{ name: "main", is_current: false }, { name: "feat/oauth-v2", is_current: true }];
        case "list_chat_peers":
          return { profile: "default", peers: CHAT_PEERS };
        case "list_chat_messages":
          return { profile: "default", messages: CHAT_MESSAGES, latest_seq: 16 };
        case "send_chat_message": {
          const msg = {
            seq: CHAT_MESSAGES.length + 14,
            ts: new Date(Date.now()).toISOString(),
            from_id: "sess-auth-refactor",
            from_title: "auth-refactor",
            from_tool: "antigravity",
            to_id: null,
            to_group: null,
            to_title: args.payload?.to || "@all",
            reply_to: null,
            kind: args.payload?.kind || "message",
            body: args.payload?.body || "",
            delivered: true
          };
          CHAT_MESSAGES.push(msg);
          return { profile: "default", message: msg, delivery: { delivered: true, woke_waiter: false, note: null }, recipients: null };
        }
        case "pty_get_snapshot":
          return { data: toBase64(SHELL_ANSI), saved_at_ms: baseWallEpoch, byte_len: SHELL_ANSI.length };
        case "pty_attach": {
          const key = (args.sessionId || "s") + ":" + (args.paneKind || "terminal");
          // Push crisp ANSI bytes on the channel shortly after attach
          const ch = args.onEvent;
          let cbId = null;
          if (typeof ch === "string" && ch.startsWith("__CHANNEL__:")) cbId = Number(ch.slice(12));
          else if (ch && typeof ch.id === "number") cbId = ch.id;
          if (cbId && callbacks.has(cbId)) {
            origSetTimeout(() => {
              const fn = callbacks.get(cbId);
              if (fn) fn({ index: 0, message: { event: "data", data: toBase64(SHELL_ANSI) } });
            }, 30);
          }
          return { key, tmux_session: "gato-" + key, reused_warm: true, backend: "native" };
        }
        case "pty_write":
        case "pty_resize":
        case "pty_detach":
        case "ensure_session":
        case "send_native_notification":
          return null;
        case "list_installed_fonts":
          return [
            { family: "SF Mono", monospace: true, source: "system" },
            { family: "JetBrains Mono", monospace: true, source: "user" },
          ];
        case "load_font_family_faces":
          return [];
        case "get_session_output":
          return { lines: 8, format: "text", content: "Model: claude-opus-4-6 · Context: 18% (36k / 200k) · Hooks: active (libghostty-vt)" };
        default:
          return null;
      }
    }
  };
})();
`;
}

// ============================================================================
// Frame Recording Harness
// ============================================================================
class StudioRecorder {
  constructor(page, appFrame, cdp, name, gifFps = 20) {
    this.page = page;
    this.appFrame = appFrame;
    this.cdp = cdp;
    this.name = name;
    this.gifFps = gifFps;
    this.frameCount = 0;
    this.cursor = { x: 960, y: 540, alpha: 0 };
    this.ring = null; // { x, y, startFrame, lenFrames }
    this.hud = null; // { key, label, startFrame, endFrame }
    this.qaTargets = new Set();
    this.posterFrame = -1;
    this.posterBuf = null;
    this.mp4Out = join(WEBSITE_GATO_DIR, `${name}.mp4`);
    this.webpOut = join(WEBSITE_GATO_DIR, `${name}.webp`);
    this.gifOut = join(README_DEMOS_DIR, `${name}.gif`);
    this.t0 = Date.now();

    this.ff = spawn(
      "ffmpeg",
      [
        "-y",
        "-loglevel",
        "error",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "-framerate",
        String(FPS),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-preset",
        "medium",
        "-crf",
        "17",
        "-pix_fmt",
        "yuv420p",
        "-profile:v",
        "high",
        "-level",
        "5.1",
        "-g",
        String(FPS * 2),
        "-movflags",
        "+faststart",
        "-an",
        this.mp4Out,
      ],
      { stdio: ["pipe", "inherit", "inherit"] }
    );
    this.ffDone = new Promise((res, rej) => {
      this.ff.on("error", rej);
      this.ff.on("close", (code) => (code === 0 ? res() : rej(new Error(`ffmpeg exited ${code}`))));
    });
  }

  setQaSeconds(secs, posterSec) {
    this.qaTargets = new Set(secs.map((s) => Math.round(s * FPS)));
    this.posterFrame = Math.round(posterSec * FPS);
  }

  showHud(key, label, durSec) {
    this.hud = {
      key,
      label,
      startFrame: this.frameCount,
      endFrame: this.frameCount + Math.round(durSec * FPS),
    };
  }

  triggerClickRing(x, y) {
    this.ring = { x, y, startFrame: this.frameCount, lenFrames: Math.round(0.38 * FPS) };
  }

  async elementStudioPoint(locator, offsetX = 0.5, offsetY = 0.5) {
    const box = await locator.boundingBox();
    if (!box) throw new Error("Locator has no bounding box");
    // Playwright boundingBox() on a locator inside an iframe already returns top-level page coordinates!
    return {
      x: box.x + box.width * offsetX,
      y: box.y + box.height * offsetY,
    };
  }

  async stepOneFrame() {
    const f = this.frameCount;

    // Update studio overlay (cursor, click ring, HUD pill)
    let ringProg = 0;
    let rx = 0, ry = 0;
    if (this.ring) {
      ringProg = (f - this.ring.startFrame) / this.ring.lenFrames;
      rx = this.ring.x;
      ry = this.ring.y;
      if (ringProg >= 1) this.ring = null;
    }

    let hudAlpha = 0, hudKey = "", hudLabel = "";
    if (this.hud && f >= this.hud.startFrame && f <= this.hud.endFrame) {
      const fin = Math.min(1, (f - this.hud.startFrame) / (0.18 * FPS));
      const fout = Math.min(1, (this.hud.endFrame - f) / (0.24 * FPS));
      hudAlpha = Math.max(0, Math.min(fin, fout));
      hudKey = this.hud.key;
      hudLabel = this.hud.label;
    }

    await this.page.evaluate(
      ({ c, rx, ry, ringProg, hudKey, hudLabel, hudAlpha }) => {
        window.__setCursor(c.x, c.y, c.alpha);
        window.__setClickRing(rx, ry, ringProg);
        window.__setHud(hudKey, hudLabel, hudAlpha);
      },
      { c: this.cursor, rx, ry, ringProg, hudKey, hudLabel, hudAlpha }
    );

    await this.appFrame.evaluate((dt) => {
      if (window.__advanceDemoFrame) window.__advanceDemoFrame(dt);
    }, DT_MS);

    const { data } = await this.cdp.send("Page.captureScreenshot", { format: "png" });
    const buf = Buffer.from(data, "base64");

    if (f === this.posterFrame) this.posterBuf = buf;
    if (this.qaTargets.has(f)) {
      writeFileSync(join(QA_DIR, `${this.name}-f${String(f).padStart(4, "0")}.png`), buf);
    }

    if (!this.ff.stdin.write(buf)) {
      await new Promise((r) => this.ff.stdin.once("drain", r));
    }

    this.frameCount += 1;
    if (this.frameCount % 120 === 0) {
      console.log(`  [${this.name}] ${this.frameCount} frames (${((Date.now() - this.t0) / 1000).toFixed(1)}s)`);
    }
  }

  async hold(seconds) {
    const n = Math.max(1, Math.round(seconds * FPS));
    for (let i = 0; i < n; i++) await this.stepOneFrame();
  }

  async glideCursorTo(tx, ty, seconds = 0.55, targetAlpha = 1) {
    const sx = this.cursor.x;
    const sy = this.cursor.y;
    const sa = this.cursor.alpha;
    const n = Math.max(2, Math.round(seconds * FPS));
    for (let i = 1; i <= n; i++) {
      const p = i / n;
      const e = p < 0.5 ? 4 * p * p * p : 1 - Math.pow(-2 * p + 2, 3) / 2;
      this.cursor.x = sx + (tx - sx) * e;
      this.cursor.y = sy + (ty - sy) * e;
      this.cursor.alpha = sa + (targetAlpha - sa) * Math.min(1, p * 2.2);
      await this.stepOneFrame();
    }
  }

  async moveAndClick(locator, opts = {}) {
    const pt = await this.elementStudioPoint(locator, opts.ox ?? 0.5, opts.oy ?? 0.5);
    await this.glideCursorTo(pt.x, pt.y, opts.glideSec ?? 0.5);
    this.triggerClickRing(pt.x, pt.y);
    await locator.click({ force: Boolean(opts.force) });
    await this.page.waitForTimeout(40);
    await this.hold(opts.afterSec ?? 0.35);
    return pt;
  }

  async typeAnimated(locator, text, charsPerSec = 32) {
    const step = charsPerSec / FPS;
    let accum = 0;
    let emitted = 0;
    while (emitted < text.length) {
      accum += step;
      const toType = Math.min(text.length - emitted, Math.max(1, Math.floor(accum)));
      if (accum >= 1 || emitted === 0) {
        const chunk = text.slice(emitted, emitted + toType);
        await locator.pressSequentially(chunk);
        emitted += chunk.length;
        accum = Math.max(0, accum - chunk.length);
      }
      await this.stepOneFrame();
    }
  }

  async finish() {
    this.ff.stdin.end();
    await this.ffDone;

    if (this.posterBuf) {
      const tmpPng = join(QA_DIR, `${this.name}-poster-4k.png`);
      writeFileSync(tmpPng, this.posterBuf);
      const r = spawnSync(
        "magick",
        [tmpPng, "-resize", "1920x1080", "-quality", "88", this.webpOut],
        { stdio: "inherit" }
      );
      if (r.status !== 0) throw new Error(`WebP poster failed for ${this.name}`);
    }

    const palPath = join(QA_DIR, `${this.name}-pal.png`);
    const gifFilter = `fps=${this.gifFps},scale=1280:720:flags=lanczos`;
    const g1 = spawnSync(
      "ffmpeg",
      ["-y", "-loglevel", "error", "-i", this.mp4Out, "-vf", `${gifFilter},palettegen=max_colors=256:stats_mode=diff`, palPath],
      { stdio: "inherit" }
    );
    if (g1.status !== 0) throw new Error(`GIF palettegen failed for ${this.name}`);
    const g2 = spawnSync(
      "ffmpeg",
      [
        "-y",
        "-loglevel",
        "error",
        "-i",
        this.mp4Out,
        "-i",
        palPath,
        "-lavfi",
        `${gifFilter}[x];[x][1:v]paletteuse=dither=sierra2_4a:diff_mode=rectangle`,
        this.gifOut,
      ],
      { stdio: "inherit" }
    );
    if (g2.status !== 0) throw new Error(`GIF encode failed for ${this.name}`);
    console.log(`[gui-4k] Finished ${this.name} (${this.frameCount} frames = ${(this.frameCount / FPS).toFixed(2)}s) in ${((Date.now() - this.t0) / 1000).toFixed(1)}s`);
  }
}

async function waitForAppReady(page) {
  await page.waitForSelector("#app-frame");
  const frameEl = await page.$("#app-frame");
  const appFrame = await frameEl.contentFrame();
  await appFrame.waitForSelector('[data-testid="session-chat-pane"]', { timeout: 15000 });
  await appFrame.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(250);
  return appFrame;
}

// ============================================================================
// REEL 1: desktop-chat-media (~15.5s @ 60fps)
// Apple Liquid Glass sidebar -> Editorial Chat -> spinning "Thinking..." ->
// KaTeX LaTeX math + Retina pdfjs-dist PDF + loss PNG -> Lightbox zoom ->
// `/` Slash Command Picker -> `/gato` real NY12 Rico sprite trot!
// ============================================================================
async function shootChatMediaReel(browser, baseUrl) {
  console.log("[gui-4k] Shooting desktop-chat-media...");
  const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 2 });
  await installOfflineRouteHandler(context);
  await context.addInitScript(buildTauriMockInitScript(baseUrl, "desktop-chat-media"));
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("Emulation.setDeviceMetricsOverride", { width: 1920, height: 1080, deviceScaleFactor: 2, mobile: false });

  await page.goto(`${baseUrl}/__studio.html`, { waitUntil: "load" });
  const appFrame = await waitForAppReady(page);

  const rec = new StudioRecorder(page, appFrame, cdp, "desktop-chat-media", 18);
  rec.setQaSeconds([0.6, 3.3, 5.6, 7.6, 9.2, 11.4, 13.7], 5.6);

  // Act 1: Calm Liquid Glass workspace reveal (0.7s)
  rec.cursor = { x: 1040, y: 660, alpha: 0 };
  await rec.hold(0.7);

  // Act 2: Focus composer, type prompt, submit -> Spinning "Thinking..." indicator!
  const composer = appFrame.locator('textarea[aria-label="Message agent"]');
  await rec.moveAndClick(composer, { glideSec: 0.42, afterSec: 0.12, ox: 0.25 });
  await rec.typeAnimated(composer, "Derive the contraction bound and attach the preprint & plot.", 46);
  await rec.hold(0.15);
  rec.showHud("Enter", "Spinning Thinking… + live timer", 2.0);
  await composer.press("Enter");
  await page.waitForTimeout(80);
  await appFrame.waitForSelector('[data-testid="chat-thinking-indicator"]', { timeout: 6000 });
  await rec.hold(1.9);

  // Act 3: Stream publication-grade KaTeX LaTeX equations + Retina pdfjs-dist PDF + loss.png
  await appFrame.evaluate(() => {
    window.__demoControl.finishMathAndPdfResponse("sess-train-v3");
    window.__advanceDemoFrame(2500);
  });
  await page.waitForTimeout(250);
  await appFrame.evaluate(() => window.__advanceDemoFrame(2500));
  await appFrame.waitForSelector(".katex-display", { timeout: 10000 });
  await appFrame.waitForSelector("canvas", { timeout: 10000 });
  await page.waitForTimeout(750);
  // Frame the KaTeX display math + inline Grönwall formula + Retina PDF top together cleanly!
  await appFrame.evaluate(() => {
    const katexEl = document.querySelector(".katex-display");
    if (katexEl) katexEl.scrollIntoView({ behavior: "instant", block: "start" });
    const scroller = document.querySelector('[data-testid="session-chat-pane"] .overflow-y-auto');
    if (scroller) scroller.scrollTop = Math.max(0, scroller.scrollTop - 52);
  });
  await page.waitForTimeout(180);
  rec.showHud("KaTeX + PDF", "Publication LaTeX math & Retina PDF", 2.3);
  await rec.hold(2.2);

  // Act 4: Click `Expand PDF fullscreen` -> Fullscreen Retina Lightbox & flip gallery to loss.png!
  const fullscreenPdfBtn = appFrame.locator('button[aria-label="Expand PDF fullscreen"]').first();
  if (await fullscreenPdfBtn.count()) {
    await rec.moveAndClick(fullscreenPdfBtn, { glideSec: 0.48, afterSec: 0.25, force: true });
    await page.waitForTimeout(500);
    rec.showHud("Lightbox", "Retina pdf.js Lightbox & gallery", 2.3);
    await rec.hold(1.1);
    // Click the Lightbox gallery carousel right-arrow / second thumbnail to preview loss.png too!
    const nextMediaBtn = appFrame.locator('button[aria-label="Next item"], button[title*="Next item"], button[aria-label*="Next media"]').first();
    const lossThumb = appFrame.locator('button img[src*="loss.png"]').last();
    if (await nextMediaBtn.count()) {
      await rec.moveAndClick(nextMediaBtn, { glideSec: 0.38, afterSec: 0.20, force: true });
      await page.waitForTimeout(250);
    } else if (await lossThumb.count()) {
      await rec.moveAndClick(lossThumb, { glideSec: 0.42, afterSec: 0.20, force: true });
      await page.waitForTimeout(250);
    }
    await rec.hold(1.0);
    await page.keyboard.press("Escape");
    await page.waitForTimeout(150);
    await rec.hold(0.30);
  }

  // Act 5: Type `/` -> Apple Liquid Glass Slash Command Picker!
  await rec.moveAndClick(composer, { glideSec: 0.42, afterSec: 0.10, ox: 0.2 });
  rec.showHud("/", "Cross-agent Liquid Glass slash picker", 1.8);
  await rec.typeAnimated(composer, "/", 14);
  await appFrame.waitForSelector('[data-testid="slash-command-popover"]', { timeout: 4000 }).catch(() => {});
  await rec.hold(0.95);

  // Filter to `/gato` and summon real Golden Shell NY12 Rico!
  await rec.typeAnimated(composer, "gato", 20);
  await rec.hold(0.28);
  rec.showHud("/gato", "Summon real Rico cameo", 2.7);
  await composer.press("Enter");
  await page.waitForTimeout(40);

  // Fade cursor smoothly out while Rico trots across the entire chat (exact 2.85s @ 60fps!)
  await rec.glideCursorTo(1580, 860, 0.30, 0);
  await rec.hold(2.65);

  await rec.finish();
  await context.close();
}

// ============================================================================
// REEL 2: desktop-split-review (~12.0s @ 60fps)
// Liquid Glass sidebar -> Split View (Agent | SF Mono Light 300 Shell) ->
// Diff Review + Click-to-Comment inline review -> Agent Chat Drawer!
// ============================================================================
async function shootSplitReviewReel(browser, baseUrl) {
  console.log("[gui-4k] Shooting desktop-split-review...");
  const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 2 });
  await installOfflineRouteHandler(context);
  await context.addInitScript(buildTauriMockInitScript(baseUrl, "desktop-split-review"));
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("Emulation.setDeviceMetricsOverride", { width: 1920, height: 1080, deviceScaleFactor: 2, mobile: false });

  await page.goto(`${baseUrl}/__studio.html`, { waitUntil: "load" });
  const appFrame = await waitForAppReady(page);

  const rec = new StudioRecorder(page, appFrame, cdp, "desktop-split-review", 18);
  rec.setQaSeconds([0.7, 3.0, 5.8, 8.2, 10.6], 5.8);

  // Act 1: Calm auth-refactor (Antigravity) editorial workspace (0.9s)
  rec.cursor = { x: 1020, y: 520, alpha: 0 };
  await rec.hold(0.9);

  // Act 2: Click Split View button -> Agent Chat | SF Mono Light 300 live xterm.js Shell!
  const splitBtn = appFrame.locator('button[aria-label="Toggle Split View"]');
  rec.showHud("⌘\\", "Split View · Agent | SF Mono Light Shell", 2.5);
  await rec.moveAndClick(splitBtn, { glideSec: 0.48, afterSec: 0.20 });

  const shellRightBtn = appFrame.locator('button:has-text("Shell")').last();
  if (await shellRightBtn.count()) {
    await rec.moveAndClick(shellRightBtn, { glideSec: 0.40, afterSec: 0.30 });
  }
  await page.waitForTimeout(300);
  await rec.hold(1.75);

  // Act 3: Switch right split tab to Diff -> Click `+` on diff line 47 for inline review comment!
  const diffRightBtn = appFrame.locator('button:has-text("Diff")').last();
  rec.showHud("Diff", "Click + on any hunk line to comment", 2.8);
  await rec.moveAndClick(diffRightBtn, { glideSec: 0.45, afterSec: 0.35 });
  await page.waitForTimeout(250);
  await rec.hold(0.65);

  const commentTrigger = appFrame.locator('button[title="Comment on src/auth/token_service.rs:47"]').first();
  if (await commentTrigger.count()) {
    const diffRow = appFrame.locator('text=validation.leeway = 30;').first();
    if (await diffRow.count()) await diffRow.hover();
    await rec.moveAndClick(commentTrigger, { glideSec: 0.48, afterSec: 0.22, force: true });
    const commentBox = appFrame.locator('textarea').last();
    if (await commentBox.count()) {
      await rec.typeAnimated(commentBox, "Use constant-time comparison for JWKS kid lookup", 42);
      await rec.hold(0.20);
      const saveBtn = appFrame.locator('button:has-text("Add comment")').first();
      if (await saveBtn.count()) {
        await rec.moveAndClick(saveBtn, { glideSec: 0.38, afterSec: 0.40 });
      }
    }
  }
  await rec.hold(0.75);

  // Act 4: Click top-right `Peers 2` button -> sleek Agent Chat Drawer!
  const peersBtn = appFrame.locator('button:has-text("Peers")').first();
  rec.showHud("Agent Chat", "Live cross-agent peer bus", 2.3);
  if (await peersBtn.count()) {
    await rec.moveAndClick(peersBtn, { glideSec: 0.48, afterSec: 0.30 });
  }
  await rec.glideCursorTo(1600, 860, 0.32, 0);
  await rec.hold(2.1);

  await rec.finish();
  await context.close();
}

async function main() {
  if (!existsSync(join(DESKTOP_DIST, "index.html"))) {
    throw new Error(`Missing built desktop app at ${DESKTOP_DIST}. Run npm run build in desktop/ first.`);
  }

  const baseUrl = DEMO_ORIGIN;
  const browser = await chromium.launch({
    executablePath: CHROME_PATH,
    headless: true,
    args: [
      "--no-sandbox",
      "--disable-gpu-sandbox",
      "--window-size=1920,1080",
      "--force-device-scale-factor=2",
      "--use-gl=angle",
      "--use-angle=swiftshader-webgl",
      "--enable-webgl",
      "--ignore-gpu-blocklist",
    ],
  });

  try {
    const reels = [
      { name: "desktop-chat-media", fn: shootChatMediaReel },
      { name: "desktop-split-review", fn: shootSplitReviewReel },
    ].filter((r) => !ONLY || r.name === ONLY);

    for (const r of reels) {
      await r.fn(browser, baseUrl);
    }
  } finally {
    await browser.close();
  }
  console.log("[gui-4k] All GUI 4K reels, WebP posters, and README GIFs complete!");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
