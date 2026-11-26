//! FIFO queue of waiting tasks.

use std::{fmt, mem, num::NonZeroUsize, task::Waker};

/// Index of the sentinel node.
const SENTINEL: usize = 0;

/// FIFO queue of tasks waiting for an outcome `O`.
///
/// The owner serves the first waiter with [`Self::resolve_front`]. The
/// waiter picks up the outcome with [`Self::poll`], or gives up with
/// [`Self::remove`].
//
// Invariants, checked by `check` in the tests:
// - Only node 0 is the `Sentinel`.
// - The ring through the sentinel holds exactly the `Waiting` nodes, in
//   queue order, and `prev` mirrors `next`.
// - The free list holds exactly the `Free` nodes.
// - Nodes outside the ring link to themselves.
// - `len` is the number of `Waiting` nodes.
pub(crate) struct Waiters<O> {
    /// Nodes link by index. Node 0 is the sentinel: the queue is a circular
    /// list through it (its `next` is the first waiter, its `prev` the last),
    /// so linking and unlinking need no special cases for the ends.
    ///
    /// Never shrinks, because keys are indices. Nodes are reused, so the
    /// steady state doesn't allocate.
    ///
    /// Links are plain `usize`, since they may point to the sentinel. Indices
    /// that never do (keys, the free list) are `NonZeroUsize`.
    nodes: Vec<Node<O>>,
    /// Head of the free list, linked through `NodeState::Free`.
    free: Option<NonZeroUsize>,
    /// Number of queued waiters.
    len: usize,
}

struct Node<O> {
    state: NodeState<O>,
    /// Neighbours in the queue; the node itself while not queued.
    prev: usize,
    next: usize,
}

enum NodeState<O> {
    Sentinel,
    Free {
        next: Option<NonZeroUsize>,
    },
    Waiting(Waker),
    /// Served; the outcome wasn't picked up yet.
    Resolved(O),
}

/// Identifies a waiter.
///
/// Consumed by [`Waiters::poll`] (once resolved) and [`Waiters::remove`], so
/// it can't outlive its node. Never 0, so `Option<Key>` needs no extra space.
#[must_use = "a dropped key leaks its node and outcome; call `Waiters::remove`"]
pub(crate) struct Key(NonZeroUsize);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Key").field(&self.0).finish()
    }
}

impl<O> fmt::Debug for Waiters<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Waiters")
            .field("len", &self.len)
            .field("nodes", &self.nodes.len())
            .finish()
    }
}

impl<O> Default for Waiters<O> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O> Waiters<O> {
    pub(crate) fn new() -> Self {
        let sentinel = Node {
            state: NodeState::Sentinel,
            prev: SENTINEL,
            next: SENTINEL,
        };
        Self {
            nodes: vec![sentinel],
            free: None,
            len: 0,
        }
    }

    /// Queues a waiter at the back.
    pub(crate) fn push_back(&mut self, waker: Waker) -> Key {
        let index = self.alloc(NodeState::Waiting(waker));
        let i = index.get();
        let last = self.nodes[SENTINEL].prev;
        self.nodes[i].prev = last;
        self.nodes[i].next = SENTINEL;
        self.nodes[last].next = i;
        self.nodes[SENTINEL].prev = i;
        self.len += 1;
        Key(index)
    }

    /// Returns `true` if nobody is queued. Resolved waiters don't count.
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of queued waiters. Resolved waiters don't count.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Serves the first waiter and returns its waker, to be woken after
    /// unlocking.
    ///
    /// # Panics
    ///
    /// If the queue is empty, rather than dropping an outcome which might
    /// carry an object.
    pub(crate) fn resolve_front(&mut self, outcome: O) -> Waker {
        let first = self.nodes[SENTINEL].next;
        assert!(
            first != SENTINEL,
            "Waiters::resolve_front on an empty queue"
        );
        self.unlink(first);
        match mem::replace(&mut self.nodes[first].state, NodeState::Resolved(outcome)) {
            NodeState::Waiting(waker) => waker,
            _ => unreachable!("queued node is not waiting"),
        }
    }

    /// Returns the outcome once resolved. Until then, returns the key and
    /// stores `waker` if it differs, so a re-poll with a new waker isn't a
    /// lost wake-up.
    pub(crate) fn poll(&mut self, key: Key, waker: &Waker) -> Result<O, Key> {
        match &mut self.nodes[key.0.get()].state {
            NodeState::Waiting(stored) => {
                if !stored.will_wake(waker) {
                    stored.clone_from(waker);
                }
                Err(key)
            }
            NodeState::Resolved(_) => Ok(self.take_resolved(key.0)),
            _ => unreachable!("key of a node without waiter"),
        }
    }

    /// Removes a waiter which gives up. Returns its outcome if it was
    /// already resolved; the caller must pass it on, not drop it.
    pub(crate) fn remove(&mut self, key: Key) -> Option<O> {
        match self.nodes[key.0.get()].state {
            NodeState::Waiting(_) => {
                self.unlink(key.0.get());
                let _ = self.release(key.0);
                None
            }
            NodeState::Resolved(_) => Some(self.take_resolved(key.0)),
            _ => unreachable!("key of a node without waiter"),
        }
    }

    /// Takes a free node, or adds one, with `state`. Not linked into the
    /// queue.
    fn alloc(&mut self, state: NodeState<O>) -> NonZeroUsize {
        let Some(index) = self.free else {
            let index = NonZeroUsize::new(self.nodes.len()).expect("sentinel missing");
            self.nodes.push(Node {
                state,
                prev: index.get(),
                next: index.get(),
            });
            return index;
        };
        let node = &mut self.nodes[index.get()];
        let NodeState::Free { next } = node.state else {
            unreachable!("node in the free list is not free");
        };
        self.free = next;
        node.state = state;
        index
    }

    /// Frees an unlinked node and returns its previous state.
    fn release(&mut self, index: NonZeroUsize) -> NodeState<O> {
        let node = &mut self.nodes[index.get()];
        debug_assert!(node.prev == index.get() && node.next == index.get());
        let free = NodeState::Free { next: self.free };
        self.free = Some(index);
        mem::replace(&mut node.state, free)
    }

    fn take_resolved(&mut self, index: NonZeroUsize) -> O {
        match self.release(index) {
            NodeState::Resolved(outcome) => outcome,
            _ => unreachable!("node is not resolved"),
        }
    }

    /// Unlinks a queued node and links it to itself.
    fn unlink(&mut self, i: usize) {
        debug_assert!(i != SENTINEL);
        let (prev, next) = (self.nodes[i].prev, self.nodes[i].next);
        self.nodes[prev].next = next;
        self.nodes[next].prev = prev;
        self.nodes[i].prev = i;
        self.nodes[i].next = i;
        self.len -= 1;
    }
}

#[cfg(test)]
mod tests;
