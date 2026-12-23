#!/usr/bin/env bash
# Builds a scratch copy of async-pool-benchmark which contains several
# variants of the deadpool crate side by side:
#
#   released    deadpool 0.13 from crates.io (already part of the benchmark)
#   next        the base commit as it is (semaphore based `Slots`)
#   fixed       next + alt-release-outside-lock.patch
#   nextfast    next + current-slots-fast-path.patch
#   nextboxed   nextfast + 0003-box-object-inner.patch
#   proto       next + 0001 (single-lock `Slots`)
#   protofast   proto + 0002 (fast path)
#   protoboxed  protofast + 0003 (boxed `ObjectInner`)
#   aot         protoboxed + 0004 (ready/stale queues, `creating`, ahead-of-time primitives)
#   aot32       aot + 0005 (u32 waiter keys)
#   aot32c      aot32 + 0006 (u32 object counters)
#   protoalign  protoboxed + 0007 (`Slots` aligned to a cache line)
#   aotalign    aot32c + 0007
#   aotstatus   aot32c + 0008 (no `users` atomic, status from `Slots`) + 0009 (fairness tests)
#   aotalignstatus  aotalign + 0008 + 0009
#   aotfast     aotstatus + 0010 (first poll of `Acquire` as fast path)
#   aotsignal   aotstatus + 0011 (per-waiter signal, lock-free pickup)
#   aotsigfast  aotstatus + 0010 + 0011
#   aotalignsigfast  aotalignstatus + 0010 + 0011
#   aotsighint  aotstatus + 0011 + 0012 (saturated hint instead of 0010)
#   aotalignsighint  aotalignstatus + 0011 + 0012
#   aotsighintc  aotsighint + 0013 (hint placed right before the lock word)
#   aotqueued   aotsighint + 0014 (hint means "tasks are queued")
#   aotdeliver  aotqueued + 0015 (grant delivered after unlocking)
#   aotspin     aotdeliver + 0016 (bounded spin with try_lock before sleeping)
#   aotpl       aotdeliver + 0017 (parking_lot::Mutex for the state, experiment)
#
# Usage: setup.sh <deadpool checkout> <async-pool-benchmark checkout> <work dir>
#
# Nothing is written outside of <work dir>. Set BASE to use another base
# commit than the one the patches were made for.
set -euo pipefail

DEADPOOL=$(realpath "$1")
BENCHMARK=$(realpath "$2")
WORK=$(realpath -m "$3")
HERE=$(cd "$(dirname "$0")" && pwd)
PATCHES=$(dirname "$HERE")
BASE=${BASE:-9d72577}

NAMES=()
variant() {
    local name=$1 dir="$WORK/variants/$1"
    shift
    rm -rf "$dir"
    mkdir -p "$dir"
    git -C "$DEADPOOL" archive "$BASE" crates/deadpool crates/deadpool-runtime | tar -x -C "$dir"
    # A repository of its own makes `git apply` independent of where
    # <work dir> is located.
    git -C "$dir" init -q
    for patch in "$@"; do
        git -C "$dir" apply "$PATCHES/$patch"
    done
    # Cargo can't lock several path packages sharing name and version. All
    # variants use the same `deadpool-runtime` for the same reason.
    local manifest="$dir/crates/deadpool/Cargo.toml"
    sed -i "0,/^version = .*/s//version = \"0.13.$((100 + ${#NAMES[@]}))\"/" "$manifest"
    sed -i "s#path = \"../deadpool-runtime\"#path = \"$WORK/variants/next/crates/deadpool-runtime\"#" "$manifest"
    NAMES+=("$name")
}

variant next
variant fixed alt-release-outside-lock.patch
variant nextfast current-slots-fast-path.patch
variant nextboxed current-slots-fast-path.patch 0003-box-object-inner.patch
variant proto 0001-single-lock-slots.patch
variant protofast 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch
variant protoboxed 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch
variant aot 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch
variant aot32 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch
variant aot32c 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch
variant protoalign 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0007-align-slots.patch
variant aotalign 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0007-align-slots.patch
variant aotstatus 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch
variant aotalignstatus 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0007-align-slots.patch 0008-status-from-slots.patch 0009-fairness-tests.patch
variant aotfast 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0010-poll-once-fast-path.patch
variant aotsignal 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch
variant aotsigfast 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0010-poll-once-fast-path.patch 0011-waiter-signal.patch
variant aotalignsigfast 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0007-align-slots.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0010-poll-once-fast-path.patch 0011-waiter-signal.patch
variant aotsighint 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch
variant aotalignsighint 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0007-align-slots-after-0012.patch
variant aotsighintc 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0013-hint-next-to-lock.patch
variant aotqueued 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0014-queued-hint.patch
variant aotdeliver 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0014-queued-hint.patch 0015-deliver-after-unlock.patch
variant aotspin 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0014-queued-hint.patch 0015-deliver-after-unlock.patch 0016-spin-before-sleeping.patch
variant aotpl 0001-single-lock-slots.patch 0002-try-acquire-fast-path.patch 0003-box-object-inner.patch 0004-ready-stale-queues.patch 0005-u32-waiter-keys.patch 0006-u32-counters.patch 0008-status-from-slots.patch 0009-fairness-tests.patch 0011-waiter-signal.patch 0012-saturated-hint.patch 0014-queued-hint.patch 0015-deliver-after-unlock.patch 0017-parking-lot-mutex.patch

rm -rf "$WORK/bench"
mkdir -p "$WORK/bench/src/bin"
cp "$BENCHMARK/Cargo.toml" "$BENCHMARK/Cargo.lock" "$WORK/bench/"
cp "$BENCHMARK"/src/*.rs "$WORK/bench/src/"
cp "$HERE/hot.rs" "$WORK/bench/src/bin/hot.rs"

python3 - "$WORK" "${NAMES[@]}" <<'PYTHON'
import re
import sys

work, names = sys.argv[1], sys.argv[2:]
bench = f"{work}/bench"


def replace(text, old, new):
    assert text.count(old) == 1, f"expected exactly one occurrence of {old!r}"
    return text.replace(old, new)


manifest = open(f"{bench}/Cargo.toml").read()
# The `deadpool_next` feature is replaced by unconditional dependencies.
manifest, count = re.subn(r"\[features\].*?\n\n", "", manifest, flags=re.S)
assert count == 1, "expected a [features] section"
(line,) = [l for l in manifest.splitlines() if l.startswith("deadpool_next = {")]
manifest = replace(manifest, line, "\n".join(
    f'deadpool_{name} = {{ package = "deadpool", path = "{work}/variants/{name}/crates/deadpool", '
    "features = ['managed'] }" for name in names))
open(f"{bench}/Cargo.toml", "w").write(manifest)

module = open(f"{bench}/src/deadpool_next.rs").read()
for name in names:
    open(f"{bench}/src/deadpool_{name}.rs", "w").write(module.replace("deadpool_next", f"deadpool_{name}"))

main = open(f"{bench}/src/main.rs").read()
main = replace(main, '#[cfg(feature = "deadpool_next")]\nmod deadpool_next;\n',
               "".join(f"mod deadpool_{name};\n" for name in names))
main = replace(main, '        #[cfg(feature = "deadpool_next")]\n'
               '        implementation!("deadpool", "next", deadpool_next),\n',
               "".join(f'        implementation!("deadpool", "{name}", deadpool_{name}),\n' for name in names))
# Configs can be selected for profiling, e.g. APB_CONFIGS=32/128,16/128.
main = replace(main, "        for config in CONFIGS {", """        let selected = std::env::var("APB_CONFIGS").ok();
        for config in CONFIGS.iter().filter(|c| {
            selected.as_deref().is_none_or(|s| {
                s.split(',').any(|s| s == format!("{}/{}", c.pool_size, c.workers))
            })
        }) {""")
# The number of iterations per config can be lowered for A/B runs.
main = replace(main, "for _ in 0..ITERATIONS {", """let iterations = std::env::var("APB_ITERATIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(ITERATIONS);
        for _ in 0..iterations {""")
open(f"{bench}/src/main.rs", "w").write(main)
PYTHON

cat <<MSG
Variants: ${NAMES[*]} (in $WORK/variants)
Build:    cd $WORK/bench && cargo build --release
Run:      ./target/release/hot
          ./target/release/async-pool-benchmark benchmark deadpool-protoboxed
          python3 $HERE/abdriver.py ./target/release/async-pool-benchmark $WORK/ab \\
              deadpool-0.13,deadpool-next,deadpool-fixed,deadpool-nextboxed,deadpool-protoboxed 3 60
          python3 $HERE/compare.py $WORK/ab
MSG
