#!/usr/bin/env python3
"""Compare legacy `bit status --json` with new `bit status --json`, category by category.
usage: compare-status.py <legacy.json> <new.json>"""
import json, sys

legacy = json.load(open(sys.argv[1]))
new = json.load(open(sys.argv[2]))

def ids(v):
    out = set()
    for x in v or []:
        if isinstance(x, str): out.add(x.split('@')[0])
        elif isinstance(x, dict): out.add(str(x.get('id', '')).split('@')[0])
    return out

pairs = [
    ('newComponents', 'newComponents'),
    ('stagedComponents', 'stagedComponents'),
    ('outdatedComponents', 'outdatedComponents'),
    ('importPendingComponents', 'importPendingComponents'),
    ('softTaggedComponents', 'softTaggedComponents'),
    ('localOnly', 'localOnly'),
    ('modifiedComponents', 'modifiedComponents'),
]
ok = True
for lk, nk in pairs:
    a, b = ids(legacy.get(lk)), ids(new.get(nk))
    if a == b:
        print(f"  {lk:<26} SAME ({len(a)})")
    else:
        ok = False
        print(f"  {lk:<26} DIFF legacy={len(a)} new={len(b)}")
        for x in sorted(a - b)[:5]: print(f"      only legacy: {x}")
        for x in sorted(b - a)[:5]: print(f"      only new:    {x}")
lane_a = legacy.get('currentLaneId', '')
lane_b = new.get('currentLaneId', '')
print(f"  {'currentLaneId':<26} {'SAME' if lane_a.endswith('/main') and lane_b == 'main' or lane_a == lane_b else 'DIFF'} ({lane_a} vs {lane_b})")
sys.exit(0 if ok else 1)
