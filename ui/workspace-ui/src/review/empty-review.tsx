// Review with nothing to review: where the workspace stands (snapped and not exported, issues, newer versions on the
// remote) and what shows up here once code changes.
import { useState, type ReactNode } from 'react';
import { api, useLive, type Unit } from '../api';
import { Avatar } from '../shell/avatar';
import { Link, unitPath } from '../shell/router';
import { CheckIcon, CodeIcon, CopyIcon, FlowIcon, ReviewIcon, LayersIcon } from '../shell/icons';
import s from './empty-review.module.css';

const SHOWN = 5;

export function EmptyReview() {
  const units = useLive(api.units, []);
  const ws = useLive(api.workspace, []);
  const list = units.data ?? [];
  const staged = list.filter((u) => u.status.staged > 0);
  const issues = list.filter((u) => u.status.issues.length > 0);
  const outdated = list.filter((u) => u.status.outdated);
  const lane = ws.data?.lane;
  return (
    <div className={s.page}>
      <div className={s.mark}>
        <ReviewIcon size={26} />
      </div>
      <h1 className={s.title}>No changes to review</h1>
      <p className={s.sub}>
        {list.length ? `All ${list.length} units match their last version` : 'Every unit matches its last version'}
        {lane ? (
          <>
            {' '}
            on <code>{lane}</code>
          </>
        ) : null}
        .
      </p>

      {staged.length > 0 && (
        <Group title={`${staged.length} snapped, not exported yet`} note="Others can't use these versions until you export them." command="bitx export" units={staged} />
      )}
      {issues.length > 0 && <Group title={`${issues.length} with issues`} note="These can't be snapped until they're fixed." units={issues} detail={(u) => u.status.issues[0]} />}
      {outdated.length > 0 && <Group title={`${outdated.length} with newer versions`} note="A newer version exists than the one in your workspace." units={outdated} detail={(u) => `${u.status.outdated} available`} />}

      <div className={s.next}>
        <div className={s.nextHead}>When you or an agent change code, Review shows</div>
        <div className={s.points}>
          <Point icon={<CodeIcon size={16} />} title="The contract" text="What changed in each unit's public API, and whether it breaks the units that use it." />
          <Point icon={<FlowIcon size={16} />} title="What it reaches" text="Every unit in this workspace that uses a changed one, directly or further out." />
          <Point icon={<LayersIcon size={16} />} title="Its checks" text="Types for the changed units and their direct dependents, tests and lint, when you run them." />
        </div>
      </div>
    </div>
  );
}

function Group({ title, note, command, units, detail }: { title: string; note: string; command?: string; units: Unit[]; detail?: (u: Unit) => string | undefined }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    if (!command) return;
    navigator.clipboard?.writeText(command);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };
  return (
    <section className={s.group}>
      <div className={s.groupHead}>
        <div>
          <b>{title}</b>
          <div className={s.note}>{note}</div>
        </div>
        {command && (
          <button className={s.command} onClick={copy} title="Copy the command">
            <code>{command}</code>
            {copied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
          </button>
        )}
      </div>
      <div className={s.units}>
        {units.slice(0, SHOWN).map((u) => (
          <Link key={u.id} to={unitPath(u.id)} className={s.unit}>
            <Avatar id={u.id} size="xs" />
            <span className={s.unitName}>{u.name.split('/').pop()}</span>
            <span className={s.unitWhere}>{detail?.(u) ?? u.id}</span>
          </Link>
        ))}
        {units.length > SHOWN && <div className={s.more}>and {units.length - SHOWN} more</div>}
      </div>
    </section>
  );
}

function Point({ icon, title, text }: { icon: ReactNode; title: string; text: string }) {
  return (
    <div className={s.point}>
      <span className={s.pointIcon}>{icon}</span>
      <b>{title}</b>
      <span>{text}</span>
    </div>
  );
}
