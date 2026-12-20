import { ProfileSelector } from "./ProfileSelector";
import { SettingsSearch } from "./SettingsSearch";
import type { ProfileInfo, SettingsFieldDescriptor } from "../../lib/types";
import type { SettingsSearchHit } from "./settingsSearchIndex";

interface Props {
  onClose: () => void;
  saving: boolean;
  saveError: string | null;
  selectedProfile: string;
  onSelectProfile: (profile: string) => void;
  schema: SettingsFieldDescriptor[];
  schemaLoading: boolean;
  onSearchJump: (hit: SettingsSearchHit) => void;
  /** CityHall client mode hides the profile switcher (profile management is
   *  not exposed to end users). See #7. */
  hideProfileSelector?: boolean;
  /** CityHall client mode also filters terminal-only search hits. */
  cityhall?: boolean;
  /** Shared profile list owned by SettingsView to keep header & Profiles tab in sync. */
  profiles?: ProfileInfo[];
  onProfilesChanged?: () => Promise<void> | void;
}

// Settings header. The search box takes the flexible middle (full-width row on
// mobile); ProfileSelector wraps onto its own row on mobile via `basis-full`
// so the Back affordance and title keep their space; on md+ both sit on a
// single row with the picker aligned right.
export function SettingsHeader({
  onClose,
  saving,
  saveError,
  selectedProfile,
  onSelectProfile,
  schema,
  schemaLoading,
  onSearchJump,
  hideProfileSelector = false,
  cityhall = false,
  profiles,
  onProfilesChanged,
}: Props) {
  return (
    <div
      data-testid="settings-header"
      className="bg-surface-850 border-b border-surface-700 shrink-0 flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2 md:flex-nowrap md:h-12 md:py-0"
    >
      <button
        type="button"
        onClick={onClose}
        className="mobile-tap inline-flex min-h-[44px] md:min-h-0 items-center pr-1.5 md:pr-0 text-brand-500 cursor-pointer text-sm shrink-0 rounded-lg active:bg-surface-800 md:active:bg-transparent"
      >
        &larr; Back
      </button>
      <span className="text-xs font-mono text-text-bright shrink-0">Settings</span>
      {saving && <span className="text-[11px] font-mono text-text-dim shrink-0">Saving...</span>}
      {saveError && (
        <span
          data-testid="settings-header-save-error"
          className="text-[11px] font-mono text-status-error truncate min-w-0"
        >
          {saveError}
        </span>
      )}
      <div className="basis-full md:basis-auto md:flex-1 md:min-w-0 md:max-w-sm md:ml-auto">
        <SettingsSearch schema={schema} loading={schemaLoading} onJump={onSearchJump} cityhall={cityhall} />
      </div>
      {!hideProfileSelector && (
        <div className="basis-full flex justify-center overflow-x-auto md:basis-auto md:overflow-visible md:justify-end shrink-0">
          <ProfileSelector
            selectedProfile={selectedProfile}
            onSelect={onSelectProfile}
            profiles={profiles}
            onProfilesChanged={onProfilesChanged}
          />
        </div>
      )}
    </div>
  );
}
