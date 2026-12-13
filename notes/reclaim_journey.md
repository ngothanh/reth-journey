# `reclaim` — the journey

Append-only. One entry per decision, written **when it is made**, not
reconstructed afterwards. The blog answers *how*, not *what*: the value is the
route, including the turns that were wrong. A finished crate cannot be read
backwards into this — the near-misses leave no trace in the code.

Entry shape, every time:

```
## N. <the question>
**First answer** — what we were about to do.
**What killed it** — the argument, counterexample, or tool. Name who or what caught it.
**Decided** — the choice.
**Cost** — what was given up, or what it bought in hours.
```

Companion: `notes/07_unsafe_traits.md` holds the same knowledge distilled by
topic. This file holds the order it arrived in.

---

# Session 2026-10-05 — the C1 contract

Thirteen entries. The crate had one `mod sync;` line in it at the start and the
same at the end: all of this is design.

## 1. Does `protect` mint a guard, or retarget one you hold?

**First answer** — framed it as a counting problem: minting costs one
slot acquisition per pointer load, retargeting costs one per operation. `pop`'s
retry loop goes N → 1, a Harris traversal N → 2.

**What killed it** — the counting was true and was not the reason. Minting
**cannot express "stay protected across a retry" at all**: you either drop the
old guard first, leaving an unprotected window (under epoch, an `unpin`/`pin`
gap that anything carried across the loop boundary falls into), or hold both,
which is two live slots for one logical cursor — exactly the 2 → 1 reduction Q3
exists to buy.

**Decided** — retarget. `domain.guard()` once, then overwrite the announcement
in place.

**Cost** — one extra state to document: a guard owning a slot while announcing
nothing. Later turned out to be CORE in P1121, which distinguishes *no record*
from *an unassociated record* — three states, not two.

## 2. Is one trait over hazard pointers and epoch worth the abstraction?

**First answer** — worry about per-operation overhead.

**What killed it** — wrong axis. Monomorphisation makes dispatch free, and
epoch's `protect` compiles to the same load either way. The real tax is
**expressiveness, paid by the client**: a scheme-agnostic structure is written
to hazard pointers' constraints, which are strictly tighter, and the trait can
never carry epoch's `Shared<'g, T>` because hazard pointers have no notion of a
guard-lifetimed pointer.

**Decided** — keep it, and keep it thin — justified as a **measurement
harness**, not as production polymorphism. Nobody will swap schemes at runtime;
the six earlier bench rounds could not attribute a 6× gap because layout and
reclamation varied together, and one queue body behind one trait is what makes
reclamation the only variable.

**Cost** — the honest expectation that the trait serves SegQueue and the Treiber
stack and nothing else ever; Harris and the skiplist go to epoch's native API.
Precedent checked both ways: nobody who has picked a winner ships this
abstraction (crossbeam-epoch, haphazard, folly, seize are all single-scheme);
the libraries that do are the comparison-oriented ones, libcds and xenium. Added
a bench arm — epoch-through-trait vs epoch-native — to price it with a number
instead of an argument.

## 3. Should `protect` hide the retry loop?

**First answer** — three shapes laid out, with a lean toward `protect` looping
plus a `try_protect` escape hatch.

**What killed it** — the objection that a hidden loop is a non-deterministic
spin inside a library call, which is a **recurrence of a bug already fixed**:
`pop`'s check-then-claim removed exactly this. Sharpened past the original
objection: the two loops retry on *the same condition* (`src` changed) and only
the caller knows what the pointer was for, so the inner loop can only
re-stabilise a fact with a lifetime of zero instructions — **and it pays for it
in `SeqCst` fences**, the most expensive thing hazard pointers do. Cost composes
as inner × outer rather than inner + outer.

**Decided** — `try_protect` is the only required method; a looping `protect` is
a **provided default** written over it. One required method, no loop anywhere in
the trait.

**Cost** — nothing, and it resolved an earlier objection about widening a thin
trait.

## 4. Who marked the offload executor "skip"?

**First answer** — asserted that `notes/smr_inventory.md` had marked it skip.

**What killed it** — the question "who marked it as skip?". The inventory marks
it **IMPORTANT**, with the forcing pressure recorded verbatim as the
tail-latency spike that had just been re-derived from first principles minutes
earlier. The plan's not-ported list had demoted it, and claimed the inventory
said so.

**Decided** — audit the whole list. Six of its seven items were marked
IMPORTANT, not optional or skip. One mechanism it omitted — the hashed guarded
set — was **CORE and not listed at all**, and the plan's own argument #2 for a
scheme-owned retire list *is* O(R + H), which a linear scan does not deliver.
Two items were disclaimed in the opposite direction: `sync::list` and
`sync::queue` are built by this plan under other names.

**Cost** — **+35.5 h**, and the realisation that step 4 could not have seen any
of it: throughput averages a millisecond scan spike into "HP is a bit slower",
so the mechanisms that control it were neither justifiable nor, if omitted,
detectable.

## 5. Does `try_protect` promise freshness, or only protectability?

**First answer** — argued for freshness, on Harris, citing folly's
`try_protect(T*& ptr, …)` and haphazard's `Err`-carries-the-new-value as
precedent.

**What killed it** — "but can Harris implement the load themselves?" Yes. And
following that through: **freshness is not durable.** `Ok(p)` could only ever
mean "`src` held `p` at some instant after the announce"; by the time the caller
acts it may be stale again, and a mutating client's re-check *is* its CAS. Then
the precedent collapsed too — **both cited libraries are hazard-pointer-only,
and for hazard pointers the two contracts are indistinguishable**, since it must
re-read for safety either way. The citation could not discriminate and should
never have been offered.

**Decided** — protectability. Epoch returns `Ok(p)` unconditionally and does no
load; hazard pointers keep the re-read as part of their own safety argument, not
as a service to the caller.

**Cost** — none; it removed a load from epoch's hottest path that had nearly
been added to keep a test's shape tidy.

## 6. What does "runs against all three schemes unchanged" mean?

**First answer** — proposed making epoch validate so that client control flow
would be identical under every scheme, on the grounds that a retry path only
hazard pointers execute is a place a bug can hide.

**What killed it** — "then the acceptance test needs to be updated; the outcomes
need to be specific per implementation." Correct, and it exposes the conflation:
*unchanged* means **one source text — no `cfg`, no scheme-specific branch** — and
never meant identical runtime paths. Reading it the other way would have cost
epoch a load per protect to serve a test's shape.

**Decided** — a generic body carrying the scheme-agnostic invariants, plus three
thin wrappers carrying per-scheme outcomes: `retries == 0` asserted under epoch,
`retries > 0` under hazard pointers.

**Cost** — none, and it is the stronger test: "epoch's `Err` path is dead" is a
real claim that uniform control flow would have hidden.

## 7. We have batching — does that hurt tail latency?

**First answer** — separated the axes and showed batching amortises the push
while the scan spike is the executor's job, both already in scope.

**What killed it** — nothing, but the question found something neither audit
had: **an object in a partial batch is invisible to every reclamation round.**
Nineteen of twenty, or sixty-three of sixty-four, are garbage nobody will
collect. Thread exit (C3) and structure teardown (C11) cover two ways they get
stranded. The third — a thread that simply goes quiet — is covered by
`kSyncTimePeriod`, **IMPORTANT at inventory 459, and absent from both the plan
and the not-ported list.** A count threshold bounds garbage by *count*; a slow
retirer sits below it forever and, in the row's own words, "in a queue the
segments are never freed."

**Decided** — both triggers, count and time. Also recorded the sharp detail that
came with it: the retired count must be **signed**, because a round zeroes it
then subtracts what it reclaimed while others add, so it legitimately goes
negative and an unsigned counter wraps into a huge value and triggers runaway
reclamation.

**Cost** — +2 h, and the second silent absence in one session.

## 8. Why did two mechanisms go missing when an audit had just been run?

**First answer** — treated the first audit as thorough.

**What killed it** — the pattern. The guarded set was found by checking the
plan's own complexity claim; the time trigger by asking what batching leaves
stuck. **Neither was findable by the audit that was run, because it started from
the list of *claimed* omissions — which by construction cannot contain the
silent ones.** Two misses from a partial sample meant the real count was not
zero.

**Decided** — sweep from the inventory side and give **all 192 rows** a
disposition: `notes/smr_coverage.md`. Generated programmatically with the row
count asserted, so absence is impossible rather than unlikely.

**Cost** — **+12.5 h** across 25 further gaps, two of them soundness bugs
(announcing a tagged pointer word; no double-retire detection), one
plan/inventory contradiction (C7 requires a row the inventory marks SKIP, and
its stated justification — "what the bags need" — is wrong, since `Bag` is a
fixed array; the real consumer is the skiplist's tower). Three crossbeam rows
reclassified from omissions to a deliberate divergence, since C3 chose immortal
records.

## 9. What does `protect` return?

**First answer** — parked it deliberately: write C1 with the signature that
looks right and let C9's Harris set refute it under `trybuild`.

**What killed it** — the sweep, two sections later. `swap(a, b)` is **CORE**
(inventory 1054) and is how P1121's own traversal example advances two pointers.
A `&'a T` borrowed from `&'a mut self` cannot coexist with a swap, because the
swap needs `&mut` while the reference is live. It did not need to wait for C9.

**Decided** — raw pointer. Which also makes `try_protect` a **safe `fn`** —
announcing an address pins it and nothing more, so the whole unsafe surface
collapses into the dereference.

**Cost** — lifetime-scoped protection is the one thing the inventory credits
haphazard with over folly and P1121 (row 1283), and it is given up. Nothing now
stops a caller retargeting while holding a pointer derived from the previous
announcement; Miri in a client catches it, the type system will not.

## 10. Is `retire` required per scheme, or provided over a shared list?

**First answer** — asked the question as API placement, `Reclaimer` vs
`Domain<R>`, which is nearly cosmetic once `Domain<R> = Arc<R>`.

**What killed it** — the real question is underneath: the two schemes **do not
agree on what a retired list is.** Hazard pointers store intrusively with a
link on the object; epoch stores in bags of 64 with nothing on the object.
Hazard pointers decide per object and retain some; epoch decides per bag,
all-or-nothing, FIFO by seal epoch. A single representation has to pick a side,
and both choices reverse a decision already made for a stated reason — intrusive
costs epoch its bags and with them `Pointable for [MaybeUninit<T>]`; bags cost
hazard pointers the zero-allocation intrusive list that was reason #4 for
scheme-owned lists in the first place.

**Decided** — required per scheme. The shared surface is the **trigger
machinery** — thresholds, executor, flattener — because that decides *who pays
and when*, which is the same question for both. Not the storage.

**Cost** — none; and the falsifier is recorded in case it needs revisiting: name
one representation that keeps intrusive zero-allocation for hazard pointers and
contiguous 64-object bags for epoch.

## 11. Declared roots, or documented roots?

**First answer** — presented it as a genuine toss-up, conservative versus novel,
and leaned on the absence of precedent.

**What killed it** — "from the engineering side, I do not like to solve a
problem and guard it by document." Then the strongest counter-argument failed on
its own: a **test-only harness**, where the client registers its roots just for
the test and the production signature stays untouched, cannot work — because
**the bug *is* the divergence between the believed root set and the actual
protect sources.** The original queue believed `{head, tail}` while protecting
through `cur.next`; a check fed the believed set walks head and tail, finds the
retired segment unreachable, and passes. Any check that takes the root set on
trust is blind to exactly this bug class. The inverse — *observing* protect
sources at runtime — fails differently: an observed address can point inside an
object later freed, so the walk itself becomes a use-after-free.

**Decided** — declared. `try_protect` takes `Root<T>`; the domain holds the
roots' addresses and a debug-only `retire` walks them via C10's `for_each_link`
and asserts the retired object is unreachable. Against the original SegQueue the
assert fires. Nothing is locked out: `unsafe fn Root::assume_root` is the
documented regime, available per call site with an `unsafe` and a comment
instead of crate-wide by default.

**Cost** — +4 h, a production signature that cannot be retrofitted, and three
limits written down so a green assert never oversells itself: it catches
*permanent* reachability and not resurrection; `for_each_link` stays trusted
input; it is debug-only and claims nothing about production.

## 12. Should RCU be in scope?

**First answer** — it was already a bare name in the out-of-scope families list,
with no reason recorded.

**What killed it** — nothing; it was declined on merits, and the point is that
"already excluded" was not an answer. Three reasons: it occupies **the same cell
of the ERA lattice as epoch** (integration + applicability, not robustness), and
the five techniques were chosen to span the lattice; its headline property — a
~zero-cost read side — is **unmeasurable on this machine**, since userspace has
no preemption-disabled section and `membarrier` is unavailable on macOS/aarch64,
so the read side would come out epoch-shaped with worse garbage; and its failure
mode is unbounded garbage with blocking progress, which is the property C5 exists
to not have.

**Decided** — out, with the reasoning and two revisit triggers (a read-mostly
pointer with a named consumer, or a move to Linux). What RCU contributes anyway,
free: `synchronize_rcu()` **is** C4's `cleanup()`, and `call_rcu()`'s async half
is the offload executor.

**Cost** — none. And the interview answer is better than having built one.

## 13. `Retirable`'s five questions

Worked as a tutored sequence rather than a decision. Two beats worth keeping.

**The wrong turn** — asked why the trait must be `unsafe` to implement, the
answer given was about `*mut Self` offering no guarantee against concurrent
writers, with a check-before-and-after to detect them. Two things wrong, and the
second is the concept: **at `reclaim` time the grace period has passed, so
nobody is racing you by construction** — that is what the scheme bought — and
the observe/act/re-check instinct is `try_protect`'s protocol, which belongs on
the reader side. Carrying it into `reclaim` would have produced a check in C5
that cannot fail and means nothing. The missing concept underneath: **`unsafe fn`
constrains the caller; `unsafe trait` constrains the implementor**, and the
litmus test is whether a 100 %-safe impl could break safety in code that never
writes `unsafe`.

**The discovery** — asked for the exhibit showing a link whose address moves, the
answer reached for `UnsafeCell`, since interior mutability is the only way to
mutate through `&self`. Right mechanism, and it splits in two: mutating what
*contains* the link moves its address, while mutating the link's *contents*
corrupts the chain. **One mechanism, two violations, two clauses** — and the
second one, non-interference, had not been on the list. `retire_link` turns out
to promise four things, not one: ownership, determinism, stability,
non-interference, with stability and non-interference sharing one precisely
bounded window, from `retire(p)` until `reclaim(p)` returns.

---

# Session 2026-10-05 (cont.) — C1.1, `Retirable`

## 14. Should `reclaim` have a default body?

**First answer** — yes, `drop(Box::from_raw(ptr))`. It is the common case, and
making every implementor restate it is noise.

**What killed it** — the same argument that rejected `SegQueue<T, R = Leak>`.
A default is silently wrong for exactly the consumers the overridable `reclaim`
was designed for:

```
someone implements Retirable for a pool-allocated page
forgets to override reclaim
the default runs Box::from_raw on memory the global allocator never handed out
→ UB, on a reclaimer thread, minutes later
```

`bufpool` pages and P4 price levels are the two named consumers, and a `Box`
default points a footgun at precisely their case. **A bad default is worse than
no default, because it is silently wrong rather than loudly absent.**

**Decided** — no default. Every implementor states its own deallocator.

**Cost** — three lines per implementor, and it sidesteps the question of whether
`Sized` belongs on the method or the trait: `Box::from_raw` in a default body
does not compile, because `Self` in a trait is implicitly `?Sized`.

## 15. A clean build is not evidence that a trait is sound

**First answer** — the C1.1 gate was "`cargo build -p reclaim` clean", and the
first version built clean with `trait Retirable: Send`.

**What killed it** — nothing in the compiler. The trait was missing `unsafe`,
and **every exhibit written minutes earlier** — a shared `static` link eating
the chain, a branching getter leaking the tail, an `UnsafeCell` swap dangling a
stored pointer — was reachable by an implementor writing zero `unsafe`.

`unsafe fn` the compiler enforces. `unsafe trait` is a judgement, and the litmus
test is the only thing that catches it: *could a 100 %-safe impl break memory
safety in code that never writes `unsafe`?*

**Decided** — `pub unsafe trait Retirable: Send`, with the implementor's
obligations as the trait-level `# Safety` block and the caller's as `reclaim`'s.
Keeping those two blocks apart is the same distinction as the trait keyword.

**Cost** — none, but the gate was wrong. For anything with an `unsafe trait` in
it, "compiles and tests pass" is not a gate; the litmus test has to be applied
by hand.

## 16. `retire_link` promises four things, not one

Recorded because the fourth was not on the list when the review started.

**First answer** — two properties: the link must belong to this object, and it
must be the same link every call.

**What killed it** — asking for an exhibit where the link's *address* moves. The
answer reached for `UnsafeCell`, interior mutability being the only way to
mutate through `&self`. Right mechanism, and it **splits in two**: mutating what
*contains* the link moves its address, while mutating the link's *contents*
corrupts the chain. One mechanism, two violations, two clauses.

**Decided** — four properties: ownership, determinism, **stability**,
**non-interference** — with the last two sharing one precisely bounded window,
from `retire(p)` until `reclaim(p)` returns. Naming the window is what makes
them statable rather than vague.

**Cost** — none. The generalisable move is that an exhibit, not the clause,
is the unit of work: writing the trace is what revealed there were two.

## 17. A breakdown that lives only in conversation drifts

**First answer** — C1 was split into seven pieces in conversation, with
**C1.2 = `Root<T>` + `declare_root`**, and the split was never written down.

**What killed it** — `declare_root` takes `&self` on `Domain`, and `Domain` is
C1.3. So C1.2 could not contain it, and the code written for C1.2 had only
`assume_root` in it. From the outside that reads as the `declare_root` concept
having quietly vanished — it had not (it is in the plan in three places), but
nothing checkable said so.

**Decided** — the seven pieces live in the plan with their dependencies, and
their hours are asserted against C1's 7 h row. `declare_root` is C1.3.

**Cost** — none in hours. The lesson is the same one as entry 8: **a plan that
exists only in conversation cannot be audited.** The sub-step split was exactly
the kind of thing that felt too small to write down.

## 18. Decompose by idea, not by smallest compilable unit

**First answer** — C1 was split so each piece was the smallest thing that
compiles on its own. `Root<T>` and its accessors in C1.2; `declare_root` in
C1.3, because it takes `&self` on `Domain` and `Domain` did not exist yet.

**What killed it** — working on roots meant half of roots was somewhere else.
The split optimised for *compiles in isolation* when the property that matters
for learning is **finishes one idea in one sitting**.

And the dependency that forced it was not real. `declare_root` does not need a
whole `Domain<R>` — it needs a **list of root addresses**, and that list is
scheme-independent. A plain non-generic `RootRegistry` removes the dependency
entirely, after which `Domain<R>` is an `Arc` wrapper with a forwarding method
and drops from 2 h to 0.5 h.

**Decided** — eight pieces, each finishing a concept: the object side, roots,
the scheme contract, the reader surface, the handle, then something that
executes. The client-facing API does not change — `domain.declare_root(&self.head)`
is still what callers write.

**Cost** — none in hours. Two generalisable points. First, a dependency that
forces an awkward split is worth re-examining before accepting the split: here
it dissolved under one question, *what does this function actually need?*
Second, there is a difference between a decomposition that is correct and one
that is **teachable**, and the first does not imply the second.

## 19. The build ladder assumed a model that was not there

**First answer** — go straight into C1 and let the design decisions arrive as
they came up. Nine of them did get decided and recorded, and the code for C1.1
and C1.2a is sound.

**What killed it** — the sessions kept stalling on the *model*, not on Rust.
"What is a root" and "what is a Domain" are modeling questions, and they arrived
*after* code depending on the answers had been written. Three separate stalls in
one session, each one a sign that the build ladder was being executed against a
model that existed only in the plan document, not in the builder's head.

**Decided** — `plan/reclaim_modeling.md`: seven sessions, ≈ 8 h, before any more
of the crate. The race · the two halves · roots · what a guard is · how grace is
detected · who owns the garbage · then the traits as *consequences* rather than
decisions. Each session ends in an argument that can be defended and an exhibit
that can be written, not in a file that compiles.

**Cost** — ≈ 8 h, and it is not in the 171 h, which is implementation. Cheap
against three stalls in one session.

**Also decided, after being caught:** tests are the learner's work, not mine.
The existing memory classes unit tests as scaffolding Claude writes directly —
but the tests in `retire.rs` and `root.rs` were **exhibits turned into tests**,
which is the specific skill being taught. Writing them removed the exercise.
Both test modules are now a `TODO(you)` listing exactly which properties need
covering, including the two that cannot be tested single-threaded.

---

# Session 2026-10-11 — Q2: where a root's place has to live

Two entries, one question asked twice. `declare_root` asks that the place
"stays alive, and stays at the same address, until `remove_root`". Both wrong
turns below satisfied a reading of that sentence and were rejected by Miri.

## 20. The place as a plain field of the queue

**First answer** — `SegQueue::new` built `head` as a local, declared the root on
it, then moved it into the struct and returned the struct:

```rust
let head = CachePadded::new(AtomicPtr::new(segment));
let head_root = unsafe { domain.declare_root(&head) };
SegQueue { head, head_root, .. }
```

The `SAFETY` comment said "head is alive and stays at the same address at
initial time". It compiled, and the builder could not see the problem by
reading it.

**What killed it** — Miri, on a 10-line copy of the same shape in the `reclaim`
crate (a function that declares a root on a local and returns both):

```
Undefined Behavior: constructing invalid value of type &AtomicPtr<Node>:
encountered a dangling reference (use-after-free)      reclaim/src/root.rs:59
```

Returning a value moves it. The place was alive the whole time; it was not at
the same address. The root kept the address of `new`'s own memory. The same
would happen at every later move of the queue (into an `Arc`, into a `Vec`),
which is safe code the user is free to write.

The confusion underneath: there are two addresses. The one `head` *holds* (a
segment, on the heap, does not move) and the one *of* `head` (a field of the
queue, moves with it). A root stores the second, because it must find whatever
segment the place holds *now*.

**Decided** — the place goes on the heap.

**Cost** — one allocation per root, and `Drop` now has real work. It also
showed that "alive" and "same address" are separate promises broken at separate
moments: a move breaks the second while the queue lives; a `Drop` that forgets
`remove_root` breaks the first after it dies, if the domain lives on.

## 21. The place in a `Box`

**First answer** — `head: Box<CachePadded<AtomicPtr<Segment<T>>>>`. Proposed by
Claude as "the simplest form", with the argument: moving the queue copies only
the address inside the `Box`; the place on the heap does not move.

**What killed it** — Miri, default settings, in every test at the first `push`:

```
Undefined Behavior: trying to retag ... that tag does not exist in the borrow stack
   reclaim/src/root.rs:59           Root::ptr, from protect, from push
<tag> was created by a SharedReadWrite retag     root.rs:53          (declare_root)
<tag> was later invalidated by a Unique retag    seg_queue.rs:175    (`tail,` moved into the struct)
```

The argument about the address was true and was not enough. A `Box` is an
*exclusive* owner, like `&mut`: the compiler may assume nobody else reaches the
memory while the `Box` is used. Miri models that as a list of permits per
location. `declare_root` added the root's permit on top of the `Box`'s. Moving
the `Box` into the struct is a use of the exclusive owner, and that removes
every permit added after it. Nothing moved and nothing was freed; the root's
*permission* ended.

**The open part, measured.** Miri has two candidate rule sets, because Rust has
not fixed the final one. Same test, same code:

| Model | Result |
|---|---|
| Stacked Borrows (default) | rejects |
| Tree Borrows (`-Zmiri-tree-borrows`) | accepts |

So the honest statement is not "this is undefined behaviour" but "it is not
decided whether this is allowed".

**Decided** — hold the place as a raw address: `Box::into_raw(Box::new(..))`,
freed by hand in `Drop` after `remove_root`. A raw address makes no exclusive
claim, so both models accept it. It is the same way the queue already holds its
segments, which many threads reach at once through `head`, `tail` and `next`.

**Cost** — every access to `head`/`tail` goes through an `unsafe` deref (kept
in two small private functions), and `Drop` must free two boxes in the right
order. In one line: **a `Box` gives a stable address, not a shareable one.**

**Also noted** — the normal tests passed 100 times out of 100 and all six loom
tests passed with this code. Only Miri saw it. Loom checks orderings between
threads, not who is allowed to use an address.

---

# Session 2026-10-12 — Q2 closes, and takes Q3 with it

Four entries. Entry 22 was decided on 2026-10-11 and is recorded here with the
rest of the edit.

## 22. Can the queue move to the scheme's guard first, and change how it protects later?

**First answer** — the plan: yes. Q2 swaps `SegGuard` for the scheme's guard
and keeps the old shape, where a thread that finds a segment full takes the
next one from `cur.next`. Under `Leak` nothing is freed, so that is harmless.
Q3 then changes the loops to protect only through `head` and `tail`. Two small
edits, so a failure can only be one thing.

**What killed it** — the signature written in C1:

```rust
fn try_protect<T>(&mut self, addr: *mut T, root: &Root<T>) -> Result<*mut T, *mut T>;
```

`protect` accepts a `Root` and nothing else. `next` is not a root, and it
cannot be made one: a root is a place that stays alive until `remove_root`, and
`next` lives inside a segment that gets retired. The old shape could not be
typed at all. The plan had argued for this itself, in "Roots are declared, not
documented": the typed root is what makes the declared set equal the actual
set. Its Q2/Q3 split forgot that argument.

**Decided** — one edit. After `push` or `pop` has moved `tail` or `head`
forward, it goes back to the top of its loop and protects through the root
again. `advance_tail` takes the protected segment and returns nothing. One
guard per call instead of a new one per segment.

**Cost** — the safety net of two separate edits. What replaced it is Q1: the
loss-detecting loom model, written against the old code first, passed on the
new shape (preemption bound 2). Planned 4 h + 2.5 h; the hours worked were not
logged.

## 23. When may the cursor retire a segment?

**First answer** — the old conditions with the refcount line deleted: `head`
has left the segment, every slot is consumed, and it has a `next`. The normal
tests passed 100 runs out of 100. All six loom models passed, also with debug
assertions switched on. Claude had said the first test run would be a surprise;
it was not.

**What killed it** — the debug check built in C1, in `concurrent_mpmc` under
Miri:

```
thread panicked at crates/reclaim/src/domain.rs:83:
retire: a root still holds this object (Rule 1 is broken)
```

The queue has two roots and the loop asked about one. `advance_tail` does two
steps, and they cannot be swapped: link the next segment, then move `tail`.
With `SEG_LEN = 2`:

```
pusher P:   fills A, finds it full, links B after A
            ── paused before it moves tail ──                 tail = A
popper C:   pops twice; pops a third time: A is used up, A.next is B
            moves head to B, calls try_reclaim
            A != head, all consumed, next exists → retire(A)  tail = A  ✗
```

A pusher that arrives now protects through `tail_root` and gets a segment that
was already retired. Under `Leak` nothing happens. Under a scheme that frees,
it is a use after free. In this interleaving the paused pusher held a count on
A, so the old refcount check stopped the free; deleting the refcount is what
exposed that nothing ever asked about `tail`.

Only Miri reached it. The window is two neighbouring instructions, and no loom
model has a popper that pops `SEG_LEN + 1` times against a pusher that fills a
segment.

**Decided** — the fix is on the retiring side, not in `advance_tail`:

```rust
if seg == self.tail().load(Ordering::Relaxed) {
    break;
}
```

Looking once is enough because `tail` only moves forward, and it is never
behind the cursor: every earlier segment was retired only after `tail` left it.
After the fix: Miri passes on 20 of 20 schedules of `concurrent_mpmc`.

**Cost** — a segment may be retired one call later. And an open item: the fix
is guarded by Miri's random schedules only; a loom model for it is not written.

**Worth keeping** — the plan already had the sentence "the `reclaim` cursor
stays — it is still how you know `tail` has also passed". The plan knew; the
code did not; the check built two edits earlier is what noticed the difference.
That is the case for declaring roots instead of documenting them.

## 24. Was the flaky `concurrent_mpmc` a bad test or a bad queue?

**First answer** — a test that fails now and then, on code that was about to be
replaced anyway. Easy to wave through.

**What killed it** — counting, before Q2 started. On the refcount code the
test failed 6 runs in 40, always on the same assert ("consumer 1 saw producer 3
out of order: seq 1816 before 1244"). With `try_reclaim` switched off: 0
failures in 100. So the failures came from freeing.

During Q2 the numbers moved the way that reading predicts:

| State of the code | `concurrent_mpmc` |
|---|---|
| refcount, frees with `Box::from_raw` | 6 failures in 40 |
| refcount check deleted, still frees with `Box::from_raw` | fails at once; also "value 63120 popped more than once" |
| `retire` on `Leak` | 0 failures in 100, twice |

The mechanism is a reading, not a measurement: a segment is freed while a
thread still holds its address, the allocator hands the same address out again,
and an exchange on `head` or `tail` succeeds on a segment that is not the one
the thread saw.

**Decided** — Q2 got an acceptance test the plan did not have: 100 runs out of
100.

**Cost** — none. Two things to keep: the Q1 loom model passed on the unsound
refcount the whole time, so it does not see this bug; and "flaky" was the queue
being wrong 15 % of the time.

## 25. For which schemes may the queue cross threads?

**First answer** — the lines that were already there, with the new parameter
added: `unsafe impl<T: Send, R: Reclaimer> Send for SegQueue<T, R>`. Then a
second try: `R: Send` for `Send`, `R: Sync` for `Sync`.

**What killed it** — review, not a tool. The queue holds a `Domain<R>`, which
is an `Arc` around the scheme, and an `Arc<X>` is `Send` or `Sync` only when
`X` is both. Sending the queue to another thread while the caller keeps a clone
of the domain puts the scheme in two threads at once. The compiler never checks
an `unsafe impl`, and `Leak` is `Send + Sync`, so no test could fail.

**Decided** — `R: Reclaimer + Send + Sync` on both lines.

**Cost** — none. The same session also removed a line: `unsafe impl Send for
Segment<T>` was not needed, because every field of a segment is already `Send`
when `T` is. An `unsafe impl` that the compiler would have derived by itself is
a promise nobody asked for.

## Session 2026-11-05 — C2: the pile across threads

## 26. Which orderings does the pile need, and where?

**First answer** — `take_all` written as `swap(null, Release)`: "the pile is
handed over, so release it".

**What killed it** — review first, then loom. `Release` only orders what this
thread did *before* the swap, and the taker has nothing to hand on. What it
needs is the other end: its reads in `free_all` must see what `push` wrote.

**Blog figure (wanted — keep it small):**

```
Thread A: push(C)                          Thread B: take_all + free_all
  link.obj     = 600   ┐
  link.reclaim = 7400  │ written BEFORE
  link.next    = top   ┘
  CAS head → 608  ── Release ───────────►  swap head → null  ── Acquire
                                             ┌ read next         (Relaxed)
                                             │ read obj, reclaim
                                             └ call reclaim(obj)
```

One `Release` covers all three writes above it; one `Acquire` covers all the
reads below it. Every other access is `Relaxed`: `push` only copies and
compares the address of the top, it never opens it. Links pushed by other
threads (2040 by X, 508 by Y) are covered too, because every change to `head`
is a read-modify-write, so they form one release sequence.

Negative controls, loom model `retire::loom_tests::two_push_one_taker`:

| Change | loom |
|---|---|
| `take_all`: `Acquire` → `Release` | red: `Causality violation: Concurrent load and mut accesses`, created `retire.rs:61` (`RetireLink::new`), load `retire.rs:147` (`next` in `free_all`) |
| `push` CAS success: `Release` → `Relaxed` | red, same place |
| both right | green, 1.3 s |

The failing read is the very first one in `free_all`, and the write it is not
ordered after is the link's *creation*: without the pair, the taker may reach
a link that, in its view, was never built.

**Decided** — `push`: CAS success `Release`; `take_all`: `swap` `Acquire`;
everything else `Relaxed`.

**Cost** — none in code. It narrowed an earlier belief: in MPMC, loom missed a
missing ordering on a compare-exchange hand-off. Here it caught both. The
difference is the shape: MPMC claimed a slot by CAS and wrote the data
*after*; the pile writes the data *before* its `Release`. The negative control
is still the only way to know which case you are in.

## 27. A chain of retired objects: one exchange for many (L19)

**Problem** — after sharding and padding (L18), sharing still cost ≈ 2× at
2–4 threads and ≈ 8× at 8, against one pile per thread. Every retired object
was one compare-exchange on a shared line.

**Built** — `Chain { top, bottom }`, filled by one thread with
`unsafe fn add` (check, write `obj`/`reclaim`, `link.next = top`, `top = link`;
`bottom` set once by the first add). `RetiredList::push_chain` puts it on the
pile with one exchange. folly does the same in `hazptr_domain::push_list`.

**Wrong turns**

- First `add` linked each new link *after* `top` (`top → new → old_next`),
  so `bottom` stayed on the first link while later links hung below it.
  `push_chain` writing `bottom.next = head` would have cut them off. Fixed to
  stack order before any test ran: new link points at old top, becomes top.
- First `add` skipped writing `obj`/`reclaim`: `free_all` would panic on
  `None`, and the double-retire check could never fire (`add(a); add(a)` makes
  `a.next = a`, a cycle).
- `add` was a safe `fn` that dereferenced a raw pointer on "the caller
  promises". A safe fn has no caller promise → `unsafe fn` with `# Safety`.

**Orderings** — every write inside the chain is `Relaxed`: no other thread can
reach a link before `push_chain`, and its `Release` exchange publishes all of
them at once. `push_chain` is a safe fn: a `Chain` can only be filled by the
unsafe `add`, so the promises were already made.

**Why only the bottom link is rewritten on retry** — the links inside the
chain point at each other and never change. Only the bottom points into the
shared pile, which another thread may change between our load and our
exchange. Negative controls on loom `two_chain_pushers_one_taker`:

| Change | loom |
|---|---|
| `bottom.next` written once, before the loop | red: drops 2, expected 4 (a whole chain lost) |
| exchange `Release` → `Relaxed` | red: causality violation |
| as built | green |

**One shard per chain, or split by object?** — one shard, picked from
`chain.top`. Splitting would cost up to 8 exchanges and defeat the chain. It is
allowed because nothing looks an object up by its shard: `take_all` takes all
8. *Condition:* if a later step needs "every object of kind X is in one
shard" (folly's tagged cohorts), chains must be split by shard.

**Measured** (details in `benches/retired_list.rs`, ns per object, whole
machine, 8 threads): one head 126, sharded 6.4, one head + chains 7.4,
sharded + chains 0.85, control 0.76. Sharded + chains reaches the control at
every thread count.

**Prediction vs result** — predicted 2 ns everywhere ("one exchange per 20 is
close to free"). Off by 3×+ for one head + chains at 8 threads: an exchange is
cheap only when uncontended (≈ 0.6 ns); on one line with 8 threads it is
≈ 125 ns, and a chain divides that by 20 (≈ 6.3 + 0.76 ≈ 7.0, measured 7.4).
The 4-thread point does not fit the formula (2.0 predicted, 3.4 measured) and
is left open. *Lesson:* sharding makes each exchange cheap; chains make them
rare; it takes both.

## C2 closed (2026-11-05)

The pile is done: `RetireLink` (3 words), `RetiredList` (`push`, `push_chain`,
`take_all`, `free_all`), `ShardedList` (8 shards, each on its own 128-byte
line), `Chain`. Gates: std tests, loom (`two_push_one_taker`,
`two_chain_pushers_one_taker`), Miri on `retire::tests`, every ordering and
the retry rewrite with a red negative control, and a bench whose best pile
matches the no-sharing control.

Left open, not blocking C3: the 4-thread chain point; `concurrent_utils::
CachePadded` is 64 bytes on x86_64 (should be 128, own commit); the threshold
counter folly adds in `push_list` comes with the reclaim trigger.

## Session 2026-11-06 — C3: the registry (L20–L22)

## 28. What does the registry need from its fields, and from `P`?

**First answers** — `in_use` as a plain `bool` (`is_free`); `next` as an `AtomicPtr`
without a reason; and, from the teacher, "the registry needs an `unsafe impl Send + Sync`
because it holds raw pointers".

**What killed them** — two questions per field: can another thread read it while it is
written, and is it written through `&` or by its owner? `payload` (owner ↔ scan) and
`in_use` (claimers ↔ claimers) are atomic. `next` is written only while `push_new` owns
the record, before the compare-exchange publishes it, so it is a plain `*const`; the
pile's `next` was atomic only because the scheme reaches a link through `&`. The
`Send + Sync` check compiled with no `unsafe impl`: `AtomicPtr<T>` is `Send + Sync` for
every `T`, so the compiler never looked at `P`. The registry owns the `P`s (drops them on
its thread → `P: Send`; hands `&P` to many threads → `P: Sync`), and only the `Payload`
supertraits carried that.

**Decided** — `_owns: PhantomData<P>`, so the compiler checks both. `Drop` loads `head`
`Relaxed` and frees with plain reads: `&mut self` means nobody else can reach the list,
and the hand-over that produced `&mut` (last `Arc` drop, `join`) already ordered every
`push_new` before it — "no one writes any more" explains no race, not visibility.

**Teacher's wrong turns** — the `unsafe impl` note in §10 (corrected), and once reporting
"it compiles" from a build output cut off before the error.

**Gates** — 4 tests + Miri green. Negative controls red: `Drop` that frees nothing →
Miri `memory leaked` (128-byte, 128-aligned records from `push_new`); `push_new` that
never links → the list walk finds `[]` instead of three records.

## 29. Which orderings does the registry need? (L23)

**First answer** — everything `Relaxed`, as instructed, with a `claim` that took a record
when `in_use` was *true* and took it without a compare-exchange.

**What killed it** — the single-thread tests caught the inverted check (two claims, one
record). Loom model 1 (two claimers) is green with the compare-exchange and red with
load-then-store. Model 2 (a scan meets a new record) was **green with every access
`Relaxed`** — and it could not have failed: loom ran it once, with the scan before the
claimer, on an empty list. A `panic!` inside the scan loop still passed. Made to wait
(`yield_now` until the record is there), it went red. The teacher had first guessed
"loom cannot see these fields"; wrong — loom watched the atomics, the model never reached
them. A third model for Rule 2 had the same empty first version, then went red with
`Relaxed`: a claimer could take a released record and still see the old address.

**Decided** — two pairs. `push_new` `Release` / `iter` `Acquire` (a found record is fully
built); `release` `Release` / `claim` `Acquire` (the old clear is visible to the next
owner). `next` became a `sync::UnsafeCell` so loom checks the read inside `Iter::next`,
on every walk, not only where a test happens to look. Each of the four orderings has a
negative control that goes red.

**Cost** — the lesson worth keeping: **a model whose interesting interleaving never runs
is green for free.** Count loom's iterations, or put a `panic!` where the model should
reach, before trusting a green. The negative control would have shown it too — it stayed
green, which is how the problem was found.

## C3 closed (2026-11-07)

The registry is done: `Payload` (`clear`), `Record<P>` (padded; `payload`, `in_use`,
`next` in a `sync::UnsafeCell`), `Registry<P>` (`push_new`, `claim`, `iter`, `Drop`,
`PhantomData<P>` for `Send`/`Sync`), `Record::release`. Gates: 8 std tests, Miri on
`registry::tests`, 3 loom models, and a red negative control for each ordering, for the
compare-exchange in `claim`, for `Drop` (Miri leak), for `push_new`'s link, and for reuse
(64 threads in turn → 1 record; a `claim` that never reuses → 64).

Moved out: thread-exit hand-back → C6 (its only user). Left open for C5: what a guard
stores and how it keeps the registry alive (`Reclaimer::guard(&self)` has no `Arc`); the
scan missing a record pushed after it loaded `head` (folly's `hcount_` argument); list vs
grow-only array, decided by the scan bench.

## Session 2026-11-11 — C4 starts

## 30. Where does the count live?

**First answer** — the teacher's C4 map put the count and the due time in `Domain`'s
`Inner`, following the ladder's old C4 row ("`Domain<R>` owns the registry + retired list
+ reclamation threshold").

**What killed it** — the learner: "the scheme knows when it should start cleaning, not the
outside thread". The threshold uses the scheme's own record count, and epoch may not want
a count at all (crossbeam collects every 128 pins). The ladder's own decision already said
the C4 pieces are "a library of components the implementors assemble differently", and
the model notes already had `Domain` passing `retire` on to the scheme; only the map and
one ladder row had drifted.

**Decided** — a `Trigger` component (count + due time) that the scheme embeds, like the
pile; `Domain` stays a thin handle. Three rules: `after_round` adds `taken − freed` (may be
negative); a count-triggered round moves the due time; the time owner takes the count
with `swap(0)`. Why a count at all: a lock-free list cannot report its length without a
walk.

**Cost** — +1 h in L29 for a bench. One shared count with a `fetch_add` per retire brings
back Part 8's one-head cost (predicted ≈ 125 ns per object at 8 threads; ≈ 7 ns per chain
of 20; ≈ 3 ns per batch of 64). Built per call first; the bench decides about batching.
Also a lesson for the teacher: a map is checked against the decisions already recorded,
not only against the ladder's table.

## 31. When does a round run? (L26)

**First answers** — threshold × 100 ns as the scan cost (the scan reads *records*, not
retired objects; the two lists and their counts were not yet separate in the learner's
model). "I do not know how it can be negative." "One" clock read per 1,000 retires (it is
999: every retire that does not fire the count trigger).

**What killed them** — one picture with both lists and their counts; the negative-count
trace, worked through, then a sibling with two threads (−2, back to 0); the code path
followed retire by retire.

**Decided** — `notes/reclaim_model.md` §11: threshold `max(1000, 2 × records)` (a round
frees at least `records` objects, so scan cost per freed object ≤ ≈ 100 ns); one
compare-exchange owns a round; signed count; time trigger owned by a compare-exchange on
`due`, count taken with `swap(0)`; count checked before the clock.

**Teacher's wrong turns** — said a round with threshold 20,000 "has 20,000 nodes"; the
learner rejected it ("nothing guarantees that"), and the precise version (at least
threshold taken, at most `records` protected, so at least `records` freed) turned out to
be the real reason for `2 ×`. Also once said a plan edit was made before making it.

**Cost** — none in hours; L26 stayed within its 2.5 h. Two measurements are now owed:
the shared count (L29) and the clock read (L30).

## 32. Who pays for a round? (L27)

**First answers** — offload costs the owner "the pop fee and the check" (it also pays the
send, and a wake if the executor sleeps); the flattener is per thread "so nothing is freed
twice" (ownership was already settled by the trigger; the flag answers "am I, this
thread, inside a round?"); the executor needs no flattener (it does — its rounds call
`reclaim` too); `cleanup()` should watch "a global flag" (two rounds can run at once, so a
counter); teardown is safe "because dropping the scheme drops the guards" (reversed: the
guards' `Arc`s keep the scheme alive until they are gone).

**Decided** — §12. Plus one decision found while writing the signatures: the
inline/offload/defer dispatch moves to `Domain`, the only holder of the `Arc` that the
executor's `Weak` and a deferred round need; the scheme keeps "when" (the `Trigger`) and
"what" (the round), and `retire` returns an `Option<Round>` token. `cleanup()`'s counter
counts rounds from ownership to report, which also covers queued and deferred rounds.

**Cost** — none in hours. The learner chose to implement L28–L34 in one go from a full
sketch (`plan/reclaim_c4_sketch.md`).

## Session 2026-11-15 → 2026-11-28 — C4: the parts, built and tested one by one

## 33. The decision costs more than the push (L29)

**First answer** — one shared count, `fetch_add(1)` and a clock read on every retire,
"because a retire is rare". Learner's prediction: only that chains would be faster.

**What killed it** — the bench (ns per object, whole machine, 8 threads): per-object count
16.8, per chain of 20 1.16, the clock 36 (and flat from 2 threads — unexplained), the
no-sharing control 0.30. Deciding *whether* to run a round cost 10–40× the push. The
surprise: `fetch_add` is not Part 8's one head (≈ 7.5× cheaper — it never fails and
retries); the clock is the real cost.

**Decided** — each thread pushes onto its **own** pile (uncontended, ≈ Part 8's control);
the shared count is updated once per 20 pushes; the deadline moves out of `retire` to the
executor. Rejected, with the reason: folly's shape (count + clock per retire, ≈ 53 ns);
crossbeam's private 64-object bags (an idle thread's partial bag is invisible to every
round — exactly the slow retirer the deadline exists for); a timer thread without batching
(the count stays at 16.8 ns). The count now lags by ≤ 19 per thread; the signed count
absorbs it, and a round can start slightly late, never wrongly.

## 34. A pile per thread, visible to every round

**Questions the learner asked, in order** — what is `mine()`? why a `Vec`, not a map? why
an `id` if `ThreadPiles` is "the registry"? what is the orphan for, and is it global? what
are `in_use` and `since_flush`? why `AtomicIsize`?

**The answers that shaped it**
- `ThreadPiles` is **one per scheme**, not one registry for all piles. A thread can use
  several schemes, so its `thread_local` `MINE` holds one `Entry { id, Weak<ThreadPiles>,
  pile }` per scheme it used. `mine()` finds this thread's pile in this scheme, or claims
  one. A `Vec`, not a map: a thread uses a handful of schemes, and a scan of a few `u64`s
  beats hashing on the retire path.
- The `id` is **not** needed for safety — the teacher first claimed it stops a reused
  address from matching a stale entry, but the entry's `Weak` already reserves that address.
  Kept anyway, by the learner's choice: one explicit key is clearer.
- **The pile belongs to the scheme; the thread only uses it.** A thread that exits or
  panics loses nothing: its `Entry`'s `Drop` releases the pile (`in_use = false`), only if
  the `Weak` still upgrades (a dead scheme's freed pile is never written), and the objects
  stay on it for the next round. Releasing keeps the objects — the reason `ThreadPiles` is
  not `Registry<P>`, whose `Payload::clear` would empty them.
- `in_use` is only for reuse; rounds take from every pile regardless. `since_flush` counts
  pushes not yet in the shared count, and belongs to the pile: a new owner continues from
  where the dead thread stopped, so the count catches up exactly, late.
- **The orphan pile** — one per scheme, shared by its threads, never claimed or released —
  exists for one moment: a retire during thread exit, after `MINE` is already destroyed.
  `mine()` cannot remember a newly claimed pile then, and a pile claimed without being
  remembered would stay "in use" forever. Per scheme, not global: only the scheme that
  retired an object knows which readers may hold it.
- `since_flush` is signed to match the count it feeds (`on_retire(num: isize)`), and so a
  bug reads `-19` instead of wrapping to 1.8 × 10¹⁹ and flushing on every push.

## 35. A round inside a round, and a thread that is exiting

**First answer** — three functions (`in_round`, `defer`, `run_flattened`), each caller
checking `in_round()` first.

**What killed it** — the learner (side question): one caller forgetting the check nests
rounds again. Then the design pass: `dispatch` boxed the `Round` into a job before knowing
whether to offload it, and a closure cannot give back what it captured.

**Decided** — one entry point, `run_or_defer`; and `try_defer<T>(value, job: FnOnce(T))`,
which keeps the value apart from the job until the last moment and hands the **value**
back when there is no round to defer behind. The learner pushed back ("doesn't that lose
the generic?"): no — `T` can be a tuple, the job captures everything else, and the
zero-argument `run_or_defer` stays for when nothing must come back. Every thread-local
access uses `try_with`: a structure dropped at thread exit can retire after the flattener's
thread-locals are gone, and `with` would panic inside a thread-local destructor — an abort.
The negative control first stayed green: `IS_IN_ROUND` is a `Cell<bool>`, which has no
destructor and stays readable; only `DEFERRED` can be gone. With `with` on `DEFERRED`:
"thread local panicked on drop, aborting".

## 36. A `reclaim` that panics

**Decided, level by level** — the pile: `free_all` catches per object, frees the rest of
the chain, counts the panicking object as freed (its state is unknown), and returns
`(freed, panicked, first_panic)`. Only the first payload: one panic can be re-raised, the
first is the root event, and keeping all would allocate while failing. A later payload is
dropped under `catch_unwind` — its own `Drop` may panic (a bug the learner's question
exposed). The round: returns `RoundReport { panicked, first_panic }` instead of
re-raising, so the count survives up to the domain (`resume_unwind` carries one value).
The domain: each job records its own failure, because a round of domain Y can run in domain
X's flatten loop — the first version charged Y's panic to X. Re-raised only by that
domain's `cleanup()`, never on the executor thread (it serves every domain sharing it).
The learner's rule: record the failure, let the caller decide whether to re-run.

## 37. Who owns the executor, and is a round ever lost?

**Decided** — `Inner` holds `Option<Arc<dyn Executor>>` (a `Box` would stop one executor
from serving many domains; the `Arc` costs nothing per round). `with_offload` makes a
private `ThreadExecutor`; `with_executor` shares one. An offloaded round has two exits —
the learner chose a trait with two methods (`run`, `abandon`) over one closure with a
`Run::Yes | Run::No` flag. `OffloadedRound`'s `Drop` calls `abandon` if it never ran.

**Why no round is lost, whatever the timing** — the learner's objection to the first
test: "real producers don't wait for the thread to die". Right: a round sent before the
receiver dies sits in the queue and is discarded with it; one sent after fails to send;
both are dropped, and `Drop` abandons them. The test was rewritten to submit 100 rounds
right behind a job that kills the thread, with no waiting: all 100 come back abandoned. It
also verified that std's `mpsc` discards queued messages when the receiver drops.

**Weak vs Arc** — `Arc` when you own it; `Weak` when you only need to reach it if it still
exists. `upgrade()` succeeds only while strong > 0 and can never revive a dropped value;
the upgraded `Arc` keeps the value alive while in use, and may be the last one — so a
domain can drop on the executor thread. Three `Weak`s: the queued round (a dead domain's
rounds do nothing), the tick list (an `Arc` there would be a cycle), the thread-local entry.

**The tick** — the executor asking each domain once per poll "is your deadline past?". It
cannot force a round: the domain's `Trigger` decides. Most ticks find nothing. Memory
safety never depends on ticks (every round still checks readers); only the deadline does.

## 38. The executor's `Drop`: wait, except when it can't

**The learner's challenge** — "it is inconsistent: the only reason we don't join on the
executor's own thread is that we can't". True, and the guarantee still holds once stated
precisely: when the thread that dropped the executor moves on, every round has finished,
or that thread will finish them itself. Why join at all: so that when `drop` returns, no
`reclaim` side effects are still running, and threads do not pile up. Not for memory
safety — queued rounds hold only a `Weak`. The one gap: in the self-drop case nobody can
join, so a process that exits right then can cut a round short; `cleanup()` before the last
handle closes it.

**The test** — a round that holds the executor's last `Arc` drops it while running; the
learner found the first version (two channels, thread names) too complicated, and it is.
The idea in one line: the line after the `drop` is reached only if `Drop` returned. With
the thread-id check removed, std panicked (joining yourself), and the test failed.

## 39. Why the sketch kept changing, and the design pass

**What happened** — the sketch changed after almost every prompt; the learner: "how can I
follow then?" Some changes were legitimate (the bench; the learner's choices). Others were
the teacher's fault: sections written before every path through them was walked, so each
flaw surfaced only when its piece came up — the executor sending to its own channel, a
`new_cyclic` race that could drop a domain's tick, an abandoned round leaving `cleanup()`
hanging, a thread-local keyed by an address a new scheme can reuse, ticks starving under a
steady stream.

**Decided** — the sketch is frozen; it changes only with the learner's yes, one changelog
line per change. One full design pass walked every path (inline, nested, offload, tick,
cleanup, panic, thread exit, domain drop, executor drop) and found nine problems in one
batch — the worst: a time round that "gave back" a count ≤ 0 never ran, so a slow
retirer's uncounted objects were never freed, and `cleanup()` missed them too. Fixed by
letting time and `take_now` rounds always run; the signed count absorbs it.

**Teacher's wrong turns, plainly** — the unneeded `id` reasoning; option (a) for the
self-send, which could not work (inside any job the flag is already true); an unannounced
field change while writing `spawn`; a negative control that stayed green until aimed at the
right thread-local; tests written beyond what was asked (reverted, and recorded as a rule).

## 40. Freeing through a reference: a pointer's history, not its type (2026-12-02)

**What happened** — the learner's `ThreadPiles::drop` looped over `iter()` and freed each
pile it was handed: `Box::from_raw(pile as *const _ as *mut CachePadded<ThreadPile>)`, with
`pile: &ThreadPile`. The loop is right (it reaches every pile, the orphan included) and the
address is right. Miri still rejects it, in both borrow models, on the first pile freed.

**Why** — a pointer is an address plus a permission, and the permission comes from where
the pointer came from, not from its type. `Box::into_raw` hands out a pointer that may
read, write and free all 128 bytes. A `&T` made from it is weaker: it promises that nothing
reached through it writes the bytes outside an `UnsafeCell`, and it reaches only the bytes
of the `T` it points at. A cast (`&T as *const T as *mut U`) changes the type and keeps the
permission. Freeing counts as writing every byte of the allocation.

So a pointer made from `&T` may free an allocation only if every byte of that allocation
is (1) inside the `T` and (2) inside an `UnsafeCell`. Six small programs under Miri, same
result in Stacked Borrows and Tree Borrows:

| Freed through | Result | First byte refused |
|---|---|---|
| `&Pile` inside a 128-byte padded box (the learner's shape) | UB | 0x19: padding after the 1-byte `AtomicBool` at 0x18 |
| the same, the inner type with no padding bytes | UB | 0x20: the first byte outside the 32-byte `&` |
| `&Padded<NoPad>`, the whole 128 bytes | UB | 0x20: the wrapper's own padding, not in an `UnsafeCell` |
| `&NoPad` in a plain `Box<NoPad>`: whole allocation, every byte in a cell | passes | |
| `&u64` in a `Box<u64>` | UB | 0x0 |
| the raw pointer itself, kept as `*const`, cast to `*mut`, a `&` used in between to read | passes | |

The last row is the point: `*const` versus `*mut` is only the type. What matters is that
the pointer was never passed through a `&`. `head`, each `next` and `orphan` hold the very
pointers `Box::into_raw` returned, so `Drop` frees through those.

**Why the rule exists** — the compiler uses the promise: while a `&T` is live it may assume
the bytes outside cells do not change and the memory stays valid, and it keeps values in
registers and reorders reads on that basis. A free through a `&` would break every such
assumption. Today's machine code for this `Drop` would very likely work; the costs are that
it is outside the language rules, and that Miri fails every test that drops a
`ThreadPiles`, so Miri can check nothing else in the crate.

**Why rounds are fine with `&ThreadPile`** — `take_all`, `push`, `in_use` and `since_flush`
all go through atomics, which are `UnsafeCell` inside: writing those bytes through a shared
reference is exactly what a cell is for. Reading and using a pile needs `&`; freeing its
record needs the original pointer.

**How the orphan got here** — it began as a field of `ThreadPiles`; the learner asked why
it wasn't built like every other pile, and it became a boxed pile reached through a stored
pointer, which `iter()` yields first. **Teacher's wrong turns:** recommended three
different shapes in three answers (field, in the list, the learner's), and said the
learner's `Drop` "never reaches the orphan" while describing a walk his code doesn't do —
his `Drop` uses `iter()`, which does reach it. The Miri run replaced the argument.

## 41. Two piles claimed at once: loom finds the missing edge (2026-12-03)

**The model** — two threads call `claim` on an empty `ThreadPiles`; after both are
joined, `iter()` must count 3 (the orphan plus two new piles). The count runs after
`join`, which already orders everything, so it cannot race with anything. The race is
inside `claim`: it first walks `iter()` looking for a free pile, so one thread can walk the
list while the other publishes a new pile. The walk reads the new pile's `next`, a
`sync::UnsafeCell`, so loom checks that read against the write in `claim`. Two threads,
not three: the race needs two, and a third only multiplies the interleavings.

**First run: red, at a line inside loom** — the default report points at
`loom-0.7.2/src/rt/location.rs:115`, where loom raises the panic, not at the code at
fault. `LOOM_LOCATION=1` makes loom name the three lines that matter:

```
Causality violation: Concurrent read and write accesses.
    created: thread_piles.rs:59   next: UnsafeCell::new(null())
       read: thread #2 @ :184     Iter::next reads `next`
      write: thread #1 @ :120     claim writes `next = head`
```

Thread 1 links its pile (`next = head`) and publishes it with a compare-exchange on
`head`. Thread 2's walk loads `head`, reaches that pile and reads `next`. With `Relaxed` on
both, nothing orders the read after the write. The red also proves the model is not
vacuous: it does reach the walk-meets-publish interleaving (see 29: a model that never
gets there is green for free).

**The fix, derived from the handoff** — the data handed over is `next`; the signal is
`head`. Publish = `Release` on the successful compare-exchange in `claim`; observe =
`Acquire` on the `head` load in `iter()`. Green.

**Negative control** (run 2026-12-03) — the publish back to `Relaxed` alone, then the
`head` load back to `Relaxed` alone: each gives "Causality violation: Concurrent read and
write accesses" again.

**Smaller things on the way** — `NEXT_ID` moved to std's `AtomicU64`: loom's atomics
cannot sit in a `static` (`AtomicU64::new` is not `const` there), and nothing synchronizes
through the id counter. The first loom build failed on exactly that.

**Teacher's wrong turn** — asked to review the learner's model, then asked to write one,
the teacher rewrote it with only cosmetic changes (two threads instead of three, names, a
doc comment), and should have said "yours is right" instead.

## 42. Handing a pile to a new owner: what loom can and cannot see (2026-12-03)

**Two loom threads shared one `MINE`** — the first model of `mine()` failed with "two live
threads share one pile": both got the same address. Loom runs every model thread on one OS
thread, so std's `thread_local!` is one `MINE` for all of them. Fix: `#[cfg(loom)] use
loom::thread_local;` above `MINE`, as `flatten.rs` already does.

**Then loom blamed a race the real program cannot have** — the release-then-reuse model
(two threads, each `mine()` + push + exit) reported a causality violation in
`ThreadPiles::drop`, called from an `Entry::drop` at loom thread exit. Two loom facts,
read in loom 0.7.2's source:

1. loom's `join` returns when the closure returns (`thread.rs:168-169`); the thread's
   thread-locals are dropped afterwards, in `thread_done`. std's `join` waits for them.
2. So the model's main thread, past `join`, could drop its `Arc` between an `Entry`'s
   `upgrade()` and the end of its `Entry::drop` — which then drops the last `Arc` and frees
   the piles on the exiting thread.

In a real program that is safe: dropping a std `Arc` is a `Release` decrement, and the last
drop runs an `Acquire` fence, so the freeing thread sees every pile write. Loom does not see
that edge, because `ThreadPiles` uses std's `Arc`, whose atomics loom does not model — and
the code cannot switch to loom's `Arc`: loom 0.7 has no `Weak`.

**Decided** — the model tests what it is about (a released pile reused with its objects)
without thread exit: `ThreadPile::release(&self)` names the `in_used` store, `Entry::drop`
calls it, and the model's threads `claim()`, push, `release()`. Thread exit stays covered by
std (an exited thread's pile is reused) and Miri (a scheme dropped before its thread exits).

**`in_used` stays `Relaxed`** — derived from the handoff: what the next owner touches is
the pile's `RetiredList` head and `since_flushed`, both atomics. The objects themselves
travel through the list: push is a `Release` CAS, every later push is an RMW (a release
sequence), and a round's `take_all` is an `Acquire` swap. Nothing non-atomic hangs on
`in_used`. Loom: green with `Relaxed`, and not vacuous — a `panic!` put in `claim`'s reuse
branch is reached.

**Negative controls** (run 2026-12-03, each a temporary change, file restored after):

| Change | Caught by | Result |
|---|---|---|
| publish in `claim` → `Relaxed` | loom | causality violation |
| `head` load in `iter` → `Relaxed` | loom | causality violation |
| `Entry::drop` does nothing | std | "the exited thread's pile was not reused" |
| `MINE.with` instead of `try_with` in `mine()` | std | "thread local panicked on drop, aborting" |
| no `upgrade()` check in `Entry::drop` | Miri | "dangling reference (use-after-free)" |

**State** — A5 done: 6 std tests (all also under Miri, no leaks), 3 loom models.

## 43. The design pass that should have come first: a sketch is a contract (2026-12-05/06)

**What happened** — B1 kept turning up problems only when the learner touched the code:
`tick(&self)` could not feed `run_or_defer`; the trait bounds the constructors needed; a
too-large warning the domain could not even see. The learner: "What you cannot answer, you
need to tell me during the design phase, not till the implementation now… think not twice
but as many times as you can… how can I give a contract to another team and a month later
ask them to change." The cause was plain: the teacher had checked the sketch against
itself, never walked it against the code that now existed. A second, code-grounded pass
over every remaining path (inline, nested, offload, tick, cleanup, thread exit, teardown,
`global`) found the rest in one batch, and the learner chose where there were real
options.

**`Tick::tick(self: Arc<Self>)`, derived backwards from ownership** —
1. a tick must run its round through `run_or_defer`, so the thread is marked "in a round"
   and rounds started by this round's `reclaim`s queue instead of nesting;
2. `run_or_defer` takes `Box<dyn FnOnce()>` — `'static` — because a job may sit in
   `DEFERRED` after the call returns, so it must own what it uses;
3. owning a shared domain means owning an `Arc<Inner>`;
4. the only party holding one at that moment is the executor, which upgraded its
   `Weak<dyn Tick>` to call `tick`;
5. so the executor hands that `Arc` over instead of lending `&self`.

`&self` is a borrow that ends with the call, and a `&Inner` cannot be turned back into the
`Arc` it lives in. `Arc<Self>` is a share of ownership: clone it into the job, and the
domain stays alive while the job waits. The executor moves in the `Arc` it already
upgraded, so the call costs nothing extra; one atomic increment when a due round's job
takes its clone. `Arc<Self>` is an allowed receiver for trait objects, so `dyn Tick` and
the executor's `tick.tick()` are unchanged. On the executor thread the job usually runs at
once — but the type cannot know that, and the design must be correct for the case the
type allows. Rejected: `Inner` holding a `Weak` to itself (an extra field, `new_cyclic`, an
upgrade per tick, to rebuild an `Arc` the caller already had).

**The other decisions of the pass** —
- `too_large` counts *crossings* (≤ 100,000 → > 100,000), not every check above it, and
  stays inside `Trigger`: the domain cannot see into the scheme, and widening the
  `Reclaimer` trait for one warning was not worth it in C4 (a printed warning was rejected
  too: a library should not write to stderr on its own).
- The `cleanup` loom model runs on `FreeAll` + `Trigger`, not `Domain`: loom cannot see std
  `Arc`'s ordering (entry 42), and the edge under test — `end_round` Release →
  `owned_rounds` Acquire — lives in `Trigger`'s loom atomics.
- Every constructor needs `R: Reclaimer + Send + Sync + 'static`: jobs are `'static`,
  `RoundJob` crosses to the executor thread, `Inner` is shared. The learner's B1 routed
  `new` through the same private `with` helper as the offload constructors, so a field is
  added in one place; the old root tests moved from a dummy type to `Leak`.

**`first_failure: Mutex<Option<Box<dyn Any + Send>>>`, each layer for a reason** —
`Box<dyn Any + Send>` is exactly what `catch_unwind` returns and `resume_unwind` takes, so
`cleanup()` re-raises the user's original panic untouched; `Send` because it may be caught
on the executor thread and re-raised on another; `Option` because it is empty until the
first failure, and `take()` empties it again; `Mutex` because several threads write it and
another takes it, and a fat pointer (data + vtable, two words) cannot sit in one atomic. The
learner asked whether it needs an `UnsafeCell` inside to be set: no — a `Mutex<T>` keeps its
value in an `UnsafeCell<T>` already; the lock is what makes the `&mut` through `&self` safe.
One rule follows: a later payload is dropped *after* the guard is released, because a panic
while the lock is held poisons the `Mutex`, and `cleanup()` could no longer take the stored
payload.

**`run_caught` — one round, nothing escapes** — runs `scheme.run_round` under
`catch_unwind`; `Ok(report)` → `record_failure(report.panicked, report.first_panic)`;
`Err(p)` (the scheme itself panicked) → `record_failure(1, Some(p))`. It is a method of the
domain's `Inner`, so a round of domain Y queued in domain X's flatten loop charges Y. The
job given to `run_or_defer` therefore never panics, and `run_or_defer`'s failure list is a
`debug_assert!`-empty backstop. Naming: it collides with the flattener's private
`run_caught`; `run_and_record` was proposed.

## 44. The executor owns "after, not inside": a contract instead of a flattener (2026-12-09)

**The question** — who decides what happens to a round that starts while another round is
running on the same thread (a `reclaim` that retires)?

**The first answer** — the domain did. `flatten.rs` kept a thread-local "in a round" flag
and a queue; `dispatch` asked `try_defer` first (in a round → queue it here), then either
sent the round to the executor or ran it inline through `run_or_defer`; `RoundJob::run`
went through `run_or_defer` again. The reason for checking *before* sending: an executor
asked to `execute` from inside its own job could block — a bounded queue, full, whose only
consumer is the thread now waiting on it — a deadlock.

**What killed it** — the learner, in two steps. First: "when you send the round to the
executor, it try_defers again, so it seems duplicated… the interface is not good enough."
Then the principle: "if we foresee cases that need flattening, it must be built-in
functionality of the executor, described via the executor interface… We cannot say that
someone may implement Executor but not follow our design and then implement weird things to
cover that." The domain was defending against executors it had never told what to do.

**Decided** — write the behavior into the `Executor` trait as a contract:
1. `execute` never waits for other jobs (queue it, or run it now);
2. a job started from inside a running job runs *after* it, never nested;
3. each job runs at most once; dropped = abandoned;
4. ticks held weakly; jobs never panic (the domain records everything inside).
Two executors meet it. `ThreadExecutor` by construction: an unbounded channel never waits,
and a job sent from inside a job lands at the back. `InlineExecutor` — the old flattener,
moved: a thread-local RUNNING flag and queue, shared by every inline executor on that
thread. `Domain::new` now uses an `InlineExecutor`, so a domain always has an executor and
`dispatch` is just "backlog + `execute`". `tick` and `cleanup` go through `execute` too.
`try_defer`, `run_or_defer` and `flatten.rs` disappear.

**What remained in the domain** — one thread-local `IN_ROUND` flag, set inside
`run_and_record`: `cleanup()` waits for every round to end, so calling it from inside a
round would wait for itself, on *any* executor. That is a fact about rounds, not about an
executor, so it stays with the domain.

**What it cost** — the flattener's code and tests move into `executor.rs` and are rewritten
against `execute`; B4 grows to about 2 h. On the executor thread a nested round now goes
through the channel (one send) instead of a thread-local queue — noise next to a round — and
counts as backlog while it waits, which is what backlog means (rounds waiting). Nesting
across executors stays bounded: a `ThreadExecutor` job that starts an inline domain's round
runs it at once (one level), and that round's own children queue behind it.

**A constraint this puts on the future** — the bounded channel planned for
`concurrent-utils` may not wait when full (point 1) and may not run the job nested (point
2): from inside its own job it must queue past the bound.

**The lesson for the design pass** — a component that depends on another's behavior must
state that behavior in the other's interface. Code that guards against an implementation
"that might not follow our design" is a sign the design was never written down.

## 45. "Every round sees every pile" — a rule that was only true by accident (2026-12-11)

**How it surfaced** — tracing one object from `retire` to `reclaim`, the learner asked:
"it will only work because FreeAll chooses to free all thread piles?" Yes. The domain,
trigger and executor only *deliver* a round; what a round frees is the scheme's
`run_round`. `FreeAll` takes every pile, so a quiet thread's objects get freed by the next
tick — but nothing said a scheme must. A hazard-pointer `run_round` that scanned only the
caller's pile would compile, pass its own tests, and leave the slow retirer's objects on
its pile forever, with the tick firing on schedule.

**Decided** — the rule goes into the `Reclaimer` contract, same principle as the executor
(entry 44): a round examines every retired object on every thread's pile and the orphan; it
may keep back what a reader still protects (HP re-pushes protected objects, epoch keeps the
newer bags), but never leaves a pile unexamined. C5–C7 are built against it.

**Why it matters for the blog** — "who frees" and "who pushes" are different questions.
Pushing is per thread (my pile, no contention); taking is for everyone (a round empties
every pile, usually on a thread that retired none of it).

## 46. `cleanup()`: which wait, checked against folly, liburcu, crossbeam, haphazard (2026-12-11)

**The question** — `cleanup()` must return only when everything retired before the call is
freed (except what a reader still protects). The learner first proposed "just submit and
return", then "watch only my own round"; the teacher first proposed waiting for zero rounds
in progress, then a registry of in-flight rounds (with a snapshot taken too early — a round
started after the call can take objects retired before it), then agreed "over-engineered",
then reversed when asked for real use cases. **Use cases that run under load** decided it:
unregistering code before unloading it (Linux's `synchronize_rcu`/`rcu_barrier` run under
full load), releasing an outside resource at a definite point while traffic continues
(swapping an mmap'd index, deregistering RDMA/GPU memory), forcing reclamation under memory
pressure. A wait that is only reliable when the system is quiet is not enough for those.

**What the libraries do (sources read 2026-12-11):**
- **folly** `HazptrDomain.h`: `cleanup()` = `inc_num_bulk_reclaims(); do_reclamation(0);
  wait_for_zero_bulk_reclaims();` — the last spins with `yield` while *any* bulk reclaim is
  in progress, including ones started after the call; bulk reclaims run concurrently; and
  `do_reclamation` itself loops while the count threshold is reached. Not bounded under load.
  Public doc: "Reclaims all reclaimable objects retired to the domain."
- **haphazard** (`domain.rs`): the same `cleanup()` as folly, but `#[doc(hidden)]`, "Only used
  for tests"; the public API is `eager_reclaim()` — reclaim what it can now, no waiting.
- **crossbeam-epoch**: no such operation. `Guard::flush()` moves deferred functions to the
  global cache "so that any thread has a chance of taking the function and executing it";
  nothing waits for them.
- **liburcu** `urcu-call-rcu-impl.h`: `rcu_barrier()` enqueues one marker callback on every
  call_rcu worker's queue (a wait-free FIFO per worker), counts them, and waits on a futex
  until the count reaches 0 — a marker running means every callback queued before it on that
  worker has run. Bounded under load, and reclamation stays parallel across workers. It also
  refuses to run inside a read-side critical section (our `IN_ROUND` assert, same idea).

**Decided (the learner: "my version is better… we built it together")** — our guarantee matches `rcu_barrier`'s: bounded, exactly the work before the
call. Our mechanism differs: a domain runs **one round at a time** (a round lock; ordinary
rounds `try_lock` and step aside, also while a cleanup waits), so `cleanup` watches only its
own round (the learner's idea) — when it finishes, every earlier round has. liburcu needs no
lock because its queues are FIFO per worker; our rounds are not per-queue work (every round
examines every pile), so two rounds of one domain racing on `take_all` lose almost nothing by
being serialized. Offload mode already is `rcu_barrier`: `ThreadExecutor` runs jobs in order,
and `cleanup`'s job is the marker.

## 47. "The step seems not natural": the seam that one-round-at-a-time leaves (2026-12-13)

**What happened** — B6's test for the round lock: while A's round is blocked, C's 40 retires
start a round that must *step aside* (free nothing, end, give its count back), and the test
proves the count survived by poking the trigger with 20 more retires and watching C's 40 get
freed by *that* round. The learner's first objection was sharp: the earlier version only
showed C's round ended, not why that was safe — nothing checked the count hand-back. The
rewrite fixed it (three negative controls: `lock` for `try_lock` hangs; `forget(round)` is
caught by `rounds_in_progress`; running the round beside A's is caught by `drops_c`). Then:
"I got the point, just the step seems not natural to myself."

**Why it is unnatural, honestly** — no user would ever think "a round that collides hands its
count back". It exists only because of the design cost accepted in entry 46: a domain runs one
round at a time so that `cleanup` can watch only its own round. Tests of a mechanism look like
the mechanism. The cost it reflects is real and documented on `Domain::new`: inline, two
colliding rounds leave one doing nothing, and its objects wait for the next trigger — up to
about twice `max_round_interval`. Offload mode never hits it (one thread runs rounds).

**Follow-up, not for C4** — a cleaner mechanism: the colliding round *merges* into the running
one — a `round_pending` flag the running round checks before releasing the lock, looping once
more if set. No count hand-back, no stale objects, and the test becomes "C's objects are freed
by A's round once A is released". More code in `run`, a simpler story. Decide after C4.

**Test-writing lesson, teacher's** — one shared `drops` counter across A and C hid *whose*
objects a number came from (A's LIFO pile had already freed 19 before its Blocker blocked);
one counter per thread made every assertion exact. And a negative-control script that silently
fails to apply (rustfmt had reflowed the text it matched) looks exactly like a passing control:
check the exit code of the change, not only the test's.

## 48. The loom model that was green for the wrong reason (2026-12-14)

**The model** — `Completion`: T2 writes a loom `UnsafeCell` witness (the round's work), then
`complete()`; main `wait()`s, then reads the witness. With the learner's `Relaxed` store and
`Relaxed` load, loom was **green**. The prediction had been red.

**Why green** — `complete()` also calls `waiter.unpark()`, and loom's `rt::thread::unpark`
does `causality.join(&unparker.causality)` into the target thread **at the moment of unpark**,
parked or not. So the witness write reached the waiter through `unpark`, and the `Relaxed`
atomics contributed nothing. Removing the `unpark` turned the same model **red** (causality
violation at the witness read); `Release`/`Acquire` with no `unpark` was green.

**Why that is still a bug in the std program** — std documents (`thread/functions.rs`,
"Memory Ordering") that `unpark` is a Release and `park` the matching Acquire, but only for a
`park` that *consumes the token*. `wait()` is `loop { load; park_timeout }`: on the fast path
(`complete()` before `wait()` starts) the first load sees `true` and nothing ever parks; on a
timeout wake, the loop reloads with no token consumed. Neither path gets the unpark edge, so a
`Relaxed` load there can see `done` and still read stale frees. Loom's unpark is stronger than
std's, so the model over-approximated; the `yield_now` substitution for `park_timeout` (loom
has no timeout park) hid that nothing parked at all.

**Decided** — the atomics carry the edge: `Release` store in `complete()`, `Acquire` load in
`wait()`; `unpark` is only the wake-up. The model is now parametric: once with `complete()`
(as the code runs) and once with the bare store and no `unpark`, which is the one that tests
the orderings. Negative controls on that model: store back to `Relaxed` → red; load back to
`Relaxed` → red. Each side is load-bearing.

**Pattern, third sighting** — loom's model of a std primitive differs from std: `join`
returning before thread-locals drop (42), `unpark` synchronizing without a consuming `park`
(here), and the 0.7 CAS blind spot from the MPMC build. Rule: when a model is green and you
predicted red, remove the primitive you suspect of carrying the edge and run again. Green →
your atomics did nothing.

## 49. C4 closed (2026-12-14)

**State** — `reclaim`: 110 std tests, 19 loom models, Miri clean. B7 added the shared loom
shim (`concurrent-utils::sync`, journal 48's caveat recorded in its doc), `too_large` as
crossings, `Round` exported, `Domain::<Leak>::global()`, and the teardown test — the one that
proves the last handle frees every pile including the orphan (Miri; control: an empty
`FreeAll::drop` trips `ThreadPiles`' "a pile still held objects" assertion).

**What the shim move found** — the three crates had three shims that disagreed on purpose:
`reclaim` wrapped `UnsafeCell` in loom's `with` shape on both builds; `concurrent` and
`concurrent-utils` used raw `.get()` on std and `with` under loom, so a shared cell could not
replace theirs; `rw_lock` must keep std's cell even under loom because its guards hand out
`&T` past any closure. So "one source of truth" became "one source for atomics, `Arc`,
threads, `thread_local!`, and the `with`-shaped cell, with the exceptions named in the shim's
doc". A merge that deletes every local shim would have been wrong.

**Not C4's** — 14 pre-existing loom failures in `concurrent` (`atomic_cell`, `seg_queue`),
confirmed on the pre-change tree. `seg_queue`'s are the known reclamation-blocked state; the
`atomic_cell` ones are unexamined.

**For the blog** — the C4 story is entries 28–49. Deep (per the triage rule): 33 (the bench
that made per-thread piles), 40 (freeing through a `&` is UB), 41–42 (loom red/green, the
false positive), 44 (executor contract), 46–47 (`cleanup`'s bounded wait, the seam), 48 (loom's
`unpark` is not std's). Light: config names, `Job`/`JobBody`, the helper layout.
