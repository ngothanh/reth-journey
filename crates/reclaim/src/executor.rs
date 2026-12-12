use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Where a domain's rounds run, and who calls its ticks.
///
/// Two come with the crate: [`InlineExecutor`] (used by [`Domain::new`](crate::Domain::new))
/// runs each job on the calling thread; [`ThreadExecutor`] runs them on one background thread
/// and ticks its domains on a timer. An application may bring its own.
///
/// # Contract
///
/// Every implementation must:
///
/// 1. **never wait in `execute` for other jobs:** queue the job, or run it right away;
/// 2. **accept `execute` from inside a job it is running** (a round that starts another round):
///    that job runs *after* the current one, never nested inside it;
/// 3. **while any domain holds it, run every job it accepts, exactly once.** A job is dropped
///    without running — and is then abandoned, by its `Drop` — only when the executor shuts
///    down. [`Domain::cleanup`](crate::Domain::cleanup) relies on this: it waits for a job it
///    submitted;
/// 4. **hold ticks only as `Weak`**, call `tick` from time to time (or never, for an executor
///    without a timer), and drop a tick once it no longer upgrades.
///
/// A job never panics (the domain catches and records everything inside it), so an executor
/// needs no `catch_unwind`.
pub trait Executor: Send + Sync + 'static {
    /// Runs `job` once, now or later, on any thread. See the contract above.
    fn execute(&self, job: Job);

    /// Registers a domain to be ticked: the executor should call [`Tick::tick`] on it from
    /// time to time, so the domain can check its deadline even when nobody retires.
    fn add_tick(&self, tick: Weak<dyn Tick>);
}

pub trait Tick: Send + Sync {
    fn tick(self: Arc<Self>);
}

pub(crate) trait JobBody: Send {
    fn run(self: Box<Self>);

    fn abandon(self: Box<Self>);
}

pub struct Job {
    body: Option<Box<dyn JobBody>>,
}

impl Job {
    pub(crate) fn new(body: impl JobBody + 'static) -> Self {
        Job {
            body: Some(Box::new(body)),
        }
    }

    pub fn run(mut self) {
        if let Some(body) = self.body.take() {
            body.run()
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(body) = self.body.take() {
            body.abandon()
        }
    }
}

pub struct ThreadExecutor {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    ticks: Arc<Mutex<Vec<Weak<dyn Tick>>>>,
}

impl ThreadExecutor {
    pub fn spawn(poll: Duration) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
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
    fn execute(&self, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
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
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

thread_local! {
    static RUNNING: Cell<bool> = Cell::new(false);
    static QUEUED: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::new(VecDeque::new());
}

pub struct InlineExecutor;
struct ClearOnExit;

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
}

impl Executor for InlineExecutor {
    /// Runs `job` on this thread. If this thread is already running a job (a round that
    /// started a round), `job` is queued and runs right after the current one — never
    /// nested inside it (contract point 2).
    fn execute(&self, job: Job) {
        if InlineExecutor::is_running() {
            if let Err(queued) = InlineExecutor::defer(Box::new(move || job.run())) {
                queued();
            }
            return;
        }

        if RUNNING.try_with(|flag| flag.set(true)).is_err() {
            job.run();
            return;
        }
        let _clear = ClearOnExit;

        job.run();
        while let Some(next) = QUEUED
            .try_with(|queue| queue.borrow_mut().pop_front())
            .ok()
            .flatten()
        {
            next();
        }
    }

    fn add_tick(&self, _tick: Weak<dyn Tick>) {}
}

#[cfg(test)]
mod thread_executor_tests {
    use crate::executor::{JobBody, ThreadExecutor};
    use crate::{Executor, Job, Tick};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::thread::yield_now;
    use std::time::Duration;

    struct RecordingJob(Arc<Mutex<Vec<String>>>);

    impl JobBody for RecordingJob {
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

        executor.execute(Job::new(RecordingJob(log.clone())));
        drop(executor);

        assert_eq!(*log.lock().unwrap(), ["reclaim-executor"]);
        assert_ne!(thread::current().name(), Some("reclaim-executor"));
    }

    #[test]
    fn a_round_dropped_without_running_is_abandoned() {
        let log = Arc::new(Mutex::new(Vec::new()));

        let round = Job::new(RecordingJob(log.clone()));
        drop(round); // never run

        assert_eq!(*log.lock().unwrap(), ["abandoned"]);
    }

    struct KillTheThread;

    impl JobBody for KillTheThread {
        fn run(self: Box<Self>) {
            panic!("The executor thread dies here");
        }

        fn abandon(self: Box<Self>) {}
    }

    #[test]
    fn a_round_sent_to_the_stop_executor_is_abandoned() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let first_round = Job::new(KillTheThread);
        let second_round = Job::new(RecordingJob(log.clone()));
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

        executor.execute(Job::new(KillTheThread));
        for _ in 0..100 {
            executor.execute(Job::new(RecordingJob(log.clone())));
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

    impl JobBody for SlowJob {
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
            executor.execute(Job::new(SlowJob));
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

    impl JobBody for FinishesLate {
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

        executor.execute(Job::new(FinishesLate(finished.clone())));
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

    impl JobBody for DropsItsOwnExecutor {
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

        executor.execute(Job::new(DropsItsOwnExecutor {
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

#[cfg(all(test, not(loom)))]
mod inline_executor_tests {
    use crate::executor::{InlineExecutor, JobBody, RUNNING};
    use crate::{Executor, Job};
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A test job: runs a closure. Abandoning it does nothing.
    struct FnJob(Box<dyn FnOnce() + Send>);

    impl JobBody for FnJob {
        fn run(self: Box<Self>) {
            (self.0)()
        }
        fn abandon(self: Box<Self>) {}
    }

    fn job(f: impl FnOnce() + Send + 'static) -> Job {
        Job::new(FnJob(Box::new(f)))
    }

    fn is_running() -> bool {
        RUNNING.try_with(|flag| flag.get()).unwrap_or(false)
    }

    thread_local! {
        static DEPTH: Cell<usize> = const { Cell::new(0) };
        static MAX_DEPTH: Cell<usize> = const { Cell::new(0) };
    }

    /// A job that, while it runs, starts the next one — like a node whose `reclaim`
    /// retires its child. Records how many of these jobs are on the stack at once.
    fn job_that_starts(remaining: usize) {
        DEPTH.with(|d| d.set(d.get() + 1));
        MAX_DEPTH.with(|m| m.set(m.get().max(DEPTH.with(|d| d.get()))));
        if remaining > 0 {
            InlineExecutor.execute(job(move || job_that_starts(remaining - 1)));
        }
        DEPTH.with(|d| d.set(d.get() - 1));
    }

    #[test]
    fn a_job_runs_before_execute_returns() {
        let ran = Arc::new(AtomicUsize::new(0));
        let r = ran.clone();

        InlineExecutor.execute(job(move || {
            r.fetch_add(1, Ordering::Relaxed);
        }));

        assert_eq!(ran.load(Ordering::Relaxed), 1);
        assert!(!is_running(), "the flag is off once the loop ends");
    }

    #[test]
    fn a_10_000_long_chain_stays_one_job_deep() {
        InlineExecutor.execute(job(|| job_that_starts(10_000)));

        assert_eq!(MAX_DEPTH.with(|m| m.get()), 1);
        assert!(!is_running());
    }

    #[test]
    fn jobs_started_inside_a_job_run_after_it_in_order() {
        let log = Arc::new(Mutex::new(Vec::new()));

        let l = log.clone();
        InlineExecutor.execute(job(move || {
            for n in 1..=3 {
                let l = l.clone();
                InlineExecutor.execute(job(move || l.lock().unwrap().push(n)));
            }
            l.lock().unwrap().push(0); // the outer job finishes before any queued one
        }));

        assert_eq!(*log.lock().unwrap(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_queued_job_can_queue_more() {
        let log = Arc::new(Mutex::new(Vec::new()));

        let l = log.clone();
        InlineExecutor.execute(job(move || {
            let l2 = l.clone();
            InlineExecutor.execute(job(move || {
                l2.lock().unwrap().push("first queued");
                let l3 = l2.clone();
                // queued while the queue is being drained: it must still run
                InlineExecutor.execute(job(move || l3.lock().unwrap().push("queued by it")));
            }));
            l.lock().unwrap().push("outer");
        }));

        assert_eq!(
            *log.lock().unwrap(),
            ["outer", "first queued", "queued by it"]
        );
    }

    /// Runs a job through the inline executor from a thread-local destructor.
    struct ExecutesOnDrop(Arc<AtomicUsize>);

    impl Drop for ExecutesOnDrop {
        fn drop(&mut self) {
            let ran = self.0.clone();
            InlineExecutor.execute(job(move || {
                ran.fetch_add(1, Ordering::Relaxed);
            }));
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    thread_local! {
        static AT_EXIT: RefCell<Option<ExecutesOnDrop>> = const { RefCell::new(None) };
    }

    #[test]
    fn execute_while_the_thread_exits_runs_the_job_and_does_not_abort() {
        let ran = Arc::new(AtomicUsize::new(0));

        let r = ran.clone();
        std::thread::spawn(move || {
            AT_EXIT.with(|slot| *slot.borrow_mut() = Some(ExecutesOnDrop(r)));
            InlineExecutor.execute(job(|| {})); // registers the executor's thread-locals
        })
        .join()
        .unwrap();

        assert_eq!(
            ran.load(Ordering::Relaxed),
            2,
            "the job ran, the drop finished"
        );
    }
}
