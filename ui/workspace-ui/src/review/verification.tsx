// The change being verified: which units changed and what they reach, what changed in their contracts, their
// diffs and red flags, and the checks run on them. Shared by the home's change panel and the review page.
import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { api, useLive, type Changes, type CheckResult, type CheckTask, type Contract, type Diff, type Impact } from '../api';
import { signals, type Signal } from './signals';
import { blockers as findBlockers, decisions as findDecisions, type Blocker, type Decision } from './decisions';

export type StepState = 'idle' | 'running' | 'pass' | 'warn' | 'fail';
export type Attempt = { at: number; steps: Record<string, StepState>; summary: string };

type Verification = {
  changes?: Changes;
  loading: boolean;
  contracts: Record<string, Contract>;
  /** each direct dependent's code read for uses of what can break it; null while reading */
  impact: Impact | null;
  diffs: Record<string, Diff>;
  flags: Record<string, Signal[]>;
  /** `units`/`since`: what a running check covers and when it started, to show it working */
  checks: Partial<Record<CheckTask, { state: StepState; result?: CheckResult; units?: number; since?: number }>>;
  run: (task: CheckTask) => Promise<void>;
  verifyAll: () => Promise<void>;
  attempts: Attempt[];
  steps: { key: string; title: string; question: string; state: StepState; value: string }[];
  breakingUnits: Set<string>;
  brief: () => string;
  /** what a person should decide, and what must be fixed - see decisions.ts */
  decisions: Decision[];
  blockers: Blocker[];
  /** the change as it is now, and as it was when the checks last ran: they differ → the results are stale */
  changeSig: string;
  checkedSig: string | null;
  running: boolean;
};

const Ctx = createContext<Verification | null>(null);
export const useVerification = () => useContext(Ctx)!;

/** where a step opens: Contract and Impact their evidence, the checks the overview (their output, run again) */
export const stepPath = (key: string) => (key === 'contract' || key === 'impact' ? `/review?step=${key}` : '/review');

const ATTEMPTS_KEY = 'bitx.attempts';

export function VerificationProvider({ children }: { children: ReactNode }) {
  const { data: changes, loading } = useLive(api.changes, []);
  const [contracts, setContracts] = useState<Record<string, Contract>>({});
  const [diffs, setDiffs] = useState<Record<string, Diff>>({});
  const [checks, setChecks] = useState<Verification['checks']>({});
  const [attempts, setAttempts] = useState<Attempt[]>(() => {
    try {
      return JSON.parse(localStorage.getItem(ATTEMPTS_KEY) ?? '[]');
    } catch {
      return [];
    }
  });
  const changedIds = useMemo(() => (changes?.changed ?? []).map((c) => c.id), [changes]);
  const key = changedIds.join('|');

  // contracts and diffs of the changed units (refetched when the change set or a unit changes)
  useEffect(() => {
    let live = true;
    for (const id of changedIds) {
      api.contract(id).then((c) => live && setContracts((m) => ({ ...m, [id]: c })), () => {});
      api.diff(id).then((d) => live && setDiffs((m) => ({ ...m, [id]: d })), () => {});
    }
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, changes]);

  // the dependents' code, read once every contract is in: which of them use a breaking or to-check change, and where
  const contractsIn = changedIds.length > 0 && changedIds.every((id) => contracts[id]);
  const risky = changedIds.some((id) => (contracts[id]?.breaking ?? 0) + (contracts[id]?.review ?? 0) > 0);
  const contractSig = changedIds.map((id) => `${id}:${contracts[id]?.breaking}:${contracts[id]?.review}`).join('|');
  const [impact, setImpact] = useState<Impact | null>(null);
  useEffect(() => {
    if (!contractsIn) return setImpact(null);
    if (!risky) return setImpact({ checked: 0, dependents: [] });
    let live = true;
    setImpact(null);
    api.impact().then((i) => live && setImpact(i), () => live && setImpact({ checked: 0, dependents: [] }));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [contractsIn, contractSig]);

  const flags = useMemo(() => Object.fromEntries(Object.entries(diffs).map(([id, d]) => [id, signals(d.files)])), [diffs]);
  const breakingUnits = useMemo(() => new Set(Object.entries(contracts).filter(([, c]) => c.breaking > 0).map(([id]) => id)), [contracts]);

  const run = useCallback(
    async (task: CheckTask) => {
      // types: the changed units and their direct dependents - the cheapest proof nothing broke (everything the change
      // reaches, at any depth, can be well over a hundred units: CI's job). tests and lint: the changed units.
      const direct = (changes?.changed ?? []).flatMap((c) => c.dependents);
      const ids = task === 'check-types' ? [...new Set([...changedIds, ...direct])] : changedIds;
      if (!ids.length) return;
      setChecks((c) => ({ ...c, [task]: { state: 'running', units: ids.length, since: Date.now() } }));
      try {
        const result = await api.check(task, ids);
        setChecks((c) => ({ ...c, [task]: { state: result.ok ? 'pass' : 'fail', result } }));
      } catch {
        setChecks((c) => ({ ...c, [task]: { state: 'fail' } }));
      }
    },
    [changedIds, changes],
  );

  const breakingCount = Object.values(contracts).reduce((n, c) => n + c.breaking, 0);
  const featureCount = Object.values(contracts).reduce((n, c) => n + c.feature, 0);
  const reviewCount = Object.values(contracts).reduce((n, c) => n + c.review, 0);
  // amber only for what bitx couldn't judge, and the value says so: additions are a minor version, not a warning
  const contractState: StepState = !changedIds.length ? 'idle' : !contractsIn ? 'running' : breakingCount ? 'fail' : reviewCount ? 'warn' : 'pass';
  const contractValue = !contractsIn
    ? '…'
    : [breakingCount && `${breakingCount} breaking`, reviewCount && `${reviewCount} to check`, !breakingCount && featureCount && `${featureCount} added`].filter(Boolean).join(' · ') || 'compatible';
  const impacted = changes?.impacted ?? [];
  const reached = impacted.length;
  // what the dependents' code does with the changes, not how many there are: reaching 148 units that use nothing that
  // changed is fine
  const breaks = (impact?.dependents ?? []).filter((d) => d.verdict === 'breaks').length;
  const toCheck = (impact?.dependents ?? []).filter((d) => d.verdict === 'review' || d.verdict === 'unknown').length;
  const impactState: StepState = !changedIds.length ? 'idle' : !impact ? 'running' : breaks ? 'fail' : toCheck ? 'warn' : 'pass';
  const impactValue = !impact ? 'reading uses…' : breaks ? `${breaks} break` : toCheck ? `${toCheck} to check` : `${reached} reached · safe`;

  const steps: Verification['steps'] = [
    { key: 'contract', title: 'Contract', question: 'What changed in the API?', state: contractState, value: contractValue },
    { key: 'impact', title: 'Impact', question: 'Does anything using it break?', state: impactState, value: impactValue },
    { key: 'test', title: 'Tests', question: 'Do they still pass?', state: checks.test?.state ?? 'idle', value: checkValue(checks.test) },
    { key: 'check-types', title: 'Builds', question: 'Do they still compile?', state: checks['check-types']?.state ?? 'idle', value: checkValue(checks['check-types']) },
    { key: 'lint', title: 'Lint', question: 'Is the code clean?', state: checks.lint?.state ?? 'idle', value: checkValue(checks.lint) },
  ];

  const changeSig = useMemo(() => (changes?.changed ?? []).map((c) => `${c.id}:${c.files}:${c.additions}:${c.deletions}`).join('|'), [changes]);
  const [checkedSig, setCheckedSig] = useState<string | null>(null);
  const running = Object.values(checks).some((c) => c?.state === 'running');
  const verifyAll = useCallback(async () => {
    setCheckedSig(changeSig);
    await Promise.all([run('test'), run('check-types'), run('lint')]);
  }, [run, changeSig]);
  const decisions = useMemo(() => findDecisions(changes?.changed ?? [], diffs, contracts, impact), [changes, diffs, contracts, impact]);
  const blockers = useMemo(() => findBlockers(changes?.changed ?? [], flags), [changes, flags]);

  // an attempt is recorded each time all checks have settled after a run
  useEffect(() => {
    const done = (['test', 'check-types', 'lint'] as CheckTask[]).every((t) => checks[t] && checks[t]!.state !== 'running');
    if (!done || !changedIds.length) return;
    const states = Object.fromEntries(steps.map((s) => [s.key, s.state]));
    const sig = JSON.stringify(states);
    setAttempts((a) => {
      if (a.length && JSON.stringify(a[a.length - 1]!.steps) === sig && Date.now() - a[a.length - 1]!.at < 5000) return a;
      const next = [...a, { at: Date.now(), steps: states, summary: steps.map((s) => `${s.title}: ${s.value}`).join(' · ') }].slice(-12);
      localStorage.setItem(ATTEMPTS_KEY, JSON.stringify(next));
      return next;
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [checks]);

  const brief = useCallback(() => {
    const lines: string[] = ['# Verification feedback from bitx', ''];
    for (const c of changes?.changed ?? []) {
      const ct = contracts[c.id];
      const fl = flags[c.id] ?? [];
      lines.push(`## ${c.id}`);
      if (ct?.breaking) {
        lines.push('Breaking API changes (consumers will break):');
        ct.changes.filter((x) => x.verdict === 'breaking').forEach((x) => lines.push(`- \`${x.name}\`: ${x.reason ?? x.change}${x.after ? ` (now \`${x.after}\`)` : ''}`));
        if (c.dependents.length) lines.push(`Used by: ${c.dependents.join(', ')}`);
      }
      if (ct?.review) {
        lines.push("API changes bitx couldn't judge (confirm they're intended):");
        ct.changes.filter((x) => x.verdict === 'review').forEach((x) => lines.push(`- \`${x.name}\`: ${x.reason ?? x.change}${x.after ? ` (now \`${x.after}\`)` : ''}`));
      }
      if (fl.length) {
        lines.push('Review flags:');
        fl.filter((f) => f.level !== 'low').forEach((f) => lines.push(`- ${f.title}${f.path ? ` in ${f.path}${f.line ? `:${f.line}` : ''}` : ''}: ${f.detail}`));
      }
      lines.push('');
    }
    const hit = (impact?.dependents ?? []).filter((d) => d.uses.length);
    if (hit.length) {
      lines.push('## Uses of the changed API in the units that depend on it');
      for (const d of hit) d.uses.forEach((u) => lines.push(`- ${d.id} ${u.file}:${u.line} - \`${u.export}\`: ${u.note}`));
      lines.push('');
    }
    for (const t of ['test', 'check-types', 'lint'] as CheckTask[]) {
      const r = checks[t]?.result;
      if (r && !r.ok) {
        lines.push(`## Failing: bitx ${t}`);
        r.results.filter((x) => !x.ok).forEach((x) => lines.push('```', x.output.trim().split('\n').slice(-40).join('\n'), '```'));
        lines.push('');
      }
    }
    lines.push('Fix the above without weakening tests or silencing type/lint errors, then run `bitx impact` and `bitx test` again.');
    return lines.join('\n');
  }, [changes, contracts, flags, checks, impact]);

  return (
    <Ctx.Provider value={{ changes, loading, contracts, impact, diffs, flags, checks, run, verifyAll, attempts, steps, breakingUnits, brief, decisions, blockers, changeSig, checkedSig, running }}>
      {children}
    </Ctx.Provider>
  );
}

function checkValue(c?: { state: StepState; result?: CheckResult }) {
  if (!c) return 'not run';
  if (c.state === 'running') return 'running…';
  const r = c.result;
  if (!r) return 'failed to run';
  const failed = r.results.filter((x) => !x.ok).length;
  const ms = r.results.reduce((n, x) => n + x.ms, 0);
  return failed ? `${failed} failing` : `passed · ${(ms / 1000).toFixed(1)}s`;
}
