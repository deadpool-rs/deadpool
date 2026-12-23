"""Interleaved A/B runs of benchmark variants on a shared machine.

Usage: abdriver.py BINARY OUT_DIR VARIANT[,VARIANT...] ROUNDS DEADLINE_MINUTES

Runs every variant once per round and rotates the order between rounds so
that no variant always runs first. Before each run it waits for the
machine to be quiet. For each run it records how many CPU cores were used
by other processes while it ran (`foreign_cores` in OUT_DIR/log.jsonl).
compare.py ignores runs which were disturbed.

Environment:
  QUIET_WAIT      seconds to wait for a quiet machine before a run (default 600)
  QUIET_CORES     the machine counts as quiet below this many busy cores (default 1.5)
  APB_ITERATIONS  passed on to the benchmark: iterations per config (default 15)
"""
import json
import os
import resource
import shutil
import subprocess
import sys
import time

BIN = os.path.abspath(sys.argv[1])
OUT = os.path.abspath(sys.argv[2])
VARIANTS = sys.argv[3].split(",")
ROUNDS = int(sys.argv[4])
DEADLINE = time.time() + float(sys.argv[5]) * 60
QUIET_WAIT = float(os.environ.get("QUIET_WAIT", 600))
QUIET_CORES = float(os.environ.get("QUIET_CORES", 1.5))
TCK = os.sysconf("SC_CLK_TCK")


def busy_seconds():
    """CPU time used by all processes since boot"""
    v = list(map(int, open("/proc/stat").readline().split()[1:]))
    return (sum(v) - v[3] - v[4]) / TCK


def busy_cores(dt=5):
    b0 = busy_seconds()
    time.sleep(dt)
    return (busy_seconds() - b0) / dt


def wait_quiet():
    end = min(DEADLINE, time.time() + QUIET_WAIT)
    streak = 0
    while time.time() < end:
        streak = streak + 1 if busy_cores() < QUIET_CORES else 0
        if streak >= 2:
            return True
    return False


def run(variant, rnd):
    quiet = wait_quiet()
    child0 = resource.getrusage(resource.RUSAGE_CHILDREN)
    b0, t0 = busy_seconds(), time.time()
    subprocess.run([BIN, "benchmark", variant], cwd=OUT, stdout=subprocess.DEVNULL, check=True)
    wall = time.time() - t0
    child1 = resource.getrusage(resource.RUSAGE_CHILDREN)
    own = (child1.ru_utime + child1.ru_stime) - (child0.ru_utime + child0.ru_stime)
    foreign = (busy_seconds() - b0 - own) / wall
    shutil.move(f"{OUT}/results/{variant}.json", f"{OUT}/{variant}.r{rnd}.json")
    entry = dict(variant=variant, round=rnd, quiet_start=quiet, wall=round(wall, 1),
                 own_cores=round(own / wall, 1), foreign_cores=round(foreign, 2))
    with open(f"{OUT}/log.jsonl", "a") as fh:
        fh.write(json.dumps(entry) + "\n")
    print(json.dumps(entry), flush=True)


os.makedirs(OUT, exist_ok=True)
for rnd in range(ROUNDS):
    shift = rnd % len(VARIANTS)
    for variant in VARIANTS[shift:] + VARIANTS[:shift]:
        if time.time() > DEADLINE:
            print("deadline reached", flush=True)
            sys.exit(2)
        run(variant, rnd)
print("done", flush=True)
