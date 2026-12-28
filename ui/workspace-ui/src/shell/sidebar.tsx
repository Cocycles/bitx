// The workspace's units as a tree (scope → namespaces → units), always beside the page, as in the legacy UI.
import type React from 'react';
import { useEffect, useMemo, useState } from 'react';
import type { Unit } from '../api';
import { Link, unitPath } from './router';
import { ChevronRightIcon, CollapseIcon, ExpandIcon, SearchIcon } from './icons';
import { EnvIcon } from '../components/env-icon';
import { ScopeIcon } from './avatar';

type Node = { name: string; path: string; units: Unit[]; children: Map<string, Node> };

function tree(units: Unit[]): Node {
  const root: Node = { name: '', path: '', units: [], children: new Map() };
  for (const u of units) {
    const parts = [u.scope, ...u.name.split('/').slice(0, -1)];
    let n = root;
    for (const p of parts) {
      let c = n.children.get(p);
      if (!c) n.children.set(p, (c = { name: p, path: n.path ? `${n.path}/${p}` : p, units: [], children: new Map() }));
      n = c;
    }
    n.units.push(u);
  }
  return root;
}

const OPENED = 'bitx.tree.opened';
const CLOSED = 'bitx.tree.closed';
const MODE = 'bitx.tree.mode';
const load = (k: string): Set<string> => {
  try {
    return new Set(JSON.parse(localStorage.getItem(k) ?? '[]'));
  } catch {
    return new Set();
  }
};
const SMALL = 80;
type Mode = 'all' | 'changed' | 'code';
const touched = (u: Unit) => !!u.status.change || u.status.new || u.status.issues.length > 0;
const MODES: [Mode, string, (u: Unit) => boolean][] = [
  ['all', 'All', () => true],
  ['changed', 'Changed', touched],
  ['code', 'Code', (u) => u.status.change === 'code' || u.status.new],
];

export function Sidebar({ units, active }: { units: Unit[]; active?: string }) {
  const [q, setQ] = useState('');
  const [mode, setMode] = useState<Mode>(() => (localStorage.getItem(MODE) as Mode) ?? 'all');
  const [opened, setOpened] = useState(() => load(OPENED));
  const [closed, setClosed] = useState(() => load(CLOSED));
  const pick = MODES.find((m) => m[0] === mode) ?? MODES[0];
  const shown = useMemo(() => units.filter(pick[2]).filter((u) => !q || u.id.toLowerCase().includes(q.toLowerCase())), [units, q, pick]);
  const root = useMemo(() => tree([...shown].sort((a, b) => a.id.localeCompare(b.id))), [shown]);
  // folders holding the open unit or a change open by themselves; a small workspace opens fully
  const hot = useMemo(() => {
    const h = new Set<string>();
    const add = (u: Unit) => {
      const parts = [u.scope, ...u.name.split('/').slice(0, -1)];
      parts.forEach((_, i) => h.add(parts.slice(0, i + 1).join('/')));
    };
    units.filter((u) => u.id === active || touched(u)).forEach(add);
    return h;
  }, [units, active]);
  const isOpen = (path: string) => !!q || mode !== 'all' || opened.has(path) || (!closed.has(path) && (units.length <= SMALL || hot.has(path)));
  const save = (o: Set<string>, c: Set<string>) => {
    setOpened(o);
    setClosed(c);
    localStorage.setItem(OPENED, JSON.stringify([...o]));
    localStorage.setItem(CLOSED, JSON.stringify([...c]));
  };
  const toggle = (path: string) => {
    const o = new Set(opened), c = new Set(closed);
    if (isOpen(path)) {
      o.delete(path);
      c.add(path);
    } else {
      c.delete(path);
      o.add(path);
    }
    save(o, c);
  };
  const allDirs = () => {
    const out: string[] = [];
    const walk = (n: Node) => n.children.forEach((c) => (out.push(c.path), walk(c)));
    walk(root);
    return out;
  };
  const allOpen = useMemo(() => {
    const dirs = allDirs();
    return dirs.length > 0 && dirs.every(isOpen);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [root, opened, closed, hot, mode, q]);
  useEffect(() => {
    document.querySelector('.side-unit.on')?.scrollIntoView({ block: 'nearest' });
  }, [active, mode]);
  // one scope: start at its namespaces
  const top = root.children.size === 1 && root.units.length === 0 ? [...root.children.values()][0] : root;
  return (
    <aside className="sidebar">
      <label className="side-search">
        <SearchIcon size={14} />
        <input placeholder={`Filter ${units.length} units`} value={q} onChange={(e) => setQ(e.target.value)} />
        {mode === 'all' && !q && (
          <button
            className="side-fold"
            title={allOpen ? 'Collapse all' : 'Expand all'}
            onClick={(e) => {
              e.preventDefault();
              allOpen ? save(new Set(), new Set(allDirs())) : save(new Set(allDirs()), new Set());
            }}
          >
            {allOpen ? <CollapseIcon size={13} /> : <ExpandIcon size={13} />}
          </button>
        )}
      </label>
      <div className="side-bar">
        <div className="seg side-modes">
          {MODES.map(([m, label, f]) => {
            const n = units.filter(f).length;
            return (
              <button
                key={m}
                className={mode === m ? 'on' : ''}
                disabled={m !== 'all' && n === 0}
                onClick={() => {
                  setMode(m);
                  localStorage.setItem(MODE, m);
                }}
              >
                {label} <span className="side-count">{n}</span>
              </button>
            );
          })}
        </div>
      </div>
      <div className="side-tree">
        {top !== root && (
          <div className="side-scope mono">
            <ScopeIcon scope={top.name} /> {top.name}
          </div>
        )}
        <Branch node={top} depth={0} active={active} isOpen={isOpen} toggle={toggle} />
        {shown.length === 0 && <div className="muted small pad">{q ? `No unit matches “${q}”` : mode === 'all' ? 'No units' : 'Nothing changed'}</div>}
      </div>
    </aside>
  );
}

/** the x of the guide line under a folder's chevron at `depth` (its padding 10 + depth*14, the chevron 12 wide) */
const GUIDE = (depth: number) => 16 + depth * 14;

function Branch({ node, depth, active, isOpen, toggle }: { node: Node; depth: number; active?: string; isOpen: (p: string) => boolean; toggle: (p: string) => void }) {
  const dirs = [...node.children.values()].sort((a, b) => a.name.localeCompare(b.name));
  return (
    <>
      {dirs.map((d) => {
        const open = isOpen(d.path);
        const changed = !open && hasChange(d);
        return (
          <div key={d.path}>
            <button className="side-dir" style={{ paddingLeft: 10 + depth * 14 }} onClick={() => toggle(d.path)}>
              <ChevronRightIcon size={12} className={open ? 'chev open' : 'chev'} />
              {!d.path.includes('/') && <ScopeIcon scope={d.path} />}
              <span>{d.name}</span>
              {changed === 'code' ? <span className="dot modified" /> : changed ? <span className="dot ring" /> : null}
              <span className="side-count">{count(d)}</span>
            </button>
            {open && (
              // a guide line under the folder's chevron down its open children
              <div className="side-kids" style={{ '--guide': `${GUIDE(depth)}px` } as React.CSSProperties}>
                <Branch node={d} depth={depth + 1} active={active} isOpen={isOpen} toggle={toggle} />
              </div>
            )}
          </div>
        );
      })}
      {node.units.map((u) => (
        <Link key={u.id} to={unitPath(u.id)} className={`side-unit${u.id === active ? ' on' : ''}`} style={{ paddingLeft: 24 + depth * 14, '--guide': `${GUIDE(depth - 1)}px` } as React.CSSProperties} title={u.id}>
          <EnvIcon icon={u.envIcon} env={u.env} size={13} />
          <span className="side-name">{u.name.split('/').pop()}</span>
          {u.status.issues.length > 0 ? <span className="dot issue" title={u.status.issues.join(', ')} /> : u.status.new ? <span className="dot new" title="new" /> : u.status.change === 'code' ? <span className="dot modified" title="code changed" /> : u.status.modified ? <span className="dot ring" title={u.status.change === 'deps' ? 'dependencies updated' : 'config changed'} /> : u.status.staged > 0 ? <span className="dot staged" title="to export" /> : null}
        </Link>
      ))}
    </>
  );
}

/// a closed folder's mark: 'code' when a unit inside changed code, else true for any other change
function hasChange(n: Node): 'code' | boolean {
  let any = false;
  const walk = (m: Node): boolean => {
    for (const u of m.units) {
      if (u.status.change === 'code' || u.status.new) return true;
      if (touched(u)) any = true;
    }
    for (const c of m.children.values()) if (walk(c)) return true;
    return false;
  };
  return walk(n) ? 'code' : any;
}

const count = (n: Node): number => n.units.length + [...n.children.values()].reduce((s, c) => s + count(c), 0);
