import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyDesktopFontsToDocument } from "./lib/fonts";
import { getDesktopFontSettings } from "./hooks/useFontSettings";
import {
  applyPlatformToDocument,
  applyThemeToDocument,
  DEFAULT_THEME,
  detectInitialPlatform,
} from "./lib/theme";
import "./index.css";

// Hydrate platform, theme & font CSS custom properties synchronously before first paint (zero FOUC)
applyPlatformToDocument(detectInitialPlatform());
applyThemeToDocument(DEFAULT_THEME);
applyDesktopFontsToDocument(getDesktopFontSettings());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
