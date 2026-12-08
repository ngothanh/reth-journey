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

#[cfg(test)]
mod tests {
    use crate::executor::{OffloadedJob, ThreadExecutor};
    use crate::{Executor, OffloadedRound, Tick};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, Weak};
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
