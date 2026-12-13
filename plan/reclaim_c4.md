# `reclaim` — the teaching plan for C4 (when a round runs, and who pays for it)

> **Covers**: edit 7 of `plan/reclaim_ladder.md`, C4. Planned 15 h + ≈ 4 h modeling, + 1 h for
> the trigger bench added in L26, + 0.5 h for the `Executor` trait, + 3 h for per-thread piles
> (L29's new direction, 2026-11-15), + 0.5 h for the inline dispatch in `Domain`, + 1.5 h for D1/D4/D8, + 1 h for the design pass (2026-11-26) = **26.5 h**.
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
| Core | L28 | the `Trigger` component; `Domain::retire` running a round inline; a test scheme that embeds it and frees on every round; `free_all` panic-safe; time rounds always run | 2.5 h |
| Behaviour | L29–L35 | count trigger + its bench, per-thread piles, time trigger, flattener, offload, `cleanup`, teardown + `global` + warnings | 19.5 h |
| | | **total** | **26.5 h** |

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
| L28 ◐ | Core | the `Trigger` component ✅ (built + 8 std tests). Open: `Reclaimer::retire` returns `Option<Round>`; **`Domain::retire` runs an owned round inline** (the first piece of `Domain` work); a test scheme that embeds the `Trigger`; `free_all` panic-safe (D1); time / `take_now` rounds always run (pass item 3) | 2.5 h (≈ 2 h left) |
| L29 ✅ 2026-11-15 | Behaviour | count trigger + owner (loom: exactly one owner); signed count test; **bench**: count per object vs per chain at 8 threads | 3 h |
| L30 | Behaviour | **per-thread piles** (new, L29; D7, D8): the list of piles with claim/release reuse; push to own pile + local count, shared count every 20; a round takes all piles; loom: owner push vs round take, an exited thread's pile taken and reused; the `thread_local` entry with a `Weak` owner | 3.5 h |
| L31 | Behaviour | time trigger, revised: the executor's periodic round (`recv_timeout(period)`); the due check at each count update; a slow retirer is still freed; **per-domain tick registration on a shared executor** (see "Open for L31") | 1.5 h |
| L32 ✅ 2026-11-15 | Behaviour | flattener: one entry point, `run_or_defer` (callers never check `in_round`); nested retire stays one round deep; the flag survives a panic | 2 h |
| L33 | Behaviour | `Executor` trait + `ThreadExecutor`; **`Domain::with_offload` / `with_executor` (`Option<Arc<dyn Executor>>`) and the dispatch: defer / offload / inline** (same frees, different thread pays; backlog warning); `try_defer` (D3, pass 1), `run_caught` / `record_failure` (D2, pass 2), `abandon_round` (D4); `try_with` fallbacks (pass 5) | 4.5 h |
| L34 | Behaviour | **`Domain::cleanup()`** → the scheme's: in-progress rounds counted; takes every thread's pile | 2.5 h |
| L35 | Behaviour | teardown (the scheme's `Drop`), **`Domain::global()`**, list-too-large warning; journal | 2.5 h |
| | | **total** | **26.5 h** |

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
  inline; `Domain::with_offload(scheme, executor)` takes any `Executor` *(superseded
  2026-11-26: `with_offload(scheme)` + `with_executor(scheme, Arc<dyn Executor>)` — see
  "Decided for L33")*. `reclaim` ships one,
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

# Build order (2026-11-27): components first, then the connection

The learner chose to finish each component on its own, tested with fakes, before `Domain`
connects them. The lesson rows below (L28–L35) keep their content; the order and status now
live in `plan/reclaim_c4_sketch.md`, "Order to build in": A1–A7 (trigger tests, `free_all`
tests, `flatten` additions, executor tests, `thread_piles`, `RoundReport`, `FreeAll`), then
B1–B7 (`Domain`: fields and constructors, inline dispatch, nested, offload, tick, `cleanup`,
teardown + `global`). ≈ 16 h left.

# Design pass (2026-11-26) — all nine items approved

A full walk of every path (inline, nested, offload, tick, cleanup, panic, thread exit,
domain drop, executor drop) found nine problems; the learner approved every fix. Details and
the exact sketch changes: `plan/reclaim_c4_sketch.md`, changelog line "Design pass, items
1–9". In short:
1. `try_defer` hands back the value (the `Round`), not a boxed job — else `dispatch` could
   not offload.
2. Each dispatched job catches its own panic and records it in its own domain; re-raise only
   in `cleanup()` — **revises D2** (no immediate re-raise on the inline path).
3. Time rounds and `take_now` rounds always run (no give-back for ≤ 0) — else a slow
   retirer's uncounted objects are never freed, and `cleanup()` misses them. Changes built
   `trigger.rs` and one L29 test.
4. `cleanup()` inside a round panics (it would deadlock).
5. `try_with` at thread exit: an orphan pile per `ThreadPiles`; `flatten` runs jobs directly.
6. C5 requirement: a guard holds an `Arc` to its scheme, or teardown's "no reader" fails.
7. Visibility: `Executor`, `OffloadedRound` `pub`; `OffloadedJob` `pub(crate)`; `Inner`
   holds `Arc<dyn Executor>` (the code has `Box`).
8. `backlog_warnings` counter in `Inner`.
9. Docs: the crate assumes `panic = "unwind"`.

Cost: +1 h (items 1, 3, 5 change built code) → C4 **26.5 h**.

# Decided by the teacher (2026-11-26, on request): every open C4 question

The learner asked for one fully working design. Each decision below closes a question
recorded elsewhere in this file; the sections it closes stay below as history.

**D1 — panics, all three levels** (closes "Open (2026-11-15)"). Each level does one job:
- *Level 1, the pile:* `RetiredList::free_all` runs every `reclaim` under `catch_unwind`,
  keeps going, and returns `(freed, first_panic)`. The rest of the chain is never leaked.
  The panicking object counts as freed: its state is unknown, so it cannot be retried.
  (C2 code; changed in L28.)
- *Level 2, the round:* a scheme's `run_round` calls `trigger.end_round(round, freed)`
  **first**, then, if `free_all` reported a panic, re-raises it with `resume_unwind`. No
  guard needed: nothing else in a round can panic (the scan is the crate's own code).
  *(Revised 2026-11-27, learner: `run_round` returns `RoundReport { panicked, first_panic }`
  instead of re-raising, so the domain can count failed reclaims, not only failed rounds;
  `Inner` gains `failed_reclaims`. See the sketch's changelog.)*
- *Level 3, the flattener:* unchanged — catches it, records a `Failed`, keeps draining.
- **No automatic re-run.** Level 1 already freed everything except the bad object.

**D2 — the failure policy, `Domain::handle_failures`** (closes point 2 of "from side
questions"). `Inner` keeps `failed_rounds: AtomicUsize` and
`first_failure: Mutex<Option<Box<dyn Any + Send>>>` — a domain-level diagnostic, like the
backlog, because the domain cannot reach a scheme's `Trigger` generically.
- **Inline path:** count each failure, then re-raise the first with `resume_unwind`: the
  retiring thread sees the panic, as it would from a panicking `Drop` of a `Box`.
- **Offload path:** count, and keep the first payload in `first_failure`. Never re-raise on
  the executor thread: it serves every domain sharing it. `cleanup()` re-raises a stored
  payload after it has waited, so a test or a shutdown path sees it.
- `pub fn failed_rounds(&self) -> usize` for anyone who wants to look.

**D3 — the executor sending to itself** (closes point 4): **option (c)**,
`flatten::try_defer(job) -> Option<job>`. Inside a round it queues `job` and returns
`None`; otherwise it hands `job` back, and `dispatch` offloads it or runs it with
`run_or_defer`. The flag stays private, and a job handed back proves this thread is not in
a round. (b) works too, but reopens the check `run_or_defer` was made to hide.

**D4 — an `OffloadedRound` dropped without running** (closes point 3's gap). It holds
`Option<Box<dyn OffloadedJob>>`, a crate-private trait with two exits:
`run(self: Box<Self>)` and `abandon(self: Box<Self>)`. `OffloadedRound::run(self)` takes
the job and calls `run`; its `Drop`, if the job is still there, calls `abandon`: upgrade,
`scheme.abandon_round(round)` (= `trigger.end_round(round, 0)`), `backlog − 1`. The objects
never left the piles, so the count is restored and a later round frees them. `Reclaimer`
gains `fn abandon_round(&self, round: Round)`. Nothing runs a round inside a `Drop`.
*(Changed 2026-11-26, the learner's choice: a trait with two methods instead of one
`FnOnce(Run)` closure with a `Run::Yes | Run::No` flag. Both give one owner of the `Round`
and two exits; the trait names each exit as its own method.)*

**D5 — the tick** (closes "Open for L31", both questions).
- `pub trait Tick: Send + Sync { fn tick(&self); }`. The `Executor` trait gains a
  **required** `fn add_tick(&self, tick: Weak<dyn Tick>)`, so no executor silently loses
  the deadline.
- `Inner<R>` implements `Tick`: `if let Some(r) = scheme.tick() { … }` runs the round
  **inline on the executor thread** (`run_or_defer` + the offload failure policy), **not**
  through `dispatch`, which would offload it to the executor's own channel.
- Registered **after** `Arc::new`, with `Arc::downgrade(&inner)` (the `new_cyclic` race).
  Dead ticks are dropped on each pass (`retain` on a successful upgrade).
- **Different periods:** the executor's timeout is only how often it *asks*; each domain's
  `Trigger` decides with its own `due`. `with_offload` polls every 1 s, so the deadline is
  at most period + 1 s (3 s by default). `ThreadExecutor::spawn(poll: Duration)`.

**D6 — inline mode's deadline** (closes the L29/L31 open item): as proposed. The due check
runs at each count update (every 20 retires per thread). A thread that stops before its
20th retire leaves its objects on its visible pile; the next round any thread runs,
`cleanup()` or teardown frees them. Documented: a strict deadline needs offload.

**D7 — per-thread piles are their own type, `ThreadPiles`** (closes the L30 open item).
Not `Registry<P>`: its `Payload::clear` contract means "release empties the payload", and a
released pile must **keep** its objects. A scheme holds `piles: Arc<ThreadPiles>`.

**D8 — finding a thread's pile, and handing it back at thread exit** (L30). One
`thread_local` per thread: `RefCell<Vec<Entry>>`, `Entry { id: u64, owner: Weak<ThreadPiles>,
pile: *const ThreadPile }`. `id` comes from a global counter and is never reused; it is the key `mine()` matches
on. *(Corrected 2026-11-28: the `id` is kept for clarity, not safety — the entry's `Weak`
already keeps a dead `ThreadPiles`'s address from being reused, so comparing
`Weak::as_ptr` would be safe too. The learner chose the explicit key.)* At thread exit the
`thread_local`'s `Drop` upgrades each `owner`, and only if it is alive releases the pile
(`in_use = false`): a dead scheme's freed pile is never written. Dead entries are pruned on
lookup.

**Hours:** L28 1.5 → 2 h (D1), L30 3 → 3.5 h (D8), L33 3.5 → 4 h (D4); C4 24 → **25.5 h**.

# Decided for L33 (2026-11-26): who owns the executor

- **`Inner` holds `executor: Option<Arc<dyn Executor>>`.** `None` = inline (`Domain::new`).
- **`Domain::with_offload(scheme)`** creates a private `ThreadExecutor` as the default.
- **`Domain::with_executor(scheme, shared: Arc<dyn Executor>)`** lets several domains share
  one executor.
- **Reason:** `Executor` is a trait the application provides, and a `Box` would stop one
  executor from serving many domains; an `Arc` costs nothing per round (cloned once, at
  construction).
- **Consequences:**
  - The executor thread stops when the **last** `Arc` drops. That drop can happen on the
    executor thread itself (it ran the last round of a dying domain), so its `Drop` must not
    join its own thread.
  - A shared executor needs **per-domain tick registration** (a `Weak` per domain, dead ones
    removed) — L31's open question, below.
  - `OffloadedRound` still holds a `Weak` to `Inner`, so a dead domain's queued rounds do
    nothing when they run.

# Decided for L33 (2026-11-26, from side questions): the offload path, reviewed

1. **`OffloadedRound::run(self)` returns `()`**; `job: Box<dyn FnOnce() + Send>`. The job
   `dispatch` builds holds `Arc::downgrade(&self.inner)`. It does `upgrade()` (dead domain →
   return), then `flatten::run_or_defer(… run_round(round) …)`, then
   `backlog.fetch_sub(1, Relaxed)`, then handles the failures itself. Reason: with offload
   the retiring thread has already returned, and the executor is application code that
   knows nothing about schemes; `Failed` is `pub(crate)` and cannot appear in a public
   signature. *Review:* the upgraded `Arc` may be the last strong one, so `Inner` — and a
   private `ThreadExecutor` — may drop **on the executor thread**: the "never join its own
   thread" case.
2. **One failure-policy function in `Domain`** (count in the `Trigger`'s `failed` counter /
   own a new round / re-raise — still to decide), called from the inline path and from the
   offload job. *Review:* re-raise must not happen on the executor thread — it would kill
   the thread and the channel for every domain sharing it.
3. **The backlog counter lives in `Inner`**: `dispatch` adds 1 before `execute`, the job
   subtracts 1; the executor never touches it, so a custom executor gets it for free.
   `Relaxed` (a diagnostic; `cleanup` waits on `owned_rounds`). *Review — gap:* a round
   handed over but **never run** (the executor has shut down and its send fails, or a
   custom executor drops it) leaves the backlog and `owned_rounds` at +1, so `cleanup()`
   waits for ever. To decide: an `OffloadedRound` dropped without running ends its round
   (or runs it inline) in its `Drop`.
4. **The executor thread uses the flattener too** (L27): the job calls `run_or_defer`.
   **Gap, to decide:** a round owned inside a round on the executor thread goes
   `reclaim → retire → dispatch → offload`, so the executor sends to its own channel —
   harmless with unbounded `mpsc`, a deadlock with the planned bounded channel. L27's rule
   was "check in-round before offloading", but `in_round()` is private now. *Review of the
   options:*
   - (a) `dispatch` always goes through `run_or_defer` and decides offload inside the job —
     **does not work**: inside any job the flag is already true (the top-level job too), so
     the job cannot tell a nested round from a top-level one, and still offloads to itself.
   - (b) `in_round()` becomes `pub(crate)` for `dispatch` only — works (L27's rule).
   - (c) `flatten::try_defer(job) -> Option<job>`: inside a round it queues `job` and returns
     `None`; otherwise it hands `job` back, and `dispatch` offloads it or runs it with
     `run_or_defer`. Works and keeps the flag private: a job handed back proves this thread
     is not in a round. (Teacher's preference.)

# Open for L31 (2026-11-26): the tick with a shared executor

With `with_executor`, one executor serves many domains, so "on timeout, tick the domain"
becomes "tick every live domain registered with this executor". Proposed shape: the
executor keeps a list of `Weak` tick handles, one per domain, registered by
`with_offload` / `with_executor`; on each timeout it upgrades each one, ticks the live
ones and removes the dead ones. To decide in L31: whether registration is part of the
`Executor` trait (every executor must support it) or only of `ThreadExecutor` (a custom
executor then has no deadline), and how often a shared executor ticks if domains want
different periods.

*From side questions (2026-11-26), reviewed:* the plan was to register the tick with
`Arc::new_cyclic` in `with_offload` / `with_executor`, to have the domain's `Weak` before
`Inner` exists. **Review: a race.** Inside `new_cyclic`'s closure the `Weak` cannot be
upgraded yet; a shared executor's thread that ticks at that moment sees a dead domain,
removes it, and that domain is never ticked. Fix: register **after** `Arc::new` returns,
with `Arc::downgrade(&inner)`. `Inner` needs no `Weak` of its own during construction (the
executor is passed in, or created before `Inner`), so `new_cyclic` is not needed. How the
tick is registered (`register_tick`, the handle type) stays open.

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

## Status (2026-12-14): C4 complete

All of A1–A7 and B1–B7 done. `reclaim` lib: 110 std tests, 19 loom models, Miri clean on every
test that touches memory. Planned 26.5 h; real effort was higher (see journal 43 on the
design passes). What C4 leaves for C5: the `Reclaimer` contract (`run_round` examines every
pile; `cleanup` frees everything retired before the call except reader-protected objects),
the `Executor` contract, `ReclaimConfig`, and the one-round-at-a-time rule with its step-aside
seam (journal 47; a merge alternative is noted there). PR-track candidate: loom's `unpark`
divergence from std (journal 48). Blog parts for C4: from journal entries 28–49.
