#!/usr/bin/env python3
"""bitx impact's verdicts against tsc, from scripts/impact-precision.sh's results.

    scripts/impact-precision-compare.py <work> <label> [<label> ...]

For rxjs's consumers (repositories and packages), each use bitx says "breaks" is a true positive when tsc reports an
error on that file and line with rxjs 7.8.2 and not with 7.8.1, else a false positive; each such new error bitx
didn't say "breaks" (nor "review") on is a false negative. For TanStack, each API change bitx says is breaking is
checked against the errors the release adds in its wrappers (none: a false positive).
"""
import json
import os
import re
import sys

ERR = re.compile(r"^(.+?)\((\d+),\d+\): error (TS\d+): (.*)$")


def errors(path):
    out = set()
    if not os.path.exists(path):
        return None
    for line in open(path, encoding="utf-8", errors="replace"):
        m = ERR.match(line.strip())
        if m:
            out.add((m.group(1).replace("\\", "/"), int(m.group(2)), m.group(3)))
    return out


def new_errors(truth, name, new, old):
    a, b = errors(os.path.join(truth, f"{name}-{new}.txt")), errors(os.path.join(truth, f"{name}-{old}.txt"))
    if a is None or b is None:
        return None
    gone = {(f, l) for f, l, _ in b}
    return {(f, l) for f, l, _ in a if (f, l) not in gone}


def load(path):
    try:
        return json.load(open(path))
    except (OSError, ValueError):
        return None


def rxjs_rows(work, label, truth):
    names = sorted(f[5:-5] for f in os.listdir(os.path.join(work, "results", label)) if f.startswith("rxjs-") and f.endswith(".json"))
    rows = []
    for name in names:
        v = load(os.path.join(work, "results", label, f"rxjs-{name}.json"))
        real = new_errors(truth, name, "7.8.2", "7.8.1")
        if v is None:
            rows.append((name, "no result", 0, 0, 0, 0, ""))
            continue
        c = (v.get("consumers") or [{}])[0]
        uses = c.get("uses") or []
        breaks = {(u["file"], u["line"]) for u in uses if u.get("verdict") == "breaks"}
        typed = {(u["file"], u["line"]) for u in uses if u.get("verdict") == "breaks" and u.get("confidence") == "type-checked"}
        flagged = {(u["file"], u["line"]) for u in uses if u.get("verdict") in ("breaks", "review", "re-exports")}
        reviews = len({(u["file"], u["line"]) for u in uses if u.get("verdict") == "review"})
        ts = c.get("typescript") or {}
        note = "TypeScript ran" if ts.get("ran") else f"TypeScript didn't run: {(ts.get('skipped') or c.get('error') or '?')[:60]}"
        if real is None:
            rows.append((name, c.get("verdict") or verdict(uses), len(breaks), "?", "?", reviews, note + " · no tsc truth"))
            continue
        # (a package's uses are paths inside it; its truth too)
        tp = len(breaks & real)
        fp = len(breaks - real)
        fn = len(real - flagged)
        rows.append((name, verdict(uses), tp, fp, fn, reviews, f"{note} · {len(real)} new tsc errors · {len(typed)} type-checked breaks"))
    return rows


def verdict(uses):
    vs = {u.get("verdict") for u in uses}
    return "breaks" if "breaks" in vs else "review" if vs & {"review", "re-exports"} else "safe"


def query_rows(work, label, truth):
    rows = []
    for version, base in (("5.108.1", "5.108.0"), ("5.108.6", "5.108.5")):
        v = load(os.path.join(work, "results", label, f"query-{version}.json"))
        real = new_errors(truth, f"query", version, base)
        if v is None:
            rows.append((f"query {version}", "no result", 0, 0, 0, 0, ""))
            continue
        changes = [c for l in (v.get("apiChanges") or {}).values() for c in l]
        breaking = [c for c in changes if c.get("verdict") == "breaking"]
        reviews = sum(1 for c in changes if c.get("verdict") == "review")
        n_real = "?" if real is None else len(real)
        # (no error the release adds in its wrappers: every "breaking" is unconfirmed)
        tp = 0 if real is not None and not real else "?"
        fp = len(breaking) if real is not None and not real else "?"
        rows.append((f"query {version}", "breaking" if breaking else "review" if reviews else "safe", tp, fp, 0 if real is not None and not real else "?", reviews, f"{len(changes)} API changes · {n_real} new tsc errors in the wrappers"))
    return rows


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        sys.exit(2)
    work, labels = sys.argv[1], sys.argv[2:]
    truth = os.path.join(work, "results", "truth")
    for label in labels:
        rows = rxjs_rows(work, label, truth) + query_rows(work, label, truth)
        print(f"\n## {label}\n")
        print("| case | verdict | breaks confirmed by tsc (TP) | breaks tsc doesn't report (FP) | tsc errors missed (FN) | reviews | notes |")
        print("|---|---|---|---|---|---|---|")
        for r in rows:
            print("| " + " | ".join(str(x) for x in r) + " |")
        tot = lambda i: sum(r[i] for r in rows if isinstance(r[i], int))
        print(f"| **total** | | **{tot(2)}** | **{tot(3)}** | **{tot(4)}** | {tot(5)} | |")


if __name__ == "__main__":
    main()
