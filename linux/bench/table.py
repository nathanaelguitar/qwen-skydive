#!/usr/bin/env python3
"""table.py [results.json] — prints the per-task markdown table + overall rates from a results file."""
import json, statistics, sys, collections
d = json.load(open(sys.argv[1] if len(sys.argv) > 1 else "results-2026-12-26.json"))
by = collections.OrderedDict()
for r in d["runs"]:
    by.setdefault(r["task"], []).append(r)
med = lambda v: ("%.1f" % statistics.median(v)) if v else "–"
print("| Task | Success | Median wall s (all runs) | Median wall s (successes) | Median steps | Median replies | Repeat skips | Stops |")
print("|---|---|---|---|---|---|---|---|")
ok_all = n_all = unver = 0
for t, rs in by.items():
    ok = sum(1 for r in rs if r["success"] is True); un = sum(1 for r in rs if r["success"] is None)
    ok_all += ok; n_all += len(rs); unver += un
    stops = ", ".join(f"{k}×{v}" for k, v in collections.Counter(r["stop"] for r in rs).items())
    print(f"| {t} | {ok}/{len(rs)}{' (+%d unverified)' % un if un else ''} | {med([r['wall_s'] for r in rs])} | {med([r['wall_s'] for r in rs if r['success']])} | "
          f"{med([r['steps'] for r in rs])} | {med([r['model_replies'] for r in rs])} | {sum(r['repeat_skips'] for r in rs)} | {stops} |")
print(f"\n**Overall: {ok_all}/{n_all} = {100*ok_all/n_all:.0f}%** verified success" + (f" ({unver} runs unverifiable)" if unver else ""))
