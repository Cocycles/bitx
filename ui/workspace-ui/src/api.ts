// The workspace as bitx serves it (/api/next/*): plain JSON from the Rust model.
import { useEffect, useState, useCallback, useRef } from 'react';

export type Change = 'code' | 'deps' | 'config';
export type Status = { new: boolean; modified: boolean; staged: number; outdated: string | null; issues: string[]; reasons: string[]; files: number; change: Change | null };
export type Kind = 'app' | 'service' | 'library' | 'module' | 'aspect' | string;

export type Unit = {
  id: string;
  scope: string;
  name: string;
  version: string;
  env: string | null;
  envIcon?: string | null;
  language: string;
  kind: Kind;
  usedBy: number;
  packageName: string;
  mainFile: string;
  /// its folder, workspace-relative (absent for a unit with no folder)
  dir?: string | null;
  deprecated: boolean;
  status: Status;
  /// the env's preview server and the first composition (list items), for a live thumbnail
  preview?: string | null;
  composition?: string | null;
  description?: string;
};

export type Dependency = { id: string; component: string | null; packageName: string | null; version: string; lifecycle: string; type: string };

export type UnitDetails = Unit & {
  /** false right after start, while bitx asks the envs how they preview: no preview server is known yet */
  previewsPlanned?: boolean;
  files: string[];
  devFiles: { aspect: string; files: string[] }[];
  dependencies: Dependency[];
  dependents: string[];
  compositions: { identifier: string; name: string; file: string }[];
  preview: string | null;
  readme: string | null;
  history: { tag: string; hash: string }[];
  aspects: string[];
};

export type WorkspaceInfo = { name: string; icon: string; scope: string; lane: string | null; components: number };
/** who's logged in to bit.cloud (`bitx login`); null: nobody */
export type Me = { username: string; displayName: string | null; image: string | null } | null;
export type UnitsGraph ={ edges: { source: string; target: string; lifecycle: string }[] };
/** a class's or interface's member, one line; `doc`: its doc comment's text */
export type ApiMember = { name: string; kind: string; signature: string; static: boolean; internal: boolean; from: string | null; release: string | null; doc: string | null; value?: string | null };
export type ApiItem = { name: string; kind: string; signature: string; summary: string; file: string; typeOnly: boolean; doc?: string | null; release?: string | null; members?: ApiMember[]; value?: string | null };
export type Api = { mainFile: string; items: ApiItem[]; problems: [string, string][] };
export type ApiChange = { name: string; kind: string; change: string; before?: string; after?: string; verdict: 'breaking' | 'feature' | 'compatible' | 'review' | string; reason?: string };
export type Contract = { base: string | null; exports: number; breaking: number; feature: number; review: number; changes: ApiChange[] };
export type Hunk = { oldStart: number; newStart: number; context: string | null; lines: [string, string][] };
export type FileDiff = { path: string; status: 'added' | 'deleted' | 'modified'; additions: number; deletions: number; test: boolean; hunks: Hunk[] };
export type Diff = { base: string | null; files: FileDiff[] };
export type ChangedUnit = Unit & { files: number; additions: number; deletions: number; testsTouched: boolean; dependents: string[]; base?: string | null; sinceExport?: boolean };
/** a use, in a dependent's own code, of an API change that can break it: its file (in the dependent) and line */
export type ApiUse = { file: string; line: number; package: string; export: string; verdict: 'breaks' | 'review' | 'safe' | string; note: string };
/** what the API changes do to the units using the changed ones directly - each dependent's code read for uses */
export type Impact = { checked: number; dependents: { id: string; verdict: 'breaks' | 'review' | 'safe' | 'unknown' | string; uses: ApiUse[]; filesUsing: number }[] };
/** where bit.cloud serves the review base's built preview, or why there's none */
export type BasePreview = { version?: string; url?: string; env?: string; reason?: string; open?: boolean; page?: string | null };
export type Changes = { changed: ChangedUnit[]; impacted: string[] };
export type TypeDecl = { found: boolean; file?: string; line?: number; text?: string; from?: string; unit?: string | null };
export type HistoryEntry = { hash: string; tag: string | null; message: string; username: string; displayName: string | null; profileImage: string | null; date: string | null; parents: string[]; remote?: boolean };
export type History = { head: string | null; current: string; entries: HistoryEntry[] };
export type CheckTask = 'test' | 'check-types' | 'lint';
export type CheckResult = { task: CheckTask; ok: boolean; results: { ids: string[]; ok: boolean; output: string; ms: number }[] };

/*
 * The last answer to each request, so a page seen before (or hovered in the sidebar) shows at once while it
 * refreshes - no skeleton between pages. `useLive` takes the hit a load found synchronously (`takeHit`): a request's
 * first line runs before its first await.
 */
const seen = new Map<string, unknown>();
const SEEN_MAX = 400;
let hit: { v: unknown } | undefined;
function remember(key: string, v: unknown) {
  seen.delete(key);
  seen.set(key, v);
  if (seen.size > SEEN_MAX) seen.delete(seen.keys().next().value!);
}
function recall(key: string) {
  if (seen.has(key)) hit = { v: seen.get(key) };
}
export function takeHit(): { v: unknown } | undefined {
  const h = hit;
  hit = undefined;
  return h;
}

async function get<T>(path: string): Promise<T> {
  recall(path);
  const res = await fetch(`/api/next/${path}`, { cache: 'no-store' });
  if (!res.ok) throw new Error(`${res.status} ${await res.text()}`);
  const v = await res.json();
  remember(path, v);
  return v;
}

/// a unit's page data ahead of a click (a sidebar or card hover): the page then opens with it
const warming = new Set<string>();
export function warmUnit(id: string) {
  const key = `component?id=${encodeURIComponent(id)}`;
  if (seen.has(key) || warming.has(id)) return;
  warming.add(id);
  api.unit(id).catch(() => {}).finally(() => warming.delete(id));
}
const q = (id: string) => encodeURIComponent(id);

export const api = {
  workspace: () => get<WorkspaceInfo>('workspace'),
  me: () => get<Me>('me'),
  units: () => get<Unit[]>('components'),
  unit: (id: string) => get<UnitDetails>(`component?id=${q(id)}`),
  graph: () => get<UnitsGraph>('units-graph'),
  api: (id: string) => get<Api>(`api?id=${q(id)}`),
  contract: (id: string) => get<Contract>(`contract?id=${q(id)}`),
  diff: (id: string) => get<Diff>(`diff?id=${q(id)}`),
  changes: () => get<Changes>('changes'),
  impact: () => get<Impact>('impact'),
  basePreview: (id: string) => get<BasePreview>(`base-preview?id=${q(id)}`),
  history: (id: string) => get<History>(`history?id=${q(id)}`),
  type: (id: string, name: string) => get<TypeDecl>(`type?id=${q(id)}&name=${q(name)}`),
  file: async (id: string, path: string) => {
    const key = `file?id=${q(id)}&path=${q(path)}`;
    recall(key);
    const res = await fetch(`/api/next/${key}`, { cache: 'no-store' });
    if (!res.ok) throw new Error(`${res.status}`);
    const text = await res.text();
    remember(key, text);
    return text;
  },
  addReadme: async (id: string, content: string): Promise<{ path?: string; error?: string }> => {
    const res = await fetch('/api/next/readme', { method: 'POST', body: JSON.stringify({ id, content }) });
    return res.json();
  },
  check: async (task: CheckTask, ids: string[]): Promise<CheckResult> => {
    const res = await fetch('/api/next/check', { method: 'POST', body: JSON.stringify({ task, ids }) });
    return res.json();
  },
};

/// what changed in the workspace (bitx's watcher)
type Listener = (e: { type: string; id: string }) => void;
const listeners = new Set<Listener>();
let socket: WebSocket | null = null;
function connect() {
  if (socket) return;
  socket = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/next/events`);
  socket.onmessage = (m) => listeners.forEach((l) => l(JSON.parse(m.data)));
  socket.onclose = () => {
    socket = null;
    setTimeout(connect, 1000);
  };
}

export function onWorkspaceEvent(l: Listener) {
  connect();
  listeners.add(l);
  return () => void listeners.delete(l);
}

/// reruns `load` when its unit (or, without an id, any unit) changes; the last data stays while reloading
/// retries of a transient failure: 0.3s doubling, ~19s in all
const RETRIES = 6;
/// the server unreachable (fetch rejects with a TypeError) or not ready yet (5xx)
const transient = (e: unknown) => e instanceof TypeError || /^5\d\d\b/.test(String((e as Error)?.message ?? ''));

export function useLive<T>(load: () => Promise<T>, deps: unknown[], id?: string): { data?: T; error?: string; loading: boolean; reload: () => void } {
  // a page's first render already has its last answer, if any (the request starts here, the effect below takes it)
  const started = useRef<Promise<T> | undefined>(undefined);
  // the data on screen is the previous page's, kept while this one loads (not its own: not kept on an error)
  const carried = useRef(false);
  const [state, setState] = useState<{ data?: T; error?: string; loading: boolean }>(() => {
    takeHit();
    started.current = load();
    started.current.catch(() => {});
    const h = takeHit();
    return h ? { data: h.v as T, loading: true } : { loading: true };
  });
  const seq = useRef(0);
  const reload = useCallback((first?: unknown) => {
    // (a handler's event when wired as `onClick={reload}`: only a promise the mount started counts)
    const start = first instanceof Promise ? (first as Promise<T>) : undefined;
    const n = ++seq.current;
    setState((s) => ({ ...s, loading: true }));
    // bitx still loading the workspace (a refresh right after start) fails a few requests: those retry, still loading,
    // and only an error that persists - or isn't transient - shows
    const attempt = (tries: number) =>
      (tries === 0 && start ? start : load()).then(
        (data) => {
          if (n !== seq.current) return;
          carried.current = false;
          setState({ data, loading: false });
        },
        (e) => {
          if (n !== seq.current) return;
          if (tries < RETRIES && transient(e)) {
            setTimeout(() => n === seq.current && attempt(tries + 1), 300 * 2 ** tries);
            return;
          }
          // (a failed reload keeps what's on screen; a failed new page doesn't leave the previous one under its URL)
          setState((s) => ({ ...(carried.current ? {} : s), loading: false, error: String(e?.message ?? e) }));
        },
      );
    attempt(0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  // a new page (or unit): its last answer at once if there is one, refreshed behind it; else what was on screen
  // stays a moment (most answers land within it) before the skeleton - no blink between pages
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    // (the first run: the request the first render started, its answer shown already)
    if (started.current) {
      const first = started.current;
      started.current = undefined;
      reload(first);
      return () => {
        seq.current++;
      };
    }
    takeHit();
    const first = load();
    const h = takeHit();
    carried.current = !h;
    if (h) setState({ data: h.v as T, loading: true });
    else {
      setState((s) => ({ data: s.data, loading: true }));
      timer = setTimeout(() => setState((s) => (s.loading ? { loading: true } : s)), 250);
    }
    first.catch(() => {});
    reload(first);
    return () => {
      clearTimeout(timer);
      seq.current++;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reload]);
  // a save recompiles several units at once: one reload per burst of events
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = onWorkspaceEvent((e) => {
      // (the previews planned after start: every unit's preview server is known now)
      if (id && e.id !== id && e.type !== 'previews') return;
      clearTimeout(timer);
      timer = setTimeout(() => reload(), 400);
    });
    return () => {
      clearTimeout(timer);
      off();
    };
  }, [reload, id]);
  return { ...state, reload };
}
