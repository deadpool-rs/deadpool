#!/usr/bin/env bash
# Runs the complete comparison on one machine and leaves everything needed
# for the evaluation in one directory.
#
# Usage: run-all.sh <deadpool checkout> <async-pool-benchmark checkout> <work dir> [ROUNDS] [DEADLINE_MINUTES]
#
# Requirements: git, python3, a Rust toolchain (stable), the deadpool
# checkout must contain the base commit (default 9d72577, see setup.sh).
#
# Results: <work dir>/results/ (hot.txt, ab/*.json, ab/log.jsonl,
# compare.txt, machine.txt). Copy that directory back for the evaluation.
set -euo pipefail

DEADPOOL=$1
BENCHMARK=$2
WORK=$(realpath -m "$3")
ROUNDS=${4:-3}
DEADLINE=${5:-180}
HERE=$(cd "$(dirname "$0")" && pwd)
VARIANTS=${VARIANTS:-deadpool-0.13,deadpool-next,deadpool-nextboxed,deadpool-protoboxed,deadpool-protoalign,deadpool-aot32c,deadpool-aotalign,deadpool-aotstatus,deadpool-aotalignstatus}

"$HERE/setup.sh" "$DEADPOOL" "$BENCHMARK" "$WORK"
cd "$WORK/bench"
cargo build --release

mkdir -p "$WORK/results"
{
    date
    uname -a
    nproc
    grep -m1 "model name" /proc/cpuinfo || true
    lscpu 2>/dev/null | grep -E "^(Socket|Core|Thread|NUMA|L3)" || true
    rustc --version
    uptime
} > "$WORK/results/machine.txt"

# Single-threaded timings, a few minutes
./target/release/hot | tee "$WORK/results/hot.txt"

# Multi-threaded, interleaved rounds. Waits for a quiet machine before each
# run and records how much CPU other processes used.
python3 "$HERE/abdriver.py" ./target/release/async-pool-benchmark "$WORK/results/ab" \
    "$VARIANTS" "$ROUNDS" "$DEADLINE"
python3 "$HERE/compare.py" "$WORK/results/ab" | tee "$WORK/results/compare.txt"
echo "Done. Results in $WORK/results"
