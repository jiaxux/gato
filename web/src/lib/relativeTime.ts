export interface RelativeTimeOptions {
  /** Show seconds below 1 minute ("just now" < 10s, "${secs}s ago" < 60s). */
  showSeconds?: boolean;
  /** Collapse >= 30 days into "${months}mo ago". */
  includeMonths?: boolean;
  /** Fallback returned when input is null, undefined, empty, 0, or unparseable. */
  fallback?: string;
}

/**
 * Format an ISO timestamp or epoch-millisecond number as a compact relative
 * time string (e.g. "just now", "5m ago", "2h ago", "3d ago").
 * Guards invalid/non-finite timestamps so it never returns "NaNd ago".
 */
export function formatRelativeTime(
  input: string | number | null | undefined,
  opts: RelativeTimeOptions = {},
): string {
  const { showSeconds = false, includeMonths = false, fallback = "" } = opts;
  if (input === null || input === undefined || input === "" || input === 0) return fallback;
  const ms = typeof input === "number" ? input : new Date(input).getTime();
  if (!Number.isFinite(ms)) return fallback;
  const diff = Date.now() - ms;
  const secs = Math.floor(diff / 1000);
  if (showSeconds) {
    if (secs < 10) return "just now";
    if (secs < 60) return `${secs}s ago`;
  } else if (secs < 60) {
    return "just now";
  }
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  if (includeMonths && days >= 30) {
    return `${Math.floor(days / 30)}mo ago`;
  }
  return `${days}d ago`;
}
