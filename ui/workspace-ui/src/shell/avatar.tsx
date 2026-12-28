// A unit's avatar is its scope as bit.cloud styles it (icon on the scope's colour); a scope without a style
// (offline, local) gets a quiet tile with the unit's initials - no made-up colours.
import { useSyncExternalStore } from 'react';
import { initials } from './identity';

export type ScopeStyle = { id: string; icon: string | null; backgroundIconColor: string | null; stripColor: string | null };

let styles = new Map<string, ScopeStyle>();
let asked = false;
const listeners = new Set<() => void>();
function load() {
  if (asked) return;
  asked = true;
  fetch('/api/next/scopes', { cache: 'no-store' })
    .then((r) => (r.ok ? r.json() : []))
    .then((list: ScopeStyle[]) => {
      styles = new Map(list.map((s) => [s.id, s]));
      listeners.forEach((l) => l());
    })
    .catch(() => {});
}

export function useScopeStyles(): Map<string, ScopeStyle> {
  load();
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => void listeners.delete(cb);
    },
    () => styles,
  );
}

export function Avatar({ id, size = 'md', title }: { id: string; size?: 'xxs' | 'xs' | 'sm' | 'md' | 'lg' | 'xl'; title?: string }) {
  const scope = id.split('/')[0]!;
  const s = useScopeStyles().get(scope);
  if (s?.icon)
    return (
      <span className={`tile ${size} scoped`} style={{ background: s.backgroundIconColor ?? 'var(--bg3)' }} title={title ?? scope}>
        <img src={s.icon} alt="" />
      </span>
    );
  return (
    <span className={`tile ${size} plain`} title={title ?? scope}>
      {initials(id)}
    </span>
  );
}

/// a scope's own icon, small, for scope rows; a scope without one (not styled on bit.cloud, or offline) keeps the
/// slot with the same default as Avatar - a quiet tile of the scope name's initials (`teambit.dot-images` → DI) - so
/// its row lines up with the rest
export function ScopeIcon({ scope }: { scope: string }) {
  const s = useScopeStyles().get(scope);
  if (!s?.icon) return <span className="scope-icon plain" title={scope}>{initials(scope.split('.').pop() || scope)}</span>;
  return (
    <span className="scope-icon" style={{ background: s.backgroundIconColor ?? 'var(--bg3)' }}>
      <img src={s.icon} alt="" />
    </span>
  );
}
