// A tool's output (tests, types, lint) with every file location it names linked to that line in its unit's Code tab.
// Locations come as `path:line[:col]`, tsc's `path(line,col)`, or ESLint's file header followed by `  line:col  error`
// rows; a path maps to the unit whose folder holds it (the deepest one), workspace-relative or inside an absolute path.
import { useEffect, useState, type ReactNode } from 'react';
import { api, type Unit } from '../api';
import { Link, unitPath } from '../shell/router';

let units: Promise<Unit[]> | null = null;
/// the units' folders, deepest first - fetched once and shared by every output on the page
function useDirs(): [string, string][] {
  const [dirs, setDirs] = useState<[string, string][]>([]);
  useEffect(() => {
    units ??= api.units().catch(() => ((units = null), []));
    let live = true;
    units.then((list) => {
      if (!live) return;
      setDirs(
        list
          .filter((u) => u.dir)
          .map((u) => [u.dir!.replace(/\/+$/, ''), u.id] as [string, string])
          .sort((a, b) => b[0].length - a[0].length),
      );
    });
    return () => {
      live = false;
    };
  }, []);
  return dirs;
}

const EXT = '(?:tsx?|jsx?|mjs|cjs|mts|cts|s?css|mdx?|json|rs|py)';
/// `path:line[:col]` or `path(line,col)`
const LOC = new RegExp(`((?:[\\w@.~+-]+/)*[\\w@.+-]+\\.${EXT})(?:\\((\\d+),(\\d+)\\)|:(\\d+)(?::(\\d+))?)`, 'g');
/// a line that is only a file path (ESLint's stylish file header)
const HEADER = new RegExp(`^\\s*((?:/|\\.{0,2}/)?(?:[\\w@.~+-]+/)*[\\w@.+-]+\\.${EXT})\\s*$`);
/// ESLint's stylish row under its header
const ROW = /^(\s+)(\d+):(\d+)(\s+(?:error|warning)\b.*)$/;

function resolve(dirs: [string, string][], path: string): { id: string; rel: string } | null {
  const p = path.replace(/^\.\//, '');
  for (const [dir, id] of dirs) {
    if (p.startsWith(dir + '/')) return { id, rel: p.slice(dir.length + 1) };
    const i = p.indexOf('/' + dir + '/');
    if (i >= 0) return { id, rel: p.slice(i + dir.length + 2) };
  }
  return null;
}

const href = (id: string, rel: string, line: string) => `${unitPath(id, `code/${rel}`)}?line=${line}`;

export function LinkedOutput({ text }: { text: string }) {
  const dirs = useDirs();
  let header: { id: string; rel: string } | null = null;
  const lines = text.split('\n').map((line, n): ReactNode => {
    const h = HEADER.exec(line);
    if (h) {
      header = resolve(dirs, h[1]!);
      return header ? <Link key={n} to={unitPath(header.id, `code/${header.rel}`)} className="loc">{line}</Link> : line;
    }
    const row = header && ROW.exec(line);
    if (row && header) {
      const { id, rel } = header;
      return (
        <span key={n}>
          {row[1]}
          <Link to={href(id, rel, row[2]!)} className="loc">{`${row[2]}:${row[3]}`}</Link>
          {row[4]}
        </span>
      );
    }
    if (!line.trim()) header = null;
    const out: ReactNode[] = [];
    let last = 0;
    for (const m of line.matchAll(LOC)) {
      const at = resolve(dirs, m[1]!);
      if (!at) continue;
      out.push(line.slice(last, m.index));
      out.push(<Link key={m.index} to={href(at.id, at.rel, m[2] ?? m[4]!)} className="loc">{m[0]}</Link>);
      last = m.index! + m[0].length;
    }
    if (!out.length) return line;
    out.push(line.slice(last));
    return <span key={n}>{out}</span>;
  });
  return (
    <pre className="term">
      {lines.map((l, i) => (
        <span key={i}>
          {l}
          {i < lines.length - 1 ? '\n' : ''}
        </span>
      ))}
    </pre>
  );
}
