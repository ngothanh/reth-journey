# C4 — the whole sketch (L28–L35)

> Sketch, not code: signatures, structure, and what each body must do. ✅ = built and
> tested. Orderings not yet chosen are written `/* ? */`: a loom model and its negative
> control decide each one. Every bench prediction is written in the bench's doc comment
> **before** the run. Reasons: `notes/reclaim_model.md` §11 (when) and §12 (who pays);
> decisions D1–D8: `plan/reclaim_c4.md`, "Decided by the teacher (2026-11-26)".
> *Rewritten 2026-11-26 against the code and D1–D8.*

## Changelog — read this first

**Rule (2026-11-26):** this sketch is frozen. It changes only when the learner says so.
When code cannot match it, the teacher stops and asks before writing that code. Every
change is one line here, newest first.

| Date | What changed | Where | Who decided |
|---|---|---|---|
| 2026-12-09 | B3/B4 split: `try_defer` moves to B4 — in inline mode `run_or_defer` already queues a round started inside a round, so `try_defer` only changes the offload path (no send to the executor / its own channel from inside a round). B3 = `ChainNode` + nesting tests. Chain test = 20 chains × 500: a single chain stalls (one push per round, count updates every 20th push). Depth measured by a thread-local counter in `reclaim` | build order, B3, B4 | learner |
| 2026-12-05 | **Design pass against the code (B1–B7)**, before B2. Learner's choices: (1) `Tick::tick(self: Arc<Self>)` — `run_or_defer` needs a `'static` job owning an `Arc<Inner>`, which `&self` can't give (rejected: `Inner` holding a `Weak` to itself); (2) `too_large` counts crossings (≤ 100,000 → > 100,000), stays inside `Trigger`, tested there (rejected: a `Reclaimer` getter; a printed warning). Forced by the code: (3) the `cleanup` loom model runs on `FreeAll` + `Trigger`; (4) the B2 `impl` holding `retire`/`dispatch` needs `R: Reclaimer + Send + Sync + 'static`; (5) `RoundReport.panic` → `panicked`; (6) the B3 chain test uses `FreeAll` period 0. No open questions remain for C4 | §4, §7, §9, tests | learner |
| 2026-12-05 | §7 B1, as built: `new` goes through the same private `with(scheme, executor)` helper as the offload constructors, so all constructors need `R: Reclaimer + Send + Sync + 'static`; the root tests use `Leak` instead of a non-scheme | §7 | learner |
| 2026-12-04 | §6: `FreeAll::new(threshold, period)` (the period lets a test make the deadline always past); piles are A5's `Arc<ThreadPiles>`; `free_every_pile` sums `free_all` over every pile, orphan included. Note: `Trigger` clamps any threshold below `THRESHOLD_FLOOR` (1000) up to it, so B3's "threshold 1" chain test needs another way to round (e.g. `take_round_now`) | §6 | learner ("you implement it") |
| 2026-12-03 | §10 rewritten to match the built code: the orphan is boxed but **outside** the list (`Iter` = `piles` + `orphan_done`, no `PhantomData`); `in_used` stays `Relaxed` (everything handed over is atomic; loom green, not vacuous); code field names (`in_used`, `since_flushed`); `ThreadPile::new(in_used)` | §10 | learner ("you do it all") |
| 2026-12-03 | §10: `ThreadPile::release(&self)` (private) — the `in_used` store, named; `Entry::drop` calls it. Lets the loom model test release → claim without thread exit (loom's `join` returns before thread-locals drop, and loom can't see std `Arc`'s ordering) | §10 | learner (yes) |
| 2026-11-29 | §10: the orphan is a boxed pile **in the list** (in_use = true forever), its address kept in `orphan`; `iter()` is a plain list walk (`Iter` = raw pointer + `PhantomData`, like C3); `ThreadPiles::drop` frees every pile in one raw walk, orphan included; `claim` private; `ThreadPile::new()` takes no argument | §10 | learner (option C, after brainstorming) |
| 2026-11-27 | "Order to build in" replaced: components first (A1–A7), then the connection in `Domain` (B1–B7) | order table | learner |
| 2026-11-27 | §9 comment on `OffloadedJob::run`: `handle_failures` → `run_caught` (leftover from design-pass item 2) | §9 | learner |
| 2026-11-27 | **`RoundReport`**: `run_round` returns `RoundReport { panicked, first_panic }` instead of re-raising (replaces D1 level 2's `resume_unwind`); `free_all` returns `(freed, panicked, first_panic)` and drops later payloads under `catch_unwind`; `Inner` gains `failed_reclaims` | §3, §5, §6, §7, tests, docs | learner |
| 2026-11-26 | **Design pass, items 1–9** (all approved): `try_defer` hands back the value; each job records its own failure, re-raise only in `cleanup`; time and `take_now` rounds always run; `cleanup` inside a round panics; `try_with` fallbacks at thread exit (orphan pile); C5 guards hold an `Arc`; visibility fixes; `backlog_warnings`; `panic = "abort"` note | §4, §7–§10, tests, docs | learner approved all |
| 2026-11-26 | `ThreadExecutor.ticks`: `Mutex<Vec<Weak<dyn Tick>>>` → `Arc<Mutex<…>>` (the thread and `add_tick` share it); `spawn` ticks on a deadline, not only on timeout | §9 | teacher proposed, learner approved |
| 2026-11-26 | `OffloadedRound` holds `Box<dyn OffloadedJob>` (`run` / `abandon`) instead of `FnOnce(Run)` | §7, §9 | learner |
| 2026-11-26 | D1–D8: panic handling, failure policy, `try_defer`, abandoned rounds, `Tick`, inline deadline, `ThreadPiles` + thread-exit hand-back | §3, §5–§10 | teacher, on request |
| 2026-11-26 | Offload path: `run(self) -> ()`, job holds `Weak<Inner>`, backlog in `Inner`; register ticks after `Arc::new` | §7, §9 | learner (side questions), reviewed |
| 2026-11-26 | `Inner.executor: Option<Arc<dyn Executor>>`; `with_offload(scheme)` + `with_executor(scheme, shared)` | §7, §9 | learner |
| 2026-11-15 | Flattener: one entry point `run_or_defer`, returns `Vec<Failed>` | §8 | learner |
| 2026-11-15 | Per-thread piles; count every 20 retires; deadline moved to the executor | §6, §10 | learner (after the L29 bench) |

## Order to build in — components first, then the connection (2026-11-27)

**Phase A — each component on its own**, tested with fakes, no `Domain`:

| # | Component | Work | Done when | Est |
|---|---|---|---|---:|
| ✅ | `trigger` (L29), `flatten` `run_or_defer` (L32), `executor` code | — | built and tested (executor: code only) | — |
| A1 | `trigger` | test: `take_now` with count 0 returns a round; settle `take_now`'s return type (`Option<Round>` now, `Round` in §4) | test green | 0.25 h |
| A2 | `retire` | tests: a panic mid-chain; a second payload whose `Drop` panics | std + Miri green; negative control red | 0.5 h |
| A3 | `flatten` | `try_defer<T>`, `assert_not_in_round`, `try_with` fallbacks | their tests green | 1 h |
| A4 | `executor` | visibility (item 7); tests with a fake `OffloadedJob` and a fake `Tick` | run on another thread; failed send / drop → abandon; ticks on poll and under a steady stream; dead tick removed; `Drop` joins; `Drop` on its own thread returns | 1.5 h |
| A5 ✅ | `thread_piles` | the whole component (§10: D7, D8, item 5) | loom push vs take; exited thread's pile reused; Miri dead-scheme exit; orphan pile at thread exit | 3.5 h |
| A6 ✅ | `reclaimer` + `leak` | `RoundReport`; `run_round → RoundReport` | builds | 0.5 h |
| A7 | `FreeAll` + `ChainNode` | the test scheme on `trigger` + `thread_piles` + `free_all` | called directly: round at threshold, report, tick, abandon, take_round_now | 1 h |

**Phase B — the core connection, in `Domain`:**

| # | Work | Done when | Est |
|---|---|---|---:|
| B1 ✅ | `Inner` fields (`Arc<dyn Executor>`), `new` / `with_offload` / `with_executor`, tick registration | builds; `with_executor` shares one thread | 0.75 h |
| B2 ✅ | inline `dispatch`, `run_caught`, `record_failure` | 1,000 retires → 1,000 drops; a panic charged to its own domain | 1 h |
| B3 ✅ | nested rounds: `ChainNode` + a type that retires a `Boom` into another domain (no `dispatch` change: `run_or_defer` already queues a round started inside a round) | 20 chains × 500 (a multiple of BATCH; period 0) → all 10,000 freed, max `reclaim` depth 1; X's round starts Y's, Y's panics → charged to Y | 0.75 h |
| B4 | `try_defer` + offload `dispatch`, `RoundJob` | same drops on another thread; no self-send; `backlog_warnings`; abandoned round restores the count | 1.5 h |
| B5 | `impl Tick for Inner` | slow retirer freed within period + poll; two domains share one executor | 1 h |
| B6 | `cleanup()` | loom `owned_rounds` Release/Acquire; stored panic re-raised; inside a round → panics | 2 h |
| B7 | teardown, `global()`, too-large warning, journal | Miri no leaks; same `global()` twice | 2 h |

≈ 8 h (A) + ≈ 9 h (B), ≈ 16 h left. The test table below still lists tests by the old
lesson numbers; each test belongs to the row above that builds its component.

---|---|---|---|
| ✅ | L29 | `trigger.rs`, `clock.rs`, `benches/trigger.rs` | count + time tests, loom "one owner", bench recorded |
| ✅ | L32 | `flatten.rs` | depth 1 on 10,000; FIFO; defer-more; panic recorded; inner call empty |
| 1 | L28 | `trigger.rs` (time and `take_now` rounds always run — pass item 3), `retire.rs` (`free_all` panic-safe, D1), `reclaimer.rs` (`retire → Option<Round>`, `tick`, `abandon_round`), `leak.rs`, `test_support.rs` (`FreeAll`, one shared pile), `domain.rs` (`retire` runs the round inline) | 1,000 retires → 1,000 drops; 999 → 0; old tests green (one L29 test updated) |
| 2 | L30 | `thread_piles.rs` (D7, D8); `FreeAll` switches to it | owner push vs round take (loom); an exited thread's pile taken and reused |
| 3 | L31 | `Tick`, `ThreadExecutor`'s poll, `Inner: Tick` (D5); inline deadline (D6) | a slow retirer is freed within period + poll |
| 4 | L33 | `executor.rs`, `domain.rs` (`with_offload`, `with_executor`, `dispatch`, `run_caught`, `record_failure`), `flatten` (`try_defer`, `assert_not_in_round`, `try_with` fallbacks) | same drops, other thread; backlog warning; abandoned round restores the count; failures charged to the right domain |
| 5 | L34 | `domain.rs` (`cleanup`) | loom "cleanup sees a running round"; a stored failure re-raised |
| 6 | L35 | the scheme's `Drop` (teardown), `Domain::global()`, warnings, journal | Miri leak-free teardown; same `global()` twice |

---

## 1. `sync.rs` ✅

```rust
// AtomicBool, AtomicIsize, AtomicPtr, AtomicU64, AtomicUsize, Ordering, UnsafeCell —
// loom's under cfg(loom). flatten.rs imports loom::thread_local itself under cfg(loom).
```

## 2. `clock.rs` ✅

```rust
/// Nanoseconds since the first call, from `Instant` (monotonic). Tests pass their own
/// numbers to the `Trigger` instead of calling this.
pub(crate) fn now_ns() -> u64;      // OnceLock<Instant> for the start
```

## 3. `retire.rs` — `free_all` becomes panic-safe (L28, D1 level 1)

```rust
pub(crate) unsafe fn free_all(link: *mut RetireLink)
    -> (usize /* freed */, usize /* panicked */, Option<Box<dyn Any + Send>> /* first panic */);
// every `reclaim` runs under catch_unwind; a panic does not stop the loop, so the rest of
// the chain is never leaked. A panicking object counts as freed (its state is unknown, it
// cannot be retried). Later payloads are dropped under catch_unwind too: a payload's own
// Drop may panic, and must not escape mid-loop.
```

## 4. `trigger.rs` ✅ (L29)

```rust
pub(crate) const THRESHOLD_FLOOR: isize = 1000;
pub(crate) const PERIOD_NS: u64 = 2_000_000_000;
pub(crate) const TOO_LARGE: isize = 100_000;            // warning, coverage row 601

pub struct Round { taken: isize }                        // fields private; not Clone; Send
impl Round { pub(crate) fn taken(&self) -> isize; }

pub(crate) struct Trigger {
    count: CachePadded<AtomicIsize>,        // retired, not yet freed; SIGNED
    due: CachePadded<AtomicU64>,            // a round runs once now ≥ due
    owned_rounds: CachePadded<AtomicUsize>, // owned and not finished (cleanup waits on it)
    too_large: AtomicUsize,                 // CROSSINGS: +1 only when count goes from ≤ TOO_LARGE
                                            //   to > TOO_LARGE (old ≤ T && new > T), not per check
    period: u64,
}

impl Trigger {
    pub(crate) fn new(period: u64) -> Self;                       // due = now_ns() + period
    /// After a retire added `num` objects. Count first; clock only if the count did not
    /// fire. Some: the caller owns a round.
    /// Pass item 3: a TIME round always runs — taken = count.swap(0), even if ≤ 0, no
    /// give-back. With per-thread piles the count lags (≤ 19 per thread), so a slow
    /// retirer's objects may be on the piles while the count says 0; only a round that
    /// runs anyway frees them. The signed count absorbs it: freed > taken → negative, and
    /// the late flushes bring it back.
    pub(crate) fn on_retire(&self, num: isize, threshold: isize,
                            now: impl FnOnce() -> u64) -> Option<Round>;
    /// For cleanup. Pass item 3: always a round — taken = count.swap(0), even if ≤ 0.
    pub(crate) fn take_now(&self, now: impl FnOnce() -> u64) -> Round;
    pub(crate) fn end_round(&self, round: Round, freed: isize);   // count += taken − freed
    pub(crate) fn owned_rounds(&self) -> usize;
}
// every access is Relaxed: no other memory is handed over through count, due or too_large.
// L34: owned_rounds is the exception — Release in end_round, Acquire in cleanup's wait.
```

## 5. `reclaimer.rs` — the trait gains the round (L28)

```rust
pub use crate::trigger::Round;

/// What a round reports back instead of unwinding (2026-11-27).
pub struct RoundReport {
    pub panicked: usize,                               // reclaims that panicked in this round
    pub first_panic: Option<Box<dyn Any + Send>>,      // the first one's payload
}

pub unsafe trait Reclaimer {
    type Guard: Guard;
    fn guard(&self) -> Self::Guard;

    /// Puts `obj` on the pile. Some: this call made the caller the owner of a round.
    /// # Safety — unchanged (Rule 1, once, not used after)
    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<Round>;   // was ()

    /// Runs a round the caller owns: frees, calls end_round, and RETURNS what panicked —
    /// it does not re-raise (D1 level 2, revised 2026-11-27).
    fn run_round(&self, round: Round) -> RoundReport;   // was -> () (declared)
    /// D5: the deadline without a retire — trigger.on_retire(0, threshold, now_ns).
    fn tick(&self) -> Option<Round>;
    /// D4: a round handed to an executor that never ran — trigger.end_round(round, 0).
    fn abandon_round(&self, round: Round);
    fn take_round_now(&self) -> Option<Round>;          // ✅ declared — cleanup; a scheme with
                                                        // a Trigger always returns Some (item 3)
    fn rounds_in_progress(&self) -> usize;              // ✅ declared — cleanup
}
```

`leak.rs`: `retire` → `None`; `run_round`, `abandon_round` → `unreachable!` (no `Round`
can exist); `tick`, `take_round_now` → `None`; `rounds_in_progress` → `0`.

## 6. `test_support.rs` — `FreeAll`, the test scheme (L28, then L30)

```rust
/// Frees every retired object at every round. Correct ONLY because tests that use it
/// hold no guards. Its guard is Leak's (protects nothing).
pub(crate) struct FreeAll {
    pile: RetiredList,          // L28: one shared pile. L30: piles: Arc<ThreadPiles>
    trigger: Trigger,
    threshold: isize,           // tests set it (1 for the chain test, 1000 by default)
}

unsafe impl Reclaimer for FreeAll {
    type Guard = LeakGuard;
    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<Round> {
        // L28: pile.push(obj), THEN trigger.on_retire(1, threshold, now_ns)   — push first
        // L30: let n = piles.mine().push(obj)?; trigger.on_retire(n, threshold, now_ns)
    }
    fn run_round(&self, round: Round) -> RoundReport {
        // let (freed, panicked, first_panic) = free_all(take every pile);
        // trigger.end_round(round, freed);
        // RoundReport { panicked, first_panic }             // no re-raise
    }
    fn tick(&self) -> Option<Round> { /* trigger.on_retire(0, threshold, now_ns) */ }
    fn abandon_round(&self, round: Round) { /* trigger.end_round(round, 0) */ }
    fn take_round_now(&self) -> Option<Round> { /* Some(trigger.take_now(now_ns)) */ }
    fn rounds_in_progress(&self) -> usize { /* trigger.owned_rounds() */ }
}

impl Drop for FreeAll {
    // teardown (L35): free_all(take every pile) — no scan: no guard can exist
}

/// A node whose reclaim retires its child into the same domain (the flattener's real case).
pub(crate) struct ChainNode { link: RetireLink, child: *mut ChainNode,
                              domain: Domain<FreeAll>, drops: Arc<AtomicUsize> }
// Each node holds a Domain clone, so the domain cannot drop while nodes wait on its pile:
// a chain test must end with domain.cleanup(), not rely on teardown.
```

## 7. `domain.rs` — who pays (L28, L33–L35)

```rust
struct Inner<R> {
    scheme: R,
    roots: RootRegistry,                                 // ✅ C1, debug only
    executor: Option<Arc<dyn Executor>>,                 // None = inline; Arc = shareable
    backlog: AtomicUsize,                                // offloaded, not yet run
    backlog_warnings: AtomicUsize,                       // item 8: times backlog went above 10
    failed_rounds: AtomicUsize,                          // D2: rounds with ≥ 1 panic
    failed_reclaims: AtomicUsize,                        // 2026-11-27: reclaims that panicked
    first_failure: Mutex<Option<Box<dyn Any + Send>>>,   // D2 + item 2: both paths; cleanup re-raises
}

// Item 6 — precondition of teardown (C5 requirement, nothing to do in C4): a scheme's guard
// must hold an Arc that keeps the scheme alive (hazard pointers: an Arc to the scheme).
// Teardown frees without a scan because no reader can exist; that is only true if no guard
// can outlive the domain. FreeAll's and Leak's guards protect nothing, so C4 is unaffected.

impl<R: Reclaimer + Send + Sync + 'static> Tick for Inner<R> {
    /// D5: called by the executor on its poll. Runs the round inline on the executor
    /// thread (run_or_defer + the offload policy), NOT through dispatch, which would
    /// offload it to the executor's own channel.
    fn tick(self: Arc<Self>) { /* if let Some(r) = self.scheme.tick() { let inner = Arc::clone(&self);
                              let left = run_or_defer(… self.run_caught(r) …);   // item 2
                              debug_assert!(left.is_empty()) } */ }
}

impl<R: Reclaimer + Send + Sync + 'static> Domain<R> {
    pub fn new(scheme: R) -> Self;                                      // ✅ exists — inline
    pub fn with_offload(scheme: R) -> Self;                             // private ThreadExecutor, poll 1 s
    pub fn with_executor(scheme: R, shared: Arc<dyn Executor>) -> Self; // shared executor
    // both: executor.add_tick(Arc::downgrade(&inner)) AFTER Arc::new returns — not inside
    // Arc::new_cyclic (a tick during construction would see the domain as dead) (D5)
    pub fn failed_rounds(&self) -> usize;                               // D2
    pub fn failed_reclaims(&self) -> usize;                             // 2026-11-27

    pub unsafe fn retire<T: Retirable>(&self, obj: *mut T) {           // ✅ exists, L28:
        // debug root check (C1)
        // if let Some(round) = scheme.retire(obj) { self.dispatch(round) }
    }

    fn dispatch(&self, round: Round) {
        // L28: scheme.run_round(round)                          (a direct call first)
        // L33 (D3 + item 1: try_defer hands back the VALUE, so the Round is still ours):
        //   let inner = Arc::clone(&self.inner);
        //   let Some(round) = flatten::try_defer(round, move |r| inner.run_caught(r)) else {
        //       return;                                         // in a round: queued, runs after it
        //   };
        //   match &self.inner.executor {
        //       Some(ex) => { if backlog.fetch_add(1, Relaxed) + 1 > 10 { backlog_warnings += 1 }
        //                     ex.execute(OffloadedRound::new(RoundJob {
        //                         weak: Arc::downgrade(&self.inner), round })) }
        //       None     => { let inner = Arc::clone(&self.inner);
        //                     let left = flatten::run_or_defer(Box::new(move || inner.run_caught(round)));
        //                     debug_assert!(left.is_empty()) }  // backstop: every job catches its own
        //   }
        // RoundJob<R> { weak: Weak<Inner<R>>, round: Round } implements OffloadedJob (§9):
        //   run:     let Some(inner) = weak.upgrade() else { return };      // dead domain
        //            let left = flatten::run_or_defer(… inner.run_caught(round) …);
        //            debug_assert!(left.is_empty());
        //            inner.backlog.fetch_sub(1, Relaxed);
        //   abandon: let Some(inner) = weak.upgrade() else { return };      // D4: never ran
        //            inner.scheme.abandon_round(round);
        //            inner.backlog.fetch_sub(1, Relaxed);
        // (the upgraded Arc may be the last: Inner can drop on the executor thread)
    }
}

impl<R: Reclaimer + Send + Sync + 'static> Inner<R> {
    /// Item 2: runs one round and charges a panic to THIS domain, whichever thread's
    /// flatten loop runs it (a round of domain Y can be queued in domain X's loop).
    fn run_caught(&self, round: Round) {
        // match catch_unwind(AssertUnwindSafe(|| self.scheme.run_round(round))) {
        //     Ok(report) => self.record_failure(report.panicked, report.first_panic),
        //     Err(p)     => self.record_failure(1, Some(p)),   // a bug in the scheme itself
        // }
    }

    /// D2 as revised by item 2 and 2026-11-27 — the one failure policy, every path:
    /// if panicked > 0: failed_rounds += 1, failed_reclaims += panicked, and keep the payload
    /// in first_failure if it is empty. No immediate re-raise (not inline, never on the
    /// executor thread); cleanup() re-raises it. No automatic re-run.
    fn record_failure(&self, panicked: usize, payload: Option<Box<dyn Any + Send>>);
}

impl<R: Reclaimer + Send + Sync + 'static> Domain<R> {

    /// L34: returns when everything reclaimable at the call is freed.
    pub fn cleanup(&self) {
        // flatten::assert_not_in_round("cleanup")                  — item 4: would deadlock
        // if let Some(r) = scheme.take_round_now() { run_or_defer(… inner.run_caught(r) …) }
        //                                                            (always Some with a Trigger, item 3)
        // while scheme.rounds_in_progress() > 0 { backoff }        — Acquire; pairs with end_round
        // if let Some(p) = first_failure.take() { resume_unwind(p) }   — D2 / item 2
        // (takes every thread's pile, partial and uncounted ones included: they are visible)
    }
}

impl Domain<Leak> {
    pub fn global() -> &'static Domain<Leak>;   // L35: static OnceLock; never dropped;
}                                               //   one per concrete scheme
```

## 8. `flatten.rs` ✅ (L32), plus `try_defer` (L33, D3)

```rust
thread_local! { IS_IN_ROUND: Cell<bool>;  DEFERRED: RefCell<VecDeque<Box<dyn FnOnce()>>> }
// loom's thread_local! under cfg(loom)

/// A job that panicked: its payload, for whoever decides what happens next.
pub(crate) struct Failed { pub(crate) payload: Box<dyn Any + Send> }

/// ✅ The only way to run a round. Inside a round: queue `job`, return empty. Otherwise run
/// `job`, then every queued job, each under catch_unwind; return the ones that panicked.
#[must_use] pub(crate) fn run_or_defer(job: Box<dyn FnOnce()>) -> Vec<Failed>;

/// L33, D3 + item 1: inside a round, queue `job(value)` and return None; otherwise hand the
/// VALUE back (not a boxed job), so the caller still owns it and may offload it. A value
/// handed back proves this thread is not in a round.
pub(crate) fn try_defer<T: 'static>(value: T, job: impl FnOnce(T) + 'static) -> Option<T>;

/// Item 4: panics with "`what` called inside a round on this thread" (cleanup would deadlock).
pub(crate) fn assert_not_in_round(what: &str);

// Item 5: every thread_local access uses try_with. During thread exit (a TLS destructor
// that retires), the flag and queue may already be gone: run_or_defer then runs the job
// directly, try_defer hands the value back, assert_not_in_round does nothing.
// private: fn is_in_round() -> bool; struct ClearOnExit (clears the flag in Drop)
// rule: DEFERRED is never borrowed while a job runs (a job may call run_or_defer)
```

## 9. `executor.rs` — offload (L31, L33)

```rust
// Item 7 (visibility): Executor, Tick, OffloadedRound, ThreadExecutor are `pub` — an
// application implements Executor, and OffloadedRound appears in its signature.
// OffloadedJob is `pub(crate)` — only a domain builds one.

/// The application chooses where offloaded rounds run (folly's set_executor).
pub trait Executor: Send + Sync + 'static {
    fn execute(&self, round: OffloadedRound);
    /// D5, required: tick `tick` on every poll while it upgrades; drop it once it doesn't.
    fn add_tick(&self, tick: Weak<dyn Tick>);
}

/// D5: what an executor ticks. Implemented by a domain's Inner.
pub trait Tick: Send + Sync { fn tick(self: Arc<Self>); }   // owned: tick's round job must be 'static

/// One owned round with two exits (D4). Crate-private: only a domain builds one.
/// One owner of the `Round`; exactly one of the two methods ever runs.
pub(crate) trait OffloadedJob: Send {
    fn run(self: Box<Self>);        // run_or_defer(run_caught) · backlog − 1
    fn abandon(self: Box<Self>);    // abandon_round (count restored) · backlog − 1
}

/// One owned round, type-erased: a `dyn Executor` receives it without knowing the scheme.
pub struct OffloadedRound { job: Option<Box<dyn OffloadedJob>> }
impl OffloadedRound {
    pub(crate) fn new(job: impl OffloadedJob + 'static) -> Self;   // Some(Box::new(job))
    /// The executor calls this.
    pub fn run(mut self);           // if let Some(job) = self.job.take() { job.run() }
}
impl Drop for OffloadedRound {
    // D4: if let Some(job) = self.job.take() { job.abandon() }  — it never ran (send failed,
    // or a custom executor dropped it). `take()` is why `job` is an Option: a type with Drop
    // cannot have a field moved out of it (E0509). Nothing runs a round inside Drop.
}
// (changed 2026-11-26: a trait with two methods instead of FnOnce(Run) + enum Run)

/// Built in (the default of with_offload): one thread + std::sync::mpsc.
pub struct ThreadExecutor {
    tx: Option<mpsc::Sender<OffloadedRound>>,    // None once drop starts
    thread: Option<JoinHandle<()>>,
    ticks: Arc<Mutex<Vec<Weak<dyn Tick>>>>,      // one per registered domain; shared with the
                                                 // thread (approved 2026-11-26)
}
impl ThreadExecutor { pub fn spawn(poll: Duration) -> Arc<Self>; }   // poll ≠ period: each
                                                                     // Trigger keeps its own due
impl Executor for ThreadExecutor { /* execute: tx.send; add_tick: push */ }
// thread loop: recv_timeout(poll) → Ok(job) = job.run(); Timeout = tick every live
//              registered domain, `retain` only the ones that upgrade
impl Drop for ThreadExecutor {
    // runs when the LAST Arc drops (several domains may share it);
    // drop tx (the thread's recv ends); join — UNLESS this is the executor thread itself
}
// later (PRODUCT_TREE.md §9, item 3): std::sync::mpsc → the bounded channel in
// concurrent-utils; a full channel then runs the round inline.
```

While an offloaded round waits in the channel it is still *owned*, so
`rounds_in_progress()` covers it — `cleanup()` needs no separate backlog check.

## 10. `thread_piles.rs` ✅ — each thread's own pile, visible to every round (L30; D7, D8)

As built (2026-12-03). Field names are the code's (`in_used`, `since_flushed`).

```rust
pub(crate) struct ThreadPiles {
    id: u64,                                   // D8: std AtomicU64 NEXT_ID (loom's can't be
                                               //   in a static), never reused
    head: AtomicPtr<CachePadded<ThreadPile>>,  // the list of claimed piles
    orphan: *const CachePadded<ThreadPile>,    // item 5: boxed in `new`, NOT in the list,
}                                              //   in_used = true forever
// SAFETY'd `unsafe impl Send + Sync`: orphan is written once in `new`; pile fields written
// after publishing are atomics, `next` only before; piles freed only in `drop`.

pub(crate) struct ThreadPile {
    pile: RetiredList,
    in_used: AtomicBool,
    since_flushed: AtomicIsize,                // fetch_add/fetch_sub: the orphan has many pushers
    next: UnsafeCell<*const CachePadded<ThreadPile>>,
}

impl ThreadPile {
    pub(crate) fn new(in_used: bool) -> Self;
    /// # Safety: the same promises as RetiredList::push.
    pub(crate) unsafe fn push<T: Retirable>(&self, obj: *mut T) -> Option<isize>; // Some(BATCH) every BATCH-th push
    pub(crate) fn take_all(&self) -> *mut RetireLink;
    fn release(&self);                         // in_used = false (Relaxed), called by Entry::drop
}

impl ThreadPiles {
    pub(crate) fn new() -> Arc<Self>;
    fn claim(&self) -> &ThreadPile;            // reuse: CAS in_used false→true over iter() (the
                                               //   orphan's always fails); else Box::into_raw,
                                               //   next = head, CAS head (Release)
    pub(crate) fn mine(self: &Arc<Self>) -> &ThreadPile;   // MINE by id, else claim + Entry;
                                                           //   MINE gone → the orphan
    pub(crate) fn iter(&self) -> Iter<'_>;     // head loaded with Acquire
}

/// Yields the orphan first, then walks the list. Holds a real borrow: no PhantomData.
pub(crate) struct Iter<'a> { piles: &'a ThreadPiles, current: *const CachePadded<ThreadPile>, orphan_done: bool }

impl Drop for ThreadPiles {
    // free_pile(orphan), then walk head → next freeing each — always through the raw
    // pointers from Box::into_raw, never through iter()'s &ThreadPile (Miri: a pointer made
    // from a shared reference may not free; journal 40).
}
unsafe fn free_pile(p: *mut CachePadded<ThreadPile>) -> *mut CachePadded<ThreadPile>;
    // debug_assert empty; read next; Box::from_raw; return next

// D8:
#[cfg(loom)] use loom::thread_local;           // loom threads share one OS thread
thread_local! { static MINE: RefCell<Vec<Entry>> }
struct Entry { id: u64, owner: Weak<ThreadPiles>, pile: *const ThreadPile }
// Entry::drop: if let Some(_owner) = owner.upgrade() { pile.release() }  — `_owner`, not `_`
```

**Orderings.** `head`: publish `Release` (claim) / observe `Acquire` (iter) — the data handed
over is `next`. `in_used`: `Relaxed` on both sides — everything the next owner touches
(`pile`, `since_flushed`) is an atomic; loom green and not vacuous (journal 42).

---

## Tests, models and benches — with their negative controls

| Lesson | Test | Kind | Negative control (must go red) |
|---|---|---|---|
| ✅ L29 | 999 → no round; the 1,000th → one round of 1,000; the floor; signed dip; due moved by a count round; time round below the threshold; give-back | std | (run during L29) `due = 0`, `store` give-back |
| L28 | **update** the give-back test (item 3): a time round with count −2 now RUNS (taken −1); `take_now` with count 0 returns a round | std | old give-back code → no round |
| ✅ L29 | two threads cross the threshold → exactly one owner | loom | CAS → load + store → two owners |
| ✅ L29 | bench: per object / per chain / clock / control | bench | — (recorded in `benches/trigger.rs`) |
| ✅ L32 | depth 1 on a 10,000 chain; FIFO; defer-more; `[A, panic, B]`; inner call empty | std + Miri | direct call → depth 10,001 |
| L28 | 1,000 retires through `Domain<FreeAll>` → 1,000 drops; 999 → 0 | std | `Domain::retire` ignores the round → 0 drops |
| L28 | a panicking `reclaim` in the middle of a chain → every other object freed; the count restored; the report says `panicked == 1` with the payload | std | `free_all` without catch_unwind → leak (Miri) |
| L28 | two panicking `reclaim`s, the second payload's `Drop` panics → the rest of the chain still freed; `panicked == 2` | std + Miri | later payload dropped outside catch_unwind → leak |
| L30 | owner pushes while a round takes → nothing lost | loom | owner push with a plain store → a lost object |
| L30 | a thread retires 10 and exits → the next round frees them; a new thread reuses the pile | std | no hand-back → a new pile per thread |
| L30 | a scheme dropped before a thread exits → that thread's exit writes nothing | Miri | no `Weak` check → use-after-free |
| L30 | a thread retires 10 (count still 0) → `cleanup()` frees all 10 | std | `take_now` gives back ≤ 0 → 0 freed (item 3) |
| L30 | a TLS destructor retires at thread exit → lands on the orphan pile, freed later; no abort | std | `with` instead of `try_with` → abort (item 5) |
| L31 | a slow retirer (offload) is freed within period + poll, though its count is 0 | std | no tick, or a time round that gives back ≤ 0 → never freed |
| L31 | two domains on one executor → both ticked; a dropped one removed | std | — |
| L33 | same drops with `new` and `with_offload`; the dropping thread differs | std | — |
| L33 | a round owned inside a round on the executor thread → queued, not sent | std | `dispatch` without `try_defer` → sent to its own channel |
| L33 | 11 rounds sent to a blocked executor → `backlog_warnings == 1` | std | — |
| L33 | X's round frees an object that retires into Y, whose round panics → Y's `failed_rounds == 1` and `failed_reclaims == 1`, X's 0 | std | failures returned to the outer caller → charged to X (item 2) |
| L34 | `cleanup()` called inside a round → panics with a clear message | std | no assert → deadlock (test times out) (item 4) |
| L33 | an `OffloadedRound` dropped unrun → count restored, `rounds_in_progress` 0 | std | empty `Drop` → `cleanup` never returns (test times out) |
| L33 | drop the domain → the executor thread exits (joined) | std | executor holds an `Arc` → never exits |
| L34 | a round running on T2 while main waits for `rounds_in_progress() == 0` → all drops seen after it. Modelled on `FreeAll` + `Trigger`, NOT `Domain` (loom can't see std `Arc` ordering; A5 test 7) | loom | `owned_rounds` Relaxed / no wait → red |
| L34 | an offloaded round panics → `cleanup()` re-raises it; `failed_rounds() == 1` | std | — |
| L35 | domain dropped with objects on the piles → all dropped; Miri no leaks | std + Miri | empty `Drop` → Miri `memory leaked` |
| L35 | `Domain::<Leak>::global()` twice → same address | std | — |
| L35 | count crosses 100,000 once, then more retires above it → `too_large == 1` (tested on `Trigger`, not through `Domain`) | std | count per check → more than 1 |

## Docs to write as you go

- `Domain::new` (inline): the deadline is checked only at count updates, every 20 retires
  per thread; a thread that stops early waits for the next round, `cleanup()` or teardown
  (D6). A strict deadline needs offload.
- `Domain::with_offload` / `with_executor`: deadline ≤ period + poll (3 s by default).
- `Domain::global()`: never dropped; `reclaim` side effects of its leftover garbage never run.
- `FreeAll`: correct only without guards.
- `Retirable::reclaim`: a panic is caught; the rest of the round still runs; the object that
  panicked counts as freed; the panic is charged to its own domain (`failed_rounds()`,
  `failed_reclaims()`) and the first one is re-raised by that domain's next `cleanup()` —
  on both paths (item 2, 2026-11-27).
- The crate assumes `panic = "unwind"`. With `panic = "abort"` nothing is caught, and a
  panicking `reclaim` ends the process (item 9).
- `Domain::cleanup()`: must not be called from inside a round (from a `reclaim`); it panics
  if it is (item 4).
