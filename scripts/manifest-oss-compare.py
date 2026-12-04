#!/usr/bin/env python3
"""Two manifest-oss runs side by side (scripts/manifest-oss.sh): each repo's steps, and per package whether its build
script built - against the repo's own baseline. A regression is a step or package that passed with the first label
and fails with the second.

    scripts/manifest-oss-compare.py main branch [WORK]
"""
import os
import sys

a, b = sys.argv[1], sys.argv[2]
work = sys.argv[3] if len(sys.argv) > 3 else "/tmp/manifest-oss"
res = os.path.join(work, "results")


def rows(label):
    out = {}
    path = os.path.join(res, f"{label}.tsv")
    for line in open(path, encoding="utf-8") if os.path.exists(path) else []:
        repo, step, status, detail = (line.rstrip("\n").split("\t") + ["", "", "", ""])[:4]
        out[(repo, step)] = (status, detail)
    return out


def packages(label, repo):
    path = os.path.join(res, f"{label}.{repo}.packages" if label != "baseline" else f"baseline.{repo}.packages")
    out = {}
    for line in open(path, encoding="utf-8") if os.path.exists(path) else []:
        status, _, rel = line.strip().partition(" ")
        out[rel] = status
    return out


ra, rb = rows(a), rows(b)
repos = sorted({r for r, _ in list(ra) + list(rb)})
steps = ["init", "install", "deps-fix-dry", "deps-fix", "reinstall", "build", "tag"]
regressions = []
print(f"{'repo':<12} {'step':<14} {a:<36} {b:<36}")
for repo in repos:
    base = ra.get((repo, "baseline-build")) or rb.get((repo, "baseline-build"))
    if base:
        print(f"{repo:<12} {'baseline':<14} {base[0] + ' ' + base[1]}")
    for step in steps:
        sa, sb = ra.get((repo, step), ("-", "")), rb.get((repo, step), ("-", ""))
        mark = ""
        if sa[0] == "ok" and sb[0] == "fail":
            mark = "  << regression"
            regressions.append(f"{repo} {step}")
        elif sa[0] == "fail" and sb[0] == "ok":
            mark = "  fixed"
        print(f"{'':<12} {step:<14} {(sa[0] + ' ' + sa[1])[:36]:<36} {(sb[0] + ' ' + sb[1])[:36]:<36}{mark}")
    pb, pa, pbase = packages(b, repo), packages(a, repo), packages("baseline", repo)
    if pb or pbase:
        both = [p for p in pbase if pbase[p] == "ok"]
        built = [p for p in both if pb.get(p) == "ok"]
        print(f"{'':<12} {'packages':<14} baseline builds {len(both)}; {b} builds {len(built)} of those")
        for p in both:
            if pb.get(p) == "fail":
                print(f"{'':<12} {'':<14}   {b} fails where the repo builds: {p}")
        for p, s in pa.items():
            if s == "ok" and pb.get(p) == "fail":
                regressions.append(f"{repo} package {p}")
print()
print("regressions:", ", ".join(regressions) if regressions else "none")
sys.exit(1 if regressions else 0)
