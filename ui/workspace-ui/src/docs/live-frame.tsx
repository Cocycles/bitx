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

export function LiveFrame({ src, title, toolbar }: { src: string; title: string; toolbar?: React.ReactNode }) {
  const [vp, setVp] = useState<string>('100%');
  const [loaded, setLoaded] = useState(false);
  const [nonce, setNonce] = useState(0);
  // hidden (over the themed stage) until its page loaded and took the app's colour scheme: no white flash
  const [shown, setShown] = useState(false);
  useEffect(() => {
    setLoaded(false);
    setShown(false);
  }, [src, nonce]);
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
      <div className={`live-stage${vp === '100%' ? ' bleed' : ''}`}>
        <div className="frame" style={{ width: vp }}>
          <iframe
            key={`${src}#${nonce}`}
            title={title}
            src={src}
            className={shown ? 'shown' : ''}
            onLoad={(e) => {
              const f = e.currentTarget;
              matchScheme(f);
              // bitx's starting page is themed already; the preview shows once it has painted in the app's scheme
              setLoaded(!starting(f));
              requestAnimationFrame(() => setShown(true));
            }}
          />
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
