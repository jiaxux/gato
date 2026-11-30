import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { toastBus, type ToastApi, type ToastKind, type ToastOptions } from "../lib/toastBus";
import { requestOpenSession } from "../lib/sessionRoute";
import { isExternalHttpUrl, openExternal } from "../lib/pluginCommands";
import { getAgentDisplayName, resolveSafeAgentIconUrl } from "../lib/agentIcons";

interface Toast {
  id: number;
  kind: ToastKind;
  message: string;
  sessionId?: string;
  href?: string;
  tool?: string | null;
  icon?: string | null;
}

const ToastContext = createContext<ToastApi | null>(null);

const TOAST_LIFETIME_MS = 6000;

export function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const nextId = useRef(1);
  const timersRef = useRef<Map<number, ReturnType<typeof setTimeout>>>(new Map());

  const dismiss = useCallback((id: number) => {
    const timer = timersRef.current.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      timersRef.current.delete(id);
    }
    setToasts((t) => t.filter((toast) => toast.id !== id));
  }, []);

  useEffect(() => {
    const timers = timersRef.current;
    return () => {
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
    };
  }, []);

  const enqueueToast = useCallback(
    (toast: Omit<Toast, "id">) => {
      const id = nextId.current++;
      setToasts((t) => [...t, { id, ...toast }]);
      const timer = setTimeout(() => {
        timersRef.current.delete(id);
        dismiss(id);
      }, TOAST_LIFETIME_MS);
      timersRef.current.set(id, timer);
    },
    [dismiss],
  );

  const push = useCallback(
    (message: string, kind: ToastKind = "info", options?: ToastOptions) => {
      enqueueToast({ kind, message, tool: options?.tool, icon: options?.icon });
    },
    [enqueueToast],
  );

  // Pushes a toast with an associated session so tapping it jumps to
  // that session. Kept internal to this module since only the SW push
  // handler uses it.
  const pushWithSession = useCallback(
    (message: string, sessionId: string, options?: ToastOptions) => {
      enqueueToast({ kind: "info", message, sessionId, tool: options?.tool, icon: options?.icon });
    },
    [enqueueToast],
  );

  // A click-to-open toast (worker `ui.open_url`): a browser blocks `window.open`
  // from an async push, so opening waits for the tap.
  const pushWithHref = useCallback(
    (message: string, href: string, options?: ToastOptions) => {
      enqueueToast({ kind: "info", message, href, tool: options?.tool, icon: options?.icon });
    },
    [enqueueToast],
  );

  const api = useMemo<ToastApi>(
    () => ({
      push,
      error: (m: string, options?: ToastOptions) => push(m, "error", options),
      info: (m: string, options?: ToastOptions) => push(m, "info", options),
      openLink: pushWithHref,
    }),
    [push, pushWithHref],
  );

  // Service worker forwards incoming push payloads here when the PWA
  // is already visible and focused, so we show the notification as an
  // in-app toast instead of an OS lock-screen buzz. Matches the
  // "don't bug me if I'm already looking at the app" requirement.
  useEffect(() => {
    if (typeof navigator === "undefined" || !navigator.serviceWorker) return;
    const handler = (event: MessageEvent) => {
      const data = event.data as {
        type?: string;
        payload?: {
          title?: string;
          body?: string;
          session_id?: string;
          tool?: string;
          icon?: string;
        };
      } | null;
      if (!data || data.type !== "aoe-push" || !data.payload) return;
      const title = data.payload.title ?? "Gato";
      const body = data.payload.body ?? "";
      const message = body ? `${title}: ${body}` : title;
      const sessionId = data.payload.session_id;
      const options: ToastOptions = {
        tool: data.payload.tool,
        icon: data.payload.icon,
      };
      if (sessionId) {
        pushWithSession(message, sessionId, options);
      } else {
        push(message, "info", options);
      }
    };
    navigator.serviceWorker.addEventListener("message", handler);
    return () => {
      navigator.serviceWorker.removeEventListener("message", handler);
    };
  }, [push, pushWithSession]);

  return (
    <ToastContext.Provider value={api}>
      {children}
      <div className="fixed bottom-4 right-4 z-[80] flex flex-col gap-2 max-w-[92vw] sm:max-w-sm">
        {toasts.map((t) => {
          const clickable = !!t.sessionId || !!t.href;
          const brandIconUrl = resolveSafeAgentIconUrl(t.icon, t.tool);
          const brandLabel = getAgentDisplayName(t.tool) ?? "";
          const onToastClick = () => {
            if (t.href) {
              // Defensive re-check: the server already rejects non-http(s)
              // notification hrefs, but never hand an unvalidated scheme to
              // window.open in case a future push path skips that gate.
              if (isExternalHttpUrl(t.href)) openExternal(t.href);
            } else if (t.sessionId) {
              requestOpenSession(t.sessionId);
            } else {
              return;
            }
            dismiss(t.id);
          };
          return (
            <div
              key={t.id}
              role={t.kind === "error" ? "alert" : "status"}
              onClick={clickable ? onToastClick : undefined}
              className={`flex items-start gap-2 px-3 py-2 rounded-md border shadow-lg animate-slide-up text-sm ${
                t.kind === "error"
                  ? "bg-status-error/10 border-status-error/40 text-status-error"
                  : "bg-surface-800 border-surface-700 text-text-primary"
              } ${clickable ? "cursor-pointer hover:bg-surface-700 transition-colors" : ""}`}
            >
              {brandIconUrl && (
                <img
                  src={brandIconUrl}
                  alt={brandLabel}
                  width={18}
                  height={18}
                  data-testid="toast-brand-icon"
                  className="w-[18px] h-[18px] rounded-[4px] object-contain shrink-0 mt-0.5"
                />
              )}
              <span className="flex-1 break-words">{t.message}</span>
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  dismiss(t.id);
                }}
                className="text-text-dim hover:text-text-secondary cursor-pointer"
                aria-label="Dismiss"
              >
                &times;
              </button>
            </div>
          );
        })}
      </div>
    </ToastContext.Provider>
  );
}

/**
 * Hook that wires the React ToastProvider into the module-level toastBus so
 * non-React callers (like the fetch interceptor) can surface errors as toasts.
 * Keep this component-local: it is only safe to call inside ToastProvider.
 */
export function ToastBusBridge() {
  const ctx = useContext(ToastContext);
  useEffect(() => {
    if (!ctx) return;
    toastBus.handler = ctx;
    return () => {
      if (toastBus.handler === ctx) toastBus.handler = null;
    };
  }, [ctx]);
  return null;
}
