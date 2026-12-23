# Plan: rebuild the managed pool's slot handling on a single lock

**Written:** 2026-11-26, as a handoff to whoever implements it (a person or an agent).
**Repo:** this one, crate `crates/deadpool` (0.13.1, edition 2024, MSRV 1.85).
**Start from:** `main` (`838ec25` originally; branch `feature/slots` rebased onto `3b11eed` on 2026-12-02), on a new branch. Not from `managed-slots`: its commit `9d72577` puts a semaphore-based `Slots` in place which this plan replaces entirely. Only its regression tests are taken over (section 6).
**Background:** `plans/deadpool-slots-plan.md` (the investigation, all measurements) and `plans/deadpool-slots-report.html` (summary for the maintainer). You don't need to read them to implement this plan. Everything needed is here; the background explains *why*.

## 1. Goal

Replace the managed pool's mix of `tokio::sync::Semaphore`, `Mutex<Slots { vec, size, max_size }>` and the `users` atomic by **one crate-private primitive, `Slots<T>`, built around one `Mutex`**. It holds the idle objects, the slot counters and a FIFO queue of waiting tasks, and hands returned objects directly to the first waiter.

Then, in separate small commits, add what ahead-of-time (AOT) creation and recycling (#167, #462 and related) will need, and only then optional performance work.

What matters most, in this order:

1. **Correct.** No lost or duplicated objects or slots, no lost wake-ups, no race windows.
2. **Fair.** FIFO is a hard requirement (section 4.4).
3. **Reviewable by a human.** Each commit small enough to be read and reasoned about in one sitting, with its invariants written down next to the code. Clear code beats clever code. The maintainer will prove the code by hand.
4. **Fast.** Only where a gain is real (section 8). Micro-optimizations with small gains are not wanted.

## 2. Constraints

- No `unsafe`. No intrusive lists, no pinning tricks.
- No new runtime dependency. `loom` as a dev-dependency behind a custom cfg is fine (section 7.3).
- MSRV 1.85 (`Waker::noop()` is available).
- The public API of `deadpool` doesn't change. `Pool::status()` returns the same numbers (section 4.7).
- Wakers are never called while a lock is held.
- No user-space spinning, no `parking_lot`, no cache-line alignment tricks (section 8).
- Follow the crate's style: `#![deny(...)]` lints in `src/lib.rs` (e.g. `unused_results`: use `let _ =`), `cargo fmt`, `cargo clippy --all-targets` without warnings. Doc comments in the existing tone: short, plain, explain *why*.
- Every commit builds and passes all tests on its own.
- Commit messages: short, like the existing history. An imperative subject, at most a line or two of body. The code and its doc comments explain what happens and why, not the commit message.

## 3. The model

A pool of `max_size` has `max_size` **slots**. Every slot is in one of three states:

- **available:** nobody holds it. It holds an idle object or is empty.
- **acquired:** represented by a `Permit`. If an idle object was there, it's handed out with the permit. Otherwise the holder creates one and registers it via `Permit::occupy`.
- **leased:** the permit was turned into an `Object` borrowed by the user (`Permit::lease`). It comes back via `Slots::release` (object returned) or `Slots::remove` (object detached or discarded).

State, all inside one `Mutex`:

```rust
struct State<T> {
    idle: VecDeque<T>,     // idle objects
    size: usize,           // objects of the pool: idle + held by acquired/leased slots
    max_size: usize,
    held: usize,           // acquired + leased slots; may exceed max_size after a shrink
    closed: bool,
    waiters: Waiters<Outcome<T>>, // FIFO queue of waiting tasks
}
```

That's the whole state. **No semaphore and no `owed` counter.**

### 3.1 Rules

1. A slot can be acquired while `held < max_size` **and nobody is queued**. Otherwise the task queues.
2. A slot handed back while tasks are queued goes **directly to the first waiter**, together with its object if it has one. `held` doesn't change. The object never enters `idle`, so a newcomer can't take it.
3. A slot handed back while `held > max_size` ceases to exist: `held -= 1`, and its object (if any) is returned to the caller for disposal. This is all shrinking needs.
4. Growing the pool grants new, empty slots to waiters while `held < max_size`.
5. Closing sets `max_size = 0`, removes the idle objects and fails all waiters.
6. A waiter which gives up after a slot was granted to it passes the slot on (rule 2 or 3), it never drops it.
7. Wakers are woken after the lock is released.

### 3.2 Invariants

Write these into the module docs and check them in the model test after every step:

- `held <= max_size` unless the pool was shrunk while slots were in use.
- `idle.len() + (objects in acquired/leased slots) == size`.
- **Tasks only wait while `held >= max_size`.** Equivalently: if a waiter is queued, no slot is available.
- Every slot granted to a waiter is counted in `held` from the moment it's granted.
- A queued waiter is never overtaken (section 4.4).

## 4. Design details

### 4.1 `Waiters<O>` (own module at the crate root, `src/waiters/mod.rs`)

A FIFO queue which knows nothing about slots and locks nothing. Its owner keeps it inside the locked state and decides when the first waiter is served and with what outcome `O`. The queue and the state it belongs to are therefore always changed in the same critical section.

It lives at the crate root, not in `managed`, because it knows nothing about either pool: the unmanaged pool can use it later (section 11). `lib.rs` compiles it under `cfg(feature = "managed")` until the unmanaged pool uses it too. `Slots` stays in `managed`, since its slot model (create into an empty slot, `occupy`, `lease`) is specific to the managed pool.

Implementation: the nodes live in a `Vec<Node>` and link by index, no pointers. Node 0 is a **sentinel**, and the queue is a circular doubly linked list through it: the sentinel's `next` is the first waiter, its `prev` the last, and an empty queue is the sentinel linked to itself. So every link points to a real node and linking/unlinking have no special cases for the ends of the queue. Unused nodes form a singly linked free list ending in `None`; node 0 is never free, so that's an `Option<NonZeroUsize>` at no extra cost. Nodes outside the queue (`Free`, `Resolved`) link to themselves. Queueing, serving the first waiter and removing any waiter are O(1) and don't allocate in the steady state.

API:

```rust
fn push_back(&mut self, waker: Waker) -> Key;
fn is_empty(&self) -> bool;          // nobody queued; served-but-not-picked-up doesn't count
fn len(&self) -> usize;
fn resolve_front(&mut self, outcome: O) -> Waker; // panics if empty: check is_empty first
fn poll(&mut self, key: Key, waker: &Waker) -> Result<O, Key>; // Err(key) while queued (updates the waker)
fn remove(&mut self, key: Key) -> Option<O>; // giving up; returns an outcome that wasn't picked up
```

Node states: `Sentinel` (node 0 only), `Free { next }`, `Waiting(Waker)`, `Resolved(O)`. A key is valid from `push_back` until `poll` returned `Ok` or `remove` was called. `Key` isn't `Clone`, and both of these consume it, so a key can't be used after its node was reused. It wraps a `NonZeroUsize`, so an `Option<Key>` is no bigger than a `Key`.

**Avoid a two-step "pop, then resolve right away" API.** It has an implicit contract that's easy to break. `resolve_front` panics on an empty queue instead of silently dropping the outcome, which may carry an object.

`poll` must update the stored waker when it changed (`will_wake` / `clone_from`). A waiter can be polled with a different waker than the first time. Forgetting this is a lost wake-up.

### 4.2 `Slots<T>` (`src/managed/slots/mod.rs`)

Outcome type for the queue: `enum Outcome<T> { Granted(Option<T>), Closed }`.

API toward `pool.rs`:

```rust
fn new(max_size: usize) -> Self;
fn acquire(&self, queue_mode: QueueMode) -> Acquire<'_, T>; // Future<Output = Result<(Permit, Option<T>), Closed>>
fn try_acquire(&self, queue_mode: QueueMode) -> Result<(Permit<'_, T>, Option<T>), TryAcquireError>; // never queues
fn release(&self, obj: T) -> Option<T>;   // leased slot with its object; Some(obj) = dispose of it (shrunk)
fn remove(&self);                          // leased slot whose object is gone (detach, failed recycle after lease)
fn resize(&self, max_size: usize) -> Vec<T>; // removed idle objects
fn retain(&self, f: impl FnMut(&mut T) -> bool) -> (usize, Vec<T>);
fn close(&self) -> Vec<T>;
fn is_closed(&self) -> bool;
fn status(&self) -> SlotsStatus;

impl Permit<'_, T> {
    fn pop(&mut self, queue_mode: QueueMode) -> Option<T>; // take another idle object (after vacate)
    fn occupy(&mut self) -> Option<T>;   // register a created object; Some(evicted idle) if the pool shrank meanwhile
    fn vacate(&mut self);                // object discarded (failed recycle), slot stays acquired
    fn lease(self);                      // hand the slot to an Object; comes back via release/remove
}
// Drop for Permit: hands the slot back (rule 2/3); an occupied one counts its object as discarded.
```

- `acquire` and `try_acquire` take the idle object **in the same critical section** as the slot and return it. A second lock just to pop it is not needed.
- `QueueMode` (FIFO/LIFO) only decides which *idle object* is taken. **The wait queue is always FIFO.**
- `try_acquire` fails while anybody is queued, even if a slot looks free (fairness).
- `Acquire` is a hand-written future with `Drop`:
  - First poll: under the lock, either take a slot (rule 1) or `push_back` and return `Pending`.
  - Later polls: `waiters.poll(key, cx.waker())`, with the key kept in an `Option<Key>` and taken out for the call. `Err(key)` means still queued: put the key back and return `Pending`. On `Granted(Some(obj))` return it. On `Granted(None)` pop an idle object if there is one. On `Closed` return `Err(Closed)`.
  - `Drop` while it holds a key: `waiters.remove(key)`. If that returns an outcome, pass it on: `Granted(Some(obj))` → `release(obj)`, `Granted(None)` → hand the empty slot back (drop a `Permit`).
- Shrinking evicts idle objects only. Slots in use disappear when they come back (rule 3).
- `Permit::occupy` while `size >= max_size` (the pool shrank during creation): evict one idle object and return it, so `size` never exceeds `max_size` because of a create. If there's no idle object to evict, accept the overshoot; it corrects itself when the slot comes back (rule 3).

### 4.3 Lock usage

- One `std::sync::Mutex<State<T>>`. `lock().unwrap()` is fine: nothing panics while it's held. If you want robustness, document why.
- Never call a waker, a manager hook or a user callback with the lock held. Collect wakers (e.g. in `resize`/`close`) and wake them after `drop(state)`.
- `retain`'s predicate runs under the lock. That's how it works today; document it.

### 4.4 Fairness (hard requirement)

FIFO means: **once a task is queued, nobody who arrives later gets a slot before it.**

- No overtaking: `try_acquire` and the first poll of `acquire` only succeed if nobody is queued. Later admission paths (AOT, section 5) must not succeed while anybody is queued either (invariant: queued ⇒ `held >= max_size`).
- Direct hand-off: a returned object, an empty slot (`remove`, dropped `Permit`) and new slots (`resize` up) go to the head of the queue with `held` unchanged, so a newcomer never finds a free slot in between.
- Cancellation passes a granted slot on.

What FIFO can't mean: when many tasks call `get()` within the same few tens of microseconds, the order in which they get through the `Mutex` and into the queue isn't guaranteed. `std`'s mutex doesn't admit threads in arrival order. Measured in a burst of 256 simultaneous requests on 16 threads: p99 ≈ 40 µs between calling `get()` and being queued, vs ≈ 10 µs with the semaphore version. Wait times were unchanged and nobody already queued was overtaken. Accept this; a strictly fair lock would need spinning or `unsafe`. Keep the critical section of the enqueue path short.

### 4.5 `pool.rs` integration

On `main`, `timeout_get` acquires a semaphore permit and then locks `slots` to pop an idle object. `try_create` bumps `size`. `return_object` pushes and adds a permit. `resize`/`retain`/`close`/`status` each juggle semaphore and mutex. `UnreadyObject` and `detach_object` adjust counters. All of that moves into `Slots`, and `pool.rs` only calls its API:

- `timeout_get`: `non_blocking` → `try_acquire`, otherwise `acquire` inside `apply_timeout`. Then loop: recycle the idle object or create one. On failure use `Permit::vacate` + `Permit::pop` to try the next idle object. Finally `Permit::lease`.
- `return_object` → `slots.release(inner)`. A returned `Some(obj)` is disposed of (`manager.detach`, as today when the pool is over `max_size`).
- `detach_object` → `slots.remove()`.
- `resize`, `retain`, `close`, `is_closed` → the `Slots` methods. Dispose of returned objects the same way as today.
- The managed pool no longer uses `tokio::sync`. The `unmanaged` pool still does, so `tokio` stays a dependency. Update the comment in `Cargo.toml`.

### 4.6 `UnreadyObject` and errors

Keep the behaviour of `UnreadyObject` (an object dropped before it's ready is discarded): it ends in `Slots::remove` or in dropping an occupied `Permit`. Error mapping stays: `Closed` → `PoolError::Closed`, `NoPermits` on a non-blocking get → `PoolError::Timeout(TimeoutType::Wait)`.

### 4.7 `Pool::status()`

Today: `available = size - users` if `users < size`, else `waiting = users - size`, where `users` counts tasks inside `get()` plus borrowed objects. In stage 6 `users` becomes `held + waiters.len()`, read from one locked snapshot, and the `users` atomic and `DropGuard` go away. Until stage 6 keep the `users` atomic as it is.

## 5. Stages (one commit each)

Each stage lists what to build and what must be true afterwards. Don't merge stages, so the maintainer can review them one by one.

### Stage 1: `Waiters<O>`

`src/waiters/mod.rs` as in 4.1, unused yet (`#[allow(dead_code)]` on its `mod` line in `lib.rs` with a comment, removed in stage 2).

**Done:** commit `d964e2d` on branch `feature/slots`. 60 tests (was 45). Model tests: `model_random` (new seeds on every run, prints the seed on failure, `DEADPOOL_TEST_SEED=<seed>` reruns it) and `model_exhaustive` (every sequence of 8 operations with up to three waiters). Mutations checked by hand, each makes tests fail: serving the queue from the tail, not updating the waker on re-poll, dropping a resolved outcome in `remove`, not fixing the `prev` link on unlink, not self-linking an unlinked node, and not updating the sentinel's `prev` in `push_back`.

Tests:
- Unit tests: FIFO, the right waker is returned, `poll` updates the waker, `remove` while queued (head, middle, tail), `remove` after resolve returns the outcome, nodes are reused, `resolve_front` on an empty queue panics.
- A structural check used by every test: forward and backward links agree, the queue contains exactly the `Waiting` nodes, the free list exactly the `Free` nodes, no node is in both lists, `len` is right.
- A randomized model test against a `VecDeque` reference (seeded xorshift, no new dependency): random `push_back` / `resolve_front` / `poll` / `remove`. Checks: queue order equals the reference, and every outcome reaches its waiter or is returned by `remove`, exactly once.

### Stage 2: `Slots<T>` on one lock, used by the pool

`src/managed/slots/mod.rs` as in 4.2, and `pool.rs` rewritten to use it (4.5). The semaphore and the `Slots { vec, size, max_size }` struct in `pool.rs` go away. Keep the `users` atomic (stage 6). Remove the `#[allow(dead_code)]` and its comment from the `mod waiters;` line in `lib.rs`.

Tests (unit tests in `src/managed/slots/tests.rs`, a child module like `src/waiters/tests.rs`, so `src/managed/slots/mod.rs` holds only the implementation; all without a runtime where possible; poll futures by hand with `Waker::noop()`):
- lease/release, `QueueMode` FIFO/LIFO pop, dropping an empty and an occupied permit, `vacate` + `pop`, `remove`.
- Shrink: empty pool, idle objects, leased slots, acquired slots, slots creating an object, shrink then grow while leased.
- `retain`, `close` (fails waiters, removes idle, later acquires fail).
- Hand-off: release hands the object to the first waiter; `remove` grants an empty slot to the first waiter; growing grants empty slots to waiters; the right task is woken.
- Cancellation: while queued; after the grant of an object (it goes to the next waiter or back to idle); after the grant of an empty slot.
- A stress test with tokio: e.g. 64 tasks on 8 threads, 3 objects, random cancellations (`timeout`). No object lost, duplicated or used twice at the same time.
- A randomized **model test**: random sequences of acquire / poll / cancel / try_acquire / release / remove / occupy / vacate / pop / resize / retain / close against a simple reference. Check all invariants of 3.2 after every step.
- Take over the regression tests of `tests/managed_resize.rs` from commit `9d72577` (`git show 9d72577:crates/deadpool/tests/managed_resize.rs`): shrinking a pool that isn't full (#504), growing after shrinking while objects are borrowed, a failed create while shrunk, objects created while shrunk don't push `size` above `max_size`. They must pass unchanged.
- All existing integration tests in `crates/deadpool/tests/` pass unchanged.

`CHANGELOG.md`: the #504 fix and related resize fixes, and that waiting no longer consumes tokio's coop budget (section 9).

### Stage 3: fairness and concurrency tests (tests only)

- **Fairness in the model test:** after every step, no task was served before one that was queued earlier, and no admission path succeeded while a task was queued.
- **`tests/managed_fairness.rs`:** FIFO order of 20 waiters through `Pool::get`; the same with some of them cancelled; a non-blocking `timeout_get` doesn't get the object that was just handed to a waiter. These must also pass on `main` (tokio's semaphore is FIFO too). Check that.
- **loom models** (section 7.3), at least:
  - release vs two waiters;
  - a waiter gives up while the object is released;
  - the same with a second waiter which must get the object;
  - a queued waiter replaces its waker while a release and a newcomer's `try_acquire` race (the newcomer must fail);
  - `resize(0)` vs release (disposed of exactly once);
  - `resize(2)` vs release vs a waiter;
  - `close` vs release vs a waiter (the waiter finishes; the object is disposed of exactly once).

  Each model ends by checking that no slot is held, nothing is queued and every object is idle.
- **Mutation check** (by hand, not committed). Each of these must make at least one test fail:
  - serve the queue from the tail;
  - drop the object on cancel after grant;
  - don't wake in `release`;
  - don't update the waker on re-poll;
  - in `Acquire::drop`, treat a granted waiter as still queued.

  Report the results in the handoff (or the PR description), not in the commit message.

### Stage 4: fast path

`timeout_get` calls `try_acquire` first and only builds the `Acquire` future (and the timeout) if that fails with `NoPermits`. It's a measurable win single-threaded (≈ 20 ns per `get()`). `try_acquire` already respects fairness, so this changes nothing semantically.

### Stage 5: box `ObjectInner`

Store `ObjectInner<M>` in a `Box` from creation on: `Object`, `UnreadyObject`, the idle queue and `Slots<Box<ObjectInner<M>>>`. It's moved by value about ten times per `get()` cycle today. Boxing once makes the cycle independent of the object size: 144 → 61 ns for a 128-byte object, 73 → 60 ns for `()`. About 15 changed lines, no API change. This is independent of the rest and could even land first.

### Stage 6: status from `Slots`, no `users` atomic

`SlotsStatus` gets `users = held + waiters.len()`. `Pool::status()` computes `available`/`waiting` with the same formulas from one snapshot. Remove the `users` atomic (two contended RMWs per cycle), `DropGuard` and its tests if nothing else uses them. Behaviour difference to document: `users` now also counts slots held for AOT work (stages 7–8).

**Stop here for the first review round.** Stages 1–6 are the replacement. Everything below builds on it.

### Stage 7: `creating` counter and `try_reserve` (AOT, part 1)

- Add `creating: usize` to `State`: acquired slots that hold no object. A slot enters `creating` when it's acquired without an idle object or granted empty. It leaves on `occupy` or when the permit is dropped.
- Invariant: `size + creating >= held`.
- `Slots::try_reserve() -> Option<Permit>`: acquire an empty slot for creating an object ahead of time. It succeeds only if `!closed && size + creating < max_size`. That implies a free slot and nobody queued, and it never takes an idle object.
- Model test: invariant checks for `creating`. loom: `try_reserve` vs a waiter vs release.

### Stage 8: ready and stale idle objects (AOT, part 2)

- Split `idle` into `stale` (returned by a user, must be recycled before reuse) and `ready` (recycled ahead of time, can be handed out as is). `ready` is `Option<Box<VecDeque<T>>>`, allocated on first use, so pools without AOT don't grow `State`.
- `acquire`/`try_acquire` prefer ready objects. `Permit::is_ready()` tells where the object came from, and `timeout_get` skips `recycle` for ready objects.
- `Slots::try_take_stale() -> Option<(Permit, T)>`: take the oldest stale object for recycling it ahead of time. Only while `held < max_size`, so never while anybody is queued.
- `Permit::put_ready(self, obj) -> Option<T>`: hand a recycled or newly created object back as ready. It goes to the first waiter (direct hand-off) or into `ready`.
- `resize` evicts stale objects first. `retain` and `close` cover both queues.
- Tests: ready preferred, `put_ready` hands to a waiter, cancel after grant keeps "ready", shrink evicts stale first, `put_ready` after shrink. loom: `try_take_stale` + `put_ready` vs waiter vs release.

AOT itself (who calls `try_reserve`/`try_take_stale`, when, on which runtime) is **not** part of this plan.

### Stage 9 (optional, separate review): performance under heavy contention

Only if the maintainer wants it after stages 1–8. Measured gains appear **only** in the zero-hold-time microbenchmark with more tasks than slots on a many-core machine. The realistic benchmark showed no difference (section 8).

- **9a, per-waiter signal:** each waiter gets an `Arc<Signal>` (a small `Mutex<NodeState>`), shared between the queue node and the `Acquire` future. The releaser writes the grant there under the state lock and frees the node right away. The woken task picks up its grant by locking only its own signal, not the shared state: that's 2 instead of 4 shared-lock acquisitions per waiting `get()`. Signals are reused through free nodes (`Arc::get_mut`), so the steady state doesn't allocate. Lock order: state before signal, documented. `Acquire::drop` must re-check under the state lock whether it's still queued.
- **9b, queued hint:** an `AtomicBool` "tasks are queued", written only in the lock guard's `Drop` and only on change, read `Relaxed` by `timeout_get` to skip `try_acquire` when it would fail anyway. It's only a hint; fairness never depends on it. It must not share the mutex's cache line.

Measured on a 48-thread EPYC, zero hold time, 32 slots / 128 tasks: without 9a/9b −18 % vs the semaphore version, with them +11 %.

## 6. What to take from where

- `main`: the starting point.
- Commit `9d72577` (branch `managed-slots`): **only** the regression tests in `tests/managed_resize.rs` and the CHANGELOG wording for the resize fixes. Not its `slots.rs`.
- `plans/deadpool-slots-plan/` (old patches `0001`–`0018`): an earlier implementation of this design. **Don't copy from it.** The point of this rebuild is clean code written against this plan, with the old code as an independent cross-check afterwards. If you're stuck on a specific question, read the relevant part, then write your own version.

## 7. Verification

### 7.1 Every commit

```sh
cd crates/deadpool
cargo fmt --check
cargo clippy --all-targets --features rt_tokio_1   # no warnings
cargo test --features rt_tokio_1,rt_async-std_1,rt_smol_2,serde
cargo +1.85 check --all-features                    # MSRV (lib only; criterion needs 1.86 for --all-targets)
```

### 7.2 Test counts

`main` has 45 tests in this crate with these features (unit, integration and doc tests together, as summed over the `test result` lines). Report the count per stage in the handoff, not in the commit message.

### 7.3 loom

- `slots/mod.rs` imports `Arc`, `Mutex`, `MutexGuard` (and `AtomicBool` in stage 9b) from `loom::sync` under `cfg(all(test, deadpool_loom))`, otherwise from `std::sync`. Nothing else changes for loom.
- Use the custom cfg name `deadpool_loom`, **not** `loom`: tokio has its own `cfg(loom)` code paths that don't build outside tokio.
- `Cargo.toml`:

  ```toml
  [target.'cfg(deadpool_loom)'.dev-dependencies]
  loom = { version = "0.7", features = ["futures"] }   # `futures` for loom::future::block_on

  [lints.rust]
  unexpected_cfgs = { level = "warn", check-cfg = ["cfg(deadpool_loom)"] }
  ```

- Run: `RUSTFLAGS="--cfg deadpool_loom" cargo test --release --lib loom`. Set the default preemption bound in the test helper (`loom::model::Builder`, `preemption_bound = Some(3)` unless `LOOM_MAX_PREEMPTIONS` is set). Bound 3 runs in well under a second, 8 in under a minute. Run 8 once per stage.
- `Waker::noop()` works inside loom models for "poll once and drop".

### 7.4 Benchmarks (after stage 6 and after stage 8, optional after 9)

The sibling checkout `../async-pool-benchmark` has two modes:

- **Overhead** (`async-pool-benchmark` with zero hold time): pool overhead under maximal contention.
- **Realistic** (`async-pool-benchmark realistic <impl>`): open-loop Poisson load, held objects, latency percentiles and FIFO violations. Not committed yet; it's in that repository's working tree.

Point its `deadpool_next` dependency at this branch.

- Run multi-threaded benchmarks on the quiet server (`kronos`, AMD EPYC 7443, 48 threads), not on the shared workstation.
  - Build on the workstation without `target-cpu=native` and copy the binary over: there's no Rust toolchain on kronos.
  - Build plotters with `default-features = false, features = ["svg_backend", "all_elements", "all_series"]`: kronos has no fontconfig.
- Interleave variants in rounds, and compare variants only within one run: the same build moves by up to 5 % between runs.

Reference numbers of the earlier implementation, to compare against. Median ops/s relative to the semaphore-based `Slots` of `9d72577` with the same benchmark, kronos, pool size / tasks:

| | 1/1 | 32/32 | 8/32 | 32/128 |
|---|---|---|---|---|
| stages 1–8 | ≈ +160 % | ≈ +11 % | ≈ −5 % | ≈ −18 % |
| + 9a + 9b | ≈ +165 % | ≈ +11 % | ≈ +18 % | ≈ +11 % |

Single-threaded `get()` + drop: ≈ 75 ns (0.13.1 ≈ 120 ns, `9d72577` ≈ 124 ns).

## 8. Lessons learned (don't repeat)

| Idea | Result | Why it's out |
|---|---|---|
| Keep a semaphore next to the mutex | Two sources of truth. Waking under the lock is slow (−10 to −40 %); adding permits after unlocking reopens the #504 race | The reason for this rebuild |
| Pop the idle object in a second critical section after acquiring | Extra lock round trip, and the object sits in `idle` where a newcomer could take it | Take it in the same critical section |
| Spin with `try_lock` before sleeping | +18 % at 32/128 in the microbenchmark | Tuned to one CPU; burns CPU on busy servers; no gain under realistic load. Maintainer decision: no user-space spinning |
| `parking_lot::Mutex` | 4× slower at 32/32 on the EPYC, timeouts at 32/128 | Worse and an extra dependency |
| `#[repr(align(64))]` on `Slots` | Within noise | No effect |
| Hint atomic in the same cache line as the mutex word | Slower | Readers of the hint pull the contended line |
| "Poll the `Acquire` future once" as the fast path | +10 ns on every uncontended `get()` | Superseded by 9b |
| Deliver the grant after unlocking (an `Abandoned` waiter state) | +23 % at 32/128 in the microbenchmark, 0 under realistic load; correct under loom | Deferred: a fifth waiter state and a hand-off across the unlock for no realistic gain |
| `u32` instead of `usize` for counters and keys | Small | Micro-optimization; not needed |
| Under heavy contention ~80 % of CPU time is the kernel's futex hash-bucket lock | | Lock acquisitions per operation matter; critical section length hardly does |
| Shrink `Waiters`' node `Vec` after a load spike (reset when no waiter is left, or a watermark that keeps high indices out of reuse until they can be truncated) | Not built | Deadpool targets high-load applications, where the nodes keep being reused. Keeping the peak's memory (about 40 bytes per node) is accepted. A limit on waiting tasks (section 10) bounds it for those who need that |

## 9. Behaviour changes to document (CHANGELOG)

- Waiting for and taking a slot no longer consumes tokio's cooperative scheduling budget. A task looping over `get()` and drop with no other await point won't yield automatically. Any socket, channel or timer in the loop still forces the yield. Recommendation: mention it, don't add `consume_budget`.
- An object handed to a waiter is in transit until that task runs. `retain` doesn't see it and `resize` can't evict it; it's disposed of on return if the pool is too small by then.
- `Pool::is_closed()` takes a lock (it was an atomic load).
- The #504 resize fixes (from `9d72577`'s message).

## 10. Follow-ups the design must keep possible

None of these is part of this plan, and none of them needs to be built. The rebuild must just not make them harder. The bullet points under each issue are the concrete requirements on stages 1–8.

### #468: wait until every object is gone (deadpool-sqlite "database is locked")

`SyncWrapper::drop` in `deadpool-sync` closes the connection with `spawn_blocking_background`, fire and forget. A new pool on the same file can race with the old connection still being open. A fix needs (a) a way to wait until all objects are back and disposed of, and (b) async disposal: something like `Manager::destroy(obj) -> impl Future` and an `async fn close()` on `SyncWrapper`. One possible shape is `pool.close().await`: the closing task waits for "closed and `size == 0`". Objects returned after closing are handed to it (direct hand-off, like a waiter receiving an object), and it destroys them asynchronously.

- Keep `Waiters<O>` generic over its outcome and free of slot logic, so a second queue with another wait condition (e.g. "drained") can live in the same `State`.
- Make `size` exact at all times: every place where an object leaves the pool decrements it in the same critical section.

### #336: keep track of all objects (split `Object` into exclusive and shared part)

The idea: the exclusive part is the connection (`Send`, `&mut` only for the holder). The shared part is an `Arc<Shared>` (`Send + Sync`: metrics, statement cache handle, id) that anyone can reach through the pool, e.g. to clear all statement caches or to show metrics of objects in use, without `Arc<Mutex<...>>` around the connection. The pool keeps a registry of the shared parts.

- Every object enters the pool only through `Permit::occupy` and leaves only through `Slots` operations (`remove`, `vacate`, `release` returning `Some`, eviction in `occupy`/`resize`, `retain`, `close`). No code in `pool.rs` changes `size` or holds objects past `Slots`. Then a registry inside the locked state can later get the invariant "an object is in the registry exactly when it counts in `size`", checked by the model test and loom.
- Cost to keep in mind for later: one `Arc` per *created* object, nothing per `get()`.

### #196: shared objects (one connection for many workers, e.g. `tokio_postgres` pipelining)

To be built as a layer on top of the pool (`SharedPool`), not inside `Slots`: `Slots` stays "one slot, one object, one owner". `get_shared()` returns a `SharedObject` (only `Deref`, `T: Sync`) backed by `Arc<Object>`. It joins a shared object below `max_users_per_object`, or takes a fresh object from the pool (waiting FIFO like everybody else). The last share hands the `Object` back via `Arc::into_inner`, exactly once. Starvation rule: while exclusive tasks are queued, shared objects accept no new users, so they drain and go back to the waiting transaction.

- `Pool::status()` (stage 6) must give an exact `waiting` count from one locked snapshot. `SharedPool` relies on it for the starvation rule. A cheap `has_waiters()` (stage 9b) would make the check nearly free but isn't required.
- `Object` must stay usable as the backing of a shared wrapper: no `!Sync` additions to `Object<M>` itself when `M::Type: Sync`.

### Backlog: limit on waiting tasks ("max waiting")

Backpressure: once `max_waiting` tasks are queued, the next `get()` fails immediately instead of queueing with no chance of being served in time. Default unlimited. When set, `Waiters` can preallocate its nodes (`Vec::with_capacity`), which also bounds the memory a load spike leaves behind.

Not part of this rebuild, because it changes the public API: `PoolConfig` has public fields and isn't `#[non_exhaustive]`, so a new field breaks struct literals, including the configs of the `deadpool-*` crates. Do it with the next breaking release (0.14), or together with the rebuild if that turns out to need one anyway.

Open: the name (not "max users": `status()` already uses "users" for held slots plus waiters), and the error: `PoolError::Timeout(TimeoutType::Wait)` like a non-blocking `get()`, or a new variant.

- The check is one comparison before `push_back` in `Acquire`: `waiters.len() >= max_waiting`. Nothing in stages 1–8 may make it harder.

## 11. Open decisions for the maintainer

- **Name:** `Slots` (recommended; `Permit` = an acquired slot, and the docs define the slot model) or another name (`PoolState`, `Inventory`, ...). Settle it before stage 2; renaming later is mechanical.
- Whether stage 9 is wanted at all, and whether the deferred "deliver after unlock" is revisited later.
- Which of the follow-ups in section 10 (#468, #336, #196) to design next, and in which order.
- Whether `Waiters` should later be shared with the `unmanaged` pool (still on tokio's semaphore) or extracted into a crate. It already lives at the crate root for this (4.1), so sharing it needs no move, only widening its cfg in `lib.rs` to `any(feature = "managed", feature = "unmanaged")`. The unmanaged pool would build its own small state on it, not reuse `Slots`. For a separate crate, the closest existing one is `flag-bearer` (a generic fair semaphore with user-defined state); look at it first.
