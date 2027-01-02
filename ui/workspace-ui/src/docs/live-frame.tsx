// A live preview: the env's dev server renders it and hot-reloads it on save (its HMR socket goes through bitx).
import { useEffect, useRef, useState } from 'react';
import { ExternalIcon, MonitorIcon, PhoneIcon, RefreshIcon, TabletIcon } from '../shell/icons';

const VIEWPORTS = [
  ['100%', MonitorIcon, 'Desktop'],
  ['820px', TabletIcon, 'Tablet'],
  ['390px', PhoneIcon, 'Mobile'],
] as const;

/// bitx's placeholder while the env's server compiles (same origin), not the preview yet
const starting = (f: HTMLIFrameElement) => {
  try {
    return !!f.contentDocument?.documentElement.hasAttribute('data-bitx-starting');
  } catch {
    return false;
  }
};

/// The app's colour scheme on a same-origin frame's page: an iframe whose page doesn't declare the embedder's
/// scheme gets an opaque white canvas in Chrome - white below short docs, and a flash while it loads
export function matchScheme(f: HTMLIFrameElement) {
  try {
    const doc = f.contentDocument;
    if (!doc?.head) return;
    const scheme = document.documentElement.dataset.theme === 'light' ? 'light' : 'dark';
    let el = doc.getElementById('bitx-scheme') as HTMLStyleElement | null;
    if (!el) {
      el = doc.createElement('style');
      el.id = 'bitx-scheme';
      doc.head.appendChild(el);
    }
    el.textContent = `:root{color-scheme:${scheme}}`;
  } catch {
    // another origin: its own scheme
  }
}

/// The bottom of a same-origin page's content (not its body's box: a docs page whose body is `min-height: 100%`
/// would otherwise keep the frame as tall as it is); None: another origin, or nothing laid out yet
function contentHeight(f: HTMLIFrameElement): number | undefined {
  try {
    const doc = f.contentDocument;
    if (!doc?.body) return;
    // nothing to read or see (a component without docs: the env's docs template renders an empty block)
    if (!doc.body.innerText.trim() && !doc.body.querySelector('img, svg, canvas, video, iframe, input, button')) return 0;
    let bottom = 0;
    for (const el of Array.from(doc.body.children)) {
      if (el.tagName === 'SCRIPT' || el.tagName === 'STYLE') continue;
      const r = el.getBoundingClientRect();
      if (r.height) bottom = Math.max(bottom, r.bottom + (doc.defaultView?.scrollY ?? 0));
    }
    const pad = parseFloat(doc.defaultView?.getComputedStyle(doc.body).paddingBottom || '0') + parseFloat(doc.defaultView?.getComputedStyle(doc.body).marginBottom || '0');
    return Math.ceil(bottom + pad);
  } catch {
    return;
  }
}

/// `fit`: the frame as tall as its page's content (docs): an env's docs page paints its own (often white)
/// background, which would otherwise fill the whole stage below short docs. A composition keeps the stage.
export function LiveFrame({ src, title, toolbar, fit, empty: emptyView }: { src: string; title: string; toolbar?: React.ReactNode; fit?: boolean; empty?: React.ReactNode }) {
  const [vp, setVp] = useState<string>('100%');
  const [nonce, setNonce] = useState(0);
  // Each frame's state is its own (keyed by the frame): a new page's frame starts hidden in its first paint. Reset in
  // an effect instead, the previous page's "shown" lasted that paint - a blank, white frame between two pages.
  const fk = `${src}#${nonce}`;
  const [loadedKey, setLoadedKey] = useState<string>();
  const loaded = loadedKey === fk;
  // hidden (over the themed stage) until its page loaded and took the app's colour scheme: no white flash
  const [shownKey, setShownKey] = useState<string>();
  const shown = shownKey === fk;
  const [measured, setMeasured] = useState<{ k: string; h: number }>();
  const height = measured?.k === fk ? measured.h : undefined;
  const frame = useRef<HTMLIFrameElement | null>(null);
  // the last page shown stays over the stage until the next one shows: no empty stage between two units' previews
  const [lastShown, setLastShown] = useState<{ fk: string; src: string; title: string; style?: React.CSSProperties; emptyNode?: React.ReactNode }>();
  const ghost = !shown && lastShown && lastShown.fk !== fk ? lastShown : undefined;
  // nothing on screen yet (no page loaded, none before it kept): a loader, after a moment - a dev server compiling
  // holds the page's request until its build is done, and the frame stays empty meanwhile
  const [waitedKey, setWaitedKey] = useState<string>();
  useEffect(() => {
    if (shown) return;
    const t = setTimeout(() => setWaitedKey(fk), 250);
    return () => clearTimeout(t);
  }, [shown, fk]);
  const waiting = !shown && !ghost && waitedKey === fk;
  // follows the page as it renders and hot-reloads (the docs render after load, and grow as they do)
  useEffect(() => {
    if (!fit || !loaded) return;
    const f = frame.current;
    const win = f?.contentWindow as (Window & typeof globalThis) | null | undefined;
    if (!f || !win) return;
    const measure = () => {
      const h = contentHeight(f);
      if (h !== undefined) setMeasured((m) => (m?.k === fk && m.h === h ? m : { k: fk, h }));
    };
    // the frame is as tall as the page's content, so the page itself never scrolls: a page a little taller than its
    // content (a body's padding, margin or min-height) caught the wheel when a scroll started over it - it scrolled
    // those pixels, then the gesture ended there and the docs stopped mid-way until the next one. (No
    // overscroll-behavior: none there - it keeps the wheel from ever reaching the docs page.)
    try {
      const doc = win.document;
      if (doc.head && !doc.getElementById('bitx-fit')) {
        const st = doc.createElement('style');
        st.id = 'bitx-fit';
        st.textContent = 'html,body{overflow:hidden!important}';
        doc.head.appendChild(st);
      }
    } catch {
      // another origin: its own scrolling
    }
    measure();
    let ro: ResizeObserver | undefined;
    let mo: MutationObserver | undefined;
    try {
      ro = new win.ResizeObserver(measure);
      ro.observe(win.document.body);
      for (const el of Array.from(win.document.body.children)) ro.observe(el);
      mo = new win.MutationObserver(() => {
        measure();
        for (const el of Array.from(win.document.body.children)) ro?.observe(el);
      });
      mo.observe(win.document.body, { childList: true, subtree: true });
    } catch {
      // another origin: the stage's height
    }
    const t = setInterval(measure, 1000);
    return () => {
      ro?.disconnect();
      mo?.disconnect();
      clearInterval(t);
    };
  }, [fit, loaded, src, nonce]);
  const fitted = fit && loaded && height !== undefined;
  // (only once the page had time to render: a docs page is empty for a moment after load)
  const [settledKey, setSettledKey] = useState<string>();
  const settled = settledKey === fk;
  useEffect(() => {
    if (!loaded) return;
    const t = setTimeout(() => setSettledKey(fk), 1500);
    return () => clearTimeout(t);
  }, [loaded, fk]);
  const empty = fitted && settled && height === 0;
  const frameStyle: React.CSSProperties | undefined = fitted ? (empty ? { height: 0, position: 'absolute' } : { height: Math.max(height!, 48) }) : undefined;
  // (the shown page's size, for when it stays as the ghost)
  useEffect(() => {
    // (a page with nothing to show stays as what showed instead: the docs starter)
    if (shown) setLastShown((l) => (l && l.fk === fk ? { ...l, style: frameStyle, emptyNode: empty ? emptyView : undefined } : l));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [shown, fk, height, empty]);
  return (
    <div className="live">
      <div className="canvas-toolbar">
        {toolbar}
        <div className="grow" />
        <span className={`live-badge${loaded ? ' on' : ''}`} title="Rendered by the env's dev server; updates when you save">
          <span className="dot" /> {loaded ? 'Live' : 'Starting…'}
        </span>
        <div className="seg icons">
          {VIEWPORTS.map(([w, Icon, label]) => (
            <button key={w} className={vp === w ? 'on' : ''} title={label} onClick={() => setVp(w)}>
              <Icon size={15} />
            </button>
          ))}
        </div>
        <button className="icon-btn" title="Reload" onClick={() => setNonce((n) => n + 1)}>
          <RefreshIcon size={15} />
        </button>
        <a className="icon-btn" href={src} target="_blank" rel="noreferrer" title="Open in a new tab">
          <ExternalIcon size={15} />
        </a>
      </div>
      <div className={`live-stage${vp === '100%' ? ' bleed' : ''}${fitted ? ' fit' : ''}`}>
        <div className="frame" style={{ width: vp }}>
          {/* (siblings keyed by page, the previous first: the next is added after it, neither moves - a moved iframe
              reloads) */}
          {ghost && <iframe key={ghost.fk} src={ghost.src} title={ghost.title} className="shown ghost" style={ghost.style} tabIndex={-1} aria-hidden />}
          {ghost?.emptyNode && <div className="ghost-empty" aria-hidden>{ghost.emptyNode}</div>}
          <iframe
            ref={frame}
            style={frameStyle}
            key={fk}
            title={title}
            src={src}
            className={shown ? 'shown' : ''}
            onLoad={(e) => {
              const f = e.currentTarget;
              matchScheme(f);
              // bitx's starting page is themed already; the preview shows once it has painted in the app's scheme
              setLoadedKey(starting(f) ? undefined : fk);
              requestAnimationFrame(() => {
                setShownKey(fk);
                setLastShown({ fk, src, title });
              });
            }}
          />
          {empty && (emptyView ?? <div className="frame-empty"><b>Nothing to show</b></div>)}
          {waiting && (
            <div className="frame-loading" role="status">
              <span className="spin" /> Waiting for the env&apos;s dev server (it may be compiling)…
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

// Gallery thumbnails load one at a time, and only once on screen: each frame runs the env's whole bundle.
/*
 * The lobby's thumbnails, lazily: a card's preview loads only while it's on screen (a card scrolled past before its
 * turn leaves the queue), at most LOADING at a time, and at most LIVE stay mounted - each is a whole preview app with
 * its own hot-reload socket. One scrolled far away (KEEP) or the oldest off-screen past LIVE unloads to its
 * placeholder, and loads again when it's back.
 */
const LOADING = 2;
const LIVE = 12;
const KEEP = '150%';

type Slot = { start: () => void; unload: () => void; visible: boolean; seen: number };
const waiting: Slot[] = [];
const live: Slot[] = [];
let loading = 0;

function pump() {
  while (loading < LOADING && waiting.length) {
    const slot = waiting.shift()!;
    loading++;
    live.push(slot);
    slot.start();
  }
  // over the cap: the off-screen ones seen longest ago go first
  if (live.length > LIVE) {
    const off = live.filter((s) => !s.visible).sort((a, b) => a.seen - b.seen);
    for (const s of off.slice(0, live.length - LIVE)) s.unload();
  }
}
const loaded = () => {
  loading = Math.max(0, loading - 1);
  pump();
};
const remove = (slot: Slot) => {
  const w = waiting.indexOf(slot);
  if (w >= 0) waiting.splice(w, 1);
  const l = live.indexOf(slot);
  if (l >= 0) live.splice(l, 1);
};

export function Thumb({ src, title }: { src: string; title: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [go, setGo] = useState(false);
  const [shown, setShown] = useState(false);
  const slot = useRef<Slot | null>(null);
  const counted = useRef(false);
  const release = () => {
    if (!counted.current) return;
    counted.current = false;
    loaded();
  };
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const s: Slot = {
      visible: false,
      seen: 0,
      start: () => {
        counted.current = true;
        setGo(true);
      },
      unload: () => {
        remove(s);
        release();
        setGo(false);
        setShown(false);
      },
    };
    slot.current = s;
    const mounted = () => live.includes(s);
    // on screen (with a margin): queue it; off before its turn: out of the queue
    const near = new IntersectionObserver(
      ([e]) => {
        s.visible = e.isIntersecting;
        if (e.isIntersecting) {
          s.seen = Date.now();
          if (!mounted() && !waiting.includes(s)) {
            waiting.push(s);
            pump();
          }
        } else {
          const w = waiting.indexOf(s);
          if (w >= 0) waiting.splice(w, 1);
        }
      },
      { rootMargin: '200px' },
    );
    // far away: unloaded to its placeholder
    const keep = new IntersectionObserver(([e]) => !e.isIntersecting && mounted() && s.unload(), { rootMargin: KEEP });
    near.observe(el);
    keep.observe(el);
    return () => {
      near.disconnect();
      keep.disconnect();
      remove(s);
      release();
      pump();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // a frame that never loads (a dev server still starting) gives its loading turn back
  useEffect(() => {
    if (!go) return;
    const t = setTimeout(release, 15000);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [go]);
  return (
    <div ref={ref} className={`thumb${shown ? ' loaded' : ''}`}>
      {go && (
        <iframe
          title={title}
          src={src}
          tabIndex={-1}
          onLoad={(e) => {
            const f = e.currentTarget;
            matchScheme(f);
            // the starting page reloads itself into the preview: wait for that
            if (starting(f)) return;
            release();
            requestAnimationFrame(() => setShown(true));
          }}
        />
      )}
    </div>
  );
}
