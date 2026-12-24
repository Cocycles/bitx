/// a stable hue per string: a component's tile and a scope's dot keep their colour everywhere
export function hue(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0;
  return h % 360;
}

export const tileStyle = (s: string) => {
  const h = hue(s);
  return { background: `linear-gradient(135deg, hsl(${h} 80% 62%), hsl(${(h + 40) % 360} 75% 48%))` };
};

/// `scope/ns/name` → initials for a tile
export const initials = (name: string) =>
  name
    .split('/')
    .pop()!
    .split(/[-_.]/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => w[0]!.toUpperCase())
    .join('');

/// a snap is its hash: shown short, like git
export const shortVersion = (v: string) => (!v ? 'new' : /^[0-9a-f]{40}$/.test(v) ? v.slice(0, 7) : v);

/// `teambit.react/react-env@1.2.3` → `react-env`
export const shortEnv = (e: string | null) => (e ? e.split('@')[0]!.split('/').pop()! : 'no env');

/// `library` → `libraries`, `app` → `apps`
export const plural = (k: string) => (k.endsWith('y') ? k.slice(0, -1) + 'ies' : k + 's');
