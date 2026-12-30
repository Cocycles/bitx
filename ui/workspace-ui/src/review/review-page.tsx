// Review: the changed units ordered by risk; for each, what changed in its contract, the red flags, what it
// reaches, its checks, and its diff with flagged lines first. Marking a unit reviewed is kept locally.
import { useEffect, useMemo, useState } from 'react';
import { Avatar } from '../shell/avatar';
import { stepPath, useVerification } from './verification';
import { DiffView } from './diff-view';
import { LinkedOutput } from './linked-output';
import { StepIcon } from './change-panel';
import { Link, unitPath, navigate, useSearch } from '../shell/router';
import { shortVersion } from '../shell/identity';
import { CheckIcon, ReviewIcon } from '../shell/icons';
import type { ChangedUnit } from '../api';
import { Overview } from './overview';
import { EmptyReview } from './empty-review';
import { StepDetail } from './step-detail';
import s from './review-page.module.css';
import { cx } from '../shell/cx';

const REVIEWED_KEY = 'bitx.reviewed';

export function ReviewPage() {
  const v = useVerification();
  const changed = v.changes?.changed ?? [];
  const [reviewed, setReviewed] = useState<Record<string, string>>(() => JSON.parse(localStorage.getItem(REVIEWED_KEY) ?? '{}'));
  const risk = (c: ChangedUnit) => {
    const fl = v.flags[c.id] ?? [];
    if (!c.files) return -1;
    return (v.breakingUnits.has(c.id) ? 100 : 0) + fl.filter((f) => f.level === 'high').length * 20 + fl.filter((f) => f.level === 'medium').length * 6 + c.dependents.length * 3 + (c.additions + c.deletions) / 40 + c.status.issues.length * 30;
  };
  const ordered = useMemo(() => [...changed].sort((a, b) => risk(b) - risk(a)), [changed, v.flags, v.breakingUnits]); // eslint-disable-line react-hooks/exhaustive-deps
  const search = useSearch();
  const param = search.get('unit');
  const stepParam = search.get('step');
  // no unit picked: the overview (verdict, what to fix, what to decide, the checks)
  const current = param ? ordered.find((c) => c.id === param) : undefined;
  // a unit is reviewed for its current diff: a new change clears the mark
  const sig = (c: ChangedUnit) => `${c.additions}:${c.deletions}:${c.files}`;
  const isReviewed = (c: ChangedUnit) => reviewed[c.id] === sig(c);
  const toggle = (c: ChangedUnit) => {
    const next = { ...reviewed };
    if (isReviewed(c)) delete next[c.id];
    else next[c.id] = sig(c);
    setReviewed(next);
    localStorage.setItem(REVIEWED_KEY, JSON.stringify(next));
  };
  if (v.loading && !v.changes) return <div className="page muted">Reading changes…</div>;
  if (!changed.length) return <EmptyReview />;
  const done = ordered.filter(isReviewed).length;
  return (
    <div className={cx(s.page, (current || stepParam) && s.picked)}>
      <nav className={s.list}>
        <div className={s.progress}>
          <div className="eyebrow verify">Review</div>
          <b>
            {done}/{ordered.length} reviewed
          </b>
          <span className="bar">
            <i style={{ width: `${(done / ordered.length) * 100}%` }} />
          </span>
        </div>
        <button className={cx(s.item, s.overviewItem, !current && !stepParam && s.active)} onClick={() => navigate('/review')}>
          <span className="tile sm plain">
            <ReviewIcon size={14} />
          </span>
          <span className={s.id}>
            <b>Overview</b>
            <span className="muted small">
              {v.blockers.length ? `${v.blockers.length} to fix · ` : ''}
              {v.decisions.length} to decide
            </span>
          </span>
        </button>
        {ordered.map((c) => {
          const r = risk(c);
          const level = r < 0 ? (c.status.change === 'deps' ? 'deps' : 'config') : r >= 60 ? 'high' : r >= 15 ? 'medium' : 'low';
          return (
            <button key={c.id} className={cx(s.item, c === current && s.active, isReviewed(c) && s.done)} onClick={() => navigate(`/review?unit=${encodeURIComponent(c.id)}`)}>
              {isReviewed(c) ? <span className="tile sm plain done-tile"><CheckIcon size={14} /></span> : <Avatar id={c.id} size="sm" />}
              <span className={s.id}>
                <b>{c.name.split('/').pop()}</b>
                <span className="muted small">
                  {c.files ? (
                    <>
                      {c.files} file{c.files === 1 ? '' : 's'} · <span className="add">+{c.additions}</span> <span className="del">−{c.deletions}</span>
                    </>
                  ) : (
                    (c.status.change === 'deps' ? 'dependencies: ' : '') + (c.status.reasons[0]?.replace(/^\w*[dD]ependencies:\s*/, '') ?? 'config changed')
                  )}
                </span>
              </span>
              <span className={cx(s.risk, s[level])}>{level}</span>
            </button>
          );
        })}
        <div className={s.steps}>
          {v.steps.map((st, i) => (
            <button key={st.key} className={cx('step mini look', st.state, !current && stepParam === st.key && s.activeStep)} onClick={() => navigate(stepPath(st.key))}>
              <StepIcon state={st.state} n={i + 1} />
              <b>{st.title}</b>
              <span className="step-val">{st.value}</span>
            </button>
          ))}
        </div>
      </nav>
      {/* on a phone the list is its own screen: a picked unit or step comes back to it */}
      {(current || stepParam) && (
        <Link to="/review" className={s.back}>
          ← All changes <span className="muted">{done}/{changed.length} reviewed</span>
        </Link>
      )}
      {current ? <UnitReview key={current.id} c={current} reviewed={isReviewed(current)} onToggle={() => toggle(current)} /> : (
        <div className={s.main}>
          {stepParam === 'contract' || stepParam === 'impact' ? <StepDetail step={stepParam} /> : <Overview />}
        </div>
      )}
    </div>
  );
}

/** a check in progress: what bitx is running, on how many units, for how long - never a bare spinner */
function Running({ task, units, since }: { task: string; units: number; since: number }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const secs = Math.max(0, Math.round((now - since) / 1000));
  return (
    <div className={s.running}>
      <span className="spin" />
      <span>
        <code>bitx {task}</code> on {units} unit{units === 1 ? '' : 's'}
      </span>
      <span className="muted small">{secs < 60 ? `${secs}s` : `${Math.floor(secs / 60)}m ${secs % 60}s`}</span>
    </div>
  );
}

function UnitReview({ c, reviewed, onToggle }: { c: ChangedUnit; reviewed: boolean; onToggle: () => void }) {
  const v = useVerification();
  const contract = v.contracts[c.id];
  const diff = v.diffs[c.id];
  const flags = v.flags[c.id] ?? [];
  const flaggedLines = useMemo(() => {
    const m = new Map<string, Set<number>>();
    flags.forEach((f) => f.path && (f.lines ?? (f.line ? [f.line] : [])).forEach((l) => (m.get(f.path!) ?? m.set(f.path!, new Set()).get(f.path!)!).add(l)));
    return m;
  }, [flags]);
  // a clicked flag: its line in the diff below, opened, scrolled to and flashed (seq: clicking the same flag again
  // scrolls again)
  const [target, setTarget] = useState<{ path: string; line?: number; seq: number } | null>(null);
  const jump = (path: string, line?: number) => setTarget((t) => ({ path, line, seq: (t?.seq ?? 0) + 1 }));
  // opened from the overview at a file and line (?path=&line=): go there
  const search = useSearch();
  const at = `${search.get('path') ?? ''}:${search.get('line') ?? ''}`;
  useEffect(() => {
    const p = search.get('path');
    if (p) jump(p, Number(search.get('line')) || undefined);
  }, [at]); // eslint-disable-line react-hooks/exhaustive-deps
  const files = useMemo(() => {
    const fs = [...(diff?.files ?? [])];
    const score = (p: string, test: boolean) => (flaggedLines.has(p) ? 0 : test ? 2 : 1);
    return fs.sort((a, b) => score(a.path, a.test) - score(b.path, b.test) || b.additions + b.deletions - (a.additions + a.deletions));
  }, [diff, flaggedLines]);
  const results = (['test', 'check-types', 'lint'] as const).flatMap((t) => (v.checks[t]?.result?.results ?? []).filter((r) => r.ids.includes(c.id) || r.ids.length > 1).map((r) => ({ t, r })));
  // (braced: scrollTo returns a Promise in current browsers, and an effect may only return a cleanup function)
  useEffect(() => {
    document.querySelector('.content')?.scrollTo(0, 0);
  }, [c.id]);
  return (
    <div className={s.main}>
      <header className={s.head}>
        <Avatar id={c.id} size="lg" />
        <div className={s.headId}>
          <div className="muted small mono">{c.scope}</div>
          <h1>{c.name}</h1>
          <div className="chips">
            <span className="chip kind">{c.kind}</span>
            <span className="chip mono">
              {shortVersion(c.version)} → working tree
            </span>
            <span className="chip">
              <span className="add">+{c.additions}</span>&nbsp;<span className="del">−{c.deletions}</span>
            </span>
          </div>
        </div>
        <div className={s.actions}>
          <Link to={unitPath(c.id)} className="btn">Open unit</Link>
          <button className={`btn ${reviewed ? 'ok' : 'primary'}`} onClick={onToggle}>
            {reviewed ? (
              <>
                <CheckIcon /> Reviewed
              </>
            ) : (
              'Mark reviewed'
            )}
          </button>
        </div>
      </header>

      <div className={s.grid}>
        <section className="card">
          <div className="card-h">
            <span className="num">1</span> Contract <span className="muted small">what changed in the API</span>
          </div>
          {!contract ? (
            <div className="muted">Reading the API…</div>
          ) : !contract.base ? (
            <div className="muted">New unit: {contract.exports} public export{contract.exports === 1 ? '' : 's'}, nothing to break yet.</div>
          ) : !contract.changes.length ? (
            <div className="ok-line">
              <CheckIcon /> No public API change · {contract.exports} exports
            </div>
          ) : (
            <div className="api-changes">
              {contract.changes.map((x) => (
                <div key={x.name + x.change} className="api-change">
                  <span className={`chip ${x.verdict}`}>{x.verdict}</span>
                  <code>{x.name}</code>
                  <span className="muted small">{x.reason ?? x.change}</span>
                  {(x.before || x.after) && (
                    <div className="sig-diff">
                      {x.before && <div className="del">− {x.before}</div>}
                      {x.after && <div className="add">+ {x.after}</div>}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>
        <section className="card">
          <div className="card-h">
            <span className="num">2</span> Impact <span className="muted small">what it reaches</span>
          </div>
          {c.dependents.length ? (
            <>
              <div className="muted small">
                Used directly by {c.dependents.length} unit{c.dependents.length === 1 ? '' : 's'}
                {v.breakingUnits.has(c.id) ? ': these may break' : ''}
              </div>
              <div className="chips">
                {c.dependents.map((d) => (
                  <Link key={d} to={unitPath(d)} className={`chip link${v.breakingUnits.has(c.id) ? ' breaking' : ''}`}>
                    {d.split('/').pop()}
                  </Link>
                ))}
              </div>
            </>
          ) : (
            <div className="ok-line">
              <CheckIcon /> Nothing in the workspace uses it
            </div>
          )}
        </section>
        <section className="card span2">
          <div className="card-h">
            <span className="num">3</span> Red flags <span className="muted small">patterns worth a look</span>
          </div>
          {!diff ? (
            <div className="muted">Reading the diff…</div>
          ) : !flags.length ? (
            <div className="ok-line">
              <CheckIcon /> None: no skipped tests, silenced errors or leftovers
            </div>
          ) : (
            <div className="flags">
              {flags.map((f, i) => {
                const n = f.lines?.length ?? 0;
                const body = (
                  <>
                    <span className={`chip ${f.level === 'high' ? 'breaking' : f.level === 'medium' ? 'review' : ''}`}>{f.level}</span>
                    <b>
                      {f.title}
                      {n > 1 && <span className={s.flagCount}>×{n}</span>}
                    </b>
                    <code className="muted">
                      {f.path ? `${f.path}${f.line ? `:${f.line}` : ''}` : ''}
                    </code>
                    <span className="flag-detail">{f.detail}</span>
                  </>
                );
                return f.path ? (
                  <button key={i} className={cx('flag', f.level, s.flagButton)} title={n > 1 ? `Lines ${f.lines!.join(', ')} - click to go to the first` : 'Show it in the diff'} onClick={() => jump(f.path!, f.line)}>
                    {body}
                  </button>
                ) : (
                  <div key={i} className={`flag ${f.level}`}>
                    {body}
                  </div>
                );
              })}
            </div>
          )}
        </section>
        <section className="card span2">
          <div className="card-h">
            <span className="num">4</span> Checks <span className="muted small">tests, types and lint on it and what it reaches</span>
            <span className="grow" />
            {(['test', 'check-types', 'lint'] as const).map((t) => (
              <button key={t} className={`btn xs ${v.checks[t]?.state ?? ''}`} disabled={v.checks[t]?.state === 'running'} onClick={() => v.run(t)}>
                {v.checks[t]?.state === 'running' ? <span className="spin" /> : null} {t}
              </button>
            ))}
          </div>
          {(['test', 'check-types', 'lint'] as const).map((t) => {
            const ck = v.checks[t];
            return ck?.state === 'running' ? <Running key={t} task={t} units={ck.units ?? 0} since={ck.since ?? Date.now()} /> : null;
          })}
          {!results.length ? (
            !Object.values(v.checks).some((ck) => ck?.state === 'running') && (
              <div className="muted">Not run yet. types: the changed units and the units that use them directly · tests and lint: the changed units.</div>
            )
          ) : (
            results.map(({ t, r }, i) => (
              <details key={i} className={`check ${r.ok ? 'pass' : 'fail'}`} open={!r.ok}>
                <summary>
                  <span className={`dot ${r.ok ? 'new' : 'issue'}`} /> bitx {t} {r.ids.length === 1 ? r.ids[0] : `${r.ids.length} units`} <span className="muted small">{(r.ms / 1000).toFixed(1)}s</span>
                </summary>
                <LinkedOutput text={r.output.trim().split('\n').slice(-60).join('\n')} />
              </details>
            ))
          )}
        </section>
      </div>

      {!files.length && diff && (
        <div className="card">
          <div className="card-h">No file changed</div>
          <div className="muted small">It differs from its version outside its files:</div>
          <ul className={s.reasons}>{(c.status.reasons.length ? c.status.reasons : ['its configuration']).map((r) => <li key={r}>{r}</li>)}</ul>
        </div>
      )}
      {files.length > 0 && <div className="eyebrow">Diff · {files.length} file{files.length === 1 ? '' : 's'}, flagged first</div>}
      {files.map((f) => (
        <div id={`f-${f.path}`} key={f.path}>
          <DiffView f={f} flagged={flaggedLines.get(f.path)} defaultOpen={files.length < 12 || flaggedLines.has(f.path)} target={target?.path === f.path ? target : undefined} />
        </div>
      ))}
    </div>
  );
}
