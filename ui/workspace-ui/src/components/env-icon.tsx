// An env's own icon (from its env data), as the legacy UI shows beside each component.
import { useState } from 'react';
import { shortEnv } from '../shell/identity';

export function EnvIcon({ icon, env, size = 14 }: { icon?: string | null; env: string | null; size?: number }) {
  const [failed, setFailed] = useState(false);
  if (!icon || failed) return null;
  return <img className="env-icon" src={icon} width={size} height={size} alt="" title={`env ${shortEnv(env)}`} loading="lazy" onError={() => setFailed(true)} />;
}
