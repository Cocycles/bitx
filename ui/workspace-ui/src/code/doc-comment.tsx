// A doc comment, read: its description, then its tags - @param and @returns as a list, @example as code,
// @deprecated as a warning. The rest of the tags (@internal, @beta…) are shown elsewhere or not at all.
import { highlight } from './highlight';
import s from './api-tab.module.css';

type Parsed = { text: string; params: [string, string][]; returns?: string; examples: string[]; deprecated?: string };

export function parseDoc(doc: string): Parsed {
  const out: Parsed = { text: '', params: [], examples: [] };
  // tags start a line with `@`; everything before the first one is the description
  const parts = doc.split(/\n(?=\s*@\w)/);
  const first = parts[0]!.trimStart().startsWith('@') ? '' : parts.shift()!;
  out.text = first.trim();
  for (const p of parts) {
    const m = /^\s*@(\w+)\s*([\s\S]*)$/.exec(p);
    if (!m) continue;
    const [, tag, rest] = m as unknown as [string, string, string];
    if (tag === 'param') {
      // `@param name description`, `@param {Type} name - description`
      const pm = /^(?:\{[^}]*\}\s*)?\[?([\w.$]+)[^\s]*\s*(?:-\s*)?([\s\S]*)$/.exec(rest.trim());
      if (pm) out.params.push([pm[1]!, pm[2]!.trim()]);
    } else if (tag === 'returns' || tag === 'return') out.returns = rest.replace(/^\{[^}]*\}\s*/, '').trim();
    else if (tag === 'example') out.examples.push(rest.replace(/^```\w*\n?|```\s*$/g, '').trim());
    else if (tag === 'deprecated') out.deprecated = rest.trim() || 'Deprecated';
  }
  return out;
}

/// the first sentence: a member's one-line description
export function firstSentence(doc: string): string {
  const { text } = parseDoc(doc);
  const para = text.split(/\n\s*\n/)[0]!.replace(/\s+/g, ' ').trim();
  const m = /^(.+?[.!?])(\s|$)/.exec(para);
  return m ? m[1]! : para;
}

export function DocComment({ doc, compact }: { doc: string; compact?: boolean }) {
  const d = parseDoc(doc);
  return (
    <div className={compact ? `${s.doc} ${s.docCompact}` : s.doc}>
      {d.deprecated && <div className={s.deprecated}>Deprecated: {d.deprecated}</div>}
      {d.text &&
        d.text.split(/\n\s*\n/).map((p, i) => (
          <p key={i}>
            <Inline text={p.replace(/\s*\n\s*/g, ' ')} />
          </p>
        ))}
      {(d.params.length > 0 || d.returns) && (
        <dl className={s.params}>
          {d.params.map(([name, text]) => (
            <div key={name}>
              <dt>{name}</dt>
              <dd>{text ? <Inline text={text} /> : <span className="muted">-</span>}</dd>
            </div>
          ))}
          {d.returns && (
            <div>
              <dt>returns</dt>
              <dd>
                <Inline text={d.returns} />
              </dd>
            </div>
          )}
        </dl>
      )}
      {d.examples.map((e, i) => (
        <pre key={i} className={`sig-block ${s.example}`}>
          {highlight(e, 'ts')}
        </pre>
      ))}
    </div>
  );
}

/// `code` spans and {@link Name} as code
function Inline({ text }: { text: string }) {
  const parts = text.replace(/\{@link\s+([^}|\s]+)[^}]*\}/g, '`$1`').split(/(`[^`]+`)/);
  return <>{parts.map((p, i) => (p.startsWith('`') && p.endsWith('`') && p.length > 1 ? <code key={i}>{p.slice(1, -1)}</code> : p))}</>;
}
