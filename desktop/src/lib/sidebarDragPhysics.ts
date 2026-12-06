/**
 * Pure, deterministic geometry and spring-layout physics helpers for
 * Gato Desktop's 120fps sidebar drag-and-drop reordering.
 *
 * Design invariants:
 * - Slot metrics (`DragSlotMetric`) are captured ONCE on drag activation from
 *   the unshifted DOM so CSS-transformed siblings NEVER cause layout-read jitter.
 * - All coordinate math is evaluated in the initial unshifted layout frame by
 *   adding `scrollDeltaY = currentScrollTop - initialScrollTop` to viewport Y.
 * - Variable-height items (multi-session workspace groups or cards with/without
 *   Line 3 `SessionResumeLine`) displace siblings by the dragged item's exact
 *   height + gap so landing positions are pixel-exact with ZERO overlap.
 */

export interface DragSlotMetric {
  id: string;
  top: number;
  height: number;
  bottom: number;
  centerY: number;
}

export interface ComputeDragTargetIndexParams {
  slots: readonly DragSlotMetric[];
  fromIndex: number;
  currentIndex: number;
  ghostCenterY: number;
  scrollDeltaY: number;
  hysteresisPx?: number;
}

function clampIndex(index: number, length: number): number {
  if (length <= 0) return 0;
  if (!Number.isFinite(index)) return 0;
  return Math.max(0, Math.min(length - 1, Math.trunc(index)));
}

/**
 * Exact top coordinate (in initial unshifted layout space) where the dragged
 * item at `fromIndex` lands when placed at `targetIndex`.
 *
 * - Moving up (`targetIndex < fromIndex`): occupies `slots[targetIndex].top`
 *   while intervening siblings shift down by the dragged item's stride.
 * - Moving down (`targetIndex > fromIndex`): intervening siblings shift up by
 *   the dragged item's stride, placing the dragged item flush with
 *   `slots[targetIndex].bottom - slots[fromIndex].height`.
 */
export function computeDraggedDestinationTop(
  slots: readonly DragSlotMetric[],
  fromIndex: number,
  targetIndex: number
): number {
  if (slots.length === 0) return 0;
  const from = clampIndex(fromIndex, slots.length);
  const target = clampIndex(targetIndex, slots.length);
  const dragged = slots[from]!;

  if (target === from) return dragged.top;
  if (target < from) return slots[target]!.top;
  return slots[target]!.bottom - dragged.height;
}

/**
 * Compute the discrete destination index for the dragged item given the ghost's
 * current viewport center Y and scroll delta since drag start.
 *
 * Evaluates monotonically increasing destination centers for every slot index
 * and applies subtle midpoint hysteresis (`hysteresisPx = 4`) so hovering right
 * on the seam between two items never flickers.
 */
export function computeDragTargetIndex({
  slots,
  fromIndex,
  currentIndex,
  ghostCenterY,
  scrollDeltaY,
  hysteresisPx = 4,
}: ComputeDragTargetIndexParams): number {
  const n = slots.length;
  if (n <= 1) return 0;

  const from = clampIndex(fromIndex, n);
  let target = clampIndex(currentIndex, n);
  const halfDraggedHeight = slots[from]!.height / 2;
  const effectiveY = ghostCenterY + scrollDeltaY;
  const safeHysteresis = Math.max(0, Number.isFinite(hysteresisPx) ? hysteresisPx : 0);

  const destCenterAt = (idx: number): number =>
    computeDraggedDestinationTop(slots, from, idx) + halfDraggedHeight;

  // Step upward while effectiveY crosses above the midpoint - hysteresis
  while (target > 0) {
    const prevCenter = destCenterAt(target - 1);
    const currCenter = destCenterAt(target);
    const boundary = (prevCenter + currCenter) / 2;
    const maxHyst = Math.max(0, (currCenter - prevCenter) * 0.45);
    const h = Math.min(safeHysteresis, maxHyst);
    if (effectiveY < boundary - h) {
      target -= 1;
    } else {
      break;
    }
  }

  // Step downward while effectiveY crosses below the midpoint + hysteresis
  while (target < n - 1) {
    const currCenter = destCenterAt(target);
    const nextCenter = destCenterAt(target + 1);
    const boundary = (currCenter + nextCenter) / 2;
    const maxHyst = Math.max(0, (nextCenter - currCenter) * 0.45);
    const h = Math.min(safeHysteresis, maxHyst);
    if (effectiveY > boundary + h) {
      target += 1;
    } else {
      break;
    }
  }

  return target;
}

/**
 * Compute the exact vertical stride (height + real vertical margin/gap) of the
 * dragged item at `fromIndex` from adjacent unshifted slot metrics.
 *
 * Handles variable-height items cleanly:
 * - When a following sibling exists, `slots[fromIndex + 1].top - slots[fromIndex].top`
 *   equals `dragged.height + gapAfter`.
 * - For the last item in a multi-item list, measures `gapBefore` from the
 *   preceding sibling and returns `dragged.height + gapBefore`.
 * - Falls back to `slots[fromIndex].height + 4` when alone or degenerate.
 */
export function computeDraggedSlotStride(
  slots: readonly DragSlotMetric[],
  fromIndex: number
): number {
  if (slots.length === 0) return 0;
  const from = clampIndex(fromIndex, slots.length);
  const dragged = slots[from]!;

  if (slots.length === 1) {
    return dragged.height + 4;
  }

  if (from < slots.length - 1) {
    const delta = slots[from + 1]!.top - dragged.top;
    if (Number.isFinite(delta) && delta > 0) {
      return delta;
    }
  } else if (from > 0) {
    const prev = slots[from - 1]!;
    const gap = dragged.top - prev.bottom;
    if (Number.isFinite(gap) && gap >= 0 && dragged.top > prev.top) {
      return dragged.height + gap;
    }
  }

  return dragged.height + 4;
}

/**
 * Uniform-stride vertical translateY for a single item at `index` during drag:
 * - Siblings between `fromIndex` and `targetIndex` shift by `-stridePx` or `+stridePx`.
 * - Dragged item (`index === fromIndex`) glides to `(targetIndex - fromIndex) * stridePx`
 *   so its recessed drop slot tracks the exact landing home.
 */
export function computeSiblingTranslateY(
  index: number,
  fromIndex: number,
  targetIndex: number,
  stridePx: number
): number {
  if (fromIndex === targetIndex || stridePx === 0) return 0;
  if (index === fromIndex) {
    return (targetIndex - fromIndex) * stridePx || 0;
  }
  if (fromIndex < targetIndex && index > fromIndex && index <= targetIndex) {
    return -stridePx || 0;
  }
  if (fromIndex > targetIndex && index >= targetIndex && index < fromIndex) {
    return stridePx || 0;
  }
  return 0;
}

/**
 * Variable-height vertical translateY array for every item in `slots`.
 *
 * Displaces every intervening sibling by the dragged item's exact height + gap
 * and translates the dragged item's recessed placeholder to the exact pixel
 * landing top (`computeDraggedDestinationTop`), guaranteeing ZERO overlap even
 * when dragging a tall 4-session group past a short 1-session group or mixing
 * 2-line and 3-line session cards.
 */
export function computeVariableSiblingOffsets(
  slots: readonly DragSlotMetric[],
  fromIndex: number,
  targetIndex: number,
  gapPx?: number
): number[] {
  const n = slots.length;
  if (n === 0) return [];

  const from = clampIndex(fromIndex, n);
  const target = clampIndex(targetIndex, n);
  if (from === target) {
    return new Array<number>(n).fill(0);
  }

  const dragged = slots[from]!;
  const draggedStride =
    gapPx !== undefined && Number.isFinite(gapPx)
      ? dragged.height + Math.max(0, gapPx)
      : computeDraggedSlotStride(slots, from);

  const draggedDestTop = computeDraggedDestinationTop(slots, from, target);
  const draggedOffset = (draggedDestTop - dragged.top) || 0;

  const offsets = new Array<number>(n).fill(0);
  for (let i = 0; i < n; i += 1) {
    if (i === from) {
      offsets[i] = draggedOffset;
    } else if (from < target && i > from && i <= target) {
      offsets[i] = -draggedStride || 0;
    } else if (from > target && i >= target && i < from) {
      offsets[i] = draggedStride || 0;
    }
  }
  return offsets;
}

/**
 * Smooth quadratic ease-in edge auto-scroll velocity (px per 60Hz frame).
 *
 * Returns a negative delta inside the top `zonePx` band, positive inside the
 * bottom `zonePx` band, and `0` in the middle of the scroll viewport.
 */
export function computeEdgeScrollVelocity(
  clientY: number,
  containerTop: number,
  containerBottom: number,
  zonePx = 40,
  maxPxPerFrame = 12
): number {
  const height = containerBottom - containerTop;
  if (
    !Number.isFinite(clientY) ||
    !Number.isFinite(height) ||
    height <= 0 ||
    zonePx <= 0 ||
    maxPxPerFrame <= 0
  ) {
    return 0;
  }

  const effectiveZone = Math.min(zonePx, height / 2);
  if (effectiveZone <= 0) return 0;

  const topEdge = containerTop + effectiveZone;
  if (clientY < topEdge) {
    const t = Math.min(1, Math.max(0, (topEdge - clientY) / effectiveZone));
    const speed = t * t * maxPxPerFrame;
    return speed === 0 ? 0 : -speed;
  }

  const bottomEdge = containerBottom - effectiveZone;
  if (clientY > bottomEdge) {
    const t = Math.min(1, Math.max(0, (clientY - bottomEdge) / effectiveZone));
    return t * t * maxPxPerFrame;
  }

  return 0;
}

/**
 * Subtle Apple-native hyperbolic rubber-band horizontal damping so lateral
 * drag sway feels naturally tethered to the sidebar rail without hard clamping.
 */
export function computeRubberBandX(deltaX: number, maxPx = 10): number {
  if (!Number.isFinite(deltaX) || deltaX === 0 || maxPx <= 0) {
    return 0;
  }
  const abs = Math.abs(deltaX);
  const damped = (maxPx * abs) / (abs + maxPx * 2.5);
  return deltaX < 0 ? -damped : damped;
}
