import { useEffect } from "react";

const PRESENCE_INTERVAL_MS = 10_000;

function isForeground(): boolean {
  return document.visibilityState === "visible" && document.hasFocus();
}

/**
 * Report only genuine foreground dashboard use to the server's push
 * suppression logic. Session polling continues in a backgrounded browser,
 * but that traffic must not make a phone miss a notification.
 */
export function useDashboardPresence(): void {
  useEffect(() => {
    let interval: ReturnType<typeof setInterval> | null = null;

    const stopHeartbeat = () => {
      if (interval !== null) {
        window.clearInterval(interval);
        interval = null;
      }
    };

    const report = (active: boolean, keepalive = false) => {
      void fetch("/api/presence", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ active }),
        keepalive,
      }).catch(() => {
        // Presence is best effort. A failed heartbeat naturally expires.
      });
    };

    const startHeartbeat = () => {
      if (interval !== null) return;
      interval = window.setInterval(() => {
        if (!isForeground()) {
          stopHeartbeat();
          return;
        }
        report(true, false);
      }, PRESENCE_INTERVAL_MS);
    };

    const update = () => {
      const active = isForeground();
      report(active, !active);
      if (active) {
        startHeartbeat();
      } else {
        stopHeartbeat();
      }
    };
    const clear = () => {
      stopHeartbeat();
      report(false, true);
    };

    update();
    document.addEventListener("visibilitychange", update);
    window.addEventListener("focus", update);
    window.addEventListener("blur", clear);
    window.addEventListener("pageshow", update);
    window.addEventListener("pagehide", clear);

    return () => {
      stopHeartbeat();
      document.removeEventListener("visibilitychange", update);
      window.removeEventListener("focus", update);
      window.removeEventListener("blur", clear);
      window.removeEventListener("pageshow", update);
      window.removeEventListener("pagehide", clear);
      report(false, true);
    };
  }, []);
}
