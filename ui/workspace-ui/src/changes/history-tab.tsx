// History: every version from the head back, by day - tags as releases, snaps between them, each with its
// message, author and time; the checked-out version and the head marked.
import { useMemo, useState } from 'react';
import { api, useLive, type HistoryEntry, type UnitDetails } from '../api';
import { CopyIcon, SearchIcon } from '../shell/icons';
import { HistorySkeleton } from '../shell/skeleton';

const PAGE = 60;
type Show = 'all' | 'tags' | 'snaps';

const when = (d: string | null) => (d && /^\d+$/.test(d) ? new Date(Number(d)) : d ? new Date(d) : null);
function ago(t: Date) {
  const s = (Date.now() - t.getTime()) / 1000;
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  if (s < 86400 * 30) return `${Math.floor(s / 86400)}d ago`;
  return t.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: t.getFullYear() === new Date().getFullYear() ? undefined : 'numeric' });
}
function day(t: Date | null) {
  if (!t) return 'Earlier versions';
  const today = new Date();
  const y = new Date(today.getTime() - 86400000);
  const same = (a: Date, b: Date) => a.toDateString() === b.toDateString();
  if (same(t, today)) return 'Today';
  if (same(t, y)) return 'Yesterday';
  return t.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric', year: t.getFullYear() === today.getFullYear() ? undefined : 'numeric' });
}

export function HistoryTab({ u }: { u: UnitDetails }) {
  const h = useLive(() => api.history(u.id), [u.id], u.id);
  const [show, setShow] = useState<Show>('all');
  const [q, setQ] = useState('');
  const [limit, setLimit] = useState(PAGE);
  const all = h.data?.entries ?? [];
  const tags = all.filter((e) => e.tag).length;
  const list = useMemo(
    () =>
      all
        .filter((e) => (show === 'tags' ? e.tag : show === 'snaps' ? !e.tag : true))
        .filter((e) => !q || `${e.message} ${e.tag ?? ''} ${e.hash} ${e.username} ${e.displayName ?? ''}`.toLowerCase().includes(q.toLowerCase())),
    [all, show, q],
  );
  // a version the local scope lacks is listed with the rest once its scope told its details (date, author, message)
  const detailed = (e: HistoryEntry) => !e.remote || !!e.date;
  const local = list.filter(detailed);
  const remote = list.filter((e) => !detailed(e));
  const groups = useMemo(() => {
    const out: [string, HistoryEntry[]][] = [];
    for (const e of local.slice(0, limit)) {
      const d = day(when(e.date));
      const last = out[out.length - 1];
      last && last[0] === d ? last[1].push(e) : out.push([d, [e]]);
    }
    return out;
  }, [list, limit]);
  if (h.error) return <div className="page error">{h.error}</div>;
  if (!h.data) return <HistorySkeleton />;
  if (!all.length) return <div className="page muted">Not versioned yet: <code>bitx snap</code> or <code>bitx tag</code> records its first version.</div>;
  const current = h.data.current;
  const isCurrent = (e: HistoryEntry) => e.hash === current || (!!e.tag && e.tag === current);
  return (
    <div className="page history">
      <div className="toolbar">
        <div className="seg">
          {(['all', 'tags', 'snaps'] as Show[]).map((s) => (
            <button key={s} className={show === s ? 'on' : ''} onClick={() => (setShow(s), setLimit(PAGE))}>
              {s === 'all' ? `All ${all.length}` : s === 'tags' ? `Tags ${tags}` : `Snaps ${all.length - tags}`}
            </button>
          ))}
        </div>
        <label className="search">
          <SearchIcon />
          <input placeholder="Search messages, authors, versions" value={q} onChange={(e) => (setQ(e.target.value), setLimit(PAGE))} />
        </label>
      </div>
      {groups.map(([d, es]) => (
        <section key={d} className="hday">
          <div className="hday-title">{d}</div>
          <div className="hlist">
            {es.map((e) => (
              <Entry key={e.hash} e={e} u={u} current={isCurrent(e)} head={e.hash === h.data!.head} />
            ))}
          </div>
        </section>
      ))}
      {local.length > limit && (
        <button className="btn wide" onClick={() => setLimit(limit + PAGE * 2)}>
          Show older · {local.length - limit} more
        </button>
      )}
      {remote.length > 0 && local.length <= limit && (
        <section className="hday">
          <div className="hday-title">
            Earlier versions · {remote.length} <span className="muted">· their details are on the remote scope</span>
          </div>
          <div className="hremote">
            {remote.map((e) => (
              <button key={e.hash} className={`hver${e.tag === current ? ' on' : ''}`} title={`${e.hash.slice(0, 9)} · copy the checkout command`} onClick={() => navigator.clipboard?.writeText(`bitx checkout ${e.tag} ${u.id}`)}>
                {e.tag}
              </button>
            ))}
          </div>
        </section>
      )}
      {!list.length && <div className="muted pad">No version matches.</div>}
    </div>
  );
}

function Entry({ e, u, current, head }: { e: HistoryEntry; u: UnitDetails; current: boolean; head: boolean }) {
  const t = when(e.date);
  const who = e.displayName || e.username;
  const [subject, ...body] = (e.message || '').split('\n');
  const ref = e.tag ?? e.hash;
  return (
    <div className={`hentry${e.tag ? ' is-tag' : ' is-snap'}${current ? ' current' : ''}`}>
      <span className="hnode" />
      <div className="hmain">
        <div className="hrow">
          {e.tag ? <span className="hver">{e.tag}</span> : <span className="hsnap mono">{e.hash.slice(0, 7)}</span>}
          <span className="hmsg">{subject || <span className="muted">{e.remote ? 'details on the remote scope' : 'no message'}</span>}</span>
          {current && <span className="chip kind">checked out</span>}
          {head && !current && <span className="chip">head</span>}
        </div>
        {body.filter(Boolean).length > 0 && <div className="hbody muted small">{body.filter(Boolean).join(' ')}</div>}
        {(!e.remote || !!e.date) && <div className="hmeta muted small">
          {e.profileImage ? <img className="havatar" src={e.profileImage} alt="" /> : <span className="havatar plain">{(who || '?')[0]!.toUpperCase()}</span>}
          <span>{who === 'unknown' ? 'unknown author' : who}</span>
          {t && <span title={t.toLocaleString()}>· {ago(t)}</span>}
          {e.tag && <span className="mono">· {e.hash.slice(0, 7)}</span>}
          <span className="grow" />
          <button className="hcopy" title="Copy the version id" onClick={() => navigator.clipboard?.writeText(`${u.id}@${ref}`)}>
            <CopyIcon size={12} /> id
          </button>
          <button className="hcopy" title="Copy the checkout command" onClick={() => navigator.clipboard?.writeText(`bitx checkout ${ref} ${u.id}`)}>
            <CopyIcon size={12} /> checkout
          </button>
        </div>}
      </div>
    </div>
  );
}
