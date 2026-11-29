import { useEffect, useId, useRef, useState } from "react";

/** Total duration of one Rico cameo walk-across animation in milliseconds. */
export const RICO_WALK_DURATION_MS = 2750;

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
  { id: "s1", leftPct: 24, bottomPx: 54, delayMs: 520, rotateDeg: -10, scale: 0.85 },
  { id: "s2", leftPct: 47, bottomPx: 92, delayMs: 1160, rotateDeg: 12, scale: 1.15 },
  { id: "s3", leftPct: 55, bottomPx: 76, delayMs: 1360, rotateDeg: -8, scale: 0.95 },
  { id: "s4", leftPct: 72, bottomPx: 58, delayMs: 1860, rotateDeg: 14, scale: 0.85 },
];

const RICO_OVERLAY_STYLES = `
@keyframes rico-cameo-track {
  0% {
    transform: translate3d(-160px, 0, 0);
    opacity: 0;
  }
  7% {
    opacity: 1;
  }
  39% {
    transform: translate3d(calc(46% - 71px), 0, 0);
    opacity: 1;
  }
  58% {
    transform: translate3d(calc(54% - 71px), 0, 0);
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
    transform: translateY(3px) scale(1.06, 0.93) rotate(1deg);
  }
  47% {
    transform: translateY(-16px) scale(0.96, 1.05) rotate(-3.2deg);
  }
  52% {
    transform: translateY(-12px) scale(0.98, 1.03) rotate(-1.5deg);
  }
  56% {
    transform: translateY(2px) scale(1.05, 0.94) rotate(1.2deg);
  }
  61%, 100% {
    transform: translateY(0) scale(1, 1) rotate(0deg);
  }
}

@keyframes rico-cameo-bob {
  0%, 100% {
    transform: translateY(0px) rotate(-1.4deg);
  }
  50% {
    transform: translateY(-4.5px) rotate(1.6deg);
  }
}

@keyframes rico-cameo-head-nod {
  0%, 100% {
    transform: translateY(0px) rotate(-1.5deg);
  }
  50% {
    transform: translateY(-1.8px) rotate(2.4deg);
  }
}

@keyframes rico-cameo-tail-wag {
  0%, 100% {
    transform: rotate(-10deg);
  }
  50% {
    transform: rotate(13deg);
  }
}

@keyframes rico-cameo-ear-l {
  0%, 100% {
    transform: rotate(0deg);
  }
  50% {
    transform: rotate(-5.5deg);
  }
}

@keyframes rico-cameo-ear-r {
  0%, 100% {
    transform: rotate(0deg);
  }
  50% {
    transform: rotate(5.5deg);
  }
}

@keyframes rico-cameo-paw-a {
  0%, 100% {
    transform: rotate(-17deg) translateY(0px);
  }
  25% {
    transform: rotate(0deg) translateY(-4.5px);
  }
  50% {
    transform: rotate(17deg) translateY(0px);
  }
  75% {
    transform: rotate(0deg) translateY(1px);
  }
}

@keyframes rico-cameo-paw-b {
  0%, 100% {
    transform: rotate(17deg) translateY(0px);
  }
  25% {
    transform: rotate(0deg) translateY(1px);
  }
  50% {
    transform: rotate(-17deg) translateY(0px);
  }
  75% {
    transform: rotate(0deg) translateY(-4.5px);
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

@keyframes rico-cameo-eyes-open {
  0%, 18%, 23%, 40%, 59%, 77%, 82%, 100% {
    opacity: 1;
  }
  20%, 21%, 79%, 80% {
    opacity: 0;
  }
  42%, 57% {
    opacity: 0;
  }
}

@keyframes rico-cameo-eyes-happy {
  0%, 40%, 59%, 100% {
    opacity: 0;
  }
  42%, 57% {
    opacity: 1;
  }
}

@keyframes rico-cameo-eyes-blink {
  0%, 18%, 23%, 77%, 82%, 100% {
    opacity: 0;
  }
  20%, 21%, 79%, 80% {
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
    transform: translate3d(calc(50% - 71px), 6px, 0);
  }
  16% {
    opacity: 1;
    transform: translate3d(calc(50% - 71px), 0, 0);
  }
  84% {
    opacity: 1;
    transform: translate3d(calc(50% - 71px), 0, 0);
  }
  100% {
    opacity: 0;
    transform: translate3d(calc(50% - 71px), 3px, 0);
  }
}

.rico-cameo-mover {
  animation: rico-cameo-track ${RICO_WALK_DURATION_MS}ms linear both;
  will-change: transform, opacity;
}

.rico-cameo-hopper {
  animation: rico-cameo-hop ${RICO_WALK_DURATION_MS}ms ease-in-out both;
  transform-box: view-box;
  transform-origin: 72px 104px;
  will-change: transform;
}

.rico-cameo-body-bob {
  animation: rico-cameo-bob 300ms ease-in-out infinite;
  transform-box: view-box;
  transform-origin: 76px 76px;
}

.rico-cameo-head {
  animation: rico-cameo-head-nod 300ms ease-in-out infinite;
  transform-box: view-box;
  transform-origin: 102px 62px;
}

.rico-cameo-tail {
  animation: rico-cameo-tail-wag 340ms ease-in-out infinite;
  transform-box: view-box;
  transform-origin: 41px 70px;
}

.rico-cameo-ear-left {
  animation: rico-cameo-ear-l 460ms ease-in-out infinite;
  transform-box: view-box;
  transform-origin: 91px 28px;
}

.rico-cameo-ear-right {
  animation: rico-cameo-ear-r 460ms ease-in-out infinite;
  transform-box: view-box;
  transform-origin: 125px 28px;
}

.rico-cameo-paw-pair-a {
  animation: rico-cameo-paw-a 300ms ease-in-out infinite;
  transform-box: view-box;
}

.rico-cameo-paw-pair-b {
  animation: rico-cameo-paw-b 300ms ease-in-out infinite;
  transform-box: view-box;
}

.rico-cameo-ground-shadow {
  animation: rico-cameo-shadow ${RICO_WALK_DURATION_MS}ms ease-in-out both;
  transform-box: view-box;
  transform-origin: 78px 115px;
}

.rico-cameo-eyes-open-layer {
  animation: rico-cameo-eyes-open ${RICO_WALK_DURATION_MS}ms linear both;
}

.rico-cameo-eyes-happy-layer {
  animation: rico-cameo-eyes-happy ${RICO_WALK_DURATION_MS}ms linear both;
}

.rico-cameo-eyes-blink-layer {
  animation: rico-cameo-eyes-blink ${RICO_WALK_DURATION_MS}ms linear both;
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
  .rico-cameo-head,
  .rico-cameo-tail,
  .rico-cameo-ear-left,
  .rico-cameo-ear-right,
  .rico-cameo-paw-pair-a,
  .rico-cameo-paw-pair-b,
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
 * Adorable Golden Shell NY12 British Shorthair ("Rico") animated cameo overlay.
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

  const rawId = useId();
  const idPrefix = rawId.replace(/[^a-zA-Z0-9_-]/g, "");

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
        {/* Soft golden pawprint trail left behind Rico's chubby trot */}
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
          <div className="relative h-[112px] w-[142px]">
            {/* Liquid Glass floating "meow ✦" puff during Rico's happy mid-stride hop */}
            <div
              aria-hidden="true"
              className="rico-cameo-meow-pill absolute left-[76%] -top-7 flex items-center gap-1 whitespace-nowrap rounded-full px-2.5 py-0.5 text-[11px] font-medium tracking-tight"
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

            {/* Rico — Golden Shell NY12 British Shorthair (plump & cobby!) */}
            <svg
              aria-hidden="true"
              width="142"
              height="110"
              viewBox="0 0 160 124"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              style={{
                filter: "drop-shadow(0 4px 8px rgba(24, 17, 10, 0.2))",
              }}
            >
              <defs>
                {/* Clip path for plump cobby body so shell shading & ruff stay silky clean */}
                <clipPath id={`${idPrefix}-body-clip`}>
                  <path d="M 33 77 C 32 54, 49 45, 76 46 C 101 47, 117 58, 118 78 C 119 98, 102 106, 75 106 C 48 106, 34 97, 33 77 Z" />
                </clipPath>

                {/* Clip path for round apple-cheek head */}
                <clipPath id={`${idPrefix}-head-clip`}>
                  <path d="M 110 20 C 129 20, 143 32, 144.5 49.5 C 145.5 64.5, 134 76, 111 76.5 C 88 77, 74.5 65, 75.5 49.5 C 76.5 32, 91 20, 110 20 Z" />
                </clipPath>

                {/* Creamy-ivory pearl NY12 undercoat for plump chubby body */}
                <radialGradient
                  id={`${idPrefix}-body-cream`}
                  cx="55%"
                  cy="72%"
                  r="64%"
                >
                  <stop offset="0%" stopColor="#FFFBF2" />
                  <stop offset="56%" stopColor="#FFF2DC" />
                  <stop offset="86%" stopColor="#F8DFB8" />
                  <stop offset="100%" stopColor="#EECA98" />
                </radialGradient>

                {/* Golden-apricot shell tipping along plump back ridge */}
                <linearGradient
                  id={`${idPrefix}-back-shell`}
                  x1="50%"
                  y1="0%"
                  x2="50%"
                  y2="100%"
                >
                  <stop offset="0%" stopColor="#D9933B" stopOpacity="0.96" />
                  <stop offset="38%" stopColor="#E8B05C" stopOpacity="0.88" />
                  <stop offset="72%" stopColor="#F3C97A" stopOpacity="0.48" />
                  <stop offset="100%" stopColor="#FDEBD0" stopOpacity="0" />
                </linearGradient>

                {/* Creamy-ivory NY12 head base with plush warmth */}
                <radialGradient
                  id={`${idPrefix}-head-cream`}
                  cx="52%"
                  cy="68%"
                  r="62%"
                >
                  <stop offset="0%" stopColor="#FFFDF7" />
                  <stop offset="58%" stopColor="#FFF6E5" />
                  <stop offset="86%" stopColor="#FBE6C6" />
                  <stop offset="100%" stopColor="#F0CD9C" />
                </radialGradient>

                {/* Golden shell tipping veil across forehead, crown & plush outer cheeks */}
                <radialGradient
                  id={`${idPrefix}-head-shell`}
                  cx="50%"
                  cy="18%"
                  r="72%"
                >
                  <stop offset="0%" stopColor="#D9933B" stopOpacity="0.95" />
                  <stop offset="40%" stopColor="#E8B05C" stopOpacity="0.84" />
                  <stop offset="72%" stopColor="#F3C97A" stopOpacity="0.46" />
                  <stop offset="100%" stopColor="#FFF7E8" stopOpacity="0" />
                </radialGradient>

                {/* Fluffy tail gradient: creamy base -> warm golden-apricot shell tip */}
                <linearGradient
                  id={`${idPrefix}-tail-grad`}
                  x1="82%"
                  y1="92%"
                  x2="20%"
                  y2="8%"
                >
                  <stop offset="0%" stopColor="#FDEBD0" />
                  <stop offset="42%" stopColor="#F3C97A" />
                  <stop offset="76%" stopColor="#E8B05C" />
                  <stop offset="100%" stopColor="#D9933B" />
                </linearGradient>

                {/* Rounded ear outer coat gradient */}
                <linearGradient
                  id={`${idPrefix}-ear-grad`}
                  x1="50%"
                  y1="0%"
                  x2="50%"
                  y2="100%"
                >
                  <stop offset="0%" stopColor="#D9933B" />
                  <stop offset="60%" stopColor="#E8B05C" />
                  <stop offset="100%" stopColor="#F3C97A" />
                </linearGradient>

                {/* Luminous NY12 emerald-green eye iris */}
                <radialGradient
                  id={`${idPrefix}-eye-emerald`}
                  cx="42%"
                  cy="38%"
                  r="64%"
                >
                  <stop offset="0%" stopColor="#62CA9E" />
                  <stop offset="46%" stopColor="#4FB286" />
                  <stop offset="82%" stopColor="#2E8B67" />
                  <stop offset="100%" stopColor="#1A5A42" />
                </radialGradient>

                {/* Plump stubby paw ivory gradient */}
                <linearGradient
                  id={`${idPrefix}-paw-front`}
                  x1="50%"
                  y1="0%"
                  x2="50%"
                  y2="100%"
                >
                  <stop offset="0%" stopColor="#F8DCB0" />
                  <stop offset="42%" stopColor="#FDEBD0" />
                  <stop offset="100%" stopColor="#FFF9EE" />
                </linearGradient>

                {/* Soft shaded ivory for far-side stubby legs */}
                <linearGradient
                  id={`${idPrefix}-paw-far`}
                  x1="50%"
                  y1="0%"
                  x2="50%"
                  y2="100%"
                >
                  <stop offset="0%" stopColor="#EAC694" />
                  <stop offset="55%" stopColor="#F4DCB8" />
                  <stop offset="100%" stopColor="#F9EAD0" />
                </linearGradient>
              </defs>

              {/* Soft contact ground shadow (inherently translucent so reduced-motion stays soft) */}
              <ellipse
                className="rico-cameo-ground-shadow"
                cx="78"
                cy="115"
                rx="46"
                ry="5.5"
                fill="#1D150E"
                fillOpacity="0.22"
              />

              {/* Hop wrapper (joyful mid-stride jump + squash/stretch) */}
              <g className="rico-cameo-hopper">
                {/* Bouncy chubby trot wrapper */}
                <g className="rico-cameo-body-bob">
                  {/* Fluffy golden-tipped British Shorthair tail */}
                  <g className="rico-cameo-tail">
                    <path
                      d="M 41 77 C 20 78, 7.5 61, 10 42.5 C 11.5 29, 21.5 20.5, 31 24.5 C 38.5 27.8, 37.5 39, 31 44 C 26 47.8, 25 55, 31.5 60 C 35.5 63, 40.5 63, 45 62 Z"
                      fill={`url(#${idPrefix}-tail-grad)`}
                      stroke="#8D633B"
                      strokeWidth="1.45"
                      strokeLinejoin="round"
                    />
                    {/* Soft cream highlight sheen on plush tail curl */}
                    <path
                      d="M 16.5 46 C 15.8 36.5, 21 30, 27 30.2"
                      stroke="#FFF9EE"
                      strokeWidth="2.3"
                      strokeLinecap="round"
                      strokeOpacity="0.48"
                    />
                  </g>

                  {/* Far-side back stubby paw (Gait B) */}
                  <g
                    className="rico-cameo-paw-pair-b"
                    style={{ transformOrigin: "55px 92px" }}
                  >
                    <path
                      d="M 48.5 89 C 48 97, 48.5 103.5, 50 108.5 C 51.4 112.4, 62 112.4, 63 108.2 C 63.6 105.2, 61.2 102.5, 60.5 98 L 60 89 Z"
                      fill={`url(#${idPrefix}-paw-far)`}
                      stroke="#8D633B"
                      strokeWidth="1.35"
                      strokeLinejoin="round"
                    />
                    {/* Tiny chocolate NY12 paw pad peek */}
                    <ellipse cx="55.2" cy="110.2" rx="3.4" ry="1.35" fill="#4A3228" />
                  </g>

                  {/* Far-side front stubby paw (Gait A) */}
                  <g
                    className="rico-cameo-paw-pair-a"
                    style={{ transformOrigin: "101px 92px" }}
                  >
                    <path
                      d="M 95.5 89 C 95.5 97, 96 103.5, 97.5 108.4 C 98.8 112.2, 109.2 112.2, 110.2 108.2 C 110.8 105.4, 108.5 102.5, 107.6 98 L 106.5 89 Z"
                      fill={`url(#${idPrefix}-paw-far)`}
                      stroke="#8D633B"
                      strokeWidth="1.35"
                      strokeLinejoin="round"
                    />
                    <ellipse cx="102.8" cy="110.1" rx="3.3" ry="1.35" fill="#4A3228" />
                  </g>

                  {/* Plump cobby slightly-fat British Shorthair torso */}
                  <path
                    d="M 33 77 C 32 54, 49 45, 76 46 C 101 47, 117 58, 118 78 C 119 98, 102 106, 75 106 C 48 106, 34 97, 33 77 Z"
                    fill={`url(#${idPrefix}-body-cream)`}
                  />

                  {/* Clipped NY12 coat details inside body so every edge is buttery clean */}
                  <g clipPath={`url(#${idPrefix}-body-clip)`}>
                    {/* Golden-apricot shell tipping along plump back ridge */}
                    <path
                      d="M 31 71 C 34 51, 52 45, 76 45.5 C 98 46, 114 54, 119 70 C 106 76, 90 78, 74 78 C 56 78, 42 75, 31 71 Z"
                      fill={`url(#${idPrefix}-back-shell)`}
                    />
                    {/* Subtle warm golden shell whisper streaks along upper back */}
                    <path
                      d="M 54 51 Q 63 55.5 61 63 M 68 49.5 Q 76 54 75 61.5 M 82 50.5 Q 90 55 88 62.5"
                      stroke="#C98332"
                      strokeWidth="2.1"
                      strokeLinecap="round"
                      strokeOpacity="0.34"
                    />
                    {/* Extra plush creamy-pearl low chubby tummy highlight */}
                    <ellipse
                      cx="76"
                      cy="95"
                      rx="31"
                      ry="11"
                      fill="#FFFDF7"
                      fillOpacity="0.88"
                    />
                    {/* Soft creamy chest ruff under chin */}
                    <ellipse
                      cx="108"
                      cy="86"
                      rx="14"
                      ry="13"
                      fill="#FFFBF2"
                    />
                  </g>

                  {/* Torso silky outer contour */}
                  <path
                    d="M 33 77 C 32 54, 49 45, 76 46 C 101 47, 117 58, 118 78 C 119 98, 102 106, 75 106 C 48 106, 34 97, 33 77 Z"
                    fill="none"
                    stroke="#8D633B"
                    strokeWidth="1.5"
                    strokeLinejoin="round"
                  />

                  {/* Near-side back stubby paw (Gait A) — soft plush haunch + rounded little foot */}
                  <g
                    className="rico-cameo-paw-pair-a"
                    style={{ transformOrigin: "48px 90px" }}
                  >
                    <path
                      d="M 41 88 C 40.5 96, 41.2 103.5, 43 108.8 C 44.4 113, 55.8 113, 57 108.5 C 57.6 105.6, 55.2 103, 54.4 98.5 C 53.8 95, 53.6 91, 53.6 88"
                      fill={`url(#${idPrefix}-paw-front)`}
                      stroke="#8D633B"
                      strokeWidth="1.45"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                    {/* Cute dark-chocolate NY12 paw pad & plump toe dividers */}
                    <ellipse cx="49.5" cy="110.7" rx="3.9" ry="1.45" fill="#4A3228" />
                    <path
                      d="M 49.4 108.2 L 49.4 110.6 M 53.2 108.2 L 53.2 110.4"
                      stroke="#9A7049"
                      strokeWidth="1.05"
                      strokeLinecap="round"
                    />
                  </g>

                  {/* Near-side front stubby paw (Gait B) — chunky British Shorthair front foot */}
                  <g
                    className="rico-cameo-paw-pair-b"
                    style={{ transformOrigin: "93px 91px" }}
                  >
                    <path
                      d="M 86.5 89 C 86.5 96.5, 87 103.5, 88.8 108.8 C 90.2 113, 101.6 113, 102.8 108.5 C 103.4 105.6, 101 103, 100.2 98.5 C 99.6 95, 99.4 91.5, 99.2 89"
                      fill={`url(#${idPrefix}-paw-front)`}
                      stroke="#8D633B"
                      strokeWidth="1.45"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                    <ellipse cx="95.4" cy="110.7" rx="3.9" ry="1.45" fill="#4A3228" />
                    <path
                      d="M 95.2 108.2 L 95.2 110.6 M 99 108.2 L 99 110.4"
                      stroke="#9A7049"
                      strokeWidth="1.05"
                      strokeLinecap="round"
                    />
                  </g>

                  {/* Iconic Round Chubby British Shorthair Head */}
                  <g className="rico-cameo-head">
                    {/* Left compact rounded British Shorthair ear */}
                    <g className="rico-cameo-ear-left">
                      <path
                        d="M 82.5 34.5 C 78.5 23, 80 12.2, 86.5 11.8 C 92.2 11.4, 98.5 19, 101 26.5 Z"
                        fill={`url(#${idPrefix}-ear-grad)`}
                        stroke="#8D633B"
                        strokeWidth="1.45"
                        strokeLinejoin="round"
                      />
                      {/* Tiny dark ear-tip tuft (nod to rico-icon.png) */}
                      <path
                        d="M 83.6 13.4 L 84.8 10.1 L 87.8 12.6 Z"
                        fill="#5C3F2C"
                      />
                      {/* Soft peach-pink inner ear */}
                      <path
                        d="M 85.4 30.2 C 83.6 23, 84.5 16.6, 88 16.4 C 91.2 16.2, 95 21, 96.6 26.2 Z"
                        fill="#E6AAA6"
                      />
                    </g>

                    {/* Right compact rounded British Shorthair ear */}
                    <g className="rico-cameo-ear-right">
                      <path
                        d="M 118 26.5 C 121 19, 127.8 11.6, 133.5 12.8 C 139 14, 139.2 24.5, 135 35.2 Z"
                        fill={`url(#${idPrefix}-ear-grad)`}
                        stroke="#8D633B"
                        strokeWidth="1.45"
                        strokeLinejoin="round"
                      />
                      <path
                        d="M 132.2 13.2 L 135.6 10.6 L 135.8 14.5 Z"
                        fill="#5C3F2C"
                      />
                      <path
                        d="M 122.4 26.5 C 124.2 21, 128.4 16.6, 131.6 17.3 C 134.5 18, 134.4 24.2, 132.2 31 Z"
                        fill="#E6AAA6"
                      />
                    </g>

                    {/* Wide plush apple-cheek round head silhouette */}
                    <path
                      d="M 110 20 C 129 20, 143 32, 144.5 49.5 C 145.5 64.5, 134 76, 111 76.5 C 88 77, 74.5 65, 75.5 49.5 C 76.5 32, 91 20, 110 20 Z"
                      fill={`url(#${idPrefix}-head-cream)`}
                    />

                    {/* Clipped golden-apricot shell tipping across crown & outer plush cheeks */}
                    <g clipPath={`url(#${idPrefix}-head-clip)`}>
                      <path
                        d="M 110 19 C 131 19, 146 31, 146 53 C 137 54, 129 45, 110 45 C 91 45, 83 54, 74 53 C 74 31, 89 19, 110 19 Z"
                        fill={`url(#${idPrefix}-head-shell)`}
                      />
                      {/* Soft warm golden blush along outer lower cheeks (British Shorthair jowls!) */}
                      <ellipse cx="78" cy="57" rx="9" ry="11" fill="#F3C97A" fillOpacity="0.34" />
                      <ellipse cx="142" cy="57" rx="9" ry="11" fill="#F3C97A" fillOpacity="0.34" />
                    </g>

                    {/* Head silky outer contour */}
                    <path
                      d="M 110 20 C 129 20, 143 32, 144.5 49.5 C 145.5 64.5, 134 76, 111 76.5 C 88 77, 74.5 65, 75.5 49.5 C 76.5 32, 91 20, 110 20 Z"
                      fill="none"
                      stroke="#8D633B"
                      strokeWidth="1.5"
                      strokeLinejoin="round"
                    />

                    {/* Subtle golden forehead M-tabby whisper (NY12 signature) */}
                    <path
                      d="M 103.5 25.5 Q 105 31 103.5 35 M 110.5 23.5 L 110.5 34 M 117.5 25.5 Q 116 31 117.5 35"
                      stroke="#C98332"
                      strokeWidth="2.1"
                      strokeLinecap="round"
                      strokeOpacity="0.62"
                    />

                    {/* Subtle golden cheek-edge wisps */}
                    <path
                      d="M 79.5 49.5 Q 84.5 48.2 88.5 50.5 M 140.5 49.5 Q 135.5 48.2 131.5 50.5"
                      stroke="#D9933B"
                      strokeWidth="1.75"
                      strokeLinecap="round"
                      strokeOpacity="0.54"
                    />

                    {/* Adorable creamy-ivory eyebrow dots (matching rico-icon.png!) */}
                    <ellipse cx="101" cy="36" rx="2.7" ry="1.85" transform="rotate(-12 101 36)" fill="#FFFDF7" />
                    <ellipse cx="121.5" cy="36" rx="2.7" ry="1.85" transform="rotate(12 121.5 36)" fill="#FFFDF7" />

                    {/* Luminous creamy NY12 "spectacle" glow around eyes */}
                    <ellipse cx="99.5" cy="48.5" rx="9.8" ry="9.0" fill="#FFFBF2" fillOpacity="0.78" />
                    <ellipse cx="123.5" cy="48.5" rx="9.4" ry="9.0" fill="#FFFBF2" fillOpacity="0.78" />

                    {/* Plush creamy muzzle pillows */}
                    <ellipse cx="107" cy="60" rx="8.0" ry="5.6" fill="#FFFDF8" />
                    <ellipse cx="118" cy="60" rx="7.8" ry="5.6" fill="#FFFDF8" />

                    {/* Soft rosy British Shorthair cheek blushes */}
                    <ellipse cx="89" cy="58" rx="5.4" ry="3.2" fill="#F29B93" fillOpacity="0.36" />
                    <ellipse cx="134" cy="58" rx="5.0" ry="3.2" fill="#F29B93" fillOpacity="0.36" />

                    {/* Open sparkling emerald-green NY12 eyes */}
                    <g className="rico-cameo-eyes-open-layer">
                      {/* Left eye */}
                      <ellipse
                        cx="99.5"
                        cy="48.5"
                        rx="7.3"
                        ry="7.5"
                        fill={`url(#${idPrefix}-eye-emerald)`}
                        stroke="#23212E"
                        strokeWidth="1.65"
                      />
                      <ellipse cx="100" cy="48.8" rx="4.2" ry="4.5" fill="#141820" />
                      <circle cx="97.1" cy="45.6" r="2.25" fill="#FFFFFF" />
                      <circle cx="102.5" cy="51.6" r="0.95" fill="#FFFFFF" fillOpacity="0.92" />

                      {/* Right eye */}
                      <ellipse
                        cx="123.5"
                        cy="48.5"
                        rx="6.9"
                        ry="7.5"
                        fill={`url(#${idPrefix}-eye-emerald)`}
                        stroke="#23212E"
                        strokeWidth="1.65"
                      />
                      <ellipse cx="123.8" cy="48.8" rx="4.0" ry="4.5" fill="#141820" />
                      <circle cx="121.1" cy="45.6" r="2.15" fill="#FFFFFF" />
                      <circle cx="126.2" cy="51.6" r="0.9" fill="#FFFFFF" fillOpacity="0.92" />
                    </g>

                    {/* Quick soft natural blink layer */}
                    <g className="rico-cameo-eyes-blink-layer">
                      <path
                        d="M 92.8 49 Q 99.5 52.2 106.2 49"
                        stroke="#23212E"
                        strokeWidth="2.1"
                        strokeLinecap="round"
                      />
                      <path
                        d="M 117.2 49 Q 123.5 52.2 129.8 49"
                        stroke="#23212E"
                        strokeWidth="2.1"
                        strokeLinecap="round"
                      />
                    </g>

                    {/* Joyful happy-squint eyes (^ ^) during Rico's mid-stride hop */}
                    <g className="rico-cameo-eyes-happy-layer">
                      <path
                        d="M 93 50 Q 99.5 42.2 106 50"
                        stroke="#23212E"
                        strokeWidth="2.45"
                        strokeLinecap="round"
                      />
                      <path
                        d="M 117.2 50 Q 123.5 42.2 129.8 50"
                        stroke="#23212E"
                        strokeWidth="2.45"
                        strokeLinecap="round"
                      />
                    </g>

                    {/* Brick-pink NY12 nose with crisp dark outline */}
                    <path
                      d="M 108.8 54.6 C 108.8 53.1, 116.2 53.1, 116.2 54.6 C 116.2 56.2, 113.8 58.5, 112.5 58.5 C 111.2 58.5, 108.8 56.2, 108.8 54.6 Z"
                      fill="#D9867B"
                      stroke="#3A2926"
                      strokeWidth="1.25"
                      strokeLinejoin="round"
                    />
                    <ellipse cx="111.4" cy="54.9" rx="1.2" ry="0.65" fill="#F2B4AA" />

                    {/* Sweet `:3` cat smile */}
                    <path
                      d="M 112.5 58.5 L 112.5 61.2 M 105.2 61.6 Q 109 66.2 112.5 61.2 Q 116 66.2 119.8 61.6"
                      stroke="#272230"
                      strokeWidth="1.75"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />

                    {/* Subtle chubby chin dimple (matching rico-icon.png!) */}
                    <path
                      d="M 108.2 69.5 Q 112.5 72.2 116.8 69.5"
                      stroke="#DFB88C"
                      strokeWidth="1.55"
                      strokeLinecap="round"
                    />

                    {/* Crisp fine whiskers (subtle warm outline + bright ivory so readable on light & dark themes) */}
                    <g strokeLinecap="round">
                      {/* Left whiskers */}
                      <path
                        d="M 93.5 57 Q 81.5 55.5 70.5 58 M 94 60.5 Q 81.5 61 71 64.5 M 95.5 63.5 Q 84.5 66 76 70"
                        stroke="#7D5734"
                        strokeWidth="2.2"
                        strokeOpacity="0.34"
                      />
                      <path
                        d="M 93.5 57 Q 81.5 55.5 70.5 58 M 94 60.5 Q 81.5 61 71 64.5 M 95.5 63.5 Q 84.5 66 76 70"
                        stroke="#FFFDF8"
                        strokeWidth="1.25"
                      />
                      {/* Right whiskers */}
                      <path
                        d="M 130.5 57 Q 142.5 55.5 153.5 58 M 130 60.5 Q 142.5 61 153 64.5 M 128.5 63.5 Q 139.5 66 148 70"
                        stroke="#7D5734"
                        strokeWidth="2.2"
                        strokeOpacity="0.34"
                      />
                      <path
                        d="M 130.5 57 Q 142.5 55.5 153.5 58 M 130 60.5 Q 142.5 61 153 64.5 M 128.5 63.5 Q 139.5 66 148 70"
                        stroke="#FFFDF8"
                        strokeWidth="1.25"
                      />
                    </g>
                  </g>
                </g>
              </g>
            </svg>
          </div>
        </div>
      </div>
    </div>
  );
}

export default RicoWalkOverlay;
