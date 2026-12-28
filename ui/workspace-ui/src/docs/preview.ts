import { currentTheme } from '../shell/theme';

/// an env preview's frame URL, as the env's preview runtime reads it: `<server>#<id>?preview=<type>[&name=…]&theme=…[&env=…]`
/// (the docs template themes itself from `theme`, as in the legacy UI). `env` picks the unit's renderer: envs that share
/// one build setup share one preview server, and without it the server's default renderer (React) gets the unit - an
/// HTML env's string then fails inside its error boundary and the frame stays blank.
export function previewUrl(
  server: string,
  id: string,
  type: 'overview' | 'compositions',
  name?: string,
  theme: string = currentTheme(),
  env?: string | null,
) {
  return `${server}#${id}?preview=${type}${name ? `&name=${encodeURIComponent(name)}` : ''}&theme=${theme}${env ? `&env=${encodeURIComponent(env)}` : ''}`;
}
