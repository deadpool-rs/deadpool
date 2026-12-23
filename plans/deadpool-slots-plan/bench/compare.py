"""Summarize interleaved A/B rounds written by abdriver.py.

Usage: compare.py DIR [MAX_FOREIGN_CORES]

Runs during which other processes used more than MAX_FOREIGN_CORES CPU cores
(default 1.5) are excluded. All variants are compared to `deadpool-next`
(or to the first variant if it wasn't part of the run).
If present `deadpool-protoboxed` is also compared to `deadpool-nextboxed`
which differ only in the `Slots` implementation, and `deadpool-aot` to
`deadpool-protoboxed` which differ only by 0004.
"""

import glob
import json
import statistics
import sys
from collections import defaultdict

d = sys.argv[1]
max_foreign = float(sys.argv[2]) if len(sys.argv) > 2 else 1.5

log = [json.loads(line) for line in open(f"{d}/log.jsonl")]
disturbed = {(e["variant"], e["round"]) for e in log if e["foreign_cores"] > max_foreign}
print("runs:")
for e in log:
    mark = "  <-- disturbed, excluded" if (e["variant"], e["round"]) in disturbed else ""
    print(f"  r{e['round']} {e['variant']:<16} wall {e['wall']:>5}s  own {e['own_cores']:>4} cores"
          f"  foreign {e['foreign_cores']:>5} cores  quiet start: {e['quiet_start']}{mark}")

samples = defaultdict(lambda: defaultdict(list))  # variant -> config -> ops
rounds = defaultdict(lambda: defaultdict(list))  # variant -> config -> per-round medians
order, variants = [], []
for path in sorted(glob.glob(f"{d}/*.r*.json")):
    name = path.split("/")[-1]
    variant, rnd = name.split(".r")[0], int(name.split(".r")[1].split(".")[0])
    if variant not in variants:
        variants.append(variant)
    if (variant, rnd) in disturbed:
        continue
    for r in json.load(open(path))["results"]:
        key = (r["config"]["pool_size"], r["config"]["workers"])
        if key not in order:
            order.append(key)
        if r["ops"]:
            samples[variant][key].extend(r["ops"])
            rounds[variant][key].append(statistics.median(r["ops"]))
        else:
            rounds[variant][key].append(float("nan"))

variants.sort(key=lambda v: [e["variant"] for e in log].index(v))
# Everything is compared to the unmodified branch if it was part of the run.
base_variant = "deadpool-next" if "deadpool-next" in variants else variants[0]
base_name = base_variant.removeprefix("deadpool-")


def med(variant, key):
    s = samples[variant][key]
    return statistics.median(s) if s else float("nan")


print("\nmedian ops/s in millions (all iterations of the undisturbed rounds), [per-round medians]")
for key in order:
    print(f"\npool_size={key[0]}, workers={key[1]}")
    base = med(base_variant, key)
    for v in variants:
        m = med(v, key)
        per_round = " ".join(f"{x / 1e6:5.2f}" for x in rounds[v][key])
        print(f"  {v:<16} {m / 1e6:6.2f}  {(m / base - 1) * 100:+6.1f}% vs {base_name}   [{per_round}]")

print(f"\nrelative to {base_variant} (median), one column per config")
print(f"  {'':<16}" + "".join(f"{f'{k[0]}/{k[1]}':>9}" for k in order))
for v in variants:
    print(f"  {v:<16}" + "".join(
        f"{(med(v, k) / med(base_variant, k) - 1) * 100:>+8.0f}%" for k in order))
if "deadpool-nextboxed" in variants and "deadpool-protoboxed" in variants:
    print("\nsingle-lock Slots vs semaphore based Slots, both with fast path and boxed ObjectInner")
    print(f"  {'':<16}" + "".join(f"{f'{k[0]}/{k[1]}':>9}" for k in order))
    print(f"  {'proto vs next':<16}" + "".join(
        f"{(med('deadpool-protoboxed', k) / med('deadpool-nextboxed', k) - 1) * 100:>+8.0f}%" for k in order))
if "deadpool-protoboxed" in variants and "deadpool-aot" in variants:
    print("\nready/stale queues (0004) vs single-lock Slots without them")
    print(f"  {'':<16}" + "".join(f"{f'{k[0]}/{k[1]}':>9}" for k in order))
    print(f"  {'aot vs proto':<16}" + "".join(
        f"{(med('deadpool-aot', k) / med('deadpool-protoboxed', k) - 1) * 100:>+8.0f}%" for k in order))
