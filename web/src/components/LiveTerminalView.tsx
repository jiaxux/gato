import { Suspense, lazy, useCallback, useEffect, useRef, useState } from "react";
import { useFocusTerminalTarget } from "../hooks/useFocusTerminalTarget";
import { useIsCoarsePointer } from "../hooks/useIsCoarsePointer";
import { useIsWideViewport } from "../hooks/useIsWideViewport";
import { useLiveTerminal } from "../hooks/useLiveTerminal";
import { useMobileKeyboard } from "../hooks/useMobileKeyboard";
import { isMobileViewportRootLocked } from "../hooks/useMobileViewportLock";
import { MobileTerminalToolbar } from "./MobileTerminalToolbar";
import { MobileLiveTerminal } from "./MobileLiveTerminal";
import { KeyboardFab } from "./KeyboardFab";
import { TerminalConnectionBanners } from "./TerminalConnectionBanners";

const WebMediaPreviewModal = lazy(() =>
  import("./WebMediaPreviewModal").then((m) => ({ default: m.WebMediaPreviewModal })),
);
import { ensureSession, ensureTerminal, pasteImage } from "../lib/api";
import { armClipboardWrite, writeClipboard } from "../lib/clipboard";
import type { ArmedClipboardWrite } from "../lib/clipboard";
import type { SessionResponse } from "../lib/types";

interface Props {
  session: SessionResponse;
  active?: boolean;
  /** Which tmux surface this view renders. The agent pane is the
   *  default; the paired host/container shells reuse the same chrome
   *  with their own WS route, ensure call, and focus target. */
  surface?: "agent" | "paired-host" | "paired-container";
  /** Paired-terminal instance index for the tabbed terminal groups (#2437).
   *  Ignored for the agent surface; 0 is the primary paired shell. */
  terminalIndex?: number;
}

const SURFACES = {
  agent: { wsPath: "live-ws", focusTarget: "agent" as const, dataTerm: "agent" },
  "paired-host": { wsPath: "terminal/live-ws", focusTarget: "paired" as const, dataTerm: "paired" },
  "paired-container": {
    wsPath: "container-terminal/live-ws",
    focusTarget: "paired" as const,
    dataTerm: "paired",
  },
};

/**
 * Touch-device agent terminal: chrome around the capture-snapshot live
 * pane (MobileLiveTerminal). Deliberately carries NONE of the xterm-era
 * keyboard machinery: there is no PTY to protect from SIGWINCH storms,
 * so the soft keyboard is handled by letting the layout shrink naturally
 * (`100dvh` shrinks with the keyboard on iOS PWA / iOS 26 / Android; the
 * App root pin is dropped for live sessions) plus a visualViewport-based
 * bottom inset for iOS regular Safari, where the layout viewport does
 * not shrink. The pane re-pins itself to the bottom when its container
 * resizes, which is all a bottom-anchored chat-style surface needs.
 */
export function LiveTerminalView({ session, active = true, surface = "agent", terminalIndex = 0 }: Props) {
  const base = SURFACES[surface];
  const { focusTarget, dataTerm } = base;
  // Paired terminals carry their instance index as a query param so the
  // server attaches the right tmux session; the agent surface ignores it.
  const wsPath = surface === "agent" ? base.wsPath : `${base.wsPath}?index=${terminalIndex}`;
  // Touch-only chrome (the soft-keyboard toolbar and its toggle FAB) is
  // pointless with a physical keyboard, so it stays off fine-pointer devices
  // now that this view also renders on desktop.
  const coarse = useIsCoarsePointer();
  // Narrow (<768px) viewports default to non-resizing observer mode so opening
  // a session on a phone never squishes an active desktop/TUI PTY. Users can
  // opt into "Fit to screen" (or back to Observe) on demand.
  const isWide = useIsWideViewport();
  const [fitToScreen, setFitToScreen] = useState<boolean | null>(null);
  const [ensureState, setEnsureState] = useState<"pending" | "ready" | "error">("pending");
  const [ensureError, setEnsureError] = useState<string | null>(null);
  const [previewMediaPath, setPreviewMediaPath] = useState<string | null>(null);
  const clipboardArmRef = useRef<ArmedClipboardWrite | null>(null);
  const receiveAgentClipboard = useCallback((text: string) => {
    const armed = clipboardArmRef.current;
    clipboardArmRef.current = null;
    if (!armed?.resolve(text)) void writeClipboard(text);
  }, []);
  const armAgentClipboard = useCallback(() => {
    clipboardArmRef.current?.cancel();
    clipboardArmRef.current = armClipboardWrite();
  }, []);
  useEffect(
    () => () => {
      clipboardArmRef.current?.cancel();
      clipboardArmRef.current = null;
    },
    [],
  );
  const ensureKey = `${session.id}:${surface}:${terminalIndex}`;
  const [trackedEnsureKey, setTrackedEnsureKey] = useState(ensureKey);
  if (ensureKey !== trackedEnsureKey) {
    setTrackedEnsureKey(ensureKey);
    setEnsureState("pending");
    setEnsureError(null);
    setPreviewMediaPath(null);
    setFitToScreen(null);
  }
  const effectiveObserve = !(fitToScreen ?? isWide);
  const live = useLiveTerminal(ensureState === "ready" ? session.id : null, wsPath, receiveAgentClipboard, {
    observe: effectiveObserve,
  });
  // The viewport hook supplies the iOS-regular-Safari bottom inset and
  // the occlusion-based keyboardOpen used to gate the pane's sizing
  // latch (occlusion is what shrinks the container, whichever element is
  // focused). The CHROME's open/closed state still comes from input
  // focus below, which is exact where occlusion heuristics misread.
  const { keyboardHeight, keyboardOpen } = useMobileKeyboard();
  const [inputFocused, setInputFocused] = useState(false);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const [ctrlActive, setCtrlActive] = useState(false);
  const ctrlActiveRef = useRef(false);
  const clearCtrl = useCallback(() => setCtrlActive(false), []);
  useEffect(() => {
    ctrlActiveRef.current = ctrlActive;
  }, [ctrlActive]);

  const [ensureAttempt, setEnsureAttempt] = useState(0);
  const lastEnsuredKeyRef = useRef<string | null>(null);

  const uploadPastedImage = useCallback((file: File) => pasteImage(session.id, file), [session.id]);

  // Drain a pending focus latch once ready and handle Cmd+` focus events,
  // gated on `active` so hidden persistent panes never steal focus or consume
  // the latch.
  useFocusTerminalTarget(focusTarget, inputRef, active, ensureState === "ready");

  useEffect(() => {
    if (lastEnsuredKeyRef.current === ensureKey) {
      return;
    }
    const controller = new AbortController();
    const ensure =
      surface === "agent"
        ? ensureSession(session.id, controller.signal)
        : ensureTerminal(session.id, terminalIndex, surface === "paired-container").then((ok) => ({
            ok,
            message: null as string | null,
          }));
    ensure.then((res) => {
      if (controller.signal.aborted) return;
      if (res.ok) {
        lastEnsuredKeyRef.current = ensureKey;
        setEnsureState("ready");
      } else {
        setEnsureState("error");
        setEnsureError(res.message ?? "Could not start session.");
      }
    });
    return () => controller.abort();
  }, [ensureKey, ensureAttempt, session.id, surface, terminalIndex]);

  const retryEnsure = useCallback(() => {
    if (ensureState === "pending") return;
    setEnsureError(null);
    setEnsureState("pending");
    setEnsureAttempt((n) => n + 1);
  }, [ensureState]);

  // Focus/blur MUST be first in the handler so iOS keeps the user-gesture
  // chain and actually shows the keyboard.
  const toggleKeyboard = useCallback(() => {
    const ta = inputRef.current;
    if (!ta) return;
    if (inputFocused) ta.blur();
    else ta.focus();
  }, [inputFocused]);

  if (ensureState === "pending") {
    return (
      <div className="flex-1 flex items-center justify-center bg-surface-950 text-text-dim">
        <span className="text-xs">Starting session...</span>
      </div>
    );
  }

  if (ensureState === "error") {
    return (
      <div className="flex-1 flex flex-col items-center justify-center bg-surface-950 gap-2 px-4 text-center">
        <span className="text-xs text-status-error max-w-md break-words">
          {ensureError ?? "Could not start session."}
        </span>
        <button onClick={retryEnsure} className="text-xs text-brand-500 hover:text-brand-400 cursor-pointer underline">
          Retry
        </button>
      </div>
    );
  }

  // Keyboard-open lift only (skipped when `#root` already tracks visualViewport
  // via useMobileViewportLock so the pane never double-shrinks).
  const effectiveKeyboardHeight = isMobileViewportRootLocked() ? 0 : keyboardHeight;
  const rootStyle = effectiveKeyboardHeight > 0 ? { paddingBottom: effectiveKeyboardHeight } : undefined;

  return (
    <div
      className="flex-1 flex flex-col overflow-hidden relative"
      style={rootStyle}
      data-term={dataTerm}
      data-pane-focused={inputFocused || undefined}
    >
      {/* Frame the pane like the TUI does: a faint always-on border marks the
          box edges and brightens to the teal `terminal-active` color when this
          pane is selected (its input has focus), so on a multi-pane desktop it
          is obvious which box keystrokes go to. This is a pointer-events-none
          overlay (not a ring on the container) because the terminal scroller is
          an `absolute inset-0` element with an opaque background that would
          paint over an inset ring on any ancestor. */}
      <div
        aria-hidden="true"
        className={`pointer-events-none absolute inset-0 z-10 ring-inset transition-shadow ${
          coarse ? "" : inputFocused ? "ring-2 ring-terminal-active" : "ring-1 ring-surface-700/40"
        }`}
      />

      <TerminalConnectionBanners
        connected={live.state.connected}
        reconnecting={live.state.reconnecting}
        retryCount={live.state.retryCount}
        retryCountdown={live.state.retryCountdown}
        maxRetries={live.maxRetries}
        onRetry={live.manualReconnect}
      />

      {live.state.connected && (!isWide || effectiveObserve) && (
        <div className="absolute top-2 right-[max(0.5rem,env(safe-area-inset-right))] z-20">
          <button
            type="button"
            data-live-fit-toggle
            data-observing={effectiveObserve ? "true" : "false"}
            aria-pressed={!effectiveObserve}
            title={
              effectiveObserve
                ? live.state.frame?.cols
                  ? `Observing (${live.state.frame.cols} cols) without resizing desktop PTY. Tap to fit to screen.`
                  : "Observing without resizing desktop PTY. Tap to fit to screen."
                : "Resizing session to fit this screen. Tap to switch back to non-resizing Observe mode."
            }
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => setFitToScreen(effectiveObserve)}
            className={`flex items-center gap-1.5 text-[11px] font-medium rounded-full px-2.5 py-1 border shadow-md cursor-pointer select-none touch-manipulation transition-colors ${
              effectiveObserve
                ? "bg-surface-900/85 hover:bg-surface-800/95 border-surface-700/60 text-text-secondary"
                : "bg-brand-600/90 hover:bg-brand-500/95 border-brand-400/50 text-white"
            }`}
          >
            <span
              aria-hidden="true"
              className={`w-1.5 h-1.5 rounded-full ${effectiveObserve ? "bg-emerald-400" : "bg-white"}`}
            />
            {effectiveObserve ? "Observe" : "Fit to screen"}
          </button>
        </div>
      )}

      {live.state.connected &&
        live.state.ownerKnown &&
        !live.state.isOwner &&
        !effectiveObserve &&
        !live.state.observing && (
          <div className="absolute left-0 right-0 top-11 md:top-3 flex justify-center z-20 px-3">
            <button
              type="button"
              onClick={live.claim}
              data-live-takeover
              className="flex items-center gap-1.5 text-xs font-semibold text-white bg-brand-600 hover:bg-brand-500 active:bg-brand-700 border border-brand-400/50 rounded-full px-4 py-2 shadow-lg cursor-pointer animate-fade-in"
            >
              <svg
                width="13"
                height="13"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2.5"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M9 18l6-6-6-6" />
              </svg>
              Live on another device. Take over
            </button>
          </div>
        )}

      <div className="flex-1 overflow-hidden bg-[var(--term-bg)] relative">
        <MobileLiveTerminal
          frame={live.state.frame}
          armAgentClipboard={armAgentClipboard}
          connected={live.state.connected}
          active={active}
          reading={live.state.reading}
          sendResize={live.sendResize}
          setWindow={live.setWindow}
          setCadence={live.setCadence}
          enterReading={live.enterReading}
          returnToLive={live.returnToLive}
          sendData={live.sendData}
          uploadPastedImage={uploadPastedImage}
          forwardWheel={live.forwardWheel}
          forwardButton={live.forwardButton}
          ctrlActiveRef={ctrlActiveRef}
          clearCtrl={clearCtrl}
          inputRef={inputRef}
          onInputFocusChange={setInputFocused}
          bottomAlign={surface === "agent"}
          keyboardOpen={keyboardOpen}
          onOpenMedia={setPreviewMediaPath}
        />
        {coarse && live.state.connected && <KeyboardFab keyboardOpen={inputFocused} onToggle={toggleKeyboard} />}
      </div>

      {previewMediaPath && (
        <Suspense fallback={null}>
          <WebMediaPreviewModal
            sessionId={session.id}
            mediaPath={previewMediaPath}
            onClose={() => setPreviewMediaPath(null)}
          />
        </Suspense>
      )}

      {coarse && live.state.connected && (
        <MobileTerminalToolbar
          sendData={live.sendData}
          inputElRef={inputRef}
          keyboardOpen={inputFocused}
          ctrlActive={ctrlActive}
          onCtrlToggle={() => setCtrlActive((v) => !v)}
        />
      )}
    </div>
  );
}
