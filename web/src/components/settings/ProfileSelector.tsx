import { useCallback, useEffect, useRef, useState } from "react";
import { createProfile, deleteProfile, fetchProfiles, renameProfile } from "../../lib/api";
import type { ProfileInfo } from "../../lib/types";
import { validateProfileName } from "../profiles/validateProfileName";

interface Props {
  selectedProfile: string;
  onSelect: (profile: string) => void;
  /** Optional externally-managed profiles list (from SettingsView) so header
   *  and ProfilesSection stay in sync without duplicate fetches. */
  profiles?: ProfileInfo[];
  onProfilesChanged?: () => Promise<void> | void;
}

export function ProfileSelector({ selectedProfile, onSelect, profiles: externalProfiles, onProfilesChanged }: Props) {
  const [ownProfiles, setOwnProfiles] = useState<ProfileInfo[]>([]);
  const [creating, setCreating] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [inputValue, setInputValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const profiles = externalProfiles ?? ownProfiles;
  const managedExternally = externalProfiles !== undefined;

  const load = useCallback(() => {
    if (onProfilesChanged) {
      void onProfilesChanged();
      return;
    }
    fetchProfiles().then((list) => {
      if (mountedRef.current) setOwnProfiles(list);
    });
  }, [onProfilesChanged]);

  const closeInput = () => {
    setCreating(false);
    setRenaming(false);
    setInputValue("");
    setError(null);
  };

  const loadStandalone = useCallback(() => {
    if (managedExternally) return;
    fetchProfiles().then((list) => {
      if (mountedRef.current) setOwnProfiles(list);
    });
  }, [managedExternally]);

  useEffect(() => {
    loadStandalone();
  }, [loadStandalone]);

  const activeProfile = profiles.find((p) => p.is_default);

  // Close panel on outside click
  useEffect(() => {
    if (!creating && !renaming) return;
    const handler = (e: MouseEvent) => {
      if (panelRef.current && !panelRef.current.contains(e.target as Node)) {
        closeInput();
      }
    };
    document.addEventListener("mousedown", handler);
    return () => document.removeEventListener("mousedown", handler);
  }, [creating, renaming]);

  const handleCreate = async () => {
    const trimmed = inputValue.trim();
    const err = validateProfileName(trimmed);
    if (err) {
      setError(err);
      return;
    }
    const ok = await createProfile(trimmed);
    if (!mountedRef.current) return;
    if (ok) {
      closeInput();
      load();
    } else setError("Failed to create profile");
  };

  const handleRename = async () => {
    const trimmed = inputValue.trim();
    if (trimmed === selectedProfile) {
      closeInput();
      return;
    }
    const err = validateProfileName(trimmed);
    if (err) {
      setError(err);
      return;
    }
    const ok = await renameProfile(selectedProfile, trimmed);
    if (!mountedRef.current) return;
    if (ok) {
      onSelect(trimmed);
      closeInput();
      load();
    } else setError("Failed to rename profile");
  };

  const handleDelete = async (name: string) => {
    if (!name) return;
    if (!confirm(`Delete profile "${name}"?`)) return;
    const ok = await deleteProfile(name);
    if (!mountedRef.current) return;
    if (ok) {
      // Fall back to the default profile
      const fallback = activeProfile?.name ?? "default";
      if (selectedProfile === name) onSelect(fallback === name ? "default" : fallback);
      load();
    }
  };

  const startRename = () => {
    if (!selectedProfile) return;
    setRenaming(true);
    setCreating(false);
    setInputValue(selectedProfile);
    setError(null);
  };

  const startCreate = () => {
    setCreating(true);
    setRenaming(false);
    setInputValue("");
    setError(null);
  };

  const submitInput = () => {
    if (creating) handleCreate();
    else if (renaming) handleRename();
  };

  return (
    <div className="relative" ref={panelRef}>
      <div className="flex items-center gap-2 flex-nowrap">
        <label className="text-sm font-medium text-text-secondary shrink-0">Profile</label>
        <select
          value={selectedProfile}
          onChange={(e) => onSelect(e.target.value)}
          className="bg-surface-900 border border-surface-700 rounded-md px-2 py-1 text-sm text-text-primary focus:border-brand-600 focus:outline-none w-32 sm:w-40 shrink"
        >
          {profiles.map((p) => (
            <option key={p.name} value={p.name}>
              {p.name}
            </option>
          ))}
        </select>
        <button
          onClick={startCreate}
          className="text-sm text-brand-500 hover:text-brand-400 cursor-pointer shrink-0 font-medium px-1.5"
          title="Create new profile"
        >
          + New
        </button>
        {!creating && !renaming && (
          <>
            <button
              onClick={startRename}
              disabled={!selectedProfile}
              className="text-xs text-text-dim hover:text-text-primary cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
              title="Rename profile"
            >
              Rename
            </button>
            {selectedProfile !== "" && (!activeProfile || activeProfile.name !== selectedProfile) && (
              <button
                onClick={() => handleDelete(selectedProfile)}
                className="text-xs text-text-dim hover:text-red-400 cursor-pointer"
                title="Delete profile"
              >
                Delete
              </button>
            )}
          </>
        )}
      </div>

      {(creating || renaming) && (
        <div className="absolute right-0 top-full mt-1 z-10 bg-surface-850 border border-surface-700 rounded-lg p-3 shadow-lg min-w-[280px]">
          <div className="flex gap-2">
            <input
              type="text"
              value={inputValue}
              onChange={(e) => {
                setInputValue(e.target.value);
                setError(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") submitInput();
                if (e.key === "Escape") closeInput();
              }}
              placeholder={creating ? "Profile name" : "New name"}
              autoFocus
              className={`flex-1 bg-surface-900 border rounded-md px-2 py-1.5 text-sm text-text-primary focus:outline-none ${error ? "border-red-500" : "border-surface-700 focus:border-brand-600"}`}
            />
            <button
              onClick={submitInput}
              className="px-3 py-1.5 rounded-md bg-brand-600 hover:bg-brand-500 text-xs font-medium text-surface-950 cursor-pointer"
            >
              {creating ? "Create" : "Rename"}
            </button>
          </div>
          {error && <div className="text-xs text-red-400 mt-1">{error}</div>}
        </div>
      )}
    </div>
  );
}
