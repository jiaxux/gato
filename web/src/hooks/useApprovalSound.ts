// Browser-side approval sound for the structured view.
//
// When the structured view transitions from "no pending approvals" to "at least
// one pending approval", play the configured sound (from `[sound]` in
// the daemon's config) in the browser. The host-side sound module only
// fires on session-status transitions and runs on the server host, so
// it is the wrong side of the wire when the dashboard is on a separate
// machine. See #1038.
//
// Trade-offs:
//   - Autoplay policies: the first play() may reject if the user has
//     not interacted with the dashboard yet. We swallow the rejection;
//     the OS push notification and in-app toast still surface the
//     approval, so the missing sound is graceful, not fatal.
//   - Auth: the fetch interceptor injects `Authorization: Bearer` on
//     every fetch (web/src/lib/fetchInterceptor.ts), and `<audio src>`
//     does not run through that interceptor, so the bytes are fetched
//     and handed to Audio via `URL.createObjectURL`.

import { useEffect, useState } from "react";
import { fetchSettings, fetchSounds, fetchSoundBlob, registerLogoutCleanup } from "../lib/api";

interface SoundSettings {
  enabled?: boolean;
  volume?: number;
  mode?: "random" | { specific: string };
  on_approval?: string | null;
}

let cachedSettings: SoundSettings | null = null;
let cachedSettingsAt = 0;
let settingsInflight: Promise<SoundSettings | null> | null = null;
const SETTINGS_TTL_MS = 30_000;

/** Tiny LRU of sound name -> blob URL. Random mode can rotate through a
 *  handful of sounds; keeping a few avoids refetching on every chime while
 *  bounding the number of live object URLs. */
const SOUND_CACHE_CAP = 4;
const soundUrls = new Map<string, string>();
/** In-flight blob fetches keyed by sound name, so two chimes racing on a
 *  cold cache share one network request and one object URL. */
const soundInflight = new Map<string, Promise<string | null>>();
/** Active playback count per object URL. A URL evicted (or cleared on
 *  logout) while still playing is revoked only once playback finishes. */
const playingUrls = new Map<string, number>();
const deferredRevokes = new Set<string>();
/** Bumped by `clearApprovalSoundCache`; fetches that started under an older
 *  generation must not repopulate the cache after a logout. */
let cacheGeneration = 0;

/** Grace window after mount during which 0->>=1 transitions are
 *  swallowed. The structured view WS replays every stored event for the
 *  session on connect, so a fresh page load on a session with pending
 *  approvals would otherwise ring the chime even though nothing new
 *  happened. The OS push only fires on the live broadcast edge in the
 *  supervisor (no replay path), so the two channels stay consistent.
 *
 *  Reconnects do not unmount `StructuredView`, so this gate only swallows
 *  the initial-load case; new approvals that arrive while the socket
 *  is offline still chime after the reducer applies them on reconnect. */
const REPLAY_QUIET_MS = 1500;

function revokeUrl(url: string): void {
  try {
    URL.revokeObjectURL(url);
  } catch {
    // ignore: environments without object-URL support
  }
}

/** Revoke now, or defer until playback of `url` ends. */
function releaseUrl(url: string): void {
  if ((playingUrls.get(url) ?? 0) > 0) {
    deferredRevokes.add(url);
  } else {
    revokeUrl(url);
  }
}

function markPlaybackStart(url: string): void {
  playingUrls.set(url, (playingUrls.get(url) ?? 0) + 1);
}

function markPlaybackEnd(url: string): void {
  const n = (playingUrls.get(url) ?? 0) - 1;
  if (n > 0) {
    playingUrls.set(url, n);
    return;
  }
  playingUrls.delete(url);
  if (deferredRevokes.delete(url)) revokeUrl(url);
}

/** Drop the module-level caches. Called by the logout flow so the next
 *  authenticated user sees their own settings and doesn't replay the
 *  previous user's blob URL. URLs still playing are revoked once their
 *  playback ends. */
export function clearApprovalSoundCache(): void {
  cacheGeneration++;
  cachedSettings = null;
  cachedSettingsAt = 0;
  settingsInflight = null;
  soundInflight.clear();
  for (const url of soundUrls.values()) releaseUrl(url);
  soundUrls.clear();
}

// Logout clears the caches without `lib/api.ts` importing this hook. Guarded
// so partial `lib/api` mocks in tests (no `registerLogoutCleanup`) still load.
try {
  registerLogoutCleanup(clearApprovalSoundCache);
} catch {
  // ignore
}

async function loadSettings(): Promise<SoundSettings | null> {
  const now = Date.now();
  if (cachedSettings && now - cachedSettingsAt < SETTINGS_TTL_MS) {
    return cachedSettings;
  }
  if (settingsInflight) return settingsInflight;
  const gen = cacheGeneration;
  const p = (async () => {
    const data = await fetchSettings();
    const sound = (data?.sound as SoundSettings | undefined) ?? null;
    if (gen === cacheGeneration) {
      cachedSettings = sound;
      cachedSettingsAt = Date.now();
    }
    return sound;
  })();
  settingsInflight = p;
  const settle = () => {
    if (settingsInflight === p) settingsInflight = null;
  };
  p.then(settle, settle);
  return p;
}

async function resolveSoundName(sound: SoundSettings): Promise<string | null> {
  const override = sound.on_approval?.trim();
  if (override) return override;
  if (typeof sound.mode === "object" && sound.mode !== null) {
    const specific = sound.mode.specific?.trim();
    if (specific) return specific;
  }
  if (sound.mode === "random") {
    const list = await fetchSounds();
    if (list.length > 0) {
      return list[Math.floor(Math.random() * list.length)] ?? null;
    }
  }
  return null;
}

function cacheSoundUrl(name: string, url: string): void {
  const prev = soundUrls.get(name);
  if (prev !== undefined) {
    soundUrls.delete(name);
    if (prev !== url) releaseUrl(prev);
  }
  soundUrls.set(name, url);
  while (soundUrls.size > SOUND_CACHE_CAP) {
    const oldest = soundUrls.keys().next();
    if (oldest.done) break;
    const oldUrl = soundUrls.get(oldest.value);
    soundUrls.delete(oldest.value);
    if (oldUrl !== undefined) releaseUrl(oldUrl);
  }
}

async function ensureSoundUrl(name: string): Promise<string | null> {
  const cached = soundUrls.get(name);
  if (cached !== undefined) {
    // Refresh LRU position.
    soundUrls.delete(name);
    soundUrls.set(name, cached);
    return cached;
  }
  const inflight = soundInflight.get(name);
  if (inflight) return inflight;
  const gen = cacheGeneration;
  const p = (async () => {
    const blob = await fetchSoundBlob(name);
    if (!blob) return null;
    const url = URL.createObjectURL(blob);
    if (gen === cacheGeneration) cacheSoundUrl(name, url);
    else deferredRevokes.add(url); // revoked after this one-off playback
    return url;
  })();
  soundInflight.set(name, p);
  const settle = () => {
    if (soundInflight.get(name) === p) soundInflight.delete(name);
  };
  p.then(settle, settle);
  return p;
}

async function playApprovalSound(): Promise<void> {
  // The whole body is best-effort: a settings/list/blob fetch failure, a
  // missing Audio constructor, or an autoplay rejection must never surface
  // as an unhandled rejection. The push and in-app toast still cover the
  // user-visible signal; the missing chime is not worth a retry storm.
  try {
    const sound = await loadSettings();
    if (!sound || !sound.enabled) return;
    const name = await resolveSoundName(sound);
    if (!name) return;
    const url = await ensureSoundUrl(name);
    if (!url) return;
    const audio = new Audio(url);
    const volume = typeof sound.volume === "number" ? sound.volume : 1.0;
    // The host-side scale is 0.1-1.5 with 1.0 = normal; HTMLAudioElement
    // tops out at 1.0, so clamp directly rather than rescaling 1.5 down
    // to a 0.667 audible "normal".
    audio.volume = Math.max(0, Math.min(1, volume));
    // Track playback so an eviction/logout mid-chime doesn't revoke the
    // URL out from under the element.
    let ended = false;
    const finish = () => {
      if (ended) return;
      ended = true;
      markPlaybackEnd(url);
    };
    const trackable = typeof audio.addEventListener === "function";
    if (trackable) {
      markPlaybackStart(url);
      audio.addEventListener("ended", finish, { once: true });
      audio.addEventListener("error", finish, { once: true });
    }
    try {
      await audio.play();
    } catch {
      // Autoplay policy or backgrounded tab.
      if (trackable) finish();
    }
  } catch {
    // ignore: see above
  }
}

/** Watch `pendingCount` for a 0 -> >=1 edge and play the configured
 *  approval sound. Pure passive: the hook does not mount any UI and
 *  has no return value. */
export function useApprovalSound(pendingCount: number): void {
  const [trackedPendingCount, setTrackedPendingCount] = useState(pendingCount);
  const [quietPeriodDone, setQuietPeriodDone] = useState(false);
  // Bumped on a committed 0 -> >=1 edge; the effect below plays the chime.
  // Keeping playback in an effect (not the render-time block) keeps the hook
  // pure and avoids duplicate/late chimes under re-render or replay.
  const [playbackToken, setPlaybackToken] = useState(0);

  useEffect(() => {
    const timer = setTimeout(() => {
      setQuietPeriodDone(true);
    }, REPLAY_QUIET_MS);
    return () => clearTimeout(timer);
  }, []);

  useEffect(() => {
    if (playbackToken === 0) return;
    const timer = setTimeout(() => void playApprovalSound(), 0);
    return () => clearTimeout(timer);
  }, [playbackToken]);

  if (pendingCount !== trackedPendingCount) {
    if (trackedPendingCount === 0 && pendingCount !== 0 && quietPeriodDone) {
      setPlaybackToken((t) => t + 1);
    }
    setTrackedPendingCount(pendingCount);
  }
}
