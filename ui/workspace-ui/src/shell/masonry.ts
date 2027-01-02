// Masonry on a CSS grid: rows are ROW px tall and each child spans as many of them as its own height (plus the
// gap) needs, so a short card doesn't take a tall neighbour's height, and the next card goes into the column that
// frees up first - left to right, top to bottom, without the empty columns CSS columns leave in a short group.
import { useLayoutEffect, type RefObject } from 'react';

const ROW = 2;

export function useMasonry(ref: RefObject<HTMLElement | null>, gap: number) {
  useLayoutEffect(() => {
    const grid = ref.current;
    if (!grid || typeof ResizeObserver === 'undefined') return;
    const fit = (el: HTMLElement) => {
      const span = Math.max(1, Math.ceil((el.getBoundingClientRect().height + gap) / ROW));
      const next = `span ${span}`;
      if (el.style.gridRowEnd !== next) el.style.gridRowEnd = next;
    };
    const sizes = new ResizeObserver((entries) => entries.forEach((e) => fit(e.target as HTMLElement)));
    const watch = () => {
      for (const el of Array.from(grid.children) as HTMLElement[]) {
        sizes.observe(el);
        fit(el);
      }
    };
    watch();
    const kids = new MutationObserver(watch);
    kids.observe(grid, { childList: true });
    return () => {
      sizes.disconnect();
      kids.disconnect();
    };
  }, [ref, gap]);
}
