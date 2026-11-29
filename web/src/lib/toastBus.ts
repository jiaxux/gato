export type ToastKind = "error" | "info";

export interface ToastOptions {
  /** Optional agent tool name (e.g. `"claude"`, `"agy"`, `"codex"`) for rendering
   *  the associated brand icon on session-scoped toasts. */
  tool?: string | null;
  /** Optional safe same-origin icon path (e.g. `"/agent-icons/claude.png"`). */
  icon?: string | null;
}

export interface ToastApi {
  push: (message: string, kind?: ToastKind, options?: ToastOptions) => void;
  error: (message: string, options?: ToastOptions) => void;
  info: (message: string, options?: ToastOptions) => void;
  /** A click-to-open toast: tapping it opens `href` in a new tab. Used for a
   *  worker `ui.open_url`, which cannot `window.open` from an async push without
   *  the popup blocker, so the open waits for the user's click. */
  openLink: (message: string, href: string, options?: ToastOptions) => void;
}

interface ToastBus {
  handler: ToastApi | null;
}

export const toastBus: ToastBus = { handler: null };

export function reportError(message: string, options?: ToastOptions): void {
  if (options) {
    toastBus.handler?.error(message, options);
  } else {
    toastBus.handler?.error(message);
  }
}

export function reportInfo(message: string, options?: ToastOptions): void {
  if (options) {
    toastBus.handler?.info(message, options);
  } else {
    toastBus.handler?.info(message);
  }
}

export function reportOpenLink(message: string, href: string, options?: ToastOptions): void {
  if (options) {
    toastBus.handler?.openLink(message, href, options);
  } else {
    toastBus.handler?.openLink(message, href);
  }
}
