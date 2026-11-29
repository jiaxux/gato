import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyDesktopFontsToDocument } from "./lib/fonts";
import { getDesktopFontSettings } from "./hooks/useFontSettings";
import { applyThemeToDocument, DEFAULT_THEME } from "./lib/theme";
import "./index.css";

// Hydrate theme & font CSS custom properties synchronously before first paint (zero FOUC)
applyThemeToDocument(DEFAULT_THEME);
applyDesktopFontsToDocument(getDesktopFontSettings());

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
