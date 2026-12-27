// API: the unit's public exports as its consumers see them, and what changed since its version.
import { useEffect, useState } from 'react';
import { api as fetchApi, type Api, type Contract, type UnitDetails, type ApiItem, type TypeDecl } from '../api';
import { highlight } from './highlight';
import { shortVersion } from '../shell/identity';
import { Link, unitPath, useSearch } from '../shell/router';
import { ListSkeleton } from '../shell/skeleton';
import { DocComment } from './doc-comment';
import { Members, isAspectClass } from './api-members';

/// a group of exports by kind: `export * as ns` is a namespace (a "module" is the unit's own kind, in its header)
const kindTitle = (kind: string) => (kind === 'aspect runtime' ? 'aspect runtime' : kind === 'module' ? 'namespaces' : kind === 'class' ? 'classes' : `${kind}s`);

export function ApiTab({ u, api, contract }: { u: UnitDetails; api?: Api; contract?: Contract }) {
  const focus = useSearch().get('type');
  if (!api) return <ListSkeleton />;
  const exported = new Set(api.items.map((i) => i.name));
  const changedNames = new Map((contract?.changes ?? []).map((c) => [c.name.split('.')[0]!, c.verdict]));
  // an aspect's runtime classes first: they're what using the aspect means
  const groups = new Map<string, typeof api.items>();
  api.items.forEach((i) => {
    const k = isAspectClass(i) ? 'aspect runtime' : i.kind;
    groups.set(k, [...(groups.get(k) ?? []), i]);
  });
  const order = (k: string) => (k === 'aspect runtime' ? 0 : 1);
  const sorted = [...groups.entries()].sort(([a], [b]) => order(a) - order(b));
  const documented = api.items.filter((i) => i.doc).length;
  return (
    <div className="page">
      {contract && contract.changes.length > 0 && (
        <div className="card contract-banner">
          <div className="card-h">
            Since {shortVersion(contract.base ?? '')}
            <span className="chip breaking">{contract.breaking} breaking</span>
            <span className="chip feature">{contract.feature} added</span>
            {contract.review > 0 && <span className="chip review">{contract.review} to review</span>}
          </div>
          {contract.changes.map((x) => (
            <div key={x.name + x.change} className="api-change">
              <span className={`chip ${x.verdict}`}>{x.verdict}</span>
              <code>{x.name}</code>
              <span className="muted small">{x.reason ?? x.change}</span>
            </div>
          ))}
        </div>
      )}
      <div className="muted small mono">
        {u.packageName} · {api.mainFile} · {api.items.length} public export{api.items.length === 1 ? '' : 's'}
        {api.items.length > 0 && ` · ${documented} documented`}
      </div>
      {sorted.map(([kind, items]) => (
        <section key={kind}>
          <div className="eyebrow">{kindTitle(kind)}</div>
          {items.map((i) => (
            <div key={i.name} id={`api-${i.name}`} className={`api-item${focus === i.name ? ' focus' : ''}${changedNames.has(i.name) ? ' ' + changedNames.get(i.name) : ''}`}>
              <div className="api-name">
                <code>{i.name}</code>
                {i.release && i.release !== 'internal' && <span className="chip">{i.release}</span>}
                {changedNames.has(i.name) && <span className={`chip ${changedNames.get(i.name)}`}>{changedNames.get(i.name)}</span>}
                <span className="muted small mono">{i.file}</span>
              </div>
              {i.doc ? <DocComment doc={i.doc} /> : (i.members?.length ?? 0) === 0 && i.summary && i.summary !== i.signature && <div className="muted small">{i.summary}</div>}
              {(i.members?.length ?? 0) > 0 ? <ItemWithMembers item={i} u={u} exported={exported} /> : <Signature item={i} u={u} exported={exported} />}
              {i.value && <pre className="sig-block">{highlight(i.value, 'ts', () => {})}</pre>}
            </div>
          ))}
        </section>
      ))}
      {!api.items.length && <div className="muted">No public API found from {api.mainFile}.</div>}
      {focus && !exported.has(focus) && (
        <section>
          <div className="eyebrow">type</div>
          <TypeStack u={u} exported={exported} initial={[focus]} />
        </section>
      )}
    </div>
  );
}

/// a class or interface: its members one by one, its full declaration only when asked; the types a member names
/// open below
function ItemWithMembers({ item, u, exported }: { item: ApiItem; u: UnitDetails; exported: Set<string> }) {
  const [full, setFull] = useState(false);
  const [types, setTypes] = useState<string[]>([]);
  const open = (name: string) => (exported.has(name) && name !== item.name ? jump(name) : setTypes((t) => (t.includes(name) ? t : [...t, name])));
  return (
    <>
      <Members item={item} open={open} />
      {types.length > 0 && <TypeStack u={u} exported={exported} initial={types} key={types.join(',')} onClose={(n) => setTypes((t) => t.filter((x) => x !== n))} />}
      {/* (a one-line declaration - a namespace's `export * as ns from …` - has nothing more to show) */}
      {item.signature.includes('\n') && (
        <button className="more" onClick={() => setFull(!full)}>
          {full ? 'hide the full declaration' : 'show the full declaration'}
        </button>
      )}
      {!item.signature.includes('\n') && item.kind === 'module' && <div className="muted small mono">{item.signature}</div>}
      {full && <pre className="sig-block">{highlight(item.signature, 'ts', open)}</pre>}
    </>
  );
}

/// a signature, its first lines only until asked (a class's full body can run to hundreds of lines); its type
/// names open their declarations below it
function Signature({ item, u, exported }: { item: ApiItem; u: UnitDetails; exported: Set<string> }) {
  const [all, setAll] = useState(false);
  const [types, setTypes] = useState<string[]>([]);
  const lines = item.signature.split('\n');
  const long = lines.length > 10;
  const shown = all || !long ? item.signature : lines.slice(0, 10).join('\n');
  const open = (name: string) => (exported.has(name) && name !== item.name ? jump(name) : setTypes((t) => (t.includes(name) ? t.filter((x) => x !== name) : [...t, name])));
  return (
    <>
      <pre className="sig-block">{highlight(shown, 'ts', open)}</pre>
      {long && (
        <button className="more" onClick={() => setAll(!all)}>
          {all ? 'show less' : `show all ${lines.length} lines`}
        </button>
      )}
      {types.length > 0 && <TypeStack u={u} exported={exported} initial={types} key={types.join(',')} onClose={(n) => setTypes((t) => t.filter((x) => x !== n))} />}
    </>
  );
}

/// an exported item on this page: scrolled to and flashed
function jump(name: string) {
  const el = document.getElementById(`api-${name}`);
  if (!el) return;
  el.scrollIntoView({ block: 'center', behavior: 'smooth' });
  el.classList.remove('flash');
  void el.offsetWidth;
  el.classList.add('flash');
}

/// declarations opened from a signature, each able to open the types it names in turn
function TypeStack({ u, exported, initial, onClose }: { u: UnitDetails; exported: Set<string>; initial: string[]; onClose?: (name: string) => void }) {
  const [names, setNames] = useState(initial);
  const open = (n: string) => (exported.has(n) ? jump(n) : setNames((ns) => (ns.includes(n) ? ns : [...ns, n])));
  return (
    <div className="type-stack">
      {names.map((n) => (
        <TypeCard key={n} u={u} name={n} open={open} close={() => (setNames((ns) => ns.filter((x) => x !== n)), onClose?.(n))} />
      ))}
    </div>
  );
}

function TypeCard({ u, name, open, close }: { u: UnitDetails; name: string; open: (n: string) => void; close: () => void }) {
  const [d, setD] = useState<TypeDecl | null>(null);
  useEffect(() => {
    let live = true;
    fetchApi.type(u.id, name).then((x) => live && setD(x), () => live && setD({ found: false }));
    return () => {
      live = false;
    };
  }, [u.id, name]);
  return (
    <div className="type-card">
      <div className="type-head">
        <code className="t-type">{name}</code>
        {d?.found && d.file && (
          <Link to={`${unitPath(u.id, `code/${d.file}`)}?line=${d.line}`} className="muted small mono">
            {d.file}:{d.line}
          </Link>
        )}
        {d && !d.found && d.from && (
          <span className="muted small mono">
            from {d.unit ? <Link to={`${unitPath(d.unit, 'api')}?type=${encodeURIComponent(name)}`} className="tlink-unit">{d.from} →</Link> : d.from}
          </span>
        )}
        <div className="grow" />
        <button className="more" onClick={close}>close</button>
      </div>
      {!d ? <div className="skeleton small" /> : d.found ? <pre className="sig-block">{highlight(d.text ?? '', 'ts', open)}</pre> : !d.from && <div className="muted small">Not declared in this unit's files.</div>}
    </div>
  );
}
