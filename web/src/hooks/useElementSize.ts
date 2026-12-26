import { RefCallback } from "preact";
import { useLayoutEffect, useState } from "preact/hooks";

export interface ElementSize {
  w: number;
  h: number;
}

/**
 * Tracks an element's rendered size, so a chart can draw at the size of its container.
 *
 * @param initial Size to use before the element has been measured.
 * @param min Smallest size to report, which keeps a collapsed container from breaking the layout.
 * @returns The ref to attach to the container, and its current size in whole pixels.
 */
export function useElementSize<T extends HTMLElement>(
  initial: ElementSize,
  min: ElementSize,
): [RefCallback<T>, ElementSize] {
  // State rather than a ref object, so a container that appears after the first render is measured.
  const [el, setEl] = useState<T | null>(null);
  const [size, setSize] = useState<ElementSize>(initial);

  useLayoutEffect(() => {
    if (!el) return;
    const update = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        const w = Math.max(min.w, Math.round(rect.width));
        const h = Math.max(min.h, Math.round(rect.height));
        setSize((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
      }
    };
    update();
    if (typeof ResizeObserver !== "undefined") {
      const ro = new ResizeObserver(update);
      ro.observe(el);
      return () => ro.disconnect();
    }
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [el, min.w, min.h]);

  return [setEl, size];
}
