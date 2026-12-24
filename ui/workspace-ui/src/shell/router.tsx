// A small router over the History API.
import { useSyncExternalStore, type MouseEvent, type ReactNode, type CSSProperties } from 'react';
import { withMode } from './minimal';

const subscribe = (cb: () => void) => {
  window.addEventListener('popstate', cb);
  return () => window.removeEventListener('popstate', cb);
};

export function usePath(): string {
  return useSyncExternalStore(subscribe, () => location.pathname);
}

/// the query string (`?unit=…`), re-rendering when only it changes
export function useSearch(): URLSearchParams {
  const search = useSyncExternalStore(subscribe, () => location.search);
  return new URLSearchParams(search);
}

export function navigate(to: string, replace = false) {
  to = withMode(to);
  if (to === location.pathname + location.search) return;
  if (replace) history.replaceState(null, '', to);
  else history.pushState(null, '', to);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

export function Link({ to, children, className, style, title }: { to: string; children: ReactNode; className?: string; style?: CSSProperties; title?: string }) {
  const onClick = (e: MouseEvent) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    navigate(to);
  };
  return (
    <a href={withMode(to)} onClick={onClick} className={className} style={style} title={title}>
      {children}
    </a>
  );
}

/// `/u/<scope>/<name…>/<tab>` → unit id and tab; the scope may hold a dot (`teambit.base-ui`)
export function unitRoute(path: string, ids: string[]): { id: string; tab: string } | null {
  if (!path.startsWith('/u/')) return null;
  const rest = decodeURIComponent(path.slice(3)).replace(/\/+$/, '');
  const id = ids.filter((i) => rest === i || rest.startsWith(i + '/')).sort((a, b) => b.length - a.length)[0];
  if (!id) return { id: rest, tab: 'overview' };
  return { id, tab: rest.slice(id.length + 1) || 'overview' };
}

export const unitPath = (id: string, tab?: string) => `/u/${id}${tab && tab !== 'overview' ? '/' + tab : ''}`;
