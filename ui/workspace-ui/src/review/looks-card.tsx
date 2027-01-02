// Looks: the unit's compositions as they were (the review base's built preview, served by bit.cloud) beside how
// they are now (the working tree's live preview) - a visual change is seen, not inferred from the diff.
import { useEffect, useState } from 'react';
import { api, type BasePreview, type ChangedUnit } from '../api';
import { previewUrl } from '../docs/preview';
import { useTheme } from '../shell/theme';
import s from './looks-card.module.css';

/** bit.cloud's overview address for a version, made its compositions page for one composition */
export function baseCompositionUrl(url: string, name: string, theme: string): string | null {
  let id: string | null = null;
  try {
    id = new URL(url).searchParams.get('compId');
  } catch {
    return null; // (a malformed address from bit.cloud: no frame, never a blank page)
  }
  if (!id) return null;
  const page = url.replace('/~aspect/env-template/overview/', '/~aspect/env-template/compositions/').split('#')[0];
  return `${page}#${id}?preview=compositions&name=${encodeURIComponent(name)}&theme=${theme}`;
}

const WHY: Record<string, string> = {
  new: 'A new unit: nothing earlier to compare with.',
  'never exported': 'Never exported: there is no built preview of an earlier version.',
  'not on bit.cloud': 'Its base version is not on bit.cloud yet.',
  'no built preview': 'bit.cloud has no built preview of its base version.',
};

export function LooksCard({ c, num }: { c: ChangedUnit; num: number }) {
  const theme = useTheme();
  const [base, setBase] = useState<BasePreview | null>(null);
  const [names, setNames] = useState<string[]>([]);
  const [name, setName] = useState<string>();
  // the env's preview server: from the unit's details (a changed unit's summary doesn't carry it)
  const [server, setServer] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setBase(null);
    api.basePreview(c.id).then((b) => live && setBase(b), (e) => live && setBase({ reason: String(e) }));
    api.unit(c.id).then((u) => {
      if (!live) return;
      const list = u.compositions.map((x) => x.identifier);
      setServer(u.preview ?? null);
      setNames(list);
      setName(list[0]);
    }, () => {});
    return () => {
      live = false;
    };
  }, [c.id]);
  const srv = server ?? c.preview;
  if (!srv || !names.length || !name) return null;
  const after = previewUrl(srv, c.id, 'compositions', name, theme, c.env);
  const before = base?.url && base.open !== false ? baseCompositionUrl(base.url, name, theme) : null;
  const pageLink = base?.page ? (
    <a className="btn" href={base.page} target="_blank" rel="noreferrer">
      Open {base.version && base.version.length > 12 ? base.version.slice(0, 7) : base.version} on bit.cloud
    </a>
  ) : null;
  return (
    <section className="card span2">
      <div className="card-h">
        <span className="num">{num}</span> Looks <span className="muted small">before and after, side by side</span>
      </div>
      {names.length > 1 && (
        <div className="chips">
          {names.map((n) => (
            <button key={n} className={`chip link${n === name ? ' kind' : ''}`} onClick={() => setName(n)}>
              {n}
            </button>
          ))}
        </div>
      )}
      <div className={s.pair}>
        <figure className={s.side}>
          <figcaption>
            Before <span className="mono muted">{base?.version ?? c.base ?? ''}</span>
          </figcaption>
          {before ? (
            <iframe className={s.frame} src={before} title={`${c.id} ${name} before`} sandbox="allow-scripts allow-same-origin" />
          ) : (
            <div className={s.none}>
              <div>
                <p>
                  {!base
                    ? 'Asking bit.cloud for the earlier preview…'
                    : base.url
                      ? "This scope's previews are private: bit.cloud shows them to a logged-in browser, not inside this page yet."
                      : (WHY[base.reason ?? ''] ?? `No earlier preview: ${base.reason}`)}
                </p>
                {pageLink}
              </div>
            </div>
          )}
        </figure>
        <figure className={s.side}>
          <figcaption>
            After <span className="mono muted">working tree</span>
          </figcaption>
          <iframe className={s.frame} src={after} title={`${c.id} ${name} after`} />
        </figure>
      </div>
    </section>
  );
}
