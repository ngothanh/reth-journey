//! A round inside a round runs after it, not inside it.
//!
//! Freeing an object can retire more objects, and a retire can make this thread the
//! owner of another round. Run inline, that round would start inside the current one,
//! and a long chain of such objects would nest rounds until the stack overflows. Here a
//! round that starts while this thread is already in one is queued instead, and the
//! outermost call runs the queue as a loop: the stack stays one round deep.
//!
//! One queue per thread, shared by every domain: a round in one domain can retire into
//! another, and that round must wait too.
//!
//! A job that panics does not stop the others: the panic is caught, the job is recorded
//! as failed, and the loop goes on. The failures are returned to whoever started the
//! outer loop, which decides what to do — report them, or start a new round. A failed job
//! itself cannot run again: it was an `FnOnce` and has been consumed.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};

// Under loom, every model thread runs on one OS thread, so std's `thread_local!` would be
// shared by all of them. loom's version gives each model thread its own.
#[cfg(loom)]
use loom::thread_local;

thread_local! {
    static IS_IN_ROUND: Cell<bool> = Cell::new(false);
    static DEFERRED: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::new(VecDeque::new());
}

fn is_in_round() -> bool {
    IS_IN_ROUND.with(|flag| flag.get())
}

/// A job that panicked: its panic payload, for whoever decides what happens next.
pub(crate) struct Failed {
    pub(crate) payload: Box<dyn Any + Send>,
}

/// The only way in. Runs `job` as a round on this thread.
///
/// If this thread is already inside a round, `job` is queued, runs after that round, and
/// this call returns no failures (the outer call reports them). Otherwise this thread
/// becomes the outer loop: it runs `job`, then pops and runs queued jobs until the queue
/// is empty, and returns every job that panicked, in the order they ran. The caller never
/// checks anything first, so it cannot nest rounds by forgetting to.
///
/// Returns an empty `Vec` (no allocation) when nothing panicked.
#[must_use = "a failed round must be reported or retried, not dropped silently"]
pub(crate) fn run_or_defer(job: Box<dyn FnOnce()>) -> Vec<Failed> {
    if is_in_round() {
        DEFERRED.with(|queue| queue.borrow_mut().push_back(job));
        return Vec::new();
    }

    IS_IN_ROUND.with(|flag| flag.set(true));
    let _clear = ClearOnExit;

    let mut failed = Vec::new();
    let mut next = Some(job);
    while let Some(job) = next {
        if let Err(payload) = catch_unwind(AssertUnwindSafe(job)) {
            failed.push(Failed { payload });
        }
        next = DEFERRED.with(|queue| queue.borrow_mut().pop_front());
    }
    failed
}

struct ClearOnExit;

impl Drop for ClearOnExit {
    fn drop(&mut self) {
        IS_IN_ROUND.with(|flag| flag.set(false));
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::{is_in_round, run_or_defer};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    thread_local! {
        static DEPTH: Cell<usize> = const { Cell::new(0) };
        static MAX_DEPTH: Cell<usize> = const { Cell::new(0) };
    }

    /// A round that, while it runs, starts the next one — like a node whose `reclaim`
    /// retires its child. Records how many rounds are on the stack at once.
    fn round_that_starts(remaining: usize) {
        DEPTH.with(|d| d.set(d.get() + 1));
        MAX_DEPTH.with(|m| m.set(m.get().max(DEPTH.with(|d| d.get()))));
        if remaining > 0 {
            let inner = run_or_defer(Box::new(move || round_that_starts(remaining - 1)));
            assert!(inner.is_empty());
        }
        DEPTH.with(|d| d.set(d.get() - 1));
    }

    #[test]
    fn a_10_000_long_chain_stays_one_round_deep() {
        // Negative control: in `round_that_starts`, call the next round directly instead
        // of through `run_or_defer` — the maximum depth becomes 10,001.
        let failed = run_or_defer(Box::new(|| round_that_starts(10_000)));

        assert!(failed.is_empty());
        assert_eq!(MAX_DEPTH.with(|m| m.get()), 1);
        assert!(!is_in_round());
    }

    #[test]
    fn deferred_rounds_run_after_the_outer_one_in_order() {
        let log = Rc::new(RefCell::new(Vec::new()));

        let l = log.clone();
        let failed = run_or_defer(Box::new(move || {
            for n in 1..=3 {
                let l = l.clone();
                let _ = run_or_defer(Box::new(move || l.borrow_mut().push(n)));
            }
            l.borrow_mut().push(0); // the outer round finishes before any deferred one
        }));

        assert!(failed.is_empty());
        assert_eq!(*log.borrow(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_deferred_round_can_defer_more() {
        let log = Rc::new(RefCell::new(Vec::new()));

        let l = log.clone();
        let failed = run_or_defer(Box::new(move || {
            let l2 = l.clone();
            let _ = run_or_defer(Box::new(move || {
                l2.borrow_mut().push("first deferred");
                let l3 = l2.clone();
                // queued while the queue is being drained: it must still run
                let _ = run_or_defer(Box::new(move || l3.borrow_mut().push("deferred by it")));
            }));
            l.borrow_mut().push("outer");
        }));

        assert!(failed.is_empty());
        assert_eq!(*log.borrow(), ["outer", "first deferred", "deferred by it"]);
    }

    #[test]
    fn a_panicking_round_is_recorded_and_the_others_still_run() {
        let log = Rc::new(RefCell::new(Vec::new()));

        let l = log.clone();
        let failed = run_or_defer(Box::new(move || {
            let (a, b) = (l.clone(), l.clone());
            let _ = run_or_defer(Box::new(move || a.borrow_mut().push("A")));
            let _ = run_or_defer(Box::new(|| panic!("boom")));
            let _ = run_or_defer(Box::new(move || b.borrow_mut().push("B")));
        }));

        assert_eq!(*log.borrow(), ["A", "B"]);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].payload.downcast_ref::<&str>(), Some(&"boom"));
        assert!(!is_in_round(), "the flag is off after a panic");
        assert!(run_or_defer(Box::new(|| {})).is_empty(), "the next round runs normally");
    }

    #[test]
    fn a_call_from_inside_a_round_reports_nothing_itself() {
        let inner_result = Rc::new(Cell::new(None));

        let r = inner_result.clone();
        let failed = run_or_defer(Box::new(move || {
            // this job will panic, but it only runs later: the outer call reports it
            let inner = run_or_defer(Box::new(|| panic!("later")));
            r.set(Some(inner.len()));
        }));

        assert_eq!(inner_result.get(), Some(0), "the inner call returned an empty Vec");
        assert_eq!(failed.len(), 1, "the outer call reported the failure");
    }
}
