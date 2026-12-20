import type { CSSProperties } from "react";
import { IOS_PWA_ACCESSORY_BAR_PX } from "../hooks/useMobileKeyboard";

/** Snug iPhone Home Indicator resting bottom clearance: clears the 13px bottom
 *  home-indicator pill without leaving a bloated 34px empty dark band. */
export const MOBILE_COMPOSER_RESTING_BOTTOM_PAD =
  "var(--mobile-home-indicator-pad, max(0.5rem, calc(env(safe-area-inset-bottom, 0px) - 16px)))";

/** Pure bottom-inset policy for mobile chat composers (ChatComposer &
 *  MobileChatComposer):
 *  - Avoids double-lifting when `#root` already tracks `visualViewport`.
 *  - Drops `env(safe-area-inset-bottom)` completely while the keyboard is open.
 *  - Reserves `IOS_PWA_ACCESSORY_BAR_PX + 8` on installed iOS Standalone PWAs
 *    whose viewport shrunk for the keys only, so the floating `< > ✓` bar never
 *    overlaps the composer text box. */
export function mobileComposerBottomStyle(opts: {
  keyboardOpen: boolean;
  keyboardHeight: number;
  manageKeyboardLift?: boolean;
  rootLockedToVisualViewport: boolean;
  iosPwaAccessoryOverlap: boolean;
}): CSSProperties {
  const shouldManageLift = opts.manageKeyboardLift ?? true;
  if (shouldManageLift && !opts.rootLockedToVisualViewport && opts.keyboardHeight > 0) {
    return { paddingBottom: `${opts.keyboardHeight + 8}px` };
  }
  if (opts.keyboardOpen) {
    return {
      paddingBottom: opts.iosPwaAccessoryOverlap ? `${IOS_PWA_ACCESSORY_BAR_PX + 8}px` : "0.5rem",
    };
  }
  return { paddingBottom: MOBILE_COMPOSER_RESTING_BOTTOM_PAD };
}
