// Light or dark, on <html data-theme>: the app hosting this UI's (`?theme=light|dark`, as Hope's Components tab
// passes it - the legacy workspace UI's parameter), else the user's pick, else the system's.
import { useSyncExternalStore } from 'react';

const KEY = 'bitx.theme';
/// the host's theme for this tab: from `?theme=`, kept for navigation that drops the parameter (index.html sets it)
const HOST_KEY = 'bitx.theme.host';
type Theme = 'light' | 'dark';
const system = (): Theme => (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');
const listeners = new Set<() => void>();
const asTheme = (v: string | null): Theme | null => (v === 'light' || v === 'dark' ? v : null);

export function currentTheme(): Theme {
  return asTheme(sessionStorage.getItem(HOST_KEY)) ?? (localStorage.getItem(KEY) as Theme | null) ?? system();
}

export function applyTheme() {
  document.documentElement.dataset.theme = currentTheme();
}

/** 'system' follows the OS (and its changes) instead of a fixed pick */
export function setTheme(t: Theme | 'system') {
  // the user's own pick wins over the host's for the rest of the tab
  sessionStorage.removeItem(HOST_KEY);
  if (t === 'system') localStorage.removeItem(KEY);
  else localStorage.setItem(KEY, t);
  applyTheme();
  listeners.forEach((l) => l());
}

/** what the user picked: light, dark, or 'system' when they haven't */
export function themeChoice(): Theme | 'system' {
  return (localStorage.getItem(KEY) as Theme | null) ?? 'system';
}

matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => {
  if (!localStorage.getItem(KEY) && !sessionStorage.getItem(HOST_KEY)) {
    applyTheme();
    listeners.forEach((l) => l());
  }
});

const subscribe = (cb: () => void) => {
  listeners.add(cb);
  return () => void listeners.delete(cb);
};

/** the theme in effect (re-renders when it changes) */
export function useTheme(): Theme {
  return useSyncExternalStore(subscribe, currentTheme);
}

/** what the user picked (re-renders on a new pick even when the theme in effect stays the same: system → dark on a
 *  dark system) */
export function useThemeChoice(): Theme | 'system' {
  return useSyncExternalStore(subscribe, themeChoice);
}
