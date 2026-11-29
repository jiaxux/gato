import { useEffect, useRef, useState } from "react";

/** Total duration of one Rico cameo walk-across animation in milliseconds. */
export const RICO_WALK_DURATION_MS = 2750;

/** 4-frame @2x Retina sprite sheet (1360x240 -> 4 x 170x120 CSS px) modeled after real Rico (jiaxux.ing/rico/). */
export const RICO_SPRITE_SRC = "/icons/rico-walk-sprite.png";
const RICO_FRAME_WIDTH_PX = 170;
const RICO_FRAME_HEIGHT_PX = 120;
const RICO_FRAME_COUNT = 4;
const RICO_STRIP_WIDTH_PX = RICO_FRAME_WIDTH_PX * RICO_FRAME_COUNT;

let spritePreloaded = false;
function preloadRicoSprite(): void {
  if (spritePreloaded || typeof window === "undefined" || typeof Image === "undefined") {
    return;
  }
  spritePreloaded = true;
  try {
    const img = new Image();
    img.decoding = "async";
    img.src = RICO_SPRITE_SRC;
  } catch {
    // Ignore in restricted test/jsdom environments.
  }
}

export interface RicoWalkOverlayProps {
  /** Incrementing trigger token (> 0) starts a fresh ~2.75s Rico cameo. */
  triggerId: number;
  /** Optional callback fired when Rico finishes trotting off-screen. */
  onComplete?: () => void;
}

interface TrailMark {
  id: string;
  leftPct: number;
  bottomPx: number;
  delayMs: number;
  rotateDeg: number;
  scale: number;
}

const PAWPRINT_TRAIL: readonly TrailMark[] = [
  { id: "p1", leftPct: 16, bottomPx: 6, delayMs: 360, rotateDeg: 14, scale: 0.88 },
  { id: "p2", leftPct: 30, bottomPx: 12, delayMs: 700, rotateDeg: 8, scale: 0.96 },
  { id: "p3", leftPct: 45, bottomPx: 6, delayMs: 1080, rotateDeg: 16, scale: 1.0 },
  { id: "p4", leftPct: 62, bottomPx: 11, delayMs: 1680, rotateDeg: 10, scale: 0.94 },
  { id: "p5", leftPct: 78, bottomPx: 6, delayMs: 2050, rotateDeg: 15, scale: 0.86 },
];

const SPARKLE_TRAIL: readonly TrailMark[] = [
  { id: "s1", leftPct: 24, bottomPx: 58, delayMs: 520, rotateDeg: -10, scale: 0.85 },
  { id: "s2", leftPct: 47, bottomPx: 98, delayMs: 1160, rotateDeg: 12, scale: 1.15 },
  { id: "s3", leftPct: 55, bottomPx: 80, delayMs: 1360, rotateDeg: -8, scale: 0.95 },
  { id: "s4", leftPct: 72, bottomPx: 62, delayMs: 1860, rotateDeg: 14, scale: 0.85 },
];

const RICO_OVERLAY_STYLES = `
@keyframes rico-cameo-track {
  0% {
    transform: translate3d(-184px, 0, 0);
    opacity: 0;
  }
  7% {
    opacity: 1;
  }
  39% {
    transform: translate3d(calc(46% - 85px), 0, 0);
    opacity: 1;
  }
  58% {
    transform: translate3d(calc(54% - 85px), 0, 0);
    opacity: 1;
  }
  92% {
    opacity: 1;
  }
  100% {
    transform: translate3d(calc(100% + 28px), 0, 0);
    opacity: 0;
  }
}

@keyframes rico-cameo-hop {
  0%, 38% {
    transform: translateY(0) scale(1, 1) rotate(0deg);
  }
  41% {
    transform: translateY(3px) scale(1.04, 0.95) rotate(0.8deg);
  }
  47% {
    transform: translateY(-15px) scale(0.97, 1.04) rotate(-2.4deg);
  }
  52% {
    transform: translateY(-11px) scale(0.99, 1.02) rotate(-1.1deg);
  }
  56% {
    transform: translateY(2px) scale(1.04, 0.96) rotate(0.9deg);
  }
  61%, 100% {
    transform: translateY(0) scale(1, 1) rotate(0deg);
  }
}

@keyframes rico-cameo-bob {
  0%, 100% {
    transform: translateY(0px) rotate(-0.8deg);
  }
  50% {
    transform: translateY(-3px) rotate(1deg);
  }
}

@keyframes rico-cameo-frames {
  0% {
    transform: translate3d(0px, 0, 0);
  }
  100% {
    transform: translate3d(-${RICO_STRIP_WIDTH_PX}px, 0, 0);
  }
}

@keyframes rico-cameo-shadow {
  0%, 38% {
    transform: scale(1, 1);
    opacity: 1;
  }
  47% {
    transform: scale(0.76, 0.72);
    opacity: 0.52;
  }
  56% {
    transform: scale(1.06, 1.04);
    opacity: 1;
  }
  62%, 100% {
    transform: scale(1, 1);
    opacity: 1;
  }
}

@keyframes rico-cameo-meow {
  0%, 35% {
    opacity: 0;
    transform: translate(-50%, 10px) scale(0.68);
  }
  43% {
    opacity: 1;
    transform: translate(-50%, -2px) scale(1.05);
  }
  52% {
    opacity: 1;
    transform: translate(-50%, -6px) scale(1);
  }
  67% {
    opacity: 0.92;
    transform: translate(-50%, -12px) scale(0.98);
  }
  74%, 100% {
    opacity: 0;
    transform: translate(-50%, -18px) scale(0.88);
  }
}

@keyframes rico-cameo-pawprint {
  0% {
    opacity: 0;
    transform: scale(0.55);
  }
  16% {
    opacity: 0.72;
    transform: scale(1.04);
  }
  45% {
    opacity: 0.52;
    transform: scale(1);
  }
  100% {
    opacity: 0;
    transform: scale(0.86);
  }
}

@keyframes rico-cameo-sparkle {
  0% {
    opacity: 0;
    transform: translateY(6px) scale(0.45) rotate(0deg);
  }
  28% {
    opacity: 0.95;
    transform: translateY(-2px) scale(1.1) rotate(22deg);
  }
  70% {
    opacity: 0.65;
    transform: translateY(-12px) scale(0.92) rotate(48deg);
  }
  100% {
    opacity: 0;
    transform: translateY(-20px) scale(0.4) rotate(72deg);
  }
}

@keyframes rico-cameo-reduced-fade {
  0% {
    opacity: 0;
    transform: translate3d(calc(50% - 85px), 6px, 0);
  }
  16% {
    opacity: 1;
    transform: translate3d(calc(50% - 85px), 0, 0);
  }
  84% {
    opacity: 1;
    transform: translate3d(calc(50% - 85px), 0, 0);
  }
  100% {
    opacity: 0;
    transform: translate3d(calc(50% - 85px), 3px, 0);
  }
}

.rico-cameo-mover {
  animation: rico-cameo-track ${RICO_WALK_DURATION_MS}ms linear both;
  will-change: transform, opacity;
}

.rico-cameo-hopper {
  animation: rico-cameo-hop ${RICO_WALK_DURATION_MS}ms ease-in-out both;
  transform-origin: 50% 90%;
  will-change: transform;
}

.rico-cameo-body-bob {
  animation: rico-cameo-bob 240ms ease-in-out infinite;
  transform-origin: 50% 85%;
  will-change: transform;
}

.rico-cameo-sprite-strip {
  animation: rico-cameo-frames 440ms steps(${RICO_FRAME_COUNT}, end) infinite;
  will-change: transform;
}

.rico-cameo-ground-shadow {
  animation: rico-cameo-shadow ${RICO_WALK_DURATION_MS}ms ease-in-out both;
  transform-box: view-box;
  transform-origin: 85px 10px;
}

.rico-cameo-meow-pill {
  animation: rico-cameo-meow ${RICO_WALK_DURATION_MS}ms ease-out both;
  will-change: transform, opacity;
}

.rico-cameo-pawprint-mark {
  opacity: 0;
  animation: rico-cameo-pawprint 950ms ease-out both;
}

.rico-cameo-sparkle-mark {
  opacity: 0;
  animation: rico-cameo-sparkle 860ms ease-out both;
}

@media (prefers-reduced-motion: reduce) {
  .rico-cameo-mover {
    animation: rico-cameo-reduced-fade ${RICO_WALK_DURATION_MS}ms ease-in-out both;
  }

  .rico-cameo-hopper,
  .rico-cameo-body-bob,
  .rico-cameo-sprite-strip,
  .rico-cameo-ground-shadow {
    animation: none;
  }

  .rico-cameo-pawprint-mark,
  .rico-cameo-sparkle-mark {
    display: none;
  }
}
`;

/**
 * Faithful Golden Shell NY12 British Shorthair ("Rico", modeled directly after
 * jiaxux.ing/rico/) animated 4-frame walking cameo overlay.
 *
 * Triggered by incrementing `triggerId` (e.g. typing `/gato` in Session Chat).
 * Completely pointer-events-none and self-cleaning after `RICO_WALK_DURATION_MS`.
 */
export function RicoWalkOverlay({
  triggerId,
  onComplete,
}: RicoWalkOverlayProps) {
  const [completedTriggerId, setCompletedTriggerId] = useState<number>(0);
  const onCompleteRef = useRef(onComplete);
  onCompleteRef.current = onComplete;

  useEffect(() => {
    preloadRicoSprite();
  }, []);

  useEffect(() => {
    setCompletedTriggerId(0);
    if (triggerId <= 0) {
      return;
    }

    const timerId = window.setTimeout(() => {
      setCompletedTriggerId(triggerId);
      onCompleteRef.current?.();
    }, RICO_WALK_DURATION_MS);

    return () => {
      window.clearTimeout(timerId);
    };
  }, [triggerId]);

  const isVisible = triggerId > 0 && completedTriggerId !== triggerId;

  if (!isVisible) {
    return null;
  }

  return (
    <div
      data-testid="rico-walk-overlay"
      role="status"
      aria-live="polite"
      aria-label="Rico the golden shell NY12 British Shorthair cat trotting across the screen"
      className="pointer-events-none select-none absolute inset-x-0 bottom-20 z-40 h-[172px] overflow-hidden"
    >
      <style>{RICO_OVERLAY_STYLES}</style>

      <div key={triggerId} className="relative h-full w-full">
        {/* Soft golden pawprint trail left behind Rico's trot */}
        {PAWPRINT_TRAIL.map((mark) => (
          <span
            key={mark.id}
            aria-hidden="true"
            className="rico-cameo-pawprint-mark absolute"
            style={{
              left: `${mark.leftPct}%`,
              bottom: `${mark.bottomPx}px`,
              animationDelay: `${mark.delayMs}ms`,
            }}
          >
            <svg
              width={18 * mark.scale}
              height={16 * mark.scale}
              viewBox="0 0 24 22"
              fill="none"
              style={{ transform: `rotate(${mark.rotateDeg}deg)` }}
            >
              {/* Main NY12 golden-cocoa paw pad */}
              <ellipse cx="12" cy="14.6" rx="4.7" ry="3.7" fill="#E8B05C" fillOpacity="0.84" />
              <ellipse cx="12" cy="14.9" rx="2.7" ry="2.0" fill="#7D4F2B" fillOpacity="0.36" />
              {/* Four plump toe beans */}
              <circle cx="6.2" cy="9.8" r="2.0" fill="#E8B05C" fillOpacity="0.82" />
              <circle cx="9.9" cy="6.9" r="2.1" fill="#F3C97A" fillOpacity="0.88" />
              <circle cx="14.1" cy="6.9" r="2.1" fill="#F3C97A" fillOpacity="0.88" />
              <circle cx="17.8" cy="9.8" r="2.0" fill="#E8B05C" fillOpacity="0.82" />
            </svg>
          </span>
        ))}

        {/* Twinkling warm golden sparkles along Rico's path */}
        {SPARKLE_TRAIL.map((spark) => (
          <span
            key={spark.id}
            aria-hidden="true"
            className="rico-cameo-sparkle-mark absolute"
            style={{
              left: `${spark.leftPct}%`,
              bottom: `${spark.bottomPx}px`,
              animationDelay: `${spark.delayMs}ms`,
            }}
          >
            <svg
              width={14 * spark.scale}
              height={14 * spark.scale}
              viewBox="0 0 16 16"
              fill="none"
            >
              <path
                d="M8 0.8L9.65 6.35L15.2 8L9.65 9.65L8 15.2L6.35 9.65L0.8 8L6.35 6.35L8 0.8Z"
                fill="#F3C97A"
              />
              <path
                d="M8 3.2L9 7L12.8 8L9 9L8 12.8L7 9L3.2 8L7 7L8 3.2Z"
                fill="#FFF8E7"
              />
            </svg>
          </span>
        ))}

        {/* Full-width mover so percentage translate3d smoothly spans any pane width */}
        <div className="rico-cameo-mover absolute bottom-1 left-0 w-full">
          <div
            className="relative"
            style={{ width: `${RICO_FRAME_WIDTH_PX}px`, height: `${RICO_FRAME_HEIGHT_PX + 6}px` }}
          >
            {/* Liquid Glass floating "meow ✦" puff during Rico's happy mid-stride hop */}
            <div
              aria-hidden="true"
              className="rico-cameo-meow-pill absolute left-[76%] -top-5 flex items-center gap-1 whitespace-nowrap rounded-full px-2.5 py-0.5 text-[11px] font-medium tracking-tight"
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
              <span>meow</span>
              <span style={{ color: "#E8B05C" }}>✦</span>
              {/* Dainty floating thought-tail dot */}
              <span
                className="absolute -bottom-1.5 left-4 h-1.5 w-1.5 rounded-full"
                style={{
                  background: "var(--glass-menu-bg, rgba(42, 42, 54, 0.86))",
                  border: "1px solid var(--glass-rim-top, rgba(255, 255, 255, 0.22))",
                }}
              />
            </div>

            {/* Soft contact ground shadow */}
            <svg
              aria-hidden="true"
              width={RICO_FRAME_WIDTH_PX}
              height="18"
              viewBox={`0 0 ${RICO_FRAME_WIDTH_PX} 18`}
              fill="none"
              className="absolute bottom-0 left-0"
            >
              <ellipse
                className="rico-cameo-ground-shadow"
                cx="88"
                cy="10"
                rx="54"
                ry="5.5"
                fill="#1D150E"
                fillOpacity="0.24"
              />
            </svg>

            {/* Real Rico 4-frame walking sprite viewport */}
            <div className="rico-cameo-hopper relative">
              <div className="rico-cameo-body-bob">
                <div
                  className="overflow-hidden"
                  style={{
                    width: `${RICO_FRAME_WIDTH_PX}px`,
                    height: `${RICO_FRAME_HEIGHT_PX}px`,
                    filter: "drop-shadow(0 4px 8px rgba(24, 17, 10, 0.22))",
                  }}
                >
                  <img
                    data-testid="rico-walk-sprite"
                    src={RICO_SPRITE_SRC}
                    alt=""
                    aria-hidden="true"
                    draggable={false}
                    decoding="sync"
                    loading="eager"
                    className="rico-cameo-sprite-strip block select-none"
                    style={{
                      width: `${RICO_STRIP_WIDTH_PX}px`,
                      height: `${RICO_FRAME_HEIGHT_PX}px`,
                      maxWidth: "none",
                    }}
                  />
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

export default RicoWalkOverlay;
