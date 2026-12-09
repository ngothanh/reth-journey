use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub trait Executor: Send + Sync + 'static {
    fn execute(&self, round: OffloadedRound);

    fn add_tick(&self, tick: Weak<dyn Tick>);
}

pub trait Tick: Send + Sync {
    fn tick(self: Arc<Self>);
}

pub(crate) trait OffloadedJob: Send {
    fn run(self: Box<Self>);

    fn abandon(self: Box<Self>);
}

pub struct OffloadedRound {
    job: Option<Box<dyn OffloadedJob>>,
}

impl OffloadedRound {
    pub(crate) fn new(job: impl OffloadedJob + 'static) -> Self {
        OffloadedRound {
            job: Some(Box::new(job)),
        }
    }

    pub fn run(mut self) {
        if let Some(job) = self.job.take() {
            job.run()
        }
    }
}

impl Drop for OffloadedRound {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.abandon()
        }
    }
}

pub struct ThreadExecutor {
    tx: Option<mpsc::Sender<OffloadedRound>>,
    thread: Option<JoinHandle<()>>,
    ticks: Arc<Mutex<Vec<Weak<dyn Tick>>>>,
}

impl ThreadExecutor {
    pub fn spawn(poll: Duration) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<OffloadedRound>();
        let ticks: Arc<Mutex<Vec<Weak<dyn Tick>>>> = Arc::new(Mutex::new(Vec::new()));

        let thread = {
            let ticks = Arc::clone(&ticks);
            thread::Builder::new()
                .name("reclaim-executor".into())
                .spawn(move || {
                    let mut next_tick = Instant::now() + poll;
                    loop {
                        let wait = next_tick.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(wait) {
                            Ok(round) => round.run(),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                        if Instant::now() >= next_tick {
                            let live: Vec<Arc<dyn Tick>> = {
                                let mut ticks = ticks.lock().unwrap();
                                ticks.retain(|t| t.strong_count() > 0);
                                ticks.iter().filter_map(Weak::upgrade).collect()
                            };
                            for tick in live {
                                tick.tick();
                            }
                            next_tick = Instant::now() + poll;
                        }
                    }
                })
                .expect("failed to spawn the reclaim executor thread")
        };

        Arc::new(ThreadExecutor {
            tx: Some(tx),
            thread: Some(thread),
            ticks,
        })
    }
}

impl Executor for ThreadExecutor {
    fn execute(&self, round: OffloadedRound) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(round);
        }
    }

    fn add_tick(&self, tick: Weak<dyn Tick>) {
        self.ticks.lock().unwrap().push(tick);
    }
}

impl Drop for ThreadExecutor {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

// Under loom, every model thread runs on one OS thread, so std's `thread_local!` would be
// shared by all of them. loom's version gives each model thread its own.
#[cfg(loom)]
use loom::thread_local;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

thread_local! {
    static RUNNING: Cell<bool> = Cell::new(false);
    static QUEUED: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::new(VecDeque::new());
}

pub struct InlineExecutor;
struct ClearOnExit;

/// A job that panicked: its panic payload, for whoever decides what happens next.
pub(crate) struct Failed {
    pub(crate) payload: Box<dyn Any + Send>,
}

impl Drop for ClearOnExit {
    fn drop(&mut self) {
        // Clears the flag when `run_or_defer` returns, also when something panics.
        let _ = RUNNING.try_with(|flag| flag.set(false));
    }
}

impl InlineExecutor {
    /// True while this thread is inside a round. False if the flag is already gone (the thread
    /// is exiting): no round of ours is running on it any more.
    fn is_running() -> bool {
        RUNNING.try_with(|flag| flag.get()).unwrap_or(false)
    }

    /// Queues `job` behind the current round. If the queue is already gone (the thread is
    /// exiting), gives `job` back instead of losing it.
    fn defer(job: Box<dyn FnOnce()>) -> Result<(), Box<dyn FnOnce()>> {
        let mut slot = Some(job);
        match QUEUED.try_with(|queue| queue.borrow_mut().push_back(slot.take().unwrap())) {
            Ok(()) => Ok(()),
            Err(_) => Err(slot.take().unwrap()),
        }
    }

    /// The only way in. Runs `job` as a round on this thread.
    ///
    /// If this thread is already inside a round, `job` is queued, runs after that round, and
    /// this call returns no failures (the outer call reports them). Otherwise this thread
    /// becomes the outer loop: it runs `job`, then pops and runs queued jobs until the queue
    /// is empty, and returns every job that panicked, in the order they ran. The caller never
    /// checks anything first, so it cannot nest rounds by forgetting to.
    ///
    /// If the thread is exiting (the thread-locals are gone), `job` runs directly, without
    /// flattening, and its panic, if any, is returned.
    ///
    /// Returns an empty `Vec` (no allocation) when nothing panicked.
    #[must_use = "a failed round must be reported or retried, not dropped silently"]
    pub(crate) fn run_or_defer(job: Box<dyn FnOnce()>) -> Vec<Failed> {
        let mut failed = Vec::new();

        if InlineExecutor::is_running() {
            return match InlineExecutor::defer(job) {
                Ok(()) => failed,
                // The flag is there but the queue is gone: run it now rather than lose it.
                Err(job) => {
                    InlineExecutor::run_caught(job, &mut failed);
                    failed
                }
            };
        }

        if RUNNING.try_with(|flag| flag.set(true)).is_err() {
            // The thread is exiting: no flag, no queue. Run the job directly.
            InlineExecutor::run_caught(job, &mut failed);
            return failed;
        }
        let _clear = ClearOnExit;

        let mut next = Some(job);
        while let Some(job) = next {
            InlineExecutor::run_caught(job, &mut failed);
            // Let go of the queue before the next job runs: the job may call
            // `run_or_defer`, which borrows the queue again.
            next = QUEUED
                .try_with(|queue| queue.borrow_mut().pop_front())
                .ok()
                .flatten();
        }
        failed
    }

    /// Inside a round: queues `job(value)` to run after it, and returns `None`. Otherwise —
    /// or if the thread is exiting — hands `value` back, so the caller still owns it and can
    /// offload it or run it. A value handed back proves this thread is not in a round.
    ///
    /// The value is kept apart from `job` until the last moment: a closure that captured it
    /// could not give it back.
    pub(crate) fn try_defer<T: 'static>(value: T, job: impl FnOnce(T) + 'static) -> Option<T> {
        if !InlineExecutor::is_running() {
            return Some(value);
        }
        let shared = Rc::new(Cell::new(Some(value)));
        let in_job = Rc::clone(&shared);
        let queued = InlineExecutor::defer(Box::new(move || {
            if let Some(value) = in_job.take() {
                job(value)
            }
        }));
        match queued {
            Ok(()) => None,
            Err(_) => shared.take(),
        }
    }

    /// Runs one job, recording its panic instead of letting it unwind.
    fn run_caught(job: Box<dyn FnOnce()>, failed: &mut Vec<Failed>) {
        // AssertUnwindSafe: after a panic only the queue and the flag are touched again, and
        // both are consistent between jobs (no borrow is held while a job runs).
        if let Err(payload) = catch_unwind(AssertUnwindSafe(job)) {
            failed.push(Failed { payload });
        }
    }
    /// Panics if this thread is inside a round: `what` would deadlock there (a `cleanup()`
    /// that waits for rounds, one of which is the round it is running in). Does nothing if
    /// the thread is exiting.
    pub(crate) fn assert_not_running(what: &str) {
        if InlineExecutor::is_running() {
            panic!("`{what}` called inside a round on this thread: it would wait for itself");
        }
    }
}

impl Executor for InlineExecutor {
    fn execute(&self, round: OffloadedRound) {
        todo!()
    }

    fn add_tick(&self, _tick: Weak<dyn Tick>) {}
}

impl Drop for InlineExecutor {
    fn drop(&mut self) {
        todo!()
    }
}

#[cfg(test)]
mod thread_executor_tests {
    use crate::executor::{OffloadedJob, ThreadExecutor};
    use crate::{Executor, OffloadedRound, Tick};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::thread::yield_now;
    use std::time::Duration;

    struct RecordingJob(Arc<Mutex<Vec<String>>>);

    impl OffloadedJob for RecordingJob {
        fn run(self: Box<Self>) {
            self.0
                .lock()
                .unwrap()
                .push(thread::current().name().unwrap_or("?").to_string());
        }

        fn abandon(self: Box<Self>) {
            self.0.lock().unwrap().push("abandoned".to_string());
        }
    }

    #[test]
    fn a_round_runs_on_the_executor_thread() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let executor = ThreadExecutor::spawn(Duration::from_millis(10));

        executor.execute(OffloadedRound::new(RecordingJob(log.clone())));
        drop(executor);

        assert_eq!(*log.lock().unwrap(), ["reclaim-executor"]);
        assert_ne!(thread::current().name(), Some("reclaim-executor"));
    }

    #[test]
    fn a_round_dropped_without_running_is_abandoned() {
        let log = Arc::new(Mutex::new(Vec::new()));

        let round = OffloadedRound::new(RecordingJob(log.clone()));
        drop(round); // never run

        assert_eq!(*log.lock().unwrap(), ["abandoned"]);
    }

    struct KillTheThread;

    impl OffloadedJob for KillTheThread {
        fn run(self: Box<Self>) {
            panic!("The executor thread dies here");
        }

        fn abandon(self: Box<Self>) {}
    }

    #[test]
    fn a_round_sent_to_the_stop_executor_is_abandoned() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let first_round = OffloadedRound::new(KillTheThread);
        let second_round = OffloadedRound::new(RecordingJob(log.clone()));
        let executor = ThreadExecutor::spawn(Duration::from_millis(10));

        executor.execute(first_round); //die
        while !executor.thread.as_ref().unwrap().is_finished() {
            yield_now();
        }
        executor.execute(second_round);

        assert_eq!(*log.lock().unwrap(), ["abandoned"]);
    }

    #[test]
    fn rounds_sent_while_the_executor_dies_are_all_abandoned() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let executor = ThreadExecutor::spawn(Duration::from_secs(60));

        executor.execute(OffloadedRound::new(KillTheThread));
        for _ in 0..100 {
            executor.execute(OffloadedRound::new(RecordingJob(log.clone())));
        }

        while !executor.thread.as_ref().unwrap().is_finished() {
            yield_now();
        }

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 100, "every round ended — none lost");
        assert!(
            log.iter().all(|e| e == "abandoned"),
            "the killer ran first, so none ran"
        );
    }

    struct CountingTick(AtomicUsize);

    impl Tick for CountingTick {
        fn tick(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct SlowJob;

    impl OffloadedJob for SlowJob {
        fn run(self: Box<Self>) {
            thread::sleep(Duration::from_micros(100));
        }

        fn abandon(self: Box<Self>) {}
    }

    #[test]
    fn ticks_arrive_on_schedule_even_under_a_steady_stream_of_rounds() {
        let executor = ThreadExecutor::spawn(Duration::from_millis(10));
        let counting = Arc::new(CountingTick(AtomicUsize::new(0)));
        let tick: Arc<dyn Tick> = counting.clone();
        executor.add_tick(Arc::downgrade(&tick));

        for _ in 0..2_000 {
            executor.execute(OffloadedRound::new(SlowJob));
        }
        drop(executor);

        let ticks = counting.0.load(Ordering::Relaxed);
        assert!(ticks >= 5, "only {ticks} ticks while the executor was busy");
    }

    #[test]
    fn a_dead_tick_is_removed() {
        let executor = ThreadExecutor::spawn(Duration::from_millis(5));
        let live = Arc::new(CountingTick(AtomicUsize::new(0)));
        let live_tick: Arc<dyn Tick> = live.clone();
        let dead_tick: Arc<dyn Tick> = Arc::new(CountingTick(AtomicUsize::new(0)));
        executor.add_tick(Arc::downgrade(&live_tick));
        executor.add_tick(Arc::downgrade(&dead_tick));

        drop(dead_tick);
        while live.0.load(Ordering::Relaxed) < 3 {
            yield_now(); // wait until a few tick passes have run
        }

        assert_eq!(
            executor.ticks.lock().unwrap().len(),
            1,
            "only the live tick is kept"
        );
    }

    struct FinishesLate(Arc<AtomicUsize>);

    impl OffloadedJob for FinishesLate {
        fn run(self: Box<Self>) {
            thread::sleep(Duration::from_millis(50));
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn abandon(self: Box<Self>) {}
    }

    #[test]
    fn drop_join_the_thread() {
        let finished = Arc::new(AtomicUsize::new(0));
        let executor = ThreadExecutor::spawn(Duration::from_secs(60));

        executor.execute(OffloadedRound::new(FinishesLate(finished.clone())));
        drop(executor); // closes the channel, then waits for the thread

        assert_eq!(
            finished.load(Ordering::Relaxed),
            1,
            "drop returned only after the queued round had run and the thread had ended"
        );
    }

    struct DropsItsOwnExecutor {
        executor: Option<Arc<ThreadExecutor>>,
        go: std::sync::mpsc::Receiver<()>,
        done: std::sync::mpsc::Sender<String>,
    }

    impl OffloadedJob for DropsItsOwnExecutor {
        fn run(mut self: Box<Self>) {
            self.go.recv().unwrap();
            drop(self.executor.take());
            let on = thread::current().name().unwrap_or("?").to_string();
            self.done.send(on).unwrap();
        }

        fn abandon(self: Box<Self>) {}
    }

    #[test]
    fn a_drop_that_run_on_the_executor_thread_returns_instead_of_hanging() {
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let executor = ThreadExecutor::spawn(Duration::from_secs(60));

        executor.execute(OffloadedRound::new(DropsItsOwnExecutor {
            executor: Some(executor.clone()),
            go: go_rx,
            done: done_tx,
        }));
        drop(executor);
        go_tx.send(()).unwrap();

        let dropped_on = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Drop on the executor thread hung");
        assert_eq!(
            dropped_on, "reclaim-executor",
            "the last Arc was dropped on the executor"
        );
    }
}

mod inline_executor_tests {
    #[cfg(all(test, not(loom)))]
    mod tests {
        use crate::InlineExecutor;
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
                let inner = InlineExecutor::run_or_defer(Box::new(move || {
                    round_that_starts(remaining - 1)
                }));
                assert!(inner.is_empty());
            }
            DEPTH.with(|d| d.set(d.get() - 1));
        }

        #[test]
        fn a_10_000_long_chain_stays_one_round_deep() {
            // Negative control: in `round_that_starts`, call the next round directly instead
            // of through `run_or_defer` — the maximum depth becomes 10,001.
            let failed = InlineExecutor::run_or_defer(Box::new(|| round_that_starts(10_000)));

            assert!(failed.is_empty());
            assert_eq!(MAX_DEPTH.with(|m| m.get()), 1);
            assert!(!InlineExecutor::is_running());
        }

        #[test]
        fn deferred_rounds_run_after_the_outer_one_in_order() {
            let log = Rc::new(RefCell::new(Vec::new()));

            let l = log.clone();
            let failed = InlineExecutor::run_or_defer(Box::new(move || {
                for n in 1..=3 {
                    let l = l.clone();
                    let _ = InlineExecutor::run_or_defer(Box::new(move || l.borrow_mut().push(n)));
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
            let failed = InlineExecutor::run_or_defer(Box::new(move || {
                let l2 = l.clone();
                let _ = InlineExecutor::run_or_defer(Box::new(move || {
                    l2.borrow_mut().push("first deferred");
                    let l3 = l2.clone();
                    // queued while the queue is being drained: it must still run
                    let _ = InlineExecutor::run_or_defer(Box::new(move || {
                        l3.borrow_mut().push("deferred by it")
                    }));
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
            let failed = InlineExecutor::run_or_defer(Box::new(move || {
                let (a, b) = (l.clone(), l.clone());
                let _ = InlineExecutor::run_or_defer(Box::new(move || a.borrow_mut().push("A")));
                let _ = InlineExecutor::run_or_defer(Box::new(|| panic!("boom")));
                let _ = InlineExecutor::run_or_defer(Box::new(move || b.borrow_mut().push("B")));
            }));

            assert_eq!(*log.borrow(), ["A", "B"]);
            assert_eq!(failed.len(), 1);
            assert_eq!(failed[0].payload.downcast_ref::<&str>(), Some(&"boom"));
            assert!(
                !InlineExecutor::is_running(),
                "the flag is off after a panic"
            );
            assert!(
                InlineExecutor::run_or_defer(Box::new(|| {})).is_empty(),
                "the next round runs normally"
            );
        }

        #[test]
        fn a_call_from_inside_a_round_reports_nothing_itself() {
            let inner_result = Rc::new(Cell::new(None));

            let r = inner_result.clone();
            let failed = InlineExecutor::run_or_defer(Box::new(move || {
                // this job will panic, but it only runs later: the outer call reports it
                let inner = InlineExecutor::run_or_defer(Box::new(|| panic!("later")));
                r.set(Some(inner.len()));
            }));

            assert_eq!(
                inner_result.get(),
                Some(0),
                "the inner call returned an empty Vec"
            );
            assert_eq!(failed.len(), 1, "the outer call reported the failure");
        }

        // ---- try_defer, assert_not_in_round (L33 / A3)

        #[test]
        fn try_defer_outside_a_round_hands_the_value_back() {
            let ran = Rc::new(Cell::new(false));

            let r = ran.clone();
            let back = InlineExecutor::try_defer(7, move |_| r.set(true));

            assert_eq!(back, Some(7));
            assert!(!ran.get(), "the job is dropped, never called");
        }

        #[test]
        fn try_defer_inside_a_round_queues_the_job_with_its_value() {
            let log = Rc::new(RefCell::new(Vec::new()));

            let l = log.clone();
            let failed = InlineExecutor::run_or_defer(Box::new(move || {
                let l2 = l.clone();
                let back = InlineExecutor::try_defer(7, move |v| l2.borrow_mut().push(v));
                assert!(
                    back.is_none(),
                    "inside a round: queued, nothing handed back"
                );
                l.borrow_mut().push(0); // the outer round finishes first
            }));

            assert!(failed.is_empty());
            assert_eq!(
                *log.borrow(),
                [0, 7],
                "the queued job ran after, with the value"
            );
        }

        #[test]
        fn assert_not_in_round_passes_outside_and_panics_inside() {
            InlineExecutor::assert_not_running("cleanup"); // outside: nothing happens

            let failed = InlineExecutor::run_or_defer(Box::new(|| {
                InlineExecutor::assert_not_running("cleanup")
            }));

            assert_eq!(failed.len(), 1);
            let message = failed[0].payload.downcast_ref::<String>().unwrap();
            assert!(
                message.contains("`cleanup` called inside a round"),
                "{message}"
            );
            assert!(!InlineExecutor::is_running());
        }

        /// A value kept in a thread-local whose `Drop` uses the flattener: what a structure
        /// kept in a thread-local does when it retires objects as the thread exits.
        struct UsesFlattenOnDrop(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for UsesFlattenOnDrop {
            fn drop(&mut self) {
                let ran = self.0.clone();
                let failed = InlineExecutor::run_or_defer(Box::new(move || {
                    ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }));
                assert!(failed.is_empty());
                let back = InlineExecutor::try_defer(5, |_| {});
                assert_eq!(
                    back,
                    Some(5),
                    "not in a round (or exiting): the value comes back"
                );
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        thread_local! {
            static AT_EXIT: RefCell<Option<UsesFlattenOnDrop>> = const { RefCell::new(None) };
        }

        #[test]
        fn using_the_flattener_while_the_thread_exits_does_not_abort() {
            // Destruction order of thread-locals is up to the platform. This thread touches
            // AT_EXIT first and the flattener's thread-locals last, so where they are dropped
            // in reverse order (the usual case), the flattener's are gone by the time AT_EXIT
            // drops — and the try_with fallbacks are what run.
            //
            // Only DEFERRED can be gone: IS_IN_ROUND is a Cell<bool>, which has no destructor,
            // so it stays readable while the thread exits.
            //
            // Negative control (run 2026-11-27, macOS): pop DEFERRED with `with` instead of
            // `try_with` in run_or_defer — the process aborts with "thread local panicked on
            // drop, aborting".
            let ran = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let r = ran.clone();
            std::thread::spawn(move || {
                AT_EXIT.with(|slot| *slot.borrow_mut() = Some(UsesFlattenOnDrop(r)));
                let failed = InlineExecutor::run_or_defer(Box::new(|| {})); // registers the flattener's thread-locals
                assert!(failed.is_empty());
            })
            .join()
            .unwrap();

            assert_eq!(
                ran.load(std::sync::atomic::Ordering::Relaxed),
                2,
                "the job ran, the drop finished"
            );
        }
    }
}
