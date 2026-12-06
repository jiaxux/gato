import {
  forwardRef,
  memo,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react";
import { RICO_SPRITE_SRC } from "./RicoWalkOverlay";

/** Persisted preference key for `/gato-forever` companion mode across reloads. */
export const RICO_COMPANION_STORAGE_KEY = "gato-desktop:rico-forever";

/** Companion sprite viewport size (exact 170:120 aspect ratio of @2x Retina rico-walk-sprite.png). */
export const RICO_COMPANION_WIDTH_PX = 116;
export const RICO_COMPANION_HEIGHT_PX = 82;
const RICO_FRAME_COUNT = 4;
const RICO_COMPANION_STRIP_WIDTH_PX = RICO_COMPANION_WIDTH_PX * RICO_FRAME_COUNT;

/** Comfort distance Rico keeps from the cursor tip so he never covers clicks or text. */
export const RICO_COMPANION_STOP_RADIUS_PX = 48;
/** Cursor must move at least this far from Rico's center to wake him from idle rest. */
export const RICO_COMPANION_WAKE_RADIUS_PX = 72;
/** Failsafe maximum exit duration (ms) when `/gato-home` sends Rico trotting off-screen. */
export const RICO_COMPANION_EXIT_DURATION_MS = 1250;

// 120fps fluid arrival & kinematics tuning
const MAX_TRACK_SPEED_PX_S = 540;
const MAX_EXIT_SPEED_PX_S = 600;
const ARRIVAL_GAIN = 5.6; // responsive critically-damped ease-out taper to 0 px/s (zero hard-stop snap!)
const VELOCITY_RESPONSE = 14.0; // crisp organic cat inertia without sluggish lag
const EXIT_ACCEL_RESPONSE = 10.5; // smooth ramp-up when trotting home
const CURSOR_FILTER_RATE = 28.0; // low-pass filter to remove micro-jitter from high-DPI mice/trackpads
const TURN_SPRING_RATE = 28.0; // silky ~90ms continuous scaleX turn instead of harsh 1-frame flip
const STRIDE_LENGTH_PX = 76; // pixels of ground travel per full 4-frame paw cycle (zero foot-sliding!)
const SETTLE_DIST_PX = 2.5;
const SETTLE_SPEED_PX_S = 12.0;

const PAWPRINT_POOL_SIZE = 6;
const PAWPRINT_SPACING_PX = 94;
const PAWPRINT_LIFETIME_MS = 920;
const PET_RADIUS_PX = 64;
const PET_COOLDOWN_MS = 1350;
const ARRIVAL_PUFF_COOLDOWN_MS = 18_000;
const LONG_SPRINT_PUFF_THRESHOLD_PX = 360;

export type RicoCompanionPhase = "hidden" | "entering" | "tracking" | "idle" | "exiting";
type RicoMotionState = "idle" | "walk" | "sprint";

export interface RicoCompanionOverlayProps {
  /** Whether Rico stays on screen following the mouse (`/gato-forever`). */
  active: boolean;
  /** Incrementing pulse token when `/gato-forever` is invoked while already active. */
  summonPulse?: number;
  /** Optional callback fired once Rico finishes trotting home off-screen. */
  onGoneHome?: () => void;
}

interface CompanionPuff {
  id: number;
  text: string;
}

interface PawprintSlot {
  active: boolean;
  x: number;
  y: number;
  rotateDeg: number;
  spawnedAtMs: number;
}

export function loadSavedRicoForever(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(RICO_COMPANION_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

export function saveRicoForever(active: boolean): void {
  if (typeof window === "undefined") return;
  try {
    if (active) {
      window.localStorage.setItem(RICO_COMPANION_STORAGE_KEY, "1");
    } else {
      window.localStorage.removeItem(RICO_COMPANION_STORAGE_KEY);
    }
  } catch {
    // Ignore storage quota or private-mode errors.
  }
}

let companionSpritePreloaded = false;
function preloadCompanionSprite(): void {
  if (
    companionSpritePreloaded ||
    typeof window === "undefined" ||
    typeof Image === "undefined"
  ) {
    return;
  }
  companionSpritePreloaded = true;
  try {
    const img = new Image();
    img.decoding = "async";
    img.src = RICO_SPRITE_SRC;
  } catch {
    // Ignore in restricted environments.
  }
}

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  try {
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

function clamp(v: number, min: number, max: number): number {
  if (max < min) return min;
  return Math.max(min, Math.min(max, v));
}

function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = clamp((x - edge0) / (edge1 - edge0), 0, 1);
  return t * t * (3 - 2 * t);
}

function getViewportSize(): { vw: number; vh: number } {
  if (typeof window === "undefined") return { vw: 1280, vh: 800 };
  return {
    vw: Math.max(320, window.innerWidth || 1280),
    vh: Math.max(240, window.innerHeight || 800),
  };
}

const RICO_COMPANION_STYLES = `
@keyframes rico-companion-idle-breathe {
  0%, 100% {
    transform: translate3d(0, 0, 0) scale(1, 1);
  }
  50% {
    transform: translate3d(0, -1.2px, 0) scale(1.014, 0.986);
  }
}

@keyframes rico-companion-puff {
  0% {
    opacity: 0;
    transform: translate3d(-50%, 8px, 0) scale(0.76);
  }
  18% {
    opacity: 1;
    transform: translate3d(-50%, -2px, 0) scale(1.04);
  }
  74% {
    opacity: 0.94;
    transform: translate3d(-50%, -9px, 0) scale(1);
  }
  100% {
    opacity: 0;
    transform: translate3d(-50%, -16px, 0) scale(0.88);
  }
}

.rico-companion-idle-breathe {
  animation: rico-companion-idle-breathe 2800ms ease-in-out infinite;
  transform-origin: 50% 90%;
  will-change: transform;
}

.rico-companion-puff-pill {
  animation: rico-companion-puff 1500ms cubic-bezier(0.22, 1, 0.36, 1) both;
  will-change: transform, opacity;
}

@media (prefers-reduced-motion: reduce) {
  .rico-companion-idle-breathe {
    animation: none;
  }
}
`;

const StaticCompanionStyles = memo(function StaticCompanionStyles() {
  return <style>{RICO_COMPANION_STYLES}</style>;
});

interface RicoPuffBadgeHandle {
  show: (text: string) => void;
  clear: () => void;
}

/**
 * Isolated speech puff badge so showing/hiding "meow ✦" / "purr ✦" / "home ✦"
 * NEVER re-renders the parent 120fps physics overlay or resets direct-DOM transforms.
 */
const RicoPuffBadge = memo(
  forwardRef<RicoPuffBadgeHandle>(function RicoPuffBadge(_props, ref) {
    const [puff, setPuff] = useState<CompanionPuff | null>(null);
    const nextIdRef = useRef(1);
    const timerRef = useRef<number | null>(null);

    useImperativeHandle(
      ref,
      () => ({
        show(text: string) {
          const id = nextIdRef.current++;
          setPuff({ id, text });
          if (timerRef.current !== null) {
            window.clearTimeout(timerRef.current);
          }
          timerRef.current = window.setTimeout(() => {
            timerRef.current = null;
            setPuff((curr) => (curr && curr.id === id ? null : curr));
          }, 1520);
        },
        clear() {
          if (timerRef.current !== null) {
            window.clearTimeout(timerRef.current);
            timerRef.current = null;
          }
          setPuff(null);
        },
      }),
      [],
    );

    useEffect(() => {
      return () => {
        if (timerRef.current !== null) {
          window.clearTimeout(timerRef.current);
          timerRef.current = null;
        }
      };
    }, []);

    if (!puff) return null;

    return (
      <div
        key={puff.id}
        data-testid="rico-companion-puff"
        aria-hidden="true"
        className="rico-companion-puff-pill absolute left-1/2 -top-5 flex items-center gap-1 whitespace-nowrap rounded-full px-2.5 py-0.5 text-[10.5px] font-medium tracking-tight"
        style={{
          background: "var(--glass-menu-bg, rgba(42, 42, 54, 0.86))",
          border: "1px solid var(--glass-rim-top, rgba(255, 255, 255, 0.22))",
          color: "var(--gato-text, #f4ebd8)",
          boxShadow:
            "0 8px 20px -6px rgba(0, 0, 0, 0.3), inset 0 1px 0 var(--glass-rim-top, rgba(255, 255, 255, 0.22))",
          backdropFilter: "blur(12px) saturate(140%)",
          WebkitBackdropFilter: "blur(12px) saturate(140%)",
        }}
      >
        <span>{puff.text}</span>
        <span style={{ color: "#E8B05C" }}>✦</span>
      </div>
    );
  }),
);

const PAWPRINT_INDICES = Array.from({ length: PAWPRINT_POOL_SIZE }, (_, i) => i);

/**
 * Persistent 120fps mouse-tracking Golden Shell NY12 British Shorthair ("Rico")
 * desktop companion summoned by `/gato-forever` and dismissed by `/gato-home`.
 *
 * Engineered for ProMotion-grade fluidity:
 * - Zero per-frame React re-renders during tracking, turning, pawprint trails, or hops.
 * - Low-pass filtered cursor target + critically-damped arrival steering (tapers smoothly
 *   to 0 px/s with zero hard-stop cliff and zero overshoot).
 * - Foot-locked continuous stride phase (paws never slide and gracefully finish planting
 *   onto Frame 0 as Rico slows to rest).
 * - Continuous scaleX turn spring, speed-proportional trot arc, squash-and-stretch, and
 *   synced contact shadow — then sleeps at 0% CPU in pure GPU-composited idle breathing.
 */
export function RicoCompanionOverlay({
  active,
  summonPulse = 0,
  onGoneHome,
}: RicoCompanionOverlayProps) {
  // Only mount/unmount ever touches parent React state (strictly 0 re-renders while Rico is active!)
  const [mounted, setMounted] = useState<boolean>(active);

  const onGoneHomeRef = useRef(onGoneHome);
  onGoneHomeRef.current = onGoneHome;

  const overlayRef = useRef<HTMLDivElement | null>(null);
  const moverRef = useRef<HTMLDivElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const breathRef = useRef<HTMLDivElement | null>(null);
  const spriteRef = useRef<HTMLImageElement | null>(null);
  const shadowRef = useRef<SVGEllipseElement | null>(null);
  const puffBadgeRef = useRef<RicoPuffBadgeHandle | null>(null);
  const pendingPuffRef = useRef<string | null>(null);
  const pawElRefs = useRef<Array<HTMLSpanElement | null>>([]);
  const pawSvgRefs = useRef<Array<SVGSVGElement | null>>([]);

  const phaseRef = useRef<RicoCompanionPhase>(active ? "entering" : "hidden");
  const motionRef = useRef<RicoMotionState>(active ? "walk" : "idle");
  const facingTargetRef = useRef<1 | -1>(1);

  const rafIdRef = useRef<number | null>(null);
  const lastFrameMsRef = useRef<number>(0);
  const exitTimerRef = useRef<number | null>(null);

  const lastPetMsRef = useRef(0);
  const lastArrivalPuffMsRef = useRef(0);
  const prevActiveRef = useRef(active);
  const prevSummonPulseRef = useRef(summonPulse);
  const latestSummonPulseRef = useRef(summonPulse);
  latestSummonPulseRef.current = summonPulse;

  const pawPoolRef = useRef<PawprintSlot[]>(
    Array.from({ length: PAWPRINT_POOL_SIZE }, () => ({
      active: false,
      x: 0,
      y: 0,
      rotateDeg: 0,
      spawnedAtMs: 0,
    })),
  );
  const nextPawIdxRef = useRef(0);

  // Continuous 120fps physics & procedural kinematics state (purely mutable, zero React churn)
  const physRef = useRef({
    x: -RICO_COMPANION_WIDTH_PX * 0.65,
    y: 520,
    vx: 0,
    vy: 0,
    // Low-pass filtered cursor coordinates
    rawMouseX: 0,
    rawMouseY: 0,
    smoothMouseX: 0,
    smoothMouseY: 0,
    hasMouse: false,
    welcomeX: 640,
    welcomeY: 520,
    exitX: -RICO_COMPANION_WIDTH_PX - 36,
    exitY: 520,
    // Continuous orientation, gait, bob, and hop physics
    scaleX: 1,
    tiltDeg: 0,
    stridePhase: 0, // continuous [0, 4)
    displayedFrame: 0,
    bobY: 0,
    hopY: 0,
    hopVy: 0,
    squash: 0, // >0 stretches vertically, <0 compresses horizontally on landing
    opacity: 1,
    pawDistAccum: 0,
    sprintDistAccum: 0,
  });

  const syncOverlayAttributes = () => {
    const el = overlayRef.current;
    if (!el) return;
    el.setAttribute("data-state", phaseRef.current);
    el.setAttribute("data-motion", motionRef.current);
    el.setAttribute("data-facing", facingTargetRef.current === 1 ? "right" : "left");
  };

  const setIdleBreathingClass = (enabled: boolean) => {
    const el = breathRef.current;
    if (!el) return;
    if (enabled) {
      el.classList.add("rico-companion-idle-breathe");
    } else {
      el.classList.remove("rico-companion-idle-breathe");
    }
  };

  const triggerPuff = (text: string) => {
    if (puffBadgeRef.current) {
      pendingPuffRef.current = null;
      puffBadgeRef.current.show(text);
    } else {
      pendingPuffRef.current = text;
    }
  };

  const triggerHop = (impulse = -255) => {
    if (prefersReducedMotion()) return;
    const p = physRef.current;
    p.hopVy = impulse;
    p.squash = 0.065;
    setIdleBreathingClass(false);
    ensureLoopRunning();
  };

  const spawnPawprint = (x: number, y: number, rotateDeg: number, nowMs: number) => {
    if (prefersReducedMotion()) return;
    const idx = nextPawIdxRef.current;
    nextPawIdxRef.current = (idx + 1) % PAWPRINT_POOL_SIZE;
    const slot = pawPoolRef.current[idx]!;
    slot.active = true;
    slot.x = x;
    slot.y = y;
    slot.rotateDeg = rotateDeg;
    slot.spawnedAtMs = nowMs;

    const svgEl = pawSvgRefs.current[idx];
    if (svgEl) {
      svgEl.style.transform = `rotate(${rotateDeg.toFixed(1)}deg)`;
    }
  };

  const updatePawprintsDom = (nowMs: number): boolean => {
    let anyActive = false;
    const pool = pawPoolRef.current;
    for (let i = 0; i < PAWPRINT_POOL_SIZE; i += 1) {
      const slot = pool[i]!;
      const el = pawElRefs.current[i];
      if (!slot.active) {
        if (el && el.style.opacity !== "0") {
          el.style.opacity = "0";
        }
        continue;
      }
      const age = nowMs - slot.spawnedAtMs;
      if (age >= PAWPRINT_LIFETIME_MS) {
        slot.active = false;
        if (el) {
          el.style.opacity = "0";
        }
        continue;
      }
      anyActive = true;
      if (el) {
        const t = clamp(age / PAWPRINT_LIFETIME_MS, 0, 1);
        // Smooth fade-in then long gentle fade-out
        const fadeIn = smoothstep(0, 0.16, t);
        const fadeOut = 1 - smoothstep(0.24, 1, t);
        const opacity = 0.62 * fadeIn * fadeOut;
        const scale = 0.65 + 0.35 * fadeIn - 0.14 * t;
        el.style.opacity = opacity.toFixed(3);
        el.style.transform = `translate3d(${slot.x.toFixed(2)}px, ${slot.y.toFixed(2)}px, 0) translate(-50%, -50%) scale(${scale.toFixed(3)})`;
      }
    }
    return anyActive;
  };

  const clearAllPawprintsDom = () => {
    for (let i = 0; i < PAWPRINT_POOL_SIZE; i += 1) {
      pawPoolRef.current[i]!.active = false;
      const el = pawElRefs.current[i];
      if (el) {
        el.style.opacity = "0";
      }
    }
  };

  const applyDomTransforms = () => {
    const p = physRef.current;
    if (moverRef.current) {
      const left = p.x - RICO_COMPANION_WIDTH_PX / 2;
      const top = p.y - RICO_COMPANION_HEIGHT_PX / 2;
      moverRef.current.style.transform = `translate3d(${left.toFixed(2)}px, ${top.toFixed(2)}px, 0)`;
      moverRef.current.style.opacity = p.opacity.toFixed(3);
    }

    if (bodyRef.current) {
      const totalY = p.bobY + p.hopY;
      // Preserve visual volume during subtle squash/stretch while smoothly turning scaleX
      const sx = p.scaleX * (1 - p.squash * 0.6);
      const sy = 1 + p.squash;
      bodyRef.current.style.transform = `translate3d(0, ${totalY.toFixed(2)}px, 0) scale(${sx.toFixed(4)}, ${sy.toFixed(4)}) rotate(${p.tiltDeg.toFixed(2)}deg)`;
    }

    if (spriteRef.current) {
      const offsetPx = -(p.displayedFrame * RICO_COMPANION_WIDTH_PX);
      spriteRef.current.style.transform = `translate3d(${offsetPx}px, 0, 0)`;
    }

    if (shadowRef.current) {
      // Ground shadow shrinks & softens dynamically as Rico lifts into a stride arc or hop
      const heightLift = Math.max(0, -(p.bobY + p.hopY));
      const shadowScale = clamp(1 - heightLift * 0.014, 0.66, 1.05);
      const shadowOpacity = clamp(0.25 - heightLift * 0.006, 0.11, 0.28);
      shadowRef.current.setAttribute("rx", (38 * shadowScale).toFixed(2));
      shadowRef.current.setAttribute("ry", (4.0 * shadowScale).toFixed(2));
      shadowRef.current.setAttribute("fill-opacity", shadowOpacity.toFixed(3));
    }

    syncOverlayAttributes();
  };

  const stopLoop = () => {
    if (rafIdRef.current !== null) {
      window.cancelAnimationFrame(rafIdRef.current);
      rafIdRef.current = null;
    }
    lastFrameMsRef.current = 0;
  };

  const finishGoingHome = () => {
    stopLoop();
    if (exitTimerRef.current !== null) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = null;
    }
    if (phaseRef.current === "hidden") return;
    phaseRef.current = "hidden";
    motionRef.current = "idle";
    clearAllPawprintsDom();
    pendingPuffRef.current = null;
    puffBadgeRef.current?.clear();
    setMounted(false);
    onGoneHomeRef.current?.();
  };

  const computeTrackingGoal = (
    cursorX: number,
    cursorY: number,
    currX: number,
    currY: number,
    vw: number,
    vh: number,
  ): { goalX: number; goalY: number; rawDist: number } => {
    const padX = RICO_COMPANION_WIDTH_PX / 2 + 10;
    const padY = RICO_COMPANION_HEIGHT_PX / 2 + 14;
    const dx = cursorX - currX;
    const dy = cursorY - currY;
    const rawDist = Math.hypot(dx, dy);

    // Inside personal comfort radius: coast smoothly to a stop where Rico is (never moonwalk backwards!)
    if (rawDist <= RICO_COMPANION_STOP_RADIUS_PX) {
      return {
        goalX: clamp(currX, padX, vw - padX),
        goalY: clamp(currY, padY, vh - padY),
        rawDist,
      };
    }

    const idealX = cursorX - (dx / rawDist) * RICO_COMPANION_STOP_RADIUS_PX;
    const idealY = cursorY - (dy / rawDist) * RICO_COMPANION_STOP_RADIUS_PX;

    return {
      goalX: clamp(idealX, padX, vw - padX),
      goalY: clamp(idealY, padY, vh - padY),
      rawDist,
    };
  };

  const stepFrameRef = useRef<(nowMs: number) => void>(() => {});
  stepFrameRef.current = (nowMs: number) => {
    rafIdRef.current = null;
    const currPhase = phaseRef.current;
    if (currPhase === "hidden") {
      return;
    }

    const dt =
      lastFrameMsRef.current > 0
        ? Math.min(0.05, Math.max(0.001, (nowMs - lastFrameMsRef.current) / 1000))
        : 1 / 60;
    lastFrameMsRef.current = nowMs;

    const p = physRef.current;
    const { vw, vh } = getViewportSize();

    // Update procedural hop spring + landing squash smoothly every frame
    let hopActive = false;
    if (p.hopY < 0 || Math.abs(p.hopVy) > 0.5) {
      p.hopVy += 1320 * dt; // snappy feline gravity
      p.hopY += p.hopVy * dt;
      if (p.hopY >= 0) {
        p.hopY = 0;
        p.hopVy = 0;
        p.squash = -0.065; // soft cushion on landing
      } else {
        hopActive = true;
      }
    }
    if (Math.abs(p.squash) > 0.0008) {
      p.squash *= Math.exp(-16 * dt);
      hopActive = true;
    } else {
      p.squash = 0;
    }

    // 1. Exiting home: smooth ramp-up trot off the nearest horizontal screen edge
    if (currPhase === "exiting") {
      setIdleBreathingClass(false);
      const dx = p.exitX - p.x;
      const dy = p.exitY - p.y;
      const dist = Math.hypot(dx, dy);

      if (
        dist <= 10 ||
        p.x <= -RICO_COMPANION_WIDTH_PX * 0.72 ||
        p.x >= vw + RICO_COMPANION_WIDTH_PX * 0.72
      ) {
        p.x = p.exitX;
        p.y = p.exitY;
        p.opacity = 0;
        applyDomTransforms();
        finishGoingHome();
        return;
      }

      const desiredVx = (dx / dist) * MAX_EXIT_SPEED_PX_S;
      const desiredVy = (dy / dist) * MAX_EXIT_SPEED_PX_S;
      const accelBlend = 1 - Math.exp(-EXIT_ACCEL_RESPONSE * dt);
      p.vx += (desiredVx - p.vx) * accelBlend;
      p.vy += (desiredVy - p.vy) * accelBlend;

      const stepX = p.vx * dt;
      const stepY = p.vy * dt;
      const stepDist = Math.hypot(stepX, stepY);
      p.x += stepX;
      p.y += stepY;

      facingTargetRef.current = dx >= 0 ? 1 : -1;
      const turnBlend = 1 - Math.exp(-TURN_SPRING_RATE * dt);
      p.scaleX += (facingTargetRef.current - p.scaleX) * turnBlend;

      // Distance-locked paw stride & gait bob
      p.stridePhase = (p.stridePhase + (stepDist / STRIDE_LENGTH_PX) * RICO_FRAME_COUNT) % RICO_FRAME_COUNT;
      p.displayedFrame = Math.floor(p.stridePhase) % RICO_FRAME_COUNT;
      p.bobY = -Math.abs(Math.sin(p.stridePhase * Math.PI * 0.5)) * 3.2;
      p.tiltDeg += (0 - p.tiltDeg) * Math.min(1, 12 * dt);

      // Gentle edge fade over the final 90px outside the viewport edge
      const distPastEdge =
        p.x < 0 ? -p.x : p.x > vw ? p.x - vw : 0;
      p.opacity = clamp(1 - distPastEdge / (RICO_COMPANION_WIDTH_PX * 0.72), 0, 1);

      motionRef.current = "sprint";

      p.pawDistAccum += stepDist;
      if (p.pawDistAccum >= PAWPRINT_SPACING_PX) {
        p.pawDistAccum = 0;
        const deg = (Math.atan2(p.vy, p.vx) * 180) / Math.PI + 90;
        spawnPawprint(p.x, p.y + RICO_COMPANION_HEIGHT_PX * 0.34, deg, nowMs);
      }

      updatePawprintsDom(nowMs);
      applyDomTransforms();
      rafIdRef.current = window.requestAnimationFrame((t) => stepFrameRef.current(t));
      return;
    }

    // 2. Smoothly low-pass filter incoming cursor coordinates (eliminates trackpad jitter)
    if (p.hasMouse) {
      const mouseBlend = 1 - Math.exp(-CURSOR_FILTER_RATE * dt);
      p.smoothMouseX += (p.rawMouseX - p.smoothMouseX) * mouseBlend;
      p.smoothMouseY += (p.rawMouseY - p.smoothMouseY) * mouseBlend;
    }

    // Compute smooth arrival goal
    let goalX = p.welcomeX;
    let goalY = p.welcomeY;
    if (p.hasMouse) {
      const g = computeTrackingGoal(p.smoothMouseX, p.smoothMouseY, p.x, p.y, vw, vh);
      goalX = g.goalX;
      goalY = g.goalY;
    }

    const dx = goalX - p.x;
    const dy = goalY - p.y;
    const goalDist = Math.hypot(dx, dy);

    // Critically-damped smooth arrival: speed tapers linearly to 0 px/s with ZERO hard brake!
    const desiredSpeed = Math.min(MAX_TRACK_SPEED_PX_S, goalDist * ARRIVAL_GAIN);
    const desiredVx = goalDist > 0.001 ? (dx / goalDist) * desiredSpeed : 0;
    const desiredVy = goalDist > 0.001 ? (dy / goalDist) * desiredSpeed : 0;

    const steerBlend = 1 - Math.exp(-VELOCITY_RESPONSE * dt);
    p.vx += (desiredVx - p.vx) * steerBlend;
    p.vy += (desiredVy - p.vy) * steerBlend;

    const speedNow = Math.hypot(p.vx, p.vy);
    const stepX = p.vx * dt;
    const stepY = p.vy * dt;
    const stepDist = Math.hypot(stepX, stepY);

    p.x += stepX;
    p.y += stepY;

    // Gentle viewport edge fade-in during entrance
    const enteredRatio = clamp((p.x + RICO_COMPANION_WIDTH_PX * 0.5) / (RICO_COMPANION_WIDTH_PX * 0.9), 0, 1);
    p.opacity = currPhase === "entering" ? smoothstep(0, 1, enteredRatio) : 1;

    // Update facing target with clean velocity hysteresis so vertical moves never flicker
    if (p.vx > 16) {
      facingTargetRef.current = 1;
    } else if (p.vx < -16) {
      facingTargetRef.current = -1;
    } else if (goalDist < 12 && p.hasMouse && Math.abs(p.rawMouseX - p.x) > 16) {
      facingTargetRef.current = p.rawMouseX >= p.x ? 1 : -1;
    }

    // Continuous spring turn for scaleX (silky smooth ~90ms turn instead of 1-frame snap)
    const turnBlend = 1 - Math.exp(-TURN_SPRING_RATE * dt);
    p.scaleX += (facingTargetRef.current - p.scaleX) * turnBlend;
    if (Math.abs(facingTargetRef.current - p.scaleX) < 0.002) {
      p.scaleX = facingTargetRef.current;
    }

    // Continuous foot-locked stride phase (paws never slide; finishes planting cleanly onto Frame 0)
    const speedBlend = smoothstep(10, 110, speedNow);
    if (speedNow > 12) {
      p.stridePhase =
        (p.stridePhase + (stepDist / STRIDE_LENGTH_PX) * RICO_FRAME_COUNT) % RICO_FRAME_COUNT;
      p.displayedFrame = Math.floor(p.stridePhase) % RICO_FRAME_COUNT;
    } else if (p.displayedFrame !== 0) {
      // Gently complete the last partial step onto Frame 0 (all 4 paws planted)
      p.stridePhase += 7.5 * dt;
      if (p.stridePhase >= RICO_FRAME_COUNT) {
        p.stridePhase = 0;
        p.displayedFrame = 0;
      } else {
        p.displayedFrame = Math.floor(p.stridePhase) % RICO_FRAME_COUNT;
      }
    } else {
      p.stridePhase = 0;
    }

    // Phase-continuous gait bounce & feline diagonal lean (smoothly decays to 0 at rest!)
    const targetBob = -Math.abs(Math.sin(p.stridePhase * Math.PI * 0.5)) * (2.8 * speedBlend);
    p.bobY += (targetBob - p.bobY) * Math.min(1, 18 * dt);

    const targetTilt = clamp((p.vy / 420) * 4.5 * facingTargetRef.current, -5.2, 5.2) * speedBlend;
    p.tiltDeg += (targetTilt - p.tiltDeg) * Math.min(1, 12 * dt);

    // Motion & phase attributes (zero React re-renders!)
    motionRef.current =
      speedNow > 255 ? "sprint" : speedNow > 16 ? "walk" : "idle";

    if (currPhase === "entering" && p.x > RICO_COMPANION_WIDTH_PX * 0.45) {
      phaseRef.current = "tracking";
    } else if (currPhase !== "entering" && speedNow > SETTLE_SPEED_PX_S) {
      phaseRef.current = "tracking";
    }

    // Distance-spaced fading golden pawprints
    p.pawDistAccum += stepDist;
    p.sprintDistAccum += stepDist;
    if (p.pawDistAccum >= PAWPRINT_SPACING_PX && speedNow > 42) {
      p.pawDistAccum = 0;
      const deg = (Math.atan2(p.vy, p.vx) * 180) / Math.PI + 90;
      spawnPawprint(p.x, p.y + RICO_COMPANION_HEIGHT_PX * 0.34, deg, nowMs);
    }

    const pawsStillFading = updatePawprintsDom(nowMs);
    const turningStillActive = Math.abs(facingTargetRef.current - p.scaleX) >= 0.002;
    const rawMouseLag = p.hasMouse
      ? Math.hypot(p.rawMouseX - p.smoothMouseX, p.rawMouseY - p.smoothMouseY)
      : 0;

    const canSettle =
      goalDist <= SETTLE_DIST_PX &&
      speedNow <= SETTLE_SPEED_PX_S &&
      rawMouseLag <= 1.5 &&
      p.displayedFrame === 0 &&
      !hopActive &&
      !turningStillActive;

    if (canSettle) {
      p.vx = 0;
      p.vy = 0;
      p.bobY = 0;
      p.tiltDeg = 0;
      p.scaleX = facingTargetRef.current;
      motionRef.current = "idle";
      phaseRef.current = "idle";
      setIdleBreathingClass(true);

      if (
        p.sprintDistAccum >= LONG_SPRINT_PUFF_THRESHOLD_PX &&
        nowMs - lastArrivalPuffMsRef.current >= ARRIVAL_PUFF_COOLDOWN_MS
      ) {
        lastArrivalPuffMsRef.current = nowMs;
        triggerPuff("purr");
      }
      p.sprintDistAccum = 0;

      applyDomTransforms();
      // Keep rAF alive ONLY while residual pawprints finish fading, then sleep at 0% CPU!
      if (pawsStillFading) {
        rafIdRef.current = window.requestAnimationFrame((t) => stepFrameRef.current(t));
      }
      return;
    }

    setIdleBreathingClass(false);
    applyDomTransforms();
    rafIdRef.current = window.requestAnimationFrame((t) => stepFrameRef.current(t));
  };

  const ensureLoopRunning = () => {
    if (rafIdRef.current === null && phaseRef.current !== "hidden") {
      lastFrameMsRef.current = 0;
      rafIdRef.current = window.requestAnimationFrame((t) => stepFrameRef.current(t));
    }
  };

  // Preload sprite once
  useEffect(() => {
    preloadCompanionSprite();
  }, []);

  // React to `active` transitions (`/gato-forever` <-> `/gato-home`)
  useEffect(() => {
    const wasActive = prevActiveRef.current;
    prevActiveRef.current = active;

    if (active) {
      // Absorb any summonPulse bump from this `false -> true` activation so the
      // pulse effect below only fires when re-summoned while already active.
      if (!wasActive) {
        prevSummonPulseRef.current = latestSummonPulseRef.current;
      }
      if (exitTimerRef.current !== null) {
        window.clearTimeout(exitTimerRef.current);
        exitTimerRef.current = null;
      }

      const { vw, vh } = getViewportSize();
      const p = physRef.current;
      const reduced = prefersReducedMotion();

      if (phaseRef.current === "hidden") {
        const welcomeX = clamp(vw * 0.56, 100, vw - 100);
        const welcomeY = clamp(vh - 116, 100, vh - 72);
        p.welcomeX = welcomeX;
        p.welcomeY = welcomeY;
        p.vx = 0;
        p.vy = 0;
        p.tiltDeg = 0;
        p.bobY = 0;
        p.hopY = 0;
        p.hopVy = 0;
        p.squash = 0;
        p.stridePhase = 0;
        p.displayedFrame = 0;
        p.pawDistAccum = 0;
        p.sprintDistAccum = 0;
        facingTargetRef.current = 1;
        p.scaleX = 1;

        if (reduced) {
          p.x = p.hasMouse ? clamp(p.rawMouseX - 48, 80, vw - 80) : welcomeX;
          p.y = p.hasMouse ? clamp(p.rawMouseY, 80, vh - 80) : welcomeY;
          p.opacity = 1;
          motionRef.current = "idle";
          phaseRef.current = "idle";
        } else {
          p.x = -RICO_COMPANION_WIDTH_PX * 0.6;
          p.y = welcomeY;
          p.opacity = 0;
          motionRef.current = "walk";
          phaseRef.current = "entering";
        }
        setMounted(true);
        triggerPuff("meow");
        if (!reduced) {
          ensureLoopRunning();
        }
      } else if (phaseRef.current === "exiting") {
        if (reduced) {
          p.opacity = 1;
          phaseRef.current = "idle";
          motionRef.current = "idle";
          applyDomTransforms();
          setIdleBreathingClass(false);
          triggerPuff("meow");
        } else {
          // Re-summoned mid-exit: gracefully pivot right back with a happy hop!
          p.opacity = 1;
          phaseRef.current = "tracking";
          motionRef.current = "walk";
          syncOverlayAttributes();
          triggerHop(-220);
          triggerPuff("meow");
          ensureLoopRunning();
        }
      }
      return;
    }

    // `active` became false (`/gato-home`)
    if (wasActive || phaseRef.current !== "hidden") {
      const { vw, vh } = getViewportSize();
      const p = physRef.current;
      const reduced = prefersReducedMotion();

      phaseRef.current = "exiting";
      setIdleBreathingClass(false);
      triggerPuff("home");

      if (reduced) {
        stopLoop();
        motionRef.current = "idle";
        p.opacity = 0;
        applyDomTransforms();
        if (exitTimerRef.current !== null) {
          window.clearTimeout(exitTimerRef.current);
        }
        exitTimerRef.current = window.setTimeout(() => {
          finishGoingHome();
        }, 340);
        return;
      }

      const goLeft = p.x < vw * 0.5;
      p.exitX = goLeft
        ? -RICO_COMPANION_WIDTH_PX - 36
        : vw + RICO_COMPANION_WIDTH_PX + 36;
      p.exitY = clamp(p.y, 72, vh - 64);
      facingTargetRef.current = goLeft ? -1 : 1;
      motionRef.current = "sprint";
      triggerHop(-160);
      applyDomTransforms();
      ensureLoopRunning();

      if (exitTimerRef.current !== null) {
        window.clearTimeout(exitTimerRef.current);
      }
      exitTimerRef.current = window.setTimeout(() => {
        finishGoingHome();
      }, RICO_COMPANION_EXIT_DURATION_MS);
    }
  }, [active]);

  // Re-invoking `/gato-forever` while Rico is already on screen makes him hop & meow
  useEffect(() => {
    if (summonPulse !== prevSummonPulseRef.current) {
      prevSummonPulseRef.current = summonPulse;
      if (active && phaseRef.current !== "hidden") {
        triggerHop(-255);
        triggerPuff("meow");
      }
    }
  }, [active, summonPulse]);

  // Initial mount when starting with `active === true` (e.g., restored from localStorage)
  useEffect(() => {
    if (active) {
      const { vw, vh } = getViewportSize();
      const p = physRef.current;
      const welcomeX = clamp(vw * 0.56, 100, vw - 100);
      const welcomeY = clamp(vh - 116, 100, vh - 72);
      p.welcomeX = welcomeX;
      p.welcomeY = welcomeY;
      facingTargetRef.current = 1;
      p.scaleX = 1;
      const reduced = prefersReducedMotion();
      if (reduced) {
        p.x = welcomeX;
        p.y = welcomeY;
        p.opacity = 1;
        motionRef.current = "idle";
        phaseRef.current = "idle";
        setIdleBreathingClass(true);
      } else {
        p.x = -RICO_COMPANION_WIDTH_PX * 0.6;
        p.y = welcomeY;
        p.opacity = 0;
        motionRef.current = "walk";
        phaseRef.current = "entering";
        ensureLoopRunning();
      }
      applyDomTransforms();
      triggerPuff("meow");
    }

    return () => {
      stopLoop();
      if (exitTimerRef.current !== null) {
        window.clearTimeout(exitTimerRef.current);
        exitTimerRef.current = null;
      }
    };
    // Mount-only initialization & unmount cleanup
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Sync initial DOM transforms & flush any queued summon puff immediately whenever overlay mounts
  useEffect(() => {
    if (mounted) {
      applyDomTransforms();
      setIdleBreathingClass(phaseRef.current === "idle");
      if (pendingPuffRef.current && puffBadgeRef.current) {
        const queued = pendingPuffRef.current;
        pendingPuffRef.current = null;
        puffBadgeRef.current.show(queued);
      }
    }
  }, [mounted]);

  // Global passive pointer / mouse / resize listeners while mounted
  useEffect(() => {
    if (!mounted) return;

    let sawPointerMove = false;
    let lastEventStamp = -1;
    let lastEventX = Number.NaN;
    let lastEventY = Number.NaN;

    const handlePointer = (e: PointerEvent | MouseEvent) => {
      if (e.type === "pointermove") {
        sawPointerMove = true;
      } else if (e.type === "mousemove" && sawPointerMove) {
        // Browsers with Pointer Events dispatch both `pointermove` and `mousemove`;
        // skip the duplicate `mousemove` to avoid 2x work at 120Hz while keeping
        // `mousemove` fallback intact for synthetic/legacy environments.
        return;
      }
      if (
        e.timeStamp > 0 &&
        e.timeStamp === lastEventStamp &&
        e.clientX === lastEventX &&
        e.clientY === lastEventY
      ) {
        return;
      }
      lastEventStamp = e.timeStamp;
      lastEventX = e.clientX;
      lastEventY = e.clientY;

      const p = physRef.current;
      if (!p.hasMouse) {
        p.smoothMouseX = e.clientX;
        p.smoothMouseY = e.clientY;
      }
      p.rawMouseX = e.clientX;
      p.rawMouseY = e.clientY;
      p.hasMouse = true;

      const currPhase = phaseRef.current;
      if (currPhase === "exiting" || currPhase === "hidden") {
        return;
      }

      const { vw, vh } = getViewportSize();
      if (prefersReducedMotion()) {
        const g = computeTrackingGoal(p.rawMouseX, p.rawMouseY, p.x, p.y, vw, vh);
        if (Math.hypot(p.rawMouseX - p.x, p.rawMouseY - p.y) >= RICO_COMPANION_WAKE_RADIUS_PX) {
          facingTargetRef.current = p.rawMouseX >= p.x ? 1 : -1;
          p.scaleX = facingTargetRef.current;
          p.x = g.goalX;
          p.y = g.goalY;
          applyDomTransforms();
        }
        return;
      }

      if (currPhase === "idle") {
        const g = computeTrackingGoal(p.rawMouseX, p.rawMouseY, p.x, p.y, vw, vh);
        const goalDist = Math.hypot(g.goalX - p.x, g.goalY - p.y);
        if (g.rawDist >= RICO_COMPANION_WAKE_RADIUS_PX && goalDist >= 18) {
          phaseRef.current = "tracking";
          motionRef.current = "walk";
          setIdleBreathingClass(false);
          syncOverlayAttributes();
          ensureLoopRunning();
        }
      } else {
        ensureLoopRunning();
      }
    };

    const handlePointerDown = (e: PointerEvent) => {
      if (phaseRef.current === "hidden" || phaseRef.current === "exiting") return;
      const p = physRef.current;
      const dist = Math.hypot(e.clientX - p.x, e.clientY - p.y);
      const now = Date.now();
      if (dist <= PET_RADIUS_PX && now - lastPetMsRef.current >= PET_COOLDOWN_MS) {
        lastPetMsRef.current = now;
        triggerHop(-245);
        triggerPuff("purr");
      }
    };

    const handleResize = () => {
      if (phaseRef.current === "hidden" || phaseRef.current === "exiting") return;
      const { vw, vh } = getViewportSize();
      const padX = RICO_COMPANION_WIDTH_PX / 2 + 10;
      const padY = RICO_COMPANION_HEIGHT_PX / 2 + 14;
      const p = physRef.current;
      p.x = clamp(p.x, padX, vw - padX);
      p.y = clamp(p.y, padY, vh - padY);
      applyDomTransforms();
    };

    window.addEventListener("pointermove", handlePointer, { passive: true });
    window.addEventListener("mousemove", handlePointer, { passive: true });
    window.addEventListener("pointerdown", handlePointerDown, { passive: true });
    window.addEventListener("resize", handleResize, { passive: true });

    return () => {
      window.removeEventListener("pointermove", handlePointer);
      window.removeEventListener("mousemove", handlePointer);
      window.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("resize", handleResize);
    };
  }, [mounted]);

  if (!mounted) {
    return null;
  }

  const initialLeft = physRef.current.x - RICO_COMPANION_WIDTH_PX / 2;
  const initialTop = physRef.current.y - RICO_COMPANION_HEIGHT_PX / 2;

  return (
    <div
      ref={overlayRef}
      data-testid="rico-companion-overlay"
      data-state={phaseRef.current}
      data-motion={motionRef.current}
      data-facing={facingTargetRef.current === 1 ? "right" : "left"}
      role="status"
      aria-live="polite"
      aria-label="Rico the golden shell NY12 British Shorthair cat following your mouse cursor"
      className="pointer-events-none select-none fixed inset-0 z-50 overflow-hidden"
    >
      <StaticCompanionStyles />

      {/* Pre-mounted ring-buffer golden pawprint pool (zero DOM allocations / zero React renders!) */}
      {PAWPRINT_INDICES.map((idx) => (
        <span
          key={idx}
          ref={(el) => {
            pawElRefs.current[idx] = el;
          }}
          aria-hidden="true"
          data-testid="rico-companion-pawprint"
          className="absolute left-0 top-0 will-change-transform"
          style={{ opacity: 0 }}
        >
          <svg
            ref={(el) => {
              pawSvgRefs.current[idx] = el;
            }}
            width="14"
            height="13"
            viewBox="0 0 24 22"
            fill="none"
          >
            <ellipse cx="12" cy="14.6" rx="4.7" ry="3.7" fill="#E8B05C" fillOpacity="0.84" />
            <ellipse cx="12" cy="14.9" rx="2.7" ry="2.0" fill="#7D4F2B" fillOpacity="0.36" />
            <circle cx="6.2" cy="9.8" r="2.0" fill="#E8B05C" fillOpacity="0.82" />
            <circle cx="9.9" cy="6.9" r="2.1" fill="#F3C97A" fillOpacity="0.88" />
            <circle cx="14.1" cy="6.9" r="2.1" fill="#F3C97A" fillOpacity="0.88" />
            <circle cx="17.8" cy="9.8" r="2.0" fill="#E8B05C" fillOpacity="0.82" />
          </svg>
        </span>
      ))}

      {/* Direct-DOM GPU-positioned Rico companion */}
      <div
        ref={moverRef}
        data-testid="rico-companion-actor"
        className="absolute left-0 top-0 will-change-transform"
        style={{
          width: `${RICO_COMPANION_WIDTH_PX}px`,
          height: `${RICO_COMPANION_HEIGHT_PX + 6}px`,
          transform: `translate3d(${initialLeft.toFixed(2)}px, ${initialTop.toFixed(2)}px, 0)`,
          opacity: physRef.current.opacity,
          backfaceVisibility: "hidden",
          transition: prefersReducedMotion() ? "opacity 320ms ease" : undefined,
        }}
      >
        {/* Un-mirrored Liquid Glass floating meow / purr / home speech puff (isolated from physics renders) */}
        <RicoPuffBadge ref={puffBadgeRef} />

        {/* Dynamic soft contact ground shadow synced with gait bob & hop height */}
        <svg
          aria-hidden="true"
          width={RICO_COMPANION_WIDTH_PX}
          height="14"
          viewBox={`0 0 ${RICO_COMPANION_WIDTH_PX} 14`}
          fill="none"
          className="absolute bottom-0 left-0"
        >
          <ellipse
            ref={shadowRef}
            cx={RICO_COMPANION_WIDTH_PX / 2}
            cy="8"
            rx="38"
            ry="4"
            fill="#1D150E"
            fillOpacity="0.24"
          />
        </svg>

        {/* Procedurally animated Rico sprite body (120fps continuous scaleX turn, bob, hop, squash & lean) */}
        <div
          ref={bodyRef}
          data-testid="rico-companion-body"
          className="relative will-change-transform"
          style={{
            transform: `translate3d(0, 0, 0) scale(${physRef.current.scaleX}, 1) rotate(0deg)`,
            transformOrigin: "50% 82%",
            backfaceVisibility: "hidden",
          }}
        >
          <div ref={breathRef}>
            <div
              className="overflow-hidden"
              style={{
                width: `${RICO_COMPANION_WIDTH_PX}px`,
                height: `${RICO_COMPANION_HEIGHT_PX}px`,
                filter: "drop-shadow(0 4px 8px rgba(24, 17, 10, 0.24))",
              }}
            >
              <img
                ref={spriteRef}
                data-testid="rico-companion-sprite"
                src={RICO_SPRITE_SRC}
                alt=""
                aria-hidden="true"
                draggable={false}
                decoding="sync"
                loading="eager"
                className="block select-none will-change-transform"
                style={{
                  width: `${RICO_COMPANION_STRIP_WIDTH_PX}px`,
                  height: `${RICO_COMPANION_HEIGHT_PX}px`,
                  maxWidth: "none",
                  transform: "translate3d(0px, 0, 0)",
                }}
              />
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

export default RicoCompanionOverlay;
