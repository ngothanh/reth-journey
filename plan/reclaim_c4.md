# `reclaim` — the teaching plan for C4 (when a round runs, and who pays for it)

> **Covers**: edit 7 of `plan/reclaim_ladder.md`, C4. Planned 15 h + ≈ 4 h modeling, + 1 h for
> the trigger bench added in L26, + 0.5 h for the `Executor` trait, + 3 h for per-thread piles
> (L29's new direction, 2026-11-15), + 0.5 h for the inline dispatch in `Domain` = **24 h**.
> **Before**: C3 closed (2026-11-07): `Registry<P>`, `Record<P>`, `claim` / `release` / `iter`.
> **The learner types all code, tests and doc comments** unless he says "you write this".
> **Lessons continue the numbering**: C3 ended at L24, so C4 is L25–L34.
> **Source rows**: `notes/smr_coverage.md` rows 342, 347, 387, 392, 397, 459, 474, 479, 484,
> 539, 596, 601, 711, 878, 1126, 1148, 1168, 1173. RCU's `synchronize_rcu` survives here as
> `cleanup()` (row 86).

| Stage | Lessons | Output | Est |
|---|---|---|---:|
| Map | L25 | the map retold | 0.5 h |
| Model | L26–L27 | `notes/reclaim_model.md` §11, every C4 signature | 4 h |
| Core | L28 | the `Trigger` component; `Domain::retire` running a round inline; a test scheme that embeds it and frees on every round | 1.5 h |
| Behaviour | L29–L35 | count trigger + its bench, per-thread piles, time trigger, flattener, offload, `cleanup`, teardown + `global` + warnings | 18 h |
| | | **total** | **24 h** |

---

# The map

## What C4 adds

C2 built the pile and C3 the registry, but nothing yet decides **when** a round runs or
**which thread pays** for it. C4 builds the answers as **components a scheme embeds**, the
way C2's pile is a component: a `Trigger`, an executor, a flattener. The scheme owns them,
because the scheme is what knows when to clean (its threshold uses its own record count).
Hazard pointers (C5) will use all of them; epoch (C6) may use only some (crossbeam has no
global count at all). `Domain` stays a thin handle that passes calls on to the scheme.
C4 frees nothing on its own: the round itself is the scheme's (C5 writes hazard pointers'
round). C4's tests use a test scheme that embeds the components and whose round frees
everything, which is correct only because those tests hold no guards.
*(Changed in L26: the first version of this map put the count and due time in `Domain`.)*

## Components

| Component | Kind | New? | One sentence |
|---|---|---|---|
| `Domain<R>` | struct | C1 | The handle a structure holds. Passes `retire`, `guard` and `cleanup()` on to the scheme; gains `global()`. |
| scheme `R` | `Reclaimer` impl | C1 | Owns its pile, registry and the C4 components. Gains: run a round, and `cleanup`. |
| `Trigger` | struct (component) | C4 | Holds the count and the due time; decides when a round starts and which thread owns it. Called once per 20 retires per thread, not once per retire (L29). |
| **per-thread piles** | list of piles (component) | C4 (L29) | Each thread pushes its retired objects onto its *own* pile: uncontended, ≈ 0.75 ns (Part 8's control). The piles live in a list the scheme owns, never freed, reused like C3's records, so a round takes from all of them, including an idle or exited thread's partial pile. |
| the **count** | signed atomic in the `Trigger` | C4 | Retired objects not yet reclaimed: a cheap stand-in for the pile's length, which a lock-free list cannot give. Up on `retire`, down after a round. May go below zero for a moment. |
| the **threshold** | number, from the scheme | C4 | The count at which a round starts: `max(1000, 2 × records)` for hazard pointers. |
| the **due time** | atomic in the `Trigger` | C4 | When a round must run even if the count is low (every 2 s). Checked at each count update (every 20 retires per thread), and by the executor's periodic wake-up (offload). |
| the **round owner** | rule | C4 | The thread whose compare-exchange sets the count to 0 runs the round. Exactly one. |
| the **executor** | thread + channel | C4 | Optional. Runs rounds on its own thread, so a retiring thread never pays for one. Also wakes every period with no message and runs a round: the deadline for threads that stopped retiring (L29). |
| the **flattener** | `thread_local` queue | C4 | When a round inside a round would start, it is queued and run after, not nested. |
| `cleanup()` | `Domain` → scheme | C4 | Returns only when everything reclaimable right now is freed, including batches another thread's round is still holding. |
| teardown | the scheme's `Drop` | C4 | No readers can exist, so free every retired object without a scan. |
| `global()` | function | C4 | One process-wide default domain. |
| warnings | counters | C4 | Pile above 100,000 objects; executor more than 10 rounds behind. |

## Who holds whom

```
Domain<R> ── Arc ──> Inner
                      ├── root list (C1, debug only)
                      └── scheme R
                            ├── per-thread piles (C4): a list of C2 piles, one claimed per thread
                            ├── registry (C3)
                            ├── Trigger (C4): count (signed, own cache line), due time
                            ├── executor (C4, optional): thread + channel
                            └── round()
thread_local: flattener queue (one per thread, shared by all domains)
```

## One lifecycle: a node retired by your Treiber stack's `pop`

1. **T2** pops node `A` and calls `domain.retire(A)`, which passes it to the scheme. The
   scheme pushes `A` on **T2's own pile** (uncontended) and counts it locally. Every 20th
   retire, T2 adds 20 to the `Trigger`'s shared count; this time the count reaches 1,000,
   the threshold. *(Changed in L29: was "push on the shared pile, add 1".)*
2. **T2** tries a compare-exchange on the count, 1,000 → 0, and wins: T2 owns the round.
   **T3**, retiring at the same moment, sees the count already at 0 and does nothing.
3. **Offload on**: T2 sends "run a round" to the executor and returns at once. **Offload
   off**: T2 runs the round itself, inline.
4. The round (the scheme's code) frees `A`. `A`'s `reclaim` retires `A`'s child `B` —
   another retire, which can cross the threshold and start a round *inside* this round.
   The flattener queues it instead; the outer round runs it when it finishes.
5. While the round runs, other threads keep retiring (count +5). The round subtracts what
   it took (−1,000 + what it pushed back). The count can dip below zero for a moment; it
   is signed so that this is a small negative number, not a huge unsigned one.
6. **T4** retires 10 objects in total and then stops. They sit on T4's own pile, which
   every round can see. With offload, the executor wakes after 2 s with no message and
   runs a round, which takes T4's pile. Inline, the next round any thread runs takes them,
   or `cleanup()` / teardown. *(Changed in L29: was "T4's next retire reads the clock".)*
7. A test ends with `domain.cleanup()`: it runs rounds and waits for any round still in
   progress, then returns with nothing reclaimable left.
8. The last `Domain` handle is dropped. Teardown frees every retired object without a scan,
   because no reader can exist any more.

## Glossary

- **round** — one pass of the scheme: take the pile, free what no reader protects, keep the rest.
- **count** — retired objects not yet freed, as the scheme's `Trigger` tracks them; signed.
- **threshold** — the count that starts a round.
- **due time** — the moment a round runs even below the threshold.
- **owner** (of a round) — the one thread whose compare-exchange zeroed the count.
- **inline** — the owner runs the round on its own thread.
- **offload** — the owner hands the round to the executor thread.
- **executor** — a thread that runs rounds handed to it, in order.
- **flattener** — a per-thread queue that turns a round inside a round into a round after it.
- **cleanup** — run and wait until everything reclaimable now is freed.
- **teardown** — freeing everything when the domain dies.
- **backlog** — rounds handed to the executor and not yet run.

## folly technique on this component (notes/folly_gap_analysis.md)

The folly gap analysis maps nothing new to C4 beyond the coverage rows above: the trigger,
offload, flattener, `cleanup` and teardown are all folly `hazptr_domain` mechanisms already
in the inventory. Its executor findings (sojourn time, saturation, wake throttling) are about
general task executors, not this one-purpose reclaim thread; the backlog warning (row 601)
is the one piece of that axis C4 carries.

---

# Lessons (cards are filled in as each stage starts)

| Lesson | Stage | Idea | Est |
|---|---|---|---:|
| L25 ✅ 2026-11-11 | Map | the map above, retold | 0.5 h |
| L26 ✅ 2026-11-11 | Model | when a round runs: count, threshold, owner, signed count, due time | 2.5 h |
| L27 ✅ 2026-11-11 | Model | who pays: inline vs offload, the flattener, `cleanup`, teardown, `global` | 1.5 h |
| L28 ◐ | Core | the `Trigger` component ✅ (built + 8 std tests). Open: `Reclaimer::retire` returns `Option<Round>`; **`Domain::retire` runs an owned round inline** (the first piece of `Domain` work); a test scheme that embeds the `Trigger` | 1.5 h (≈ 1 h left) |
| L29 ✅ 2026-11-15 | Behaviour | count trigger + owner (loom: exactly one owner); signed count test; **bench**: count per object vs per chain at 8 threads | 3 h |
| L30 | Behaviour | **per-thread piles** (new, L29): the list of piles with claim/release reuse; push to own pile + local count, shared count every 20; a round takes all piles; loom: owner push vs round take, an exited thread's pile taken and reused | 3 h |
| L31 | Behaviour | time trigger, revised: the executor's periodic round (`recv_timeout(period)`); the due check at each count update; a slow retirer is still freed | 1.5 h |
| L32 | Behaviour | flattener: one entry point, `run_or_defer` (callers never check `in_round`); nested retire stays one round deep; the flag survives a panic | 2 h |
| L33 | Behaviour | `Executor` trait + `ThreadExecutor`; **`Domain::with_offload` and the dispatch: defer / offload / inline** (same frees, different thread pays; backlog warning) | 3.5 h |
| L34 | Behaviour | **`Domain::cleanup()`** → the scheme's: in-progress rounds counted; takes every thread's pile | 2.5 h |
| L35 | Behaviour | teardown (the scheme's `Drop`), **`Domain::global()`**, list-too-large warning; journal | 2.5 h |
| | | **total** | **24 h** |

### L25 — The map  ✅ 2026-11-11
- **Output**: the eight steps retold. Corrected: the count and the due time are two
  *triggers* (either one starts a round), not flags, and the owner (the compare-exchange)
  is a third, separate job; the flattener exists for recursion on the **same** thread's
  stack (round → reclaim → retire → round …), not for a round on another thread.

### L26 — When a round runs  ✅ 2026-11-11 (Output written by the teacher, on request)
- **Where on the map**: count, threshold, owner, due time
- **Input**: L25; the C2 pile (`push`, `take_all`); the C3 registry (record count)
- **Teacher presents**: a sketch of the `Trigger` component and of `retire`'s path in a scheme
- **Questions**:
  1. Why is the threshold `max(1000, 2 × records)` and not a fixed 1,000? (Scan cost per
     retired object; and what bounds the number of objects waiting.)
  2. `retire` pushes onto the pile, then adds 1. Write the trace in which the count goes
     below zero. What does an unsigned count do on that trace?
  3. A thread retires 10 objects and stops. With no timer thread, who notices that 2 s
     have passed, and what makes exactly one thread take the time-triggered round?
     What count does that owner take?
  4. Why check the count first and the clock second?
- **Exhibit**: the negative-count trace (Q2) — a single-threaded test can force it by
  calling the steps in order; then a loom model.
- **Output**: `notes/reclaim_model.md` §11 "When a round runs": the rules, the trace, every
  trigger signature
- **Gate**: you can say why the count is signed, with the trace that needs it
- **Est**: 2.5 h

# Decided in L29 (2026-11-15): per-thread piles, a count per 20, the deadline off `retire`

**Measured** (`benches/trigger.rs`, ns per object, whole machine, 1 → 8 threads):
`per_object` 1.94 → 16.8 · `per_chain` (20) 0.064 → 1.16 · `clock` (`now_ns` on every
retire) 24.7 → 36.3, flat from 2 threads (unexplained) · control 2.06 → 0.30. Deciding
*whether* to run a round cost 10–40× the push itself, and the clock was most of it.

**The problem**: both criteria were checked inside every `retire`. How to check them less
often without breaking their promises — capacity (garbage below the threshold) and
deadline (nothing waits much past 2 s, *including* a thread that retires a few objects and
stops)?

**Decided:**
- **Each thread pushes onto its own pile.** Uncontended: ≈ 0.75 ns at 8 threads (Part 8's
  control). The push stays a compare-exchange, because a round's `take_all` (`swap`) may
  run at the same moment — C2's pair, already loom-checked. No chains for the pile: chains
  only spread contention, and there is none.
- **The piles are visible.** They live in a list the scheme owns (like C3's registry:
  only grows, never freed while the scheme lives, claimed per thread and released at
  thread exit for reuse). A round takes from every pile, partial ones included, so an
  idle, stuck, exited or panicked thread loses nothing. This is the original hazard-pointer
  paper's shape (per-thread retired lists, with other threads taking over inactive
  threads' lists — from memory, not checked against the paper).
- **The shared count is updated every 20 retires per thread** (`on_retire(20)`), from a
  plain local counter. The count can lag by ≤ 19 per thread (152 at 8 threads, against a
  threshold ≥ 1,000): a round can start slightly late, never wrongly. 20 is inherited from
  C2, not tuned: at N = 64 the count costs ≈ 0.26 instead of 0.84 ns per object, but can
  lag by half a threshold at 8 threads.
- **The deadline moves out of `retire`.** With offload, the executor waits with
  `recv_timeout(period)`; a timeout runs a round. `retire` reads the clock only inside
  `on_retire`, i.e. once per 20 retires (≈ 1.1 ns per object at 1 thread).
- **Predicted cost of `retire`** at 8 threads: ≈ 0.75 (own pile) + ≈ 0.8 (shared count
  / 20) + ≈ 1.8 (clock / 20) ≈ 3.4 ns per object, against ≈ 53 ns per object today (count
  + clock on every retire). To check with a bench once L30 exists.

**Rejected**, with the reason:
- *Per-object count, clock in every retire (folly's shape)*: ≈ 53 ns at 8 threads.
- *Private per-thread buffers of 20 (crossbeam's bags, 64)*: an idle thread's partial
  buffer is invisible to every round, so the deadline breaks for the slow retirer it
  exists for. crossbeam accepts that; here the visible piles cost one list and avoid it.
- *Periodic thread with no batching*: keeps the deadline but leaves the shared count at
  16.8 ns per retire.

**Open — inline mode** (`Domain::new`, no thread). Proposed: keep the `Trigger`'s due check
at each count update (every 20 retires per thread). A thread that stops before its 20th
retire leaves its objects on its visible pile, freed by the next round any thread runs, by
`cleanup()` or by teardown — so inline mode's deadline holds only while some thread keeps
retiring. State it in the docs; confirm in L31.

**Open — the clock's scaling**: why the clock read does not scale (flat ≈ 37 ns
whole-machine from 2 to 8 threads) is not explained; a bench of `now_ns()` alone would show
whether the read itself serializes.

# Decided outside a lesson (2026-11-15): where offloaded rounds run, and whose channel

No channel of our own exists yet (`concurrent` has a one-shot cell, the bounded MPMC ring
and SegQueue, none with a blocking receive), and `reclaim` cannot use anything from
`concurrent`: `concurrent` depends on `reclaim`, so that would be a cycle. crossbeam never
meets this cycle (its queue and channel crates depend on `crossbeam-utils` only, and
`crossbeam-epoch` keeps its own private queue); folly breaks it by injection
(`hazptr_domain::set_executor`). Both are adopted:

- **B — the application chooses the executor (folly).** `reclaim` defines a public
  `Executor` trait: "run this offloaded round on some thread". `Domain::new` runs rounds
  inline; `Domain::with_offload(scheme, executor)` takes any `Executor`. `reclaim` ships one,
  `ThreadExecutor`: a thread plus a `std::sync::mpsc` channel. The backlog counter and its
  warning move from the executor into `Domain`, so they work for any executor. Signatures:
  `notes/reclaim_model.md` §12, "Changed 2026-11-15". Built in **L32** (+0.5 h: 3 → 3.5 h).
- **A — what needs no reclamation moves down (crossbeam-utils).** `Parker`, the bounded
  MPMC ring, and the planned `EventCount` and bounded channel live in `concurrent-utils`,
  below `reclaim`. Plan: `PRODUCT_TREE.md` §9, "Crate layout (2026-11-15)".
- **The swap, a follow-up after the bounded channel exists:** `ThreadExecutor` replaces
  `std::sync::mpsc` with the bounded channel from `concurrent-utils`. A full channel
  falls back to an inline round instead of waiting. Acceptance: C4's offload tests pass
  unchanged, plus a test that a full channel runs the round inline. An unbounded channel
  on SegQueue needs `reclaim` and can never be this channel.

# Decided in L26 (2026-11-11)

- **Q1 — threshold = `max(1000, 2 × records)`.** The threshold is the smallest number of
  waiting retired objects at which the count trigger starts a round (the time trigger can
  start one with fewer). The scan reads every record once per round (≈ 100 ns each), and
  at most `records` objects can be protected, so a round frees at least
  `threshold − records ≥ records` objects: scan cost per freed object ≤ ≈ 100 ns,
  whatever the number of records. With `1 ×` a round could free nothing. The `max(1000,
  …)` floor keeps a small registry from running a round every few retires. The same
  formula bounds waiting garbage to O(records).
- **Where the count lives — in a `Trigger` component the scheme owns, not in `Domain`.**
  Raised by the learner: the scheme knows when to clean. The threshold uses the scheme's
  own record count, and epoch may not use a count at all (crossbeam collects every 128
  pins, with no global count). This is what the ladder already decided ("a library of
  components the implementors assemble differently") and what `notes/reclaim_model.md` §8
  already says (`Domain` passes `retire` on to the scheme); the first C4 map had drifted.
  The count exists because a lock-free list cannot report its length without walking it.
- **Three rules the `Trigger` must keep.** (1) `after_round(taken, freed)` adds
  `taken − freed`, which can be negative (Q2). (2) A count-triggered round also moves the
  due time forward. (3) The time-trigger owner (compare-exchange on `due`) takes the count
  with `swap(0)`, and gives back a result ≤ 0, so the two triggers split the count instead
  of both claiming it.
- **Cost, to be measured, not assumed.** One shared count with a `fetch_add` per retire is
  Part 8's one-head problem again. Predicted at 8 threads, per object: per-object count
  ≈ 125 ns; per chain of 20 ≈ 0.8 + 125/20 ≈ 7 ns; per thread-local batch of 64 ≈ 3 ns.
  A clock read on every retire is a second suspected cost (tens of ns, unmeasured on the
  M2). Build it per call first; L29's bench decides about batching. Per-thread batching
  needs the thread cache the ladder deferred — this bench may be its trigger. `count` and
  `due` sit on separate cache lines.
- **Q2 — the count is signed.** `retire` pushes, then adds 1. A round can take and free a
  node between the two, and `after_round` subtracts it before its `+1` lands: the count dips
  to −1 (−k with k threads in that window) and returns to the right value when the `+1`s
  land. Unsigned, `0 − 1` wraps to ≈ 1.8 × 10¹⁹, and any threshold check in the window
  starts a round for a handful of nodes.
- **Q3 — the time trigger.** No timer thread: the clock is read only inside `retire`, so a
  slow retirer's garbage is freed, a *stopped* retirer's waits for `cleanup()` or teardown
  (state it in the docs). The compare-exchange on `due` picks one time owner; it takes the
  count with `swap(0)` so the count and time triggers split the count instead of both
  claiming it (otherwise `after_round` subtracts twice and the count drifts low by a whole
  threshold).
- **Q4 — count first, clock second.** The count check is free (`fetch_add` returns the
  value) and a count-triggered round moves `due` forward, so a clock read after it is
  pointless. Consequence: every retire that does *not* fire the count trigger reads the
  clock — 999 of 1,000 in a steady stream. Predicted cost: tens of ns per retire, unmeasured;
  L30 measures `Instant::now()` on the M2 and decides on checking the time once per batch.

### L27 — Who pays for a round  ✅ 2026-11-11 (Output written by the teacher, on request)
- **Where on the map**: inline / offload, executor, flattener, `cleanup()`, teardown, `global()`
- **Input**: L26 (§11: a thread *owns* a round); your Treiber stack's `pop`; Part 8's
  numbers
- **Teacher presents**: a sketch of the owner's three paths (inline, offload, nested) and
  of `cleanup()`
- **Questions**:
  1. Inline: which `pop` pays for a round, and roughly how much, next to a normal `pop`?
     What does offload move, and what does the retiring thread pay instead?
  2. When is offload *worse*? (Executor slower than retirement; freeing on another core.)
  3. A round frees `A`, whose `reclaim` retires `A`'s child. Write the trace that
     overflows the stack. Where must the flattener's queue live, and does the executor
     thread need it too?
  4. A test retires N objects, calls `cleanup()`, asserts N drops. Write the trace where
     it fails although `cleanup()` ran a round. What must `cleanup()` wait for?
  5. Teardown frees without a scan: why is that safe? If the executor thread holds an
     `Arc` to the scheme, when does the scheme drop?
  6. `global()` is a `static`: when is it dropped, and what happens to its garbage? Why
     can't it be written once as a generic `Domain::<R>::global()`?
- **Output**: `notes/reclaim_model.md` §12 "Who pays for a round": the exhibits and every
  remaining C4 signature
- **Gate**: you can name who pays in each of inline, offload and nested, and what
  `cleanup()` waits for
- **Est**: 1.5 h

# Open (2026-11-15): a panic inside a round — come back when the orchestration exists

**Decided (learner):** a failed job is **recorded, and the caller decides** whether to start
a new round; other jobs keep running. `flatten::run_or_defer` does its part: each job runs
inside `catch_unwind`, the loop goes on, and the failures come back as `Vec<Failed>`
(`#[must_use]`). A failed job cannot run again (it was an `FnOnce` holding its `Round`), so
"re-run" means owning a new round.

Two levels are **not handled yet**, because the layer that would handle them (the scheme's
`run_round`, `Domain::dispatch`) is not built:

1. **The pile — `RetiredList::free_all` (C2, finished code).** A panicking
   `Retirable::reclaim` unwinds out of the loop, so every link after it is never freed: a
   leak. Fix to decide: catch per object, free the rest of the chain, keep the first panic.
2. **The round — the scheme's `run_round`.** A round that panics never calls
   `Trigger::end_round`, so `owned_rounds` stays +1 forever (`cleanup()` would wait for
   ever) and the count is off by `taken`. Fix to decide: a guard whose `Drop` calls
   `end_round` (the bad object counts as freed — it cannot be retried), plus a `failed`
   counter in the `Trigger` next to `too_large`.

**Where they land:** level 2 with the test scheme's `run_round` (L28) at the latest;
`Domain::dispatch` receives `Vec<Failed>` in L33 and decides (report, re-raise, or a new
round); the "`cleanup()` hangs on a round that never reported back" test in L34; level 1
whenever the pile is next touched (no later than C5, the first scheme that really frees).

# Changed (2026-11-15): the flattener has one entry point

Three separate functions (`in_round`, `defer`, `run_flattened`) relied on every caller
checking `in_round()` first; one caller forgetting would nest rounds again and clear the
flag mid-loop. `run_or_defer` decides by itself, so the check cannot be skipped.

L32's tests stay the same, only calling `run_or_defer`: maximum depth 1 on a 10,000-long
chain; FIFO order; a job can defer more jobs; the flag is cleared even when a job panics.

# Decided in L27 (2026-11-11) — details in `notes/reclaim_model.md` §12

- Inline: the owning `pop` pays the round (≈ 20 µs: p99.9 is the round). Offload: the
  executor pays the round, the owner a send (+ a wake). Nested: deferred on this thread.
- Offload risks: backlog breaks the garbage bound (warn above 10; inline fallback is an
  L32 choice); remote frees on the executor's core (L32 measures).
- Flattener: `thread_local` flag + queue, checked before offloading; covers the executor.
- `cleanup()`: a round of its own, then wait for the counter of rounds *owned and not
  finished* (incremented at ownership, so it covers queued and deferred rounds).
- Teardown: no scan (guards hold an `Arc`). Executor holds a `Weak`; no self-join.
- `global()`: never dropped; one per concrete scheme (no generic statics).
- Found while writing signatures: the dispatch (who pays) lives in `Domain`, which has the
  `Arc`; the scheme's `retire` returns `Option<Round>`; `Round` is a non-`Clone` token.
