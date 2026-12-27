// A unit's Overview (its env's docs page, live) and Compositions (each one live, picked from a list).
import { useState } from 'react';
import { api, useLive, type UnitDetails } from '../api';
import { CheckIcon, CopyIcon, LayersIcon, MonitorIcon } from '../shell/icons';
import { Link, unitPath } from '../shell/router';
import { previewUrl } from './preview';
import { Markdown } from './markdown';
import { DocsStarter } from './docs-starter';
import { LiveFrame } from './live-frame';
import { useTheme } from '../shell/theme';

export function OverviewTab({ u }: { u: UnitDetails }) {
  const theme = useTheme();
  if (u.preview) return <LiveFrame src={previewUrl(u.preview, u.id, 'overview', undefined, theme, u.env)} title={`${u.id} overview`} toolbar={<span className="muted small">Docs</span>} fit empty={<DocsStarter key={u.id} u={u} />} />;
  if (u.previewsPlanned === false && isJs(u)) return <Planning />;
  return <ReadmeOverview u={u} />;
}

function ReadmeOverview({ u }: { u: UnitDetails }) {
  const readme = useLive(() => (u.readme ? api.file(u.id, u.readme) : Promise.resolve('')), [u.id, u.readme], u.id);
  return (
    <div className="page narrow">
      {readme.data ? <Markdown source={readme.data} skipTitle /> : <div className="muted">No README.md{u.language === 'typescript' || u.language === 'javascript' ? ', and its env has no preview server running' : ''}.</div>}
      <h3>Install</h3>
      <pre className="term">npm i {u.packageName}</pre>
    </div>
  );
}

export function CompositionsTab({ u, selected }: { u: UnitDetails; selected?: string }) {
  const theme = useTheme();
  if (!u.compositions.length) return <NoPreviews u={u} />;
  const current = u.compositions.find((c) => c.identifier === selected) ?? u.compositions[0];
  return (
    <div className="comps">
      <nav className="comp-list">
        <div className="comp-list-head muted small">{u.compositions.length} {u.compositions.length === 1 ? 'preview' : 'previews'}</div>
        {u.compositions.map((c) => (
          <Link key={c.identifier} to={unitPath(u.id, `preview/${c.identifier}`)} className={c === current ? 'comp on' : 'comp'}>
            {c.name}
          </Link>
        ))}
      </nav>
      {u.preview ? (
        <LiveFrame src={previewUrl(u.preview, u.id, 'compositions', current.identifier, theme, u.env)} title={`${u.id} ${current.name}`} toolbar={<b className="small">{current.name}</b>} />
      ) : (
        u.previewsPlanned === false ? <Planning /> : <NoServer u={u} />
      )}
    </div>
  );
}

/// the starter composition for a unit: its file next to the code, and one export rendering it - JSX for React-style
/// envs, a plain call for HTML envs (whose units return markup)
function starter(u: UnitDetails) {
  const base = u.name.split('/').pop()!;
  const name = base.replace(/(^|[-_.])(\w)/g, (_, __, c: string) => c.toUpperCase());
  const html = /html/i.test(u.env ?? '');
  const file = `${base}.composition.${html ? 'ts' : 'tsx'}`;
  const code = html
    ? `import { ${name} } from './${base}';\n\nexport const Basic${name} = ${name}({});\n`
    : `import { ${name} } from './${base}';\n\nexport const Basic${name} = () => <${name} />;\n`;
  return { file, code };
}

function NoPreviews({ u }: { u: UnitDetails }) {
  const { file, code } = starter(u);
  const [copied, setCopied] = useState(false);
  return (
    <div className="page empty-state preview-empty">
      <span className="empty-icon"><LayersIcon size={22} /></span>
      <h2>No previews yet</h2>
      <p className="muted">
        A composition renders <b>{u.name.split('/').pop()}</b> for one use case, live here and on its docs page. Add one next
        to its code and it shows up as you save.
      </p>
      <div className="starter">
        <div className="starter-head">
          <span className="mono small">{file}</span>
          <button
            className="hcopy on"
            onClick={() => {
              navigator.clipboard?.writeText(code);
              setCopied(true);
              setTimeout(() => setCopied(false), 1500);
            }}
          >
            {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />} {copied ? 'copied' : 'copy'}
          </button>
        </div>
        <pre className="starter-code">{code}</pre>
      </div>
      <p className="muted small">Each export is one preview. Add more for other states: empty, loading, error.</p>
    </div>
  );
}

const isJs = (u: UnitDetails) => u.language === 'typescript' || u.language === 'javascript';

/** right after start: bitx is asking the envs how they preview (the page refetches when it knows) */
function Planning() {
  return (
    <div className="page empty-state preview-empty">
      <span className="spin" />
      <h2>Planning previews</h2>
      <p className="muted">bitx is asking each env how it previews. This unit's preview appears here as soon as that's done.</p>
    </div>
  );
}

function NoServer({ u }: { u: UnitDetails }) {
  return (
    <div className="page empty-state preview-empty">
      <span className="empty-icon"><MonitorIcon size={22} /></span>
      <h2>Preview isn't running</h2>
      <p className="muted">
        Its env{u.env ? <> (<span className="mono">{u.env.split('@')[0]}</span>)</> : ''} renders the previews, and its dev server didn't
        start. The terminal running <code>bit start</code> shows why; previews come back here once it's up.
      </p>
    </div>
  );
}
