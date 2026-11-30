import { useEffect, useMemo, useState } from "react";
import { fetchProfiles, fetchSettings, getSettingsSchema, updateProfileSettings, updateSettings } from "../lib/api";
import { reportError, reportInfo } from "../lib/toastBus";
import type { CommandAction } from "../components/command-palette/types";
import { SECTION_TO_TAB } from "../components/settings/settingsSearchIndex";
import type { SettingsFieldDescriptor } from "../lib/types";

interface Args {
  /** Palette open state. Schema + values are (re)fetched on the rising edge so
   *  toggle subtitles reflect the latest saved state without a global cache. */
  open: boolean;
  /** Read-only servers 403 every write, so every entry becomes a jump. */
  readOnly: boolean;
  /** Jump to a settings tab (e.g. `/settings/sandbox`). */
  onOpenSettingsTab: (tab: string) => void;
}

/**
 * Per-setting command-palette entries (#2108) built from the settings schema
 * (single source of truth, #1692).
 *
 * Writable `toggle` fields flip inline (pessimistic PATCH + toast); every other
 * widget, plus elevation-gated toggles and everything in read-only mode, jumps
 * to its settings tab. `local_only` fields and sections without a web tab
 * (including `plugin:*` sections) are omitted so every entry targets a real
 * tab and write route.
 *
 * Inline writes target the default profile for `profile_overridable` fields and
 * global `PATCH /api/settings` for global-only fields. The write scope is named
 * in the subtitle and toast rather than left implicit.
 */
export function useSettingsCommands({ open, readOnly, onOpenSettingsTab }: Args): CommandAction[] {
  const [schema, setSchema] = useState<SettingsFieldDescriptor[]>([]);
  const [values, setValues] = useState<Record<string, unknown>>({});
  const [defaultProfile, setDefaultProfile] = useState("default");

  // The palette stays mounted, so it must (re)fetch each time it becomes
  // visible: this keeps toggle subtitles fresh and, on a login-required
  // server, picks up data that was 401-empty before sign-in.
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    void (async () => {
      const [s, profiles] = await Promise.all([getSettingsSchema(), fetchProfiles()]);
      if (cancelled) return;
      if (s) setSchema(s);
      const profile = profiles.find((p) => p.is_default)?.name ?? "default";
      setDefaultProfile(profile);
      const settings = await fetchSettings(profile);
      if (cancelled) return;
      if (settings) setValues(settings as Record<string, unknown>);
    })();
    return () => {
      cancelled = true;
    };
  }, [open]);

  return useMemo(() => {
    const actions: CommandAction[] = [];
    for (const f of schema) {
      if (f.web_write.policy === "local_only") continue;
      if (f.section.startsWith("plugin:")) continue;
      const tab = SECTION_TO_TAB[f.section];
      if (!tab) continue;

      const sectionValues = (values[f.section] ?? {}) as Record<string, unknown>;
      const current = sectionValues[f.field];
      const keywords = [f.section, f.field, f.category, f.label, f.widget.kind, "setting", "config"];
      const id = `setting:${f.section}.${f.field}`;

      const inlineToggle = f.widget.kind === "toggle" && f.web_write.policy === "allow" && !readOnly;

      if (inlineToggle) {
        const isOn = current === true;
        const scope = f.profile_overridable ? defaultProfile : "Global";
        actions.push({
          id,
          title: f.label,
          subtitle: `${isOn ? "On" : "Off"} · ${scope}`,
          group: "Settings",
          keywords,
          perform: () => {
            const next = !isOn;
            void (async () => {
              const payload = { [f.section]: { [f.field]: next } };
              const ok = f.profile_overridable
                ? await updateProfileSettings(defaultProfile, payload)
                : await updateSettings(payload);
              if (!ok) {
                reportError(`Failed to update ${f.label}`);
                return;
              }
              const where = f.profile_overridable ? ` (profile ${defaultProfile})` : "";
              reportInfo(`${f.label} ${next ? "enabled" : "disabled"}${where}`);
              setValues((prev) => ({
                ...prev,
                [f.section]: {
                  ...((prev[f.section] ?? {}) as Record<string, unknown>),
                  [f.field]: next,
                },
              }));
            })();
          },
        });
        continue;
      }

      actions.push({
        id,
        title: f.label,
        subtitle: `Opens settings · ${f.category}`,
        group: "Settings",
        keywords,
        perform: () => onOpenSettingsTab(tab),
      });
    }
    return actions;
  }, [schema, values, defaultProfile, readOnly, onOpenSettingsTab]);
}

/** Client-side typography & terminal font command-palette entries that jump
 *  directly to their settings tabs without waiting on the Rust settings schema. */
export function buildClientFontSettingsCommands(onOpenSettingsTab: (tab: string) => void): CommandAction[] {
  return [
    {
      id: "setting:client.ui_font_family",
      title: "UI font family",
      subtitle: "Opens settings · Theme · Typography",
      group: "Settings",
      keywords: ["font", "typography", "typeface", "ui", "sans", "inter", "geist", "sf pro", "theme", "setting"],
      perform: () => onOpenSettingsTab("theme"),
    },
    {
      id: "setting:client.terminal_font_family",
      title: "Terminal font family",
      subtitle: "Opens settings · Terminal · Fonts",
      group: "Settings",
      keywords: [
        "font",
        "typography",
        "terminal",
        "monospace",
        "nerd",
        "jetbrains",
        "fira",
        "sf mono",
        "menlo",
        "cascadia",
        "hack",
        "maple",
        "setting",
      ],
      perform: () => onOpenSettingsTab("terminal"),
    },
    {
      id: "setting:client.terminal_font_size",
      title: "Terminal font size & line height",
      subtitle: "Opens settings · Terminal · Fonts",
      group: "Settings",
      keywords: ["font", "size", "line height", "spacing", "zoom", "terminal", "typography", "setting"],
      perform: () => onOpenSettingsTab("terminal"),
    },
  ];
}
