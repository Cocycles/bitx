// What to look at first in a change, read off its diff: the patterns AI-written changes are known for (skipped or
// weakened tests, silenced type and lint errors, swallowed errors, leftover debugging) and the shape of the change.
import type { FileDiff } from '../api';

/** `lines`: every line it was found on, when the same flag repeats in a file (shown once, ×count) */
export type Signal = { level: 'high' | 'medium' | 'low'; title: string; detail: string; path?: string; line?: number; lines?: number[] };

/** where a pattern counts: anywhere, or only in product code (not in tests, where `as any` on a mock or an
 *  `unwrap()` is normal, and not in comments) */
type Where = 'any' | 'code';
const ADDED: [RegExp, Signal['level'], string, Where][] = [
  [/\b(it|test|describe)\.(skip|only)\(|\bx(it|describe)\(/, 'high', 'Test skipped or focused', 'any'],
  [/@ts-ignore|@ts-nocheck/, 'high', 'Type error silenced', 'any'],
  [/@ts-expect-error\s*(?:\*\/)?$/, 'medium', 'Type error expected, no reason given', 'any'],
  // a bare eslint-disable turns every rule off; one naming its rule (eslint-disable-next-line no-bitwise) is usually
  // deliberate - low; either with `-- reason` is explained (Decisions), not flagged
  [/eslint-disable(?:-next-line|-line)?\s*(?:\*\/)?$/, 'medium', 'Every lint rule disabled', 'any'],
  [/eslint-disable[\w-]*\s+[\w@/-]+(?:\s*,\s*[\w@/-]+)*\s*(?:\*\/)?$/, 'low', 'Lint rule disabled', 'any'],
  [/\bas any\b|:\s*any\b|<any>/, 'medium', '`any` added', 'code'],
  [/catch\s*(\([^)]*\))?\s*\{\s*\}/, 'high', 'Error swallowed', 'code'],
  [/console\.(log|debug)\(|\bdbg!\(|println!\("debug/, 'low', 'Debug output left in', 'code'],
  [/\b(TODO|FIXME|XXX)\b/, 'low', 'TODO added', 'any'],
  [/(api[_-]?key|secret|password|token)\s*[:=]\s*['"][^'"]{8,}/i, 'high', 'Possible secret', 'any'],
  [/\bunsafe\s*\{/, 'medium', '`unsafe` block added', 'code'],
  [/\.unwrap\(\)/, 'low', '`unwrap()` added', 'code'],
];
const COMMENT = /^\s*(\/\/|\/\*|\*|#)/;
const NOT_CODE = /\.(mdx?|txt|json|jsonc|ya?ml|toml|lock|svg|png|jpe?g|gif|css|scss)$|(^|\/)(Dockerfile|[\w.-]+\.Dockerfile|LICENSE|README[^/]*)$/i;

export function signals(files: FileDiff[]): Signal[] {
  const out: Signal[] = [];
  for (const f of files) {
    let removedAsserts = 0;
    let addedAsserts = 0;
    for (const h of f.hunks) {
      let n = h.newStart;
      for (const [k, text] of h.lines) {
        if (k === '+') {
          const code = !f.test && !COMMENT.test(text);
          for (const [re, level, title, where] of ADDED) {
            if ((where === 'any' || code) && re.test(text)) out.push({ level, title, detail: text.trim().slice(0, 120), path: f.path, line: n });
          }
          if (/\bexpect\(|\bassert/.test(text)) addedAsserts++;
        }
        if (k === '-' && /\bexpect\(|\bassert/.test(text)) removedAsserts++;
        if (k !== '-') n++;
      }
    }
    if (f.test && removedAsserts > addedAsserts) {
      out.push({ level: 'high', title: 'Assertions removed', detail: `${removedAsserts - addedAsserts} fewer assertion${removedAsserts - addedAsserts > 1 ? 's' : ''} in ${f.path}`, path: f.path });
    }
    if (f.test && f.status === 'deleted') out.push({ level: 'high', title: 'Test file deleted', detail: f.path, path: f.path });
    if (/\.snap$|__snapshots__/.test(f.path)) out.push({ level: 'medium', title: 'Snapshot updated', detail: f.path, path: f.path });
  }
  // code is what runs: not docs, Dockerfiles, configs or manifests (a 150-line docs change isn't "untested code")
  const code = files.filter((f) => !f.test && !NOT_CODE.test(f.path));
  const tests = files.filter((f) => f.test);
  const changedLines = code.reduce((n, f) => n + f.additions + f.deletions, 0);
  // weak on its own (renames, comments, wiring) - a hint, never more
  if (code.length && !tests.length && changedLines > 30) out.push({ level: 'low', title: 'No tests changed', detail: `${changedLines} lines of code changed, no test file touched` });
  if (changedLines > 600) out.push({ level: 'low', title: 'Large change', detail: `${changedLines} lines: consider reviewing in parts` });
  // the same flag on many lines of one file is one finding, not a wall of rows
  const grouped: Signal[] = [];
  const byKey = new Map<string, Signal>();
  for (const s of out) {
    const key = s.line && s.path ? `${s.title}\0${s.path}` : '';
    const first = key ? byKey.get(key) : undefined;
    if (first) first.lines!.push(s.line!);
    else {
      const g = s.line ? { ...s, lines: [s.line] } : s;
      if (key) byKey.set(key, g);
      grouped.push(g);
    }
  }
  const rank = { high: 0, medium: 1, low: 2 };
  return grouped.sort((a, b) => rank[a.level] - rank[b.level]);
}
