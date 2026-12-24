// Dependencies as a flow: who uses it → the unit → the units it uses; packages below, by lifecycle.
import type { UnitDetails } from '../api';
import { Avatar } from '../shell/avatar';
import { Link, unitPath } from '../shell/router';

export function DependenciesTab({ u }: { u: UnitDetails }) {
  const unitDeps = u.dependencies.filter((d) => d.component);
  const pkgs = u.dependencies.filter((d) => !d.component);
  const left = u.dependents.slice(0, 14);
  const right = unitDeps.slice(0, 14);
  const rows = Math.max(left.length, right.length, 1);
  const H = Math.max(220, rows * 40 + 40);
  const y = (i: number, n: number) => (H / (n + 1)) * (i + 1);
  return (
    <div className="page wide">
      <div className="flow" style={{ height: H }}>
        <svg className="flow-lines" viewBox={`0 0 1000 ${H}`} preserveAspectRatio="none">
          {left.map((_, i) => (
            <path key={'l' + i} d={`M300,${y(i, left.length)} C400,${y(i, left.length)} 400,${H / 2} 430,${H / 2}`} />
          ))}
          {right.map((_, i) => (
            <path key={'r' + i} d={`M570,${H / 2} C600,${H / 2} 600,${y(i, right.length)} 700,${y(i, right.length)}`} />
          ))}
        </svg>
        <div className="flow-col left">
          <div className="eyebrow">Used by · {u.dependents.length}</div>
          {left.map((d, i) => (
            <Link key={d} to={unitPath(d, 'dependencies')} className="flow-node" style={{ top: y(i, left.length) }}>
              <Avatar id={d} size="xs" />
              {d.split('/').pop()}
            </Link>
          ))}
          {!left.length && <div className="muted small flow-empty">nothing uses it</div>}
        </div>
        <div className="flow-center" style={{ top: H / 2 }}>
          <Avatar id={u.id} size="md" />
          <b>{u.name.split('/').pop()}</b>
        </div>
        <div className="flow-col right">
          <div className="eyebrow">Uses · {unitDeps.length} units</div>
          {right.map((d, i) => (
            <Link key={d.id} to={unitPath(d.component!, 'dependencies')} className="flow-node" style={{ top: y(i, right.length) }}>
              <Avatar id={d.component!} size="xs" />
              {d.component!.split('/').pop()}
              <span className="muted small mono">{d.version.slice(0, 8)}</span>
            </Link>
          ))}
          {!right.length && <div className="muted small flow-empty">no unit dependencies</div>}
        </div>
      </div>
      {(u.dependents.length > 14 || unitDeps.length > 14) && <div className="muted small">Showing 14 per side.</div>}
      {(['runtime', 'peer', 'dev'] as const).map((l) => {
        const ps = pkgs.filter((p) => p.lifecycle === l);
        return ps.length ? (
          <section key={l}>
            <div className="eyebrow">
              {l} packages · {ps.length}
            </div>
            <div className="chips">
              {ps.map((p) => (
                <span key={p.id} className="chip pkg">
                  {p.id} <span className="muted">{p.version}</span>
                </span>
              ))}
            </div>
          </section>
        ) : null;
      })}
    </div>
  );
}
