/**
 * Player chrome that gets out of the video's way.
 *
 * The header and transport float over the picture (signal.css); once the
 * viewer has been idle for `idleMs` while something is *playing*, `root` gets
 * `.chrome-hidden` and they fade out. A paused player keeps its chrome up —
 * there is nothing to watch, and the controls are what you came for. Any
 * pointer, touch or key activity brings it back.
 *
 * Returns the detach function for the view's teardown.
 */
export function attachChromeIdle(
  root: HTMLElement,
  isPlaying: () => boolean,
  idleMs = 2500,
): () => void {
  let lastActivity = performance.now();
  const wake = (): void => {
    lastActivity = performance.now();
    root.classList.remove("chrome-hidden");
  };
  const tick = setInterval(() => {
    if (isPlaying() && performance.now() - lastActivity >= idleMs) {
      root.classList.add("chrome-hidden");
    }
  }, 400);
  const events = ["mousemove", "pointerdown", "keydown", "touchstart"] as const;
  for (const e of events) document.addEventListener(e, wake, { passive: true });
  return () => {
    clearInterval(tick);
    for (const e of events) document.removeEventListener(e, wake);
    root.classList.remove("chrome-hidden");
  };
}
