// A changed API signature: the old one and the new one, each highlighted as TypeScript on a tinted line with a
// −/+ gutter - the colour says removed or added, the tokens stay readable.
import { highlight } from '../code/highlight';
import s from './sig-diff.module.css';

export function SigDiff({ before, after }: { before?: string | null; after?: string | null }) {
  if (!before && !after) return null;
  return (
    <div className={s.sig}>
      {before && (
        <div className={`${s.line} ${s.del}`}>
          <span className={s.mark}>−</span>
          <code>{highlight(before, 'ts')}</code>
        </div>
      )}
      {after && (
        <div className={`${s.line} ${s.add}`}>
          <span className={s.mark}>+</span>
          <code>{highlight(after, 'ts')}</code>
        </div>
      )}
    </div>
  );
}

/** `Class.member`: the owner dimmed, the member in front */
export function ApiName({ name }: { name: string }) {
  const dot = name.lastIndexOf('.');
  return (
    <code className={s.name}>
      {dot > 0 && <span className={s.owner}>{name.slice(0, dot + 1)}</span>}
      {name.slice(dot + 1)}
    </code>
  );
}
