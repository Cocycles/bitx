// The graph, focused: what a change reaches (changed units, then who uses them, ring by ring), or one unit with
// what it uses and what uses it. Never the whole workspace at once - that's a hairball, not an answer.
import { useMemo, useState } from 'react';
import { api, useLive, type Unit, type WorkspaceInfo } from '../api';
import { Layers, type Column } from '../graph/layers';
import { useVerification } from '../review/verification';
import { ChangePanel } from '../review/change-panel';
import { UnitCard } from './unit-card';
import { SearchIcon } from '../shell/icons';
import { useSearch, navigate } from '../shell/router';

const RINGS = 3;

export function Home({ units, info }: { units: Unit[]; info?: WorkspaceInfo }) {
  const graph = useLive(api.graph, []);
  const v = useVerification();
  const search = useSearch();
  const picked = search.get('unit') ?? undefined;
  const [withDeps, setWithDeps] = useState(false);
  const [q, setQ] = useState('');
  const byId = useMemo(() => new Map(units.map((u) => [u.id, u])), [units]);
  // source uses target
  const edges = useMemo(() => (graph.data?.edges ?? []).map((e) => ({ from: e.target, to: e.source })), [graph.data]);
  const usedBy = useMemo(() => {
    const m = new Map<string, string[]>();
    edges.forEach((e) => m.set(e.from, [...(m.get(e.from) ?? []), e.to]));
    return m;
  }, [edges]);
  const uses = useMemo(() => {
    const m = new Map<string, string[]>();
    edges.forEach((e) => m.set(e.to, [...(m.get(e.to) ?? []), e.from]));
    return m;
  }, [edges]);
  const changed = useMemo(() => units.filter((u) => u.status.change === 'code' || (withDeps && u.status.change)).map((u) => u.id), [units, withDeps]);
  const breaking = v.breakingUnits;
  const top = useMemo(() => [...units].sort((a, b) => b.usedBy - a.usedBy).slice(0, 8), [units]);
  // nothing changed: the most used unit, drawn - a graph to start from, not a list of names
  const focus = picked ?? (changed.length ? undefined : top[0]?.id);
  const select = (id?: string) => navigate(id ? `/graph?unit=${encodeURIComponent(id)}` : '/graph');

  const view = useMemo((): { columns: Column[]; marks: Map<string, string> } => {
    const marks = new Map<string, string>();
    if (focus) {
      const deps = uses.get(focus) ?? [];
      const dependents = usedBy.get(focus) ?? [];
      const next = [...new Set(dependents.flatMap((d) => usedBy.get(d) ?? []))].filter((d) => d !== focus && !dependents.includes(d));
      const columns: Column[] = [...(deps.length ? [{ title: 'Uses', ids: deps }] : []), { title: 'Unit', ids: [focus] }, ...(dependents.length ? [{ title: 'Used by', ids: dependents }] : [])];
      if (next.length) columns.push({ title: 'Then used by', ids: next });
      changed.forEach((c) => marks.set(c, 'changed'));
      return { columns, marks };
    }
    const seen = new Set(changed);
    const columns: Column[] = [{ title: 'Changed', ids: changed }];
    let ring = changed;
    for (let i = 0; i < RINGS && ring.length; i++) {
      const nextRing = [...new Set(ring.flatMap((id) => usedBy.get(id) ?? []))].filter((id) => !seen.has(id));
      nextRing.forEach((id) => seen.add(id));
      if (nextRing.length) columns.push({ title: i === 0 ? 'Used directly' : `Reached, ring ${i + 1}`, ids: nextRing });
      ring = nextRing;
    }
    changed.forEach((c) => marks.set(c, breaking.has(c) ? 'breaking' : 'changed'));
    return { columns, marks };
  }, [focus, changed, usedBy, uses, breaking]);

  const reached = view.columns.slice(1).reduce((n, c) => n + c.ids.length, 0);
  const matches = q ? units.filter((u) => u.id.toLowerCase().includes(q.toLowerCase())).slice(0, 8) : [];
  const sel = focus ? byId.get(focus) : undefined;
  return (
    <div className="home">
      <div className="graph-main">
        <header className="graph-head">
          <div>
            <h1>{focus ? (sel?.name.split('/').pop() ?? focus) : changed.length ? `${changed.length} changed · ${reached} reached` : (info?.name ?? 'Graph')}</h1>
            <div className="muted small">{focus ? `${(uses.get(focus) ?? []).length} uses · ${(usedBy.get(focus) ?? []).length} used by` : changed.length ? 'each unit is used by the ones to its right' : 'nothing changed - pick a unit to see what it uses and what uses it'}</div>
          </div>
          <div className="grow" />
          {picked && changed.length > 0 && (
            <button className="btn small" onClick={() => select()}>
              ← The change
            </button>
          )}
          {!focus && units.some((u) => u.status.change && u.status.change !== 'code') && (
            <label className="toggle">
              <input type="checkbox" checked={withDeps} onChange={(e) => setWithDeps(e.target.checked)} /> include dependency updates
            </label>
          )}
          <div className="graph-search">
            <label className="search">
              <SearchIcon />
              <input placeholder="Focus a unit" value={q} onChange={(e) => setQ(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && matches[0] && (select(matches[0].id), setQ(''))} />
            </label>
            {matches.length > 0 && (
              <div className="graph-matches">
                {matches.map((u) => (
                  <button key={u.id} onClick={() => (select(u.id), setQ(''))}>
                    {u.id}
                  </button>
                ))}
              </div>
            )}
          </div>
        </header>
        <div className="graph-scroll">
          {!changed.length && top.length > 0 && (
            <div className="graph-hubs">
              <span className="muted small">Most used</span>
              {top.map((u) => (
                <button key={u.id} className={`graph-hub${u.id === focus ? ' on' : ''}`} onClick={() => select(u.id)} title={u.id}>
                  {u.name.split('/').pop()} <span className="muted">{u.usedBy}</span>
                </button>
              ))}
            </div>
          )}
          {focus || changed.length ? <Layers columns={view.columns} edges={edges} units={byId} focus={focus} marks={view.marks} onSelect={(id) => select(id)} /> : <div className="muted small">No units yet.</div>}
        </div>
      </div>
      <aside className="side">{sel ? <UnitCard u={sel} /> : changed.length ? <ChangePanel /> : null}</aside>
    </div>
  );
}
