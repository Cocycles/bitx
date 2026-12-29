import type { Unit } from '../api';

/// a component's state as labelled pills (none: up to date)
export function StatusPills({ c, compact }: { c: Unit; compact?: boolean }) {
  const s = c.status;
  const pills: [string, string, string][] = [];
  if (s.issues.length) pills.push(['issue', compact ? `${s.issues.length}` : `${s.issues.length} issue${s.issues.length > 1 ? 's' : ''}`, s.issues.join('\n')]);
  if (s.new) pills.push(['new', 'New', 'never tagged']);
  if (s.modified && s.change === 'code') pills.push(['modified', 'Modified', `${s.files} file(s) changed since its version`]);
  else if (s.modified) pills.push(['deps', s.change === 'deps' ? 'Deps' : 'Config', s.reasons.join('\n') || 'config changed']);
  if (s.staged) pills.push(['staged', compact ? `${s.staged}↑` : `${s.staged} to export`, `${s.staged} version(s) not exported`]);
  if (s.outdated) pills.push(['outdated', compact ? 'Update' : `Update ${s.outdated.slice(0, 9)}`, `newer version ${s.outdated}`]);
  if (c.deprecated) pills.push(['deprecated', 'Deprecated', 'deprecated']);
  if (!pills.length) return null;
  return (
    <span className={`pills${compact ? ' compact' : ''}`}>
      {pills.map(([k, label, title]) => (
        <span key={k} className={`pill ${k}`} title={title}>
          <i />
          {compact && k !== 'staged' && k !== 'issue' && k !== 'outdated' ? '' : label}
        </span>
      ))}
    </span>
  );
}

/// a status dot for dense lists
export function StatusDot({ c }: { c: Unit }) {
  const s = c.status;
  const k = s.issues.length ? 'issue' : s.modified ? 'modified' : s.new ? 'new' : s.staged ? 'staged' : s.outdated ? 'outdated' : '';
  return k ? <span className={`dot ${k}`} /> : null;
}

export function Lang({ language }: { language: string }) {
  return (
    <span className={`lang lang-${language}`}>
      <i />
      {language}
    </span>
  );
}
