#!/usr/bin/env node
/**
 * Render crisp Retina hero capability card (`assets/readme-fleet.png`, 1840x892)
 * and OpenGraph social card (`assets/social-preview.png` & website copy, 1280x640)
 * featuring the real NY12 Rico logo + Native Desktop App + Kanagawa TUI highlights.
 */

import { createRequire } from "node:module";
import { copyFileSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "..", "..");
const ICONS_DIR = join(REPO_ROOT, "desktop", "public", "icons");
const WEBSITE_GATO_DIR = "/Users/jixing/Code/website/jiaxux.ing/assets/img/gato";
const CHROME_PATH = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

const require = createRequire(import.meta.url);
const { chromium } = require(join(REPO_ROOT, "web", "node_modules", "playwright-core"));

function uri(p) {
  return `data:image/png;base64,${readFileSync(p).toString("base64")}`;
}

const ICONS = {
  logo: uri(join(REPO_ROOT, "assets", "logo.png")),
  antigravity: uri(join(ICONS_DIR, "antigravity.png")),
  claude: uri(join(ICONS_DIR, "claude.png")),
  codex: uri(join(ICONS_DIR, "codex.png")),
  gemini: uri(join(ICONS_DIR, "gemini.png")),
  opencode: uri(join(ICONS_DIR, "opencode.png")),
  cursor: uri(join(ICONS_DIR, "cursor.png")),
  copilot: uri(join(ICONS_DIR, "copilot.png")),
  kimi: uri(join(ICONS_DIR, "kimi.png")),
  qwen: uri(join(ICONS_DIR, "qwen.png")),
};

function fleetCardHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    * { box-sizing: border-box; margin: 0; padding: 0; }
    html, body {
      width: 1840px; height: 892px; overflow: hidden;
      background: transparent;
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Display", "Inter", sans-serif;
      -webkit-font-smoothing: antialiased;
    }
    .card {
      width: 920px; height: 446px;
      transform: scale(2);
      transform-origin: top left;
      border-radius: 22px;
      padding: 22px 26px 20px;
      position: relative;
      overflow: hidden;
      background:
        radial-gradient(520px 260px at 14% 0%, rgba(126,156,216,0.16), transparent 65%),
        radial-gradient(500px 260px at 88% 4%, rgba(230,195,132,0.13), transparent 65%),
        linear-gradient(165deg, #1a1a24 0%, #14141c 56%, #181822 100%);
      border: 1px solid rgba(220,215,186,0.14);
      display: flex;
      flex-direction: column;
      justify-content: space-between;
    }
    .kicker {
      display: flex; align-items: center; gap: 12px;
      font-family: "JetBrains Mono", monospace;
      font-size: 10px; font-weight: 700; letter-spacing: 0.16em;
      color: #c8c093; text-transform: uppercase;
      justify-content: center;
    }
    .kicker::before, .kicker::after {
      content: ""; flex: 1; height: 1px;
      background: linear-gradient(90deg, transparent, rgba(220,215,186,0.18), transparent);
    }
    .caps {
      display: grid;
      grid-template-columns: repeat(3, 1fr);
      gap: 11px;
    }
    .cap {
      position: relative;
      padding: 12px 14px 12px 16px;
      border-radius: 13px;
      background: rgba(31,31,40,0.88);
      border: 1px solid rgba(220,215,186,0.10);
      display: flex;
      align-items: center;
      gap: 12px;
    }
    .cap::before {
      content: "";
      position: absolute; left: 0; top: 10px; bottom: 10px; width: 3px; border-radius: 2px;
      background: var(--c);
    }
    .cap-ic {
      width: 32px; height: 32px; border-radius: 9px;
      display: grid; place-items: center;
      background: rgba(22,22,29,0.85);
      border: 1px solid rgba(220,215,186,0.12);
      color: var(--c);
      font-family: "JetBrains Mono", monospace;
      font-size: 14px; font-weight: 700;
      flex-shrink: 0;
    }
    .cap-t { font-size: 13.5px; font-weight: 700; color: #dcd7ba; margin-bottom: 2px; }
    .cap-s { font-family: "JetBrains Mono", monospace; font-size: 10.5px; color: #8b8980; }
    .fleet-row {
      display: flex; justify-content: center; gap: 10px;
    }
    .ag {
      position: relative;
      width: 162px;
      padding: 10px 12px;
      border-radius: 12px;
      background: rgba(31,31,40,0.92);
      border: 1px solid rgba(220,215,186,0.10);
      display: flex; align-items: center; gap: 10px;
      overflow: hidden;
    }
    .ag::before {
      content: ""; position: absolute; top: 0; left: 16px; right: 16px; height: 2px;
      background: var(--c); opacity: 0.78; border-radius: 0 0 2px 2px;
    }
    .ag img {
      width: 28px; height: 28px; border-radius: 7px; padding: 3px;
      background: #16161d; border: 1px solid rgba(220,215,186,0.10);
      object-fit: contain;
    }
    .ag-n { font-size: 12.5px; font-weight: 700; color: #dcd7ba; line-height: 1.2; }
    .ag-m { font-family: "JetBrains Mono", monospace; font-size: 9.8px; color: #8b8980; margin-top: 2px; }
    .ag-m b { color: var(--c); }
    .foot {
      text-align: center;
      font-family: "JetBrains Mono", monospace;
      font-size: 10.2px;
      color: #8b8980;
    }
  </style></head>
  <body>
    <div class="card">
      <div class="kicker">Native Desktop App &amp; Kanagawa Terminal · Built for Local &amp; Remote SSH Flow</div>
      <div class="caps">
        <div class="cap" style="--c:#7e9cd8"><div class="cap-ic">⌘</div><div><div class="cap-t">Gato Desktop App</div><div class="cap-s">Liquid Glass · macOS &amp; Linux</div></div></div>
        <div class="cap" style="--c:#e6c384"><div class="cap-ic">∑</div><div><div class="cap-t">KaTeX &amp; Retina PDF</div><div class="cap-s">LaTeX Math · pdf.js Lightbox</div></div></div>
        <div class="cap" style="--c:#7aa89f"><div class="cap-ic">◫</div><div><div class="cap-t">SSH Kitty Media</div><div class="cap-s">Click PNG · PDF · MP4 in Chat</div></div></div>
        <div class="cap" style="--c:#957fb8"><div class="cap-ic">☾</div><div><div class="cap-t">Lua 5.4 &amp; /slash</div><div class="cap-s">Hot-Reload · /gato Rico Cameo</div></div></div>
        <div class="cap" style="--c:#ffa066"><div class="cap-ic">⚡</div><div><div class="cap-t">Native Ghostty Mux</div><div class="cap-s">libghostty-vt · Zero tmux Req</div></div></div>
        <div class="cap" style="--c:#98bb6c"><div class="cap-ic">◈</div><div><div class="cap-t">iPhone PWA &amp; Chat</div><div class="cap-s">Tailscale QR · Inter-Agent Bus</div></div></div>
      </div>

      <div class="kicker" style="color:#e6c384">Supported Agent Fleet · Native Kitty &amp; Desktop Brand Icons</div>

      <div class="fleet-row">
        <div class="ag" style="--c:#7e9cd8"><img src="${ICONS.antigravity}"><div><div class="ag-n">Antigravity</div><div class="ag-m"><b>●</b> Hooks · /fork</div></div></div>
        <div class="ag" style="--c:#ffa066"><img src="${ICONS.claude}"><div><div class="ag-n">Claude Code</div><div class="ag-m"><b>●</b> Hooks · Live</div></div></div>
        <div class="ag" style="--c:#7aa89f"><img src="${ICONS.codex}"><div><div class="ag-n">Codex CLI</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
        <div class="ag" style="--c:#957fb8"><img src="${ICONS.gemini}"><div><div class="ag-n">Gemini CLI</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
        <div class="ag" style="--c:#98bb6c"><img src="${ICONS.opencode}"><div><div class="ag-n">OpenCode</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
      </div>
      <div class="fleet-row">
        <div class="ag" style="--c:#e6c384"><img src="${ICONS.cursor}"><div><div class="ag-n">Cursor</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
        <div class="ag" style="--c:#7fb4ca"><img src="${ICONS.copilot}"><div><div class="ag-n">Copilot</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
        <div class="ag" style="--c:#d27e99"><img src="${ICONS.kimi}"><div><div class="ag-n">Kimi</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
        <div class="ag" style="--c:#7e9cd8"><img src="${ICONS.qwen}"><div><div class="ag-n">Qwen</div><div class="ag-m"><b>●</b> Live-Send</div></div></div>
      </div>

      <div class="foot">+ Also supported: Mistral Vibe · Pi.dev · Oh My Pi · Factory Droid · Hermes · Kiro CLI</div>
    </div>
  </body></html>`;
}

function socialPreviewHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><style>
    * { box-sizing: border-box; margin: 0; padding: 0; }
    html, body {
      width: 1280px; height: 640px; overflow: hidden;
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Display", "Inter", sans-serif;
      -webkit-font-smoothing: antialiased;
      background:
        radial-gradient(760px 440px at 26% 35%, rgba(230,195,132,0.22), transparent 64%),
        radial-gradient(720px 480px at 82% 28%, rgba(126,156,216,0.20), transparent 64%),
        radial-gradient(640px 400px at 70% 88%, rgba(149,127,184,0.16), transparent 62%),
        linear-gradient(155deg, #16161d 0%, #111118 55%, #1a1b26 100%);
      color: #dcd7ba;
      display: flex; align-items: center; justify-content: center;
      position: relative;
    }
    .grid-bg {
      position: absolute; inset: 0;
      background-image: radial-gradient(rgba(220,215,186,0.06) 1px, transparent 1px);
      background-size: 28px 28px;
      opacity: 0.6;
    }
    .wrap {
      position: relative; z-index: 2;
      display: flex; align-items: center; gap: 58px;
      padding: 0 76px;
      width: 100%;
    }
    .emblem {
      position: relative;
      flex-shrink: 0;
    }
    .emblem::before {
      content: "";
      position: absolute; inset: -24px; border-radius: 50%;
      background: radial-gradient(circle, rgba(230,195,132,0.38), rgba(126,156,216,0.20) 52%, transparent 74%);
      filter: blur(22px);
    }
    .emblem img {
      position: relative;
      width: 276px; height: 276px;
      border-radius: 56px;
      box-shadow: 0 32px 76px rgba(0,0,0,0.68), 0 0 0 1.5px rgba(230,195,132,0.34);
    }
    .copy { flex: 1; }
    .eyebrow {
      display: inline-flex; align-items: center; gap: 10px;
      padding: 7px 15px; border-radius: 999px;
      background: rgba(31,31,40,0.9);
      border: 1px solid rgba(126,156,216,0.42);
      font-family: "JetBrains Mono", monospace;
      font-size: 15px; font-weight: 600; color: #e6c384;
      margin-bottom: 18px;
    }
    h1 {
      font-size: 74px; font-weight: 800; letter-spacing: -0.04em; line-height: 1.0;
      background: linear-gradient(180deg, #fffdf4 0%, #dcd7ba 54%, #e6c384 100%);
      -webkit-background-clip: text; color: transparent;
      margin-bottom: 16px;
    }
    .sub {
      font-size: 24px; line-height: 1.45; color: #c8c093; margin-bottom: 28px;
    }
    .sub strong { color: #dcd7ba; font-weight: 700; }
    .pills { display: flex; flex-wrap: wrap; gap: 10px; }
    .pill {
      padding: 7px 12px; border-radius: 10px;
      background: rgba(31,31,40,0.92);
      border: 1px solid rgba(220,215,186,0.14);
      font-family: "JetBrains Mono", monospace;
      font-size: 13.5px; color: #dcd7ba;
      white-space: nowrap;
    }
    .bar {
      position: absolute; bottom: 0; left: 0; right: 0; height: 5px;
      background: linear-gradient(90deg, #7e9cd8, #957fb8, #e6c384, #7aa89f, #98bb6c);
    }
  </style></head>
  <body>
    <div class="grid-bg"></div>
    <div class="wrap">
      <div class="emblem"><img src="${ICONS.logo}" alt="Gato Rico"></div>
      <div class="copy">
        <div class="eyebrow">● Good Agents Orchestrator · Desktop + TUI</div>
        <h1>Gato</h1>
        <p class="sub"><strong>Native Liquid Glass Desktop App</strong> &amp; calm <strong>Kanagawa Terminal</strong> for parallel Claude, Antigravity, Codex &amp; Gemini agents.</p>
        <div class="pills">
          <span class="pill">KaTeX Math &amp; Retina PDF</span>
          <span class="pill">SSH Kitty Media Split</span>
          <span class="pill">Lua 5.4 init.lua</span>
          <span class="pill">Native Ghostty Mux</span>
        </div>
      </div>
    </div>
    <div class="bar"></div>
  </body></html>`;
}

async function main() {
  const browser = await chromium.launch({
    executablePath: CHROME_PATH,
    headless: true,
    args: ["--no-sandbox", "--disable-gpu-sandbox", "--window-size=1920,1080"],
  });

  try {
    // 1. README capabilities & fleet banner (1840x892 native via exact clip)
    const c1 = await browser.newContext({ viewport: { width: 1840, height: 892 }, deviceScaleFactor: 1 });
    const p1 = await c1.newPage();
    const cdp1 = await c1.newCDPSession(p1);
    await cdp1.send("Emulation.setDeviceMetricsOverride", { width: 1840, height: 892, deviceScaleFactor: 1, mobile: false });
    await p1.setContent(fleetCardHtml(), { waitUntil: "load" });
    await p1.evaluate(() => document.fonts.ready);
    await p1.locator(".card").screenshot({ path: join(REPO_ROOT, "assets", "readme-fleet.png"), omitBackground: true });
    await c1.close();

    // 2. Social preview card (1280x640 @1x) for both gato & jiaxux.ing
    const c2 = await browser.newContext({ viewport: { width: 1280, height: 640 }, deviceScaleFactor: 1 });
    const p2 = await c2.newPage();
    const cdp2 = await c2.newCDPSession(p2);
    await cdp2.send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 640, deviceScaleFactor: 1, mobile: false });
    await p2.setContent(socialPreviewHtml(), { waitUntil: "load" });
    await p2.evaluate(() => document.fonts.ready);
    const spOut = join(REPO_ROOT, "assets", "social-preview.png");
    await p2.screenshot({ path: spOut });
    copyFileSync(spOut, join(WEBSITE_GATO_DIR, "social-preview.png"));
    await c2.close();
  } finally {
    await browser.close();
  }
  console.log("[brand-cards] Updated assets/readme-fleet.png & assets/social-preview.png (both repos)!");
}

main().catch((e) => { console.error(e); process.exit(1); });
