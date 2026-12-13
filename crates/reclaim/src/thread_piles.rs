use crate::retire::RetiredList;
use concurrent_utils::sync::{AtomicBool, AtomicIsize, AtomicPtr, UnsafeCell};
use crate::{Retirable, RetireLink};
use concurrent_utils::CachePadded;
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ThreadPile {
    pile: RetiredList,
    in_used: AtomicBool,
    local_count: AtomicIsize,
    next: UnsafeCell<*const CachePadded<ThreadPile>>,
}

pub(crate) struct ThreadPiles {
    id: u64,
    head: AtomicPtr<CachePadded<ThreadPile>>,
    orphan: *const CachePadded<ThreadPile>,
}

// SAFETY: sending a `ThreadPiles` means its `drop` may run on another thread than the one
// that allocated the piles. That is fine: a `Box` can be freed from any thread, and nothing
// in `ThreadPiles` is tied to the thread that made it.
unsafe impl Send for ThreadPiles {}

// SAFETY: the only field the compiler cannot check is `orphan`, a raw pointer. Sharing it
// is safe on two levels:
// - The pointer value is written once, in `new`, before any other thread can see the
//   `ThreadPiles`, and only read after that.
// - The piles it and the list point to are shared by many threads: an owner pushes while
//   a round takes, and `claim` walks piles other threads are using. Every field written
//   after a pile is published (`pile`, `in_used`, `local_count`) is an atomic; `next`
//   is written only before the pile is published. Piles, the orphan included, are freed
//   only in `drop`, which runs after the last owner is gone, so no other thread can still
//   reach them.
unsafe impl Sync for ThreadPiles {}

struct Entry {
    id: u64,
    owner: Weak<ThreadPiles>,
    pile: *const ThreadPile,
}

// Under loom, every model thread runs on one OS thread, so std's `thread_local!` would be
// shared by all of them. Loom's gives each model thread its own, dropped when it exits.
#[cfg(loom)]
use loom::thread_local;

thread_local! {
    static MINE: RefCell<Vec<Entry>> = RefCell::new(Vec::new());
}

impl ThreadPile {
    pub(crate) fn new(in_used: bool) -> Self {
        ThreadPile {
            pile: RetiredList::new(),
            in_used: AtomicBool::new(in_used),
            local_count: AtomicIsize::new(0),
            next: UnsafeCell::new(null()),
        }
    }

    /// Pushes `obj`, and counts it locally. Every `batch`-th push returns `Some(batch)`: the
    /// caller adds that many to the shared count (`ReclaimConfig::local_count_batch_size`).
    ///
    /// # Safety
    ///
    /// The same promises as `RetiredList::push`.
    pub(crate) unsafe fn push<T: Retirable>(&self, obj: *mut T, batch: isize) -> Option<isize> {
        // SAFETY: the caller keeps `RetiredList::push`'s promises; counting the push
        // changes none of them.
        unsafe {
            self.pile.push(obj);
        }
        if self.local_count.fetch_add(1, Ordering::Relaxed) + 1 == batch {
            self.local_count.fetch_sub(batch, Ordering::Relaxed);
            Some(batch)
        } else {
            None
        }
    }

    pub(crate) fn take_all(&self) -> *mut RetireLink {
        self.pile.take_all()
    }

    /// Hands the pile back: the next `claim` may take it, objects included.
    fn release(&self) {
        self.in_used.swap(false, Ordering::Relaxed);
    }
}

pub(crate) struct Iter<'a> {
    piles: &'a ThreadPiles,
    current: *const CachePadded<ThreadPile>,
    orphan_done: bool,
}

impl ThreadPiles {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1,
            head: AtomicPtr::new(null_mut()),
            orphan: Box::into_raw(Box::new(CachePadded::new(ThreadPile::new(true)))),
        })
    }

    fn claim(&self) -> &ThreadPile {
        for pile in self.iter() {
            if pile
                .in_used
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return pile;
            }
        }

        let pile = Box::into_raw(Box::new(CachePadded::new(ThreadPile::new(true))));
        let mut head = self.head.load(Ordering::Relaxed);
        loop {
            // SAFETY: `pile` came from `Box::into_raw` above. Piles are freed only in
            // `ThreadPiles::drop`, which cannot run while `&self` is borrowed.
            let p = unsafe { &*pile };

            // SAFETY: `pile` is not published yet (no compare-exchange below has succeeded), so no
            // other thread can reach its `next`.
            p.next.with_mut(|n| unsafe { *n = head });
            match self
                .head
                .compare_exchange_weak(head, pile, Ordering::Release, Ordering::Relaxed)
            {
                Ok(_) => {
                    return p;
                }
                Err(new_head) => {
                    head = new_head;
                }
            }
        }
    }

    pub(crate) fn mine(self: &Arc<Self>) -> &ThreadPile {
        match MINE.try_with(|mine| {
            let mut mine = mine.borrow_mut();
            if let Some(entry) = mine.iter().find(|e| e.id == self.id) {
                return entry.pile;
            }

            let new_pile = self.claim();
            mine.push(Entry::new(self, new_pile));
            new_pile
        }) {
            // SAFETY: `pile` belongs to this `ThreadPiles`: it was just claimed from it, or
            // it comes from an entry with this `id`, and an `id` is never reused. Piles are
            // freed only in `ThreadPiles::drop`, which cannot run while `self` is borrowed.
            Ok(pile) => unsafe { &*pile },
            // SAFETY: `orphan` came from `Box::into_raw` in `new` and is freed only in
            // `ThreadPiles::drop`, which cannot run while `self` is borrowed.
            Err(_) => unsafe { &*self.orphan },
        }
    }

    pub(crate) fn iter(&self) -> Iter<'_> {
        Iter {
            piles: &self,
            current: self.head.load(Ordering::Acquire),
            orphan_done: false,
        }
    }
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a ThreadPile;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.orphan_done {
            self.orphan_done = true;
            // SAFETY: `orphan` came from `Box::into_raw` in `new` and is freed only in
            // `ThreadPiles::drop`, which cannot run while `'a` borrows `piles`.
            return Some(unsafe { &*(self.piles.orphan) });
        }

        if self.current.is_null() {
            return None;
        }

        // SAFETY: `current` is not null (checked above) and is a pile of the list of
        // `piles`. Piles are freed only in `ThreadPiles::drop`, which cannot run while `'a`
        // borrows `piles`.
        let pile: &ThreadPile = unsafe { &*self.current };
        self.current = pile.next.with(|n| unsafe { *n });
        Some(pile)
    }
}

impl Drop for ThreadPiles {
    fn drop(&mut self) {
        // SAFETY: `orphan` came from `Box::into_raw` in `new` and is freed only here. `drop`
        // runs when the last `Arc` is gone: no `&ThreadPile` borrowed from it is still live,
        // and no `Entry` can upgrade its `Weak` to write `in_used`.
        unsafe {
            free_pile(self.orphan as *mut _);
        };

        let mut cur = self.head.load(Ordering::Relaxed);
        while !cur.is_null() {
            // SAFETY: `cur` is a pile of the list, so it came from `Box::into_raw` in
            // `claim`. A pile is linked once, so the walk frees it once. Nothing else can
            // reach it, for the same reason as the orphan above.
            cur = unsafe { free_pile(cur) };
        }
    }
}

/// Frees one pile and returns the pile after it.
///
/// # Safety
/// - `p` came from `Box::into_raw` and has not been freed.
/// - Nothing else can reach the pile: no other thread, and no live reference.
/// - The caller does not use `p` again.
unsafe fn free_pile(p: *mut CachePadded<ThreadPile>) -> *mut CachePadded<ThreadPile> {
    // SAFETY: the caller promises `p` points to a live pile that nothing else can reach.
    let pile = unsafe { &*p };
    debug_assert!(
        pile.take_all().is_null(),
        "a pile still held objects: the scheme's teardown missed it"
    );

    // SAFETY: the pile is still alive (it is freed below), and the caller promises
    // nothing else can reach it, so no write to `next` can race with this read.
    let next = pile
        .next
        .with(|n| unsafe { *n as *mut CachePadded<ThreadPile> });

    // SAFETY: the caller promises `p` came from `Box::into_raw`, is not freed yet, and is
    // not used again, so the pile is freed exactly once.
    drop(unsafe { Box::from_raw(p) });
    next
}

impl Entry {
    fn new(piles: &Arc<ThreadPiles>, pile: &ThreadPile) -> Self {
        Entry {
            id: piles.id,
            owner: Arc::downgrade(piles),
            pile: std::ptr::from_ref(pile),
        }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(_owner) = self.owner.upgrade() {
            // SAFETY: `pile` is a pile of the `ThreadPiles` behind `owner` (set in
            // `Entry::new`). The upgrade succeeded and `owner` is held until the end of
            // this block, so `ThreadPiles::drop` cannot free the pile during the write.
            unsafe { (*self.pile).release() }
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use crate::retire::RetiredList;
    use crate::test_support::Node;
    use crate::thread_piles::{ThreadPile, ThreadPiles, MINE};
    use crate::{Retirable, RetireLink};
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;

    fn addr(pile: &ThreadPile) -> usize {
        pile as *const ThreadPile as usize
    }

    #[test]
    fn thread_piles_returns_correct_amount_of_piles() {
        //given
        let piles = ThreadPiles::new();

        //when
        let handlers: Vec<_> = (0..3)
            .map(|_| {
                let cur = piles.clone();
                thread::spawn(move || {
                    cur.claim();
                })
            })
            .collect();

        //then
        handlers.into_iter().for_each(|h| h.join().unwrap());
        assert_eq!(piles.iter().count(), 4);
    }

    struct Item {
        id: usize,
        link: RetireLink,
    }

    unsafe impl Retirable for Item {
        fn retire_link(&self) -> &RetireLink {
            &self.link
        }

        unsafe fn reclaim(ptr: *mut Self) {
            drop(unsafe { Box::from_raw(ptr) });
        }
    }

    impl Item {
        fn new_raw(i: usize) -> *mut Item {
            Box::into_raw(Box::new(Self {
                id: i,
                link: RetireLink::new(),
            }))
        }
    }

    #[test]
    fn correct_batching() {
        let piles = ThreadPiles::new();

        //when
        let cur = piles.clone();
        let handle = thread::spawn(move || {
            let pile = cur.mine();
            let mut count = 0;
            (0..40)
                .map(|i| unsafe { pile.push(Item::new_raw(i), 20) })
                .for_each(|o| {
                    if o.is_some() {
                        unsafe { RetiredList::free_all(pile.take_all()) };
                        count = count + 1;
                    }
                });

            count
        });

        //then
        assert_eq!(handle.join().unwrap(), 2);
    }

    /// The same thread asking twice gets the same pile; another thread, while this one
    /// still holds its pile, gets a different one.
    #[test]
    fn mine_remember() {
        let piles = ThreadPiles::new();

        let first = addr(piles.mine());
        let again = addr(piles.mine());
        let other = {
            let piles = piles.clone();
            thread::spawn(move || addr(piles.mine())).join().unwrap()
        };

        assert_eq!(
            first, again,
            "mine() claimed a second pile for the same thread"
        );
        assert_ne!(first, other, "two live threads share one pile");
        assert_eq!(
            piles.iter().count(),
            3,
            "the orphan plus one pile per thread"
        );
    }

    /// A thread that exits hands its pile back: the next thread gets that pile, and no
    /// new one is made.
    ///
    /// Negative control (run 2026-12-03, macOS): `Entry::drop` doing nothing fails with
    /// "the exited thread's pile was not reused".
    #[test]
    fn an_exited_threads_pile_is_reused() {
        let piles = ThreadPiles::new();
        let mine_on_a_new_thread = || {
            let piles = piles.clone();
            thread::spawn(move || addr(piles.mine())).join().unwrap()
        };

        let a = mine_on_a_new_thread();
        let b = mine_on_a_new_thread();

        assert_eq!(a, b, "the exited thread's pile was not reused");
        assert_eq!(
            piles.iter().count(),
            2,
            "the orphan plus the one reused pile"
        );
    }

    /// Retires from a thread-local destructor, after `MINE` is gone.
    struct RetiresOnDrop {
        piles: Arc<ThreadPiles>,
        node: *mut Node,
        mine_was_gone: Arc<AtomicBool>,
    }

    impl Drop for RetiresOnDrop {
        fn drop(&mut self) {
            self.mine_was_gone
                .store(MINE.try_with(|_| ()).is_err(), Ordering::Relaxed);
            // SAFETY: `node` came from `Box::into_raw` and is retired once, here.
            let _ = unsafe { self.piles.mine().push(self.node, 20) };
        }
    }

    thread_local! {
        static AT_EXIT: RefCell<Option<RetiresOnDrop>> = const { RefCell::new(None) };
    }

    /// A retire while the thread exits, after `MINE` is dropped, lands on the orphan.
    #[test]
    fn a_retire_during_thread_exit_goes_to_the_orphan() {
        // Destruction order of thread-locals is up to the platform. This thread touches
        // AT_EXIT first and MINE last, so where they are dropped in reverse order (the usual
        // case, and macOS), MINE is gone when AT_EXIT drops. The first assert checks that.
        //
        // Negative control (run 2026-12-03, macOS): `MINE.with` instead of `try_with` in
        // `mine()` aborts with "thread local panicked on drop, aborting".
        let piles = ThreadPiles::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let mine_was_gone = Arc::new(AtomicBool::new(false));

        {
            let (piles, drops, mine_was_gone) =
                (piles.clone(), drops.clone(), mine_was_gone.clone());
            thread::spawn(move || {
                let node = Box::into_raw(Node::boxed(1, &drops));
                AT_EXIT.with(|slot| {
                    *slot.borrow_mut() = Some(RetiresOnDrop {
                        piles: piles.clone(),
                        node,
                        mine_was_gone,
                    })
                });
                let _ = piles.mine(); // registers MINE after AT_EXIT
            })
            .join()
            .unwrap();
        }

        assert!(
            mine_was_gone.load(Ordering::Relaxed),
            "MINE was still alive when AT_EXIT dropped: this platform drops thread-locals \
             in another order, so this test did not reach the orphan path"
        );
        // SAFETY: the thread is joined; nothing else uses the orphan's chain.
        let on_orphan = unsafe { RetiredList::free_all((*piles.orphan).take_all()) }.0;
        assert_eq!(on_orphan, 1, "the retire did not land on the orphan");
        assert!(
            piles.iter().all(|pile| pile.take_all().is_null()),
            "the retire landed on another pile too"
        );
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    /// The last `Arc<ThreadPiles>` is dropped while a thread still has an entry for one of
    /// its piles. When that thread exits, its entry must not write the freed pile.
    /// Run under Miri: `cargo +nightly miri test --lib thread_piles`.
    ///
    /// Negative control (run 2026-12-03): without the `upgrade()` check in `Entry::drop`,
    /// Miri reports "encountered a dangling reference (use-after-free)".
    #[test]
    fn a_scheme_dropped_before_its_thread_exits_is_not_written() {
        thread::spawn(|| {
            let piles = ThreadPiles::new();
            let _ = piles.mine();
            assert_eq!(
                MINE.with(|mine| mine.borrow().len()),
                1,
                "no entry to test with"
            );
            drop(piles); // the last Arc: the piles are freed here, MINE still points at one
        }) // the thread exits: its entry drops after the piles are gone
        .join()
        .unwrap();
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use crate::retire::RetiredList;
    use concurrent_utils::sync::{AtomicUsize, Ordering};
    use crate::test_support::{Arc, Node};
    use crate::thread_piles::{ThreadPile, ThreadPiles};

    /// Two threads claim at once from an empty list. Each `claim` first walks `iter()`
    /// looking for a free pile, so one thread can walk the list while the other publishes a
    /// new pile: the walk reads that pile's `next`, which loom checks against the write in
    /// `claim`. Whatever the interleaving, both new piles must end up in the list.
    ///
    /// Negative control (run 2026-12-03): the publish in `claim` back to `Relaxed`, or the
    /// `head` load in `iter` back to `Relaxed`, each alone gives "Causality violation:
    /// Concurrent read and write accesses".
    #[test]
    fn a_walk_sees_a_new_pile_whole() {
        loom::model(|| {
            let piles = ThreadPiles::new();

            let claimers = (0..2)
                .map(|_| {
                    let piles = piles.clone();
                    loom::thread::spawn(move || {
                        piles.claim();
                    })
                })
                .collect::<Vec<_>>();
            claimers.into_iter().for_each(|c| c.join().unwrap());

            // The orphan, plus one new pile per claimer.
            assert_eq!(
                piles.iter().count(),
                3,
                "a claimed pile is missing from the list"
            );
        })
    }

    /// The model's thread holds a pile while a second thread asks for one: the two must
    /// differ, whatever the interleaving.
    #[test]
    fn two_live_threads_get_two_piles() {
        loom::model(|| {
            let piles = ThreadPiles::new();
            let here = piles.mine() as *const ThreadPile as usize;

            let other = {
                let piles = piles.clone();
                loom::thread::spawn(move || piles.mine() as *const ThreadPile as usize)
            };

            assert_ne!(
                here,
                other.join().unwrap(),
                "two live threads share one pile"
            );
        })
    }

    /// Two threads each claim a pile, push one object and release it, so one thread can
    /// release its pile while the other claims it. No object is lost or freed twice.
    /// (`claim` + `release` directly, not thread exit: loom's `join` returns before a
    /// thread's thread-locals drop, and loom cannot see the ordering of std's `Arc`, which
    /// would make an `Entry` look like it frees the piles unsynchronized.)
    ///
    /// Green with `in_used` `Relaxed`: everything handed to the next owner is an atomic.
    /// Not vacuous (run 2026-12-03): a `panic!` in `claim`'s reuse branch is reached.
    #[test]
    fn a_released_pile_handed_to_a_new_owner_keeps_its_objects() {
        loom::model(|| {
            let piles = ThreadPiles::new();
            let drops = Arc::new(AtomicUsize::new(0));

            let pushers = (0..2)
                .map(|i| {
                    let (piles, drops) = (piles.clone(), drops.clone());
                    loom::thread::spawn(move || {
                        let pile = piles.claim();
                        let node = Box::into_raw(Node::boxed(i, &drops));
                        // SAFETY: `node` came from `Box::into_raw` and is retired once.
                        let _ = unsafe { pile.push(node, 20) };
                        pile.release();
                    })
                })
                .collect::<Vec<_>>();
            pushers.into_iter().for_each(|p| p.join().unwrap());

            // SAFETY: every pusher is joined; nothing else uses the chains.
            let freed: usize = piles
                .iter()
                .map(|pile| unsafe { RetiredList::free_all(pile.take_all()) }.0)
                .sum();
            assert_eq!(freed, 2, "an object was lost or taken twice");
            assert_eq!(drops.load(Ordering::Relaxed), 2);
        })
    }
}
