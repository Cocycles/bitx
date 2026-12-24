// A file's diff: hunks with old/new line numbers and highlighting; long unchanged runs collapse.
import { useEffect, useRef, useState } from 'react';
import type { FileDiff } from '../api';
import { highlight, langOf } from '../code/highlight';
import { ChevronIcon } from '../shell/icons';
import { FileTypeIcon } from '../code/file-type-icon';

/** `target`: a line to bring into view (a clicked red flag) - the file opens, scrolls to it and the line flashes;
 *  a new `seq` does it again */
export function DiffView({ f, flagged, defaultOpen = true, target }: { f: FileDiff; flagged?: Set<number>; defaultOpen?: boolean; target?: { line?: number; seq: number } }) {
  // big diffs (generated files, lock files) start folded
  const [open, setOpen] = useState(defaultOpen && f.additions + f.deletions < 400);
  const [all, setAll] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!target) return;
    setOpen(true);
    setAll(true);
    // after the opened diff renders
    const t = setTimeout(() => {
      const el = (target.line && box.current?.querySelector<HTMLElement>(`[data-nl="${target.line}"]`)) || box.current;
      if (!el) return;
      el.scrollIntoView({ block: target.line ? 'center' : 'start', behavior: 'smooth' });
      el.classList.remove('jump');
      void el.offsetWidth; // restart the flash on a repeat click
      el.classList.add('jump');
    }, 30);
    return () => clearTimeout(t);
  }, [target?.seq]); // eslint-disable-line react-hooks/exhaustive-deps
  let budget = all ? Infinity : 600;
  const lang = langOf(f.path);
  return (
    <div className={`diff ${f.status}`} ref={box}>
      <button className="diff-head" onClick={() => setOpen(!open)}>
        <ChevronIcon className={open ? 'rot' : ''} />
        <FileTypeIcon path={f.path} />
        <span className="diff-path">{f.path}</span>
        {f.test && <span className="chip test">test</span>}
        <span className={`chip st-${f.status}`}>{f.status}</span>
        <span className="diff-stat">
          <b className="add">+{f.additions}</b> <b className="del">−{f.deletions}</b>
        </span>
      </button>
      {open && (
        <div className="diff-body">
          {f.hunks.map((h, i) => {
            if (budget <= 0) return null;
            budget -= h.lines.length;
            let o = h.oldStart;
            let n = h.newStart;
            return (
              <div key={i} className="hunk">
                <div className="hunk-head">
                  @@ −{h.oldStart} +{h.newStart} @@ {h.context}
                </div>
                {h.lines.map(([k, text], j) => {
                  const ol = k === '+' ? '' : o++;
                  const nl = k === '-' ? '' : n++;
                  const flag = k === '+' && flagged?.has(nl as number);
                  return (
                    <div key={j} className={`dl ${k === '+' ? 'add' : k === '-' ? 'del' : ''}${flag ? ' flag' : ''}`} data-nl={k === '-' ? undefined : nl}>
                      <span className="ln">{ol}</span>
                      <span className="ln">{nl}</span>
                      <span className="mark">{k === ' ' ? '' : k === '-' ? '−' : '+'}</span>
                      <span className="lc">{highlight(text, lang)}</span>
                    </div>
                  );
                })}
              </div>
            );
          })}
          {budget <= 0 && !all && (
            <button className="more" style={{ padding: '6px 14px' }} onClick={() => setAll(true)}>
              show the rest of this diff
            </button>
          )}
        </div>
      )}
    </div>
  );
}
