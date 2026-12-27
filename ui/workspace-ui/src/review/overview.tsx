// The change at a glance, before any diff: is it ready, what must be fixed, what only a person can decide, and the
// checks. Every row opens its unit at the line.
import { useEffect, useState } from 'react';
import { useVerification } from './verification';
import { LinkedOutput } from './linked-output';
import { navigate } from '../shell/router';
import { CheckIcon } from '../shell/icons';
import type { Decision } from './decisions';
import type { CheckTask } from '../api';
import s from './overview.module.css';
import { cx } from '../shell/cx';

const KIND: Record<Decision['kind'], string> = {
  breaking: 'Breaks callers',
  api: 'API changes to check',
  access: 'Access',
  version: 'Versions',
  deps: 'Dependencies',
  'new-unit': 'New units',
  explained: 'Explained suppressions',
};

const open = (unit: string, path?: string, line?: number) =>
  navigate(`/review?unit=${encodeURIComponent(unit)}${path ? `&path=${encodeURIComponent(path)}${line ? `&line=${line}` : ''}` : ''}`);
const short = (id: string) => id.split('/').slice(-1)[0];

// checks run only when asked (the button): type-checking what a change reaches takes minutes, and an agent changing
// files would keep restarting it
export function Overview() {
  const v = useVerification();
  const changed = v.changes?.changed ?? [];
  const tasks: CheckTask[] = ['check-types', 'test', 'lint'];
  const failing = tasks.filter((t) => v.checks[t]?.state === 'fail');
  const ran = tasks.some((t) => v.checks[t]);
  const stale = ran && v.checkedSig !== v.changeSig;
  const files = changed.reduce((n, c) => n + c.files, 0);
  const add = changed.reduce((n, c) => n + c.additions, 0);
  const del = changed.reduce((n, c) => n + c.deletions, 0);
  // snapped since the last export with nothing changed on top: `bitx export` is what's left for these
  const snapped = changed.filter((c) => c.status.staged > 0 && !c.status.modified && !c.status.new).length;
  const direct = new Set(changed.flatMap((c) => c.dependents));
  const reached = v.changes?.impacted.length ?? 0;
  const toFix = v.blockers.length + failing.length;
  const verdict = toFix
    ? { cls: 'fail', text: `Not ready: ${toFix} to fix` }
    : v.running
      ? { cls: 'running', text: 'Checking…' }
      : !ran
        ? { cls: 'idle', text: v.decisions.length ? `${v.decisions.length} for you to decide · checks not run` : 'Checks not run' }
        : v.decisions.length
          ? { cls: 'warn', text: `Checks pass · ${v.decisions.length} for you to decide` }
          : { cls: 'pass', text: 'Ready' };
  const groups = (Object.keys(KIND) as Decision['kind'][]).map((k) => [k, v.decisions.filter((d) => d.kind === k)] as const).filter(([, ds]) => ds.length);
  return (
    <div className={s.root}>
      <header className={s.head}>
        <div className={cx(s.verdict, s[verdict.cls])}>
          {verdict.cls === 'running' ? <span className="spin" /> : verdict.cls === 'pass' ? <CheckIcon size={16} /> : <span className={s.dot} />}
          {verdict.text}
        </div>
        <div className="muted small">
          {changed.length} unit{changed.length === 1 ? '' : 's'} changed · {files} files · <span className="add">+{add}</span> <span className="del">−{del}</span> · used directly by {direct.size}, reaches {reached}
          {snapped > 0 && (
            <>
              {' '}
              · {snapped === changed.length ? 'all' : snapped} snapped, not exported
            </>
          )}
        </div>
      </header>

      <section className="card">
        <div className="card-h">
          Fix before it's ready <span className="muted small">shortcuts that hide a problem, workspace issues, failing checks</span>
        </div>
        {!toFix ? (
          <div className="ok-line">
            <CheckIcon /> Nothing: no skipped or deleted tests, removed assertions, silenced type errors or secrets{ran && !v.running ? ', and the checks pass' : ''}
          </div>
        ) : (
          <div className={s.rows}>
            {v.blockers.map((b, i) => (
              <button key={i} className={cx(s.row, s.fail)} onClick={() => open(b.unit, b.path, b.line)}>
                <span className={s.mark} />
                <b>{b.title}</b>
                <span className={s.where}>
                  {short(b.unit)}
                  {b.path ? ` · ${b.path}${b.line ? `:${b.line}` : ''}` : ''}
                </span>
                <code className={s.detail}>{b.detail}</code>
              </button>
            ))}
            {failing.map((t) => (
              <div key={t} className={cx(s.row, s.fail)}>
                <span className={s.mark} />
                <b>bitx {t} fails</b>
                <span className={s.where}>click a file below to open it at the line</span>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-h">
          For you to decide <span className="muted small">no check can judge these</span>
        </div>
        {!groups.length ? (
          <div className="ok-line">
            <CheckIcon /> Nothing: no breaking API changes, version bumps, access changes or explained suppressions
          </div>
        ) : (
          groups.map(([k, ds]) => (
            <div key={k} className={s.group}>
              <div className={s.kind}>
                {KIND[k]} <span className={s.kindCount}>{ds.length}</span>
              </div>
              {ds.map((d, i) => (
                <button key={i} className={cx(s.row, s[d.kind])} onClick={() => open(d.unit, d.path, d.line)}>
                  <span className={s.mark} />
                  <b>{d.title}</b>
                  <span className={s.where}>
                    {short(d.unit)}
                    {d.path ? ` · ${d.path}${d.line ? `:${d.line}` : ''}` : ''}
                  </span>
                  {d.kind === 'explained' ? (
                    <span className={s.detail}>“{d.detail}”</span>
                  ) : d.before || d.after ? (
                    <span className={s.ba}>
                      {d.before && <code className={s.before}>− {d.before}</code>}
                      {d.after && <code className={s.after}>+ {d.after}</code>}
                    </span>
                  ) : (
                    d.detail && <span className={s.detail}>{d.detail}</span>
                  )}
                </button>
              ))}
            </div>
          ))
        )}
      </section>

      <section className="card">
        <div className="card-h">
          Checks <span className="muted small">types: the changed units and the units that use them directly · tests and lint: the changed units</span>
          <span className="grow" />
          <button className="btn xs" disabled={v.running} onClick={() => void v.verifyAll()}>
            {ran ? 'run again' : 'run checks'}
          </button>
        </div>
        {stale && !v.running && <div className={s.stale}>Files changed since these ran - run again to update.</div>}
        <div className={s.checks}>
          {tasks.map((t) => {
            const ck = v.checks[t];
            const out = ck?.result?.results.filter((r) => !r.ok).map((r) => r.output.trim().split('\n').slice(-40).join('\n')).join('\n');
            return (
              <div key={t} className={cx(s.check, s[ck?.state ?? 'idle'])}>
                <div className={s.checkHead}>
                  {ck?.state === 'running' ? <span className="spin" /> : ck?.state === 'pass' ? <CheckIcon size={14} /> : <span className={s.dot} />}
                  <code>bitx {t}</code>
                  <span className="muted small">{ck?.state === 'running' ? <Elapsed since={ck.since} units={ck.units} /> : ck?.state === 'pass' ? 'passed' : ck?.state === 'fail' ? 'failed' : 'not run'}</span>
                </div>
                {ck?.state === 'fail' && out && <LinkedOutput text={out} />}
              </div>
            );
          })}
        </div>
      </section>
    </div>
  );
}

function Elapsed({ since, units }: { since?: number; units?: number }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const s = Math.max(0, Math.round((now - (since ?? now)) / 1000));
  return (
    <>
      {units} unit{units === 1 ? '' : 's'} · {s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`}
    </>
  );
}
