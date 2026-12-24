// The selected unit on the map: identity, contract size, who uses it, and the way in.
import { api, useLive, type Unit } from '../api';
import { Avatar } from '../shell/avatar';
import { Link, unitPath } from '../shell/router';
import { shortVersion, shortEnv } from '../shell/identity';
import { StatusPills, Lang } from '../components/badges';

export function UnitCard({ u }: { u: Unit }) {
  const d = useLive(() => api.unit(u.id), [u.id], u.id);
  const a = useLive(() => api.api(u.id), [u.id], u.id);
  return (
    <div className="panel">
      <div className="unit-head">
        <Avatar id={u.id} size="lg" />
        <div>
          <div className="muted small mono">{u.scope}</div>
          <h2 className="panel-title">{u.name}</h2>
        </div>
      </div>
      <div className="chips">
        <span className="chip kind">{u.kind}</span>
        <Lang language={u.language} />
        <span className="chip mono">{shortVersion(u.version)}</span>
      </div>
      <StatusPills c={u} />
      <div className="kv">
        <span>env</span>
        <code>{shortEnv(u.env)}</code>
        <span>package</span>
        <code>{u.packageName}</code>
        <span>public API</span>
        <b>{a.data ? `${a.data.items.length} exports` : '…'}</b>
        <span>used by</span>
        <b>{u.usedBy}</b>
      </div>
      {a.data && a.data.items.length > 0 && (
        <div className="term mini">
          {a.data.items.slice(0, 5).map((i) => (
            <div key={i.name} className="sig">
              {i.signature.split('\n')[0]}
            </div>
          ))}
          {a.data.items.length > 5 && <div className="muted">+{a.data.items.length - 5} more</div>}
        </div>
      )}
      {d.data && d.data.dependents.length > 0 && (
        <>
          <div className="eyebrow">Used by</div>
          <div className="chips">
            {d.data.dependents.slice(0, 10).map((x) => (
              <Link key={x} to={unitPath(x)} className="chip link">
                {x.split('/').pop()}
              </Link>
            ))}
          </div>
        </>
      )}
      <Link to={unitPath(u.id)} className="btn primary wide">
        Open {u.name.split('/').pop()} →
      </Link>
    </div>
  );
}
