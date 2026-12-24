// Changes: the unit's files against its version, with the red flags on top.
import { api, useLive, type UnitDetails } from '../api';
import { DiffView } from '../review/diff-view';
import { signals } from '../review/signals';
import { Link } from '../shell/router';
import { CheckIcon, ReviewIcon } from '../shell/icons';
import { shortVersion } from '../shell/identity';
import { ListSkeleton } from '../shell/skeleton';

export function ChangesTab({ u }: { u: UnitDetails }) {
  const d = useLive(() => api.diff(u.id), [u.id], u.id);
  if (!d.data) return <ListSkeleton rows={6} />;
  const files = d.data.files;
  if (!files.length)
    return (
      <div className="page">
        <div className="ok-line">
          <CheckIcon /> Matches {shortVersion(u.version)}: nothing changed
        </div>
      </div>
    );
  const flags = signals(files);
  const add = files.reduce((n, f) => n + f.additions, 0);
  const del = files.reduce((n, f) => n + f.deletions, 0);
  return (
    <div className="page">
      <div className="toolbar">
        <b>
          {files.length} file{files.length === 1 ? '' : 's'} changed
        </b>
        <span className="add">+{add}</span>
        <span className="del">−{del}</span>
        <span className="muted small">against {d.data.base ? shortVersion(d.data.base) : 'nothing (new unit)'}</span>
        <span className="grow" />
        <Link to={`/review?unit=${encodeURIComponent(u.id)}`} className="btn verify" title="Contract, red flags, what it reaches and its checks">
          <ReviewIcon size={14} /> Review this change
        </Link>
      </div>
      {flags.length > 0 && (
        <div className="flags compact">
          {flags.map((f, i) => (
            <div key={i} className={`flag ${f.level}`}>
              <span className={`chip ${f.level === 'high' ? 'breaking' : f.level === 'medium' ? 'review' : ''}`}>{f.level}</span>
              <b>{f.title}</b>
              <code className="muted">{f.path ? `${f.path}${f.line ? `:${f.line}` : ''}` : ''}</code>
            </div>
          ))}
        </div>
      )}
      {files.map((f) => (
        <DiffView key={f.path} f={f} />
      ))}
    </div>
  );
}
