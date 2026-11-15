# C4 — the whole sketch (L28–L34), to implement in one go

> Sketch, not code: signatures, structure, and what each body must do. Every ordering is
> written `/* ? */` on purpose — the loom models and their negative controls decide them.
> Every prediction is to be written in the bench's doc comment **before** the run.
> Reasons for every choice: `notes/reclaim_model.md` §11 (when) and §12 (who pays).

## Order to build in

| Step | Lesson | Files | Done when |
|---|---|---|---|
| 1 | L28 | `sync.rs`, `clock.rs`, `retire.rs` (`free_all → usize`), `trigger.rs` (types), `reclaimer.rs` (`Round` + trait), `leak.rs`, `test_support.rs` (`FreeAll`) | everything compiles; old tests green |
| 2 | L29 | `trigger.rs` (count trigger), `domain.rs` (inline dispatch), bench | count tests + loom "one owner" + bench vs predictions |
| 3 | L30 | `trigger.rs` (time trigger), bench | fake-clock tests + loom "count and time split" + clock bench |
| 4 | L31 | `flatten.rs`, `domain.rs` (defer) | 10,000-deep chain on a 64 KB stack |
| 5 | L32 | `executor.rs`, `domain.rs` (offload) | same drops, other thread; backlog warning; executor exits |
| 6 | L33 | `domain.rs` (`cleanup`), `trigger.rs` (in-progress) | loom "cleanup sees a running round" |
| 7 | L34 | `test_support.rs` (teardown in `Drop`), `domain.rs` (`global`), warnings | Miri leak-free teardown; same `global()` twice |

---

## 1. `sync.rs` — two more atomics, and loom's `thread_local!`

```rust
// add AtomicIsize and AtomicU64 to both the cfg(not(loom)) and cfg(loom) `use` lines.
// flatten.rs needs loom's thread_local! under cfg(loom): loom runs model threads on one OS
// thread, so std's thread_local would be shared by all of them.
```

## 2. `clock.rs` — a monotonic clock in ns

```rust
/// Nanoseconds since the first call, from `Instant` (monotonic). Real time; tests pass
/// their own numbers to the `Trigger` instead of calling this.
pub(crate) fn now_ns() -> u64;      // OnceLock<Instant> for the start
```

## 3. `retire.rs` — one small change

```rust
pub(crate) unsafe fn free_all(link: *mut RetireLink) -> usize;   // returns how many it freed
```

## 4. `trigger.rs` — when a round starts (§11)

```rust
pub(crate) const THRESHOLD_FLOOR: isize = 1000;
pub(crate) const PERIOD_NS: u64 = 2_000_000_000;
pub(crate) const TOO_LARGE: isize = 100_000;           // warning, row 601

pub struct Round { taken: isize }                       // pub, fields private; not Clone

pub(crate) struct Trigger {
    count: CachePadded<AtomicIsize>,   // retired, not yet freed; SIGNED
    due: CachePadded<AtomicU64>,       // a round runs once now ≥ due
    owned: CachePadded<AtomicUsize>,   // rounds owned and not finished (cleanup waits on it)
    too_large: AtomicUsize,            // how many times the count passed TOO_LARGE
    period: u64,
}

impl Trigger {
    pub(crate) fn new(period: u64, now: u64) -> Self;   // due = now + period

    /// After a retire added `n` objects. Some: the caller owns a round.
    pub(crate) fn on_retire(&self, n: isize, threshold: isize,
                            now: impl FnOnce() -> u64) -> Option<Round> {
        // c = count.fetch_add(n, /* ? */) + n                 — free: the add returns it
        // if c > TOO_LARGE → too_large += 1
        // count trigger:  while c ≥ threshold { CAS count c → 0 (/* ? */):
        //                    won  → due = now() + period (rule 2); return self.own(c)
        //                    lost → c = current }
        // time trigger (only if the count did not fire):
        //   t = now(); d = due.load(/* ? */)
        //   if t ≥ d && CAS due d → t + period wins:
        //       taken = count.swap(0, /* ? */)                 — rule 3: split, never share
        //       if taken ≤ 0 { count += taken (give it back); return None }
        //       return self.own(taken)
        // None
    }

    /// cleanup(): own whatever is counted now. None if nothing is.
    pub(crate) fn take_now(&self) -> Option<Round>;     // swap(0); ≤ 0 → give back, None

    /// The owner reports. count += taken − freed (may go < 0, rule 1); owned −= 1.
    pub(crate) fn end_round(&self, round: Round, freed: isize);

    pub(crate) fn owned(&self) -> usize;

    fn own(&self, taken: isize) -> Option<Round>;       // owned += 1 (/* ? */); Some(Round { taken })
}
```

## 5. `reclaimer.rs` — the trait gains the round (§12)

```rust
pub use crate::trigger::Round;

pub unsafe trait Reclaimer {
    type Guard: Guard;
    fn guard(&self) -> Self::Guard;

    /// Puts `obj` on the pile. Some: this call made the caller the owner of a round.
    /// # Safety — unchanged (Rule 1, once, not used after)
    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<Round>;

    /// Runs a round the caller owns: free what no reader protects, report to the trigger.
    fn run_round(&self, round: Round);

    fn take_round_now(&self) -> Option<Round>;          // for cleanup
    fn rounds_in_progress(&self) -> usize;              // for cleanup
}
```

`leak.rs`: `retire` → `None`; `run_round` → `unreachable!` (no `Round` can exist);
`take_round_now` → `None`; `rounds_in_progress` → `0`.

## 6. `test_support.rs` — `FreeAll`, the test scheme

```rust
/// Frees every retired object at every round. Correct ONLY because tests that use it
/// hold no guards. Its guard is Leak's (protects nothing).
pub(crate) struct FreeAll {
    pile: RetiredList,          // one head is enough for tests; the bench uses ShardedList
    trigger: Trigger,
    threshold: isize,           // tests set it (1 for the chain test, 1000 by default)
}

unsafe impl Reclaimer for FreeAll {
    type Guard = LeakGuard;
    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<Round> {
        // pile.push(obj), THEN trigger.on_retire(1, threshold, clock::now_ns)  — push first
    }
    fn run_round(&self, round: Round) {
        // freed = free_all(pile.take_all()); trigger.end_round(round, freed)
    }
    fn take_round_now(&self) -> Option<Round> { self.trigger.take_now() }
    fn rounds_in_progress(&self) -> usize { self.trigger.owned() }
}

impl Drop for FreeAll {
    // teardown (L34): free_all(pile.take_all()) — no scan: no guard can exist
}

/// A node whose reclaim retires its child into the same domain (the L31 chain).
pub(crate) struct ChainNode { link: RetireLink, child: *mut ChainNode,
                              domain: Domain<FreeAll>, drops: Arc<AtomicUsize> }
// Each node holds a Domain clone, so the domain cannot drop while nodes wait on its pile:
// the L31 test must end with domain.cleanup(), not rely on teardown.
```

## 7. `domain.rs` — who pays (§12)

```rust
struct Inner<R> {
    scheme: R,
    roots: RootRegistry,
    executor: Option<Executor>,         // None = inline
}

impl<R: Reclaimer + Send + Sync + 'static> Domain<R> {
    pub fn new(scheme: R) -> Self;                       // inline
    pub fn with_offload(scheme: R) -> Self;              // Arc::new_cyclic: the executor gets Weak

    pub unsafe fn retire<T: Retirable>(&self, obj: *mut T) {
        // debug root check (as now)
        // if let Some(round) = scheme.retire(obj) { self.dispatch(round) }
    }

    fn dispatch(&self, round: Round) {
        // L33: if an executor exists → backlog + 1; executor.execute(OffloadedRound)
        // else                      → flatten::run_or_defer(Box::new(move || scheme.run_round(round)))
        //                              (L28 calls scheme.run_round(round) directly; L32 wraps it)
        // (the job captures an Arc clone of `inner`: a deferred job outlives this call)
    }

    /// Returns when everything reclaimable at the call is freed.
    pub fn cleanup(&self) {
        // if let Some(r) = scheme.take_round_now() { flatten::run_or_defer(..r..) }  — inline, even with offload
        // while scheme.rounds_in_progress() > 0 { thread::yield_now() }
    }
}

// (changed 2026-11-15: no `Inner::run` helper; every inline round goes through
//  flatten::run_or_defer, including the one `cleanup` owns)

impl Domain<Leak> {
    pub fn global() -> &'static Domain<Leak>;   // static OnceLock; the per-scheme pattern
}
```

## 8. `flatten.rs` — a round inside a round runs after it

```rust
// ═══════════════════════════════════════════════════════════ flatten.rs  (L32)
thread_local! { IN_ROUND: Cell<bool>;  DEFERRED: RefCell<VecDeque<Box<dyn FnOnce()>>> }
// (loom's thread_local! under cfg(loom))

/// The only way in. Runs `job` as a round on this thread. If this thread is already
/// inside a round, `job` is queued and run after it; otherwise this thread becomes the
/// outer loop: run `job`, then pop and run queued jobs until the queue is empty.
/// The caller never checks anything — it cannot use this the wrong way.
pub(crate) fn run_or_defer(job: Box<dyn FnOnce()>);

// private: fn in_round() -> bool;   fn defer(job);
// rules inside run_or_defer:
//   - the flag is cleared even if a job panics (a guard struct with Drop)
//   - never hold DEFERRED.borrow_mut() while a job runs: the job may call run_or_defer
```

*Changed 2026-11-15: three public functions (`in_round`, `defer`, `run_flattened`) became
one entry point, `run_or_defer` — see `plan/reclaim_c4.md`, "Changed (2026-11-15): the
flattener has one entry point".*

## 9. `executor.rs` — offload (§12)

```rust
pub(crate) struct Executor {
    tx: Option<mpsc::Sender<Round>>,    // None after drop starts
    thread: Option<JoinHandle<()>>,
    backlog: Arc<AtomicUsize>,          // sent, not yet finished
    too_backlogged: AtomicUsize,        // warnings: backlog > 10
}

impl Executor {
    /// `run` holds a Weak: upgrade per round; failed upgrade → the scheme is gone → exit.
    pub(crate) fn spawn(run: impl Fn(Round) -> bool + Send + 'static) -> Self;
    pub(crate) fn send(&self, round: Round);    // backlog += 1; > 10 → warning
}

impl Drop for Executor {
    // drop tx (the thread's recv() ends);
    // join — UNLESS thread::current().id() is the executor's own (last Arc dropped there)
}
```

Note: while an offloaded round waits in the channel it is still *owned*, so
`rounds_in_progress()` covers it — `cleanup()` needs no separate backlog check.

---

## Tests, models and benches — with their negative controls

| Lesson | Test | Kind | Negative control (must go red) |
|---|---|---|---|
| L28 | all existing tests still pass; `free_all` returns the right count | std | — |
| L29 | 999 retires → no round; the 1,000th → one round of 1,000 | std | threshold off by one |
| L29 | `end_round(Round{taken:0}, 1)` → count −1; a late `+1` → 0 | std | count as `AtomicUsize` → huge value, a round starts |
| L29 | two threads cross the threshold together → exactly one owner | loom | CAS replaced by load + store → two owners |
| L29 | **bench**: sharded+chains pile alone vs + `fetch_add` per object vs + per chain of 20, 8 threads | bench | — (predictions: ≈ 0.85 / ≈ 125 / ≈ 7 ns per object) |
| L30 | fake clock: before due → None; after due → one round; due moved by a count round | std | rule 2 removed → a time round right after a count round |
| L30 | count trigger and time trigger at once → total taken = total counted | loom | time owner without `swap(0)` → counted twice |
| L30 | **bench**: `Instant::now()` cost on the M2 | bench | — (prediction: "tens of ns") |
| L31 | 10,000-deep `ChainNode` chain, threshold 1, on a 64 KB thread stack → 10,000 drops | std | without the flattener: stack overflow (aborts — run it by hand, `#[ignore]`) |
| L32 | same drops with `new` and `with_offload`; the dropping thread differs | std | — |
| L32 | executor blocked, 11 rounds sent → one backlog warning | std | — |
| L32 | drop the domain → the executor thread exits (joined) | std | executor holds an `Arc` → never exits (test times out) |
| L33 | a round running on T2 while main calls `cleanup()` → all drops seen after it | loom | counter incremented after `take_all` / no wait → red |
| L34 | domain dropped with objects on the pile → all dropped; Miri no leaks | std + Miri | empty `Drop` → Miri `memory leaked` |
| L34 | `Domain::<Leak>::global()` twice → same address | std | — |
| L34 | count above 100,000 → one too-large warning | std | — |

## Docs to write as you go

- `Trigger::on_retire`: the time trigger only fires inside `retire`; a *stopped* retirer's
  garbage waits for `cleanup()` or teardown.
- `Domain::global()`: never dropped; `reclaim` side effects of its leftover garbage never run.
- `FreeAll`: correct only without guards.
