// A unit, as in the legacy UI: its live Overview and Compositions first, then API, code, dependencies,
// changes (when it has any) and history.
import { useEffect } from 'react';
import { api, useLive, type UnitDetails } from '../api';
import { Avatar } from '../shell/avatar';
import { Link, unitPath } from '../shell/router';
import { shortVersion, shortEnv } from '../shell/identity';
import { StatusPills, Lang } from './badges';
import { EnvIcon } from './env-icon';
import { UnitSkeleton } from '../shell/skeleton';
import { MINIMAL } from '../shell/minimal';
import { OverviewTab, CompositionsTab } from '../docs/preview-tab';
import { ApiTab } from '../code/api-tab';
import { CodeTab } from '../code/code-tab';
import { ChangesTab } from '../changes/changes-tab';
import { DependenciesTab } from '../graph/dependencies-tab';
import { HistoryTab } from '../changes/history-tab';
import { BoxIcon, CodeIcon, ClockIcon, DocIcon, FileIcon, FlowIcon, LayersIcon, CopyIcon, ExternalIcon } from '../shell/icons';

/// the unit's page on bit.cloud (`owner.scope/name` → bit.cloud/owner/scope/name); none for a unit never exported
/// or a scope with no owner (a local, bare scope)
function cloudUrl(u: UnitDetails): string | null {
  if (u.status.new) return null;
  const dot = u.scope.indexOf('.');
  if (dot < 1) return null;
  return `https://bit.cloud/${u.scope.slice(0, dot)}/${u.scope.slice(dot + 1)}/${u.name}`;
}

export function UnitPage({ id, tab }: { id: string; tab: string }) {
  const { data: u, error } = useLive(() => api.unit(id), [id], id);
  const a = useLive(() => api.api(id), [id], id);
  const ct = useLive(() => api.contract(id), [id], id);
  // the tabs' data while the unit is open, so a tab opens with it (history asks the remote scope: seconds)
  const mainFile = u?.mainFile;
  useEffect(() => {
    if (!mainFile) return;
    const t = setTimeout(() => {
      api.history(id).catch(() => {});
      api.file(id, mainFile).catch(() => {});
    }, 300);
    return () => clearTimeout(t);
  }, [id, mainFile]);
  // a failed reload keeps the unit on screen: the error replaces the page only when there's nothing to show
  if (error && !u) return <div className="page error">{error}</div>;
  if (!u) return <UnitSkeleton />;
  const [main, ...rest] = tab.split('/');
  const sub = rest.join('/');
  const changed = u.status.modified || u.status.new;
  const cloud = cloudUrl(u);
  const tabs = [
    ['overview', 'Overview', DocIcon, null],
    ['preview', 'Preview', LayersIcon, u.compositions.length || null],
    ['api', 'API', BoxIcon, a.data?.items.length ?? null],
    ['code', 'Code', CodeIcon, u.files.length],
    // minimal mode (inside Hope's panel): what the unit is, how it looks, its API and code - not its history
    ...(MINIMAL
      ? []
      : ([
          ['dependencies', 'Dependencies', FlowIcon, u.dependencies.length || null],
          ...(changed ? [['changes', 'Changes', FileIcon, null] as const] : []),
          ['history', 'History', ClockIcon, u.history.length || null],
        ] as const)),
  ] as const;
  const full = main === 'overview' || main === 'compositions' || main === 'preview' || main === 'code';
  return (
    <div className={`unit${full ? ' full' : ''}`}>
      <header className="unit-head2">
        <div className="unit-title">
          <Avatar id={u.id} size="lg" />
          <div className="unit-name">
            <div className="mono muted small">{u.scope}/{u.name.includes('/') ? u.name.slice(0, u.name.lastIndexOf('/') + 1) : ''}</div>
            <h1>{u.name.split('/').pop()}</h1>
          </div>
          <div className="chips">
            <span className="chip mono" title={u.version}>{shortVersion(u.version)}</span>
            <span className="chip kind">{u.kind}</span>
            <Lang language={u.language} />
            <span className="chip mono" title={u.env ?? ''}><EnvIcon icon={u.envIcon} env={u.env} size={12} />{shortEnv(u.env)}</span>
            {u.dependents.length > 0 && (
              <Link to={unitPath(u.id, 'dependencies')} className="chip link">
                used by {u.dependents.length}
              </Link>
            )}
            {ct.data && ct.data.breaking > 0 && <span className="chip breaking">{ct.data.breaking} breaking</span>}
            <StatusPills c={u} />
          </div>
          <div className="grow" />
          {!MINIMAL && (
          <>
          <button className="chip link mono" title="Copy the install command" onClick={() => navigator.clipboard?.writeText(`npm i ${u.packageName}`)}>
            <CopyIcon size={12} /> <span className="pkg-name">{u.packageName}</span>
          </button>
          {cloud && (
            <a className="chip link" href={cloud} target="_blank" rel="noreferrer" title="Open this unit on bit.cloud">
              <ExternalIcon size={12} /> bit.cloud
            </a>
          )}
          </>
          )}
          {changed && (
            <Link to={`/review?unit=${encodeURIComponent(u.id)}`} className="btn small">
              Review change
            </Link>
          )}
        </div>
        {u.status.issues.length > 0 && <div className="issues">{u.status.issues.join(' · ')}</div>}
        <nav className="tabs">
          {tabs.map(([t, label, Icon, count]) => (
            <Link key={t} to={unitPath(u.id, t)} className={main === t || (t === 'preview' && main === 'compositions') ? 'tab active' : 'tab'}>
              <Icon size={15} /> {label}
              {t === 'changes' && <span className="dot modified" />}
              {count != null && <span className="count">{count}</span>}
            </Link>
          ))}
        </nav>
      </header>
      <div className="tab-body">
        {main === 'overview' && <OverviewTab u={u} />}
        {/* `compositions/…`: earlier links */}
        {(main === 'preview' || main === 'compositions') && <CompositionsTab u={u} selected={sub} />}
        {main === 'api' && <ApiTab u={u} api={a.data} contract={ct.data} />}
        {main === 'code' && <CodeTab u={u} file={sub || undefined} />}
        {main === 'changes' && <ChangesTab u={u} />}
        {main === 'dependencies' && <DependenciesTab u={u} />}
        {main === 'history' && <HistoryTab u={u} />}
      </div>
    </div>
  );
}
