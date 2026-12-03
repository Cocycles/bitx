#!/usr/bin/env python3
"""Version parity: apply the same change in two copies of an installed workspace, snap/tag one with legacy `bit` and
one with `bitx`, and compare every object written - Versions, file Sources, build artifacts, models, lane objects and
.bitmap.

usage: version-parity.py <installed-workspace> <workdir> [options] [scenario ...]
  --comp ID        component to snap/tag (default: the acme card)
  --cmd snap|tag   (default: snap)
  --flags "..."    extra flags for both, e.g. "--build --skip-tests"
  --legacy BIN     legacy binary (default: bit)
  --bitx BIN       bitx binary (default: bitx)

Snap/tag hashes are random (sha1 of a uuid) in both tools, so every Version hash the run wrote, and the .bitmap's new
snap hashes, become SELF; dates, batch ids, task start/end times and lane-history uuids are dropped; artifact files are
compared by content (tarballs by their members). Everything else must match. Without `--build` in --flags, bitx
runs with `--skip-build`: it builds versions of file:// scopes by default (legacy leaves them `pending`).

Never publishes: both runs get `--skip-tasks PublishComponents`, and npm reads a copy of ~/.npmrc without its auth
tokens - a preflight `npm whoami` against bit.cloud and npmjs must fail, or nothing runs. (A PATH shim isn't enough:
legacy puts node's own dir, where the real npm is, first on PATH before it installs capsules.) The copied scope's
server-port.txt is removed so neither CLI dials the original workspace's bit server.

Off macOS the clones are plain copies without node_modules, each installed with bitx; run it with `python -X utf8`
on Windows (the files it reads are UTF-8, not the ANSI code page).
"""
import argparse, hashlib, io, json, os, re, shutil, subprocess, sys, tarfile, time, zlib

ap = argparse.ArgumentParser()
ap.add_argument('src')
ap.add_argument('work')
ap.add_argument('scenarios', nargs='*')
ap.add_argument('--comp', default='acme.design/components/card')
ap.add_argument('--cmd', default='snap', choices=['snap', 'tag'])
ap.add_argument('--flags', default='')
ap.add_argument('--legacy', default='bit')
ap.add_argument('--bitx', default='bitx')
A = ap.parse_args()

SRC, WORK = os.path.abspath(A.src), os.path.abspath(A.work)
PRISTINE, L, B = f'{WORK}/pristine', f'{WORK}/L', f'{WORK}/B'
COMP = A.comp
SCOPE = '.bit' if os.path.isdir(f'{SRC}/.bit/objects') else '.git/bit'


def sh(cmd, cwd, env=None):
    return subprocess.run(cmd, cwd=cwd, shell=True, capture_output=True, text=True, env=env)


def bitmap_json(ws):
    return json.loads(re.sub(r'/\*.*?\*/', '', open(f'{ws}/.bitmap').read(), flags=re.S))


def comp_dir():
    for e in bitmap_json(SRC).values():
        if isinstance(e, dict) and 'name' in e and f"{e.get('scope') or e.get('defaultScope')}/{e['name']}" == COMP:
            return e['rootDir']
    raise SystemExit(f'{COMP} is not in {SRC}/.bitmap')


DIR = comp_dir()
MAIN = next((f'{DIR}/{f}' for f in ('index.ts', 'index.tsx', 'index.js') if os.path.exists(f'{SRC}/{DIR}/{f}')), None)
RESET = [SCOPE, '.bitmap', DIR]


MAC = sys.platform == 'darwin'


def is_link(p):
    return os.path.islink(p) or (hasattr(os.path, 'isjunction') and os.path.isjunction(p))


def long_path(p):
    """Windows: the \\\\?\\ form, past MAX_PATH (Bit's cache has longer paths)"""
    return '\\\\?\\' + os.path.abspath(p) if os.name == 'nt' and not p.startswith('\\\\?\\') else p


def copy(src, dst):
    """an APFS clone on macOS; elsewhere a plain copy without node_modules (its links point into the source's install:
    each clone installs its own)"""
    if MAC:
        sh(f'cp -cR {src} {dst}', '/')
        return
    src, dst = long_path(src), long_path(dst)
    if os.path.isdir(src):
        shutil.copytree(src, dst, symlinks=True, ignore=shutil.ignore_patterns('node_modules'), dirs_exist_ok=True)
    else:
        shutil.copy2(src, dst)


def remove(p):
    """p gone; off macOS a directory's node_modules stays (the clone's own install, which `copy` doesn't bring back),
    and no link is followed"""
    if MAC or not os.path.isdir(p) or is_link(p):
        if os.path.isdir(p) and not is_link(p):
            shutil.rmtree(long_path(p))
        elif os.path.lexists(p) and not is_link(p):
            os.remove(p)
        return
    for e in os.listdir(p):
        q = os.path.join(p, e)
        if e == 'node_modules' or is_link(q):
            continue
        if os.path.isdir(q):
            shutil.rmtree(long_path(q))
        else:
            os.remove(q)


def setup():
    os.makedirs(WORK, exist_ok=True)
    if not os.path.exists(PRISTINE):
        # only what a run changes; the workspaces themselves are full clones (copy-on-write on APFS)
        for r in RESET:
            os.makedirs(os.path.dirname(f'{PRISTINE}/{r}'), exist_ok=True)
            copy(f'{SRC}/{r}', f'{PRISTINE}/{r}')
    for d in (L, B):
        if not os.path.exists(d):
            print(f'cloning {d} …', flush=True)
            copy(SRC, d)
            if not MAC:
                print(f'installing {d} …', flush=True)
                r = sh(f'{A.bitx} install', d)
                if r.returncode != 0:
                    raise SystemExit(f'install failed in {d}:\n{(r.stdout + r.stderr)[-2000:]}')


def safe_env():
    """npm without credentials (registries kept, auth lines dropped) and no bit server"""
    npmrc = f'{WORK}/npmrc-no-auth'
    src = os.path.expanduser('~/.npmrc')
    lines = open(src).read().splitlines() if os.path.exists(src) else []
    with open(npmrc, 'w') as f:
        f.write('\n'.join(l for l in lines if not re.search(r'_auth|_password|username|email|certfile|keyfile', l)) + '\n')
    env = dict(os.environ)
    env['NPM_CONFIG_USERCONFIG'] = npmrc
    env['BIT_CLI_SERVER'] = 'false'
    for k in [k for k in env if k.upper() in ('NPM_TOKEN', 'NODE_AUTH_TOKEN') or k.lower().endswith('_authtoken')]:
        del env[k]
    return env


def preflight(env):
    for reg in ('https://node-registry.bit.cloud', 'https://registry.npmjs.org'):
        for ws in (L, B):
            r = subprocess.run([shutil.which('npm') or 'npm', 'whoami', f'--registry={reg}'], cwd=ws, env=env, capture_output=True, text=True)
            if r.returncode == 0:
                raise SystemExit(f'refusing to run: npm is still authenticated to {reg} in {ws} ({r.stdout.strip()})')
    for ws in (L, B):
        p = f'{ws}/{SCOPE}/server-port.txt'
        if os.path.exists(p):
            os.remove(p)


def publish_guard(flags):
    m = re.search(r'--skip-tasks[ =]("[^"]*"|\S+)', flags)
    if not m:
        return f'{flags} --skip-tasks PublishComponents'
    tasks = m.group(1).strip('"')
    return flags.replace(m.group(0), f'--skip-tasks "{tasks},PublishComponents"')


def reset(ws):
    for r in RESET:
        remove(f'{ws}/{r}')
        copy(f'{PRISTINE}/{r}', f'{ws}/{r}')


def objects(ws):
    out = {}
    root = f'{ws}/{SCOPE}/objects'
    for d in os.listdir(root):
        if len(d) != 2:
            continue
        for f in os.listdir(f'{root}/{d}'):
            if f.startswith('.'):
                continue
            out[d + f] = open(f'{root}/{d}/{f}', 'rb').read()
    return out


def decode(b):
    x = zlib.decompress(b)
    i = x.index(b'\0')
    kind = x[:x.index(b' ')].decode()
    return kind, x[i + 1:]


def read_object(ws, h):
    p = f'{ws}/{SCOPE}/objects/{h[:2]}/{h[2:]}'
    return decode(open(p, 'rb').read())[1] if os.path.exists(p) else None


def written(ws, before):
    """objects that are new or whose bytes changed"""
    now = objects(ws)
    return {h: decode(b) for h, b in now.items() if before.get(h) != b}


def bitmap_versions(ws):
    bm = bitmap_json(ws)
    return {f"{e.get('scope') or e.get('defaultScope')}/{e['name']}": e.get('version') for k, e in bm.items() if isinstance(e, dict) and 'name' in e}


def strip_times(v):
    if isinstance(v, dict):
        return {k: strip_times(x) for k, x in v.items() if k not in ('startTime', 'endTime', 'duration')}
    if isinstance(v, list):
        return [strip_times(x) for x in v]
    return v


def content_key(ws, h, rel, self_hashes):
    """an artifact file by its content, SELF-normalized; a tarball by its members"""
    body = read_object(ws, h)
    if body is None:
        return f'missing object {h}'

    def norm(b):
        for s in self_hashes:
            b = b.replace(s.encode(), b'SELF')
        return f'sha1:{hashlib.sha1(b).hexdigest()[:12]} ({len(b)}B)'
    if rel.endswith(('.tgz', '.tar.gz')):
        try:
            with tarfile.open(fileobj=io.BytesIO(body), mode='r:gz') as t:
                return {m.name: norm(t.extractfile(m).read()) for m in t.getmembers() if m.isfile()}
        except tarfile.TarError as e:
            return f'unreadable tarball: {e}'
    return norm(body)


def normalize(obj, self_hashes, ref_bodies, ws=None):
    """replace snap hashes with SELF, drop dates/batch ids/times, inline referenced edge/graph sources, compare
    artifact files by content"""
    if ws:
        for e in obj.get('extensions', []) if isinstance(obj.get('extensions'), list) else []:
            data = e.get('data') if isinstance(e, dict) else None
            if isinstance(data, dict) and isinstance(data.get('artifacts'), list):
                for art in data['artifacts']:
                    files = art.get('files') or []
                    art['files'] = {f['relativePath']: content_key(ws, f['file'], f['relativePath'], self_hashes) for f in files}
    s = json.dumps(strip_times(obj), sort_keys=True)
    for h in self_hashes:
        s = s.replace(h, 'SELF')
    v = json.loads(s)
    if isinstance(v, dict):
        # legacy's file order within a directory depth follows async I/O (not reproducible); compare as a set
        if isinstance(v.get('files'), list):
            v['files'] = sorted(v['files'], key=lambda f: f.get('relativePath', ''))
        # flattened dependencies/edges are sets (their order follows graph-traversal internals)
        if isinstance(v.get('flattenedDependencies'), list):
            v['flattenedDependencies'] = sorted(v['flattenedDependencies'], key=lambda d: json.dumps(d, sort_keys=True))
        # legacy's dependency order follows its file order, which isn't deterministic for nested dirs
        for key in ('dependencies', 'devDependencies'):
            if isinstance(v.get(key), list):
                v[key] = sorted(v[key], key=lambda d: json.dumps(d.get('id'), sort_keys=True))
        for e in v.get('extensions', []) if isinstance(v.get('extensions'), list) else []:
            data = e.get('data') if isinstance(e, dict) else None
            if isinstance(data, dict) and isinstance(data.get('dependencies'), list):
                data['dependencies'] = sorted(data['dependencies'], key=lambda d: (d.get('__type', ''), d.get('lifecycle', ''), d.get('id', '')))
            if isinstance(data, dict) and isinstance(data.get('compositions'), list):
                data['compositions'] = sorted(data['compositions'], key=lambda c: (c.get('filepath', ''), c.get('identifier', '')))
            if isinstance(data, dict) and isinstance(data.get('artifacts'), list):
                # artifacts are matched by task and name, not by the order the tasks finished in
                data['artifacts'] = sorted(data['artifacts'], key=lambda a: (json.dumps(a.get('task'), sort_keys=True), a.get('name', '')))
        if isinstance(v.get('docs'), list):
            v['docs'] = sorted(v['docs'], key=lambda d: (d.get('filePath', ''), d.get('name', '')))
        for e in v.get('extensions', []) if isinstance(v.get('extensions'), list) else []:
            df = (e.get('data') or {}).get('devFiles') if isinstance(e, dict) else None
            if isinstance(df, dict):
                for k in df:
                    df[k] = sorted(df[k])
        if isinstance(v.get('log'), dict):
            v['log'].pop('date', None)
        # bitx records the runtime version with its own as semver build metadata (`2.2.164+bitx.0.1.0`, snap.rs
        # version_bit_version), on purpose: compare the runtime version
        if isinstance(v.get('bitVersion'), str):
            v['bitVersion'] = v['bitVersion'].split('+bitx.')[0]
        v.pop('batchId', None)
        for key in ('flattenedEdgesRef', 'dependenciesGraphRef', 'flattenedDependenciesRef'):
            if v.get(key) and v[key] in ref_bodies:
                body = ref_bodies[v[key]]
                for h in self_hashes:
                    body = body.replace(h, 'SELF')
                v[key] = {'inlined': json.loads(body) if body.strip().startswith(('[', '{')) else body}
        if isinstance(v.get('dependenciesGraphRef'), dict) and isinstance(v['dependenciesGraphRef'].get('inlined'), dict):
            # bitx records only the component's external packages (component dependencies are pinned by the
            # component graph); peer suffixes follow each tool's peer resolution. Compare the external direct
            # dependencies: name, lifecycle and resolved package version
            g = v['dependenciesGraphRef']['inlined']
            pkgs = g.get('packages', {})
            root = next((e for e in g.get('edges', []) if e.get('id') == '.'), {'neighbours': []})
            ext = []
            for n in root['neighbours']:
                pkg_id = n['id'].split('(')[0]
                if 'component' in pkgs.get(pkg_id, {}):
                    continue
                ext.append([n.get('name'), n.get('lifecycle'), pkg_id])
            v['dependenciesGraphRef'] = {'external direct dependencies': sorted(ext)}
        if isinstance(v.get('origin'), dict) and isinstance(v['origin'].get('lane'), dict):
            v['origin']['lane'].pop('hash', None)
        if isinstance(v.get('flattenedEdgesRef'), dict) and isinstance(v['flattenedEdgesRef'].get('inlined'), list):
            # legacy writes {source, target, type} objects, bitx the [source, target, type] form legacy also
            # reads (depEdgeFromArray); either way the edges are a set
            def node(n):
                return n if isinstance(n, str) else f"{n['scope']}/{n['name']}" + (f"@{n['version']}" if n.get('version') else '')
            edges = [e if isinstance(e, list) else [node(e['source']), node(e['target']), e['type']] for e in v['flattenedEdgesRef']['inlined']]
            v['flattenedEdgesRef']['inlined'] = sorted(edges)
    return v


def diff(a, b, path=''):
    out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a:
                out.append(f'{path}/{k}: only in bitx')
            elif k not in b:
                out.append(f'{path}/{k}: only in legacy')
            else:
                out += diff(a[k], b[k], f'{path}/{k}')
    elif isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        for i, (x, y) in enumerate(zip(a, b)):
            out += diff(x, y, f'{path}[{i}]')
    elif a != b:
        out.append(f'{path}: legacy={json.dumps(a)[:140]} bitx={json.dumps(b)[:140]}')
    return out


def self_hashes(ws, objs):
    """every Version the run wrote (tag and snap hashes are random) and the .bitmap's new snap hashes"""
    selfs = {h for h, (k, _) in objs.items() if k == 'Version'}
    before = bitmap_versions(PRISTINE)
    selfs |= {v for k, v in bitmap_versions(ws).items() if v and re.fullmatch(r'[0-9a-f]{40}', v) and before.get(k) != v}
    return sorted(selfs)


def created_only(objs, since_ms):
    """what the snap/tag made, not what it fetched: Versions dated from the run's start on, and the Component and
    VersionHistory objects of their components. A fetched object is the remote's, byte for byte - each tool may fetch
    more or less history (legacy fetches an env's older Versions too), which isn't what it writes. (kept, fetched)"""
    made = set()
    for h, (k, body) in objs.items():
        if k == 'Version':
            v = json.loads(body)
            try:
                date = int((v.get('log') or {}).get('date') or 0)
            except ValueError:
                date = 0
            if date >= since_ms - 1000:
                made.add(h)
    ids = set()
    for h in made:
        o = json.loads(objs[h][1]).get('origin', {}).get('id', {})
        ids.add(f"{o.get('scope')}/{o.get('name')}")
    kept, fetched = {}, 0
    for h, (k, body) in objs.items():
        if k == 'Version' and h not in made:
            fetched += 1
            continue
        if k in ('Component', 'VersionHistory'):
            v = json.loads(body)
            if f"{v.get('scope')}/{v.get('name')}" not in ids:
                fetched += 1
                continue
        kept[h] = (k, body)
    return kept, fetched


def compare(lw, bw, l_before, b_before, l_since, b_since):
    lo, l_fetched = created_only(written(lw, l_before), l_since)
    bo, b_fetched = created_only(written(bw, b_before), b_since)
    if l_fetched != b_fetched:
        print(f'      (note: objects fetched, not written - legacy {l_fetched}, bitx {b_fetched}; not compared)', flush=True)
    l_self, b_self = self_hashes(lw, lo), self_hashes(bw, bo)
    refs_l = {h: body.decode('utf-8', 'replace') for h, (k, body) in lo.items() if k == 'Source'}
    refs_b = {h: body.decode('utf-8', 'replace') for h, (k, body) in bo.items() if k == 'Source'}
    report = []

    # Versions, matched by component
    def versions(ws, objs, selfs, refs):
        out = {}
        for h, (k, body) in objs.items():
            if k == 'Version':
                v = json.loads(body)
                cid = f"{v['origin']['id']['scope']}/{v['origin']['id']['name']}"
                out[cid] = normalize(v, selfs, refs, ws)
        return out
    lv, bv = versions(lw, lo, l_self, refs_l), versions(bw, bo, b_self, refs_b)
    for cid in sorted(set(lv) | set(bv)):
        if cid not in bv:
            report.append(f'Version {cid}: only legacy wrote it')
        elif cid not in lv:
            report.append(f'Version {cid}: only bitx wrote it')
        else:
            report += [f'Version {cid}{d}' for d in diff(lv[cid], bv[cid])]

    # file Sources: same content set?
    def file_sources(objs):
        refd = set()
        for h, (k, body) in objs.items():
            if k == 'Version':
                for f in json.loads(body).get('files', []):
                    refd.add(f['file'])
        return {h for h in refd if h in objs}
    fl, fb = file_sources(lo), file_sources(bo)
    if fl != fb:
        report.append(f'file Sources differ: legacy-only {sorted(fl - fb)[:3]} bitx-only {sorted(fb - fl)[:3]}')

    # other objects by type
    def others(objs, selfs):
        out = {}
        for h, (k, body) in objs.items():
            if k in ('Version', 'Source'):
                continue
            v = json.loads(body)
            out[f'{k}:{v.get("scope", "")}/{v.get("name", "")}'] = normalize(v, selfs, {})
        return out
    ol, ob = others(lo, l_self), others(bo, b_self)
    for key in sorted(set(ol) | set(ob)):
        if key not in ob:
            report.append(f'{key}: written only by legacy')
        elif key not in ol:
            report.append(f'{key}: written only by bitx')
        else:
            a, b = ol[key], ob[key]
            if key.startswith('LaneHistory'):
                a = sorted(a['history'].values(), key=lambda x: x['log'].get('message', '')) if isinstance(a.get('history'), dict) else a
                b = sorted(b['history'].values(), key=lambda x: x['log'].get('message', '')) if isinstance(b.get('history'), dict) else b
                for x in a + b:
                    x['log'].pop('date', None)
            report += [f'{key}{d}' for d in diff(a, b)]

    # .bitmap
    bl, bb = bitmap_versions(lw), bitmap_versions(bw)
    for cid in sorted(set(bl) | set(bb)):
        a, b = bl.get(cid), bb.get(cid)
        a = 'SELF' if a in l_self else a
        b = 'SELF' if b in b_self else b
        if a != b:
            report.append(f'.bitmap {cid}: legacy={a} bitx={b}')

    return report


# ---- scenarios: the same edit applied to both copies; (edit, extra flags)
def append(path, text):
    def f(ws):
        with open(f'{ws}/{path}', 'a') as fh:
            fh.write(text)
    return f


def write(path, text):
    def f(ws):
        with open(f'{ws}/{path}', 'w') as fh:
            fh.write(text)
    return f


def delete(path):
    return lambda ws: os.remove(f'{ws}/{path}')


def chain(*fns):
    def f(ws):
        for fn in fns:
            fn(ws)
    return f


BASE = COMP.split('/')[-1]
SCENARIOS = {'unmodified': (lambda ws: None, '--unmodified')}
if MAIN:
    SCENARIOS.update({
        'edit-file': (append(MAIN, '\n// parity: edit\n'), ''),
        'add-file': (chain(write(f'{DIR}/parity-helper.ts', 'export const parityHelper = () => 1;\n'),
                           append(MAIN, "\nexport { parityHelper } from './parity-helper';\n")), ''),
        'add-composition': (write(f'{DIR}/parity.composition.tsx', "import React from 'react';\nexport const Parity = () => <div>parity</div>;\n"), ''),
        'edit-docs': (write(f'{DIR}/{BASE}.docs.mdx', (open(f'{SRC}/{DIR}/{BASE}.docs.mdx').read() if os.path.exists(f'{SRC}/{DIR}/{BASE}.docs.mdx') else '') + '\n\nMore docs from the parity run.\n'), ''),
        'add-test-file': (write(f'{DIR}/parity.spec.ts', "it('works', () => {});\n"), ''),
    })
if COMP == 'acme.design/components/card':
    SCENARIOS.update({
        'delete-file': (chain(delete(f'{DIR}/card-media.tsx'), write(f'{DIR}/card.tsx', open(f'{SRC}/{DIR}/card.tsx').read().replace("import { CardMedia", "// import { CardMedia"))), ''),
        'add-package-import': (append(f'{DIR}/card.tsx', "\nimport classNames from 'classnames';\nexport const cx = classNames;\n"), ''),
    })


# a command each tool runs itself before the snap (only snaps go on a lane): its objects are compared too
PRE = {}
if MAIN and A.cmd == 'snap':
    SCENARIOS['on-lane'] = (append(MAIN, '\n// parity: on a lane\n'), '')
    PRE['on-lane'] = 'lane create parity-lane'


def run(bin_, ws, side, name, extra, env):
    pre_out = ''
    if name in PRE:
        p = sh(f'{bin_} {PRE[name]}', ws, env)
        pre_out = f'$ {PRE[name]}\n{p.stdout}{p.stderr}\n'
        if p.returncode != 0:
            return False, pre_out
    # bitx builds a version whose scope is a file:// remote by default (nothing else ever will: no Ripple behind it),
    # where legacy leaves it `pending` - by design, not a parity gap. Without --build both are compared unbuilt
    own = ' --skip-build' if side == 'B' and not re.search(r'(^|\s)--(build|skip-build)\b', A.flags) else ''
    r = sh(f'{bin_} {A.cmd} {COMP} -m "parity {name}" {publish_guard(A.flags)}{own} {extra}', ws, env)
    out = pre_out + r.stdout + r.stderr
    with open(f'{WORK}/{name}-{side}.out', 'w') as f:
        f.write(out)
    return r.returncode == 0 and re.search(r'\b(snapped|tagged)\b', out) is not None, out


def main():
    setup()
    env = safe_env()
    for name, (fn, extra) in SCENARIOS.items():
        if A.scenarios and name not in A.scenarios:
            continue
        for ws in (L, B):
            reset(ws)
            fn(ws)
        preflight(env)
        lb, bb = objects(L), objects(B)
        l_since = time.time() * 1000
        lok, lout = run(A.legacy, L, 'L', name, extra, env)
        b_since = time.time() * 1000
        bok, bout = run(A.bitx, B, 'B', name, extra, env)
        if not lok or not bok:
            res = [f'{A.cmd} failed: legacy={"ok" if lok else lout[-400:]} bitx={"ok" if bok else bout[-400:]}']
        else:
            res = compare(L, B, lb, bb, l_since, b_since)
        with open(f'{WORK}/{name}.report', 'w') as f:
            f.write('\n'.join(res) + '\n')
        print(f'{name:<20} {"MATCH" if not res else f"{len(res)} differences"}  (full: {WORK}/{name}.report)', flush=True)
        limit = 10**9 if os.environ.get('ALL') else 12
        for d in res[:limit]:
            print(f'      {d}')
        if len(res) > limit:
            print(f'      … {len(res) - limit} more (ALL=1 for all)')


main()
