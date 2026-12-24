// Minimal mode (`?minimal-mode=true`): the UI inside another app's panel - Hope's Components tab. No rail, sidebar or
// account; unit pages keep their docs, preview, API and code. Same flag, storage key and iframe messages as the
// legacy workspace UI, so Hope needs no change:
//  - the flag survives navigation (kept in the URL, and in sessionStorage for a page that drops it)
//  - in an iframe: every URL change goes to the parent (WORKSPACE_URL_CHANGE), the parent can navigate the UI
//    (WORKSPACE_NAVIGATE {path, replace}), and a preview's error goes up (_ERROR_OCCURRED_ / AI_FIX_REQUEST) - Hope
//    turns it into "Fix the following error: …"
import { useEffect } from 'react';

const PARAM = 'minimal-mode';
const STORED = 'workspace-minimal-mode';
export const URL_CHANGE_EVENT = 'WORKSPACE_URL_CHANGE';
export const WORKSPACE_NAVIGATE = 'WORKSPACE_NAVIGATE';
const ERROR_EVENTS = new Set(['_ERROR_OCCURRED_', 'AI_FIX_REQUEST']);

/// read once: the flag can't change without a reload (`?minimal-mode=false` turns it off for the tab)
export const MINIMAL = (() => {
  const param = new URLSearchParams(location.search).get(PARAM);
  if (param === 'true') sessionStorage.setItem(STORED, 'true');
  else if (param === 'false') sessionStorage.removeItem(STORED);
  return param === 'true' || (param === null && sessionStorage.getItem(STORED) === 'true');
})();

const inIframe = (() => {
  try {
    return window.self !== window.top;
  } catch {
    return true;
  }
})();

/// `to` with the flag on it, in minimal mode - so a reload, a copied link or the parent reading the URL keeps it
export function withMode(to: string): string {
  if (!MINIMAL || to.includes(`${PARAM}=`)) return to;
  const [path, hash = ''] = to.split('#');
  return `${path}${path!.includes('?') ? '&' : '?'}${PARAM}=true${hash ? '#' + hash : ''}`;
}

/// the parent told on every URL change, the parent's navigation followed, previews' errors passed up
export function useMinimalBridge(path: string, search: string, unit: string | undefined, go: (to: string, replace: boolean) => void) {
  useEffect(() => {
    if (!MINIMAL || !inIframe) return;
    window.parent.postMessage({ event: URL_CHANGE_EVENT, payload: { href: location.href, pathname: location.pathname, search: location.search, hash: location.hash, timestamp: Date.now() } }, '*');
  }, [path, search]);
  useEffect(() => {
    if (!MINIMAL || !inIframe) return;
    const onMessage = (e: MessageEvent) => {
      const data = e.data;
      if (!data || typeof data !== 'object') return;
      if (e.source === window.parent && data.event === WORKSPACE_NAVIGATE) {
        const to = String(data.payload?.path ?? '').trim();
        // app paths only, never another origin
        if (!to || /^[a-z][a-z0-9+.-]*:|^\/\//i.test(to)) return;
        go(to.startsWith('/') ? to : `/${to}`, !!data.payload?.replace);
      } else if (e.source !== window.parent && ERROR_EVENTS.has(data.event)) {
        // from a preview frame inside this page
        window.parent.postMessage({ event: data.event, payload: { ...data.payload, forwardedFrom: { component: unit } } }, '*');
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [unit, go]);
}
