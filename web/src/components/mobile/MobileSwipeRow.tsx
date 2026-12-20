import { memo, useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";

export type SwipeRowActionTone = "default" | "brand" | "success" | "warning" | "danger";

export interface SwipeRowAction {
  id: string;
  label: string;
  icon?: ReactNode;
  tone?: SwipeRowActionTone;
  onAction: () => void;
  testId?: string;
  ariaLabel?: string;
}

export interface MobileSwipeRowProps {
  actions: SwipeRowAction[];
  disabled?: boolean;
  children: ReactNode;
  className?: string;
  /** Corner radius matching the wrapped row card so revealed actions clip cleanly. */
  roundedClass?: string;
  testId?: string;
}

/** Module-level bus so opening one swipe row automatically closes any other open row. */
const openRowListeners = new Set<(openedId: string) => void>();

function notifyRowOpened(openedId: string): void {
  for (const listener of openRowListeners) {
    listener(openedId);
  }
}

const SNAP_TRANSITION = "transform 200ms cubic-bezier(0.22, 1, 0.36, 1)";

const TONE_CLASS: Record<SwipeRowActionTone, string> = {
  default: "bg-surface-700 text-text-primary active:bg-surface-600",
  brand: "bg-brand-600 text-text-on-brand active:bg-brand-500",
  success: "bg-status-running text-surface-950 active:opacity-90",
  warning: "bg-status-waiting text-surface-950 active:opacity-90",
  danger: "bg-status-error text-white active:opacity-90",
};

/**
 * 1:1 finger-tracked iOS-style swipe-left reveal row for one-handed mobile triage.
 *
 * Performance & gesture arbitration:
 * - Mutates `contentRef.current.style.transform` directly during `touchmove`
 *   for zero React re-renders during 60–120Hz drags; React state updates only
 *   when drag starts or snaps open/closed.
 * - Ignores rightward drags while closed so left-to-right `MobileSwipeDrawer`
 *   navigation works without interference.
 * - Cancels cleanly on vertical scrolls.
 * - Marks `data-no-swipe-drawer="true"` only while actively dragging left or open,
 *   so swiping right on an open row closes the row instead of pulling out the drawer.
 */
export const MobileSwipeRow = memo(function MobileSwipeRow({
  actions,
  disabled = false,
  children,
  className = "",
  roundedClass = "rounded-xl",
  testId,
}: MobileSwipeRowProps) {
  const rowId = useId();
  const containerRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [dragging, setDragging] = useState(false);

  const openRef = useRef(false);
  const offsetRef = useRef(0);
  const suppressClickRef = useRef(false);
  const suppressTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const dragRef = useRef<{
    startX: number;
    startY: number;
    lastX: number;
    startTime: number;
    baseOffset: number;
    intent: "idle" | "pending" | "horizontal" | "vertical";
  }>({
    startX: 0,
    startY: 0,
    lastX: 0,
    startTime: 0,
    baseOffset: 0,
    intent: "idle",
  });

  const active = !disabled && actions.length > 0;
  const buttonWidth = actions.length >= 4 ? 58 : actions.length === 3 ? 64 : 72;
  const trayWidth = actions.length * buttonWidth;

  const applyTransform = useCallback((px: number, animate: boolean) => {
    offsetRef.current = px;
    const el = contentRef.current;
    if (!el) return;
    el.style.transition = animate ? SNAP_TRANSITION : "none";
    el.style.transform = px === 0 ? "" : `translate3d(${px}px, 0, 0)`;
    el.style.willChange = animate ? "" : "transform";
  }, []);

  const setSnapState = useCallback(
    (nextOpen: boolean) => {
      openRef.current = nextOpen;
      applyTransform(nextOpen ? -trayWidth : 0, true);
      setOpen(nextOpen);
      setDragging(false);
      if (nextOpen) {
        notifyRowOpened(rowId);
      }
    },
    [applyTransform, rowId, trayWidth],
  );

  // Close when another row opens or if disabled/actions empty.
  useEffect(() => {
    const onOtherOpen = (openedId: string) => {
      if (openedId !== rowId && openRef.current) {
        openRef.current = false;
        applyTransform(0, true);
        setOpen(false);
        setDragging(false);
      }
    };
    openRowListeners.add(onOtherOpen);
    return () => {
      openRowListeners.delete(onOtherOpen);
    };
  }, [applyTransform, rowId]);

  useEffect(() => {
    if (!active && (openRef.current || offsetRef.current !== 0)) {
      openRef.current = false;
      applyTransform(0, false);
      setOpen(false);
      setDragging(false);
    }
  }, [active, applyTransform]);

  // Keep snapped open offset aligned if the action count changes while open.
  useEffect(() => {
    if (openRef.current && active) {
      applyTransform(-trayWidth, false);
    }
  }, [active, applyTransform, trayWidth]);

  useEffect(
    () => () => {
      if (suppressTimerRef.current) clearTimeout(suppressTimerRef.current);
    },
    [],
  );

  // Close when touching anywhere outside this row while open.
  useEffect(() => {
    if (!open) return;
    const onOutsideTouch = (event: TouchEvent | PointerEvent) => {
      const root = containerRef.current;
      if (root && event.target instanceof Node && !root.contains(event.target)) {
        openRef.current = false;
        applyTransform(0, true);
        setOpen(false);
        setDragging(false);
      }
    };
    document.addEventListener("touchstart", onOutsideTouch, { passive: true });
    document.addEventListener("pointerdown", onOutsideTouch, { passive: true });
    return () => {
      document.removeEventListener("touchstart", onOutsideTouch);
      document.removeEventListener("pointerdown", onOutsideTouch);
    };
  }, [applyTransform, open]);

  const handleTouchStart = useCallback(
    (event: React.TouchEvent<HTMLDivElement>) => {
      if (!active || event.touches.length !== 1) return;
      const touch = event.touches[0];
      if (!touch) return;
      dragRef.current = {
        startX: touch.clientX,
        startY: touch.clientY,
        lastX: touch.clientX,
        startTime: performance.now(),
        baseOffset: openRef.current ? -trayWidth : 0,
        intent: "pending",
      };
    },
    [active, trayWidth],
  );

  const handleTouchMove = useCallback(
    (event: React.TouchEvent<HTMLDivElement>) => {
      const state = dragRef.current;
      if (!active || state.intent === "idle" || state.intent === "vertical") return;
      if (event.touches.length !== 1) {
        state.intent = "idle";
        setSnapState(openRef.current);
        return;
      }
      const touch = event.touches[0];
      if (!touch) return;
      const dx = touch.clientX - state.startX;
      const dy = touch.clientY - state.startY;
      state.lastX = touch.clientX;

      if (state.intent === "pending") {
        if (Math.abs(dy) > 12 && Math.abs(dy) >= Math.abs(dx)) {
          state.intent = "vertical";
          return;
        }
        if (Math.abs(dx) > 10 && Math.abs(dx) > Math.abs(dy) * 1.25) {
          // Never capture rightward swipes when closed so MobileSwipeDrawer stays seamless.
          if (!openRef.current && dx > 0) {
            state.intent = "vertical";
            return;
          }
          state.intent = "horizontal";
          setDragging(true);
        } else {
          return;
        }
      }

      if (state.intent === "horizontal") {
        const raw = state.baseOffset + dx;
        let clamped: number;
        if (raw > 0) {
          clamped = 0;
        } else if (raw < -trayWidth) {
          // Gentle rubber-band past full tray width.
          clamped = -trayWidth + (raw + trayWidth) * 0.2;
        } else {
          clamped = raw;
        }
        applyTransform(clamped, false);
      }
    },
    [active, applyTransform, setSnapState, trayWidth],
  );

  const finishGesture = useCallback(() => {
    const state = dragRef.current;
    if (state.intent !== "horizontal") {
      state.intent = "idle";
      return;
    }
    const elapsed = Math.max(16, performance.now() - state.startTime);
    const vx = (state.lastX - state.startX) / elapsed;
    const current = offsetRef.current;

    let shouldOpen: boolean;
    if (vx > 0.35) {
      shouldOpen = false;
    } else if (vx < -0.35) {
      shouldOpen = true;
    } else {
      shouldOpen = current <= -trayWidth * 0.4;
    }

    state.intent = "idle";
    suppressClickRef.current = true;
    if (suppressTimerRef.current) clearTimeout(suppressTimerRef.current);
    suppressTimerRef.current = setTimeout(() => {
      suppressClickRef.current = false;
    }, 100);
    setSnapState(shouldOpen);
  }, [setSnapState, trayWidth]);

  const handleContentClickCapture = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      if (suppressClickRef.current) {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      if (openRef.current) {
        event.preventDefault();
        event.stopPropagation();
        setSnapState(false);
      }
    },
    [setSnapState],
  );

  if (!active) {
    return (
      <div data-testid={testId} className={className}>
        {children}
      </div>
    );
  }

  const revealVisible = open || dragging;

  return (
    <div
      ref={containerRef}
      data-testid={testId}
      data-swipe-open={open ? "true" : undefined}
      data-no-swipe-drawer={open || dragging ? "true" : undefined}
      className={`relative overflow-hidden ${roundedClass} ${className}`}
    >
      {revealVisible && (
        <div
          data-testid="mobile-swipe-actions"
          className="absolute inset-y-0 right-0 z-0 flex items-stretch"
          style={{ width: trayWidth }}
        >
          {actions.map((action) => (
            <button
              key={action.id}
              type="button"
              data-testid={action.testId ?? `mobile-swipe-action-${action.id}`}
              aria-label={action.ariaLabel ?? action.label}
              onClick={() => {
                setSnapState(false);
                action.onAction();
              }}
              style={{ width: buttonWidth }}
              className={`mobile-tap flex min-h-[44px] flex-col items-center justify-center gap-0.5 px-1 text-[11px] font-semibold leading-tight cursor-pointer ${
                TONE_CLASS[action.tone ?? "default"]
              }`}
            >
              {action.icon && <span aria-hidden="true">{action.icon}</span>}
              <span className="truncate max-w-full">{action.label}</span>
            </button>
          ))}
        </div>
      )}

      <div
        ref={contentRef}
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={finishGesture}
        onTouchCancel={finishGesture}
        onClickCapture={handleContentClickCapture}
        className={`relative z-[1] bg-surface-900 ${roundedClass}`}
      >
        {children}
      </div>
    </div>
  );
});
