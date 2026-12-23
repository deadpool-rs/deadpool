# Plan: a single-lock `Slots` for `deadpool` (findings, prototype, next steps)

**Written:** 2026-11-25, as a handoff. Everything needed to continue is in this file and in `plans/deadpool-slots-plan/`.
**Repo:** https://github.com/deadpool-rs/deadpool, branch `managed-slots`, base commit `9d72577` ("Extract slot and permit handling of managed pool into `Slots`").
**Crate:** `crates/deadpool` (0.13.1, edition 2024, MSRV 1.85).
**Benchmark repo:** `../async-pool-benchmark` (sibling checkout, commit `c934451` or later).

**Question that was investigated:** is the semaphore based `Slots` of commit `9d72577` the best synchronization primitive for the managed pool, given the goal of supporting ahead-of-time object creation and recycling (#167 and related: #245, #299, #359, #462, #336, #445) while keeping the pool light, fast and flexible?

**Status:** analysis finished, a replacement is prototyped and tested, single-threaded measurements are done. **Update 2026-11-25 14:52:** the multi-threaded comparison (step 1) was run on a quiet machine, see section 3.8. Next is step 2, the maintainer's decision. **Update 2026-11-25 21:45:** on a 4-CCD server (section 3.11) the single lock lost 15 to 25 % in the oversubscribed configs; `0011` + `0012` (section 3.12) turn that into +11 % over the semaphore version. Current best stack: `0001`–`0006`, `0008`, `0009`, `0011`, `0012`. **Update 2026-11-26 02:10:** full run with the realistic benchmark (section 3.14): all deadpool variants are equal under realistic load; recommendation is the stack up to `0014`, `0015` deferred. Report: `plans/deadpool-slots-report.html`.

---

## 1. Summary

1. **No, the semaphore based `Slots` is not the best primitive.** It is correct, but it keeps one logical state in two places (a `Mutex` and a tokio `Semaphore`). That costs speed under contention and forces a choice between waking a waiter while holding the lock (slow) and adding the permit after unlocking (reopens a narrow race of the #504 kind). It also cannot express the wait conditions which #462 and ahead-of-time creation need.
2. **A better primitive exists and is prototyped:** one `Mutex` which holds the idle objects, the slot counter and a FIFO queue of waiting tasks. A returned object is handed directly to the first waiter. No semaphore, no `owed` counter, no `unsafe`, no new dependency. It keeps the `Permit` API of the current `Slots`, passes all existing tests and is `0001-single-lock-slots.patch`.
3. **For raw speed the primitive is the smallest lever.** It is roughly 10 to 15 % of an uncontended `get()` + drop cycle. The largest lever found is unrelated to synchronization: `ObjectInner` is moved by value about ten times per cycle. Boxing it once at creation (`0003-box-object-inner.patch`, about 15 changed lines, no API change) makes the cycle independent of the object size: 73 ns → 60 ns for `()` and 144 ns → 61 ns for a 128 byte object.
4. **Do not apply `0001` without `0003`.** Without boxing the new `Slots` makes the uncontended path *slower* (about +14 ns alone, +7 ns with the fast path) because the object now leaves `acquire` by value. With boxing it is the fastest variant in every single-threaded measurement.
5. **Measured single-threaded (ns per `get()` + drop, smaller is better):** branch as it is: 90. Branch + fast path + boxing: 60. Prototype + fast path + boxing: 58, and 122 instead of 148 on the path where every `get()` has to wait.
6. **Measured multi-threaded (section 3.8):** with fast path and boxing on both sides, the single-lock `Slots` is faster than the semaphore based one in 1/1 (+15 %), 32/32 (+8 %) and 2/8 (+75 %, 4.40M vs 2.52M ops/s). It is equal in 32/128 and 8/32 and slower in 16/128 (−15 %, consistent). The stop-gap `alt-release-outside-lock.patch` restores 32/32 and 32/128 to within 3 % of 0.13, gets 2/8 back to −19 %, but gives up the 16/128 gain of the branch.

---

## 2. Files

All paths are relative to the repository root.

| File | What it is |
|---|---|
| `plans/deadpool-slots-plan/0001-single-lock-slots.patch` | The new `Slots` (`slots.rs` rewritten, small glue change in `pool.rs`). Applies to `9d72577`. |
| `plans/deadpool-slots-plan/0002-try-acquire-fast-path.patch` | `try_acquire` fast path in `Pool::timeout_get`. Applies on top of `0001`. Same idea as step 1 of `plans/deadpool-perf-plan.md`. |
| `plans/deadpool-slots-plan/0003-box-object-inner.patch` | Stores `ObjectInner` in a `Box`. Independent: applies to `9d72577`, on top of `0001`, on top of `0001` + `0002` and on top of `current-slots-fast-path.patch`. |
| `plans/deadpool-slots-plan/current-slots-fast-path.patch` | The same fast path for the semaphore based `Slots`. Applies to `9d72577`. Use it instead of `0001` + `0002` if the new `Slots` is rejected. |
| `plans/deadpool-slots-plan/alt-release-outside-lock.patch` | Stop-gap for the semaphore based `Slots`: adds the permit after unlocking. Fast, but see the race in 3.1. Applies to `9d72577`. |
| `plans/deadpool-slots-plan/0004-ready-stale-queues.patch` | Structure for ahead-of-time work (section 3.9): `stale` and lazily allocated `ready` idle queues, `creating` counter, internal `try_reserve`, `try_take_stale`, `Permit::put_ready`; `get()` skips recycling ready objects. Applies on top of `0001` + `0002` + `0003`. |
| `plans/deadpool-slots-plan/0005-u32-waiter-keys.patch` | `u32` indices in the waiter list. On top of `0004`. |
| `plans/deadpool-slots-plan/0006-u32-counters.patch` | `u32` object and slot counters (`max_size` above `u32::MAX` is clamped internally). On top of `0005`. |
| `plans/deadpool-slots-plan/0007-align-slots.patch` | `#[repr(align(64))]` on `Slots`: it gets cache lines of its own. On top of `0006`, also applies to `0001` + `0002` + `0003`. |
| `plans/deadpool-slots-plan/0008-status-from-slots.patch` | Drops the `users` atomic of `PoolInner` (two contended atomic operations per `get()` cycle) and the then unused `DropGuard`. `Pool::status()` computes `available` and `waiting` with the same formulas from one locked snapshot (users = held slots + queued waiters). On top of `0007`. |
| `plans/deadpool-slots-plan/0009-fairness-tests.patch` | Fairness checks in the model test and `tests/managed_fairness.rs` (section 3.10). On top of `0008`. |
| `plans/deadpool-slots-plan/0010-poll-once-fast-path.patch` | `Pool::timeout_get` polls the `Acquire` future once instead of calling `try_acquire` first: a `get()` which has to wait locks the shared state once instead of twice before it is queued. `try_acquire` stays for non-blocking gets, which must not enqueue. Only `pool.rs`. On top of `0009`. |
| `plans/deadpool-slots-plan/0011-waiter-signal.patch` | Every waiter gets a small `Arc<Signal>` (mutex + outcome) shared with its `Acquire`. The releaser stores the grant there and frees the queue node; the woken waiter picks it up without locking the shared state. Signals are reused through the free nodes, so steady state doesn't allocate. No `unsafe`. Only `slots.rs`. On top of `0009`, independent of `0010`. |
| `plans/deadpool-slots-plan/0012-saturated-hint.patch` | Replaces `0010`: `Slots` mirrors `held >= max_size` in an `AtomicBool` (updated by a lock guard on unlock, only on change). `Pool::timeout_get` skips `try_acquire` when it's set, so a `get()` which will wait locks once to enqueue, while the uncontended path keeps its cost. On top of `0011` (not `0010`). |
| `plans/deadpool-slots-plan/0007-align-slots-after-0012.patch` | `0007` rebased onto `0012` (same change, different context). |
| `plans/deadpool-slots-plan/0013-hint-next-to-lock.patch` | `#[repr(C)]` on `Slots` with the `saturated` hint placed right before the mutex, so both share a cache line. On top of `0012`. |
| `plans/deadpool-slots-plan/0014-queued-hint.patch` | The hint of `0012` now means "tasks are queued" (method `has_waiters`). It only changes when the queue becomes empty or non-empty; "all slots held" flipped twice per `get()` in a small pool. On top of `0012`. |
| `plans/deadpool-slots-plan/0015-deliver-after-unlock.patch` | The releaser takes the waiter out of the queue under the lock but writes the grant into the waiter's signal after unlocking (`Grant::deliver`), so the cache miss on the signal is no longer inside the critical section. A waiter which gives up in between marks its signal `Abandoned` and the releaser passes the slot on. Two unit tests for that race. On top of `0014`. |
| `plans/deadpool-slots-plan/0016-spin-before-sleeping.patch` | `Slots::lock` tries `try_lock` and, if that fails, up to five more times with a pause of 1, 2, 4, 8, 16 spin loop hints before `Mutex::lock` puts the thread to sleep (section 3.13). On top of `0015`. |
| `plans/deadpool-slots-plan/0017-parking-lot-mutex.patch` | Experiment: `parking_lot::Mutex` for the state. Rejected (section 3.13). On top of `0015`. |
| `plans/deadpool-slots-plan/0018-loom-tests.patch` | loom concurrency tests for `Slots` (section 3.15): a `cfg(all(test, deadpool_loom))` switch to loom's `Mutex`/`Arc`/`AtomicBool` in `slots.rs`, 7 models, loom as a dev-dependency behind that cfg. Applies on top of `0014` and on top of `0015`. |
| `plans/deadpool-slots-plan/bench/setup.sh` | Builds all variants from the patches and wires them into a scratch copy of the benchmark. |
| `plans/deadpool-slots-plan/bench/hot.rs` | Single-threaded timing harness (copied into the scratch benchmark by `setup.sh`). |
| `plans/deadpool-slots-plan/bench/abdriver.py`, `compare.py` | Interleaved multi-threaded A/B runs and their summary. |
| `plans/deadpool-slots-plan/bench/bare_primitive_bench.rs` | Test snippet which times `Slots` without the pool around it. |

Every patch stage was verified with `cargo fmt --check`, `cargo clippy --all-targets` (0 warnings), `cargo test --features rt_tokio_1,rt_async-std_1,rt_smol_2,serde` and `cargo +1.85 check --all-features`:

| State | Tests |
|---|---|
| `9d72577` | 68 passed |
| + `alt-release-outside-lock` | 68 passed |
| + `current-slots-fast-path` (+ `0003`) | 68 passed |
| + `0001` | 77 passed |
| + `0001` + `0002` | 77 passed |
| + `0001` + `0002` + `0003` | 77 passed |
| + `0004` | 87 passed |
| + `0004` + `0005` | 87 passed |
| + `0004` + `0005` + `0006` | 87 passed |
| + `0007` | 87 passed |
| + `0008` | 85 passed (the 2 tests of the removed `DropGuard` are gone) |
| + `0009` | 88 passed |
| + `0011` | 88 passed |
| + `0010` | 88 passed |
| + `0010` + `0011` | 88 passed |
| + `0011` + `0012` | 88 passed |
| + `0011` + `0012` + `0013` | 88 passed |
| + `0011` + `0012` + `0014` | 88 passed |
| + `0015` | 90 passed |
| + `0016` | 90 passed |
| + `0015` + `0017` | 90 passed |
| + `0014` + `0018` | 88 passed; loom: 7 passed |
| + `0015` + `0018` | 90 passed; loom: 7 passed (also with `LOOM_MAX_PREEMPTIONS=8`) |

`cargo +1.85 check --all-features --all-targets` fails independently of these patches: the `criterion` dev dependency needs rustc 1.86. The library check without `--all-targets` passes.

The patches were made with `git diff`. Apply them with `git apply`. They contain no commit metadata.

---

## 3. Findings

### 3.1 The `Slots` commit changed the performance under contention

Benchmark: `async-pool-benchmark`, 3 interleaved rounds of 15 iterations, released 0.13.1 against `9d72577`, median operations per second. The machine was quiet during this run.

| pool size / workers | 0.13.1 | `9d72577` | Difference | Reliability |
|---|---|---|---|---|
| 1 / 1 | 10.19 M | 9.77 M | −4 % | consistent, but a separately compiled build differed by up to 15 % here |
| 8 / 8 | 3.39 M | 2.42 M | −29 % | inconclusive, rounds differ by 15 to 41 % |
| 32 / 32 | 1.49 M | 1.32 M | **−11 %** | consistent |
| 2 / 8 | 4.55 M | 2.58 M | **−43 %** | consistent |
| 8 / 32 | 1.70 M | 1.60 M | −6 % | inconclusive, rounds differ by 28 to 39 % |
| 32 / 128 | 1.47 M | 1.32 M | **−10 %** | consistent |
| 16 / 128 | 0.45 M | 0.85 M | +90 % | unreliable: this config flips between about 0.45 M and 1.35 M for *both* versions in other runs |

**Likely cause:** in 0.13.1 `return_object` pushes the object, unlocks the mutex and then calls `semaphore.add_permits(1)`. In `9d72577` `Slots::release` calls `return_permit(&mut state)`, so `add_permits` runs while the mutex is held. `add_permits` wakes the next waiter, whose first action is `Permit::pop`, which needs that same mutex.

**Evidence:** with `alt-release-outside-lock.patch` the two consistent regressions disappeared (32/32: +0.2 %, 32/128: −1.3 % against 0.13.1). That second run was on a noisier machine, so 2/8 (−11 % with rounds differing by 34 to 39 %) is not settled.

**The catch of the stop-gap:** between the unlock and `add_permits` a concurrent `resize` sees neither an available permit nor a held slot. Example: `max_size = 1`, the only object is being returned, `resize(0)` runs in the gap. `forget_permits(1)` forgets nothing, `owed` becomes 1, then the permit is added anyway. One more `get()` succeeds on a pool of size 0 before the books balance again. This is the symptom of #504, limited to a window of a few nanoseconds. With mutex + semaphore one has to pick: wake under the lock (slow) or accept this window.

### 3.2 Structural limits of mutex + semaphore

By reading the code (tokio's `batch_semaphore`), not by measuring:

| | semaphore based `Slots` | single-lock `Slots` |
|---|---|---|
| Atomic read-modify-write operations per uncontended cycle | 8 (CAS for the permit, lock + unlock for `pop`, lock + unlock for the push, lock + add + unlock inside `add_permits`) | 4 (lock + unlock twice) |
| Lock acquisitions per cycle when the task has to wait | 5 on two mutexes (semaphore: enqueue, re-poll, `add_permits`; state: pop, push) | 3 on one mutex (enqueue, pick up, release) |
| Shrinking the pool | permits which can't be removed are tracked as `owed` | `max_size` is lowered, nothing else |
| Wake-up of the next waiter | under the state lock, or racy (3.1) | after the lock is released, no race |

The semaphore's wait queue only knows one condition: "a permit is available". #462 (take a returned object while creating) and an active mode in which a worker creates objects for waiting tasks need other conditions. Each would need one more primitive next to the mutex, with its own race window.

### 3.3 The single-lock `Slots` (`0001`)

State, all in one `Mutex`:

```rust
struct State<T> {
    idle: VecDeque<T>,   // idle objects
    size: usize,         // objects of the pool: idle + held by acquired and leased slots
    max_size: usize,
    held: usize,         // acquired + leased slots, may exceed max_size after shrinking
    closed: bool,
    waiters: Waiters<T>, // FIFO queue of waiting tasks
}
```

Rules:

- A slot can be acquired while `held < max_size` and nobody is queued. Otherwise the task queues. Invariant: **tasks only wait while `held >= max_size`.**
- `release(obj)`: if `held > max_size` the pool was shrunk, the slot ceases to exist and the object is returned to the caller for disposal (this replaces `owed`). Else, if a task is queued, the slot **and the object** go to the first one (`held` unchanged). Else the object becomes idle.
- A slot handed back without an object (`remove`, dropped `Permit`) goes to the first waiter as an empty slot.
- `resize` up grants empty slots to waiters. `resize` down evicts idle objects exactly as before. `close` fails all waiters.
- A waiter which is cancelled after a slot was granted to it passes the slot (and object) on.
- Wakers are always woken after the lock is released.

`Waiters<T>` is a doubly linked list stored in a `Vec` (indices instead of pointers, a free list for reuse). Enqueue, dequeue and removing an arbitrary waiter are O(1). This is why no `unsafe` and no pinning is needed.

Differences to the API of the current `Slots`:

- `try_acquire(queue_mode)` and `acquire(queue_mode)` return `(Permit, Option<T>)`. The idle object is taken in the same critical section as the slot. `Permit::pop(queue_mode)` is only needed after `vacate()`.
- Own error types `TryAcquireError { Closed, NoPermits }` and `Closed` instead of tokio's.
- `Permit::{pop, occupy, vacate, lease}`, dropping a `Permit`, `release`, `remove`, `resize`, `retain`, `close`, `is_closed` and `status` have the same signatures and the same semantics.

Differences in behaviour:

- An object which was handed to a waiter is in transit until that task runs. `retain` doesn't see it and `resize` can't evict it (it is disposed of when handed back if the pool is too small by then). With the semaphore it would sit in the idle queue during that time.
- If the pair `(Permit, Some(obj))` is dropped unused the object counts as discarded. `Pool::timeout_get` has no await point between receiving and using it.
- Waiting no longer consumes tokio's coop budget.
- `is_closed()` takes the lock (it was an atomic load).
- Fairness is unchanged: FIFO, and `try_acquire` fails while tasks are queued.
- The managed pool no longer uses `tokio::sync`. The `unmanaged` pool still does, so `Cargo.toml` is unchanged.

### 3.4 Validation of the prototype

- The 17 existing unit tests of `slots.rs` were kept. Changes are mechanical: `try_acquire()` became `try_acquire(FIFO)` and returns the object, the helpers `available()` and `owed()` are computed from `held` and `max_size`.
- The randomized `model` test additionally starts, polls and cancels `Acquire` futures in random order. It checks the old invariants plus "`held` equals the slots handed out" and "nobody waits while a slot is available".
- 9 new tests: `vacate_and_pop`, `release_hands_object_to_first_waiter`, `remove_grants_empty_slot_to_waiter`, `cancel_while_waiting`, `cancel_after_grant`, `cancel_after_grant_of_empty_slot`, `grow_wakes_waiters`, `wakes_the_right_task`, `stress` (64 tasks, 8 threads, 3 objects, cancellations; checks that no object is lost, duplicated or used twice). `stress` passed 40 runs in release mode.
- All integration tests in `crates/deadpool/tests` pass unchanged.

It is still a prototype. See the checklist in step 3.

### 3.5 Single-threaded measurements

Tool: `bench/hot.rs`, tokio current-thread runtime, best of 60 repeats of 400 000 cycles, range over 2 to 3 passes. The machine was busy while these were taken. The ordering was the same in every pass, absolute values are good to about ±5 %.

ns per `get()` + drop:

| Variant | uncontended, `()` | uncontended, 128 byte object | every `get()` waits (4 tasks, 2 objects) |
|---|---|---|---|
| released 0.13.1 | 91 – 97 | 179 – 180 | 161 – 183 |
| `9d72577` | 89 – 98 | 166 – 169 | 167 – 180 |
| `9d72577` + fast path | 72 – 75 (two passes at 84 – 86) | 139 – 161 | 156 – 169 |
| `9d72577` + fast path + boxing | 60 – 61 | 60 – 62 | 147 – 156 |
| `0001` | 104 – 107 | 237 – 239 | 174 – 191 |
| `0001` + `0002` | 79 – 83 | 160 – 177 | 151 – 198 |
| `0001` + `0002` + `0003` | **57 – 59** | **57 – 58** | **121 – 126** |

`Slots` alone, without the pool (`bench/bare_primitive_bench.rs`, ns per acquire + release, best of 40):

| Object size | semaphore based | single-lock |
|---|---|---|
| 0 bytes | 12.7 – 13.8 | 6.5 – 6.6 |
| 8 bytes | 13.0 – 13.5 | 6.7 – 7.1 |
| 48 bytes | 13.4 – 14.6 | 9.6 |
| 128 bytes | 16.6 – 18.3 | 13.3 – 13.5 |

### 3.6 Lessons

1. **Moving the object is more expensive than the atomics.** A first version of the prototype carried the object inside the `Permit`. Alone it took 30.6 ns instead of 9.6 ns for a 48 byte object and 47.5 ns for 128 bytes, slower than the semaphore based version despite half the atomic operations. Every extra hop of a value through `Option`, `Result` or an `async` block costs several nanoseconds. Keep this in mind for every change of this API.
2. **The same effect dominates the pool itself.** `ObjectInner` (48 bytes + the object) is moved roughly ten times per cycle (`pop` → `try_recycle` → `UnreadyObject` → `ready()` → `Object` → `into()` → caller → `return_object` → `release`). A 128 byte object doubles the cycle time. Boxing removes this. Real objects (database clients) are in that size range.
3. **Why `0001` needs `0003`:** returning the object from `acquire` adds one or two such hops. They cost more than the saved atomics until the object is a pointer.
4. **Unverified cost of boxing:** one more pointer hop on every `Deref` of `Object`. The benchmarks never dereference the object. Expect about 1 ns per access. One allocation per created object.
5. #336 worried about the indirection of putting objects behind a pointer. For the get/return cycle the indirection is a net gain.

### 3.7 Not measured

- Real workloads. Every number here is pool overhead with a manager that does nothing. A database round trip is at least three orders of magnitude slower than any difference in this document.

### 3.8 Multi-threaded comparison (step 1, run 2026-11-25)

3 interleaved rounds × 15 iterations, all 15 runs clean (other processes used at most 0.53 cores, nothing excluded). Raw data, run log and the full `compare.py` output are in `deadpool-slots-plan/results-2026-11-25/`. Median ops/s in millions, per-round medians in `compare.txt`.

| pool/workers | 0.13 | next (`9d72577`) | fixed (+alt) | nextboxed | protoboxed | proto vs nextboxed |
|---|---|---|---|---|---|---|
| 1/1 | 10.08 | 8.59 | 8.67 | 18.83 | 21.67 | +15 % |
| 8/8 | 2.94 | 2.49 | 2.46 | 3.00 | 3.51 | +17 % (inconclusive, rounds 3.34–4.08) |
| 32/32 | 1.48 | 1.32 | 1.45 | 1.54 | 1.66 | +8 % |
| 2/8 | 4.61 | 2.49 | 3.74 | 2.52 | 4.40 | +75 % |
| 8/32 | 1.61 | 1.64 | 1.48 | 1.40 | 1.40 | 0 % (inconclusive for all variants) |
| 32/128 | 1.47 | 1.32 | 1.43 | 1.87 | 1.83 | −2 % |
| 16/128 | 0.45 | 0.87 | 0.44 | 0.86 | 0.74 | −15 % (consistent, rounds 0.73–0.74) |

Reading:

- **`0001` vs semaphore `Slots`** (protoboxed vs nextboxed): clear win where few objects serve many tasks (2/8) and on the uncontended path, neutral at large pools, one consistent loss at 16/128.
- **16/128 was not bimodal in this run.** It splits by wake-up strategy instead: waking while holding the state lock (next, nextboxed) gives 0.87M, waking after unlocking with a semaphore (0.13, fixed) gives 0.45M, the direct hand-off of `0001` sits in between at 0.74M. A plausible explanation is that waking under the lock throttles the woken tasks enough to avoid contention on the mutex. Not investigated. If 16/128 matters, this is the place to look before landing `0001`.
- **Stop-gap** (fixed vs next): restores 32/32 and 32/128, 2/8 only partially (3.74M vs 4.61M for 0.13), loses the 16/128 gain, does nothing for 1/1.
- **Against the release 0.13:** protoboxed is ahead everywhere except 2/8 (−5 %) and 8/32 (noise). The branch as it is (next) is 12 to 18 % behind 0.13 in 1/1, 8/8, 32/32 and 32/128 and 46 % behind in 2/8.
- **Boxing dominates 1/1** (8.6M → 18.8M ops/s) and also helps 32/128 (+41 %), confirming the single-threaded finding.

### 3.9 Structure for ahead-of-time work (`0004` to `0006`, run 2026-11-25)

Follow-up to section 4: the single-lock `Slots` extended by what ahead-of-time creation and recycling need, without a worker and without public API. Passive behaviour is unchanged.

- Idle objects are split into `stale` (returned by a user, recycled by `get()` as today) and `ready` (recycled ahead of time, `get()` prefers them and skips recycling). The `Permit` carries a `ready` flag, so `acquire` keeps its signature.
- `creating` counts held slots without an object. It's maintained in critical sections which exist anyway: no extra lock on the hot path. "Recycling" vs "in use" is deliberately not split: that would need a lock in `Permit::lease`.
- Internal operations for a future worker: `try_reserve()` (room test `size + creating < max_size`), `try_take_stale()` (oldest stale object, needs a free slot), `Permit::put_ready(obj)` (to the first waiter or the `ready` queue). Covered by 10 new unit tests and by the model test, which also checks the `creating` count after every step.

**Lesson: the size of `State` matters under contention.** The first version (two inline `VecDeque`s) grew `Slots` from 120 to 160 bytes and lost 17 to 18 % at 32/128 in two separate runs (rounds within 2 %). `ready` is now allocated on first use (`Option<Box<VecDeque>>`, 136 bytes), then `u32` waiter keys (128 bytes, nodes 40 → 32 bytes) and `u32` counters (112 bytes).

Single-threaded (best of 60, busy machine): all of `protoboxed`, `aot`, `aot32`, `aot32c` at 54 to 57 ns uncontended. On the waiting path `aot32`/`aot32c` are 2 to 3 ns faster than `aot`.

Multi-threaded, 3 interleaved rounds, one `protoboxed` round excluded (2.4 foreign cores). Relative to `protoboxed`:

| Variant | `Slots` | 1/1 | 8/8 | 32/32 | 2/8 | 8/32 | 32/128 | 16/128 |
|---|---|---|---|---|---|---|---|---|
| `aot` (0004) | 136 B | −2 % | noise | −4 % | −4 % | noise | −13.5 % | −4 % |
| `aot32` (+0005) | 128 B | −1 % | noise | −3 % | −2 % | noise | −10 % | −1 % |
| `aot32c` (+0006) | 112 B | −1 % | noise | −1 % | −4 % | noise | **−6 %** | −2 % |

8/8 and 8/32 spread by more than 15 % between rounds for every variant. 32/128 is tight (all rounds within 3 %): 1.89M (`protoboxed`) vs 1.78M ops/s (`aot32c`), which is still 21 % above 0.13 (1.47M). Raw data in `deadpool-slots-plan/results-2026-11-25-aot/`.

**Reproduced** in a second run on a quiet machine the same evening (all 12 runs clean, raw data in `deadpool-slots-plan/results-2026-11-25-aot-retry/`): 32/128 at −12 / −9 / −6 % for `aot` / `aot32` / `aot32c` (rounds within 2 %), 32/32 at −2 % for all three, 16/128 at −3 to −4 %, 1/1 within ±2 %. 8/8, 2/8 and 8/32 again spread too much between rounds to read.

Open: the remaining −6 % at 32/128 although `aot32c` is smaller than `protoboxed`. Candidates are field placement relative to cache lines (`Slots` sits inside `PoolInner` at an arbitrary offset; `#[repr(align(64))]` on `Slots` plus hot fields first was not tried on this version) and the slightly longer critical sections (`creating` updates, `ready` check, `Granted` flag).

### 3.10 Fairness (hard requirement)

The single-lock `Slots` is FIFO-fair, like the tokio semaphore it replaces, and slots granted to a waiter can't be taken by anybody else:

- **No overtaking:** `try_acquire` and the first poll of `acquire` only succeed if no task is queued. `try_reserve` and `try_take_stale` can't succeed either while tasks are queued (invariant: queued ⇒ `held >= max_size`, and `size + creating >= held`).
- **Direct hand-off in arrival order:** a returned object (`release`, `put_ready`), an empty slot (`remove`, dropped `Permit`) and new slots (`resize`) go to the head of the queue. `held` stays unchanged on a hand-off, so there is no window in which a newcomer finds a free slot.
- **Cancellation:** a cancelled waiter leaves the queue. If a slot was already granted to it, it is passed on to the next head.

Tested by `0009`: the model test asserts after every step that no task was served before one which arrived earlier and that no admission path succeeded while a task was queued. `tests/managed_fairness.rs` checks FIFO order of 20 waiters through `Pool::get`, with cancellations, and that a non-blocking `timeout_get` doesn't get the object which was just handed to a waiter. Mutation check: with the queue served from the tail, all three integration tests and the model test fail. The integration tests also pass on `9d72577` (tokio semaphore).

One difference to tokio: waiting and the fast path don't consume tokio's cooperative scheduling budget. A task looping over `get()` and drop without other await points no longer yields to the scheduler automatically. This doesn't affect fairness between waiters (a looping task queues behind them as soon as somebody waits) but it does affect other tasks on the same worker thread. It only matters if the pool never makes the task wait *and* the loop touches no tokio resource at all (any socket, channel or timer spends budget and forces the yield anyway), i.e. pools of purely in-memory objects in a tight loop. **Recommendation: don't add it**, mention it in the changelog as a deliberate change. If it's ever needed: one `tokio::task::coop::consume_budget().await` at the start of `Pool::timeout_get` (before the fast path, so a yield never costs a queue position), tokio ≥ 1.39 and its `rt` feature behind `rt_tokio_1`.

### 3.11 Server CPU (`kronos`, run 2026-11-25 17:30)

All earlier multi-threaded numbers come from the workstation, which is shared with other agents. This run is on an idle server: AMD EPYC 7443, 24 cores / 48 threads, **4 CCDs** (4 × 32 MiB L3), one NUMA node. Binaries were built on the workstation (generic x86-64, plotters without default features because `libfontconfig` is missing on the server) and copied over. The benchmark's `#[tokio::main]` starts one worker thread per hardware thread, i.e. 48. 3 interleaved rounds, all 27 runs clean (foreign cores < 0). Raw data, `hot.txt` and `compare.txt` in `deadpool-slots-plan/results-2026-11-25-kronos/`.

Median ops/s in millions:

| pool/workers | 0.13 | next | nextboxed | protoboxed | protoalign | aot32c | aotalign | aotstatus | aotalignstatus |
|---|---|---|---|---|---|---|---|---|---|
| 1/1 | 7.25 | 6.45 | 13.92 | 15.44 | 15.45 | 15.02 | 15.19 | 15.78 | 15.85 |
| 8/8 | 1.17 | 1.02 | 1.20 | 1.25 | 1.08 | 1.16 | 1.04 | 1.13 | 1.16 |
| 32/32 | 0.97 | 0.79 | 0.91 | 0.93 | 1.00 | 0.94 | 0.95 | 0.96 | 0.99 |
| 2/8 | 1.80 | 1.00 | 1.96 | 2.44 | 3.28 | 3.11 | 2.28 | 2.92 | 3.08 |
| 8/32 | 0.63 | 0.63 | 0.60 | 0.45 | 0.44 | 0.48 | 0.46 | 0.49 | 0.45 |
| 32/128 | timeout | 0.52 | 0.54 | 0.43 | 0.40 | 0.42 | 0.40 | 0.42 | 0.39 |
| 16/128 | timeout | 0.51 | 0.52 | 0.43 | 0.41 | 0.44 | 0.42 | 0.43 | 0.41 |

Reading:

- **The oversubscribed configs flip.** On the workstation the single-lock `Slots` was equal at 32/128 and 8/32. On the server it is 15 to 25 % *behind* the semaphore based `Slots` at 8/32, 32/128 and 16/128 (all rounds within a few %). Everything is 3 to 4× slower in absolute terms than on the workstation: every contended cache line crosses CCDs.
- **Where it still wins:** 1/1 (+11 to +14 % over nextboxed), 2/8 (+50 to +60 %, noisy), 32/32 (+3 to +9 %).
- **0.13 times out** at 32/128 and 16/128 (5 s limit per iteration, i.e. below 0.21M ops/s).
- **`0008` (no `users` atomic) helps a little everywhere:** aotstatus vs aot32c +5 % at 1/1, ±2 % elsewhere.
- **`0007` (alignment) doesn't help** on the server: protoalign/aotalign/aotalignstatus are 2 to 7 % behind their unaligned twins at 32/128 and 16/128, slightly ahead at 32/32. Kept for now.
- **Single-threaded** (`hot.txt`, best of 60): uncontended aotstatus 73.6 ns vs protoboxed 75.8 ns vs nextboxed 82.6 ns vs 0.13 125 ns. Handoff: protoboxed 167 ns, aot32c 169 ns, aotstatus 180 ns, nextboxed 205 to 215 ns.

**Why the single lock loses under oversubscription:** in that regime every `get()` waits, and the single-lock version takes the one mutex four times per cycle: failed `try_acquire`, enqueue in the first poll of `Acquire`, the releaser's hand-off, and the woken waiter's pickup in the second poll. The semaphore version takes its locks as often, but spreads them over two mutexes (idle queue, semaphore wait list), and its woken waiter finds the permit in an atomic without locking. With 48 threads on 4 CCDs the one lock's cache line is the bottleneck. Patches `0010` and `0011` remove two of the four acquisitions (section 3.12).

### 3.12 Fewer lock acquisitions per waiting `get()` (`0010` to `0012`, `kronos`, 2026-11-25)

Run 18:49–19:57, 3 interleaved rounds, all 24 runs clean. Raw data in `deadpool-slots-plan/results-2026-11-25-kronos-signal/`. Median ops/s in millions:

| pool/workers | next | nextboxed | aotstatus | +0010 (`aotfast`) | +0011 (`aotsignal`) | +0010 +0011 (`aotsigfast`) | aligned +0010 +0011 |
|---|---|---|---|---|---|---|---|
| 1/1 | 5.84 | 14.07 | **15.94** | 13.13 | 15.59 | 13.12 | 13.44 |
| 8/8 | 0.88 | 1.16 | 1.15 | 1.14 | 1.15 | 1.12 | 1.22 (noisy) |
| 32/32 | 0.79 | 0.89 | 0.95 | 0.95 | 0.98 | 0.94 | 0.97 |
| 2/8 | 1.16 | 1.02 | 2.80 | 2.38 | 2.09 | 3.37 | 3.22 (all noisy) |
| 8/32 | 0.59 | 0.56 | 0.49 | 0.44 | 0.53 | **0.67** | 0.64 |
| 32/128 | 0.51 | 0.52 | 0.43 | 0.38 | 0.49 | **0.58** | 0.52 |
| 16/128 | 0.49 | 0.49 | 0.44 | 0.40 | 0.49 | **0.58** | 0.53 |

- **`0010` + `0011` together turn the oversubscribed configs around:** from 10 to 17 % behind `next` to 12 to 17 % ahead (32/128 and 16/128 rounds within 2 %). Alone, `0011` only reaches parity and `0010` makes things worse: only with both is a waiting `get()` down to two acquisitions of the shared lock (enqueue, hand-off by the releaser).
- **`0010` costs about 10 ns on the uncontended path** (single-threaded 85.6 vs 75.0 ns, 1/1 −18 %): the `Acquire` future is created and kept across an extra await point on every `get()`. Hence `0012`: keep `try_acquire` as the fast path and skip it based on a lock-free hint (`saturated`, mirrors `held >= max_size` as of the last unlock, written only on change, from the lock guard's `Drop`). A non-blocking `get()` ignores the hint. The model test asserts that the hint matches the state after every step (an off-by-one mutation is caught; the variant "or tasks are queued" turned out to be redundant because tasks only wait while `held >= max_size`).
- **`0011` costs nothing uncontended** (76.4 vs 75.0 ns), about 15 ns on the single-threaded handoff path (186 vs 172 ns: one more small lock per hand-off).
- **Alignment (`0007`) still doesn't help** the oversubscribed configs (−5 to −10 % vs unaligned).

**`0012` checked** (run 20:01–20:50, all 18 runs clean, raw data in `deadpool-slots-plan/results-2026-11-25-kronos-hint/`). Median ops/s in millions:

| pool/workers | next | nextboxed | aotstatus | aotsigfast (+0010 +0011) | **aotsighint (+0011 +0012)** | aligned aotsighint |
|---|---|---|---|---|---|---|
| 1/1 | 6.26 | 14.19 | 15.87 | 13.19 | 15.46 | 15.23 |
| 8/8 | 0.90 | 1.13 | 1.16 | 1.15 | 1.14 | 1.11 |
| 32/32 | 0.78 | 0.89 | 0.98 | 0.94 | 0.91 | 0.97 |
| 2/8 | 0.94 | 0.97 | 2.59 | 3.54 | 3.21 | 2.83 (all noisy) |
| 8/32 | 0.61 | 0.55 | 0.49 | 0.64 | 0.63 | 0.58 |
| 32/128 | 0.51 | 0.48 | 0.42 | 0.57 | 0.56 | 0.51 |
| 16/128 | 0.51 | 0.51 | 0.43 | 0.57 | 0.57 | 0.52 |

Single-threaded (best of 60): uncontended aotstatus 76.3, aotsighint 77.0, aotsigfast 86.6 ns; handoff 171 / 192 / 202 ns.

`0012` keeps the oversubscribed gain of `0010` (within 2 %) without its uncontended cost (1/1 −3 % vs aotstatus instead of −17 %). Open: 32/32 dropped from 0.98 to 0.91 (rounds within 3 %); the aligned twin is at 0.97. Hypothesis: without `repr(C)` the `AtomicBool` lands behind `State`, on another cache line than the lock word, and it flips often at 32/32 (exactly as many tasks as slots). `0013` moves it right before the lock word.

**`0013` checked, hypothesis wrong** (run 20:55–21:40, all 15 runs clean, raw data in `deadpool-slots-plan/results-2026-11-25-kronos-hintc/`):

| pool/workers | next | aotstatus | aotsighint | aotsighintc (+0013) | aligned aotsighint |
|---|---|---|---|---|---|
| 1/1 | 6.81 | 16.02 | 15.30 | 15.51 | 15.34 |
| 8/8 | 0.93 | 1.14 | 1.16 | 1.19 | 1.11 |
| 32/32 | 0.80 | 0.96 | 0.96 | 0.96 | 0.98 |
| 2/8 | 1.18 | 2.15 | 1.49 | 3.59 | 1.25 (all noisy) |
| 8/32 | 0.68 | 0.47 | 0.64 | 0.61 | 0.58 |
| 32/128 | 0.52 | 0.42 | **0.57** | 0.54 | 0.51 |
| 16/128 | 0.52 | 0.44 | **0.58** | 0.55 | 0.53 |

- **The 32/32 drop of the previous run was run-to-run variance:** aotsighint is at 0.96 here, equal to aotstatus. Rounds within one run agree within 2 to 3 %, but the same variant moves by up to about 5 % between runs. Compare variants only within one run.
- **`0013` is worse** in the oversubscribed configs (−5 %), like alignment. Data which is read without the lock (the hint, read by every `get()`) should *not* share the lock's cache line: the readers pull the line away from the lock holder. **`0013` rejected**; the patch stays for reference.
- **Current best: `aotstatus` + `0011` + `0012` (`aotsighint`).** Against `next` on the server: 1/1 +125 %, 8/8 +25 %, 32/32 +21 %, 32/128 +11 %, 16/128 +11 %, 8/32 −6 % (this config moves the most between runs: +5 % in the previous run). The remaining costs against `aotstatus`: 1/1 −4 % (hint check and its upkeep in every unlock) and about 13 ns on the single-threaded handoff path (one more small lock per hand-off).

### 3.13 Profile: the kernel's futex lock (`0014` to `0017`, `kronos`, 2026-11-25)

`perf record -g` of 32/128 on `kronos` (binaries with frame pointers, `perf_event_paranoid=1`), samples aggregated by the nearest user-space frame:

| | `next` | `aotdeliver` (+0014 +0015) |
|---|---|---|
| kernel `native_queued_spin_lock_slowpath` | 74 % | 82 % |
| ... from `futex_wait` in `Mutex::lock` of the `Slots` state | 50 % | 52 % |
| ... from `futex_wake` when unlocking (return of an object, pickup) | 23 % | 30 % |

Both versions spend about 80 % of the CPU time not in the pool but in the kernel: `std`'s mutex spins only briefly, then sleeps with `futex_wait`; the unlock wakes the next thread with `futex_wake`. All of these syscalls are for the same futex address, so they serialize on one kernel spinlock (the futex hash bucket). The length of the pool's critical section hardly matters in this regime; avoiding the sleep does.

Short probes (5 to 7 iterations per config, one process each, so only indicative), median ops/s in millions:

| | 1/1 | 32/32 | 8/32 | 32/128 | 16/128 |
|---|---|---|---|---|---|
| `aotdeliver` | 15.47 | 0.96 | 0.75 | 0.70 | 0.71 |
| + spin, 20 rounds, up to 64 hints | 14.31 | 0.81 | 1.13 | 0.85 | 0.84 |
| + spin, 5 rounds, up to 8 or 16 hints | 14.1 to 14.3 | 1.18 to 1.24 | 0.87 to 1.01 | 0.81 to 0.84 | 0.82 to 0.83 |
| + spin, 40 to 80 rounds | 14.0 to 14.2 | 0.80 | 1.62 to 1.78 | 0.74 to 0.75 | 0.94 to 1.06 |
| + `parking_lot::Mutex` (`0017`) | 14.8 | 0.22 | 0.45 | timeout | 0.22 |

- **`0015` alone** already lifts 32/128 from about 0.57 (`aotsighint`, section 3.12) to 0.70.
- **Spinning:** a short spin is the best compromise; longer spinning helps 8/32 and 16/128 but costs 32/32 (busy lock, nobody waits). `0016` uses 5 rounds with doubling pauses up to 16 hints, the `try_lock` loop in a `#[cold]` function. The 1/1 dip in the probes appeared with 0 rounds as well (code layout of the `try_lock` path, fixed by the cold function; to be confirmed in the A/B run).
- **`parking_lot` is much worse** on this machine (32/128 timed out): rejected.
- **Decision (maintainer, 2026-11-25): no user-space spinning in the pool, `0016` rejected** despite the gains. Reasons: the spin length is tuned to one CPU (the latency of the `pause` instruction behind `spin_loop()` differs by about 10× between CPU generations), the gain shows up only in the zero-hold-time microbenchmark where 48 threads hammer one lock, and on a real server the spinning CPU time is taken from other tasks. Background reading the maintainer pointed to: matklad, "Spinlocks Considered Harmful"; Malte Skarupke, "Measuring Mutexes, Spinlocks and how Bad the Linux Scheduler Really is"; Intel, "Spin Locks Considered Harmful". The structural fixes (fewer lock acquisitions, `0011`/`0012`; no cache miss inside the critical section, `0015`) are the way to go.
- **Not tried:** a lock which spins on a plain load instead of `try_lock` (needs either `unsafe` or a separate atomic), and fewer runtime worker threads (the benchmark uses 48).


**Interleaved A/B of `0014` to `0016`** (run 2026-11-25 22:16–23:06, 3 rounds, all clean, raw data in `deadpool-slots-plan/results-2026-11-25-kronos-deliver/`). Median ops/s in millions:

| pool/workers | next | nextboxed | aotsighint | +0014 (`aotqueued`) | +0015 (`aotdeliver`) | +0016 (`aotspin`, rejected) |
|---|---|---|---|---|---|---|
| 1/1 | 6.38 | 13.93 | 15.39 | 15.82 | 15.01 | 15.22 |
| 8/8 | 0.91 | 1.13 | 1.12 | 1.34 | 1.12 | 1.61 (all noisy) |
| 32/32 | 0.79 | 1.02 | 0.96 | 0.95 | 0.95 | 1.16 |
| 2/8 | 1.26 | 1.00 | 2.14 | 1.22 | 1.42 | 1.48 (all noisy) |
| 8/32 | 0.70 | 0.66 | 0.67 | 0.64 | **0.81** | 0.89 |
| 32/128 | 0.51 | 0.51 | 0.57 | 0.57 | **0.71** | 0.84 |
| 16/128 | 0.52 | 0.52 | 0.58 | 0.57 | **0.71** | 0.84 |

- `0014` does what it should at 1/1 (+3 %) and is neutral elsewhere.
- `0015` adds 25 % in the three oversubscribed configs (rounds within 2 %); against the semaphore based `next` that is now +16 % (8/32) and +35 to +38 % (32/128, 16/128). 1/1 −5 % against `aotqueued` (one round at 15.65, so partly noise). Single-threaded uncontended 77.1 ns, handoff 192 ns (aotqueued 187 ns).
- `0016` would add another 18 % but is rejected (see above).

### 3.14 Full run: overhead and realistic benchmark (`kronos`, 2026-11-25 23:07 to 2026-11-26 01:32)

Binaries from `setup.sh` (scratch tree `kronos8`), raw data in `deadpool-slots-plan/results-2026-11-26-kronos-full/`: `ab/` + `compare.txt` (overhead benchmark, 3 interleaved rounds, all clean), `realistic-r0/`, `realistic-r1/` (realistic benchmark, 16 worker threads, 30 s + 5 s warm-up per scenario, second round in reverse order), `realistic-summary.txt`, `hot.txt`.

**Overhead benchmark**, median relative to `next`:

| | 1/1 | 8/8 | 32/32 | 2/8 | 8/32 | 32/128 | 16/128 |
|---|---|---|---|---|---|---|---|
| 0.13 | +24 % | +2 % | +13 % | +13 % | +1 % | n/a | n/a |
| nextboxed | +132 % | +31 % | +4 % | −6 % | +17 % | −3 % | −7 % |
| protoboxed | +178 % | +33 % | +14 % | +200 % | −15 % | −17 % | −16 % |
| aotstatus | +161 % | +27 % | +11 % | +203 % | −5 % | −18 % | −15 % |
| aotsighint | +151 % | +20 % | +11 % | +132 % | +17 % | +10 % | +10 % |
| aotqueued | +165 % | +21 % | +11 % | +132 % | +18 % | +11 % | +9 % |
| aotdeliver | +154 % | +28 % | +11 % | +31 % | +41 % | +35 % | +32 % |

2/8 is bimodal for every variant (rounds differ up to 2.5×), 8/8 noisy. Matches run 5 (3.13).

**Realistic benchmark:** all deadpool variants (0.13, next, nextboxed, protoboxed, aotstatus, aotsighint, aotqueued, aotdeliver) are indistinguishable in wait and latency percentiles in every scenario; the differences between them are smaller than between two rounds of the same variant. Wait p99 / p99.9: undersubscribed ≈ 2 / 8 µs, saturation ≈ 2.5 / 3.4 ms, burst ≈ 7.5 / 7.6 ms, slow-create ≈ 0.22 / 11 ms, failing-recycle ≈ 1.2 / 6.3 ms. mobc adds ≈ 4 µs to every uncontended `get()`; bb8 is not FIFO (≈ 260k of 790k requests overtaken in saturation) and has lower tails in failing-recycle (it replaces broken connections in the background). **The gains of `0011`–`0015` exist only in the zero-hold microbenchmark.**

**Benchmark issues:**

- `saturation-micro` was overloaded for every pool: the measured cycle per object is ≈ 227 µs instead of the nominal 200 µs (backend timer, wake-ups, hand-off), so 90 % nominal ≈ 102 % real. Every pool timed out 15k–59k requests; all deadpool variants served 35.1–35.4k/s, bb8 34.8k, mobc 34.0k. Re-run at 75 % and 80 % (one round, `saturation-micro-calibration.txt`): no timeouts; wait p99 at 75 % 465–495 µs for every deadpool variant, bb8 541 µs, mobc 665 µs; at 80 % deadpool 870–985 µs, bb8 1.1 ms, mobc 2.1 ms. The benchmark's scenario now uses 80 % (≈ 91 % of the real capacity).
- `overload` with FIFO + 1 s timeout: during the peak nearly every request waits ≈ 1 s (the queue is always one timeout long). Same for all FIFO pools.

**FIFO violations in `burst`:** the single-lock variants had 500–2,300 per run, next and 0.13 ≈ 20–60. Diagnosed with an instrumented build (`results-2026-11-26-kronos-full/fifo-diagnosis-instrumentation.patch`, output `fifo-diagnosis.txt`) which also records the end of the first poll of `get()` (queued) and the first call of the task's waker:

- Counted between "queued" and "woken" (the pool's own order) every deadpool variant has 0 violations (one `protoboxed` round 30). **The queue is FIFO.**
- The violations come from the time between calling `get()` and being queued: p99 37–45 µs for the single lock (`aotdeliver` 25–27 µs) vs 7–14 µs for next, 0.13 and bb8. 256 simultaneous arrivals have to pass the one mutex, and `std`'s mutex doesn't admit them in arrival order. Burst wait percentiles and maximum are unchanged, so it's an ordering effect among requests arriving within the same tens of µs, not starvation.
- In `saturation` (35–115 violations for every deadpool variant) all violations are between "woken" and "running": the tokio scheduler, identical for every variant.
- `0015` halves the burst effect by shortening the critical section (it also prepares the waiter's signal before locking). A smaller patch doing only the latter might get most of it; not tried.

**Decision input (per "correct code beats fast code"):** recommended stack `0001`–`0006`, `0008`, `0009` plus `0011` + `0012` + `0014` as a separate commit. `0015` deferred: correct and tested, but a fifth waiter state and a hand-off across the unlock for a gain that only shows in the microbenchmark (and halves a tens-of-µs ordering effect in bursts). Report for the maintainer: `plans/deadpool-slots-report.html`.

### 3.15 loom tests (`0018`, 2026-11-26)

Run with `RUSTFLAGS="--cfg deadpool_loom" cargo test --release --lib loom` (a custom cfg: tokio's own `cfg(loom)` code doesn't build outside of tokio). `slots.rs` takes `Arc`, `Mutex`, `MutexGuard`, `AtomicBool` and `Ordering` from loom when `cfg(all(test, deadpool_loom))` is set, otherwise from `std`. Nothing else in the crate changes; only the unit test build uses loom.

Models (pool of `max_size` 1 with its object leased, 2–3 loom threads, `loom::future::block_on` for waiting tasks). Every model ends with `assert_settled`: no slot held, `creating` 0, every object idle, queue empty, hint `false`. A lost wake-up shows up as a loom deadlock.

| Test | What races | Interleavings at preemption bound 3 / 5 / 8 (`0014` stack) |
|---|---|---|
| `loom_hand_off` | release vs two waiters, each uses and returns the object | 2,704 / 50,154 / 667,244 |
| `loom_cancel_during_release` | a waiter polls once and gives up vs release | 8 (exhaustive) |
| `loom_cancel_passes_grant_on` | same with a second waiter which must get the object | 1,043 / 18,918 / 232,096 |
| `loom_no_overtaking` | queued waiter replaces its waker (`block_on`) vs release vs a newcomer's `try_acquire`, which must fail | 1,207 / 9,227 / 36,737 |
| `loom_shrink_during_release` | `resize(0)` vs release: disposed of exactly once | 4 (exhaustive) |
| `loom_grow_while_waiting` | `resize(2)` vs release vs a waiter | 505 / 4,139 / 15,184 |
| `loom_close_while_waiting` | `close` vs release vs a waiter: the waiter finishes, the object is disposed of exactly once | 423 / 3,311 / 11,959 |

Default bound 3 (0.2 s); `LOOM_MAX_PREEMPTIONS=8` takes 38 s on `0014` and 184 s on `0015`.

**Mutation checks**, each caught by loom (lib tests only, < 1 s):

| Mutation | loom | regular tests |
|---|---|---|
| cancel after grant drops the object | 2 models fail (object lost) | 2 unit tests fail |
| `release_to` doesn't wake the waiter | deadlock reported | the test run hangs |
| re-poll keeps the old waker | deadlock in `loom_no_overtaking` | `wakes_the_right_task` fails |
| `Acquire::drop` cancels without re-checking under the state lock | 2 models fail | only `tests/managed_cancellation.rs` (timing dependent) |
| hint never reset | 6 models fail | (not run) |
| `0015`: waiter gives up without marking its signal `Abandoned` | 2 models fail (`unreachable!`) | the 2 race unit tests of `0015` fail |
| `0015`: `deliver` drops the grant of an abandoned waiter | 2 models fail (object lost) | same |
| `0015`: cancel without the `is_queued` check | 2 models fail | same |
| `0015`: no `Abandoned` handshake at all | 2 models fail | same |

**Consequence for `0015`:** its main risk, the hand-off race between delivering after unlock and a waiter that gives up, is now checked over all interleavings up to the bound, not only by the two hand-written race tests. That removes the correctness concern; what remains against it is the added complexity for a gain that only shows in the microbenchmark (section 3.14).

---

## 4. Ahead-of-time creation and recycling on top of the single lock

**Design sketch. Nothing of this is implemented or tested.** The point is that each item is a few lines inside the existing critical sections and needs no further synchronization primitive. The pool stays passive by default: without a worker, tasks create and recycle inline as they do today.

1. **Create ahead of time** (#167, `min_size` #245): `Slots::try_reserve() -> Option<Permit>`. Succeeds if the pool is open, nobody is queued and `idle.len() + held < max_size` (every held slot has or gets an object, so this is exactly "there is room for one more"). It never takes an idle object. The caller creates the object, then `occupy()`, `lease()`, `release(obj)`. `release` gives it to the first waiter or makes it idle. Public API on top: something like `Pool::create()`, as proposed in #245.
2. **Recycle ahead of time** (#167), **expire** (#359), **shrink when idle** (#299): `Slots::try_acquire_idle(predicate) -> Option<(Permit, T)>`. Takes the first idle object which matches, never creates and never waits. The caller recycles it and calls `release`, or `vacate` on failure. `retain` already covers plain removal. For this to pay off `get()` must be allowed to skip its own recycle for an object which was verified recently (`Metrics::recycled` and a threshold).
3. **Tasks which wait for an object somebody else creates** (active mode) and **#462**: because the wait queue lives in the same state there can be more than one kind of waiter:
   - getters which only accept an object. They queue even if `held < max_size`. `release` serves them, an empty slot is not given to them.
   - a worker which waits for demand ("somebody is queued and there is room"). A second `Waiters` list or a single waker, woken from the same places.
   - optionally creators which hold an empty slot and want to be told when an object is returned (#462). `release` hands the object to the first creator if no getter is queued.
4. **Observability** (#67): every state transition is in `release`, `hand_back` and `Acquire::poll`. Counters or an event hook have one place to go.

Open decisions for the maintainer: names of the public API; whether a task abandons its own `create` when an object arrives (wasted work, see the discussion in #462) or only in active mode; whether object-only waiting is a property of the pool or of the call.

Not solved by this: `Pool::status()` still locks, so the deadlock of #445 (calling `status()` inside the `retain` callback) remains. It needs mirrored atomics or the status passed into the callback, with either `Slots`.

---

## 5. Next steps

### Step 1: run the multi-threaded comparison (done 2026-11-25, section 3.8; repeat only to check a change)

The machine must be idle. Ask the user to stop other agents and heavy applications first. `abdriver.py` waits for a quiet machine before each run and logs how many CPU cores other processes used.

```sh
# in the deadpool checkout
plans/deadpool-slots-plan/bench/setup.sh . ../async-pool-benchmark /tmp/slots-ab
cd /tmp/slots-ab/bench
cargo build --release

# single-threaded, about 3 minutes, tolerates a busy machine
./target/release/hot

# multi-threaded: 3 rounds, give up after 90 minutes
PLAN=<absolute path of plans/deadpool-slots-plan>
python3 $PLAN/bench/abdriver.py ./target/release/async-pool-benchmark /tmp/slots-ab/ab \
    deadpool-0.13,deadpool-next,deadpool-fixed,deadpool-nextboxed,deadpool-protoboxed 3 90
python3 $PLAN/bench/compare.py /tmp/slots-ab/ab
```

One run of one variant takes about 80 to 160 seconds, so the five variants need 20 to 40 minutes plus waiting. `APB_ITERATIONS=7` halves that. `setup.sh` writes only into its work directory. It prints the variants it built; their meaning is documented at the top of the script.

How to read the result:

- `deadpool-protoboxed` against `deadpool-nextboxed`: only the `Slots` implementation differs. This is the comparison that decides about `0001`.
- `deadpool-fixed` against `deadpool-next`: is the stop-gap enough?
- Everything against `deadpool-0.13`: no regression against the release.
- `compare.py` drops runs with more than 1.5 foreign cores. If it drops most runs the machine was not quiet: repeat, don't interpret.
- Treat a config as inconclusive if the per-round medians of one variant differ by more than about 15 %. 16/128 is bimodal for every variant.

Report the tables of `compare.py` and the run log to the maintainer. Do not decide for them.

### Step 2: decision (maintainer)

- **A, minimal, for the release which fixes #504:** ship `9d72577` as it is (correct, slower under contention), or with `alt-release-outside-lock.patch` (fast, narrow race from 3.1).
- **B, replace the primitive:** `0001` + `0002` + `0003`.
- **Independent of A and B:** `0003` and the fast path (`current-slots-fast-path.patch` for A, `0002` for B) are worth taking either way.

Suggested rule: take B if step 1 shows `protoboxed` at least equal to `nextboxed` in the consistent contended configs (2/8, 32/32, 32/128) and not clearly worse anywhere. The structural arguments (no `owed`, no race, basis for section 4) hold regardless of the numbers.

### Step 3: landing `0001` properly (if B)

One commit per patch. Things the prototype leaves open:

1. `Acquire` must not be polled again after it returned `Ready`. Today that would acquire a second slot. Add a guard or document it.
2. `Waiters::nodes` grows to the largest number of concurrent waiters and never shrinks. Decide whether to shrink when the queue is empty.
3. `is_closed()` locks. Mirror it in an `AtomicBool` if that matters.
4. `CHANGELOG.md`: waiting no longer consumes tokio's coop budget; a task which calls `get()` in a tight loop without any other await point no longer yields.
5. Optional follow-ups: port the `unmanaged` pool to the same primitive, after which `tokio` can leave `[dependencies]`; derive `Status::waiting` and `available` from the state and drop the `users` counter (two atomic operations per cycle).
6. `bench/bare_primitive_bench.rs` is a measuring aid. Don't commit it.

### Step 4: ahead-of-time operations

Design section 4 with the maintainer first. Start with `try_reserve` + `Pool::create()`: it is the smallest piece and resolves #245.

---

## 6. Constraints and verification

Same as in `plans/deadpool-perf-plan.md`:

- **MSRV 1.85:** no let-chains.
- `#![forbid(unsafe_code)]`.
- **No public API changes.** Everything above is `pub(crate)`.
- **Error semantics stay identical**, in particular `PoolError::NoRuntimeSpecified` for a wait timeout without a runtime even if a slot is available at once (`0002` and `current-slots-fast-path.patch` keep this).
- Crate lints: `unused_results`, `unreachable_pub`, `missing_debug_implementations`.

```sh
cd crates/deadpool
cargo fmt
cargo clippy --all-features --all-targets
cargo test --features rt_tokio_1,rt_async-std_1,rt_smol_2,serde
cargo +1.85 check --all-features
```

Relation to `plans/deadpool-perf-plan.md`: its step 1 is the fast path (`0002` / `current-slots-fast-path.patch`). It was written against `main`, where the code says `self.inner.semaphore`; on this branch it is `self.inner.slots`. Its steps 2 to 5 (timers, hooks, unmanaged pool) are independent of everything here and still apply. Its reference numbers were taken on another machine and can't be compared with the ones in this file.
