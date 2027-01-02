// A small syntax highlighter (TypeScript/JavaScript, Rust, Python, Java, CSS, JSON): comments, strings, keywords,
// numbers, types. Tokens only; nothing is injected as HTML.
import { useEffect, useRef, useState, type ReactNode } from 'react';

const KEYWORDS = new Set(
  (
    'import export from as default const let var function return if else for while do switch case break continue new class extends implements interface type enum ' +
    'public private protected static readonly async await yield try catch finally throw typeof instanceof in of void delete this super null undefined true false ' +
    'fn pub mod use crate impl trait struct where match mut ref self Self loop move dyn unsafe extern ' +
    'def lambda pass with elif None True False and or not is global nonlocal raise ' +
    'package final abstract throws synchronized boolean int long double float char byte short'
  ).split(' '),
);

const TOKEN = /(\/\/[^\n]*|#(?![{[])[^\n]*|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)|(\b\d[\d_.]*(?:e[+-]?\d+)?\b)|([A-Za-z_$][\w$]*)/g;

/// TypeScript's primitive types: coloured as types, as the capitalised ones are
const PRIMITIVES = new Set('string number boolean any unknown never object symbol bigint'.split(' '));

/// names a signature mentions that aren't worth following (the language's and React's own)
const BUILTIN = new Set('Promise Array ReadonlyArray Record Partial Required Readonly Pick Omit Exclude Extract NonNullable ReturnType Parameters Awaited Map Set WeakMap WeakSet Date Error RegExp Function Object String Number Boolean Symbol BigInt JSX React ReactNode ReactElement FC ComponentType PropsWithChildren CSSProperties HTMLElement HTMLAttributes Element Event MouseEvent KeyboardEvent Window Document Response Request URL Buffer Uint8Array Iterable AsyncIterable Generator Infinity NaN'.split(' '));

/// `onType`: type names become links (a signature's types, followed in place)
export function highlight(src: string, lang: string, onType?: (name: string) => void): ReactNode[] {
  const out: ReactNode[] = [];
  const hashComments = lang === 'python' || lang === 'shell' || lang === 'yaml' || lang === 'toml';
  let last = 0;
  let m: RegExpExecArray | null;
  TOKEN.lastIndex = 0;
  while ((m = TOKEN.exec(src))) {
    if (m.index > last) out.push(src.slice(last, m.index));
    const t = m[0];
    if (m[1]) {
      if (t.startsWith('#') && !hashComments) {
        out.push(t[0]);
        TOKEN.lastIndex = m.index + 1;
        last = m.index + 1;
        continue;
      }
      out.push(<span key={m.index} className="t-com">{t}</span>);
    } else if (m[2]) out.push(<span key={m.index} className="t-str">{t}</span>);
    else if (m[3]) out.push(<span key={m.index} className="t-num">{t}</span>);
    else if (KEYWORDS.has(t)) out.push(<span key={m.index} className="t-kw">{t}</span>);
    else if (PRIMITIVES.has(t) && lang === 'ts') out.push(<span key={m.index} className="t-type">{t}</span>);
    else if (/^[A-Z]/.test(t))
      out.push(
        onType && !BUILTIN.has(t) && /[a-z]/.test(t) ? (
          <button key={m.index} className="t-type tlink" onClick={() => onType(t)} title={`Show ${t}`}>
            {t}
          </button>
        ) : (
          <span key={m.index} className="t-type">{t}</span>
        ),
      );
    else if (src[m.index + t.length] === '(') out.push(<span key={m.index} className="t-fn">{t}</span>);
    else out.push(t);
    last = m.index + t.length;
  }
  if (last < src.length) out.push(src.slice(last));
  return out;
}

export function langOf(path: string): string {
  const ext = path.split('.').pop() ?? '';
  return (
    { ts: 'ts', tsx: 'ts', js: 'ts', jsx: 'ts', mjs: 'ts', cjs: 'ts', rs: 'rust', py: 'python', java: 'java', kt: 'java', json: 'json', css: 'css', scss: 'css', md: 'md', mdx: 'md', sh: 'shell', yml: 'yaml', yaml: 'yaml', toml: 'toml' } as Record<string, string>
  )[ext] ?? 'text';
}

/// a whole file with line numbers
const MAX_LINES = 1500;

export function CodeBlock({ source, path, line }: { source: string; path: string; line?: number }) {
  const [all, setAll] = useState(!!line && line > MAX_LINES);
  const at = useRef<HTMLDivElement>(null);
  useEffect(() => {
    at.current?.scrollIntoView({ block: 'center' });
  }, [line, path, source.length > 0]);
  // big or generated files: plain text past a size, and the first lines until asked
  const lang = source.length > 300_000 ? 'text' : langOf(path);
  const every = source.replace(/\n$/, '').split('\n');
  const lines = all ? every : every.slice(0, MAX_LINES);
  return (
    <div className="codeblock">
      {every.length > MAX_LINES && !all && (
        <button className="more" style={{ padding: '0 18px 8px' }} onClick={() => setAll(true)}>
          showing {MAX_LINES} of {every.length} lines · show all
        </button>
      )}
      {lines.map((l, i) => (
        <div key={i} className={i + 1 === line ? 'cl at' : 'cl'} ref={i + 1 === line ? at : undefined}>
          <span className="ln">{i + 1}</span>
          <span className="lc">{lang === 'text' ? l : highlight(l, lang)}</span>
        </div>
      ))}
    </div>
  );
}
