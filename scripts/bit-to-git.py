#!/usr/bin/env python3
"""Prototype: turn one component's Bit history into a git repository (no remote).

Each Bit Version becomes a commit: tree = the component's files + .bit/version.json,
parents = the version's parents, author/date/message = the version's log. Tags become git tags.

usage: bit-to-git.py <scope-dir> <scope/name> <out-dir>
"""
import json, os, subprocess, sys, zlib

scope_dir, comp_id, out = sys.argv[1], sys.argv[2], sys.argv[3]

def obj(h):
    p = os.path.join(scope_dir, 'objects', h[:2], h[2:])
    if not os.path.exists(p):
        return None
    x = zlib.decompress(open(p, 'rb').read())
    return x[x.index(b'\0') + 1:]

import hashlib
model = json.loads(obj(hashlib.sha1(comp_id.encode()).hexdigest()))
tags = {h: t for t, h in model.get('versions', {}).items()}

# every version reachable from the head that exists locally, parents first
versions, order, seen = {}, [], set()
def visit(h):
    stack = [(h, False)]
    while stack:
        cur, done = stack.pop()
        if done:
            order.append(cur); continue
        if cur in seen: continue
        body = obj(cur)
        if body is None: continue
        seen.add(cur)
        v = json.loads(body); versions[cur] = v
        stack.append((cur, True))
        for p in v.get('parents', []):
            if p not in seen: stack.append((p, False))
visit(model['head'])

os.makedirs(out, exist_ok=True)
subprocess.run(['git', 'init', '-q', '-b', 'main', out], check=True)
fi = subprocess.Popen(['git', '-C', out, 'fast-import', '--quiet'], stdin=subprocess.PIPE)
w = fi.stdin.write
mark = {}
for i, h in enumerate(order, 1):
    v = versions[h]; mark[h] = i
    log = v.get('log', {})
    who = f"{log.get('username') or 'bit'} <{log.get('email') or 'bit@local'}>"
    when = int(log.get('date', '0')) // 1000
    msg = (log.get('message') or ('tag ' + tags[h] if h in tags else 'snap')).encode()
    msg += f"\n\nbit-version: {h}\n".encode()
    w(b'commit refs/heads/main\n' + f'mark :{i}\n'.encode())
    w(f'author {who} {when} +0000\ncommitter {who} {when} +0000\n'.encode())
    w(f'data {len(msg)}\n'.encode() + msg + b'\n')
    ps = [p for p in v.get('parents', []) if p in mark]
    if ps:
        w(f'from :{mark[ps[0]]}\n'.encode())
        for p in ps[1:]:
            w(f'merge :{mark[p]}\n'.encode())
    w(b'deleteall\n')
    for f in v.get('files', []):
        data = obj(f['file']) or b''
        w(f"M 100644 inline {f['relativePath']}\ndata {len(data)}\n".encode() + data + b'\n')
    record = json.dumps({k: v[k] for k in v if k not in ('files',)}, indent=2).encode()
    w(b'M 100644 inline .bit/version.json\n' + f'data {len(record)}\n'.encode() + record + b'\n')
for h, i in mark.items():
    if h in tags:
        w(f'reset refs/tags/{tags[h]}\nfrom :{i}\n'.encode())
fi.stdin.close(); fi.wait()
subprocess.run(['git', '-C', out, 'checkout', '-q', 'main'], check=True)
print(f"{comp_id}: {len(order)} versions → {len(order)} commits, {sum(1 for h in mark if h in tags)} tags → {out}")
