// A unit without docs: what bitx knows of it instead of an empty page - how to import it, what it exports, who uses
// it - and a README to start from (written into the unit, shown live as it's edited) or a prompt for an agent.
import { useState } from 'react';
import { api, useLive, type ApiItem, type UnitDetails } from '../api';
import { CopyIcon } from '../shell/icons';

const shown = (items: ApiItem[]) => items.filter((i) => i.release !== 'internal');

/// a starter README from the unit's exports: a title, a line to fill in, the import, each export with its summary
function starter(u: UnitDetails, items: ApiItem[]): string {
  const values = items.filter((i) => !i.typeOnly).map((i) => i.name);
  const lines = [`# ${u.name.split('/').pop()}`, '', u.description || '<!-- What it does, and when to use it. -->', ''];
  if (u.packageName && values.length) lines.push('## Usage', '', '```ts', `import { ${values.slice(0, 6).join(', ')} } from '${u.packageName}';`, '```', '');
  if (items.length) {
    lines.push('## API', '');
    for (const i of items) lines.push(`- \`${i.name}\` (${i.kind})${i.summary || i.doc ? `: ${(i.summary || i.doc || '').split('\n')[0]}` : ''}`);
    lines.push('');
  }
  return lines.join('\n');
}

const prompt = (u: UnitDetails, items: ApiItem[]) =>
  `Write a README.md for the Bit component ${u.id} (package ${u.packageName}, main file ${u.mainFile}). ` +
  `Say what it does and when to use it, then show how to import and use ${items.slice(0, 8).map((i) => i.name).join(', ') || 'its exports'} with short, accurate examples taken from its code and its dependents' uses. Put it in the component's directory as README.md.`;

export function DocsStarter({ u }: { u: UnitDetails }) {
  const a = useLive(() => api.api(u.id), [u.id], u.id);
  const items = shown(a.data?.items ?? []);
  const [state, setState] = useState<{ busy?: boolean; done?: string; error?: string; copied?: string }>({});
  const values = items.filter((i) => !i.typeOnly).map((i) => i.name);
  const importLine = u.packageName && values.length ? `import { ${values.slice(0, 4).join(', ')}${values.length > 4 ? ', …' : ''} } from '${u.packageName}';` : null;
  const copy = (text: string, what: string) => {
    navigator.clipboard?.writeText(text);
    setState((s) => ({ ...s, copied: what }));
    setTimeout(() => setState((s) => ({ ...s, copied: undefined })), 1600);
  };
  const add = async () => {
    setState({ busy: true });
    const r: { path?: string; error?: string } = await api.addReadme(u.id, starter(u, items)).catch((e) => ({ error: String(e) }));
    setState(r.error ? { error: r.error } : { done: r.path });
  };
  return (
    <div className="docs-starter">
      <div className="ds-head">
        <h3>No docs yet</h3>
        <p className="muted">Here's what bitx can tell from the code. A README.md (or a *.docs.mdx) shows here instead, live as you write it.</p>
      </div>
      {importLine && (
        <div className="ds-card">
          <div className="ds-label">Use it</div>
          <div className="ds-code">
            <code className="mono">{importLine}</code>
            <button className="icon-btn" title="Copy" onClick={() => copy(importLine, 'import')}>
              <CopyIcon size={13} />
            </button>
          </div>
        </div>
      )}
      {items.length > 0 && (
        <div className="ds-card">
          <div className="ds-label">
            Exports · {items.length}
            {u.dependents.length > 0 && <span className="muted"> · used by {u.dependents.length}</span>}
          </div>
          <ul className="ds-exports">
            {items.slice(0, 12).map((i) => (
              <li key={i.name + i.kind}>
                <span className="mono strong">{i.name}</span> <span className="chip">{i.kind}</span>
                {(i.summary || i.doc) && <span className="muted small"> {(i.summary || i.doc || '').split('\n')[0]}</span>}
                {i.signature && <div className="mono small ds-sig">{i.signature.length > 160 ? i.signature.slice(0, 160) + '…' : i.signature}</div>}
              </li>
            ))}
          </ul>
          {items.length > 12 && <div className="muted small">and {items.length - 12} more in the API tab</div>}
        </div>
      )}
      <div className="ds-actions">
        <button className="btn primary" disabled={state.busy || !!state.done || !a.data} onClick={add}>
          {state.done ? 'README.md added' : state.busy ? 'Adding…' : 'Add a README'}
        </button>
        <button className="btn" disabled={!a.data} onClick={() => copy(prompt(u, items), 'prompt')}>
          {state.copied === 'prompt' ? 'Copied' : 'Copy a prompt for your agent'}
        </button>
      </div>
      {state.done && <div className="muted small">Wrote {state.done}: it renders here once the docs reload. Edit it in your editor.</div>}
      {state.error && <div className="error small">{state.error}</div>}
    </div>
  );
}
