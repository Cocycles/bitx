// What a person should decide about a change, read off its diffs and contracts - the things no check can judge:
// an API change that breaks callers, a version a runtime now installs, an access list that grew, a suppression the
// author explained. And what must be fixed before it's ready. Facts only; each one points at its unit, file and line.
import type { ChangedUnit, Contract, Diff, Impact } from '../api';
import type { Signal } from './signals';

export type Decision = {
  kind: 'breaking' | 'api' | 'version' | 'access' | 'deps' | 'explained' | 'new-unit';
  title: string;
  detail?: string;
  before?: string;
  after?: string;
  unit: string;
  path?: string;
  line?: number;
};

export type Blocker = { title: string; detail: string; unit: string; path?: string; line?: number };

const VERSION = /\d+\.\d+\.\d+(?:-[\w.]+)?/g;
const ACCESS = /\b[A-Z0-9_]*(OWNERS?|ALLOW(?:ED)?(?:_?LIST)?|ADMINS?|ROLES?|PERMISSIONS?|WHITELIST|BLOCKLIST|DENY(?:_?LIST)?)[A-Z0-9_]*\b/;
const COMMENT = /^\s*(\/\/|\/\*|\*|#)/;
/** a suppression that carries its reason: eslint's `-- why`, a described @ts-expect-error, bitx-allow with a reason */
const EXPLAINED = [/eslint-disable[\w-]*\s+[\w@/-]+(?:\s*,\s*[\w@/-]+)*\s+--\s*(.+?)\s*(?:\*\/)?$/, /@ts-expect-error\s+(?:-+\s*)?(\S.*?)\s*(?:\*\/)?$/, /bitx-allow\s+[\w-]+:\s*(\S.+?)\s*(?:\*\/)?$/];
/** signals that mean "not ready": the shortcuts that hide a problem rather than fix it */
const BLOCKING = new Set(['Test skipped or focused', 'Test file deleted', 'Assertions removed', 'Type error silenced', 'Possible secret']);

export function decisions(changed: ChangedUnit[], diffs: Record<string, Diff>, contracts: Record<string, Contract>, impact?: Impact | null): Decision[] {
  const out: Decision[] = [];
  // how often a changed export is used in the dependents' code: `name` → uses
  const uses = new Map<string, number>();
  for (const d of impact?.dependents ?? []) for (const u of d.uses) uses.set(u.export, (uses.get(u.export) ?? 0) + 1);
  for (const c of changed) {
    const ct = contracts[c.id];
    for (const x of ct?.changes ?? []) {
      if (x.verdict === 'review') {
        const n = uses.get(x.name) ?? 0;
        out.push({ kind: 'api', unit: c.id, title: `\`${x.name}\` changed: intended?`, detail: `${x.reason ?? x.change}${impact ? ` · ${n ? `used in ${n} place${n === 1 ? '' : 's'}` : 'no dependent uses it'}` : ''}`, before: x.before, after: x.after });
        continue;
      }
      if (x.verdict !== 'breaking') continue;
      out.push({ kind: 'breaking', unit: c.id, title: `\`${x.name}\` changed in a breaking way`, detail: `${x.reason ?? x.change}${c.dependents.length ? ` · used by ${c.dependents.length} unit${c.dependents.length === 1 ? '' : 's'}` : ''}`, before: x.before, after: x.after });
    }
    if (c.status.new) out.push({ kind: 'new-unit', unit: c.id, title: 'New unit', detail: `${c.files} file${c.files === 1 ? '' : 's'}, +${c.additions}` });
    if (!c.files && c.status.reasons.length) out.push({ kind: 'deps', unit: c.id, title: c.status.change === 'deps' ? 'Dependencies changed' : 'Configuration changed', detail: c.status.reasons.join(' · ') });
    for (const f of diffs[c.id]?.files ?? []) {
      for (const h of f.hunks) {
        let n = h.newStart;
        let dels: string[] = [];
        let adds: [string, number][] = [];
        const flush = () => {
          // a run of removed lines then added ones: paired line by line, a pair that differs only in versions is a bump
          adds.forEach(([text, line], i) => {
            const old = dels[i];
            if (old !== undefined && old !== text && old.replace(VERSION, 'V') === text.replace(VERSION, 'V') && VERSION.test(text)) {
              VERSION.lastIndex = 0;
              const from = old.match(VERSION) ?? [], to = text.match(VERSION) ?? [];
              const changes = to.map((v, j) => (from[j] !== v ? `${from[j]} → ${v}` : '')).filter(Boolean);
              out.push({ kind: 'version', unit: c.id, path: f.path, line, title: `Version bump: ${changes.join(', ')}`, detail: f.path, before: old.trim(), after: text.trim() });
            }
            VERSION.lastIndex = 0;
            const name = !COMMENT.test(text) && text.match(ACCESS)?.[0];
            if (name && old !== undefined && old !== text) out.push({ kind: 'access', unit: c.id, path: f.path, line, title: `Access list changed: ${name}`, detail: f.path, before: old.trim(), after: text.trim() });
          });
          dels = [];
          adds = [];
        };
        for (const [k, text] of h.lines) {
          if (k === '-') {
            if (adds.length) flush();
            dels.push(text);
          } else if (k === '+') {
            adds.push([text, n]);
            for (const re of EXPLAINED) {
              const m = text.match(re);
              if (m) {
                out.push({ kind: 'explained', unit: c.id, path: f.path, line: n, title: 'Suppression explained by the author: is the reason right?', detail: m[1], after: text.trim() });
                break;
              }
            }
          } else flush();
          if (k !== '-') n++;
        }
        flush();
      }
    }
  }
  // units changed only by their dependencies (a shared component bumped) are one decision: which packages moved,
  // from what to what, and how many units take it - not a row per unit
  const depUnits = out.filter((d) => d.kind === 'deps');
  const rest = out.filter((d) => d.kind !== 'deps');
  if (depUnits.length) {
    const moved = new Map<string, { from?: string; to?: string }>();
    for (const d of depUnits)
      for (const r of (d.detail ?? '').split(' · ')) {
        const m = r.match(/([+-])\s*(\S+)@(\S+)$/);
        if (!m) continue;
        const e = moved.get(m[2]!) ?? {};
        if (m[1] === '+') e.to = m[3];
        else e.from = m[3];
        moved.set(m[2]!, e);
      }
    const list = [...moved].map(([pkg, { from, to }]) => `${pkg} ${from && to ? `${from} → ${to}` : to ? `added ${to}` : `removed ${from}`}`);
    rest.push({
      kind: 'deps',
      unit: depUnits[0]!.unit,
      title: depUnits.length > 1 ? `Dependency updates in ${depUnits.length} units` : 'Dependency update',
      detail: list.length ? list.join(' · ') : depUnits.map((d) => d.detail).join(' · '),
    });
  }
  const order = { breaking: 0, api: 1, access: 2, version: 3, deps: 4, 'new-unit': 5, explained: 6 };
  return rest.sort((a, b) => order[a.kind] - order[b.kind]);
}

/** what must change before it's ready: the hiding shortcuts, and workspace issues */
export function blockers(changed: ChangedUnit[], flags: Record<string, Signal[]>): Blocker[] {
  const out: Blocker[] = [];
  for (const c of changed) {
    for (const f of flags[c.id] ?? []) if (BLOCKING.has(f.title)) out.push({ title: f.title, detail: f.detail, unit: c.id, path: f.path, line: f.line });
    for (const i of c.status.issues) out.push({ title: 'Workspace issue', detail: typeof i === 'string' ? i : JSON.stringify(i), unit: c.id });
  }
  return out;
}
