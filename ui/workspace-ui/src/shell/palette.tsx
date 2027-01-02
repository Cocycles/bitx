// ⌘K: jump to any unit, any tab of it, or any page.
import { usePhone } from './phone';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Avatar } from './avatar';
import type { Unit } from '../api';
import { navigate, unitPath } from './router';
import { SearchIcon } from './icons';

type Item = { label: string; hint: string; to: string; unit?: Unit };

const PAGES: Item[] = [
  { label: 'Map', hint: 'page', to: '/' },
  { label: 'Review changes', hint: 'page', to: '/review' },
  { label: 'Units', hint: 'page', to: '/units' },
];
const TABS = ['overview', 'preview', 'api', 'code', 'changes', 'dependencies', 'history'];

export function Palette({ units, open, onClose }: { units: Unit[]; open: boolean; onClose: () => void }) {
  const [q, setQ] = useState('');
  const [i, setI] = useState(0);
  const phone = usePhone();
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (open) {
      setQ('');
      setI(0);
      setTimeout(() => input.current?.focus(), 0);
    }
  }, [open]);
  const items = useMemo(() => {
    const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const unitItems: Item[] = units.map((u) => ({ label: u.id, hint: `${u.kind} · ${u.language}`, to: unitPath(u.id), unit: u }));
    const all = [...PAGES, ...unitItems];
    // every word must match somewhere (id, kind, env, package), in any order; a match in the unit's own name
    // outranks one in its scope ("hope" → teambit.hope/hope before the rest of the hope scope)
    const search = (terms: string[]) =>
      all
        .map((x, n) => ({ x, n, score: score(x, terms) }))
        .filter((r) => r.score >= 0)
        .sort((a, b) => b.score - a.score || a.x.label.length - b.x.label.length || a.n - b.n)
        .map((r) => r.x);
    // a last word naming a tab ("button api") opens that tab; any other word is part of the search ("welcome email")
    const last = words.length > 1 ? words[words.length - 1]! : '';
    const tabs = last ? TABS.filter((t) => t.startsWith(last)) : [];
    if (tabs.length) {
      const withTab = search(words.slice(0, -1))
        .filter((x) => x.unit)
        .flatMap((x) => tabs.map((t) => ({ ...x, label: `${x.label} › ${t}`, to: unitPath(x.unit!.id, t) })));
      if (withTab.length) return withTab.slice(0, 12);
    }
    return search(words).slice(0, 12);
  }, [q, units]);
  if (!open) return null;
  const go = (it?: Item) => {
    if (!it) return;
    navigate(it.to);
    onClose();
  };
  return (
    <div className="palette-backdrop" onMouseDown={onClose}>
      <div className="palette" onMouseDown={(e) => e.stopPropagation()}>
        <div className="palette-input">
          <SearchIcon size={18} />
          <input
            ref={input}
            value={q}
            placeholder={phone ? 'Search units, pages…' : 'Search units, pages… (add a tab: “button api”)'}
            onChange={(e) => {
              setQ(e.target.value);
              setI(0);
            }}
            onKeyDown={(e) => {
              if (e.key === 'ArrowDown') setI((x) => Math.min(x + 1, items.length - 1));
              else if (e.key === 'ArrowUp') setI((x) => Math.max(x - 1, 0));
              else if (e.key === 'Enter') go(items[i]);
              else if (e.key === 'Escape') onClose();
              else return;
              e.preventDefault();
            }}
          />
          <kbd>esc</kbd>
        </div>
        <div className="palette-list">
          {items.map((it, j) => (
            <button key={it.to + it.label} className={j === i ? 'pi active' : 'pi'} onMouseEnter={() => setI(j)} onClick={() => go(it)}>
              {it.unit ? <Avatar id={it.unit.id} size="xs" /> : <span className="tile xs page-tile">↗</span>}
              <span className="pi-label">{it.label}</span>
              <span className="pi-hint">{it.hint}</span>
            </button>
          ))}
          {!items.length && <div className="muted pad">Nothing matches.</div>}
        </div>
      </div>
    </div>
  );
}

// how well an item matches every word: -1 when some word matches nowhere; higher is better
function score(x: Item, terms: string[]) {
  const u = x.unit;
  const name = (u?.name ?? x.label).toLowerCase();
  const id = x.label.toLowerCase();
  const kind = (u?.kind ?? '').toLowerCase();
  const extra = u ? `${u.env ?? ''} ${u.packageName ?? ''}`.toLowerCase() : '';
  const parts = name.split(/[/.\-_]/);
  let total = 0;
  for (const w of terms) {
    const s =
      name === w ? 100
      : parts.includes(w) ? 70
      : parts.some((p) => p.startsWith(w)) ? 55
      : name.includes(w) ? 45
      : kind.startsWith(w) ? 35
      : id.includes(w) ? 20
      : extra.includes(w) ? 12
      : fuzzy(id, w) ? 1
      : -1;
    if (s < 0) return -1;
    total += s;
  }
  return total;
}

function fuzzy(s: string, q: string) {
  let j = 0;
  for (let i = 0; i < s.length && j < q.length; i++) if (s[i] === q[j]) j++;
  return j === q.length;
}
