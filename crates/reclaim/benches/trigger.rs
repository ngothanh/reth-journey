//! Cost of the trigger's shared `count` when many threads retire at the same time (C4, L29).
//!
//! Every retire does one `fetch_add` on one shared `count`. Part 8 measured what one
//! shared `head` costs with eight threads (≈ 125 ns per compare-exchange, whole
//! machine). The question here: is the count the same problem, and do chains fix it?
//!
//! ## Groups
//!
//! - `per_object` — `on_retire(1)` for every object, the clock replaced by `|| 0`.
//! - `per_chain` — `on_retire(20)` once per 20 objects, as a chain from C2 would.
//! - `clock` — `per_object` with the real clock (`now_ns`): 999 of 1,000 retires read it.
//! - `control` — each thread `fetch_add`s its own padded counter. Nothing is shared, so
//!   no shared count can do better on this machine.
//!
//! Every 1,000th retire wins a round; the wrapper ends it at once, as if the round freed
//! everything it took, so the count is measured, not rounds.
//!
//! ## Prediction (written before the first run)
//!
//! Only a direction was predicted, no numbers (2026-11-15): **`per_chain` is faster than
//! `per_object`.** No number per cell, and no answer to whether `per_object` at 8
//! threads costs about Part 8's one head or clearly less — the record says so.
//!
//! ## Measured (2026-11-15, one run, mean of criterion's samples)
//!
//! ns per retired object, whole machine:
//!
//! | threads | `per_object` | `per_chain` | `clock` | `control` |
//! |--------:|-------------:|------------:|--------:|----------:|
//! | 1       | 1.94         | 0.064       | 24.7    | 2.06      |
//! | 2       | 4.35         | 0.30        | 37.7    | 1.04      |
//! | 4       | 7.91         | 0.42        | 37.4    | 0.53      |
//! | 8       | 16.8         | 1.16        | 36.3    | 0.30      |
//!
//! - **The direction held.** Chains are 30× cheaper per object at 1 thread and 14× at 8:
//!   one `fetch_add` (≈ 1.3 ns alone) spread over 20 objects.
//! - **`fetch_add` is not Part 8's one head.** 16.8 ns at 8 threads, against ≈ 125 ns for
//!   the compare-exchange loop on one `head`: ≈ 7.5× cheaper. It still moves the line on
//!   every retire, but it never fails and retries. It is still ≈ 57× the control (0.30).
//! - **Per chain at 8 threads is ≈ 4× the control** (1.16 against 0.30).
//! - **The clock is the biggest cost, and it does not scale.** One `now_ns()` adds
//!   ≈ 22.7 ns per retire at 1 thread (24.7 − 1.94), 12× the count itself. With more
//!   threads the whole-machine time *rises* to ≈ 37 ns and stays flat from 2 to 8
//!   threads: the machine as a whole reads the clock no faster with 8 threads than with 2.
//!   Why is not explained yet; a bench of `now_ns()` alone across threads would show
//!   whether the clock read itself serializes.
//!
//! ## How it is measured
//!
//! - Threads wait on a `Barrier`; the clock runs from the barrier to the last `join`.
//! - The unit is time per retired object **for the whole machine**: elapsed time divided
//!   by all objects. One thread sees `threads ×` that.
//!
//! Machine: Apple M2, 4 performance cores + 4 efficiency cores, 128-byte lines.

use concurrent_utils::CachePadded;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use reclaim::bench_internals::{now_ns, Trigger};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Barrier;
use std::time::{Duration, Instant};

const CHAIN_LEN: usize = 20;

/// One way to count `per_thread` retired objects on thread `thread`.
trait Counting: Sync {
    fn new(threads: usize) -> Self;
    fn count(&self, thread: usize, per_thread: usize);
}

struct PerObject(Trigger);
impl Counting for PerObject {
    fn new(_: usize) -> Self {
        PerObject(Trigger::new())
    }
    fn count(&self, _: usize, per_thread: usize) {
        for _ in 0..per_thread {
            self.0.on_retire(1, || 0);
        }
    }
}

struct PerChain(Trigger);
impl Counting for PerChain {
    fn new(_: usize) -> Self {
        PerChain(Trigger::new())
    }
    fn count(&self, _: usize, per_thread: usize) {
        for _ in 0..per_thread / CHAIN_LEN {
            self.0.on_retire(CHAIN_LEN as isize, || 0);
        }
    }
}

struct WithClock(Trigger);
impl Counting for WithClock {
    fn new(_: usize) -> Self {
        WithClock(Trigger::new())
    }
    fn count(&self, _: usize, per_thread: usize) {
        for _ in 0..per_thread {
            self.0.on_retire(1, now_ns);
        }
    }
}

/// The control: one padded counter per thread, nothing shared.
struct Control(Vec<CachePadded<AtomicIsize>>);
impl Counting for Control {
    fn new(threads: usize) -> Self {
        Control((0..threads).map(|_| CachePadded::new(AtomicIsize::new(0))).collect())
    }
    fn count(&self, thread: usize, per_thread: usize) {
        for _ in 0..per_thread {
            self.0[thread].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// `threads` threads count `iters` objects in total, all at once. Returns the time per
/// object for the whole machine, scaled to `iters`.
fn timed<C: Counting>(threads: usize, iters: u64) -> Duration {
    // A multiple of CHAIN_LEN, so every group counts exactly the same objects.
    let per_thread = (iters as usize).div_ceil(threads).div_ceil(CHAIN_LEN) * CHAIN_LEN;
    let counting = C::new(threads);
    let barrier = Barrier::new(threads + 1);

    let start = std::thread::scope(|scope| {
        for thread in 0..threads {
            let (counting, barrier) = (&counting, &barrier);
            scope.spawn(move || {
                barrier.wait();
                counting.count(thread, per_thread);
            });
        }
        barrier.wait();
        Instant::now()
        // The scope joins every thread before it returns.
    });
    let elapsed = start.elapsed();

    elapsed.mul_f64(iters as f64 / (per_thread * threads) as f64)
}

fn bench<C: Counting>(c: &mut Criterion, name: &str) {
    let mut group = c.benchmark_group(format!("trigger/{name}"));
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(1));
    for threads in [1usize, 2, 4, 8] {
        group.bench_with_input(
            BenchmarkId::from_parameter(threads),
            &threads,
            |b, &threads| b.iter_custom(|iters| timed::<C>(threads, iters)),
        );
    }
    group.finish();
}

fn per_object(c: &mut Criterion) {
    bench::<PerObject>(c, "per_object");
}

fn per_chain(c: &mut Criterion) {
    bench::<PerChain>(c, "per_chain");
}

fn clock(c: &mut Criterion) {
    bench::<WithClock>(c, "clock");
}

fn control(c: &mut Criterion) {
    bench::<Control>(c, "control");
}

criterion_group!(benches, per_object, per_chain, clock, control);
criterion_main!(benches);
