#!/usr/bin/env node
/**
 * Render Gato's 4 true-4K (3840x2160 @ 60fps) Terminal TUI showcase videos,
 * crisp 1920x1080 WebP posters for jiaxux.ing/gato/, and 1440x810 high-DPI
 * palette-optimized GIFs for README.md.
 *
 * Uses headless Google Chrome via playwright-core (already installed in
 * web/node_modules) at viewport 1920x1080 + deviceScaleFactor: 2 (= 3840x2160)
 * with deterministic per-frame rendering piped directly to ffmpeg libx264.
 *
 * Usage:
 *   node scripts/demos/render-tui-4k.mjs [--only dashboard-kanagawa] [--fps 60]
 */

import { createRequire } from "node:module";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "..", "..");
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

mkdirSync(README_DEMOS_DIR, { recursive: true });
mkdirSync(WEBSITE_GATO_DIR, { recursive: true });
mkdirSync(QA_DIR, { recursive: true });

function dataUri(absPath, mime = "image/png") {
  if (!existsSync(absPath)) {
    throw new Error(`Missing required asset: ${absPath}`);
  }
  return `data:${mime};base64,${readFileSync(absPath).toString("base64")}`;
}

const ICONS_DIR = join(REPO_ROOT, "desktop", "public", "icons");
const ASSETS = {
  gato: dataUri(join(ICONS_DIR, "gato.png")),
  rico: dataUri(join(ICONS_DIR, "rico-icon.png")),
  hero: dataUri(join(ICONS_DIR, "gato_hero.png")),
  claude: dataUri(join(ICONS_DIR, "claude.png")),
  antigravity: dataUri(join(ICONS_DIR, "antigravity.png")),
  codex: dataUri(join(ICONS_DIR, "codex.png")),
  gemini: dataUri(join(ICONS_DIR, "gemini.png")),
  opencode: dataUri(join(ICONS_DIR, "opencode.png")),
  archive: dataUri(join(ICONS_DIR, "archive.png")),
  inactive: dataUri(join(ICONS_DIR, "inactive.png")),
  trash: dataUri(join(ICONS_DIR, "trash.png")),
  loss: dataUri(join(FIXTURE_DIR, "figures", "loss.png")),
  paper1: dataUri(join(FIXTURE_DIR, "paper-page-1.png")),
  paper2: dataUri(join(FIXTURE_DIR, "paper-page-2.png")),
  rollout: dataUri(join(FIXTURE_DIR, "demos", "rollout-sheet.png")),
};

const BASE_CSS = `
  * { box-sizing: border-box; margin: 0; padding: 0; }
  :root {
    --ink-0: #16161d;
    --ink-1: #1a1a24;
    --ink-2: #1f1f28;
    --ink-3: #2a2a37;
    --border: #54546d;
    --sel: #2d4f67;
    --fuji: #dcd7ba;
    --old-white: #c8c093;
    --dim: #727169;
    --muted: #8b8980;
    --hint: #938aa9;
    --title: #7e9cd8;
    --accent: #957fb8;
    --accent-rgb: 149, 127, 184;
    --aqua: #7aa89f;
    --spring: #98bb6c;
    --gold: #e6c384;
    --peach: #ffa066;
    --sakura: #d27e99;
    --coral: #e46876;
    --term-border: #7fb4ca;
  }
  html, body {
    width: 1920px;
    height: 1080px;
    overflow: hidden;
    background: #0c0d13;
    font-family: "JetBrains Mono", "SF Mono", Menlo, monospace;
    -webkit-font-smoothing: antialiased;
    text-rendering: geometricPrecision;
    font-feature-settings: "liga" 1, "calt" 1;
    color: var(--fuji);
  }
  .studio {
    position: relative;
    width: 1920px;
    height: 1080px;
    display: flex;
    align-items: center;
    justify-content: center;
    background:
      radial-gradient(1080px 680px at 18% 12%, rgba(var(--accent-rgb), 0.16), transparent 62%),
      radial-gradient(960px 620px at 84% 88%, rgba(230, 195, 132, 0.11), transparent 64%),
      radial-gradient(760px 540px at 80% 14%, rgba(122, 168, 159, 0.10), transparent 60%),
      linear-gradient(160deg, #10111a 0%, #0b0c12 52%, #11121c 100%);
  }
  .window {
    position: relative;
    width: 1808px;
    height: 996px;
    border-radius: 16px;
    background: var(--ink-0);
    border: 1px solid rgba(220, 215, 186, 0.14);
    box-shadow:
      0 42px 110px rgba(0, 0, 0, 0.72),
      0 0 0 1px rgba(0, 0, 0, 0.55),
      0 0 90px rgba(var(--accent-rgb), 0.12),
      inset 0 1px 0 rgba(255, 255, 255, 0.08);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .titlebar {
    height: 40px;
    padding: 0 16px;
    background: linear-gradient(180deg, #21212c 0%, #1a1a24 100%);
    border-bottom: 1px solid rgba(220, 215, 186, 0.08);
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-shrink: 0;
  }
  .traffic {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 96px;
  }
  .dot {
    width: 12px;
    height: 12px;
    border-radius: 50%;
    box-shadow: inset 0 0 0 0.75px rgba(0, 0, 0, 0.25);
  }
  .dot.r { background: #ff5f57; }
  .dot.y { background: #febc2e; }
  .dot.g { background: #28c840; }
  .win-title {
    font-size: 13.5px;
    font-weight: 500;
    color: #b4b09f;
    letter-spacing: 0.01em;
  }
  .win-right {
    width: 96px;
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    color: var(--dim);
  }
  .tui-body {
    flex: 1;
    display: flex;
    gap: 12px;
    padding: 12px 14px 14px;
    background: var(--ink-0);
    min-height: 0;
    position: relative;
  }
  /* Floating Kanagawa rounded panes */
  .pane {
    position: relative;
    background: var(--ink-2);
    border: 1.5px solid var(--border);
    border-radius: 12px;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .pane.focused {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px rgba(var(--accent-rgb), 0.16);
  }
  .pane-title {
    position: absolute;
    top: -11px;
    left: 16px;
    padding: 0 10px;
    background: var(--ink-0);
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-size: 14px;
    font-weight: 700;
    color: var(--title);
    line-height: 20px;
    border-radius: 6px;
  }
  .pane-title img {
    width: 18px;
    height: 18px;
    border-radius: 4px;
    display: block;
  }
  .pane-title-right {
    position: absolute;
    top: -11px;
    right: 16px;
    padding: 0 9px;
    background: var(--ink-0);
    font-size: 13px;
    font-weight: 600;
    color: var(--dim);
    line-height: 20px;
    border-radius: 6px;
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .pane-bottom-right {
    position: absolute;
    bottom: -10px;
    right: 16px;
    padding: 0 9px;
    background: var(--ink-0);
    font-size: 12.5px;
    color: var(--muted);
    line-height: 18px;
  }
  .pane-bottom-left {
    position: absolute;
    bottom: -10px;
    left: 16px;
    padding: 0 9px;
    background: var(--ink-0);
    font-size: 12.5px;
    color: var(--dim);
    line-height: 18px;
  }
  .sidebar {
    width: 470px;
    flex-shrink: 0;
    padding: 18px 12px 16px;
  }
  .group-hdr {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 8px 5px;
    font-size: 14px;
    font-weight: 700;
    color: var(--term-border);
  }
  .group-hdr .cnt {
    color: var(--dim);
    font-weight: 500;
    font-size: 13px;
  }
  .group-hdr .hair {
    flex: 1;
    height: 1px;
    background: repeating-linear-gradient(90deg, #434358 0 4px, transparent 4px 8px);
    opacity: 0.75;
  }
  .card-row {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 9px 12px 9px 14px;
    margin: 3px 0;
    border-radius: 8px;
    min-height: 58px;
  }
  .card-row.selected {
    background: var(--sel);
  }
  .card-row.selected::before {
    content: "";
    position: absolute;
    left: 0;
    top: 4px;
    bottom: 4px;
    width: 4px;
    border-radius: 2px;
    background: var(--accent);
    box-shadow: 0 0 12px rgba(var(--accent-rgb), 0.75);
  }
  .card-icon {
    width: 28px;
    height: 28px;
    border-radius: 6px;
    object-fit: contain;
    flex-shrink: 0;
  }
  .card-meta {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .card-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .card-name {
    font-size: 15.5px;
    font-weight: 700;
    color: var(--fuji);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .card-row:not(.selected) .card-name {
    font-weight: 600;
    color: #c8c093;
  }
  .card-row.dimmed-row .card-name {
    color: #8c8980;
  }
  .card-sub {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
    color: var(--dim);
  }
  .card-sub .branch {
    color: var(--aqua);
  }
  .card-row:not(.selected) .card-sub .branch {
    color: #6b8e87;
  }
  .status-glyph {
    font-size: 17px;
    line-height: 1;
    font-weight: 700;
    width: 18px;
    text-align: center;
    flex-shrink: 0;
  }
  .st-running { color: var(--spring); }
  .st-waiting { color: var(--gold); }
  .st-unread { color: var(--title); }
  .st-idle { color: var(--dim); }
  .st-dormant { color: #67667a; }
  .sidebar-spacer { flex: 1; }
  .section-shelf {
    margin-top: 8px;
    padding-top: 10px;
    border-top: 1px solid rgba(84, 84, 109, 0.45);
    display: flex;
    flex-direction: column;
    gap: 5px;
  }
  .shelf-row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 10px;
    border-radius: 7px;
    font-size: 14px;
    color: var(--muted);
  }
  .shelf-row.selected {
    background: rgba(var(--accent-rgb), 0.18);
    color: var(--fuji);
  }
  .shelf-row img {
    width: 22px;
    height: 22px;
    object-fit: contain;
    display: block;
  }
  .shelf-row .cnt {
    margin-left: auto;
    font-size: 12.5px;
    color: var(--dim);
  }
  /* Main right preview pane */
  .main-pane {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: row;
    gap: 0;
    overflow: visible;
  }
  .tui-body {
    padding: 18px 14px 18px;
  }
  .term-col {
    flex: 1;
    min-width: 0;
    padding: 24px 28px 20px;
    display: flex;
    flex-direction: column;
    font-size: 16.5px;
    line-height: 1.62;
  }
  .term-head {
    display: flex;
    align-items: center;
    gap: 10px;
    padding-bottom: 11px;
    margin-bottom: 16px;
    border-bottom: 1px solid rgba(149, 127, 184, 0.35);
    font-size: 15.5px;
    font-weight: 700;
  }
  .media-link {
    color: var(--title);
    text-decoration: underline;
    text-underline-offset: 4px;
    text-decoration-thickness: 1.5px;
    padding: 2px 5px;
    border-radius: 5px;
  }
  .media-link.hovered {
    background: rgba(126, 156, 216, 0.22);
    color: #a9c4f8;
  }
  .media-link.active {
    background: rgba(126, 156, 216, 0.28);
    color: #c2d6ff;
  }
  /* Cursor + subtle keycap HUD */
  .cursor {
    position: absolute;
    left: 0;
    top: 0;
    width: 28px;
    height: 28px;
    pointer-events: none;
    z-index: 80;
    filter: drop-shadow(0 4px 8px rgba(0,0,0,0.55));
    opacity: 0;
  }
  .click-ring {
    position: absolute;
    width: 44px;
    height: 44px;
    border-radius: 50%;
    border: 2.5px solid var(--gold);
    pointer-events: none;
    z-index: 75;
    opacity: 0;
    transform: translate(-50%, -50%) scale(0.35);
  }
  .key-hud {
    position: absolute;
    right: 76px;
    bottom: 62px;
    z-index: 70;
    display: inline-flex;
    align-items: center;
    gap: 10px;
    padding: 8px 16px;
    border-radius: 12px;
    background: rgba(22, 22, 29, 0.90);
    border: 1px solid rgba(230, 195, 132, 0.42);
    box-shadow: 0 14px 36px rgba(0,0,0,0.55);
    font-size: 14px;
    color: var(--fuji);
    opacity: 0;
    transform: translateY(8px);
  }
  .key-hud kbd {
    padding: 3px 9px;
    border-radius: 6px;
    background: #2a2a37;
    border: 1px solid rgba(230, 195, 132, 0.45);
    color: var(--gold);
    font-family: inherit;
    font-weight: 700;
    font-size: 13.5px;
  }
`;

const CURSOR_SVG = `<svg viewBox="0 0 28 28" width="28" height="28" xmlns="http://www.w3.org/2000/svg">
  <path d="M5 3.2 L5 23.2 L10.2 18.2 L14.4 25.4 L17.4 23.8 L13.1 16.5 L20.4 16.2 Z"
        fill="#FFFFFF" stroke="#14141C" stroke-width="1.8" stroke-linejoin="round"/>
</svg>`;

const HELPERS_JS = `
  function clamp01(x) { return Math.max(0, Math.min(1, x)); }
  function easeOutCubic(x) { const t = clamp01(x); return 1 - Math.pow(1 - t, 3); }
  function easeInOutCubic(x) {
    const t = clamp01(x);
    return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;
  }
  function lerp(a, b, t) { return a + (b - a) * t; }
  function lerpHex(c1, c2, t) {
    const k = clamp01(t);
    const p = (h) => [parseInt(h.slice(1,3),16), parseInt(h.slice(3,5),16), parseInt(h.slice(5,7),16)];
    const a = p(c1), b = p(c2);
    const r = Math.round(lerp(a[0], b[0], k));
    const g = Math.round(lerp(a[1], b[1], k));
    const bl = Math.round(lerp(a[2], b[2], k));
    return { hex: "#" + [r,g,bl].map(v => v.toString(16).padStart(2,"0")).join(""), rgb: r + ", " + g + ", " + bl };
  }
  const RUN_FRAMES = ["◔", "◕", "◉", "◎"];
  const WAIT_FRAMES = ["◉", "◎"];
  function runSpin(t, off = 0) { return RUN_FRAMES[Math.floor(t * 7.5 + off) % RUN_FRAMES.length]; }
  function waitSpin(t, off = 0) { return WAIT_FRAMES[Math.floor(t * 2.2 + off) % WAIT_FRAMES.length]; }

  function setCursor(x, y, opacity = 1) {
    const el = document.getElementById("cursor");
    el.style.opacity = String(opacity);
    el.style.transform = "translate(" + x.toFixed(1) + "px, " + y.toFixed(1) + "px)";
  }
  function setClickRing(x, y, progress) {
    const el = document.getElementById("click-ring");
    if (progress <= 0 || progress >= 1) {
      el.style.opacity = "0";
      return;
    }
    const e = easeOutCubic(progress);
    el.style.left = x.toFixed(1) + "px";
    el.style.top = y.toFixed(1) + "px";
    el.style.opacity = String((1 - e) * 0.9);
    el.style.transform = "translate(-50%, -50%) scale(" + lerp(0.32, 1.35, e).toFixed(3) + ")";
  }
  function setKeyHud(keyText, descText, alpha) {
    const el = document.getElementById("key-hud");
    if (alpha <= 0.01) { el.style.opacity = "0"; return; }
    el.innerHTML = "<kbd>" + keyText + "</kbd><span>" + descText + "</span>";
    el.style.opacity = String(clamp01(alpha));
    el.style.transform = "translateY(" + lerp(8, 0, clamp01(alpha)).toFixed(1) + "px)";
  }
  function hudEnvelope(t, start, end) {
    if (t < start || t > end) return 0;
    const fin = clamp01((t - start) / 0.18);
    const fout = clamp01((end - t) / 0.25);
    return Math.min(fin, fout);
  }
`;

// ---------------------------------------------------------------------------
// SCENE 1: dashboard-kanagawa (10.0s, 60fps)
// Real-Rico crest, aligned circle spinners, 48x48 Kitty logos, 2D Archive/
// Inactive/Trash icons, libghostty-vt native mux preview, Ctrl+Y Agent Chat!
// ---------------------------------------------------------------------------
function buildDashboardHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    ${BASE_CSS}
    .mux-pill {
      padding: 2px 9px;
      border-radius: 6px;
      background: rgba(152, 187, 108, 0.14);
      border: 1px solid rgba(152, 187, 108, 0.36);
      color: var(--spring);
      font-size: 12.5px;
      font-weight: 600;
    }
    .metric-grid {
      display: grid;
      grid-template-columns: repeat(3, 1fr);
      gap: 14px;
      margin: 18px 0 22px;
    }
    .metric-box {
      padding: 14px 16px;
      border-radius: 10px;
      background: #181822;
      border: 1px solid rgba(84, 84, 109, 0.55);
    }
    .metric-lbl { font-size: 12.5px; color: var(--muted); margin-bottom: 5px; }
    .metric-val { font-size: 21px; font-weight: 700; color: var(--fuji); }
    .log-line { display: flex; gap: 12px; margin: 5px 0; font-size: 15.5px; }
    .log-ts { color: var(--dim); flex-shrink: 0; }
    .prog-track {
      height: 10px;
      border-radius: 999px;
      background: #16161d;
      border: 1px solid #363646;
      overflow: hidden;
      margin: 10px 0 6px;
    }
    .prog-fill {
      height: 100%;
      border-radius: 999px;
      background: linear-gradient(90deg, #7aa89f, #98bb6c);
    }
    .chat-backdrop {
      position: absolute;
      inset: 0;
      background: rgba(11, 11, 17, 0.66);
      backdrop-filter: blur(5px);
      display: flex;
      align-items: center;
      justify-content: center;
      opacity: 0;
      pointer-events: none;
      z-index: 40;
    }
    .chat-modal {
      width: 1080px;
      border-radius: 14px;
      background: #1a1a24;
      border: 1.5px solid #7e9cd8;
      box-shadow: 0 36px 90px rgba(0, 0, 0, 0.78), 0 0 60px rgba(126, 156, 216, 0.16);
      overflow: hidden;
      transform: translateY(18px) scale(0.97);
    }
    .chat-m-head {
      padding: 13px 20px;
      background: #16161d;
      border-bottom: 1px solid #363646;
      display: flex;
      align-items: center;
      justify-content: space-between;
      font-size: 14.5px;
    }
    .chat-m-body {
      padding: 18px 22px;
      display: flex;
      flex-direction: column;
      gap: 13px;
    }
    .chat-msg {
      padding: 13px 16px;
      border-radius: 10px;
      background: #21212d;
      border: 1px solid rgba(220, 215, 186, 0.08);
    }
    .chat-msg.highlight {
      border-color: rgba(152, 187, 108, 0.45);
      background: rgba(152, 187, 108, 0.07);
    }
    .chat-msg-head {
      display: flex;
      align-items: center;
      gap: 9px;
      margin-bottom: 6px;
      font-size: 13.5px;
    }
    .chat-msg-head img { width: 18px; height: 18px; border-radius: 4px; }
    .chat-pill {
      padding: 1px 7px;
      border-radius: 5px;
      font-size: 11.5px;
      font-weight: 700;
    }
    .chat-composer {
      margin: 0 22px 18px;
      padding: 11px 16px;
      border-radius: 9px;
      background: #16161d;
      border: 1px solid rgba(126, 156, 216, 0.45);
      font-size: 14.5px;
      color: var(--fuji);
      display: flex;
      align-items: center;
      justify-content: space-between;
    }
    .unread-badge {
      padding: 1px 6px;
      border-radius: 999px;
      background: rgba(126, 156, 216, 0.24);
      border: 1px solid rgba(126, 156, 216, 0.5);
      color: #a9c4f8;
      font-size: 11.5px;
      font-weight: 700;
    }
  </style></head>
  <body>
    <div class="studio">
      <div class="window">
        <div class="titlebar">
          <div class="traffic"><span class="dot r"></span><span class="dot y"></span><span class="dot g"></span></div>
          <div class="win-title">gato — ghostty</div>
          <div class="win-right"><span style="color:var(--spring)">●</span><span>native mux</span></div>
        </div>
        <div class="tui-body">
          <div class="pane sidebar focused" id="sidebar-pane">
            <div class="pane-title"><img src="${ASSETS.gato}" alt=""><span>gato</span></div>
            <div class="pane-title-right" style="color:var(--hint)">«</div>

            <div class="group-hdr"><span>▼</span><span>ml-evals</span><span class="cnt">(2)</span><span class="hair"></span></div>
            <div class="card-row selected" id="row-0">
              <img class="card-icon" src="${ASSETS.claude}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">train-v3</span><span class="status-glyph st-running" id="sp-0">◔</span></div>
                <div class="card-sub"><span class="branch">a100 · feat/cfm</span><span>·</span><span>&lt;1m</span></div>
              </div>
            </div>
            <div class="card-row" id="row-1">
              <img class="card-icon" src="${ASSETS.gemini}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">ssh-bench</span><span class="status-glyph st-waiting" id="sp-1">◉</span></div>
                <div class="card-sub"><span class="branch">ml-evals</span><span>·</span><span>2m</span></div>
              </div>
            </div>

            <div class="group-hdr" style="margin-top:8px"><span>▼</span><span>core-api</span><span class="cnt">(3)</span><span class="hair"></span></div>
            <div class="card-row" id="row-2">
              <img class="card-icon" src="${ASSETS.antigravity}" alt="">
              <div class="card-meta">
                <div class="card-top">
                  <span class="card-name">auth-refactor</span>
                  <div style="display:flex;align-items:center;gap:6px">
                    <span class="unread-badge" id="chat-badge">💬 1</span>
                    <span class="status-glyph st-running" id="sp-2">◕</span>
                  </div>
                </div>
                <div class="card-sub"><span class="branch">feat/oauth-v2</span><span>·</span><span>1m</span></div>
              </div>
            </div>
            <div class="card-row" id="row-3">
              <img class="card-icon" src="${ASSETS.codex}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">lua-config</span><span class="status-glyph st-idle">○</span></div>
                <div class="card-sub"><span class="branch">main</span><span>·</span><span>4m</span></div>
              </div>
            </div>
            <div class="card-row" id="row-4">
              <img class="card-icon" src="${ASSETS.opencode}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">diff-engine</span><span class="status-glyph st-unread">●</span></div>
                <div class="card-sub"><span class="branch">feat/hunks</span><span>·</span><span>6m</span></div>
              </div>
            </div>

            <div class="sidebar-spacer"></div>
            <div class="section-shelf">
              <div class="shelf-row"><img src="${ASSETS.inactive}" alt=""><span>Inactive</span><span class="cnt">1</span></div>
              <div class="shelf-row"><img src="${ASSETS.archive}" alt=""><span>Archive</span><span class="cnt">3</span></div>
              <div class="shelf-row"><img src="${ASSETS.trash}" alt=""><span>Trash</span><span class="cnt">0</span></div>
            </div>
            <div class="pane-bottom-left">5 live · Ctrl+Y chat</div>
            <div class="pane-bottom-right">sort: <span style="color:var(--fuji)">Newest</span></div>
          </div>

          <div class="pane main-pane" id="preview-pane">
            <div class="pane-title" id="preview-title">train-v3</div>
            <div class="pane-title-right" id="preview-status"><span style="color:var(--spring)">● running</span></div>

            <div class="term-col" id="view-train">
              <div class="term-head" style="color:var(--peach)">
                <span>▸ Claude Code · Training RicoFlow v3 on 8×A100-80GB</span>
                <span style="margin-left:auto" class="mux-pill">libghostty-vt · 0% tmux</span>
              </div>
              <div class="metric-grid">
                <div class="metric-box"><div class="metric-lbl">Validation Perplexity</div><div class="metric-val" style="color:var(--spring)" id="m-ppl">1.31 → 1.28</div></div>
                <div class="metric-box"><div class="metric-lbl">ODE Step Latency</div><div class="metric-val" style="color:var(--title)">1.8 ms</div></div>
                <div class="metric-box"><div class="metric-lbl">Throughput (NVLink)</div><div class="metric-val" style="color:var(--gold)" id="m-tok">142.8k tok/s</div></div>
              </div>
              <div style="color:var(--old-white);font-size:15px">Epoch 94 / 100 · Optimal-Transport CFM + Spectral Contraction</div>
              <div class="prog-track"><div class="prog-fill" id="train-prog" style="width:82%"></div></div>
              <div style="display:flex;justify-content:space-between;font-size:13px;color:var(--dim);margin-bottom:18px">
                <span id="step-lbl">step 94,200 / 100,000</span><span>eta 00:42 · fp16</span>
              </div>
              <div class="log-line"><span class="log-ts">22:14:02</span><span style="color:var(--spring)">✓</span><span>Checkpoint saved → <span class="media-link">checkpoints/ricoflow-v3.pt</span></span></div>
              <div class="log-line"><span class="log-ts">22:14:08</span><span style="color:var(--aqua)">▸</span><span>Exported figure → <span class="media-link">figures/loss.png</span> (1600×960)</span></div>
              <div class="log-line"><span class="log-ts">22:14:15</span><span style="color:var(--aqua)">▸</span><span>Compiled preprint → <span class="media-link">paper.pdf</span> (3 pages, TikZ)</span></div>
              <div class="log-line"><span class="log-ts">22:14:19</span><span style="color:var(--gold)">⚡</span><span>Notified <strong style="color:var(--fuji)">auth-refactor</strong> via <code style="color:var(--gold)">gato chat send</code></span></div>
            </div>

            <div class="term-col" id="view-auth" style="display:none">
              <div class="term-head" style="color:var(--title)">
                <span>▸ Antigravity · feat/oauth-v2 (isolated git worktree)</span>
                <span style="margin-left:auto" class="mux-pill">48/48 tests passed</span>
              </div>
              <div style="color:var(--old-white);margin-bottom:14px">Implemented zero-downtime JWT key rotation &amp; PKCE token exchange:</div>
              <div class="log-line"><span style="color:var(--spring)">+</span><span><strong style="color:var(--fuji)">src/auth/token_service.rs</strong> <span style="color:var(--spring)">+142</span> <span style="color:var(--coral)">-28</span></span></div>
              <div class="log-line"><span style="color:var(--spring)">+</span><span><strong style="color:var(--fuji)">src/routes/oauth_v2.rs</strong> <span style="color:var(--spring)">+89</span> <span style="color:var(--coral)">-12</span></span></div>
              <div class="log-line"><span style="color:var(--gold)">~</span><span><strong style="color:var(--fuji)">tests/pkce_rotation.rs</strong> <span style="color:var(--spring)">+64</span></span></div>
              <div style="margin:18px 0;padding:15px 18px;border-radius:10px;background:#181822;border:1px solid #363646;font-size:15px">
                <div style="color:var(--spring);font-weight:700;margin-bottom:6px">✓ cargo test --package core-api --lib</div>
                <div style="color:var(--old-white)">test result: <span style="color:var(--spring);font-weight:700">ok</span>. 48 passed; 0 failed; finished in 0.41s</div>
              </div>
              <div class="log-line"><span style="color:var(--title)">💬</span><span>Unread peer reply from <strong style="color:var(--peach)">train-v3</strong> — press <strong style="color:var(--gold)">Ctrl+Y</strong> to open Agent Chat</span></div>
            </div>
            <div class="pane-bottom-right" style="color:var(--dim)">Enter live-send · Ctrl+Y chat · M media</div>
          </div>

          <div class="chat-backdrop" id="chat-backdrop">
            <div class="chat-modal" id="chat-modal">
              <div class="chat-m-head">
                <div style="display:flex;align-items:center;gap:10px">
                  <img src="${ASSETS.gato}" style="width:20px;height:20px;border-radius:5px" alt="">
                  <strong style="color:var(--fuji)">Agent Chat</strong>
                  <span style="color:var(--dim)">·</span>
                  <span style="color:var(--aqua)">gato chat (5 peers connected)</span>
                </div>
                <span style="color:var(--dim);font-size:13px">Esc close · Tab target</span>
              </div>
              <div class="chat-m-body">
                <div class="chat-msg">
                  <div class="chat-msg-head">
                    <img src="${ASSETS.antigravity}" alt=""><strong style="color:var(--title)">auth-refactor</strong>
                    <span class="chat-pill" style="background:rgba(126,156,216,0.18);color:var(--title)">ask → train-v3</span>
                    <span style="margin-left:auto;color:var(--dim)">#14 · 22:14:11</span>
                  </div>
                  <div style="font-size:15px;color:var(--fuji)">Does the inference gateway expect <code style="color:var(--gold)">POST /api/v2/token</code> with Ed25519 JWKS?</div>
                </div>
                <div class="chat-msg highlight">
                  <div class="chat-msg-head">
                    <img src="${ASSETS.claude}" alt=""><strong style="color:var(--peach)">train-v3</strong>
                    <span class="chat-pill" style="background:rgba(152,187,108,0.2);color:var(--spring)">reply #14</span>
                    <span style="margin-left:auto;color:var(--dim)">#15 · 22:14:19</span>
                  </div>
                  <div style="font-size:15px;color:var(--fuji)">Confirmed! Switched checkpoint uploader to <code style="color:var(--aqua)">POST /api/v2/token</code> — latency verified at 1.8 ms on 8×A100.</div>
                </div>
                <div class="chat-msg" id="msg-broadcast" style="opacity:0;transform:translateY(8px)">
                  <div class="chat-msg-head">
                    <img src="${ASSETS.codex}" alt=""><strong style="color:var(--aqua)">lua-config</strong>
                    <span class="chat-pill" style="background:rgba(230,195,132,0.18);color:var(--gold)">broadcast @all</span>
                    <span style="margin-left:auto;color:var(--dim)">#16 · just now</span>
                  </div>
                  <div style="font-size:15px;color:var(--fuji)">Schema v2 frozen across all worktrees — ready for final merge &amp; CI green check ✓</div>
                </div>
              </div>
              <div class="chat-composer">
                <span id="chat-typing" style="color:var(--fuji)"></span>
                <span style="color:var(--dim);font-size:13px">Enter send</span>
              </div>
            </div>
          </div>
        </div>
      </div>
      <div class="click-ring" id="click-ring"></div>
      <div class="cursor" id="cursor">${CURSOR_SVG}</div>
      <div class="key-hud" id="key-hud"></div>
    </div>
    <script>
      ${HELPERS_JS}
      window.__renderFrame = function(t) {
        document.getElementById("sp-0").textContent = runSpin(t, 0);
        document.getElementById("sp-1").textContent = waitSpin(t, 1);
        document.getElementById("sp-2").textContent = runSpin(t, 2);

        const prog = 82 + Math.min(12, t * 1.4);
        document.getElementById("train-prog").style.width = prog.toFixed(1) + "%";
        const step = Math.floor(94200 + t * 620);
        document.getElementById("step-lbl").textContent = "step " + step.toLocaleString() + " / 100,000";
        document.getElementById("m-tok").textContent = (142.4 + Math.sin(t * 2.1) * 0.9).toFixed(1) + "k tok/s";

        const selAuth = t >= 2.6 && t < 9.3;
        document.getElementById("row-0").classList.toggle("selected", !selAuth);
        document.getElementById("row-2").classList.toggle("selected", selAuth);
        document.getElementById("view-train").style.display = selAuth ? "none" : "flex";
        document.getElementById("view-auth").style.display = selAuth ? "flex" : "none";
        document.getElementById("preview-title").textContent = selAuth ? "auth-refactor" : "train-v3";

        // Chat modal open 5.0 -> 9.0
        let modalAlpha = 0;
        if (t >= 5.0 && t < 5.32) modalAlpha = easeOutCubic((t - 5.0) / 0.32);
        else if (t >= 5.32 && t < 8.75) modalAlpha = 1;
        else if (t >= 8.75 && t < 9.15) modalAlpha = 1 - easeInOutCubic((t - 8.75) / 0.40);

        const bd = document.getElementById("chat-backdrop");
        const md = document.getElementById("chat-modal");
        bd.style.opacity = modalAlpha.toFixed(3);
        md.style.transform = "translateY(" + lerp(18, 0, modalAlpha).toFixed(1) + "px) scale(" + lerp(0.97, 1, modalAlpha).toFixed(4) + ")";

        if (t >= 5.3) document.getElementById("chat-badge").style.opacity = "0";
        else document.getElementById("chat-badge").style.opacity = "1";

        const bcAlpha = t >= 6.1 ? easeOutCubic((t - 6.1) / 0.35) : 0;
        const bcEl = document.getElementById("msg-broadcast");
        bcEl.style.opacity = bcAlpha.toFixed(3);
        bcEl.style.transform = "translateY(" + lerp(10, 0, bcAlpha).toFixed(1) + "px)";

        const fullCmd = "broadcast: Ship it! All 5 agents look green.";
        const typed = t >= 6.8 ? fullCmd.slice(0, Math.floor((t - 6.8) * 28)) : "";
        const blink = Math.floor(t * 2.5) % 2 === 0 ? "▋" : " ";
        document.getElementById("chat-typing").innerHTML = typed
          ? '<span style="color:var(--aqua)">@all </span>' + typed + '<span style="color:var(--gold)">' + blink + '</span>'
          : '<span style="color:var(--dim)">Message a peer or @all…</span>';

        // Keycap HUD
        const h1 = hudEnvelope(t, 2.35, 3.35);
        const h2 = hudEnvelope(t, 4.80, 5.95);
        const h3 = hudEnvelope(t, 8.65, 9.45);
        if (h1 > 0) setKeyHud("j / k", "Switch live agent", h1);
        else if (h2 > 0) setKeyHud("Ctrl+Y", "Open Agent Chat bus", h2);
        else if (h3 > 0) setKeyHud("Esc", "Return to fleet", h3);
        else setKeyHud("", "", 0);
      };
    </script>
  </body></html>`;
}

// ---------------------------------------------------------------------------
// SCENE 2: chat-media-split (10.5s, 60fps)
// Remote SSH a100-cluster -> click loss.png -> click paper.pdf -> Pg 1/3 -> 2/3
// -> click demos/rollout.mp4 -> 3x3 contact sheet!
// ---------------------------------------------------------------------------
function buildMediaSplitHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    ${BASE_CSS}
    .split-wrap {
      flex: 1;
      display: flex;
      min-width: 0;
      min-height: 0;
      overflow: hidden;
      border-radius: 10.5px;
    }
    .chat-col {
      flex: 1;
      min-width: 0;
      padding: 24px 26px 20px;
      display: flex;
      flex-direction: column;
      font-size: 16px;
      line-height: 1.65;
    }
    .media-col {
      width: 0px;
      overflow: hidden;
      flex-shrink: 0;
      border-left: 0px solid rgba(127, 180, 202, 0.5);
      background: #171720;
      display: flex;
      flex-direction: column;
    }
    .media-bar {
      padding: 13px 18px;
      background: #1c1c26;
      border-bottom: 1px solid rgba(220, 215, 186, 0.09);
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      white-space: nowrap;
      font-size: 13.5px;
    }
    .media-btn {
      padding: 3px 9px;
      border-radius: 6px;
      background: #2a2a37;
      border: 1px solid rgba(220, 215, 186, 0.14);
      color: var(--fuji);
      font-size: 12.5px;
      font-weight: 600;
    }
    .media-btn.lit {
      background: rgba(230, 195, 132, 0.22);
      border-color: var(--gold);
      color: var(--gold);
    }
    .media-stage {
      flex: 1;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 18px;
      position: relative;
      overflow: hidden;
    }
    .media-stage img {
      max-width: 100%;
      max-height: 100%;
      object-fit: contain;
      border-radius: 10px;
      box-shadow: 0 18px 46px rgba(0, 0, 0, 0.55);
    }
    .live-input {
      margin-top: auto;
      padding: 12px 16px;
      border-radius: 9px;
      background: #16161d;
      border: 1px solid rgba(127, 180, 202, 0.45);
      font-size: 14.5px;
      color: var(--old-white);
      display: flex;
      align-items: center;
      gap: 10px;
    }
  </style></head>
  <body>
    <div class="studio">
      <div class="window">
        <div class="titlebar">
          <div class="traffic"><span class="dot r"></span><span class="dot y"></span><span class="dot g"></span></div>
          <div class="win-title">ssh a100-cluster · gato — ghostty</div>
          <div class="win-right"><span style="color:var(--aqua)">Kitty a=q ✓</span></div>
        </div>
        <div class="tui-body">
          <div class="pane sidebar">
            <div class="pane-title"><img src="${ASSETS.gato}" alt=""><span>gato</span></div>
            <div class="pane-title-right" style="color:var(--aqua)">ssh</div>

            <div class="group-hdr"><span>▼</span><span>ml-evals</span><span class="cnt">(2)</span><span class="hair"></span></div>
            <div class="card-row selected">
              <img class="card-icon" src="${ASSETS.claude}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">train-v3</span><span class="status-glyph st-running" id="sp-0">◔</span></div>
                <div class="card-sub"><span class="branch">a100-cluster</span><span>·</span><span>&lt;1m</span></div>
              </div>
            </div>
            <div class="card-row">
              <img class="card-icon" src="${ASSETS.gemini}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">ssh-bench</span><span class="status-glyph st-idle">○</span></div>
                <div class="card-sub"><span class="branch">a100-cluster</span><span>·</span><span>3m</span></div>
              </div>
            </div>
            <div class="group-hdr" style="margin-top:8px"><span>▼</span><span>core-api</span><span class="cnt">(2)</span><span class="hair"></span></div>
            <div class="card-row">
              <img class="card-icon" src="${ASSETS.antigravity}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">auth-refactor</span><span class="status-glyph st-waiting" id="sp-1">◉</span></div>
                <div class="card-sub"><span class="branch">feat/oauth</span><span>·</span><span>2m</span></div>
              </div>
            </div>
            <div class="card-row">
              <img class="card-icon" src="${ASSETS.codex}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">lua-config</span><span class="status-glyph st-idle">○</span></div>
                <div class="card-sub"><span class="branch">main</span><span>·</span><span>5m</span></div>
              </div>
            </div>
            <div class="sidebar-spacer"></div>
            <div class="section-shelf">
              <div class="shelf-row"><img src="${ASSETS.inactive}" alt=""><span>Inactive</span><span class="cnt">1</span></div>
              <div class="shelf-row"><img src="${ASSETS.archive}" alt=""><span>Archive</span><span class="cnt">2</span></div>
            </div>
            <div class="pane-bottom-right">sort: <span style="color:var(--fuji)">Newest</span></div>
          </div>

          <div class="pane main-pane focused" style="border-color:var(--term-border)">
            <div class="pane-title" style="color:var(--term-border)">train-v3 · live</div>
            <div class="pane-title-right" style="color:var(--spring)">● Kitty split ready</div>

            <div class="split-wrap">
              <div class="chat-col">
                <div class="term-head" style="color:var(--peach)">▸ Claude Code · Evaluation complete on 8×A100</div>
                <div style="color:var(--fuji);margin-bottom:14px">Generated validation plot, preprint PDF, and 500 Hz rollout video:</div>
                <div style="display:flex;flex-direction:column;gap:12px;margin:6px 0 22px 10px">
                  <div>• <span class="media-link" id="lnk-loss">figures/loss.png</span> <span style="color:var(--dim)">(1600×960 PNG)</span></div>
                  <div>• <span class="media-link" id="lnk-pdf">paper.pdf</span> <span style="color:var(--dim)">(3 pages · LaTeX)</span></div>
                  <div>• <span class="media-link" id="lnk-vid">demos/rollout.mp4</span> <span style="color:var(--dim)">(0:06 H.264)</span></div>
                </div>
                <div style="color:var(--spring);font-weight:700;margin-bottom:8px">✓ Perplexity dropped 31.2% vs DDIM-16 baseline (1.28 ppl).</div>
                <div style="color:var(--muted);font-size:14.5px">Click any underlined path above to preview inline over SSH — zero <code style="color:var(--gold)">scp</code>.</div>

                <div class="live-input">
                  <span style="color:var(--term-border);font-weight:700">❯</span>
                  <span id="live-prompt">Keep typing right beside the preview…</span>
                </div>
              </div>

              <div class="media-col" id="media-col">
                <div class="media-bar">
                  <span style="color:var(--gold);font-weight:700" id="media-name">figures/loss.png</span>
                  <div style="display:flex;align-items:center;gap:6px" id="media-controls">
                    <span class="media-btn" id="btn-prev">◀ Pg</span>
                    <span style="color:var(--old-white);font-size:12.5px" id="media-badge">PNG · 1600×960</span>
                    <span class="media-btn" id="btn-next">Pg ▶</span>
                    <span class="media-btn" id="btn-3x3">3×3</span>
                  </div>
                </div>
                <div class="media-stage">
                  <img id="media-img" src="${ASSETS.loss}" alt="">
                </div>
              </div>
            </div>
            <div class="pane-bottom-right" style="color:var(--dim)">Ctrl+B m split · h/l pages · c 3×3 · f Full</div>
          </div>
        </div>
      </div>
      <div class="click-ring" id="click-ring"></div>
      <div class="cursor" id="cursor">${CURSOR_SVG}</div>
      <div class="key-hud" id="key-hud"></div>
    </div>
    <script>
      ${HELPERS_JS}
      const IMG_LOSS = "${ASSETS.loss}";
      const IMG_P1 = "${ASSETS.paper1}";
      const IMG_P2 = "${ASSETS.paper2}";
      const IMG_SHEET = "${ASSETS.rollout}";

      // Dynamically measure exact center coordinates of links/buttons in 1920x1080 studio coordinates
      function centerOf(id, dx = 0, dy = 0) {
        const el = document.getElementById(id);
        if (!el) return [960, 540];
        const r = el.getBoundingClientRect();
        return [r.left + r.width * 0.5 + dx, r.top + r.height * 0.5 + dy];
      }
      const PT_START = [920, 620];
      const PT_LOSS  = centerOf("lnk-loss");
      const PT_PDF   = centerOf("lnk-pdf");
      const PT_VID   = centerOf("lnk-vid");
      const PT_NEXT  = [1786, 128];

      function interpPt(a, b, p) {
        const e = easeInOutCubic(p);
        return [lerp(a[0], b[0], e), lerp(a[1], b[1], e)];
      }

      window.__renderFrame = function(t) {
        document.getElementById("sp-0").textContent = runSpin(t, 0);
        document.getElementById("sp-1").textContent = waitSpin(t, 2);

        // Split width animation: opens 1.35->1.75 (0->680px), closes 9.65->10.15
        let splitFrac = 0;
        if (t >= 1.35 && t < 1.78) splitFrac = easeOutCubic((t - 1.35) / 0.43);
        else if (t >= 1.78 && t < 9.65) splitFrac = 1;
        else if (t >= 9.65 && t < 10.15) splitFrac = 1 - easeInOutCubic((t - 9.65) / 0.50);

        const col = document.getElementById("media-col");
        col.style.width = (splitFrac * 690).toFixed(1) + "px";
        col.style.borderLeftWidth = splitFrac > 0.02 ? "1.5px" : "0px";

        // Active media state
        const img = document.getElementById("media-img");
        const nameEl = document.getElementById("media-name");
        const badgeEl = document.getElementById("media-badge");
        const btnPrev = document.getElementById("btn-prev");
        const btnNext = document.getElementById("btn-next");
        const btn3x3 = document.getElementById("btn-3x3");

        let activeLnk = "";
        let hoverLnk = "";
        btnNext.classList.remove("lit");
        btn3x3.classList.remove("lit");

        if (t < 4.35) {
          if (t >= 1.35) activeLnk = "loss";
          img.src = IMG_LOSS;
          nameEl.textContent = "figures/loss.png";
          badgeEl.textContent = "PNG · 1600×960";
          btnPrev.style.display = "none";
          btnNext.style.display = "none";
          btn3x3.style.display = "none";
        } else if (t < 7.35) {
          activeLnk = "pdf";
          const isP2 = t >= 5.75;
          img.src = isP2 ? IMG_P2 : IMG_P1;
          nameEl.textContent = "paper.pdf";
          badgeEl.textContent = isP2 ? "Pg 2 / 3" : "Pg 1 / 3";
          btnPrev.style.display = "inline-block";
          btnNext.style.display = "inline-block";
          btn3x3.style.display = "none";
          if (t >= 5.55 && t < 6.15) btnNext.classList.add("lit");
        } else {
          activeLnk = "vid";
          img.src = IMG_SHEET;
          nameEl.textContent = "demos/rollout.mp4";
          badgeEl.textContent = "00:06.0";
          btnPrev.style.display = "none";
          btnNext.style.display = "none";
          btn3x3.style.display = "inline-block";
          btn3x3.classList.add("lit");
        }

        // Smooth cursor choreography
        let pt = PT_START, cAlpha = 1;
        let ring = null;
        if (t < 0.35) { cAlpha = easeOutCubic(t / 0.35); pt = PT_START; }
        else if (t < 1.25) { pt = interpPt(PT_START, PT_LOSS, (t - 0.35) / 0.90); if (t > 1.05) hoverLnk = "loss"; }
        else if (t < 1.65) { pt = PT_LOSS; hoverLnk = "loss"; ring = [PT_LOSS, (t - 1.32) / 0.38]; }
        else if (t < 3.55) { pt = PT_LOSS; }
        else if (t < 4.28) { pt = interpPt(PT_LOSS, PT_PDF, (t - 3.55) / 0.73); if (t > 4.05) hoverLnk = "pdf"; }
        else if (t < 4.75) { pt = PT_PDF; hoverLnk = "pdf"; ring = [PT_PDF, (t - 4.32) / 0.38]; }
        else if (t < 5.65) { pt = interpPt(PT_PDF, PT_NEXT, (t - 4.90) / 0.75); }
        else if (t < 6.15) { pt = PT_NEXT; ring = [PT_NEXT, (t - 5.72) / 0.38]; }
        else if (t < 7.25) { pt = interpPt(PT_NEXT, PT_VID, (t - 6.45) / 0.80); if (t > 7.05) hoverLnk = "vid"; }
        else if (t < 7.80) { pt = PT_VID; hoverLnk = "vid"; ring = [PT_VID, (t - 7.32) / 0.38]; }
        else if (t < 9.75) { pt = PT_VID; }
        else { pt = PT_VID; cAlpha = 1 - easeInOutCubic((t - 9.75) / 0.45); }

        setCursor(pt[0], pt[1], cAlpha);
        if (ring && ring[1] > 0 && ring[1] < 1) setClickRing(ring[0][0], ring[0][1], ring[1]);
        else setClickRing(0, 0, 0);

        for (const k of ["loss", "pdf", "vid"]) {
          const el = document.getElementById("lnk-" + k);
          el.classList.toggle("active", activeLnk === k && splitFrac > 0.2);
          el.classList.toggle("hovered", hoverLnk === k);
        }

        // Subtle live typing beside split
        const cmd = "Run ablation with lambda_J = 0.04 on split-S track";
        const typed = t >= 2.2 && t < 9.5 ? cmd.slice(0, Math.floor((t - 2.2) * 14)) : "";
        document.getElementById("live-prompt").innerHTML = typed
          ? '<span style="color:var(--fuji)">' + typed + '</span><span style="color:var(--gold)">▋</span>'
          : '<span style="color:var(--dim)">Live-send active · click any path to dock preview</span>';

        const h1 = hudEnvelope(t, 1.30, 2.30);
        const h2 = hudEnvelope(t, 5.60, 6.55);
        const h3 = hudEnvelope(t, 7.30, 8.40);
        const h4 = hudEnvelope(t, 9.55, 10.30);
        if (h1 > 0) setKeyHud("Click", "Kitty SSH PNG split", h1);
        else if (h2 > 0) setKeyHud("l / Pg ▶", "Turn PDF page (2/3)", h2);
        else if (h3 > 0) setKeyHud("c", "3×3 MP4 contact sheet", h3);
        else if (h4 > 0) setKeyHud("Ctrl+B m", "Toggle media split", h4);
        else setKeyHud("", "", 0);
      };
    </script>
  </body></html>`;
}

// ---------------------------------------------------------------------------
// SCENE 3: wizard-rico-hero (8.5s, 60fps)
// Real-Rico crest + Wizard Rico hero + b parking into Inactive + Enter restore
// ---------------------------------------------------------------------------
function buildWizardRicoHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    ${BASE_CSS}
    .hero-wrap {
      flex: 1;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 18px;
      padding: 24px;
      text-align: center;
    }
    .hero-art {
      width: 540px;
      height: auto;
      image-rendering: auto;
      filter: drop-shadow(0 18px 40px rgba(0,0,0,0.45));
    }
    .hero-heading {
      font-size: 24px;
      font-weight: 700;
      color: var(--title);
      letter-spacing: -0.01em;
    }
    .hero-rule {
      width: 460px;
      height: 1px;
      background: linear-gradient(90deg, transparent, rgba(126,156,216,0.55), transparent);
    }
    .hero-keys {
      display: flex;
      flex-wrap: wrap;
      justify-content: center;
      gap: 14px;
      margin-top: 8px;
    }
    .hkey {
      display: inline-flex;
      align-items: center;
      gap: 8px;
      font-size: 14.5px;
      color: var(--muted);
    }
    .hkey kbd {
      padding: 4px 10px;
      border-radius: 6px;
      background: #2a2a37;
      border: 1px solid rgba(230,195,132,0.35);
      color: var(--gold);
      font-family: inherit;
      font-weight: 700;
      font-size: 13.5px;
    }
    .toast-bar {
      position: absolute;
      bottom: 24px;
      left: 50%;
      transform: translateX(-50%);
      padding: 9px 18px;
      border-radius: 10px;
      background: rgba(22, 22, 29, 0.94);
      border: 1px solid rgba(149, 127, 184, 0.55);
      color: var(--fuji);
      font-size: 14px;
      display: inline-flex;
      align-items: center;
      gap: 10px;
      opacity: 0;
    }
    .empty-left {
      padding: 58px 20px;
      text-align: center;
      color: var(--muted);
      font-size: 15px;
      line-height: 1.75;
    }
  </style></head>
  <body>
    <div class="studio">
      <div class="window">
        <div class="titlebar">
          <div class="traffic"><span class="dot r"></span><span class="dot y"></span><span class="dot g"></span></div>
          <div class="win-title">gato — ghostty</div>
          <div class="win-right"><span style="color:var(--gold)">Rico ready</span></div>
        </div>
        <div class="tui-body">
          <div class="pane sidebar focused">
            <div class="pane-title"><img src="${ASSETS.gato}" alt=""><span>gato</span></div>
            <div class="pane-title-right" style="color:var(--hint)">«</div>

            <div id="active-list">
              <div class="group-hdr"><span>▼</span><span>ml-evals</span><span class="cnt" id="act-cnt">(2)</span><span class="hair"></span></div>
              <div class="card-row selected" id="act-0">
                <img class="card-icon" src="${ASSETS.claude}" alt="">
                <div class="card-meta">
                  <div class="card-top"><span class="card-name">train-v3</span><span class="status-glyph st-running" id="sp-0">◔</span></div>
                  <div class="card-sub"><span class="branch">a100 · feat/cfm</span><span>·</span><span>&lt;1m</span></div>
                </div>
              </div>
              <div class="card-row" id="act-1">
                <img class="card-icon" src="${ASSETS.antigravity}" alt="">
                <div class="card-meta">
                  <div class="card-top"><span class="card-name">auth-refactor</span><span class="status-glyph st-idle">○</span></div>
                  <div class="card-sub"><span class="branch">feat/oauth-v2</span><span>·</span><span>2m</span></div>
                </div>
              </div>
            </div>

            <div class="empty-left" id="empty-left" style="display:none">
              <img src="${ASSETS.rico}" style="width:52px;height:52px;border-radius:12px;margin-bottom:10px;box-shadow:0 8px 24px rgba(0,0,0,0.45)" alt=""><br>
              <strong style="color:var(--fuji)">Workspace calm &amp; clear</strong><br>
              <span>Press <strong style="color:var(--gold)">Enter</strong> on any parked session to resume instantly</span>
            </div>

            <div class="sidebar-spacer"></div>
            <div class="section-shelf">
              <div class="shelf-row" id="inactive-hdr"><img src="${ASSETS.inactive}" alt=""><span style="color:var(--fuji);font-weight:700">Inactive</span><span class="cnt" id="inact-cnt">1</span></div>
              <div id="parked-items" style="display:flex;flex-direction:column;gap:2px;padding-left:6px">
                <div class="card-row dimmed-row" id="park-train" style="display:none;min-height:48px;padding:6px 10px 6px 12px">
                  <img class="card-icon" style="width:24px;height:24px" src="${ASSETS.claude}" alt="">
                  <div class="card-meta">
                    <div class="card-top"><span class="card-name" style="font-size:14.5px">train-v3</span><span class="status-glyph st-dormant">◌</span></div>
                    <div class="card-sub" style="font-size:12px"><span>parked · alive in mux</span></div>
                  </div>
                </div>
                <div class="card-row dimmed-row" id="park-auth" style="display:none;min-height:48px;padding:6px 10px 6px 12px">
                  <img class="card-icon" style="width:24px;height:24px" src="${ASSETS.antigravity}" alt="">
                  <div class="card-meta">
                    <div class="card-top"><span class="card-name" style="font-size:14.5px">auth-refactor</span><span class="status-glyph st-dormant">◌</span></div>
                    <div class="card-sub" style="font-size:12px"><span>parked · alive in mux</span></div>
                  </div>
                </div>
                <div class="card-row dimmed-row" style="min-height:48px;padding:6px 10px 6px 12px">
                  <img class="card-icon" style="width:24px;height:24px" src="${ASSETS.codex}" alt="">
                  <div class="card-meta">
                    <div class="card-top"><span class="card-name" style="font-size:14.5px">bench-scripts</span><span class="status-glyph st-dormant">◌</span></div>
                    <div class="card-sub" style="font-size:12px"><span>parked · 18m ago</span></div>
                  </div>
                </div>
              </div>
              <div class="shelf-row"><img src="${ASSETS.archive}" alt=""><span>Archive</span><span class="cnt">3</span></div>
              <div class="shelf-row"><img src="${ASSETS.trash}" alt=""><span>Trash</span><span class="cnt">0</span></div>
            </div>
            <div class="pane-bottom-right">sort: <span style="color:var(--fuji)">Newest</span></div>
          </div>

          <div class="pane main-pane">
            <div class="pane-title" id="r-title">train-v3</div>
            <div class="pane-title-right" id="r-stat" style="color:var(--spring)">● alive</div>

            <div class="term-col" id="pane-live">
              <div class="term-head" style="color:var(--peach)">▸ Claude Code · train-v3 (session state preserved)</div>
              <div style="color:var(--spring);font-weight:700;margin-bottom:10px">✓ Evaluation artifacts ready — 100k steps complete</div>
              <div style="color:var(--old-white);margin-bottom:16px">Press <strong style="color:var(--gold)">b</strong> anytime to tuck this session into <strong>Inactive</strong> without killing its PTY or background process.</div>
              <div style="padding:16px 20px;border-radius:10px;background:#181822;border:1px solid #363646;color:var(--fuji);font-size:15px">
                <div><span style="color:var(--aqua)">mux_backend</span>  = "libghostty-vt" (persistent daemon)</div>
                <div><span style="color:var(--aqua)">scrollback</span>   = 10,000 lines preserved across park/unpark</div>
                <div><span style="color:var(--aqua)">resume_time</span>  = 0.8 ms instant re-attach</div>
              </div>
            </div>

            <div class="hero-wrap" id="pane-hero" style="display:none">
              <img class="hero-art" id="hero-art" src="${ASSETS.hero}" alt="">
              <div class="hero-heading">Gato — Good Agents Orchestrator</div>
              <div class="hero-rule"></div>
              <div style="color:var(--old-white);font-size:15.5px">Select a session to preview, or wake a parked agent from Inactive</div>
              <div class="hero-keys">
                <span class="hkey"><kbd>n</kbd> New Agent</span>
                <span class="hkey"><kbd>b</kbd> Park / Unpark</span>
                <span class="hkey"><kbd>M</kbd> Media</span>
                <span class="hkey"><kbd>Ctrl+Y</kbd> Chat</span>
                <span class="hkey"><kbd>?</kbd> Help</span>
              </div>
            </div>

            <div class="toast-bar" id="toast-bar"></div>
          </div>
        </div>
      </div>
      <div class="click-ring" id="click-ring"></div>
      <div class="cursor" id="cursor">${CURSOR_SVG}</div>
      <div class="key-hud" id="key-hud"></div>
    </div>
    <script>
      ${HELPERS_JS}
      window.__renderFrame = function(t) {
        document.getElementById("sp-0").textContent = runSpin(t, 0);

        // Timeline:
        // 0.0-1.4: both active, train-v3 selected
        // 1.4-2.4: train-v3 parked -> auth-refactor active
        // 2.4-6.3: auth-refactor parked -> Wizard Rico hero visible!
        // 5.5-6.3: cursor highlights Inactive -> train-v3
        // 6.3-8.5: Enter pressed -> train-v3 glides right back into active view!
        const parkTrain = t >= 1.4 && t < 6.3;
        const parkAuth = t >= 2.4;
        const showHero = parkTrain && parkAuth;

        document.getElementById("act-0").style.display = parkTrain ? "none" : "flex";
        document.getElementById("act-1").style.display = parkAuth ? "none" : "flex";
        document.getElementById("active-list").style.display = showHero ? "none" : "block";
        document.getElementById("empty-left").style.display = showHero ? "block" : "none";
        document.getElementById("act-cnt").textContent = "(" + ((parkTrain ? 0 : 1) + (parkAuth ? 0 : 1)) + ")";

        document.getElementById("park-train").style.display = parkTrain ? "flex" : "none";
        document.getElementById("park-auth").style.display = parkAuth ? "flex" : "none";
        document.getElementById("inact-cnt").textContent = String(1 + (parkTrain ? 1 : 0) + (parkAuth ? 1 : 0));

        document.getElementById("act-0").classList.toggle("selected", !parkTrain);
        document.getElementById("act-1").classList.toggle("selected", parkTrain && !parkAuth);
        document.getElementById("park-train").classList.toggle("selected", showHero && t >= 5.2);

        document.getElementById("pane-live").style.display = showHero ? "none" : "flex";
        document.getElementById("pane-hero").style.display = showHero ? "flex" : "none";
        document.getElementById("r-title").textContent = showHero ? "gato · ready" : (parkTrain ? "auth-refactor" : "train-v3");
        document.getElementById("r-stat").innerHTML = showHero
          ? '<span style="color:var(--gold)">✦ Wizard Rico</span>'
          : '<span style="color:var(--spring)">● alive</span>';

        if (showHero) {
          const heroIn = easeOutCubic((t - 2.4) / 0.45);
          const floatY = Math.sin((t - 2.4) * 2.1) * 5;
          document.getElementById("hero-art").style.transform =
            "translateY(" + floatY.toFixed(1) + "px) scale(" + lerp(0.95, 1, heroIn).toFixed(4) + ")";
          document.getElementById("pane-hero").style.opacity = heroIn.toFixed(3);
        }

        // Toast banner on park / restore
        const toast = document.getElementById("toast-bar");
        const t1 = hudEnvelope(t, 1.4, 2.35);
        const t2 = hudEnvelope(t, 2.4, 3.6);
        const t3 = hudEnvelope(t, 6.3, 7.8);
        if (t1 > 0) {
          toast.innerHTML = '<span style="color:var(--accent)">◌</span> Parked <strong>train-v3</strong> into Inactive (PTY kept alive)';
          toast.style.opacity = t1.toFixed(3);
        } else if (t2 > 0) {
          toast.innerHTML = '<span style="color:var(--accent)">◌</span> Parked <strong>auth-refactor</strong> — workspace calm';
          toast.style.opacity = t2.toFixed(3);
        } else if (t3 > 0) {
          toast.innerHTML = '<span style="color:var(--spring)">✓</span> Restored <strong>train-v3</strong> in 0.8 ms — scrollback intact';
          toast.style.opacity = t3.toFixed(3);
        } else {
          toast.style.opacity = "0";
        }

        const h1 = hudEnvelope(t, 1.25, 2.55);
        const h2 = hudEnvelope(t, 6.10, 7.25);
        if (h1 > 0) setKeyHud("b", "Park session into Inactive", h1);
        else if (h2 > 0) setKeyHud("Enter", "Restore parked session", h2);
        else setKeyHud("", "", 0);
      };
    </script>
  </body></html>`;
}

// ---------------------------------------------------------------------------
// SCENE 4: init-lua-live (8.5s, 60fps)
// Neovim-style ~/.gato/init.lua live hot-reload cycling 4 Kanagawa accents
// ---------------------------------------------------------------------------
function buildInitLuaHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    ${BASE_CSS}
    .code-wrap {
      flex: 1;
      padding: 26px 32px;
      font-size: 18px;
      line-height: 1.72;
      white-space: pre;
    }
    .tk-c { color: #727169; font-style: italic; }
    .tk-k { color: #957fb8; font-weight: 600; }
    .tk-f { color: var(--accent); font-weight: 600; }
    .tk-s { color: #98bb6c; }
    .tk-p { color: #e6c384; }
    .accent-chip {
      display: inline-flex;
      align-items: center;
      gap: 7px;
      padding: 2px 10px;
      border-radius: 7px;
      background: rgba(var(--accent-rgb), 0.18);
      border: 1px solid rgba(var(--accent-rgb), 0.55);
      color: var(--fuji);
      font-weight: 700;
    }
    .swatch-dot {
      display: inline-block;
      width: 11px;
      height: 11px;
      border-radius: 50%;
      background: var(--accent);
      box-shadow: 0 0 10px var(--accent);
    }
    .reload-pill {
      display: inline-flex;
      align-items: center;
      gap: 7px;
      padding: 2px 10px;
      border-radius: 999px;
      background: rgba(152, 187, 108, 0.14);
      border: 1px solid rgba(152, 187, 108, 0.42);
      color: var(--spring);
      font-size: 12.5px;
      font-weight: 700;
    }
    .palette-strip {
      margin-top: 26px;
      display: flex;
      gap: 12px;
      white-space: normal;
    }
    .pal-btn {
      display: inline-flex;
      align-items: center;
      gap: 9px;
      padding: 10px 16px;
      border-radius: 10px;
      background: #181822;
      border: 1.5px solid #363646;
      font-size: 14px;
      font-weight: 600;
      color: var(--muted);
    }
    .pal-btn.active {
      border-color: var(--accent);
      background: rgba(var(--accent-rgb), 0.16);
      color: var(--fuji);
    }
    .pal-dot { width: 12px; height: 12px; border-radius: 50%; }
  </style></head>
  <body>
    <div class="studio">
      <div class="window">
        <div class="titlebar">
          <div class="traffic"><span class="dot r"></span><span class="dot y"></span><span class="dot g"></span></div>
          <div class="win-title" id="win-title">~/.gato/init.lua (Crystal Blue #7E9CD8) — gato</div>
          <div class="win-right"><span style="color:var(--spring)">Lua 5.4</span></div>
        </div>
        <div class="tui-body">
          <div class="pane sidebar focused">
            <div class="pane-title" id="s-title"><img src="${ASSETS.gato}" alt=""><span>gato</span></div>
            <div class="pane-title-right" style="color:var(--hint)">«</div>

            <div class="group-hdr" id="grp-1"><span>▼</span><span>config</span><span class="cnt">(3)</span><span class="hair"></span></div>
            <div class="card-row selected">
              <img class="card-icon" src="${ASSETS.codex}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">init-lua</span><span class="status-glyph st-running" id="sp-0">◔</span></div>
                <div class="card-sub"><span class="branch">~/.gato/init.lua</span><span>·</span><span>live</span></div>
              </div>
            </div>
            <div class="card-row">
              <img class="card-icon" src="${ASSETS.claude}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">theme-dev</span><span class="status-glyph st-idle">○</span></div>
                <div class="card-sub"><span class="branch">kanagawa-wave</span><span>·</span><span>2m</span></div>
              </div>
            </div>
            <div class="card-row">
              <img class="card-icon" src="${ASSETS.antigravity}" alt="">
              <div class="card-meta">
                <div class="card-top"><span class="card-name">ssh-hooks</span><span class="status-glyph st-waiting" id="sp-1">◉</span></div>
                <div class="card-sub"><span class="branch">core-api</span><span>·</span><span>3m</span></div>
              </div>
            </div>
            <div class="sidebar-spacer"></div>
            <div class="section-shelf">
              <div class="shelf-row"><img src="${ASSETS.inactive}" alt=""><span>Inactive</span><span class="cnt">1</span></div>
              <div class="shelf-row"><img src="${ASSETS.archive}" alt=""><span>Archive</span><span class="cnt">2</span></div>
            </div>
            <div class="pane-bottom-left">hot-reload active</div>
            <div class="pane-bottom-right">sort: <span style="color:var(--fuji)">Newest</span></div>
          </div>

          <div class="pane main-pane focused">
            <div class="pane-title" id="m-title">~/.gato/init.lua</div>
            <div class="pane-title-right"><span class="reload-pill" id="reload-pill">● reloaded 0.4ms</span></div>
            <div class="code-wrap"><span class="tk-c">-- ~/.gato/init.lua · Embedded Lua 5.4 (hot-reloads on save!)</span>
<span class="tk-k">local</span> gato = <span class="tk-f">require</span>(<span class="tk-s">"gato"</span>)

gato.<span class="tk-f">setup</span>({
  <span class="tk-p">theme</span> = {
    <span class="tk-p">name</span> = <span class="tk-s">"kanagawa-wave"</span>,
    <span class="tk-p">colors</span> = {
      <span class="tk-p">accent</span> = <span class="accent-chip"><span class="swatch-dot"></span><span id="hex-code">"#7E9CD8"</span></span>, <span class="tk-c" id="hex-comment">-- Crystal Blue</span>
    },
  },
  <span class="tk-p">session</span> = {
    <span class="tk-p">show_diagnostics_pane</span> = gato.<span class="tk-f">is_ssh</span>(),
  },
  <span class="tk-p">keys</span> = { <span class="tk-p">media_preview</span> = <span class="tk-s">"M"</span>, <span class="tk-p">diff</span> = <span class="tk-s">"D"</span> },
})<div class="palette-strip">
  <div class="pal-btn active" id="sw-0"><span class="pal-dot" style="background:#7e9cd8"></span>Crystal Blue</div>
  <div class="pal-btn" id="sw-1"><span class="pal-dot" style="background:#d27e99"></span>Sakura Pink</div>
  <div class="pal-btn" id="sw-2"><span class="pal-dot" style="background:#7aa89f"></span>Wave Aqua</div>
  <div class="pal-btn" id="sw-3"><span class="pal-dot" style="background:#e6c384"></span>Carp Yellow</div>
</div></div>
            <div class="pane-bottom-right" style="color:var(--dim)">config.toml fallback · ~/.gato/lua/*.lua</div>
          </div>
        </div>
      </div>
      <div class="click-ring" id="click-ring"></div>
      <div class="cursor" id="cursor">${CURSOR_SVG}</div>
      <div class="key-hud" id="key-hud"></div>
    </div>
    <script>
      ${HELPERS_JS}
      const THEMES = [
        { hex: "#7E9CD8", name: "Crystal Blue" },
        { hex: "#D27E99", name: "Sakura Pink" },
        { hex: "#7AA89F", name: "Wave Aqua" },
        { hex: "#E6C384", name: "Carp Yellow" },
      ];
      const SEG = 2.125; // 4 * 2.125 = 8.5s exact loop

      window.__renderFrame = function(t) {
        document.getElementById("sp-0").textContent = runSpin(t, 0);
        document.getElementById("sp-1").textContent = waitSpin(t, 1);

        const idx = Math.floor(t / SEG) % 4;
        const nextIdx = (idx + 1) % 4;
        const local = t - Math.floor(t / SEG) * SEG;

        // Hold for 1.65s, smooth color glide over last 0.475s into next jewel tone
        const transStart = SEG - 0.475;
        const mix = local > transStart ? easeInOutCubic((local - transStart) / 0.475) : 0;
        const col = lerpHex(THEMES[idx].hex, THEMES[nextIdx].hex, mix);

        const displayIdx = mix > 0.5 ? nextIdx : idx;
        const cur = THEMES[displayIdx];

        const root = document.documentElement.style;
        root.setProperty("--accent", col.hex);
        root.setProperty("--accent-rgb", col.rgb);
        root.setProperty("--title", col.hex);

        document.getElementById("hex-code").textContent = '"' + cur.hex + '"';
        document.getElementById("hex-comment").textContent = "-- " + cur.name;
        document.getElementById("win-title").textContent = "~/.gato/init.lua (" + cur.name + " " + cur.hex + ") — gato";
        document.getElementById("grp-1").style.color = col.hex;

        for (let i = 0; i < 4; i++) {
          document.getElementById("sw-" + i).classList.toggle("active", i === displayIdx);
        }

        // Flash reload pill right after each save transition
        const sinceSave = local < 0.65 ? local : 99;
        const pill = document.getElementById("reload-pill");
        pill.style.opacity = sinceSave < 0.65 ? "1" : "0.78";
        pill.textContent = sinceSave < 0.65 ? "✦ hot-reloaded 0.4ms" : "● init.lua live";

        const hudA = t > 1.7 ? hudEnvelope(local, SEG - 0.52, SEG) + hudEnvelope(local, 0, 0.45) : 0;
        if (hudA > 0.01) setKeyHud(":w", "Hot-reload " + cur.name, Math.min(1, hudA));
        else setKeyHud("", "", 0);
      };
    </script>
  </body></html>`;
}

const SCENES = [
  { name: "dashboard-kanagawa", duration: 10.0, posterAt: 5.9, qaTimes: [1.0, 3.5, 7.6], gifFps: 20, html: buildDashboardHtml },
  { name: "chat-media-split", duration: 10.5, posterAt: 5.9, qaTimes: [2.6, 6.2, 8.5], gifFps: 20, html: buildMediaSplitHtml },
  { name: "wizard-rico-hero", duration: 8.5, posterAt: 4.2, qaTimes: [0.8, 4.2, 7.0], gifFps: 20, html: buildWizardRicoHtml },
  { name: "init-lua-live", duration: 8.5, posterAt: 3.1, qaTimes: [0.8, 3.0, 5.2, 7.2], gifFps: 20, html: buildInitLuaHtml },
];

async function renderScene(browser, scene) {
  const mp4Out = join(WEBSITE_GATO_DIR, `${scene.name}.mp4`);
  const webpOut = join(WEBSITE_GATO_DIR, `${scene.name}.webp`);
  const gifOut = join(README_DEMOS_DIR, `${scene.name}.gif`);
  const totalFrames = Math.round(scene.duration * FPS);
  const posterFrame = Math.round(scene.posterAt * FPS);
  const qaFrames = new Set(scene.qaTimes.map((s) => Math.round(s * FPS)));

  console.log(`[tui-4k] Rendering ${scene.name} (${totalFrames} frames @ ${FPS}fps = ${scene.duration}s)...`);
  const t0 = Date.now();

  const context = await browser.newContext({
    viewport: { width: 1920, height: 1080 },
    deviceScaleFactor: 2,
  });
  const page = await context.newPage();
  await page.setContent(scene.html(), { waitUntil: "load" });
  await page.evaluate(() => document.fonts.ready);

  const cdp = await context.newCDPSession(page);
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1920,
    height: 1080,
    deviceScaleFactor: 2,
    mobile: false,
  });

  const ff = spawn(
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
      mp4Out,
    ],
    { stdio: ["pipe", "inherit", "inherit"] }
  );

  const ffDone = new Promise((res, rej) => {
    ff.on("error", rej);
    ff.on("close", (code) => (code === 0 ? res() : rej(new Error(`ffmpeg exited ${code}`))));
  });

  let posterBuf = null;
  for (let i = 0; i < totalFrames; i++) {
    const tSec = i / FPS;
    await page.evaluate((t) => window.__renderFrame(t), tSec);
    const { data } = await cdp.send("Page.captureScreenshot", { format: "png" });
    const buf = Buffer.from(data, "base64");
    if (i === posterFrame) posterBuf = buf;
    if (qaFrames.has(i)) {
      writeFileSync(join(QA_DIR, `${scene.name}-f${String(i).padStart(4, "0")}.png`), buf);
    }
    if (!ff.stdin.write(buf)) {
      await new Promise((r) => ff.stdin.once("drain", r));
    }
    if ((i + 1) % 120 === 0 || i + 1 === totalFrames) {
      const elapsed = ((Date.now() - t0) / 1000).toFixed(1);
      console.log(`  [${scene.name}] ${i + 1}/${totalFrames} frames (${elapsed}s)`);
    }
  }

  ff.stdin.end();
  await ffDone;
  await context.close();

  // Crisp 1920x1080 WebP poster for jiaxux.ing/gato/
  if (posterBuf) {
    const tmpPoster = join(QA_DIR, `${scene.name}-poster-4k.png`);
    writeFileSync(tmpPoster, posterBuf);
    const pRes = spawnSync(
      "magick",
      [tmpPoster, "-resize", "1920x1080", "-quality", "88", webpOut],
      { stdio: "inherit" }
    );
    if (pRes.status !== 0) throw new Error(`WebP poster encode failed for ${scene.name}`);
  }

  // Crisp 1280x720 2-pass palette GIF for README.md (1.45x Retina over 880px README width)
  const palPath = join(QA_DIR, `${scene.name}-pal.png`);
  const gifFilter = `fps=18,scale=1280:720:flags=lanczos`;
  const g1 = spawnSync(
    "ffmpeg",
    ["-y", "-loglevel", "error", "-i", mp4Out, "-vf", `${gifFilter},palettegen=max_colors=256:stats_mode=diff`, palPath],
    { stdio: "inherit" }
  );
  if (g1.status !== 0) throw new Error(`GIF palettegen failed for ${scene.name}`);
  const g2 = spawnSync(
    "ffmpeg",
    [
      "-y",
      "-loglevel",
      "error",
      "-i",
      mp4Out,
      "-i",
      palPath,
      "-lavfi",
      `${gifFilter}[x];[x][1:v]paletteuse=dither=sierra2_4a:diff_mode=rectangle`,
      gifOut,
    ],
    { stdio: "inherit" }
  );
  if (g2.status !== 0) throw new Error(`GIF encode failed for ${scene.name}`);

  console.log(`[tui-4k] Finished ${scene.name} in ${((Date.now() - t0) / 1000).toFixed(1)}s`);
}

async function main() {
  const targets = ONLY ? SCENES.filter((s) => s.name === ONLY) : SCENES;
  if (!targets.length) throw new Error(`Unknown scene: ${ONLY}`);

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
      "--ignore-gpu-blocklist",
    ],
  });

  try {
    // Render all scenes concurrently across CPU cores for fast 4K 60fps output
    await Promise.all(targets.map((scene) => renderScene(browser, scene)));
  } finally {
    await browser.close();
  }
  console.log("[tui-4k] All TUI 4K reels, WebP posters, and README GIFs complete!");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
