import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyThemeToDocument, DEFAULT_THEME } from "./lib/theme";
import "./index.css";

// Hydrate theme CSS custom properties synchronously before first paint
applyThemeToDocument(DEFAULT_THEME);

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
