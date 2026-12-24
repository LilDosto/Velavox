/**
 * Resolve the DOM container where floating overlays (such as the Soundboard
 * popover) should mount so they remain visible above WebView2/Chromium's
 * fullscreen top-layer when `document.fullscreenElement` is active.
 */
export function resolveFullscreenPortalTarget(
  doc: Pick<Document, 'fullscreenElement' | 'body'> | null | undefined = typeof document !== 'undefined'
    ? document
    : null,
): HTMLElement | null {
  if (!doc) return null;
  const fs = doc.fullscreenElement as HTMLElement | null;
  if (fs && typeof fs.appendChild === 'function') {
    return fs;
  }
  return doc.body ?? null;
}
