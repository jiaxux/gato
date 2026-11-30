export const DEFAULT_MOBILE_FONT_SIZE = 13;
const LEGACY_MOBILE_FONT_SIZE = 8;
const WEB_SETTINGS_STORAGE_KEY = "aoe-web-settings";

/**
 * Resolve the effective mobile terminal font size. The legacy default was 8px,
 * which is preserved only when explicitly saved in localStorage; otherwise
 * unsaved mobile users get the 13px default.
 */
export function resolveEffectiveMobileFontSize(configured: number): number {
  if (configured !== LEGACY_MOBILE_FONT_SIZE) return configured;
  try {
    const raw = typeof localStorage !== "undefined" ? localStorage.getItem(WEB_SETTINGS_STORAGE_KEY) : null;
    if (raw) {
      const parsed = JSON.parse(raw) as Record<string, unknown>;
      if (typeof parsed.mobileFontSize === "number") return configured;
    }
  } catch {
    // Storage unavailable or malformed: fall back to the mobile default.
  }
  return DEFAULT_MOBILE_FONT_SIZE;
}
