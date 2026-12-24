// The rail's foot: who you are on bit.cloud, the lane you're on, the theme, and the keys - one menu, like an
// editor's account button.
import { useEffect, useRef, useState } from 'react';
import { api, useLive, type WorkspaceInfo } from '../api';
import { initials } from './identity';
import { CheckIcon, CopyIcon, ExternalIcon, LaneIcon, MonitorIcon, MoonIcon, SunIcon } from './icons';
import { setTheme, themeChoice, useTheme } from './theme';

const KEYS: [string, string][] = [
  ['⌘K', 'Search units and pages'],
  ['⌘B', 'Show or hide the units'],
  ['g', 'Graph'],
  ['/', 'Search'],
];

export function UserMenu({ info }: { info?: WorkspaceInfo }) {
  const me = useLive(api.me, []);
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  useTheme(); // re-render on a theme change
  const choice = themeChoice();
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => !box.current?.contains(e.target as Node) && setOpen(false);
    const esc = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false);
    window.addEventListener('mousedown', away);
    window.addEventListener('keydown', esc);
    return () => {
      window.removeEventListener('mousedown', away);
      window.removeEventListener('keydown', esc);
    };
  }, [open]);
  const user = me.data;
  const name = user ? user.displayName || user.username : null;
  const copyLogin = () => {
    navigator.clipboard?.writeText('bitx login');
    setCopied(true);
    setTimeout(() => setCopied(false), 1400);
  };
  return (
    <div className="user-menu" ref={box}>
      <button className={`rail-btn user-btn${open ? ' active' : ''}`} title={name ? `${name} (@${user!.username})` : me.data === null ? 'Not logged in' : 'Account'} onClick={() => setOpen(!open)}>
        <UserAvatar image={user?.image} name={name} />
        {me.data === null && <span className="user-off" />}
      </button>
      {open && (
        <div className="user-pop" role="menu">
          <section className="user-head">
            <UserAvatar image={user?.image} name={name} big />
            {user ? (
              <div className="user-who">
                <b>{name}</b>
                <span className="muted small">@{user.username} · bit.cloud</span>
              </div>
            ) : (
              <div className="user-who">
                <b>{me.data === null ? 'Not logged in' : '…'}</b>
                <span className="muted small">to export, import and see your scopes</span>
              </div>
            )}
          </section>
          {user ? (
            <a className="user-row" href={`https://bit.cloud/${encodeURIComponent(user.username)}`} target="_blank" rel="noreferrer">
              <ExternalIcon size={14} /> Your profile on bit.cloud
            </a>
          ) : me.data === null ? (
            <button className="user-row" onClick={copyLogin} title="Copy the command">
              {copied ? <CheckIcon size={14} /> : <CopyIcon size={14} />} Log in: run <code>bitx login</code>
            </button>
          ) : null}
          {info?.lane && (
            <section className="user-sec">
              <div className="user-label">Lane</div>
              <div className="user-row static" title={info.lane}>
                <LaneIcon size={14} /> <span className="user-lane">{info.lane}</span>
              </div>
            </section>
          )}
          <section className="user-sec">
            <div className="user-label">Theme</div>
            <div className="seg user-theme">
              <button className={choice === 'light' ? 'on' : ''} onClick={() => setTheme('light')}><SunIcon size={13} /> Light</button>
              <button className={choice === 'dark' ? 'on' : ''} onClick={() => setTheme('dark')}><MoonIcon size={13} /> Dark</button>
              <button className={choice === 'system' ? 'on' : ''} onClick={() => setTheme('system')}><MonitorIcon size={13} /> System</button>
            </div>
          </section>
          <section className="user-sec">
            <div className="user-label">Keys</div>
            {KEYS.map(([k, what]) => (
              <div key={k} className="user-key">
                <span>{what}</span>
                <kbd>{k}</kbd>
              </div>
            ))}
          </section>
        </div>
      )}
    </div>
  );
}

function UserAvatar({ image, name, big }: { image?: string | null; name: string | null; big?: boolean }) {
  const [broken, setBroken] = useState(false);
  const cls = big ? 'user-av big' : 'user-av';
  if (image && !broken) return <img className={cls} src={`${image}${image.includes('?') ? '&' : '?'}w=64&h=64&fit=crop`} alt="" onError={() => setBroken(true)} />;
  return <span className={`${cls} plain`}>{name ? initials(name.trim().replace(/\s+/g, '-')) : '?'}</span>;
}
