// Safari can pan and shrink just the visual viewport. With resizes-content
// even innerHeight shrinks, so compare with the height before composing.
export function initializeViewport(): () => void {
  const viewport = window.visualViewport;
  if (!viewport) return () => {};

  const root = document.documentElement;
  let width = 0;
  let fullHeight = 0;
  const sync = () => {
    const composing = document.activeElement?.matches(".composer textarea");
    // Leave pinch zoom to the browser, including when focus changes.
    if (viewport.scale > 1.01) {
      if (!composing) delete root.dataset.keyboard;
      return;
    }
    const height = Math.round(viewport.height);
    const offsetTop = Math.max(0, Math.round(viewport.offsetTop));
    if (width !== Math.round(viewport.width)) {
      width = Math.round(viewport.width);
      fullHeight = 0;
    }
    fullHeight = Math.max(fullHeight, height);
    // Only override CSS 100dvh when visualViewport diverges from the layout viewport
    // (e.g. Safari soft keyboard), keeping standard resizes atomic with CSS media queries.
    if (Math.abs(window.innerHeight - height) > 1 || offsetTop > 0) {
      root.style.setProperty("--app-height", `${height}px`);
      root.style.setProperty("--app-top", `${offsetTop}px`);
    } else {
      root.style.removeProperty("--app-height");
      root.style.removeProperty("--app-top");
    }
    if (composing && width <= 760 && height < fullHeight * 0.75) root.dataset.keyboard = "open";
    else delete root.dataset.keyboard;
  };

  sync();
  window.addEventListener("resize", sync);
  viewport.addEventListener("resize", sync);
  viewport.addEventListener("scroll", sync);
  document.addEventListener("focusin", sync);
  document.addEventListener("focusout", sync);
  return () => {
    window.removeEventListener("resize", sync);
    viewport.removeEventListener("resize", sync);
    viewport.removeEventListener("scroll", sync);
    document.removeEventListener("focusin", sync);
    document.removeEventListener("focusout", sync);
    root.style.removeProperty("--app-height");
    root.style.removeProperty("--app-top");
    delete root.dataset.keyboard;
  };
}
