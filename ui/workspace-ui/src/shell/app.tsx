import { useEffect, useMemo, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode } from 'react';
import { api, useLive, type Unit } from '../api';
import { Avatar } from './avatar';
import { usePath, useSearch, unitRoute, Link, navigate } from './router';
import { Palette } from './palette';
import { ErrorBoundary } from './error-boundary';
import { VerificationProvider, useVerification } from '../review/verification';
import { Home } from '../home/home';
import { UnitsPage } from '../units/units-page';
import { UnitPage } from '../components/unit-page';
import { ReviewPage } from '../review/review-page';
import { GridIcon, GraphIcon, SearchIcon, ReviewIcon, SidebarIcon } from './icons';
import { Sidebar } from './sidebar';
import { CardsSkeleton, ListSkeleton, UnitSkeleton } from './skeleton';
import { Logo } from './logo';
import { UserMenu } from './user-menu';
import { MINIMAL, useMinimalBridge } from './minimal';
import { usePhone } from './phone';

const SIDE_KEY = MINIMAL ? 'bitx.sidebar.minimal' : 'bitx.sidebar';
const SIDE_W = MINIMAL ? 'bitx.sidebar.minimal.width' : 'bitx.sidebar.width';
const SIDE_DEFAULT = 250;
const SIDE_MINIMAL = 220;
const TAB_TITLES: Record<string, string> = { preview: 'Preview', compositions: 'Preview', api: 'API', code: 'Code', dependencies: 'Dependencies', changes: 'Changes', history: 'History' };
const clampSide = (w: number) => Math.min(520, Math.max(180, Math.round(w)));

export function App() {
  return (
    <VerificationProvider>
      <Shell />
    </VerificationProvider>
  );
}

function Shell() {
  const path = usePath();
  const ws = useLive(api.workspace, []);
  const units = useLive(api.units, []);
  const v = useVerification();
  const [palette, setPalette] = useState(false);
  // minimal mode (inside Hope's panel) starts with the units tree closed and remembers its own choice: opening it
  // in a narrow panel shouldn't open it in the full UI
  const [side, setSide] = useState(() => (MINIMAL ? localStorage.getItem(SIDE_KEY) === 'on' : localStorage.getItem(SIDE_KEY) !== 'off'));
  const [sideW, setSideW] = useState(() => clampSide(Number(localStorage.getItem(SIDE_W)) || (MINIMAL ? SIDE_MINIMAL : SIDE_DEFAULT)));
  const toggleSide = () =>
    setSide((s) => {
      localStorage.setItem(SIDE_KEY, s ? 'off' : 'on');
      return !s;
    });
  // drag the sidebar's edge to widen or narrow it; double-click puts it back
  const resizeSide = (e: ReactPointerEvent) => {
    e.preventDefault();
    const x0 = e.clientX, w0 = sideW;
    let w = w0;
    document.body.classList.add('resizing');
    const move = (m: PointerEvent) => setSideW((w = clampSide(w0 + m.clientX - x0)));
    const up = () => {
      document.body.classList.remove('resizing');
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      localStorage.setItem(SIDE_W, String(w));
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };
  // on a phone the tree is a drawer over the page, closed until asked for and again after each navigation
  const phone = usePhone();
  const [drawer, setDrawer] = useState(false);
  useEffect(() => setDrawer(false), [path]);
  const shown = phone ? drawer : side;
  const onSideButton = () => (phone ? setDrawer((d) => !d) : toggleSide());
  const list: Unit[] = units.data ?? [];
  const route = useMemo(() => unitRoute(path, list.map((c) => c.id)), [path, list]);
  useMinimalBridge(path, useSearch().toString(), route?.id, navigate);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPalette((p) => !p);
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'b') {
        e.preventDefault();
        toggleSide();
      } else if (e.key === '/' && !(e.target instanceof HTMLInputElement)) {
        e.preventDefault();
        setPalette(true);
      } else if (e.key === 'g' && !(e.target instanceof HTMLInputElement)) {
        navigate('/graph');
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  const changed = v.changes?.changed.length ?? 0;
  const code = list.filter((u) => u.status.change === 'code' || u.status.new).length;
  const deps = list.filter((u) => u.status.change === 'deps' || u.status.change === 'config').length;
  // snapped since the last export, with nothing changed on top
  const toExport = list.filter((u) => u.status.staged > 0 && !u.status.change && !u.status.new).length;
  const unit = route ? list.find((u) => u.id === route.id) : undefined;
  const section = path === '/graph' ? 'Graph' : path.startsWith('/review') ? 'Review' : unit ? unit.scope : '';
  // the tab's title: the page first, so a row of tabs tells them apart, then the workspace and bitx -
  // "button · API · my-workspace · bitx", "Review (3) · my-workspace · bitx", "my-workspace · bitx" on its home
  const wsName = ws.data?.name;
  const tab = route?.tab.split('/')[0];
  const page = route
    ? [route.id.split('/').pop(), tab && tab !== 'overview' ? TAB_TITLES[tab] ?? tab : ''].filter(Boolean).join(' · ')
    : path === '/graph'
      ? 'Graph'
      : path.startsWith('/review')
        ? `Review${changed ? ` (${changed})` : ''}`
        : path.startsWith('/units')
          ? 'Units'
          : '';
  const title = [page, wsName, 'bitx'].filter(Boolean).join(' · ');
  useEffect(() => {
    document.title = title;
  }, [title]);
  return (
    <div className={`app${shown && !phone ? ' with-side' : ''}${MINIMAL ? ' minimal' : ''}${phone ? ' phone' : ''}${phone && drawer ? ' drawer-open' : ''}`} style={{ '--side-w': `${sideW}px` } as CSSProperties}>
      {/* minimal mode keeps the navigation (workspace, graph, review), not the logo or the account */}
      <nav className="rail">
        {!MINIMAL && (
          <Link to="/" className="rail-logo" title={ws.data?.name}>
            <Logo />
          </Link>
        )}
        <RailLink to="/" active={path === '/' || path.startsWith('/units') || !!route} label="Workspace"><GridIcon size={19} /></RailLink>
        <RailLink to="/graph" active={path === '/graph'} label="Graph (g)"><GraphIcon size={19} /></RailLink>
        <RailLink to="/review" active={path.startsWith('/review')} label={deps ? `Review changes (${code} with code, ${deps} deps only)` : 'Review changes'} badge={code || undefined}><ReviewIcon size={19} /></RailLink>
        {phone && (
          <button className="rail-btn" onClick={() => setPalette(true)} title="Search">
            <SearchIcon size={19} />
          </button>
        )}
        <div className="grow" />
        {!MINIMAL && !phone && <UserMenu info={ws.data} />}
      </nav>
      {phone && drawer && <div className="drawer-backdrop" onClick={() => setDrawer(false)} />}
      {shown &&
        (units.data ? (
          <Sidebar units={list} active={route?.id} />
        ) : (
          <aside className="sidebar side-sk">
            <ListSkeleton rows={16} bare />
          </aside>
        ))}
      {shown && !phone && (
        <div
          className="side-resize"
          title="Drag to resize · double-click to reset"
          onPointerDown={resizeSide}
          onDoubleClick={() => {
            setSideW(SIDE_DEFAULT);
            localStorage.removeItem(SIDE_W);
          }}
        />
      )}
      <div className="main-col">
        <header className="topbar">
          <button
            className={`icon-btn${shown ? ' on' : ''}`}
            title={shown ? 'Hide units (⌘B)' : 'Show units (⌘B)'}
            aria-pressed={shown}
            onClick={onSideButton}
          >
            <SidebarIcon size={16} />
          </button>
          <div className="crumbs">
            <Link to="/" className="crumb strong">{ws.data?.name ?? 'workspace'}</Link>
            {ws.data?.lane && <span className="lane-chip">⎇ {ws.data.lane.split('/').pop()}</span>}
            {section && <span className="crumb-sep">/</span>}
            {section && <span className="crumb">{section}</span>}
            {unit && (
              <>
                <span className="crumb-sep">/</span>
                <span className="crumb strong">
                  <Avatar id={unit.id} size="xxs" />
                  {unit.name}
                </span>
              </>
            )}
          </div>
          <button className="search-btn" onClick={() => setPalette(true)}>
            <SearchIcon /> {MINIMAL ? 'Search' : 'Search units, pages…'} <kbd>⌘K</kbd>
          </button>
          {(changed > 0 || toExport > 0) && !MINIMAL && (
            <Link to="/review" className="changed-pill">
              {code > 0 && (
                <>
                  <span className="dot modified" /> {code} changed
                </>
              )}
              {deps > 0 && (
                <>
                  <span className="dot ring" /> {deps} deps
                </>
              )}
              {toExport > 0 && (
                <>
                  <span className="dot staged" /> {toExport} to export
                </>
              )}
            </Link>
          )}
        </header>
        <main className="content">
          <ErrorBoundary resetKey={path}>
          {units.error && <div className="error">Couldn't load the workspace: {units.error}</div>}
          {/* the route needs the unit list to tell a unit from a page: until it lands, the page's own shape - not the
              Units page saying "No unit matches" */}
          {!units.data && !units.error ? (
            path.startsWith('/u/') ? (
              <UnitSkeleton />
            ) : path.startsWith('/review') ? (
              <ReviewPage />
            ) : path === '/graph' ? (
              <div className="page wide"><div className="skeleton" /></div>
            ) : (
              <div className="page wide"><CardsSkeleton /></div>
            )
          ) : route ? (
            <UnitPage id={route.id} tab={route.tab} />
          ) : path.startsWith('/review') ? (
            <ReviewPage />
          ) : path === '/graph' ? (
            <Home units={list} info={ws.data} />
          ) : (
            <UnitsPage units={list} info={ws.data} />
          )}
          </ErrorBoundary>
        </main>
      </div>
      <Palette units={list} open={palette} onClose={() => setPalette(false)} />
    </div>
  );
}

function RailLink({ to, active, label, badge, children }: { to: string; active: boolean; label: string; badge?: number; children: ReactNode }) {
  return (
    <Link to={to} className={`rail-btn${active ? ' active' : ''}`} title={label}>
      {children}
      {badge ? <span className="rail-badge">{badge}</span> : null}
    </Link>
  );
}
