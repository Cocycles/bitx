// A dependency graph as columns, read left to right: each unit is used by the ones to its right. Rows are ordered
// to keep lines short (each by its neighbours' place in the column before), long columns fold.
import { useMemo, useState } from 'react';
import { Avatar } from '../shell/avatar';
import type { Unit } from '../api';

export type Column = { title: string; ids: string[] };
type Edge = { from: string; to: string }; // `to` uses `from`

const W = 200, GAP = 64, ROW = 44, TOP = 44, FOLD = 24;

export function Layers({ columns, edges, units, focus, marks, onSelect }: { columns: Column[]; edges: Edge[]; units: Map<string, Unit>; focus?: string; marks?: Map<string, string>; onSelect: (id: string) => void }) {
  const [open, setOpen] = useState<Set<number>>(new Set());
  const [hover, setHover] = useState<string>();
  const laid = useMemo(() => {
    const col = new Map<string, number>();
    columns.forEach((c, i) => c.ids.forEach((id) => col.has(id) || col.set(id, i)));
    const shown = edges.filter((e) => col.has(e.from) && col.has(e.to) && col.get(e.from)! < col.get(e.to)!);
    const into = new Map<string, string[]>();
    shown.forEach((e) => into.set(e.to, [...(into.get(e.to) ?? []), e.from]));
    const row = new Map<string, number>();
    const cols = columns.map((c, i) => {
      let ids = c.ids.filter((id) => col.get(id) === i);
      if (i > 0) {
        const bary = (id: string) => {
          const ps = (into.get(id) ?? []).map((p) => row.get(p)).filter((r): r is number => r !== undefined);
          return ps.length ? ps.reduce((a, b) => a + b, 0) / ps.length : Infinity;
        };
        ids = [...ids].sort((a, b) => bary(a) - bary(b) || a.localeCompare(b));
      }
      const folded = !open.has(i) && ids.length > FOLD;
      const visible = folded ? ids.slice(0, FOLD - 1) : ids;
      visible.forEach((id, r) => row.set(id, r));
      return { title: c.title, total: ids.length, visible, hidden: ids.length - visible.length };
    });
    const visible = shown.filter((e) => row.has(e.from) && row.has(e.to));
    // lines only between neighbouring columns: one spanning a column would run through its cards. The longer links
    // still light up on hover (`links`)
    return { cols, edges: visible.filter((e) => col.get(e.to)! - col.get(e.from)! === 1), links: visible, row, col };
  }, [columns, edges, open]);
  const pos = (id: string) => ({ x: laid.col.get(id)! * (W + GAP), y: TOP + laid.row.get(id)! * ROW });
  const height = TOP + Math.max(1, ...laid.cols.map((c) => c.visible.length + (c.hidden ? 1 : 0))) * ROW + 20;
  const width = laid.cols.length * (W + GAP) - GAP;
  const near = (e: Edge) => hover && (e.from === hover || e.to === hover);
  return (
    <div className="layers" style={{ width, height }}>
      <svg className="layer-lines" width={width} height={height}>
        {laid.edges.map((e) => {
          const a = pos(e.from), b = pos(e.to);
          const x1 = a.x + W, y1 = a.y + 17, x2 = b.x, y2 = b.y + 17, mx = (x1 + x2) / 2;
          return <path key={e.from + '>' + e.to} className={near(e) ? 'lit' : hover ? 'dim' : ''} d={`M${x1},${y1} C${mx},${y1} ${mx},${y2} ${x2},${y2}`} />;
        })}
      </svg>
      {laid.cols.map((c, i) => (
        <div key={i} className="layer-title" style={{ left: i * (W + GAP), width: W }}>
          {c.title} <span className="muted">{c.total}</span>
        </div>
      ))}
      {laid.cols.flatMap((c, i) =>
        c.visible.map((id) => {
          const u = units.get(id);
          const p = pos(id);
          const name = id.split('/').slice(1).join('/') || id;
          return (
            <button
              key={id}
              className={`lnode${id === focus ? ' focus' : ''}${marks?.get(id) ? ' ' + marks.get(id) : ''}${hover && hover !== id && !laid.links.some((e) => (e.from === hover && e.to === id) || (e.to === hover && e.from === id)) ? ' dim' : ''}`}
              style={{ left: p.x, top: p.y, width: W }}
              onMouseEnter={() => setHover(id)}
              onMouseLeave={() => setHover(undefined)}
              onClick={() => onSelect(id)}
              title={id}
            >
              <Avatar id={id} size="xs" />
              <span className="lnode-name">
                <b>{name.split('/').pop()}</b>
                <span className="muted">{id.split('/')[0]}{name.includes('/') ? '/' + name.slice(0, name.lastIndexOf('/')) : ''}</span>
              </span>
              {u?.status.change === 'code' ? <span className="dot modified" /> : u?.status.change ? <span className="dot ring" /> : null}
            </button>
          );
        }).concat(
          c.hidden
            ? [
                <button key={`more${i}`} className="lnode more-node" style={{ left: i * (W + GAP), top: TOP + c.visible.length * ROW, width: W }} onClick={() => setOpen(new Set([...open, i]))}>
                  + {c.hidden} more
                </button>,
              ]
            : [],
        ),
      )}
    </div>
  );
}
