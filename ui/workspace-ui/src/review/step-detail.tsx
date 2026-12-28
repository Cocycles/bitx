// A verification step opened: its evidence and what to do about it. Contract: every public API change of the changed
// units with its verdict. Impact: where the units using them use what changed, file and line - and how many use
// nothing that changed.
import { useVerification } from './verification';
import { navigate, unitPath } from '../shell/router';
import { CheckIcon } from '../shell/icons';
import type { ApiChange } from '../api';
import o from './overview.module.css';
import s from './step-detail.module.css';
import { cx } from '../shell/cx';
import { shortVersion } from '../shell/identity';

const short = (id: string) => id.split('/').slice(-1)[0];
const VERDICT: Record<string, string> = { breaking: 'breaking', review: 'to check', feature: 'added', compatible: 'compatible', internal: 'internal' };
const RANK: Record<string, number> = { breaking: 0, review: 1, feature: 2, compatible: 3, internal: 4 };

export function StepDetail({ step }: { step: string }) {
  return step === 'impact' ? <ImpactDetail /> : <ContractDetail />;
}

function Head({ title, question, state, value }: { title: string; question: string; state: string; value: string }) {
  return (
    <header className={s.head}>
      <button className="btn ghost xs" onClick={() => navigate('/review')}>
        ← Overview
      </button>
      <h2 className={s.title}>
        {title} <span className="muted">· {question}</span>
      </h2>
      <div className={cx(s.value, s[state])}>{value}</div>
    </header>
  );
}

function ContractDetail() {
  const v = useVerification();
  const step = v.steps.find((x) => x.key === 'contract')!;
  const changed = v.changes?.changed ?? [];
  const units = changed.map((c) => ({ c, ct: v.contracts[c.id] })).filter(({ ct }) => ct?.changes.length);
  const count = (k: string) => Object.values(v.contracts).reduce((n, c) => n + (c[k as 'breaking'] ?? 0), 0);
  const since = changed.some((c) => c.sinceExport) ? 'the last export' : 'their last version';
  return (
    <div className={s.root}>
      <Head title="Contract" question={`what changed in the public API since ${since}`} state={step.state} value={step.value} />
      <section className={s.legend}>
        <span>
          <span className="chip breaking">breaking</span> callers break: removed, or now required
        </span>
        <span>
          <span className="chip review">to check</span> bitx can't tell: a type widened or narrowed, a return type or default changed
        </span>
        <span>
          <span className="chip feature">added</span> new exports: a minor version, nothing breaks
        </span>
      </section>
      <section className={cx('card', s.todo, s[step.state])}>
        <div className="card-h">What to do</div>
        {count('breaking') ? (
          <p>
            Breaking changes stay only if you mean to release a major version. Otherwise ask the agent to keep the old form working - see <b>Impact</b>{' '}
            for where it's used.
          </p>
        ) : count('review') ? (
          <p>
            For each change <b>to check</b>, decide whether it's intended. If not, have it reverted. If it is, it's either a minor or a major version - <b>Impact</b>{' '}
            shows whether any unit using it is affected.
          </p>
        ) : (
          <p className="ok-line">
            <CheckIcon /> Nothing to do: {count('feature') ? 'only additions, a minor version' : 'the public API is unchanged'}.
          </p>
        )}
      </section>
      {units.map(({ c, ct }) => (
        <section key={c.id} className="card">
          <div className="card-h">
            <button className={s.unit} onClick={() => navigate(`/review?unit=${encodeURIComponent(c.id)}`)}>
              {c.id}
            </button>
            <span className="muted small">against {ct!.base ? shortVersion(ct!.base) : 'nothing (new)'}</span>
          </div>
          <div className={o.rows}>
            {[...ct!.changes].sort((a, b) => (RANK[a.verdict] ?? 9) - (RANK[b.verdict] ?? 9)).map((x, i) => (
              <Change key={i} x={x} />
            ))}
          </div>
        </section>
      ))}
      {!units.length && changed.length > 0 && (
        <div className="card ok-line">
          <CheckIcon /> No public API change in {changed.length} changed unit{changed.length === 1 ? '' : 's'}.
        </div>
      )}
    </div>
  );
}

function Change({ x }: { x: ApiChange }) {
  return (
    <div className={cx(o.row, s.change)}>
      <span className={cx('chip', x.verdict)}>{VERDICT[x.verdict] ?? x.verdict}</span>
      <b>
        <code>{x.name}</code> <span className="muted small">{x.kind} {x.change}</span>
      </b>
      <span />
      {x.reason && <span className={o.detail}>{x.reason}</span>}
      {(x.before || x.after) && (
        <span className={o.ba}>
          {x.before && <code className={o.before}>− {x.before}</code>}
          {x.after && <code className={o.after}>+ {x.after}</code>}
        </span>
      )}
    </div>
  );
}

function ImpactDetail() {
  const v = useVerification();
  const step = v.steps.find((x) => x.key === 'impact')!;
  const changed = v.changes?.changed ?? [];
  const reached = v.changes?.impacted ?? [];
  const direct = new Set(changed.flatMap((c) => c.dependents));
  const risky = Object.values(v.contracts).reduce((n, c) => n + c.breaking + c.review, 0);
  const hit = (v.impact?.dependents ?? []).filter((d) => d.uses.length || d.verdict === 'unknown');
  const safe = (v.impact?.dependents ?? []).filter((d) => !d.uses.length && d.verdict !== 'unknown').length;
  return (
    <div className={s.root}>
      <Head title="Impact" question="does anything using it break" state={step.state} value={step.value} />
      <p className="muted">
        The change reaches {reached.length} unit{reached.length === 1 ? '' : 's'}, {direct.size} of them directly. Reaching a unit isn't a problem - using
        something that changed in a way that can break it is.{' '}
        {v.impact?.checked ? `bitx read the code of the ${v.impact.checked} that use a unit whose API changed.` : ''}
      </p>
      <section className={cx('card', s.todo, s[step.state])}>
        <div className="card-h">What to do</div>
        {!v.impact ? (
          <p className="muted">Reading the dependents' code…</p>
        ) : !risky ? (
          <p className="ok-line">
            <CheckIcon /> Nothing to do: no API change can break a caller, so the {reached.length} units it reaches keep working as they did. <b>Builds</b> proves it.
          </p>
        ) : !hit.length ? (
          <p className="ok-line">
            <CheckIcon /> Nothing to do: none of the {v.impact.checked} direct users uses what changed.
          </p>
        ) : (
          <p>
            Open each use below. A <span className="chip breaking">breaks</span> needs the call fixed, or the change made compatible. A{' '}
            <span className="chip review">to check</span> works or not depending on how it's used - read the line, or run <b>Builds</b> to type-check them. <b>Brief for agent</b> includes these lines.
          </p>
        )}
      </section>
      {hit.map((d) => (
        <section key={d.id} className="card">
          <div className="card-h">
            <button className={s.unit} onClick={() => navigate(unitPath(d.id))}>
              {d.id}
            </button>
            <span className={cx('chip', d.verdict === 'breaks' ? 'breaking' : 'review')}>{d.verdict === 'breaks' ? 'breaks' : d.verdict === 'unknown' ? "couldn't read" : 'to check'}</span>
          </div>
          <div className={o.rows}>
            {d.uses.map((u, i) => (
              <button key={i} className={cx(o.row, s.change)} onClick={() => navigate(`${unitPath(d.id, 'code')}/${u.file}?line=${u.line}`)}>
                <span className={cx('chip', u.verdict === 'breaks' ? 'breaking' : u.verdict === 'safe' ? 'compatible' : 'review')}>{u.verdict === 'breaks' ? 'breaks' : u.verdict === 'safe' ? 'safe' : 'to check'}</span>
                <b>
                  <code>{u.export}</code> <span className="muted small">from {short(u.package)}</span>
                </b>
                <span className={o.where}>
                  {u.file}:{u.line}
                </span>
                <span className={o.detail}>{u.note}</span>
              </button>
            ))}
          </div>
        </section>
      ))}
      {v.impact && risky > 0 && safe > 0 && (
        <div className="card ok-line">
          <CheckIcon /> {safe} direct user{safe === 1 ? '' : 's'} import{safe === 1 ? 's' : ''} the changed units without using what changed.
        </div>
      )}
    </div>
  );
}
