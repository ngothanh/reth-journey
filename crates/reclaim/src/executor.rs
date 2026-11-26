use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) trait Executor: Send + Sync + 'static {
    fn execute(&self, round: OffloadedRound);

    fn add_tick(&self, tick: Weak<dyn Tick>);
}

pub trait Tick: Send + Sync {
    fn tick(&self);
}

pub trait OffloadedJob: Send {
    fn run(self: Box<Self>);

    fn abandon(self: Box<Self>);
}

pub(crate) struct OffloadedRound {
    job: Option<Box<dyn OffloadedJob>>,
}

impl OffloadedRound {
    pub(crate) fn new(job: impl OffloadedJob + 'static) -> Self {
        OffloadedRound {
            job: Some(Box::new(job)),
        }
    }

    pub(crate) fn run(mut self) {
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

pub(crate) struct ThreadExecutor {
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
