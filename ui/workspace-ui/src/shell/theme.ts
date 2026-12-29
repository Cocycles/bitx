// Light or dark: the user's pick, else the system's, on <html data-theme>.
import { useSyncExternalStore } from 'react';

const KEY = 'bitx.theme';
type Theme = 'light' | 'dark';
const system = (): Theme => (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');
const listeners = new Set<() => void>();

export function currentTheme(): Theme {
  return (localStorage.getItem(KEY) as Theme | null) ?? system();
}

export function applyTheme() {
  document.documentElement.dataset.theme = currentTheme();
}

/** 'system' follows the OS (and its changes) instead of a fixed pick */
export function setTheme(t: Theme | 'system') {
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
  if (!localStorage.getItem(KEY)) {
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
