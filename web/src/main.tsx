// First: install global error capture so anything that throws during
// the imports below gets reported to the server.
import "./logging-init";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
// Imported first so the URL `?token=` capture runs before any fetch or render.
import "./lib/token";
// Migrate legacy `?session=X` URLs before the router mounts.
import "./lib/legacySessionRedirect";
import { BrowserRouter } from "react-router-dom";
import App from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { ToastBusBridge, ToastProvider } from "./components/Toasts";
import { installFetchErrorToasts } from "./lib/fetchInterceptor";
import { applyWebFontsToDocument } from "./lib/fontConfig";
import { getWebSettingsSnapshot } from "./hooks/useWebSettings";
import "./index.css";

// Hydrate user-configured UI and monospace font CSS custom properties before
// first paint so cold loads never flash the fallback font.
applyWebFontsToDocument(getWebSettingsSnapshot());

if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => {
    // Private/restricted browser contexts reject SW registration; ignore so
    // it does not trip window.onunhandledrejection and spam /api/client-log.
  });
}

installFetchErrorToasts();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ErrorBoundary>
      <ToastProvider>
        <ToastBusBridge />
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </ToastProvider>
    </ErrorBoundary>
  </StrictMode>,
);
