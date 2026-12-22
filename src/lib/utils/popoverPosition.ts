/**
 * Pure positioning & viewport-clamping helper for fixed/portaled composer popovers
 * (GIF picker, Emoji/GIF picker, etc.).
 *
 * Ensures popovers render above overflow-clipped containers (e.g. split VideoCall + ChatView)
 * while keeping their search bar and tab headers visible inside the viewport.
 */

export interface AnchorRectLike {
  left: number;
  right: number;
  top: number;
  bottom: number;
  width?: number;
  height?: number;
}

export interface PopoverPositionOptions {
  anchor: AnchorRectLike;
  viewportWidth: number;
  viewportHeight: number;
  preferredWidth: number;
  preferredMaxHeight?: number;
  minHeight?: number;
  gap?: number;
  topMargin?: number;
  edgeMargin?: number;
  align?: 'right' | 'left';
}

export interface ComputedPopoverPosition {
  left: number;
  bottom: number;
  width: number;
  maxHeight: number;
}

export function computePopoverPosition(opts: PopoverPositionOptions): ComputedPopoverPosition {
  const preferredMaxHeight = opts.preferredMaxHeight ?? 420;
  const minHeight = opts.minHeight ?? 140;
  const gap = opts.gap ?? 8;
  const topMargin = opts.topMargin ?? 8;
  const edgeMargin = opts.edgeMargin ?? 12;
  const align = opts.align ?? 'right';

  const vw = Math.max(0, opts.viewportWidth);
  const vh = Math.max(0, opts.viewportHeight);

  // Clamp width so it never overflows narrow viewports
  const availableWidth = Math.max(200, Math.floor(vw - edgeMargin * 2));
  const width = Math.min(opts.preferredWidth, availableWidth);

  // Horizontal alignment & viewport clamping
  const idealLeft = align === 'right' ? opts.anchor.right - width : opts.anchor.left;
  const maxLeft = Math.max(edgeMargin, vw - width - edgeMargin);
  const left = Math.round(Math.min(maxLeft, Math.max(edgeMargin, idealLeft)));

  // Vertical space above the anchor:
  // With default gap = 8 and topMargin = 8, availableAbove = floor(anchor.top - 16).
  const availableAbove = Math.floor(opts.anchor.top - gap - topMargin);
  const viewportHeightCap = Math.max(minHeight, Math.floor(vh - topMargin * 2));

  let maxHeight: number;
  let bottom: number;

  if (availableAbove >= minHeight) {
    maxHeight = Math.min(preferredMaxHeight, availableAbove, viewportHeightCap);
    bottom = Math.round(Math.max(topMargin, vh - (opts.anchor.top - gap)));
  } else {
    // Extremely tight top space: keep popover inside the viewport and never cut off its top header
    maxHeight = Math.min(preferredMaxHeight, Math.max(120, Math.min(minHeight, viewportHeightCap)));
    const maxBottom = Math.max(topMargin, vh - topMargin - maxHeight);
    bottom = Math.round(Math.min(maxBottom, Math.max(topMargin, vh - (opts.anchor.top - gap))));
  }

  // Final safety guard so bottom + maxHeight never exceeds viewportHeight - topMargin
  if (bottom + maxHeight > vh - topMargin) {
    const adjusted = Math.floor(vh - topMargin - bottom);
    if (adjusted >= 120) {
      maxHeight = Math.min(maxHeight, adjusted);
    } else {
      bottom = Math.max(topMargin, Math.round(vh - topMargin - maxHeight));
    }
  }

  return {
    left,
    bottom,
    width: Math.round(width),
    maxHeight: Math.max(120, Math.round(maxHeight)),
  };
}
