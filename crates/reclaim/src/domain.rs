use crate::executor::{Executor, InlineExecutor, Job, JobBody};
use crate::root::RootRegistry;
use crate::sync::{AtomicBool, AtomicPtr};
use crate::trigger::Round;
use crate::{Reclaimer, Retirable, Root, ThreadExecutor, Tick};
#[cfg(loom)]
use loom::thread_local;
use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::thread::Thread;
use std::time::Duration;

pub struct Domain<R> {
    inner: Arc<Inner<R>>,
}

impl<R: Reclaimer + Send + Sync + 'static> Domain<R> {
    /// A domain that runs its rounds inline: the thread whose `retire` starts a round
    /// frees the objects itself, before `retire` returns.
    ///
    /// The time deadline is only checked when a thread's count is updated, once every 20
    /// retires on that thread. A thread that stops retiring before its 20th leaves its
    /// last objects on its pile until the next round of the domain, `cleanup()`, or the
    /// domain is dropped. If you need a deadline that holds even when retires stop, use
    /// [`Domain::with_offload`].
    pub fn new(scheme: R) -> Self {
        Self::with(scheme, Arc::new(InlineExecutor))
    }

    /// A domain with its own background thread: rounds are sent to that thread, so a
    /// retiring thread only pays for one channel send.
    ///
    /// The thread also checks the deadline every `offload_check_interval`, so retired
    /// objects are freed within `max_round_interval + offload_check_interval` (3 s by
    /// default) even when retires stop. The thread stops when the domain is dropped.
    pub fn with_offload(scheme: R) -> Self {
        let check_every = scheme.config().offload_check_interval;
        Self::with(scheme, ThreadExecutor::spawn(check_every))
    }

    /// Like [`Domain::with_offload`], but on an executor shared with other domains: one
    /// background thread runs the rounds and checks the deadlines of all of them.
    ///
    /// The deadline is `max_round_interval` plus however often that executor ticks. The
    /// executor holds only a weak reference to each domain: it never keeps a domain alive.
    pub fn with_executor(scheme: R, executor: Arc<dyn Executor>) -> Self {
        Self::with(scheme, executor)
    }

    fn with(scheme: R, executor: Arc<dyn Executor>) -> Self {
        let inner = Arc::new(Inner {
            scheme,
            roots: RootRegistry::new(),
            executor,
            backlog: AtomicUsize::new(0),
            backlog_warnings: AtomicUsize::new(0),
            failed_rounds: AtomicUsize::new(0),
            failed_reclaims: AtomicUsize::new(0),
            first_failure: Mutex::new(None),
        });

        // After `Arc::new` returns, so the Weak can already upgrade when the first tick
        // arrives. An InlineExecutor ignores it.
        let tick: Weak<Inner<R>> = Arc::downgrade(&inner);
        inner.executor.add_tick(tick);

        Domain { inner }
    }

    /// Gives a reader a guard from this domain's scheme.
    ///
    /// A reader takes one before it reads, and protects through a root with it.
    pub fn guard(&self) -> R::Guard {
        self.inner.scheme.guard()
    }

    /// Hands an object to this domain's scheme: "I am done with it."
    ///
    /// The object is not freed here. The scheme frees it later, when no
    /// reader can still hold it.
    ///
    /// # Safety
    ///
    /// The caller promises:
    ///
    /// 1. No new reader can get the address of `obj` from any root.
    /// 2. `obj` is handed to `retire` only once.
    /// 3. The caller does not use `obj` after this call.
    pub unsafe fn retire<T: Retirable>(&self, obj: *mut T) {
        #[cfg(debug_assertions)]
        assert!(
            !self.inner.roots.any_root_holds(obj.cast()),
            "retire: a root still holds this object (Rule 1 is broken)"
        );
        // SAFETY: `Reclaimer::retire` asks for the same three promises that
        // this function asks of its own caller, and we pass `obj` on unchanged.
        if let Some(round) = unsafe { self.inner.scheme.retire(obj) } {
            self.dispatch(round);
        }
    }

    fn dispatch(&self, round: Round) {
        self.inner.submit(round);
    }
}

impl<R> Domain<R> {
    /// Declares `place` as a root of this domain and returns the root for it.
    ///
    /// A structure calls this once for each of its roots when it is built, for
    /// example a queue for its `head` and its `tail`. It keeps the returned
    /// `Root` and passes it to `Guard::protect`.
    ///
    /// # Safety
    ///
    /// The caller promises that `place` stays alive, and stays at the same
    /// address, until `remove_root` is called with the returned root.
    ///
    /// The domain keeps the address of `place`, not a borrow of it. If the
    /// place is freed or moved before `remove_root`, the domain and every
    /// guard that uses this root read memory that is no longer the place.
    pub unsafe fn declare_root<T>(&self, place: &AtomicPtr<T>) -> Root<T> {
        let root = Root::new(place);
        self.inner.roots.declare(root.erase());
        root
    }

    /// Removes a root that `declare_root` returned.
    ///
    /// A structure calls this from its `Drop`, before the place is freed.
    pub fn remove_root<T>(&self, root: Root<T>) {
        self.inner.roots.remove(root.erase())
    }

    /// How many of this domain's rounds had at least one `reclaim` that panicked.
    ///
    /// A panicking `reclaim` does not stop its round: the other objects are still freed.
    /// The first panic is kept and re-raised by the next `cleanup()`.
    pub fn failed_rounds(&self) -> usize {
        self.inner.failed_rounds.load(Ordering::Relaxed)
    }

    /// How many `reclaim` calls panicked in this domain's rounds, over all rounds.
    ///
    /// One failed round can hold several: see [`Domain::failed_rounds`].
    pub fn failed_reclaims(&self) -> usize {
        self.inner.failed_reclaims.load(Ordering::Relaxed)
    }
}

impl<R> Clone for Domain<R> {
    fn clone(&self) -> Self {
        Domain {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<R> {
    scheme: R,
    roots: RootRegistry,
    executor: Arc<dyn Executor>,
    backlog: AtomicUsize,
    backlog_warnings: AtomicUsize,
    failed_rounds: AtomicUsize,
    failed_reclaims: AtomicUsize,
    first_failure: Mutex<Option<Box<dyn Any + Send>>>,
}

impl<R: Reclaimer> Inner<R> {
    fn run_and_record(&self, round: Round) {
        let old = IN_ROUND
            .try_with(|flag| flag.replace(true))
            .unwrap_or(false);
        let _restore = RestoreInRound(old);
        match catch_unwind(AssertUnwindSafe(|| self.scheme.run_round(round))) {
            Ok(report) => {
                self.record_failure(report.panicked, report.first_panic);
            }
            Err(payload) => {
                self.record_failure(1, Some(payload));
            }
        };
    }

    fn record_failure(&self, panicked: usize, payload: Option<Box<dyn Any + Send>>) {
        if panicked == 0 {
            return;
        }
        self.failed_rounds.fetch_add(1, Ordering::Relaxed);
        self.failed_reclaims.fetch_add(panicked, Ordering::Relaxed);

        let later = {
            let mut slot = self.first_failure.lock().unwrap();
            if slot.is_none() {
                *slot = payload;
                None
            } else {
                payload
            }
        };

        if let Some(later) = later {
            let _ = catch_unwind(AssertUnwindSafe(move || drop(later)));
        }
    }
}

impl<R: Reclaimer + Send + Sync + 'static> Inner<R> {
    /// Hands `round` to this domain's executor. The executor's contract covers the rest:
    /// it never blocks, and a round started inside a running round runs after it.
    fn submit(self: &Arc<Self>, round: Round) {
        let soft_limit = self.scheme.config().executor_queue_soft_limit;
        if self.backlog.fetch_add(1, Ordering::Relaxed) + 1 > soft_limit {
            self.backlog_warnings.fetch_add(1, Ordering::Relaxed);
        }
        self.executor.execute(Job::new(RoundJob {
            weak: Arc::downgrade(self),
            round,
        }));
    }
}

impl<R: Reclaimer + Send + Sync + 'static> Tick for Inner<R> {
    fn tick(self: Arc<Self>) {
        if let Some(round) = self.scheme.tick() {
            self.submit(round);
        }
    }
}

/// One round of one domain, handed to an executor. Holds the domain weakly: a queued job
/// never keeps a domain alive.
struct RoundJob<R> {
    weak: Weak<Inner<R>>,
    round: Round,
}

impl<R: Reclaimer + Send + Sync + 'static> JobBody for RoundJob<R> {
    fn run(self: Box<Self>) {
        let Some(inner) = self.weak.upgrade() else {
            return; // the domain is gone: its scheme freed everything when it dropped
        };
        inner.backlog.fetch_sub(1, Ordering::Relaxed); // backlog = waiting, not started
        inner.run_and_record(self.round);
    }

    fn abandon(self: Box<Self>) {
        let Some(inner) = self.weak.upgrade() else {
            return;
        };
        inner.backlog.fetch_sub(1, Ordering::Relaxed);
        inner.scheme.abandon_round(self.round);
    }
}

thread_local! {
    static IN_ROUND: Cell<bool>= Cell::new(false);
}

fn in_round() -> bool {
    IN_ROUND.try_with(|r| r.get()).unwrap_or(false)
}

struct RestoreInRound(bool);

impl Drop for RestoreInRound {
    fn drop(&mut self) {
        let _ = IN_ROUND.try_with(|in_r| in_r.set(self.0));
    }
}

const PARK_DURATION: Duration = Duration::from_millis(1);

struct Completion {
    done: AtomicBool,
    waiter: Thread,
}

impl Completion {
    fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            waiter: thread::current(),
        }
    }

    fn complete(&self) {
        self.done.store(true, Ordering::Relaxed);
        self.waiter.unpark();
    }

    fn wait(&self) {
        loop {
            if self.done.load(Ordering::Relaxed) {
                break;
            }

            thread::park_timeout(PARK_DURATION);
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::test_support::{
        a_round_every, no_time_rounds, Boom, ChainNode, FreeAll, Node, RetiresBoomInto,
    };
    use crate::ReclaimConfig;
    use crate::RetireLink;
    use crate::{Job, Leak};
    use std::time::Duration;
    use Ordering::Relaxed;

    struct NotClone; // a scheme-like type that cannot be cloned

    #[test]
    fn domain_is_clone_for_any_scheme() {
        fn needs_clone<X: Clone>() {}
        needs_clone::<Domain<NotClone>>();
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_declared_root_is_in_the_domain_until_removed() {
        let domain = Domain::new(Leak::new());
        let head: AtomicPtr<u64> = AtomicPtr::new(std::ptr::null_mut());

        // SAFETY: `head` lives to the end of this test and is not moved.
        let root = unsafe { domain.declare_root(&head) };
        assert!(domain.inner.roots.contains(root.erase()));

        domain.remove_root(root);
        assert!(!domain.inner.roots.contains(root.erase()));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn two_domains_do_not_see_each_others_roots() {
        let first = Domain::new(Leak::new());
        let second = Domain::new(Leak::new());
        let head: AtomicPtr<u64> = AtomicPtr::new(std::ptr::null_mut());

        // SAFETY: `head` lives to the end of this test and is not moved.
        let root = unsafe { first.declare_root(&head) };

        assert!(first.inner.roots.contains(root.erase()));
        assert!(!second.inner.roots.contains(root.erase()));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_clone_of_a_domain_sees_the_same_roots() {
        let domain = Domain::new(Leak::new());
        let copy = domain.clone();
        let head: AtomicPtr<u64> = AtomicPtr::new(std::ptr::null_mut());

        // SAFETY: `head` lives to the end of this test and is not moved.
        let root = unsafe { domain.declare_root(&head) };

        assert!(copy.inner.roots.contains(root.erase()));
    }

    #[cfg(debug_assertions)]
    mod retire_check {
        use super::*;
        use crate::RetireLink;

        /// A domain that frees what was retired when it is dropped: one retire starts no
        /// round, so the node waits on its pile and `FreeAll`'s `Drop` frees it. (A
        /// `Domain<Leak>` here leaked the node on purpose, and Miri reported it.)
        fn freeing_domain() -> Domain<FreeAll> {
            Domain::new(FreeAll::new(no_time_rounds()))
        }
        use std::ptr::null_mut;

        /// Plays the role of a segment.
        struct Node {
            link: RetireLink,
        }

        impl Node {
            fn new_raw() -> *mut Node {
                Box::into_raw(Box::new(Node {
                    link: RetireLink::new(),
                }))
            }
        }

        unsafe impl Retirable for Node {
            fn retire_link(&self) -> &RetireLink {
                &self.link
            }

            unsafe fn reclaim(ptr: *mut Self) {
                // SAFETY: the node was made with `Box::new`, and the caller
                // promises nobody holds it any more.
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }

        #[test]
        fn retiring_an_object_no_root_holds_is_fine() {
            let domain = freeing_domain();
            let node = Node::new_raw();
            let head = AtomicPtr::new(node);
            // SAFETY: `head` lives to the end of this test and is not moved.
            let _root = unsafe { domain.declare_root(&head) };

            // What a correct structure does: first move the root away...
            head.store(null_mut(), crate::sync::Ordering::Release);
            // ...then retire.
            // SAFETY: no root holds the node now, it is retired once, and
            // this test does not use it again.
            unsafe { domain.retire(node) };
        }

        #[test]
        #[should_panic(expected = "Rule 1 is broken")]
        fn retiring_an_object_a_root_still_holds_panics() {
            let domain = freeing_domain();
            let node = Node::new_raw();
            let head = AtomicPtr::new(node);
            // SAFETY: `head` lives to the end of this test and is not moved.
            let _root = unsafe { domain.declare_root(&head) };

            // The check panics before the scheme sees the node, so nothing will free it:
            // this guard does, while the panic unwinds. If `retire` returned instead (the
            // check is broken), the scheme owns the node, so the guard is forgotten.
            struct FreeOnUnwind(*mut Node);
            impl Drop for FreeOnUnwind {
                fn drop(&mut self) {
                    // SAFETY: reached only by unwinding out of `retire`, which panicked
                    // before handing the node to the scheme; nothing else frees it.
                    unsafe { drop(Box::from_raw(self.0)) };
                }
            }
            let guard = FreeOnUnwind(node);

            // The bug this check is for: `head` still holds the node.
            // SAFETY: none. This call breaks the first promise on purpose;
            // the check must stop it before the scheme sees the node.
            unsafe { domain.retire(node) };
            std::mem::forget(guard);
        }

        #[test]
        fn a_removed_root_is_not_looked_at() {
            let domain = freeing_domain();
            let node = Node::new_raw();
            let head = AtomicPtr::new(node);
            // SAFETY: `head` lives to the end of this test and is not moved.
            let root = unsafe { domain.declare_root(&head) };

            // The structure is being dropped: it removes its root first.
            domain.remove_root(root);
            // SAFETY: the root is gone, so no reader can reach the node
            // through it. Retired once, not used again.
            unsafe { domain.retire(node) };
        }
    }

    use crate::test_support::CountingExecutor;

    /// Two domains given one executor both register a tick with it, and neither makes its
    /// own: the test and the two domains are the executor's only three owners.
    ///
    /// Negative control (run 2026-12-08): without `add_tick` in `with`, ticks is 0, not 2.
    #[test]
    fn shared_executor() {
        let executor = CountingExecutor::new();
        let _d1 = Domain::with_executor(Leak::new(), executor.clone());
        let _d2 = Domain::with_executor(Leak::new(), executor.clone());

        assert_eq!(executor.counter.load(Relaxed), 2);
        assert_eq!(Arc::strong_count(&executor), 3);
    }

    /// A scheme that does nothing (like `Leak`) and notes when it is dropped, so a test
    /// can see that the domain owning it was really freed.
    struct NoticesDrop(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for NoticesDrop {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }

    // SAFETY: it never frees anything, so it can never free an object a guard holds.
    unsafe impl Reclaimer for NoticesDrop {
        type Guard = crate::LeakGuard;

        fn guard(&self) -> Self::Guard {
            crate::LeakGuard {}
        }

        unsafe fn retire<T: Retirable>(&self, _obj: *mut T) -> Option<Round> {
            None
        }

        fn config(&self) -> &ReclaimConfig {
            &ReclaimConfig::DEFAULT
        }

        fn tick(&self) -> Option<Round> {
            None
        }

        fn run_round(&self, _round: Round) -> crate::RoundReport {
            unreachable!("NoticesDrop never starts a round")
        }

        fn abandon_round(&self, _round: Round) {
            unreachable!("NoticesDrop never starts a round")
        }

        fn take_round_now(&self) -> Option<Round> {
            None
        }

        fn rounds_in_progress(&self) -> usize {
            0
        }
    }

    /// Dropping the last handle of a `with_offload` domain frees the domain, and with it the
    /// executor: `ThreadExecutor::drop` joins its thread before `drop` returns. If anything
    /// kept the domain alive (the executor holding an `Arc` to it instead of a `Weak`), the
    /// scheme would never be dropped.
    ///
    /// Negative control (run 2026-12-08): keeping a hidden clone alive
    /// (`std::mem::forget(domain.clone())`) fails with "the domain was kept alive".
    #[test]
    fn an_offload_domain_is_freed_and_its_thread_stops_when_dropped() {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let domain = Domain::with_offload(NoticesDrop(dropped.clone()));

        drop(domain); // returns only after the executor thread is joined

        assert!(
            dropped.load(Relaxed),
            "the domain was kept alive after its last handle was dropped"
        );
    }

    #[test]
    fn correctly_dispatched() {
        let drops = Arc::new(AtomicUsize::new(0));
        let retire_one = |value: u64, domain: &Domain<FreeAll>| {
            let node = Box::into_raw(Node::boxed(value, &drops));
            unsafe { domain.retire(node) };
        };
        let domain = Domain::new(FreeAll::new(no_time_rounds()));
        (0..999).for_each(|i| {
            retire_one(i, &domain);
        });
        assert_eq!(drops.load(Relaxed), 0);
        retire_one(1000, &domain);

        assert_eq!(drops.load(Relaxed), 1000);
    }

    #[test]
    fn correctly_round_report_with_panic() {
        let drops = Arc::new(AtomicUsize::new(0));
        let domain = Domain::new(FreeAll::new(no_time_rounds()));
        for i in 0..1000 {
            if i == 100 || i == 500 || i == 900 {
                let boom = Box::into_raw(Boom::boxed(&drops));
                unsafe { domain.retire(boom) };
            } else {
                let node = Box::into_raw(Node::boxed(i, &drops));
                unsafe { domain.retire(node) };
            }
        }

        assert_eq!(drops.load(Relaxed), 1000);
        assert_eq!(domain.failed_rounds(), 1);
        assert_eq!(domain.failed_reclaims(), 3);

        let payload = domain
            .inner
            .first_failure
            .lock()
            .unwrap()
            .take()
            .expect("no payload kept");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"boom"));
    }

    /// Builds a chain of `len` nodes in `domain` and returns its head. Each node, when
    /// freed, retires the next one into the same domain.
    fn build_chain(
        len: usize,
        domain: &Domain<FreeAll>,
        drops: &Arc<AtomicUsize>,
    ) -> *mut ChainNode {
        let mut next: *mut ChainNode = std::ptr::null_mut();
        for _ in 0..len {
            next = Box::into_raw(Box::new(ChainNode {
                link: RetireLink::new(),
                child: next,
                drops: drops.clone(),
                domain: domain.clone(),
            }));
        }
        next
    }

    /// 20 chains of 500, and a round every 20 retires: every round frees one node of each
    /// chain, and those 20 nodes retire their 20 children — the next round. That round
    /// starts inside the current one, so it is queued and runs after it: the stack never
    /// holds more than one `reclaim`.
    ///
    /// One chain would stall: one retire per round never reaches the next count update
    /// (the local count batch is 20).
    ///
    /// Negative control (run 2026-12-09, executor contract): `InlineExecutor::execute`
    /// running a job at once instead of queueing it while one runs fails with depth 500
    /// instead of 1.
    #[test]
    fn a_long_chain_is_freed_one_round_deep() {
        const CHAINS: usize = 20; // one local count batch: the 20 heads start the first round
        const LEN: usize = 500;
        let drops = Arc::new(AtomicUsize::new(0));
        let domain = Domain::new(FreeAll::new(a_round_every(CHAINS)));

        let heads: Vec<*mut ChainNode> = (0..CHAINS)
            .map(|_| build_chain(LEN, &domain, &drops))
            .collect();
        for head in heads {
            // SAFETY: a head is reachable from no root, retired once, and not used again.
            unsafe { domain.retire(head) };
        }

        assert_eq!(drops.load(Relaxed), CHAINS * LEN, "the chain stalled");
        assert_eq!(
            ChainNode::max_chain_depth(),
            1,
            "rounds nested instead of queueing"
        );
    }

    /// X's round frees objects that retire `Boom`s into Y. Y's round starts inside X's
    /// round, so it is queued and run in X's flatten loop, on X's thread — and its 20
    /// panics must still be charged to Y, not to X.
    ///
    /// Negative control (run 2026-12-09): `run_and_record` ignoring the report fails with
    /// `y.failed_rounds() == 0`.
    #[test]
    fn a_failure_is_charged_to_the_domain_whose_round_it_was() {
        let drops = Arc::new(AtomicUsize::new(0));
        // A round every 20 retires in each: 20 objects into X start X's round, and their 20
        // Booms into Y start Y's.
        let x = Domain::new(FreeAll::new(a_round_every(20)));
        let y = Domain::new(FreeAll::new(a_round_every(20)));

        for _ in 0..20 {
            let object = Box::into_raw(Box::new(RetiresBoomInto {
                link: RetireLink::new(),
                into: y.clone(),
                drops: drops.clone(),
            }));
            // SAFETY: `object` is new, never shared, and retired once here.
            unsafe { x.retire(object) };
        }

        assert_eq!(
            drops.load(Relaxed),
            40,
            "20 objects in X, then 20 Booms in Y"
        );
        assert_eq!(y.failed_rounds(), 1);
        assert_eq!(y.failed_reclaims(), 20);
        assert_eq!(x.failed_rounds(), 0, "Y's failures were charged to X");
        assert_eq!(x.failed_reclaims(), 0, "Y's failures were charged to X");
    }

    /// Offloaded rounds finish on another thread, at their own pace: a test waits for
    /// what it expects, and fails (instead of hanging) if it never comes.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        // Miri runs everything far slower, on its own clock: give it much longer.
        let limit = if cfg!(miri) { 3_600 } else { 10 };
        let deadline = std::time::Instant::now() + Duration::from_secs(limit);
        while !done() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting: {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// With an executor, every round runs on the executor's thread, not on the thread that
    /// retired: the test thread frees nothing, so its `ChainNode::reclaim` depth stays 0.
    ///
    /// The test waits for all 2,000 drops before asserting: retire only sends the first
    /// round, and the rest of the chain is freed later, on the executor thread. Dropping
    /// the test's `Domain` would not wait for it either — every node holds a clone.
    ///
    /// Negative control (run 2026-12-10): `Domain::new` (inline) instead of
    /// `with_executor` → every round runs on the test thread, depth 1.
    #[test]
    fn offload_frees_on_another_thread() {
        let drops = Arc::new(AtomicUsize::new(0));
        let domain = Domain::with_executor(
            FreeAll::new(a_round_every(20)),
            // A long poll: no tick during the test; every round comes from a retire.
            ThreadExecutor::spawn(Duration::from_secs(3600)),
        );

        let heads: Vec<*mut ChainNode> =
            (0..20).map(|_| build_chain(100, &domain, &drops)).collect();
        for head in heads {
            // SAFETY: a head is reachable from no root, retired once, and not used again.
            unsafe { domain.retire(head) };
        }

        wait_until("all 2,000 nodes freed", || drops.load(Relaxed) == 2_000);
        assert_eq!(
            ChainNode::max_chain_depth(),
            0,
            "a round ran on the test thread"
        );
    }

    /// On an offload domain, rounds started inside a round on the executor thread go back
    /// through its own channel (contract point 2) — and none is lost or stuck there: once the
    /// chain is freed, every job that reached the executor has started (`backlog == 0`) and
    /// every round has ended (`rounds_in_progress() == 0`).
    ///
    /// Negative control (run 2026-12-10): `RoundJob::run` without its `backlog` decrement
    /// → backlog stays above 0, "timed out waiting: every job started, every round ended".
    #[test]
    fn an_offloaded_chain_leaves_no_job_behind() {
        let drops = Arc::new(AtomicUsize::new(0));
        let domain = Domain::with_executor(
            FreeAll::new(a_round_every(20)),
            ThreadExecutor::spawn(Duration::from_secs(3600)), // no tick during the test
        );

        let heads: Vec<*mut ChainNode> =
            (0..20).map(|_| build_chain(50, &domain, &drops)).collect();
        for head in heads {
            // SAFETY: a head is reachable from no root, retired once, and not used again.
            unsafe { domain.retire(head) };
        }

        wait_until("all 1,000 nodes freed", || drops.load(Relaxed) == 1_000);
        wait_until("every job started, every round ended", || {
            domain.inner.backlog.load(Relaxed) == 0 && domain.inner.scheme.rounds_in_progress() == 0
        });
    }

    /// A slow retirer — a thread that retires a few objects and then stops — never reaches
    /// a count update (every 20th push), so `retire` never starts a round. On an offload
    /// domain the executor's tick asks the trigger on its own, every poll, and once the
    /// deadline has passed the round runs whatever the count is. So the object is freed
    /// within period + poll: the promise on `with_offload` and `with_executor`.
    ///
    ///   t = 0      domain built: `due` = 0 + period (50 ms); one retire, count stays 0
    ///   t = 20, 40 ticks: not due yet
    ///   t = 60     first tick after 50 ms: due → round → freed
    ///
    /// Negative control (run 2026-12-11): `Inner::tick` doing nothing → the node is never
    /// freed, "timed out waiting: freed by a tick".
    #[test]
    fn a_slow_retirer_is_freed_within_period_plus_poll() {
        let period = Duration::from_millis(50);
        let poll = Duration::from_millis(20);
        let slack = Duration::from_millis(100); // the executor thread may wake late on a busy machine
        let drops = Arc::new(AtomicUsize::new(0));

        let start = std::time::Instant::now(); // before the domain: `due` is set when it is built
        let domain = Domain::with_executor(
            FreeAll::new(ReclaimConfig {
                max_round_interval: period, // the default round_threshold (1000) is never reached
                ..ReclaimConfig::DEFAULT
            }),
            ThreadExecutor::spawn(poll),
        );

        let node = Box::into_raw(Node::boxed(0, &drops));
        // SAFETY: `node` is new, reachable from no root, retired once, and not used again.
        unsafe { domain.retire(node) }; // 1 retire: no count update, no round from retire

        wait_until("freed by a tick", || drops.load(Relaxed) == 1);
        let elapsed = start.elapsed();

        if !cfg!(miri) {
            // Miri's clock is not real time: only "it is freed" holds there.
            assert!(
                elapsed >= period,
                "freed after {elapsed:?}, before the {period:?} deadline: not the time trigger"
            );
            assert!(
                elapsed <= period + poll + slack,
                "freed after {elapsed:?}: later than period + poll ({:?})",
                period + poll
            );
        }
    }

    /// Two domains share one executor: its timer ticks both, so a slow retirer in each is
    /// freed with no retire to start a round. Then one domain is dropped: the executor held
    /// it only weakly, so the drop really frees it, and the other domain keeps being ticked
    /// without it.
    ///
    /// Negative controls (run 2026-12-11): `with` skipping `add_tick` → "timed out waiting:
    /// both domains ticked"; a hidden clone of `a` (`std::mem::forget(a.clone())`) →
    /// "timed out waiting: `a` really freed when dropped".
    #[test]
    fn two_domains_on_one_executor_are_both_ticked_and_a_dropped_one_is_let_go() {
        let config = ReclaimConfig {
            max_round_interval: Duration::from_millis(20),
            ..ReclaimConfig::DEFAULT
        };
        let executor = ThreadExecutor::spawn(Duration::from_millis(10));
        let (drops_a, drops_b) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let a = Domain::with_executor(FreeAll::new(config.clone()), executor.clone());
        let b = Domain::with_executor(FreeAll::new(config), executor.clone());

        let retire_one = |domain: &Domain<FreeAll>, drops: &Arc<AtomicUsize>| {
            let node = Box::into_raw(Node::boxed(0, drops));
            // SAFETY: `node` is new, reachable from no root, retired once, and not used again.
            unsafe { domain.retire(node) }; // one retire: only a tick can free it
        };

        // Both are ticked.
        retire_one(&a, &drops_a);
        retire_one(&b, &drops_b);
        wait_until("both domains ticked", || {
            drops_a.load(Relaxed) == 1 && drops_b.load(Relaxed) == 1
        });

        // `a` is dropped: the domain itself must go. Watched through a Weak, not through its
        // objects — a tick frees objects whether or not anything still holds the domain.
        let a_inner = Arc::downgrade(&a.inner);
        drop(a);
        wait_until("`a` really freed when dropped", || {
            a_inner.upgrade().is_none()
        });

        // `b` is still ticked, without `a`.
        retire_one(&b, &drops_b);
        wait_until("`b` still ticked after `a` is gone", || {
            drops_b.load(Relaxed) == 2
        });
    }

    /// An executor that is stuck: it keeps every job it is given and runs none.
    struct HoldingExecutor {
        held: Mutex<Vec<Job>>,
    }

    impl Executor for HoldingExecutor {
        fn execute(&self, job: Job) {
            self.held.lock().unwrap().push(job);
        }
        fn add_tick(&self, _tick: Weak<dyn Tick>) {}
    }

    /// A stuck executor: rounds pile up in it. The 11th waiting round passes 10, so the
    /// warning fires once. Then the executor lets go of its jobs without running them: each
    /// `Job`'s `Drop` abandons its round — backlog back to 0, every round ended, nothing
    /// freed — and the counts those rounds took come back, so a later round frees it all.
    ///
    /// Negative controls (run 2026-12-11): `RoundJob::abandon` without its `backlog`
    /// decrement → backlog stays 11; without `abandon_round` → 11 rounds stay in progress
    /// (the state in which `cleanup()` would wait forever).
    #[test]
    fn a_stuck_executor_warns_and_its_dropped_jobs_give_their_rounds_back() {
        let drops = Arc::new(AtomicUsize::new(0));
        let executor = Arc::new(HoldingExecutor {
            held: Mutex::new(Vec::new()),
        });
        // A round every 20 retires: 220 retires send 11 rounds.
        let domain = Domain::with_executor(FreeAll::new(a_round_every(20)), executor.clone());

        for i in 0..220 {
            let node = Box::into_raw(Node::boxed(i, &drops));
            // SAFETY: `node` is new, reachable from no root, retired once, and not used again.
            unsafe { domain.retire(node) };
        }

        // 11 rounds sent, none run.
        assert_eq!(executor.held.lock().unwrap().len(), 11);
        assert_eq!(domain.inner.backlog.load(Relaxed), 11);
        assert_eq!(
            domain.inner.backlog_warnings.load(Relaxed),
            1,
            "warned at the 11th only"
        );
        assert_eq!(domain.inner.scheme.rounds_in_progress(), 11);
        assert_eq!(drops.load(Relaxed), 0);

        // The executor lets go of them unrun (dropped outside its lock).
        let held = std::mem::take(&mut *executor.held.lock().unwrap());
        drop(held);

        assert_eq!(
            domain.inner.backlog.load(Relaxed),
            0,
            "an abandoned job left backlog"
        );
        assert_eq!(
            domain.inner.scheme.rounds_in_progress(),
            0,
            "an abandoned round never ended"
        );
        assert_eq!(drops.load(Relaxed), 0, "an abandoned round freed something");

        // Their counts came back: one direct round frees all 220.
        let round = domain.inner.scheme.take_round_now().unwrap();
        let _ = domain.inner.scheme.run_round(round);
        assert_eq!(drops.load(Relaxed), 220);
    }

    /// `complete()` before `wait()`: the waiter must not sleep at all — `done` is already set.
    #[test]
    fn a_completion_set_before_wait_returns_at_once() {
        let completion = Completion::new();
        completion.complete();

        let start = std::time::Instant::now();
        completion.wait();

        if !cfg!(miri) {
            assert!(
                start.elapsed() < Duration::from_millis(100),
                "wait() slept although complete() had already run"
            );
        }
    }

    /// Another thread finishes 20 ms later: `wait()` must not return before `complete()`, and
    /// what that thread wrote before `complete()` is there after `wait()` returns. (That second
    /// check is only a smoke test: whether the write is *guaranteed* visible is an ordering
    /// question, which step 7's loom model answers.)
    ///
    /// Negative control (run 2026-12-12): `wait()` returning at once → "wait() returned before
    /// complete()".
    #[test]
    fn wait_returns_after_another_thread_completes() {
        let completion = Arc::new(Completion::new()); // the waiter is this (the test) thread
        let written = Arc::new(AtomicUsize::new(0));

        let finisher = {
            let (completion, written) = (completion.clone(), written.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                written.store(42, Relaxed);
                completion.complete();
            })
        };

        let start = std::time::Instant::now();
        completion.wait();

        if !cfg!(miri) {
            assert!(
                start.elapsed() >= Duration::from_millis(20),
                "wait() returned before complete()"
            );
        }
        assert_eq!(written.load(Relaxed), 42, "the write before complete() is not visible");
        finisher.join().unwrap();
    }
}
