// A class's or interface's members, listed one by one instead of as a wall of declaration: grouped by what they're
// for, each a row of name, parameters and the first line of its doc - open a row for its full signature and doc.
// An aspect's main class groups its methods as Register (what other aspects plug in), Read and Actions, and puts its
// wiring (constructor, slots, provider) away: no one calling the aspect needs it.
import { useState } from 'react';
import type { ApiItem, ApiMember } from '../api';
import { highlight } from './highlight';
import { DocComment, firstSentence } from './doc-comment';
import s from './api-tab.module.css';

/// an aspect's runtime class: Harmony's static `provider` / `runtime` / `dependencies`
export const isAspectClass = (i: ApiItem) => i.kind === 'class' && (i.members ?? []).some((m) => m.static && (m.name === 'provider' || m.name === 'runtime'));

const WIRING = new Set(['provider', 'runtime', 'dependencies', 'slots', 'defaultConfig', 'id']);
const READ = /^(get|list|find|search|is|has|can|resolve|load|fetch|count)[A-Z_]|^(get|list|find|has|is)$/;
const REGISTER = /^(register|add|use)[A-Z]/;

type Group = { title: string; members: ApiMember[]; hint?: string; closed?: boolean };

function groups(item: ApiItem): Group[] {
  const all = (item.members ?? []).filter((m) => !m.internal && m.kind !== 'index');
  const methods = (ms: ApiMember[]) => ms.filter((m) => m.kind === 'method');
  const props = (ms: ApiMember[]) => ms.filter((m) => m.kind === 'property' || m.kind === 'getter' || m.kind === 'setter');
  if (isAspectClass(item)) {
    const wiring = all.filter((m) => m.kind === 'constructor' || (m.static && WIRING.has(m.name)));
    const rest = all.filter((m) => !wiring.includes(m));
    const ms = methods(rest);
    return [
      { title: 'Register', hint: 'what other aspects plug into it', members: ms.filter((m) => REGISTER.test(m.name)) },
      { title: 'Read', members: ms.filter((m) => !REGISTER.test(m.name) && READ.test(m.name)) },
      { title: 'Actions', members: ms.filter((m) => !REGISTER.test(m.name) && !READ.test(m.name)) },
      { title: 'Properties', members: props(rest) },
      { title: 'Other', members: rest.filter((m) => m.kind !== 'method' && !props(rest).includes(m)) },
      { title: 'Aspect wiring', hint: 'constructor, slots and provider - Harmony uses these, not callers', members: wiring, closed: true },
    ].filter((g) => g.members.length);
  }
  const own = all.filter((m) => !m.static);
  return [
    { title: 'Constructor', members: own.filter((m) => m.kind === 'constructor') },
    { title: item.kind === 'class' ? 'Methods' : 'Methods', members: methods(own) },
    { title: 'Properties', members: props(own) },
    { title: 'Static', members: all.filter((m) => m.static) },
    { title: 'Other', members: own.filter((m) => m.kind !== 'constructor' && m.kind !== 'method' && !props(own).includes(m)) },
  ].filter((g) => g.members.length);
}

/// a namespace's members are its module's exports: one group, named for that
const namespaceGroups = (item: ApiItem): Group[] => {
  const ms = (item.members ?? []).filter((m) => !m.internal);
  return ms.length ? [{ title: 'Exports', members: ms }] : [];
};

export function Members({ item, open }: { item: ApiItem; open: (type: string) => void }) {
  const gs = item.kind === 'module' ? namespaceGroups(item) : groups(item);
  if (!gs.length) return null;
  return (
    <div className={s.members}>
      {gs.map((g) => (
        <MemberGroup key={g.title} g={g} open={open} />
      ))}
    </div>
  );
}

function MemberGroup({ g, open }: { g: Group; open: (type: string) => void }) {
  const [shown, setShown] = useState(!g.closed);
  const documented = g.members.filter((m) => m.doc).length;
  return (
    <section className={s.group}>
      <button className={s.groupHead} onClick={() => setShown(!shown)} aria-expanded={shown}>
        <span className={s.caret}>{shown ? '▾' : '▸'}</span>
        <b>{g.title}</b>
        <span className={s.count}>{g.members.length}</span>
        {g.hint && <span className={s.hint}>{g.hint}</span>}
        <span className={s.documented}>{documented === g.members.length ? '' : `${g.members.length - documented} without docs`}</span>
      </button>
      {shown && (
        <div className={s.rows}>
          {g.members.map((m, i) => (
            <MemberRow key={`${m.name}${i}`} m={m} open={open} />
          ))}
        </div>
      )}
    </section>
  );
}

/// `registerRooms(rooms: Room[]): void` → its parameters and return, without the name (and `async`, `static`)
function rest(m: ApiMember): string {
  // (a namespace's member: its module's export line, `export default object`, `export const x: T`)
  let sig = m.signature.replace(/^export\s+(default\s+)?/, '').replace(/^(declare\s+)?(const|let|var|function|class|interface|type|enum|namespace)\s+/, '');
  sig = sig.replace(/^(static\s+|async\s+|readonly\s+|get\s+|set\s+)+/, '');
  if (m.value) return m.value.replace(/\s+/g, ' ');
  if (m.kind === 'constructor') sig = sig.replace(/^constructor/, '');
  else if (sig.startsWith(m.name)) sig = sig.slice(m.name.length);
  return sig.trim();
}

function MemberRow({ m, open }: { m: ApiMember; open: (type: string) => void }) {
  const [expanded, setExpanded] = useState(false);
  const tail = rest(m);
  const brief = m.doc ? firstSentence(m.doc) : '';
  return (
    <div className={expanded ? `${s.row} ${s.rowOpen}` : s.row}>
      <button className={s.rowHead} onClick={() => setExpanded(!expanded)} aria-expanded={expanded}>
        <span className={s.rowSig}>
          <span className={s.memberName}>{m.kind === 'constructor' ? 'new' : m.name}</span>
          <span className={s.memberRest}>{tail}</span>
        </span>
        {m.release && <span className={`chip ${s.release}`}>{m.release}</span>}
        {m.from && <span className={s.from}>from {m.from}</span>}
        {brief ? <span className={s.brief}>{brief}</span> : <span className={s.noDoc}>no docs</span>}
      </button>
      {expanded && (
        <div className={s.rowBody}>
          <pre className="sig-block">{highlight(m.value ? `${m.name === 'default' ? 'export default' : `${m.name} =`} ${m.value}` : m.signature, 'ts', open)}</pre>
          {m.doc ? <DocComment doc={m.doc} compact /> : <div className={s.noDocLong}>No doc comment. Add a <code>/** … */</code> above it in the source.</div>}
        </div>
      )}
    </div>
  );
}
