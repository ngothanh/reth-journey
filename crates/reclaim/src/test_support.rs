//! Objects shared by the unit tests and the loom models.

use concurrent_utils::sync::{AtomicUsize, Ordering};
use crate::{Domain, Executor, Job, Retirable, RetireLink, Tick};
use std::cell;

#[cfg(loom)]
pub(crate) use loom::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
#[cfg(not(loom))]
pub(crate) use std::sync::Arc;
use std::sync::{Mutex, Weak};
use std::time::Duration;

/// A `max_round_interval` no test lasts: rounds then come only from the count. (Not the
/// default 2 s: under Miri, 1000 retires take longer than that, and a time round fired early.)
pub(crate) const NEVER: Duration = Duration::from_secs(3_600);

/// The default settings, with no time rounds during a test.
pub(crate) fn no_time_rounds() -> crate::ReclaimConfig {
    crate::ReclaimConfig {
        max_round_interval: NEVER,
        ..crate::ReclaimConfig::DEFAULT
    }
}

/// A round every `n` retires on one thread (a count round), and none because of time.
/// `n` should be a multiple of `local_count_batch_size` (20): rounds can only start when a
/// thread adds its local count to the shared one.
pub(crate) fn a_round_every(n: usize) -> crate::ReclaimConfig {
    crate::ReclaimConfig {
        round_threshold: n,
        max_round_interval: NEVER,
        ..crate::ReclaimConfig::DEFAULT
    }
}

pub(crate) struct ChainNode {
    pub(crate) link: RetireLink,
    pub(crate) child: *mut ChainNode,
    pub(crate) drops: Arc<AtomicUsize>,
    pub(crate) domain: Domain<FreeAll>,
}

/// Plays the role of a segment. `drops` counts how many times a node was
/// really dropped, so a test can see whether `reclaim` freed it.
pub(crate) struct Node {
    pub(crate) link: RetireLink,
    pub(crate) data: u64,
    pub(crate) drops: Arc<AtomicUsize>,
}

/// An object that belongs to a pool: `reclaim` gives it back to the pool
/// instead of freeing it.
pub(crate) struct Pooled {
    pub(crate) link: RetireLink,
    pub(crate) pool: Arc<Mutex<Vec<PoolSlot>>>,
}

/// An object whose `reclaim` panics with "boom" — after freeing itself and counting the
/// drop, like a real `reclaim` that frees its object and then fails on a later step. So a
/// test sees whether the round survives the panic, not a leak.
pub(crate) struct Boom {
    pub(crate) link: RetireLink,
    pub(crate) drops: Arc<AtomicUsize>,
}

/// The address of one `Pooled` object sitting in the pool.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct PoolSlot(pub(crate) *mut Pooled);

// SAFETY: a slot is only an address. Moving it to another thread moves the
// address, not the object behind it, and the pool hands each address out
// through its `Mutex`.
unsafe impl Send for PoolSlot {}

unsafe impl Retirable for Pooled {
    fn retire_link(&self) -> &RetireLink {
        &self.link
    }

    unsafe fn reclaim(ptr: *mut Self) {
        // SAFETY: the caller promises `ptr` points to a live `Pooled`.
        // It is not dropped here: it goes back to the pool, which owns it
        // from now on.
        unsafe {
            (*ptr).pool.lock().unwrap().push(PoolSlot(ptr));
        }
    }
}

impl Node {
    pub(crate) fn boxed(data: u64, drops: &Arc<AtomicUsize>) -> Box<Node> {
        Box::new(Node {
            link: RetireLink::new(),
            data,
            drops: Arc::clone(drops),
        })
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl Retirable for Node {
    fn retire_link(&self) -> &RetireLink {
        &self.link
    }

    unsafe fn reclaim(ptr: *mut Self) {
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
}

unsafe impl Retirable for Boom {
    fn retire_link(&self) -> &RetireLink {
        &self.link
    }

    unsafe fn reclaim(ptr: *mut Self) {
        // SAFETY: `ptr` came from `Boom::boxed` (a `Box`), and `reclaim` frees it once.
        let boom = unsafe { Box::from_raw(ptr) };
        boom.drops.fetch_add(1, Ordering::Relaxed);
        drop(boom); // freed first: the panic below must not leak the object
        panic!("boom");
    }
}

/// An object whose `reclaim` frees itself, then retires a new `Boom` into another domain:
/// a round of one domain that starts work for a second one.
pub(crate) struct RetiresBoomInto {
    pub(crate) link: RetireLink,
    pub(crate) into: Domain<FreeAll>,
    pub(crate) drops: Arc<AtomicUsize>,
}

unsafe impl Retirable for RetiresBoomInto {
    fn retire_link(&self) -> &RetireLink {
        &self.link
    }

    unsafe fn reclaim(ptr: *mut Self) {
        // SAFETY: `ptr` came from `Box::into_raw` when the object was built, and `reclaim`
        // frees it once.
        let object = unsafe { Box::from_raw(ptr) };
        let RetiresBoomInto { into, drops, .. } = *object; // its memory is freed here
        drops.fetch_add(1, Ordering::Relaxed);

        let boom = Box::into_raw(Boom::boxed(&drops));
        // SAFETY: `boom` is new, never shared, and retired once here.
        unsafe { into.retire(boom) };
    }
}

impl Boom {
    pub(crate) fn boxed(drops: &Arc<AtomicUsize>) -> Box<Boom> {
        Box::new(Boom {
            link: RetireLink::new(),
            drops: Arc::clone(drops),
        })
    }
}

// SAFETY:
// A ChainNode owns its child. Only this node holds the child's address, and nothing else reads it.
// Sending the node to another thread sends the rest of its chain along with it, still with one owner.
// The child is touched only in reclaim, which runs exactly once, on whichever thread runs the round, and immediately hands the child to retire.
unsafe impl Send for ChainNode {}

unsafe impl Retirable for ChainNode {
    fn retire_link(&self) -> &RetireLink {
        &self.link
    }

    unsafe fn reclaim(ptr: *mut Self) {
        let depth = CHAIN_DEPTH.with(|d| {
            let now = d.current.get() + 1;
            d.current.set(now);
            d.max.set(d.max.get().max(now));
            now
        });

        // SAFETY: `ptr` came from `Box::into_raw` when the node was built, and `reclaim`
        // frees it once.
        let node = unsafe { Box::from_raw(ptr) };
        // Move the fields we still need out of the node; its memory is freed here.
        let ChainNode {
            child,
            domain,
            drops,
            ..
        } = *node;
        drops.fetch_add(1, Ordering::Relaxed);

        if !child.is_null() {
            // SAFETY: only this node held `child`'s address, so no root and no reader can
            // reach it; it is retired once, here, and not used after.
            unsafe { domain.retire(child) };
        }

        CHAIN_DEPTH.with(|d| d.current.set(depth - 1));
    }
}

/// How many `ChainNode::reclaim` calls are on this thread's stack right now, and the most
/// there ever were. With the flattener, a reclaim that retires a child returns before the
/// child's round runs, so `max` stays 1 however long the chain.
pub(crate) struct ChainDepth {
    current: cell::Cell<usize>,
    max: cell::Cell<usize>,
}

thread_local! {
    static CHAIN_DEPTH: ChainDepth = const {
        ChainDepth {
            current: std::cell::Cell::new(0),
            max: std::cell::Cell::new(0),
        }
    };
}

impl ChainNode {
    /// The deepest `ChainNode::reclaim` nesting seen on this thread.
    pub(crate) fn max_chain_depth() -> usize {
        CHAIN_DEPTH.with(|d| d.max.get())
    }
}

/// The test scheme: frees every retired object at every round.
///
/// Correct ONLY because the tests that use it never hold a guard while a round runs: its
/// guard is `Leak`'s, which protects nothing. Never use it outside tests.
pub(crate) struct FreeAll {
    piles: std::sync::Arc<crate::thread_piles::ThreadPiles>,
    trigger: crate::trigger::Trigger,
    config: crate::ReclaimConfig,
}

pub(crate) struct CountingExecutor {
    pub(crate) counter: AtomicUsize,
}

impl Executor for CountingExecutor {
    fn execute(&self, _job: Job) {}

    fn add_tick(&self, _tick: Weak<dyn Tick>) {
        self.counter.fetch_add(1, Relaxed);
    }
}

impl CountingExecutor {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            counter: AtomicUsize::new(0),
        })
    }
}

impl FreeAll {
    pub(crate) fn new(config: crate::ReclaimConfig) -> Self {
        FreeAll {
            piles: crate::thread_piles::ThreadPiles::new(),
            trigger: crate::trigger::Trigger::new(&config),
            config,
        }
    }

    /// Takes every pile, the orphan included, and frees what was on them. Returns
    /// `free_all`'s three values summed over the piles; a later pile's payload is dropped,
    /// under `catch_unwind` for the same reason as in `free_all`.
    fn free_every_pile(&self) -> (usize, usize, Option<Box<dyn std::any::Any + Send>>) {
        let (mut freed, mut panicked, mut first_panic) = (0, 0, None);
        for pile in self.piles.iter() {
            // SAFETY: the chain comes from `take_all` on this thread and is not used again.
            // No reader holds any of its objects: the tests that use `FreeAll` hold no
            // guard while a round runs (see the type's doc).
            let (f, p, payload) = unsafe { crate::retire::RetiredList::free_all(pile.take_all()) };
            freed += f;
            panicked += p;
            match (&first_panic, payload) {
                (None, payload) => first_panic = payload,
                (Some(_), Some(later)) => {
                    let _ =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(later)));
                }
                (Some(_), None) => {}
            }
        }
        (freed, panicked, first_panic)
    }
}

// SAFETY: NOT sound in general — `FreeAll` frees objects a guard may still hold. It is sound
// for the tests that use it, because they never hold a guard while a round runs. It frees
// each object only through its own `reclaim`, once (`free_all`).
unsafe impl crate::Reclaimer for FreeAll {
    type Guard = crate::LeakGuard;

    fn guard(&self) -> Self::Guard {
        crate::LeakGuard {}
    }

    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<crate::trigger::Round> {
        // SAFETY: the caller keeps `retire`'s promises, which are `push`'s.
        let batch = self.config.local_count_batch_size as isize;
        let counted = unsafe { self.piles.mine().push(obj, batch) }?;
        self.trigger.on_retire(
            counted,
            self.config.round_threshold as isize,
            crate::clock::now_ns,
        )
    }

    fn config(&self) -> &crate::ReclaimConfig {
        &self.config
    }

    fn tick(&self) -> Option<crate::trigger::Round> {
        self.trigger.on_retire(
            0,
            self.config.round_threshold as isize,
            crate::clock::now_ns,
        )
    }

    fn run_round(&self, round: crate::trigger::Round) -> crate::RoundReport {
        let (freed, panicked, first_panic) = self.free_every_pile();
        self.trigger.end_round(round, freed as isize);
        crate::RoundReport {
            panicked,
            first_panic,
        }
    }

    fn abandon_round(&self, round: crate::trigger::Round) {
        self.trigger.end_round(round, 0);
    }

    fn take_round_now(&self) -> Option<crate::trigger::Round> {
        Some(self.trigger.take_now(crate::clock::now_ns))
    }

    fn rounds_in_progress(&self) -> usize {
        self.trigger.owned_rounds()
    }
}

impl Drop for FreeAll {
    /// Teardown: free whatever is still on the piles. No round can run any more and no
    /// guard can exist, so everything can go.
    fn drop(&mut self) {
        let _ = self.free_every_pile();
    }
}

#[cfg(all(test, not(loom)))]
mod free_all_tests {
    use super::{no_time_rounds, Boom, FreeAll, Node};
    use crate::ReclaimConfig;
    use crate::Reclaimer;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn retire_node(scheme: &FreeAll, drops: &Arc<AtomicUsize>) -> Option<crate::trigger::Round> {
        let node = Box::into_raw(Node::boxed(0, drops));
        // SAFETY: `node` is new, never shared, and retired once here.
        unsafe { scheme.retire(node) }
    }

    #[test]
    fn a_round_starts_at_the_threshold_and_frees_everything() {
        let scheme = FreeAll::new(no_time_rounds());
        let drops = Arc::new(AtomicUsize::new(0));
        let threshold = ReclaimConfig::DEFAULT.round_threshold;

        for _ in 0..threshold - 1 {
            assert!(
                retire_node(&scheme, &drops).is_none(),
                "a round before the threshold"
            );
        }
        let round = retire_node(&scheme, &drops).expect("no round at the threshold");
        assert_eq!(scheme.rounds_in_progress(), 1);

        let report = scheme.run_round(round);

        assert_eq!(drops.load(Ordering::Relaxed), threshold);
        assert_eq!(report.panicked, 0);
        assert!(report.first_panic.is_none());
        assert_eq!(scheme.rounds_in_progress(), 0);
    }

    #[test]
    fn the_report_counts_panics_and_keeps_the_first() {
        let scheme = FreeAll::new(no_time_rounds());
        let drops = Arc::new(AtomicUsize::new(0));

        for i in 0..10 {
            if i % 3 == 0 && i > 0 {
                // objects 3, 6 and 9 panic in `reclaim`
                let boom = Box::into_raw(Boom::boxed(&drops));
                // SAFETY: `boom` is new, never shared, and retired once here.
                assert!(unsafe { scheme.retire(boom) }.is_none());
            } else {
                assert!(retire_node(&scheme, &drops).is_none());
            }
        }
        let round = scheme.take_round_now().unwrap();
        let report = scheme.run_round(round);

        assert_eq!(
            drops.load(Ordering::Relaxed),
            10,
            "a panic stopped the round"
        );
        assert_eq!(report.panicked, 3);
        let payload = report.first_panic.expect("the first payload was not kept");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"boom"));
    }

    #[test]
    fn a_tick_past_the_deadline_starts_a_round() {
        let scheme = FreeAll::new(ReclaimConfig {
            max_round_interval: std::time::Duration::ZERO, // the deadline is always past
            ..ReclaimConfig::DEFAULT
        });
        let drops = Arc::new(AtomicUsize::new(0));

        for _ in 0..5 {
            assert!(
                retire_node(&scheme, &drops).is_none(),
                "5 retires are below one local count batch"
            );
        }
        let round = scheme.tick().expect("no round past the deadline");
        scheme.run_round(round);

        assert_eq!(
            drops.load(Ordering::Relaxed),
            5,
            "the round missed uncounted objects"
        );
    }

    #[test]
    fn an_abandoned_round_frees_nothing_and_gives_its_count_back() {
        let scheme = FreeAll::new(no_time_rounds());
        let drops = Arc::new(AtomicUsize::new(0));
        let threshold = ReclaimConfig::DEFAULT.round_threshold;

        for _ in 0..threshold - 1 {
            retire_node(&scheme, &drops);
        }
        let round = retire_node(&scheme, &drops).unwrap();
        scheme.abandon_round(round);

        assert_eq!(
            drops.load(Ordering::Relaxed),
            0,
            "an abandoned round freed objects"
        );
        assert_eq!(scheme.rounds_in_progress(), 0);

        // The count came back: the next count update (one local batch) is over the threshold.
        let batch = ReclaimConfig::DEFAULT.local_count_batch_size;
        let next = (0..batch).find_map(|_| retire_node(&scheme, &drops));
        let round = next.expect("the abandoned round's count was lost");
        scheme.run_round(round);
        assert_eq!(drops.load(Ordering::Relaxed), threshold + batch);
    }

    #[test]
    fn take_round_now_always_starts_a_round() {
        let scheme = FreeAll::new(no_time_rounds());
        let drops = Arc::new(AtomicUsize::new(0));

        retire_node(&scheme, &drops);
        let round = scheme
            .take_round_now()
            .expect("take_round_now returned None");
        scheme.run_round(round);

        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(scheme.rounds_in_progress(), 0);
    }

    #[test]
    fn dropping_the_scheme_frees_what_is_left() {
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let scheme = FreeAll::new(no_time_rounds());
            for _ in 0..5 {
                retire_node(&scheme, &drops);
            }
        }
        assert_eq!(drops.load(Ordering::Relaxed), 5);
    }

    /// Retires one node into the scheme from a thread-local destructor.
    struct RetiresOnDrop {
        scheme: Arc<FreeAll>,
        node: *mut Node,
    }

    impl Drop for RetiresOnDrop {
        fn drop(&mut self) {
            // SAFETY: `node` is new, never shared, and retired once here.
            let _ = unsafe { self.scheme.retire(self.node) };
        }
    }

    thread_local! {
        static AT_EXIT: std::cell::RefCell<Option<RetiresOnDrop>> =
            const { std::cell::RefCell::new(None) };
    }

    /// An object retired while its thread exits lands on the orphan pile; the next round
    /// must free it like any other.
    ///
    /// Destruction order of thread-locals is up to the platform. The thread touches AT_EXIT
    /// first and the scheme's thread-local (`MINE`, through its first retire) last, so where
    /// they are dropped in reverse order (the usual case, and macOS), `MINE` is gone when
    /// AT_EXIT retires, and the object goes to the orphan.
    ///
    /// Negative control (run 2026-12-04, macOS): `free_every_pile` skipping the orphan
    /// (`iter().skip(1)`) fails this test with 1 drop instead of 2.
    #[test]
    fn a_round_frees_what_was_retired_during_thread_exit() {
        let scheme = Arc::new(FreeAll::new(no_time_rounds()));
        let drops = Arc::new(AtomicUsize::new(0));

        {
            let (scheme, drops) = (scheme.clone(), drops.clone());
            std::thread::spawn(move || {
                let node = Box::into_raw(Node::boxed(0, &drops));
                AT_EXIT.with(|slot| {
                    *slot.borrow_mut() = Some(RetiresOnDrop {
                        scheme: scheme.clone(),
                        node,
                    })
                });
                retire_node(&scheme, &drops); // registers MINE after AT_EXIT
            })
            .join()
            .unwrap();
        }

        let round = scheme.take_round_now().unwrap();
        scheme.run_round(round);
        assert_eq!(
            drops.load(Ordering::Relaxed),
            2,
            "the object retired during thread exit was not freed"
        );
    }
}
