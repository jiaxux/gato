// Shared duration / elapsed-time formatters for ACP cards, panels, and chrome.
// Each helper preserves the exact phrasing its call sites expect so live ticks
// and completed labels keep consistent widths and punctuation.

/** Tool-card duration: sub-second as `<N> ms`, under a minute as `<N.N>s`,
 *  a minute and above as `<M>m <S>s`. */
export function formatDurationMs(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  const totalSec = Math.floor(ms / 1000);
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${m}m ${s}s`;
}

/** Short human duration from seconds: `45s`, `3m 14s`, `3m`, `1h 7m`, `2d 4h`.
 *  Used in schedule and monitor headers where trailing zero units are omitted. */
export function formatDurationSeconds(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) {
    const rem = s % 60;
    return rem === 0 ? `${m}m` : `${m}m ${rem}s`;
  }
  const h = Math.floor(m / 60);
  if (h < 24) {
    const rem = m % 60;
    return rem === 0 ? `${h}h` : `${h}h ${rem}m`;
  }
  const d = Math.floor(h / 24);
  const rem = h % 24;
  return rem === 0 ? `${d}d` : `${d}d ${rem}h`;
}

/** Elapsed time from milliseconds for background agents: `5s`, `2m 0s`, `1h 5m`. */
export function formatElapsedMs(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

/** Elapsed time from seconds for live-ticking status badges: `9s`, `1m 09s`.
 *  Zero-pads single-digit seconds in the minute case so the badge width does
 *  not jump between `1m 09s` and `1m 10s`. */
export function formatElapsedSeconds(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const minutes = Math.floor(s / 60);
  const rem = s % 60;
  return `${minutes}m ${rem.toString().padStart(2, "0")}s`;
}
