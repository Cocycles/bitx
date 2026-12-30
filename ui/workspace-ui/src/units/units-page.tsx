// The workspace: every unit as a card with its live preview, by namespace - the place to browse from.
import { useMemo, useRef, useState, type ReactNode } from 'react';
import { Avatar } from '../shell/avatar';
import type { Unit, WorkspaceInfo } from '../api';
import { Link, unitPath } from '../shell/router';
import { shortVersion, shortEnv, plural } from '../shell/identity';
import { StatusPills, Lang } from '../components/badges';
import { SearchIcon } from '../shell/icons';
import { Thumb } from '../docs/live-frame';
import { previewUrl } from '../docs/preview';
import { useTheme } from '../shell/theme';
import { EnvIcon } from '../components/env-icon';
import { ScopeIcon } from '../shell/avatar';
import { useMasonry } from '../shell/masonry';

const STATES = ['code changed', 'deps updated', 'new', 'to export', 'issues'] as const;
const LIVE = 'bitx.gallery.live';
const GROUP = 'bitx.gallery.group';
/** what the gallery's sections are: auto picks namespace, else scope, else none (by how many units each holds) */
const GROUPINGS = ['auto', 'namespace', 'scope', 'kind', 'env', 'none'] as const;
type Grouping = (typeof GROUPINGS)[number];
const OTHER = 'Other';
const SMALL = 4;

export function UnitsPage({ units, info }: { units: Unit[]; info?: WorkspaceInfo }) {
  const [q, setQ] = useState('');
  const [kind, setKind] = useState<string>();
  const [state, setState] = useState<string>();
  const [live, setLive] = useState(() => localStorage.getItem(LIVE) !== 'off');
  const [grouping, setGrouping] = useState<Grouping>(() => {
    const g = localStorage.getItem(GROUP) as Grouping | null;
    return g && GROUPINGS.includes(g) ? g : 'auto';
  });
  const kinds = useMemo(() => [...new Set(units.map((u) => u.kind))].sort(), [units]);
  const matchesQ = (u: Unit) => !q || u.id.toLowerCase().includes(q.toLowerCase());
  const inState = (u: Unit, s: string) =>
    s === 'code changed' ? u.status.change === 'code' && !u.status.new : s === 'deps updated' ? u.status.change === 'deps' || u.status.change === 'config' : s === 'new' ? u.status.new : s === 'to export' ? u.status.staged > 0 : u.status.issues.length > 0;
  const shown = units.filter((u) => matchesQ(u) && (!kind || u.kind === kind) && (!state || inState(u, state)));
  // each filter's count is what clicking it would show: kinds counted under the search and state, states under the
  // search and kind
  const kindCount = (k?: string) => units.filter((u) => matchesQ(u) && (!state || inState(u, state)) && (!k || u.kind === k)).length;
  const stateCount = (s: string) => units.filter((u) => matchesQ(u) && (!kind || u.kind === kind) && inState(u, s)).length;
  const groups = useMemo(() => {
    const by = (key: (u: Unit) => string) => {
      const m = new Map<string, Unit[]>();
      for (const u of shown) m.set(key(u), [...(m.get(key(u)) ?? []), u]);
      return m;
    };
    const flat = [['', [...shown].sort((a, b) => a.id.localeCompare(b.id))] as [string, Unit[]]];
    const namespace = (u: Unit) => (u.name.includes('/') ? `${u.scope}/${u.name.slice(0, u.name.lastIndexOf('/'))}` : u.scope);
    const keys: Record<Exclude<Grouping, 'auto' | 'none'>, (u: Unit) => string> = {
      namespace,
      scope: (u) => u.scope,
      kind: (u) => plural(u.kind),
      env: (u) => shortEnv(u.env) || 'no env',
    };
    if (grouping === 'none') return flat;
    let m: Map<string, Unit[]>;
    if (grouping === 'auto') {
      // by namespace; when those are mostly one or two units (folders finer than the workspace's shape, e.g. many
      // scopes of a few units each), by scope - as the sidebar groups - and only when scopes are that thin too, one list
      const thin = (x: Map<string, Unit[]>) => x.size > 1 && shown.length / x.size < 3;
      m = by(namespace);
      if (thin(m)) m = by(keys.scope);
      if (thin(m)) return flat;
    } else m = by(keys[grouping]);
    const entries = [...m.entries()]
      .map(([k, l]) => [k, [...l].sort((a, b) => a.id.localeCompare(b.id))] as [string, Unit[]])
      .sort(([a], [b]) => a.localeCompare(b));
    // a section of one or two cards leaves the rest of its row empty: small groups share one section at the end
    // (each card still names its namespace) - not for a chosen grouping by kind or env, whose names say what they are
    if (grouping === 'kind' || grouping === 'env') return entries;
    const small = entries.filter(([, l]) => l.length < SMALL);
    if (small.length < 2) return entries;
    const rest = small.flatMap(([, l]) => l).sort((a, b) => a.id.localeCompare(b.id));
    return [...entries.filter(([, l]) => l.length >= SMALL), [OTHER, rest] as [string, Unit[]]];
  }, [shown, grouping]);
  const code = units.filter((u) => u.status.change === 'code').length;
  const deps = units.filter((u) => u.status.change === 'deps' || u.status.change === 'config').length;
  const byKind = kinds.map((k) => `${units.filter((u) => u.kind === k).length} ${plural(k)}`).join(' · ');
  return (
    <div className="page wide">
      <header className="ws-head">
        <div>
          <h1>{info?.name ?? 'Workspace'}</h1>
          <div className="muted">{units.length} units{byKind ? ` · ${byKind}` : ''}</div>
        </div>
        <div className="grow" />
        {(code > 0 || deps > 0) && (
          <Link to="/review" className="btn">
            {code > 0 && (
              <>
                <span className="dot modified" /> {code} code change{code > 1 ? 's' : ''}
              </>
            )}
            {deps > 0 && (
              <>
                <span className="dot ring" /> {deps} dependency update{deps > 1 ? 's' : ''}
              </>
            )}
            <span className="muted">· review</span>
          </Link>
        )}
      </header>
      <div className="toolbar">
        <label className="search">
          <SearchIcon />
          <input placeholder="Filter" value={q} onChange={(e) => setQ(e.target.value)} />
        </label>
        <div className="seg">
          <button className={!kind ? 'on' : ''} onClick={() => setKind(undefined)}>
            all <span className="count">{kindCount()}</span>
          </button>
          {kinds.map((k) => {
            const n = kindCount(k);
            return (
              <button key={k} className={kind === k ? 'on' : ''} disabled={!n && kind !== k} onClick={() => setKind(kind === k ? undefined : k)}>
                {plural(k)} <span className="count">{n}</span>
              </button>
            );
          })}
        </div>
        <div className="seg">
          {STATES.map((s) => {
            const n = stateCount(s);
            return (
              <button key={s} className={state === s ? 'on' : ''} disabled={!n && state !== s} onClick={() => setState(state === s ? undefined : s)}>
                {s} <span className="count">{n}</span>
              </button>
            );
          })}
        </div>
        <div className="grow" />
        <label className="toggle">
          Group by
          <select
            className="group-by"
            value={grouping}
            onChange={(e) => {
              const g = e.target.value as Grouping;
              setGrouping(g);
              localStorage.setItem(GROUP, g);
            }}
          >
            {GROUPINGS.map((g) => (
              <option key={g} value={g}>
                {g === 'auto' ? 'auto' : g}
              </option>
            ))}
          </select>
        </label>
        <label className="toggle">
          <input
            type="checkbox"
            checked={live}
            onChange={(e) => {
              setLive(e.target.checked);
              localStorage.setItem(LIVE, e.target.checked ? 'on' : 'off');
            }}
          />
          Live previews
        </label>
      </div>
      {groups.map(([ns, list]) => (
        <section key={ns}>
          {groups.length > 1 && ns && (
            <h2 className="ns-title mono">
              {ns === OTHER || grouping === 'kind' || grouping === 'env' ? (
                <>
                  {ns} <span className="muted">{list.length}</span>
                </>
              ) : (
                <>
                  <ScopeIcon scope={ns.split('/')[0]!} /> {ns} <span className="muted">{list.length}</span>
                </>
              )}
            </h2>
          )}
          <Gallery>
            {list.map((u) => (
              <UnitCardLive key={u.id} u={u} live={live} />
            ))}
          </Gallery>
        </section>
      ))}
      {shown.length === 0 && <div className="muted pad">No unit matches.</div>}
    </div>
  );
}

function Gallery({ children }: { children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useMasonry(ref, 14);
  return (
    <div ref={ref} className="cards gallery">
      {children}
    </div>
  );
}

function UnitCardLive({ u, live }: { u: Unit; live: boolean }) {
  const theme = useTheme();
  const src = live && u.preview && u.composition ? previewUrl(u.preview, u.id, 'compositions', u.composition, theme, u.env) : null;
  return (
    <Link to={unitPath(u.id)} className="gcard">
      {src && (
        <div className="gcard-preview">
          <Thumb src={src} title={u.id} />
        </div>
      )}
      <div className="gcard-body">
        <div className="gcard-row">
          <span className="gcard-name">
            {!src && <Avatar id={u.id} size="sm" />}
            <span>
              <b>{u.name.split('/').pop()}</b>
              <span className="mono muted small">{u.scope}{u.name.includes('/') ? '/' + u.name.slice(0, u.name.lastIndexOf('/')) : ''}</span>
            </span>
          </span>
          <span className="chip mono">{shortVersion(u.version)}</span>
        </div>
        <div className="gcard-row">
          <span className="muted small mono env-line"><EnvIcon icon={u.envIcon} env={u.env} size={13} />{shortEnv(u.env)}</span>
          <span className="chips tight">
            <span className="chip kind">{u.kind}</span>
            <Lang language={u.language} />
          </span>
        </div>
        {u.description && !/^An? \w+ component\.?$/.test(u.description) && <p className="gcard-desc">{u.description}</p>}
        <div className="gcard-row">
          <span className="muted small">{u.usedBy > 0 ? `used by ${u.usedBy}` : ''}</span>
          <StatusPills c={u} compact />
        </div>
      </div>
    </Link>
  );
}
