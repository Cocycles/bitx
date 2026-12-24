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

export function LiveFrame({ src, title, toolbar }: { src: string; title: string; toolbar?: React.ReactNode }) {
  const [vp, setVp] = useState<string>('100%');
  const [loaded, setLoaded] = useState(false);
  const [nonce, setNonce] = useState(0);
  useEffect(() => setLoaded(false), [src, nonce]);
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
          <iframe key={`${src}#${nonce}`} title={title} src={src} onLoad={(e) => setLoaded(!starting(e.currentTarget))} />
        </div>
      </div>
    </div>
  );
}

// Gallery thumbnails load one at a time, and only once on screen: each frame runs the env's whole bundle.
const queue: (() => void)[] = [];
let running = 0;
const MAX = 2;
function pump() {
  while (running < MAX && queue.length) {
    running++;
    queue.shift()!();
  }
}
const done = () => {
  running = Math.max(0, running - 1);
  pump();
};

export function Thumb({ src, title }: { src: string; title: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [go, setGo] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const released = useRef(false);
  const release = () => {
    if (released.current) return;
    released.current = true;
    done();
  };
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let queued: (() => void) | null = null;
    const io = new IntersectionObserver(
      ([e]) => {
        if (!e.isIntersecting || queued) return;
        queued = () => setGo(true);
        queue.push(queued);
        pump();
        io.disconnect();
      },
      { rootMargin: '200px' },
    );
    io.observe(el);
    return () => {
      io.disconnect();
      const i = queued ? queue.indexOf(queued) : -1;
      if (i >= 0) queue.splice(i, 1);
    };
  }, []);
  // a frame that never fires load (a dev server still starting) gives its slot back
  useEffect(() => {
    if (!go) return;
    const t = setTimeout(release, 15000);
    return () => {
      clearTimeout(t);
      release();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [go]);
  return (
    <div ref={ref} className={`thumb${loaded ? ' loaded' : ''}`}>
      {go && (
        <iframe
          title={title}
          src={src}
          tabIndex={-1}
          onLoad={(e) => {
            // the starting page reloads itself into the preview: wait for that
            if (starting(e.currentTarget)) return;
            setLoaded(true);
            release();
          }}
        />
      )}
    </div>
  );
}
