#!/usr/bin/env python3
"""Compares two bitx builds' API verdicts, as their `BITX_DEBUG_API_LOG` records hold them (scripts/api-verdict-diff.sh
writes them): fails on any change or component the new build judges weaker than the base did (breaking > review >
feature > compatible/internal), unless the allow-list explains it.

usage: compare.py <base records dir> <new records dir> <allow-list.json> [--report <file>]

Each records dir holds one directory per suite (an e2e suite, `zod`), each with the JSON records of the commands
run in it. Records pair up by suite, e2e case (`BITX_E2E_CASE`), hook and command line - the k-th of each in the
base with the k-th in the new build. What's compared, per paired record and component:
  - the bump (`api::bump`): major > review > minor > patch
  - each change the base listed with a verdict above compatible: the new build's strongest verdict for a change of
    the same name and kind (else, none of that kind, of the same name) must be at least as strong ("missing" counts
    as compatible)
Allow-list entries (JSON list) match a weakening by regular expressions over its fields - `suite`, `case`, `hook`,
`id`, `name`, `kind`, `change`, `base_verdict`, `new_verdict`, `base_reason`, `new_reason` (a field not given
matches anything) - and need a `why`. A component's weaker bump is explained when each weakened change in it is.
"""
import json, os, re, sys
from collections import defaultdict

RANK = {"breaking": 3, "review": 2, "feature": 1, "compatible": 0, "internal": 0, "": 0}
BUMP = {"major": 3, "review": 2, "minor": 1, "patch": 0, None: 0}


def bump(changes):
    r = max((RANK.get(c.get("verdict", ""), 0) for c in changes or []), default=0)
    return {3: "major", 2: "review", 1: "minor", 0: "patch"}[r]


def by_component(hook, data):
    """{id: [changes] | None} from a record's data"""
    if hook == "syntax":
        return {i: c for i, c in data}
    if hook in ("typescript", "dependents"):
        return {i: c for i, c in data[0]}
    if hook == "since":
        return dict(data[0])
    return {}


def load(root):
    """{(suite, case, workspace, hook, args): [record data, in order]} - `workspace` the ordinal of the record's working
    directory among the case's, in the order the case first ran a command in each (a case's workspaces are made one
    after another: the same ordinal is the same workspace in both builds' runs)"""
    out = defaultdict(list)
    for suite in sorted(os.listdir(root)):
        d = os.path.join(root, suite)
        if not os.path.isdir(d):
            continue
        recs = []
        for f in os.listdir(d):
            if f.endswith(".json"):
                try:
                    recs.append(json.load(open(os.path.join(d, f))))
                except Exception as e:
                    print(f"unreadable record {d}/{f}: {e}", file=sys.stderr)
        recs.sort(key=lambda r: int(r.get("t", "0")))
        dirs = defaultdict(dict)
        for r in recs:
            case = r.get("case", "")
            ws = dirs[case].setdefault(r.get("cwd", ""), len(dirs[case]))
            # (a temporary path in an argument isn't part of the command)
            args = " ".join(re.sub(r"bitx-e2e-\d+-\d+", "bitx-e2e-N", a) for a in r.get("args", []) if not a.startswith("/"))
            out[(suite, case, ws, r["hook"], args)].append(by_component(r["hook"], r["data"]))
    return out


def main():
    args = sys.argv[1:]
    report = None
    if "--report" in args:
        i = args.index("--report")
        report = args[i + 1]
        del args[i : i + 2]
    base_dir, new_dir, allow_file = args
    allow = json.load(open(allow_file)) if os.path.exists(allow_file) else []
    for a in allow:
        if not a.get("why"):
            sys.exit(f"allow-list entry without a `why`: {a}")
    base, new = load(base_dir), load(new_dir)
    cases = set()
    stats = defaultdict(int)
    weak, strong, unpaired = [], [], []
    for key in sorted(set(base) | set(new)):
        b, n = base.get(key, []), new.get(key, [])
        if len(b) != len(n):
            unpaired.append((key, len(b), len(n)))
        # (a record only the base has - the dependents compared only when a seed's bump wasn't a patch: the new build
        # judged none of theirs changed - is compared with nothing changed; one only the new build has, skipped)
        n = n + [{}] * max(0, len(b) - len(n))
        for rb, rn in zip(b, n):
            stats["records"] += 1
            cases.add(key[:2])
            for cid, bc in rb.items():
                nc = rn.get(cid)
                stats["components"] += 1
                bb, nb = bump(bc), bump(nc)
                comp_weak = []
                for c in bc or []:
                    stats["changes"] += 1
                    r = RANK.get(c.get("verdict", ""), 0)
                    # (a change of the same name and kind, else of the same name: an export and the const merged
                    # with it share a name)
                    same = [x for x in (nc or []) if x["name"] == c["name"] and x.get("kind", "") == c.get("kind", "")]
                    same = same or [x for x in (nc or []) if x["name"] == c["name"]]
                    best = max(same, key=lambda x: RANK.get(x.get("verdict", ""), 0), default=None)
                    nr = RANK.get(best.get("verdict", ""), 0) if best else 0
                    if nr < r:
                        w = {
                            "suite": key[0], "case": key[1], "workspace": key[2], "hook": key[3], "args": key[4], "id": cid,
                            "name": c["name"], "kind": c.get("kind", ""), "change": c.get("change", ""),
                            "base_verdict": c.get("verdict", ""), "new_verdict": best.get("verdict", "") if best else "missing",
                            "base_reason": c.get("reason") or "", "new_reason": (best.get("reason") or "") if best else "",
                        }
                        w["allowed"] = next((a["why"] for a in allow if all(re.search(v, str(w.get(k, ""))) for k, v in a.items() if k != "why")), None)
                        comp_weak.append(w)
                    elif nr > r:
                        stats["strengthened changes"] += 1
                weak.extend(comp_weak)
                if BUMP[nb] < BUMP[bb]:
                    explained = bool(comp_weak) and all(w["allowed"] for w in comp_weak)
                    stats["weaker bumps"] += 1
                    if not explained:
                        weak.append({"suite": key[0], "case": key[1], "workspace": key[2], "hook": key[3], "args": key[4], "id": cid, "name": "(bump)", "kind": "", "change": "", "base_verdict": bb, "new_verdict": nb, "base_reason": "", "new_reason": "", "allowed": None})
                elif BUMP[nb] > BUMP[bb]:
                    strong.append((key, cid, bb, nb))
    unexplained = [w for w in weak if not w["allowed"]]
    allowed = [w for w in weak if w["allowed"]]
    lines = []
    lines.append(f"cases: {len(cases)}  records paired: {stats['records']}  component verdicts: {stats['components']}  changes compared: {stats['changes']}")
    lines.append(f"weakened changes: {len([w for w in weak if w['name'] != '(bump)'])} ({len(allowed)} allowed, {len(unexplained)} unexplained)  weaker bumps: {stats['weaker bumps']}  stronger bumps: {len(strong)}  strengthened changes: {stats['strengthened changes']}")
    if unpaired:
        lines.append(f"records without a pair (a hook one build ran and the other didn't: the dependents, compared only after a seed's non-patch bump; a case that failed earlier): {len(unpaired)}")
        for key, nb, nn in unpaired[:40]:
            lines.append(f"  {key[0]} {key[1]} #{key[2]} {key[3]} `{key[4]}`: base {nb}, new {nn}")
    by_why = defaultdict(int)
    for w in allowed:
        by_why[w["allowed"]] += 1
    if by_why:
        lines.append("allowed (intended corrections):")
        for why, k in sorted(by_why.items(), key=lambda x: -x[1]):
            lines.append(f"  {k:4d}  {why}")
    if strong:
        lines.append("stronger bumps:")
        for key, cid, bb, nb in strong[:40]:
            lines.append(f"  {key[0]} {key[1]} #{key[2]} {key[3]} {cid}: {bb} -> {nb}")
    if unexplained:
        lines.append("UNEXPLAINED WEAKENINGS:")
        for w in unexplained:
            lines.append(f"  {w['suite']} {w['case']} #{w['workspace']} [{w['hook']} `{w['args']}`] {w['id']}: {w['name']} ({w['kind']} {w['change']}) {w['base_verdict']} -> {w['new_verdict']}")
            lines.append(f"      base: {w['base_reason']}")
            lines.append(f"      new:  {w['new_reason']}")
    text = "\n".join(lines)
    print(text)
    if report:
        json.dump({"weakenings": weak, "stronger": [list(s[0]) + list(s[1:]) for s in strong], "unpaired": unpaired, "summary": text}, open(report, "w"), indent=1)
    sys.exit(1 if unexplained else 0)


if __name__ == "__main__":
    main()
