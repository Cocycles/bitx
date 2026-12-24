// The change, step by step: Contract → Impact → Tests → Builds → Lint, each answered with evidence; red flags;
// attempts; and the brief that goes back to the agent.
import { useState } from 'react';
import { stepPath, useVerification, type StepState } from './verification';
import { Link, navigate, unitPath } from '../shell/router';
import { CheckIcon, CopyIcon, ReviewIcon } from '../shell/icons';
import type { CheckTask } from '../api';

export function StepIcon({ state, n }: { state: StepState; n: number }) {
  return <span className={`step-ic ${state}`}>{state === 'pass' ? <CheckIcon size={13} /> : state === 'fail' ? '✕' : state === 'running' ? <span className="spin" /> : state === 'warn' ? '!' : n}</span>;
}

export function ChangePanel() {
  const v = useVerification();
  const [copied, setCopied] = useState(false);
  const changed = v.changes?.changed ?? [];
  const code = changed.filter((c) => c.status.change === 'code');
  if (!changed.length) return null;
  const allFlags = Object.values(v.flags).flat();
  const high = allFlags.filter((f) => f.level === 'high').length;
  const running = Object.values(v.checks).some((c) => c?.state === 'running');
  const copy = async () => {
    await navigator.clipboard.writeText(v.brief());
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };
  return (
    <div className="panel change-panel">
      <div className="eyebrow verify">Verify</div>
      <h2 className="panel-title">
        {code.length} code change{code.length === 1 ? '' : 's'}
        {changed.length > code.length && <span className="muted"> · {changed.length - code.length} dependency update{changed.length - code.length > 1 ? 's' : ''}</span>}
      </h2>
      <div className="muted small">
        reaching {v.changes?.impacted.length ?? 0} more · against their last version
      </div>
      <div className="changed-list">
        {[...changed].sort((a, b) => b.files - a.files || b.additions - a.additions).slice(0, 6).map((c) => (
          <Link key={c.id} to={`/review?unit=${encodeURIComponent(c.id)}`} className="changed-row">
            <span className="mono">{c.name.split('/').pop()}</span>
            {v.breakingUnits.has(c.id) && <span className="chip breaking">breaking</span>}
            {c.files ? (
              <span className="diff-stat small">
                <b className="add">+{c.additions}</b> <b className="del">−{c.deletions}</b>
              </span>
            ) : (
              <span className="muted small">{c.status.change === 'deps' ? 'deps' : 'config'}</span>
            )}
          </Link>
        ))}
        {changed.length > 6 && <Link to="/review" className="muted small">+{changed.length - 6} more</Link>}
      </div>
      <div className="steps">
        {v.steps.map((s, i) => (
          <div key={s.key} className={`step look ${s.state}`} role="link" tabIndex={0} onClick={() => navigate(stepPath(s.key))} onKeyDown={(e) => e.key === 'Enter' && navigate(stepPath(s.key))}>
            <StepIcon state={s.state} n={i + 1} />
            <div className="step-text">
              <b>{s.title}</b>
              <span>{s.question}</span>
            </div>
            <span className="step-val">
              {s.state === 'idle' && (s.key === 'test' || s.key === 'check-types' || s.key === 'lint') ? (
                <button
                  className="btn xs"
                  onClick={(e) => {
                    e.stopPropagation();
                    void v.run(s.key as CheckTask);
                  }}
                >
                  Run
                </button>
              ) : (
                s.value
              )}
            </span>
          </div>
        ))}
      </div>
      {allFlags.length > 0 && (
        <Link to="/review" className={`flags-summary${high ? ' high' : ''}`}>
          <ReviewIcon size={14} /> {allFlags.length} review flag{allFlags.length > 1 ? 's' : ''}
          {high ? ` · ${high} high` : ''}
        </Link>
      )}
      <div className="panel-actions">
        <button className="btn primary" disabled={running} onClick={v.verifyAll}>
          {running ? 'Verifying…' : 'Verify all'}
        </button>
        <button className="btn" onClick={copy}>
          {copied ? <CheckIcon /> : <CopyIcon />} {copied ? 'Copied' : 'Brief for agent'}
        </button>
      </div>
      {v.attempts.length > 0 && (
        <div className="attempts">
          <div className="eyebrow">Attempts</div>
          {v.attempts
            .slice(-4)
            .reverse()
            .map((a, i) => {
              const failed = Object.values(a.steps).includes('fail');
              return (
                <div key={a.at} className="attempt" title={a.summary}>
                  <span className={`dot ${failed ? 'issue' : 'new'}`} />
                  <span>{i === 0 ? 'Latest' : `#${v.attempts.length - i}`}</span>
                  <span className="muted small">{new Date(a.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</span>
                  <span className={`small ${failed ? 'red' : 'green'}`}>{failed ? 'issues' : 'all clear'}</span>
                </div>
              );
            })}
        </div>
      )}
      <Link to="/review" className="btn ghost wide">
        Open review →
      </Link>
      {changed.length === 1 && <Link to={unitPath(changed[0]!.id, 'changes')} className="muted small center">or the unit's changes</Link>}
    </div>
  );
}
