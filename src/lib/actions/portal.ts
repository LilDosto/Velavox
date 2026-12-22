/**
 * Move a node to <body> so fixed popovers are never clipped by an ancestor
 * with `overflow: hidden`, `contain`, or a transform-created containing block.
 */
export function portal(node: HTMLElement, enabled = true) {
  if (!enabled || typeof document === 'undefined') return;
  const target = (document.fullscreenElement as HTMLElement | null) ?? document.body;
  target.appendChild(node);

  return {
    destroy() {
      node.remove();
    },
  };
}
