// Code: the unit's files as a folder tree (filterable, changed files marked) beside the open file.
import { useEffect, useMemo, useState } from 'react';
import { api, useLive, type UnitDetails } from '../api';
import { Link, navigate, unitPath, useSearch } from '../shell/router';
import { CodeBlock } from './highlight';
import { FileTypeIcon } from './file-type-icon';
import { ChevronRightIcon, CopyIcon, SearchIcon } from '../shell/icons';

type Dir = { name: string; path: string; dirs: Map<string, Dir>; files: string[] };

function tree(files: string[]): Dir {
  const root: Dir = { name: '', path: '', dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = f.split('/');
    let d = root;
    for (const p of parts.slice(0, -1)) {
      let c = d.dirs.get(p);
      if (!c) d.dirs.set(p, (c = { name: p, path: d.path ? `${d.path}/${p}` : p, dirs: new Map(), files: [] }));
      d = c;
    }
    d.files.push(f);
  }
  return compact(root);
}

/// `src/` holding only `ui/` shows as one `src/ui` row
function compact(d: Dir): Dir {
  for (const [k, c] of d.dirs) {
    let n = c;
    while (n.files.length === 0 && n.dirs.size === 1) {
      const only = [...n.dirs.values()][0];
      n = { ...only, name: `${n.name}/${only.name}` };
    }
    d.dirs.set(k, compact(n));
  }
  return d;
}

const ext = (f: string) => f.slice(f.lastIndexOf('.') + 1).toLowerCase();
const RASTER = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'ico', 'bmp']);
const BINARY = new Set(['woff', 'woff2', 'ttf', 'otf', 'eot', 'pdf', 'zip', 'gz', 'tgz', 'mp4', 'webm', 'mov', 'mp3', 'wav', 'ogg', 'wasm', 'node', 'jar', 'class']);
/// how a file shows: as text (highlighted), as an image, or as a binary file to open
const viewOf = (f: string): 'image' | 'svg' | 'binary' | 'text' => (RASTER.has(ext(f)) ? 'image' : ext(f) === 'svg' ? 'svg' : BINARY.has(ext(f)) ? 'binary' : 'text');
const rawUrl = (id: string, f: string) => `/api/next/file?id=${encodeURIComponent(id)}&path=${encodeURIComponent(f)}`;

/// an image file: drawn on a checkerboard (transparency shows), with its size
function ImageView({ src, name }: { src: string; name: string }) {
  const [dims, setDims] = useState<string>();
  return (
    <div className="image-view">
      <div className="image-stage">
        <img src={src} alt={name} onLoad={(e) => setDims(`${e.currentTarget.naturalWidth} × ${e.currentTarget.naturalHeight}`)} />
      </div>
      <div className="muted small">
        {dims ?? 'Loading…'} ·{' '}
        <a href={src} target="_blank" rel="noreferrer">
          open
        </a>
      </div>
    </div>
  );
}

const count = (d: Dir): number => d.files.length + [...d.dirs.values()].reduce((s, c) => s + count(c), 0);
const ancestors = (f: string) => f.split('/').slice(0, -1).map((_, i, a) => a.slice(0, i + 1).join('/'));

export function CodeTab({ u, file }: { u: UnitDetails; file?: string }) {
  const current = file && u.files.includes(file) ? file : u.mainFile;
  const line = Number(useSearch().get('line')) || undefined;
  const view = viewOf(current);
  const [svgSource, setSvgSource] = useState(false);
  // (an image or a binary file isn't read as text: its bytes would show as garbage)
  const asText = view === 'text' || (view === 'svg' && svgSource);
  const content = useLive(() => (asText ? api.file(u.id, current) : Promise.resolve('')), [u.id, current, asText], u.id);
  const changed = u.status.modified || u.status.new;
  const diff = useLive(() => (changed ? api.diff(u.id) : Promise.resolve(null)), [u.id, changed], u.id);
  const marks = useMemo(() => new Map((diff.data?.files ?? []).map((f) => [f.path, f.status] as const)), [diff.data]);
  const dev = useMemo(() => new Map(u.devFiles.flatMap((d) => d.files.map((f) => [f, d.aspect.split('/').pop()!] as const))), [u.devFiles]);
  const [q, setQ] = useState('');
  const shown = useMemo(() => [...u.files].filter((f) => !q || f.toLowerCase().includes(q.toLowerCase())).sort(), [u.files, q]);
  const root = useMemo(() => tree(shown), [shown]);
  // small units open fully; big ones open the path to the open file
  const [open, setOpen] = useState<Set<string>>(() => new Set());
  const [closed, setClosed] = useState<Set<string>>(() => new Set());
  useEffect(() => setOpen((o) => new Set([...o, ...ancestors(current)])), [current]);
  const isOpen = (d: Dir) => !!q || (!closed.has(d.path) && (u.files.length <= 40 || open.has(d.path) || [...open].some((p) => p.startsWith(d.path + '/'))));
  const toggle = (d: Dir) => {
    if (isOpen(d)) {
      setClosed(new Set([...closed, d.path]));
      setOpen(new Set([...open].filter((p) => p !== d.path && !p.startsWith(d.path + '/'))));
    } else {
      setClosed(new Set([...closed].filter((p) => p !== d.path)));
      setOpen(new Set([...open, d.path]));
    }
  };
  const crumbs = current.split('/');
  const lines = content.data?.split('\n').length;
  return (
    <div className="split">
      <nav className="split-side files">
        <label className="side-search">
          <SearchIcon size={14} />
          <input
            placeholder={`Filter ${u.files.length} files`}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => e.key === 'Enter' && shown[0] && navigate(unitPath(u.id, `code/${shown[0]}`))}
          />
        </label>
        {marks.size > 0 ? (
          <button className="small tree-note link" title="Open the next changed file" onClick={() => {
            const ch = [...marks.keys()].filter((f) => marks.get(f) !== 'deleted').sort();
            const next = ch.find((f) => f > current) ?? ch[0];
            if (next) navigate(unitPath(u.id, `code/${next}`));
          }}>
            {marks.size} changed file{marks.size > 1 ? 's' : ''} →
          </button>
        ) : (
          changed &&
          diff.data && (
            <div className="muted small tree-note" title={u.status.reasons.join('\n')}>
              No file changed{u.status.reasons.length ? ` · ${u.status.reasons.map((r) => r.split(':')[0]).join(', ')}` : ''}
            </div>
          )
        )}
        <Folder d={root} depth={0} u={u} current={current} marks={marks} dev={dev} isOpen={isOpen} toggle={toggle} />
        {shown.length === 0 && <div className="muted small pad">No file matches “{q}”</div>}
      </nav>
      <div className="split-main">
        <div className="file-head">
          <FileTypeIcon path={current} />
          <span className="crumbs-path mono">
            {crumbs.map((c, i) => (
              <span key={i} className={i === crumbs.length - 1 ? 'strong' : ''}>
                {i > 0 && <span className="crumb-sep">/</span>}
                {c}
              </span>
            ))}
          </span>
          {marks.get(current) && <span className={`chip st-${marks.get(current)}`}>{marks.get(current)}</span>}
          <div className="grow" />
          {view === 'svg' && (
            <div className="seg">
              <button className={!svgSource ? 'on' : ''} onClick={() => setSvgSource(false)}>
                Image
              </button>
              <button className={svgSource ? 'on' : ''} onClick={() => setSvgSource(true)}>
                Source
              </button>
            </div>
          )}
          {asText && lines !== undefined && <span className="muted small">{lines} lines</span>}
          <button className="icon-btn" title="Copy the path" onClick={() => navigator.clipboard?.writeText(current)}>
            <CopyIcon size={13} />
          </button>
        </div>
        {view === 'image' || (view === 'svg' && !svgSource) ? (
          <ImageView src={rawUrl(u.id, current)} name={current} />
        ) : view === 'binary' ? (
          <div className="image-view">
            <div className="muted">Binary file: not shown as text.</div>
            <a className="btn" href={rawUrl(u.id, current)} target="_blank" rel="noreferrer">
              Open {current.split('/').pop()}
            </a>
          </div>
        ) : content.error ? (
          <div className="error">{content.error}</div>
        ) : content.data !== undefined ? (
          <CodeBlock source={content.data} path={current} line={line} />
        ) : (
          <div className="skeleton" />
        )}
      </div>
    </div>
  );
}

type FolderProps = { d: Dir; depth: number; u: UnitDetails; current: string; marks: Map<string, string>; dev: Map<string, string>; isOpen: (d: Dir) => boolean; toggle: (d: Dir) => void };

function Folder({ d, depth, u, current, marks, dev, isOpen, toggle }: FolderProps) {
  const dirs = [...d.dirs.values()].sort((a, b) => a.name.localeCompare(b.name));
  return (
    <>
      {dirs.map((c) => {
        const o = isOpen(c);
        const changedInside = [...marks.keys()].some((p) => p.startsWith(c.path + '/'));
        return (
          <div key={c.path}>
            <button className="tree-dir" style={{ paddingLeft: 6 + depth * 14 }} onClick={() => toggle(c)}>
              <ChevronRightIcon size={12} className={o ? 'chev open' : 'chev'} />
              <span className="item-name">{c.name}</span>
              {changedInside && !o && <span className="dot modified" />}
              <span className="side-count">{count(c)}</span>
            </button>
            {o && <Folder {...{ d: c, depth: depth + 1, u, current, marks, dev, isOpen, toggle }} />}
          </div>
        );
      })}
      {d.files.map((f) => {
        const name = f.split('/').pop()!;
        const m = marks.get(f);
        return (
          <Link key={f} to={unitPath(u.id, `code/${f}`)} className={f === current ? 'tree-file active' : 'tree-file'} style={{ paddingLeft: 24 + depth * 14 }} title={f}>
            <FileTypeIcon path={f} />
            <span className={`item-name${m ? ` st-${m}` : ''}`}>{name}</span>
            {f === u.mainFile && <span className="tag">main</span>}
            {dev.has(f) && <span className="tag">{dev.get(f)}</span>}
            {m && <span className={`dot ${m === 'added' ? 'new' : m === 'deleted' ? 'issue' : 'modified'}`} title={m} />}
          </Link>
        );
      })}
    </>
  );
}
