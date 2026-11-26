use std::{
    collections::{VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Wake, Waker},
};

use super::{Key, NodeState, SENTINEL, Waiters};

impl<O> Waiters<O> {
    /// Checks the invariants listed at `Waiters`.
    fn check(&self) {
        let n = self.nodes.len();
        assert!(matches!(self.nodes[SENTINEL].state, NodeState::Sentinel));

        // Walk the queue forward from the sentinel back to it, checking the
        // backward links on the way.
        let mut in_queue = vec![false; n];
        let mut count = 0;
        let mut i = SENTINEL;
        loop {
            let next = self.nodes[i].next;
            assert_eq!(self.nodes[next].prev, i, "broken prev link at {next}");
            if next == SENTINEL {
                break;
            }
            assert!(!in_queue[next], "queue doesn't return to the sentinel");
            in_queue[next] = true;
            assert!(matches!(self.nodes[next].state, NodeState::Waiting(_)));
            count += 1;
            i = next;
        }
        assert_eq!(self.len, count, "len doesn't match the queue");

        // Walk the free list.
        let mut in_free = vec![false; n];
        let mut index = self.free;
        while let Some(i) = index {
            let i = i.get();
            assert!(!in_free[i], "cycle in the free list at {i}");
            in_free[i] = true;
            let NodeState::Free { next } = self.nodes[i].state else {
                panic!("node {i} in the free list is not free");
            };
            index = next;
        }

        // Every node's state matches the list it's in.
        for (i, node) in self.nodes.iter().enumerate().skip(1) {
            match node.state {
                NodeState::Sentinel => panic!("second sentinel at {i}"),
                NodeState::Waiting(_) => assert!(in_queue[i], "waiting {i} not queued"),
                NodeState::Free { .. } => assert!(in_free[i], "free {i} not in free list"),
                NodeState::Resolved(_) => {}
            }
            if !matches!(node.state, NodeState::Waiting(_)) {
                assert_eq!((node.prev, node.next), (i, i), "{i} not self-linked");
            }
        }
    }

    /// Returns the node indices of the queue, front to back.
    fn queued(&self) -> Vec<usize> {
        let mut result = Vec::new();
        let mut i = self.nodes[SENTINEL].next;
        while i != SENTINEL {
            result.push(i);
            i = self.nodes[i].next;
        }
        result
    }
}

/// Counts how often a waker was woken.
#[derive(Default)]
struct Flag(AtomicUsize);

impl Flag {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let _ = self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn waker() -> (Arc<Flag>, Waker) {
    let flag = Arc::new(Flag::default());
    let waker = Waker::from(flag.clone());
    (flag, waker)
}

fn push(w: &mut Waiters<u32>) -> (Arc<Flag>, Key) {
    let (flag, waker) = waker();
    let key = w.push_back(waker);
    w.check();
    (flag, key)
}

/// Resolves the front with `outcome` and wakes the returned waker.
fn resolve(w: &mut Waiters<u32>, outcome: u32) {
    w.resolve_front(outcome).wake();
    w.check();
}

/// Polls a waiter which must have been resolved with `outcome`.
fn expect_ready(w: &mut Waiters<u32>, key: Key, outcome: u32) {
    match w.poll(key, Waker::noop()) {
        Ok(o) => assert_eq!(o, outcome),
        Err(key) => panic!("{key:?} still queued"),
    }
    w.check();
}

/// Polls a waiter which must still be queued, with `waker`.
fn expect_pending(w: &mut Waiters<u32>, key: Key, waker: &Waker) -> Key {
    let key = w.poll(key, waker).expect_err("resolved unexpectedly");
    w.check();
    key
}

#[test]
fn fifo() {
    let mut w = Waiters::new();
    let (f0, k0) = push(&mut w);
    let (f1, k1) = push(&mut w);
    let (f2, k2) = push(&mut w);
    assert_eq!(w.len(), 3);

    resolve(&mut w, 10);
    assert_eq!((f0.count(), f1.count(), f2.count()), (1, 0, 0));
    resolve(&mut w, 11);
    assert_eq!((f0.count(), f1.count(), f2.count()), (1, 1, 0));
    resolve(&mut w, 12);
    assert_eq!((f0.count(), f1.count(), f2.count()), (1, 1, 1));
    assert!(w.is_empty());

    // Pick up the outcomes in another order than they were resolved.
    expect_ready(&mut w, k2, 12);
    expect_ready(&mut w, k0, 10);
    expect_ready(&mut w, k1, 11);
}

#[test]
fn resolved_waiter_is_not_queued() {
    let mut w = Waiters::new();
    let (_, k0) = push(&mut w);
    let (_, k1) = push(&mut w);
    resolve(&mut w, 10);
    assert_eq!(w.len(), 1);
    assert!(!w.is_empty());
    resolve(&mut w, 11);
    assert_eq!(w.len(), 0);
    assert!(w.is_empty());
    expect_ready(&mut w, k0, 10);
    expect_ready(&mut w, k1, 11);
}

#[test]
fn poll_while_queued() {
    let mut w = Waiters::new();
    let (f0, waker0) = waker();
    let k0 = w.push_back(waker0.clone());
    let k0 = expect_pending(&mut w, k0, &waker0);
    let k0 = expect_pending(&mut w, k0, &waker0);
    resolve(&mut w, 10);
    assert_eq!(f0.count(), 1);
    expect_ready(&mut w, k0, 10);
}

#[test]
fn poll_updates_waker() {
    let mut w = Waiters::new();
    let (f_old, k0) = push(&mut w);
    let (f_new, waker_new) = waker();
    let k0 = expect_pending(&mut w, k0, &waker_new);
    resolve(&mut w, 10);
    assert_eq!(f_old.count(), 0, "old waker woken");
    assert_eq!(f_new.count(), 1, "new waker not woken");
    expect_ready(&mut w, k0, 10);
}

/// Queues five waiters, removes the one at `position` and checks that
/// the remaining four are served in order.
fn remove_queued_at(position: usize) {
    let mut w = Waiters::new();
    let mut waiters: Vec<_> = (0..5).map(|_| push(&mut w)).collect();
    let (flag, key) = waiters.remove(position);
    assert_eq!(w.remove(key), None);
    w.check();
    assert_eq!(w.len(), 4);

    for i in 0..4 {
        resolve(&mut w, i);
    }
    assert!(w.is_empty());
    assert_eq!(flag.count(), 0, "removed waiter woken");
    for (i, (flag, key)) in waiters.into_iter().enumerate() {
        assert_eq!(flag.count(), 1);
        expect_ready(&mut w, key, i as u32);
    }
}

#[test]
fn remove_queued_head() {
    remove_queued_at(0);
}

#[test]
fn remove_queued_middle() {
    remove_queued_at(2);
}

#[test]
fn remove_queued_tail() {
    remove_queued_at(4);
}

#[test]
fn remove_only_waiter() {
    let mut w = Waiters::new();
    let (_, k0) = push(&mut w);
    assert_eq!(w.remove(k0), None);
    w.check();
    assert!(w.is_empty());
    // The queue is usable afterwards.
    let (_, k1) = push(&mut w);
    resolve(&mut w, 10);
    expect_ready(&mut w, k1, 10);
}

#[test]
fn remove_after_resolve_returns_outcome() {
    let mut w = Waiters::new();
    let (_, k0) = push(&mut w);
    let (_, k1) = push(&mut w);
    resolve(&mut w, 10);
    assert_eq!(w.remove(k0), Some(10));
    w.check();
    // The next waiter is unaffected.
    assert_eq!(w.len(), 1);
    resolve(&mut w, 11);
    expect_ready(&mut w, k1, 11);
}

#[test]
fn nodes_are_reused() {
    // Nodes are freed by all three ways a waiter ends: picking up its
    // outcome, giving up while queued, and giving up after resolve.
    let mut w = Waiters::new();
    for i in 0..100 {
        let (_, a) = push(&mut w);
        let (_, b) = push(&mut w);
        resolve(&mut w, i);
        if i % 2 == 0 {
            expect_ready(&mut w, a, i);
        } else {
            assert_eq!(w.remove(a), Some(i));
            w.check();
        }
        assert_eq!(w.remove(b), None);
        w.check();
        assert_eq!(w.nodes.len(), 3, "nodes not reused (plus sentinel)");
    }
    assert!(w.is_empty());
}

#[test]
fn freed_node_is_reused_first() {
    let mut w = Waiters::new();
    let (_, k0) = push(&mut w);
    let index = k0.0;
    assert_eq!(w.remove(k0), None);
    let (_, k1) = push(&mut w);
    assert_eq!(k1.0, index);
    assert_eq!(w.nodes.len(), 2, "sentinel and one node");
    assert_eq!(w.remove(k1), None);
    w.check();
}

#[test]
#[should_panic(expected = "empty queue")]
fn resolve_front_on_empty_queue_panics() {
    let mut w = Waiters::<u32>::new();
    let _ = w.resolve_front(10);
}

#[test]
#[should_panic(expected = "empty queue")]
fn resolve_front_after_all_resolved_panics() {
    let mut w = Waiters::<u32>::new();
    let (_, k0) = push(&mut w);
    resolve(&mut w, 10);
    // Keep the key alive: the node is resolved, not queued.
    let _k0 = k0;
    let _ = w.resolve_front(11);
}

/// xorshift, to avoid a dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A waiting task of the model test.
struct Task {
    id: usize,
    key: Option<Key>,
    /// Node index of the key, to compare the queue order.
    index: usize,
    /// Flag of the waker the queue should currently hold.
    flag: Arc<Flag>,
    /// The outcome it was resolved with, if any.
    resolved: Option<u32>,
}

/// An operation of the model test. Tasks are addressed by their
/// position in `Model::tasks`.
#[derive(Clone, Copy, Debug)]
enum Op {
    Push,
    Resolve,
    /// Poll a task. With `new_waker`, poll it with another waker than
    /// last time, otherwise with the same one.
    Poll {
        task: usize,
        new_waker: bool,
    },
    Remove {
        task: usize,
    },
}

/// `Waiters` next to a `VecDeque` reference, checked after every
/// operation.
struct Model {
    w: Waiters<u32>,
    /// Queued task ids, front to back.
    reference: VecDeque<usize>,
    /// Live tasks: queued, or resolved but not picked up.
    tasks: Vec<Task>,
    /// Flags of all wakers ever created, including replaced ones.
    all_flags: Vec<Arc<Flag>>,
    next_id: usize,
    next_outcome: u32,
    sent: Vec<u32>,
    received: Vec<u32>,
    /// Most live tasks at the same time so far.
    peak: usize,
}

impl Model {
    fn new() -> Self {
        Self {
            w: Waiters::new(),
            reference: VecDeque::new(),
            tasks: Vec::new(),
            all_flags: Vec::new(),
            next_id: 0,
            next_outcome: 0,
            sent: Vec::new(),
            received: Vec::new(),
            peak: 0,
        }
    }

    /// All operations possible now. A resolved task is only polled with
    /// its old waker; a new one would repeat the same sequence.
    fn ops(&self, max_tasks: usize) -> Vec<Op> {
        let mut ops = Vec::new();
        if self.tasks.len() < max_tasks {
            ops.push(Op::Push);
        }
        if !self.reference.is_empty() {
            ops.push(Op::Resolve);
        }
        for (task, t) in self.tasks.iter().enumerate() {
            ops.push(Op::Poll {
                task,
                new_waker: false,
            });
            if t.resolved.is_none() {
                ops.push(Op::Poll {
                    task,
                    new_waker: true,
                });
            }
            ops.push(Op::Remove { task });
        }
        ops
    }

    /// A random operation, or `None` if the drawn one isn't possible.
    fn random_op(&self, rng: &mut Rng) -> Option<Op> {
        let tasks = self.tasks.len();
        match rng.below(10) {
            0..=2 => Some(Op::Push),
            3..=5 => (!self.reference.is_empty()).then_some(Op::Resolve),
            6..=7 => (tasks > 0).then(|| Op::Poll {
                task: rng.below(tasks),
                new_waker: rng.below(2) == 0,
            }),
            _ => (tasks > 0).then(|| Op::Remove {
                task: rng.below(tasks),
            }),
        }
    }

    fn total_wakes(&self) -> usize {
        self.all_flags.iter().map(|flag| flag.count()).sum()
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Push => {
                let (flag, waker) = waker();
                self.all_flags.push(flag.clone());
                let key = self.w.push_back(waker);
                self.reference.push_back(self.next_id);
                self.tasks.push(Task {
                    id: self.next_id,
                    index: key.0.get(),
                    key: Some(key),
                    flag,
                    resolved: None,
                });
                self.next_id += 1;
            }
            Op::Resolve => {
                let id = self.reference.pop_front().expect("resolve on empty");
                let outcome = self.next_outcome;
                self.next_outcome += 1;
                self.sent.push(outcome);
                let before_all = self.total_wakes();
                let task = self.tasks.iter_mut().find(|t| t.id == id).unwrap();
                task.resolved = Some(outcome);
                let before = task.flag.count();
                self.w.resolve_front(outcome).wake();
                assert_eq!(task.flag.count(), before + 1, "wrong waker");
                assert_eq!(self.total_wakes(), before_all + 1, "extra wake");
            }
            Op::Poll { task, new_waker } => {
                let (flag, waker) = if new_waker {
                    let (flag, waker) = waker();
                    self.all_flags.push(flag.clone());
                    (flag, waker)
                } else {
                    let flag = self.tasks[task].flag.clone();
                    (flag.clone(), Waker::from(flag))
                };
                let t = &mut self.tasks[task];
                match (self.w.poll(t.key.take().unwrap(), &waker), t.resolved) {
                    (Ok(outcome), Some(expected)) => {
                        assert_eq!(outcome, expected);
                        self.received.push(outcome);
                        let _ = self.tasks.swap_remove(task);
                    }
                    (Err(key), None) => {
                        t.key = Some(key);
                        t.flag = flag;
                    }
                    (result, expected) => {
                        panic!("poll returned {result:?}, expected {expected:?}")
                    }
                }
            }
            Op::Remove { task } => {
                let t = self.tasks.swap_remove(task);
                let outcome = self.w.remove(t.key.unwrap());
                assert_eq!(outcome, t.resolved);
                match outcome {
                    Some(outcome) => self.received.push(outcome),
                    None => self.reference.retain(|&id| id != t.id),
                }
            }
        }

        self.w.check();
        let expected_order: Vec<usize> = self
            .reference
            .iter()
            .map(|id| self.tasks.iter().find(|t| t.id == *id).unwrap().index)
            .collect();
        assert_eq!(self.w.queued(), expected_order, "queue order");
        assert_eq!(self.w.len(), self.reference.len());
        assert_eq!(self.w.is_empty(), self.reference.is_empty());
        self.peak = self.peak.max(self.tasks.len());
        assert!(self.w.nodes.len() <= self.peak + 1, "nodes not reused");
    }

    /// Removes all tasks and checks every outcome arrived exactly once.
    fn finish(mut self) {
        while !self.tasks.is_empty() {
            self.apply(Op::Remove { task: 0 });
        }
        assert!(self.w.is_empty());
        self.received.sort_unstable();
        assert_eq!(self.sent, self.received, "outcomes lost or duplicated");
    }
}

/// Environment variable to rerun `model_random` with one given seed.
const SEED_VAR: &str = "DEADPOOL_TEST_SEED";

/// Prints the seed if `model_random` fails.
struct PrintSeedOnPanic(u64);

impl Drop for PrintSeedOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "model_random failed with seed {seed}. Reproduce with:\n  \
                 {SEED_VAR}={seed} cargo test --lib waiters::tests::model_random",
                seed = self.0,
            );
        }
    }
}

/// New seeds on every run. A failure prints its seed; rerun it with
/// `DEADPOOL_TEST_SEED=<seed>`.
#[test]
fn model_random() {
    let seeds: Vec<u64> = match std::env::var(SEED_VAR) {
        Ok(seed) => vec![seed.parse().expect("DEADPOOL_TEST_SEED is not a u64")],
        Err(_) => {
            // `RandomState` is seeded randomly per process; this avoids
            // a dependency for a random number.
            let base = RandomState::new().hash_one(0u8);
            (0..500).map(|i| base.wrapping_add(i)).collect()
        }
    };
    for seed in seeds {
        let _guard = PrintSeedOnPanic(seed);
        let mut rng = Rng::new(seed);
        let mut model = Model::new();
        for _ in 0..400 {
            if let Some(op) = model.random_op(&mut rng) {
                model.apply(op);
            }
        }
        model.finish();
    }
}

/// Runs every sequence of `depth` operations with at most `max_tasks`
/// live tasks, replaying each from a new `Model`. Returns their number.
fn exhaustive(prefix: &mut Vec<Op>, depth: usize, max_tasks: usize) -> usize {
    let mut model = Model::new();
    for &op in prefix.iter() {
        model.apply(op);
    }
    if prefix.len() == depth {
        model.finish();
        return 1;
    }
    let mut count = 0;
    for op in model.ops(max_tasks) {
        prefix.push(op);
        count += exhaustive(prefix, depth, max_tasks);
        let _ = prefix.pop();
    }
    count
}

/// Depth 8 takes about 1.5 s in a debug build, 9 already 12 s.
#[test]
fn model_exhaustive() {
    const DEPTH: usize = 8;
    let count = exhaustive(&mut Vec::new(), DEPTH, 3);
    assert!(count > 0);
}
