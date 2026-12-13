# The Big Picture — 5 product roots and the dependency tree

> This document changes the organizing axis of the plan: no longer **week × concept**, but
> **product × vertical slice**. We do not work through the calendar day by day — we go straight at a
> product and take it from naive to production grade.
>
> The week-by-week plan is **archived, not discarded**: it lives in
> [`reference/`](reference/) (see [`reference/README.md`](reference/README.md)) together with
> `../README.md`, and remains the depth treatment to look things up in. §6 below maps every advanced
> core technique to the product that now owns it — that table is the guarantee nothing was lost.

---

## 0. The rule: what to write, what to borrow

**Core = something with a state machine, design trade-offs, and behaviour that changes under load.**
B+tree, index, buffer pool, disruptor ring, consensus, storage engine, matching engine, scheduler — core.

**Not core = something with a spec, where reading the spec is enough to write it**, with no design
decisions to make. Encode/decode, derive macros, ser-de, hex, error enums, crypto permutations —
borrow, or write once and stop.

Bugs in the first category are *design bugs* — they only surface under load, under crash, under race.
That is where the learning is. Bugs in the second category are *spec bugs* — a table of test vectors
catches all of them in one afternoon.

Four operating laws:

1. **Every primitive gets written exactly once.** If two products need it, it is a shared crate, not a
   second implementation.
2. **Scaffolding is allowed.** To verify an upper layer you sometimes need a deliberately stupid
   implementation underneath (e.g. an in-memory `BTreeMap` backend for the trie). Write ~50 lines, know
   up front it gets thrown away, mark it `// SCAFFOLD — replaced in vX`. That is not "borrowing a
   library", that is leverage to get something runnable early.
3. **Borrow first, write later — when writing it blocks the acceptance test.** E.g. `rayon` in P1 v2,
   swapped for the hand-written thread pool once `runtime-thread-per-core` exists in P4.
4. **Every step is measured, not asserted.** Keep the old plan's two-track discipline: a
   **back-of-envelope prediction first** (what the hardware cost model says this should cost), then the
   **measured number** (ns / cycles / allocations), then reconcile the gap. A step is only "done" when
   you can state the wall in numbers — that is what makes the next step necessary rather than optional.
   Notes land in `notes/*.md`.

---

## 1. The five product roots

Each root is a complete system with **one acceptance test that cannot be faked**, and its own
**maturity axis**.

| # | Product | What it is | Acceptance test (cannot be faked) | Maturity axis |
|---|---|---|---|---|
| **P1** | `ethdb` | Ethereum state store: storage engine + Merkle Patricia Trie | Apply mainnet blocks N→N+k, **state root matches `header.stateRoot`** every block; `kill -9` mid-write, restart, state still correct | naive → production |
| **P2** | `exec-vm` | EVM: interpreter → gas → journal → parallel | Replay a mainnet block, **produce the state diff yourself** (no more RPC), root still matches → P1∘P2 closes the loop | sequential → parallel |
| **P3** | `eth-node` | Execution client: devp2p + staged sync + txpool + Engine API | Sync from a checkpoint and **stay at the mainnet tip** without falling behind | sync → async, standalone → networked |
| **P4** | `matching-engine` | Single-node CLOB, HFT-grade | Sustained N msg/s at a **p99 tick-to-trade under a declared budget**, zero allocation in the apply loop | slow → fast |
| **P5** | `perp-dex-core` | Replicated multi-node perp DEX | **Cluster VOPR** + Byzantine scenario suite pass; every replica replays to bit-identical state | single node → cluster + consensus |
| **P6** | `llm-serve` | LLM serving stack: inference engine + KV-cache management + cache-aware routing *(added 2026-11-16; grows out of §10's `inference-engine`)* | Serve a real open-weights 1–3B model under a multi-tenant trace: **outputs token-identical to a reference implementation**, at a declared **p99 time-to-first-token and tokens/s**, with a measured prefix-cache hit rate | one request → batched → cached → disaggregated |
| **P7** | `trust-kernel` | Financial trust kernel: replicated ledger + policy + threshold-signed egress, sitting beneath an untrusted application layer (core banking, payments) *(added 2026-11-27; detail in §12)* | **The Akechi contract (§12) holds across seeded adversarial runs**: with the whole application layer, any f replicas and any t−1 signers compromised, zero egress outside policy; at f+1 the kernel halts before money moves; with a full quorum the loss stays under the declared bound and time-to-halt under the declared budget | one trusted operator → no single trusted party |

Those five axes are exactly the five you named — and they **do not overlap**.

> **P6 is the sixth root, added 2026-11-16** when the plan was diffed against the 65-product research
> map (§11). It is not a new substrate: almost every crate in it is built on one that P1–P5 already
> own. §10's gates still decide whether its first sitting competes for hours.

> **P7 is the seventh root, added 2026-11-27** (§12). Like P6 it is not a new substrate: it is P5's
> replicated state machine with the matching engine swapped for a ledger + policy application, plus an
> egress boundary that only a threshold of replicas can open. Nine new crates; everything else is
> consumed from P1–P5.

---

## 2. The maturity ladder — the spine of the work

Every step ends at a concrete, **measurable wall**. That wall is the reason the next step exists.

### P1 — `ethdb`

| Step | What you build | The wall that forces the next step |
|---|---|---|
| v0 | `HashMap` state + MPT rebuilt **entirely** every block | Correct, but every block re-hashes the whole state — unusable |
| v0.5 | `HashBuilder` (sorted stream) + `PrefixSet` + `TrieWalker` → touch only changed subtries | Fast, but everything is gone on restart |
| v1 | Hand-written: page manager + mmap + **B+tree** + cursor/dupsort + **WAL** + ARIES recovery | Crash mid group-commit; and one writer blocks every reader |
| v1.5 | MVCC snapshots + group commit + LRU-K buffer pool + pin/unpin | Single-threaded root computation becomes the bottleneck; hot path still hits disk |
| v2 | Parallel storage root (on `concurrent`) + in-memory **sparse trie** + pruning + snapshots | — (production grade) |

### P2 — `exec-vm`

| Step | What you build | The wall |
|---|---|---|
| v0 | Interpreter `match`-loop, no gas | Runs a few opcodes then diverges — no gas means no Ethereum semantics |
| v0.5 | Gas + journal/revert + `Host` trait wired into P1 | Correct but dispatch-bound, one branch per opcode |
| v1 | Opcode table + tightened stack machine + memory expansion + precompiles | The whole block executes serially; the other cores idle |
| v1.5 | **Block-STM**: optimistic parallel + read/write sets + versioned memory + re-execution | — |

### P3 — `eth-node`

| Step | What you build | The wall |
|---|---|---|
| v0 | Pull blocks over RPC, no p2p | You depend on someone else's node — that is not a node |
| v0.5 | RLPx + ECIES handshake + discv4 + `eth/68`, header sync | Headers work, bodies/state stall; serial sync is far too slow |
| v1 | Staged sync (headers→bodies→execution→merkle) + txpool + Engine API + JWT | Syncing from genesis takes weeks |
| v1.5 | Snap sync + pruning + static files | — |

### P4 — `matching-engine`

| Step | What you build | The wall |
|---|---|---|
| v0 | `BTreeMap<Price, VecDeque<Order>>`, allocate freely, synchronous | Logic is right, latency is ragged — allocation and cache misses show up immediately |
| v0.5 | Intrusive linked list per price level + object pool + **zero-alloc apply loop** | Cross-thread contention and false sharing become the ceiling |
| v1 | **Thread-per-core** (1 symbol = 1 shard) + SPSC/MPMC rings between stages (the Disruptor, embodied) | The kernel network stack and syscalls now dominate the budget |
| v1.5 | io_uring + AF_XDP kernel bypass + `latency-lab` (HdrHistogram, coordinated omission, rdtsc) | — |

> **P4 is built in two sittings, not one.** v0–v0.5 need only `concurrent` + `time` + `backpressure`,
> so they run **second overall**, right after `concurrent` — that is the first public artifact (§7).
> v1–v1.5 wait for `wal`/`recovery` from P1 and for `runtime-thread-per-core`.

### P5 — `perp-dex-core`

| Step | What you build | The wall |
|---|---|---|
| v0 | Single node, in-memory: matching + oracle-mark + risk + liquidation + ledger | Lose the node, lose everything |
| v0.5 | WAL + deterministic replay (single PRNG seed, integer-only money math) | It comes back up, but it is still a single point of failure |
| v1 | **VSR** replication N=3 + state transfer + reconfiguration + **VOPR** fault injection | Survives crashes, does not survive a replica that lies |
| v1.5 | **BFT** (pipelined HotStuff / Jolteon) N=4 f=1 + Byzantine scenario suite + model checking | — |

### P6 — `llm-serve` *(added 2026-11-16)*

| Step | What you build | The wall |
|---|---|---|
| v0 | `tokenizer-bpe` + `tensor-core` forward pass, one request, CPU, KV-cache as one contiguous buffer per sequence | Correct, but one request owns the machine and every sequence reserves max-length memory |
| v0.5 | `kv-paged` (PagedAttention block table on `bufpool`) + `serve-sched` (continuous batching, preemption) — **this is §10's `inference-engine` v0.5** | Batched, but identical prompt prefixes are recomputed for every request |
| v1 | `prefix-cache` (radix tree over token prefixes, on `radix`) + `kv-tier` (GPU → RAM → SSD → remote) + `gpu-backend` | One node is the ceiling; the cache dies with the process |
| v1.5 | `kv-transfer` (prefill/decode disaggregation, on `transport-rdma`) + `route-kv-aware` (cache-aware routing across nodes) | — |
| v1.2 *(added 2026-12-12, §16)* | The result gate: one result beats vLLM or SGLang on a public, reproducible benchmark; the idea offered upstream (vLLM, SGLang, LMCache); the write-up published | — |

> **P6 is built in two sittings, like P4.** v0–v0.5 is the §10 artifact and stays governed by §10's
> gates and conflict rule. v1–v1.5 wait for `radix`, `cache-tiered`, `blockio-direct` and
> `transport-rdma`, so they run **after P5**.
>
> **2026-12-12:** §16 adds the serving front end, the result gate (v1.2), the product rungs and the
> machine-tuning checklist. Nothing above changes.

### P7 — `trust-kernel` *(added 2026-11-27)*

| Step | What you build | The wall |
|---|---|---|
| v0 | Single node: `ledger-deterministic` (accounts, transfers, hold / post / void, hash-chained log) + `policy-engine` + signed, idempotent intents; one key signs egress | Whoever owns the node or that key owns the money |
| v0.5 | `egress-gate` + `threshold-sign`: t-of-n FROST with DKG; each signer replays the log itself and signs only what its own replay authorizes; `ingress-gate` for rail-confirmed credits | All signers still read one log — whoever controls that log decides what they sign |
| v1 | On `consensus-bft` (N=4, f=1): signers are replicas and sign only committed decisions; `governance` (quorum + timelock + veto) as replicated state; all time comes from consensus | Every replica runs the same binary and nothing outside the cluster checks it — one bug or one bad build is all of them |
| v1.5 | `watcher` (independent second implementation, halt-only) + `attest` (reproducible build, code-hash registry) + the full `akechi` suite and scorecard | — |

> **Two pieces start before P7's own rung**, because retrofitting them is the expensive path:
> `ledger-deterministic` is designed with P7's primitives when P5 v0 builds it, and `akechi` starts as
> adversary hooks in `sim` (before P1 v1) and grows with P5's VOPR and Byzantine suite. P7 itself runs
> after P5 v1.5.

---

## 3. The full dependency tree

Legend: **✍️ hand-written** · **📦 borrowed crate** · **🧪 scaffold, later replaced** · `[✓]` already in the repo

```
                              ┌─────────────────────────────────────────┐
                              │  P5  perp-dex-core   (cluster + BFT)    │ ✍️
                              └───┬──────────┬──────────┬───────────┬───┘
                    ┌─────────────┘          │          │           └──────────────┐
        ┌───────────▼──────────┐  ┌──────────▼───────┐  ┌▼───────────────┐  ┌──────▼────────┐
        │ P4 matching-engine   │✍️│ risk-engine      │✍️│ consensus-vsr  │✍️│ ledger-       │✍️
        │  order book, STP,    │  │ oracle-mark      │✍️│ consensus-bft  │✍️│ deterministic │
        │  iceberg, triggers   │  │ liquidation-eng  │✍️│ model-check 📦 │  │               │
        └───────────┬──────────┘  └──────────┬───────┘  └┬───────────────┘  └──────┬────────┘
                    │                        │           │                          │
                    └────────────┬───────────┴───────────┴──────────────────────────┘
                                 │
   ┌─────────────────────────────▼──────────────────────────────────────────────┐
   │ HFT / RUNTIME SUBSTRATE                                                     │
   │  runtime-thread-per-core ✍️   messaging-aeron ✍️   mmap-queue ✍️            │
   │  marketdata-kernelbypass ✍️(📦 io-uring, libc)     latency-lab ✍️(📦 hdrhist)│
   │  backpressure ✍️              log-distributed ✍️                            │
   └─────────────────────────────┬──────────────────────────────────────────────┘
                                 │
        ┌────────────────────────┴─────────────────────────┐
        │                                                   │
┌───────▼──────────┐                            ┌───────────▼─────────────┐
│ P3  eth-node     │✍️                          │  (shared by P4 / P5)    │
│  p2p/RLPx/discv4 │✍️ (📦 secp256k1, aes)      │                         │
│  eth-stage       │✍️                          │                         │
│  txpool          │✍️                          │                         │
│  engine-api      │✍️ (📦 jsonrpsee, jwt)      │                         │
└───┬──────────┬───┘                            └─────────────────────────┘
    │          │
┌───▼──────┐ ┌─▼──────────────────────────────────────┐
│ P2       │ │ P1  ethdb                              │
│ exec-vm  │✍️│  ┌──────────────────────────────────┐ │
│  interp  │ │  │ eth-trie                        ✍️│ │
│  gas     │ │  │  Nibbles · TrieMask · TrieNode   │ │
│  journal │ │  │  HashBuilder ⭐ · PrefixSet      │ │
│  block-  │ │  │  TrieWalker ⭐ · Proof           │ │
│   stm    │ │  │  SparseTrie ⭐ · ParallelRoot ⭐  │ │
│ 📦 k256, │ │  └──────────────┬───────────────────┘ │
│   ark-bn │ │  ┌──────────────▼───────────────────┐ │
└──────────┘ │  │ storage-engine                 ✍️│ │
             │  │  pager/mmap · bufpool (LRU-K)   │ │
             │  │  btree (split/merge/cursor) ⭐   │ │
             │  │  wal (group commit) · recovery  │ │
             │  │  txn (MVCC/2PL/OCC)             │ │
             │  │  bloom · lsm-core (alt engine)  │ │
             │  │  🧪 BTreeMap backend (v0 only)   │ │
             │  └──────────────────────────────────┘ │
             └────────────────────┬──────────────────┘
                                  │
   ┌──────────────────────────────▼──────────────────────────────────────┐
   │ LAYER 1 — substrate shared by EVERY product                          │
   │  concurrent ✍️[✓]  CachePadded, Backoff, AtomicCell, Parker, Pod,   │
   │                    Mutex, RwLock, Semaphore, Condvar, Arc,          │
   │                    SeqLock<T: Pod>, MPMC ring (Vyukov), SegQueue,   │
   │                    channel + select, skiplist                       │
   │  reclaim ✍️        Reclaim trait · hazard pointers · epoch (EBR)     │
   │                    consumed by SegQueue, skiplist, bufpool           │
   │  bufpool ✍️[✓]     Page, PageBox, PageAllocator, eviction, sharding  │
   │  backpressure ✍️[✓] BackpressureStrategy, BoundedBuffer              │
   │  time ✍️           Monotonic, Lamport, HLC, rdtsc                    │
   │  📦 loom (test) · criterion (bench) · rayon (temporary, dropped @P4) │
   └──────────────────────────────┬──────────────────────────────────────┘
                                  │
   ┌──────────────────────────────▼──────────────────────────────────────┐
   │ LAYER 0 — DONE, FROZEN                                               │
   │  eth-primitives ✍️[✓]  B256/U256/Address/Bytes/FixedBytes/Sealed     │
   │  eth-rlp ✍️[✓]         encode/decode/header                          │
   │  📦 tiny-keccak (keccak256)                                          │
   └─────────────────────────────────────────────────────────────────────┘
```

### Extension overlay (added 2026-11-16)

The diagram above is the committed tree as of 2026-10. The 2026-11-16 diff against the research map
adds the crates below; each is listed at the layer it joins rather than redrawn into the art. Full
table with techniques, reference products and hours: §11.
(2026-12-12: `serve-api` added to P6, §16.)

```
P6 llm-serve ✍️          tensor-core · tokenizer-bpe · kv-paged · serve-sched · prefix-cache ·
                         kv-tier · kv-transfer · route-kv-aware · gpu-backend · cluster-sched ·
                         serve-api                                          (added 2026-12-12, §16)
P7 trust-kernel ✍️       policy-engine · threshold-sign (📦 frost) · governance · egress-gate ·
                         ingress-gate · watcher · attest (📦) · akechi      (added 2026-11-27, §12)
P5 perp-dex-core         + merkle-jmt ✍️ · consensus-dag ✍️ · replication-chain ✍️
                         + consensus-vsr: Raft profile · consensus-bft: Tendermint profile
                         + query-columnar ✍️ (was in §6, missing from this tree)
P4 matching-engine       + wire-sbe ✍️ · feed-handler ✍️ · backtest-sim ✍️
HFT / RUNTIME SUBSTRATE  + netstack-user ✍️ · transport-rdma ✍️ · blockio-direct ✍️
                         + runtime-thread-per-core: io_uring executor, submit_to, I/O scheduler
                         + marketdata-kernelbypass: XDP steering (📦 aya), UMEM
P3 eth-node              + p2p: QUIC (📦 quinn), erasure-coded propagation
P2 exec-vm               + access-list scheduler · evm-jit ✍️ (📦 cranelift)
P1 ethdb                 + cache-tiered ✍️ · async raw-device trie engine
                         + lsm-core: WiscKey, compaction scheduling, ribbon filter
standalone, after P5     kv-range ✍️ (the old mini-db) · vector-index ✍️ (the old vector-db)
LAYER 1                  + radix ✍️ (ART) · sim ✍️ (promoted from P5's sim-storage)
                         + concurrent: Chase-Lev deque, concurrent hash map
                         + time: hierarchical timing wheel
                         + bufpool: S3-FIFO / W-TinyLFU / CLOCK, hugepage + NUMA mempool
```

---

## 4. The reuse matrix — why the tree is the thing that matters

Columns are product roots. A mark means the crate is **consumed again**, not rewritten.

| Crate | P1 ethdb | P2 exec-vm | P3 node | P4 matching | P5 perp |
|---|:--:|:--:|:--:|:--:|:--:|
| `eth-primitives`, `eth-rlp` | ● | ● | ● | | |
| `concurrent` | ● | ● | ● | ● | ● |
| `time` | ● | | ● | ● | ● |
| `bufpool` / pager | ● | | ● | | ● |
| `btree` / storage-engine | ● | | ● | | ● |
| `wal` + `recovery` | ● | | ● | ● | ● |
| `txn` (MVCC) | ● | | ● | | ● |
| `eth-trie` | ● | | ● | | |
| `exec-vm` | | ● | ● | | |
| `backpressure` | | | ● | ● | ● |
| `runtime-thread-per-core` | | | ○ | ● | ● |
| `latency-lab` | ○ | | | ● | ● |
| `mmap-queue` | | | | ● | ● |
| `messaging-aeron` | | | | ● | ● |
| `p2p` | | | ● | | ● |
| `reclaim` (hazard + epoch) | ● | | | ● | ● |
| `lsm-core` + `bloom` | ○ | | | | ● |

● = required · ○ = optional / used for benchmarking

Read it by row: `concurrent` appears in **all five** products — which is why finishing it first is the
right call. `wal` + `recovery` appear in four — written once in P1, reused untouched in P4/P5. That is
the reason the storage engine comes before the venue, and not the other way round.

---

## 5. The borrow list — and why

| Borrowed | Used in | Why not hand-written |
|---|---|---|
| `tiny-keccak` | P1, P2, P3 | Crypto permutation, fixed spec, no design decision |
| `k256` / `secp256k1` | P2 (ecrecover), P3 (ECIES) | Constant-time crypto — writing it yourself is *dangerous*, not educational |
| `ark-bn254`, `bls12_381` | P2 precompiles | Pairing crypto, same reason |
| `libc`, `io-uring`, `memmap2` | P1, P4 | Syscall bindings, not design |
| `loom`, `criterion`, `proptest` | everywhere | Test / bench tooling |
| `rayon` | P1 v2 (temporary) | Replaced by the hand-written `runtime-thread-per-core` once P4 lands |
| `hdrhistogram` | P4 (temporary) | Could be written later — log-linear bucketing is a real data structure, but it is not on the critical path |
| `tokio` | P3 (temporary) | Async runtime for the node; P4/P5 use the hand-written runtime. **2026-12-12:** also `feed-handler` v0's live exchange client (§17); P4's book and the v1.5 kernel-bypass path stay on the hand-written runtime |
| `jsonrpsee`, `jwt` | P3 Engine API | Transport plumbing |
| `stateright` | P5 model checking | A verification tool, not a system |
| `alloy-*` | tests only | Used as a **differential oracle** in tests, never linked into the hot path |
| `aya` | `marketdata-kernelbypass` (§11) | eBPF loader and bindings — plumbing, not design |
| `quinn` | `p2p` (§11) | QUIC is a spec; the design work is in what rides on it |
| `cranelift` | `evm-jit` (§11) | A code generator is its own multi-year product; the EVM-specific lowering is the part worth writing |
| GGUF / safetensors loader | P6 `tensor-core` (§11) | File formats — spec work |
| `frost-core` / `frost-ed25519` | P7 `threshold-sign` (§12) | Constant-time crypto, same reason as `k256`; the DKG / session / resharing state machine around it is the part worth writing |
| TEE quote verification, `sigstore` | P7 `attest` (§12) | Attestation formats and signature checks — spec work |

**Deleted, not to be rebuilt:** proc-macro derives, anything serde/ser-de, and pure-format codec
layers. They served their purpose; see §9.

---

## 6. Technique index — nothing is lost

Every advanced core technique in `README.md` has a new home. A technique with no "Lives in" entry is a
bug in the plan.

| Technique (HFT / systems) | Lives in | From old plan |
|---|---|---|
| False sharing, CachePadded, MESI cost model | `concurrent` | W4, W10 drill #11 |
| Memory ordering, Release/Acquire vs SeqCst, loom | `concurrent` | W6 drill #3, W1–37 drills |
| Lock-free MPMC (Vyukov), SegQueue, skiplist | `concurrent` | W11, W26, W37 |
| SMR contract: unobtainability (A) vs grace (B) | `reclaim` trait docs · `notes/smr_inventory.md` | NEW — found 2026-10 |
| Hazard pointers: protect/validate, immortal registry | `reclaim` → `concurrent` SegQueue, skiplist | NEW — W33–37 extended |
| Epoch-based reclamation: 3-epoch cycle, bags, pin | `reclaim` → bufpool page reclaim, P4 price levels | W33–37 |
| Lock-free blocking handoff: packed {epoch \| waiters}, notify = one `fetch_add`, no syscall when idle | `concurrent` EventCount → channel + select, MPMC ring, rings between P4 stages | NEW — folly gap analysis |
| Destructive vs constructive interference: two cache constants, opposite jobs (128 on x86, not 64) | `concurrent::CachePadded` — correction to shipped code | NEW — folly gap analysis |
| Spin budget measured in cycles (rdtsc), not loop iterations | `concurrent::Backoff` — correction to shipped code | NEW — folly gap analysis |
| Disruptor / SPSC ring, single-writer principle | `concurrent` rings → P4 stage pipeline | W10, reference-only |
| Thread-per-core, shard-by-key, cross-shard queues | `runtime-thread-per-core` → P4 v1 | W30/57/84 |
| io_uring, epoll, AF_XDP kernel bypass | `marketdata-kernelbypass` → P4 v1.5 | W85–90 |
| HdrHistogram, coordinated omission, rdtsc, `perf`, NUMA | `latency-lab` → every bar-(c) bench | W21–24 |
| Zero-alloc / static-memory hot path | P4 v0.5, P5 apply loop | W92 ledger |

> **Deferred folly gaps.** `notes/folly_gap_analysis.md` holds ~24 further techniques diffed out of
> folly, each already mapped to the artifact that would consume it (IntrusiveHeap → P4 triggers /
> P5 liquidation; wake economy + SmoothLoopTime → `runtime-thread-per-core`; AsyncLogWriter →
> `log-distributed`; BufferedStat → `latency-lab`; AccessSpreader → `bufpool`; split debit/credit →
> `backpressure`; radix sort → P1 HashBuilder). **Not scheduled here on purpose** — each is picked up
> when its artifact is built, so the technique is learned against a real consumer instead of in the
> abstract. The file also records 12 candidates that were refuted, with reasons.
| Group commit, WAL segments, checksums | `wal` → P1 v1 | W26 |
| ARIES 3-pass recovery | `recovery` → P1 v1 | W29–30 |
| B+tree split/merge, cursors, dupsort | `btree` → P1 v1 | W28 (expanded) |
| Buffer pool LRU-K, pin/unpin, dirty tracking | `bufpool` → P1 v1 | W12–14 |
| mmap, pretouch, page warming | `pager`, `mmap-queue` | W27, W31/78 |
| MVCC, snapshot isolation, 2PL, OCC, Percolator | `txn` → P1 v1.5 | W42, W72, W94 |
| LSM: memtable, SSTable, STCS/LCS/TWCS | `lsm-core` → P5 venue store | W38–42 |
| Bloom filters (classic/counting/scalable) | `bloom` | W34 |
| MPT: HashBuilder, walker, proofs, sparse trie | `eth-trie` → P1 | W10, W20, W31–32 |
| Block-STM optimistic parallel execution | P2 v1.5 | W94 |
| Staged sync pipeline | P3 v1 | W22 |
| Kademlia, Noise/ECIES, gossip | `p2p` → P3, P5 | W52–55 |
| VSR: view change, state transfer, reconfiguration | `consensus-vsr` → P5 v1 | W68/74/90 |
| BFT: pipelined HotStuff, TC view change, evidence | `consensus-bft` → P5 v1.5 | W118–143 |
| VOPR deterministic simulator, fault injection | P5 v1, `sim-storage` | W88, W108 |
| Bounded model checking (Stateright) | P5 v1.5 | W90, W129 |
| Aeron: term buffer, NAK, flow control, Archive | `messaging-aeron` → P4/P5 | W76–84 |
| Kafka-style partitioned log, staleness contracts | `log-distributed` → P5 off-path | W63/80 |
| Columnar / vectorized scan, zone maps | `query-columnar` → P5 analytics | W84/110 |
| Cross-margin, SPAN, incremental margin | `risk-engine` → P5 | W85/97 |
| Mark/index/funding, partial liq, ADL, insurance fund | `oracle-mark`, `liquidation-engine` → P5 | W77, W100–102 |
| SeqLock, single-writer many-reader snapshots | `concurrent` → P1 head, P4 book snapshot | W002 |
| Monotonic / Lamport / HLC clocks, rdtsc | `time` | W006 |
| Async, `Pin`, `Future` state machines, backpressure | P3 node I/O; `backpressure` | W003, W011 |
| Type-state, variance, phantom lifetimes, guard types | `concurrent` guards, P1 cursor lifetimes | W004, W011 |
| Chase-Lev work-stealing deque; concurrent hash map | `concurrent` → P1 v2 thread pool, P3 txpool, `kv-paged` | NEW — 2026-11 map |
| Hierarchical timing wheel | `time` → runtime, `messaging-aeron` NAK, consensus timeouts, P4 GTD | W58 (fell out of the tree) |
| Adaptive Radix Tree, optimistic lock coupling | `radix` → P4 order-id index, `query-columnar`, `prefix-cache` | NEW — 2026-11 map |
| Deterministic simulation: one seed, simulated clock / network / disk, fault injection | `sim` (Layer 1) → P1 crash tests, `messaging-aeron`, `consensus-*`, `kv-range`, `cluster-sched` | W88, W108 — promoted from `sim-storage` |
| Eviction beyond LRU-K: S3-FIFO, W-TinyLFU, CLOCK; hugepage + NUMA mempool | `bufpool` | NEW — 2026-11 map |
| io_uring-backed executor, cross-shard `submit_to`, I/O priority classes | `runtime-thread-per-core` | NEW — 2026-11 map |
| XDP/eBPF packet steering, UMEM management, poll-mode driver model | `marketdata-kernelbypass` | W85–90 extended |
| User-space UDP/IP then TCP on AF_XDP | `netstack-user` | NEW — 2026-11 map |
| RDMA verbs, RC queue pairs, memory registration, one-sided ops (on soft-RoCE) | `transport-rdma` → `kv-transfer`, `replication-chain` | NEW — 2026-11 map |
| O_DIRECT + registered buffers, NVMe passthrough, SPDK-style polling | `blockio-direct` → `wal`, `lsm-core`, `cache-tiered`, `kv-tier` | NEW — 2026-11 map |
| SBE flyweight codec, ITCH / FIX parsing *(§0: spec work — write once and stop)* | `wire-sbe` | archived plan (fell out of the tree) |
| L3 book building from a feed, A/B line arbitration, gap recovery + snapshot | `feed-handler` → P4 benches, `backtest-sim` | NEW — 2026-11 map |
| Event-driven backtest, queue-position and latency models | `backtest-sim` (P4 as the simulated venue, on `sim`) | NEW — 2026-11 map |
| Time-partitioned columnar store, out-of-order ingest, morsel-driven parallelism, column compression | `query-columnar` | W84/110 extended |
| WiscKey key-value separation, compaction scheduling + rate limiting, ribbon filter | `lsm-core`, `bloom` | NEW — 2026-11 map |
| Hybrid DRAM + flash cache, admission policy | `cache-tiered` → `lsm-core` block cache, `kv-tier` | NEW — 2026-11 map |
| Async trie directly on a raw device (alternative engine, benchmarked against the B+tree) | P1 `storage-engine` v2 | NEW — 2026-11 map |
| Jellyfish Merkle Tree (versioned sparse Merkle) | `merkle-jmt` → P5 state commitment | NEW — 2026-11 map |
| Range sharding: multi-group, split / merge, placement, distributed transactions | `kv-range` (on `consensus-vsr`, `lsm-core`, `txn`) | `mini-db` W95–100 (fell out of the tree) |
| HNSW, Vamana / DiskANN on the pager, product quantization | `vector-index` | `vector-db` W101–104 (fell out of the tree) |
| Raft: joint consensus, learners, read index, leases | `consensus-vsr` Raft profile — one replicated log, two protocols | `consensus-raft` (fell out of the tree) |
| Chain replication (CRAQ) | `replication-chain` → `kv-tier` | NEW — 2026-11 map |
| Tendermint-style round-based BFT, ABCI-style app boundary | `consensus-bft` profile | NEW — 2026-11 map |
| DAG consensus: Narwhal mempool, Bullshark, Mysticeti | `consensus-dag` → P5 | NEW — 2026-11 map |
| Declared-access-list parallel scheduler, measured against Block-STM | P2 v1.5 | NEW — 2026-11 map |
| EVM bytecode → native code | `evm-jit` → P2 | NEW — 2026-11 map |
| QUIC transport, erasure-coded block propagation | `p2p` → P3, P5 | NEW — 2026-11 map |
| Tensor ops, SIMD matmul, quantized inference | `tensor-core` → P6 v0 | §10 |
| PagedAttention: block table, ref-counting, copy-on-write | `kv-paged` (on `bufpool`) → P6 v0.5 | NEW — 2026-11 map |
| Continuous batching, preemption, tenant fairness, chunked prefill | `serve-sched` (on `backpressure`, runtime) → P6 v0.5 | §10 |
| Prefix reuse via a radix tree over tokens, ref-counted LRU | `prefix-cache` (on `radix`) → P6 v1 | NEW — 2026-11 map |
| KV-cache tiering GPU → RAM → SSD → remote, KV compression and streaming | `kv-tier` (on `cache-tiered`, `blockio-direct`) → P6 v1 | NEW — 2026-11 map |
| OpenAI-compatible endpoint, token streaming, incremental detokenize, sampling | `serve-api` → P6 v0.5 | NEW — 2026-12 |
| FlashAttention tiling, three revisions (FA1 → FA2 → FA3), each measured | `gpu-backend` → P6 v1 | NEW — 2026-12 |
| Machine tuning (`isolcpus`, `nohz_full`, CPU/IRQ affinity, TLB and page faults) and eBPF tracing | `latency-lab` → P4 v1.5, every bar-(c) bench | NEW — 2026-12 |
| Live exchange connectivity: WebSocket client, reconnect, heartbeats, sequence-gap recovery, snapshot + deltas into the book, feed-to-book p50/p99 on real traffic | `feed-handler` v0 (Tokio) → P4, right after v0.5 | NEW — 2026-12 (§17) |
| Zero-copy multi-NIC KV transfer, prefill / decode disaggregation | `kv-transfer` (on `transport-rdma`) → P6 v1.5 | NEW — 2026-11 map |
| Cache-aware request routing with a load cost model | `route-kv-aware` (on `radix`) → P6 v1.5 | NEW — 2026-11 map |
| Gang scheduling, hierarchical queues, fair share, preemption, bin-packing | `cluster-sched` (on `sim`) | NEW — 2026-11 map |
| Two-phase transfers (hold / post / void), hash-chained append-only ledger, balance proofs | `ledger-deterministic` → P5, P7 | NEW — 2026-11-27 |
| Deterministic policy evaluation: limits, velocity windows on consensus time, allowlists | `policy-engine` → P7 | NEW — 2026-11-27 |
| Threshold signing: DKG, FROST sessions, resharing, identifiable abort | `threshold-sign` (📦 `frost-*`) → `egress-gate` | NEW — 2026-11-27 |
| Quorum + timelock + veto governance as replicated state | `governance` → P7 | NEW — 2026-11-27 |
| N-version checking: independent re-implementation of the invariants, halt-only authority | `watcher` → P7 | NEW — 2026-11-27 |
| Adversarial simulation: Twins, malicious signers, economic drain, blast-radius scoring | `akechi` (on `sim`) → P5, P7 | NEW — 2026-11-27 |

The "From old plan" column points at `reference/WNNN.md` — that is where the depth treatment lives
(mental model, contract, named pitfalls, paper drill, back-of-envelope cost model). Look it up when you
reach the component; do not schedule from it.

### The step ritual — what replaces the calendar

The three spaced-repetition systems (`concept_cadence.md`, `rebuild_ladder.md`,
`reference/.rework/PAPER_DRILLS.md`) stay, but they were **triggered by the calendar** — Sunday Rebuild
Day, per-week cadence slots, per-Build drills. Removing weeks removed the trigger, and spaced
repetition with no trigger is just a list of good intentions.

**New trigger: the step boundary.** Every step in §2 opens and closes with a fixed ritual. Steps arrive
irregularly, which is fine — spacing needs to be *reliable*, not *uniform*.

**Opening a step:**
1. List the components the step needs (the named files).
2. 🧮 **Paper drill per component, before writing it** — by hand, on paper: the byte/memory layout, the
   happens-before diagram, the failure interleaving. Same drills as `PAPER_DRILLS.md`, now keyed to
   components instead of weeks.
3. **Back-of-envelope prediction** for the step's wall (Law 4): what should this cost, per the hardware
   cost model?
4. Open `concept_cadence.md`, mark which concepts this step exercises. **This is the rep.**

**Closing a step:**
5. Measure. Reconcile prediction vs reality in `notes/`. The gap *is* the finding.
6. 🔁 **One Rebuild Day.** Pick the artifact from `rebuild_ladder.md` with the **oldest last-rebuild
   date whose rep count is still under target** (APEX 4, CORE 3) and rebuild it from a blank file. One
   artifact, one session — not a whole day of ceremony.
7. **Drought check.** Scan `concept_cadence.md` for any concept untouched across the last **three**
   steps. If one has gone cold, the next step's Rebuild Day picks an artifact that exercises it.

Step count across the plan is ~22, so this fires roughly every 3–6 weeks at 30 h/wk — close to the old
weekly-to-monthly spacing, and now driven by something that actually happens.

---

## 7. Execution order and risks

**Order:** `concurrent` → **P4 v0–v0.5** → **P1** → **P2** → **P4 v1–v1.5** → **P3** → **P5**.

Why this order and not another:
- `concurrent` first because it is the only crate that appears in all five products.
- **P4 v0.5 second, out of numeric order.** Check §4: P4 v0/v0.5 need only `concurrent`, `time`, and
  `backpressure` — the `wal`/`recovery` dependency does not appear until P4 v1. So the constraint
  "storage engine before venue" is real for P4 **v1** and false for P4 **v0.5**. A sub-microsecond,
  allocation-free matching engine is the most legible artifact in this whole plan for crypto-infra and
  HFT hiring, and it is reachable ~180 h after `concurrent` instead of ~2000 h in. Building it early
  moves the first credible public artifact from month 21 to month 3.
- P1 before P2 because the EVM needs a state store to write into; the reverse is not true.
- P4 v1–v1.5 after P1 because that is where `wal`/`recovery` and `runtime-thread-per-core` land.
- **P3 immediately before P5, deliberately.** It is the one product nothing else depends on, so putting
  it last-but-one makes it the natural thing to cut or defer without disturbing anything downstream.
- P5 last: it consumes P4 whole, plus P1's storage substrate, plus consensus.
- **The 2026-11-16 extensions (§11) do not change this order.** Each one either rides an existing rung
  (it is written when that rung opens) or queues behind P5. The one move that matters: `sim` comes
  forward from P5 v1 to **before P1 v1**, so the storage engine's crash tests and `messaging-aeron`
  are built against the simulator instead of waiting for it.
- **P6** follows P4's pattern: v0–v0.5 is §10's `inference-engine` and is scheduled by §10's gates;
  v1–v1.5 run after P5.
  **2026-12-12:** P6 also carries a result gate (v1.2) and product rungs — §16. Order unchanged.
- **P7** (§12) runs after P5 v1.5: it is P5's replicated state machine with a different application
  on top. Its order against P6 v1–v1.5 is **open** — decide when P5 v1 lands. Two pieces ride earlier
  rungs: the ledger primitives (P5 v0) and the `akechi` hooks in `sim`.
- **2026-12-08: P3 is deferred to after P5, not cut.** Effective order: `concurrent` → P4 v0–v0.5 →
  P1 → P2 → P4 v1–v1.5 → **P5 → P3**. Its hours go first to the Turso / Multigres backup track (§13).
  P3's scope and estimate are unchanged; its order against P6 v1–v1.5 and P7 is open. The §8
  milestone table still shows the old order and has not been recomputed.
- **2026-12-12: interview track (§17).** Targets: Supabase (through Turso and Multigres, §13) and
  Keyrock. The order above is **kept by choice**; one step is inserted: **`feed-handler` v0 (Tokio,
  live exchange feed, ~50 h) runs right after P4 v0.5.**

### The PR track — visibility as a byproduct, not a second job

The old plan carried an upstream-PR track and a job milestone gated on merged PRs. Dropping it entirely
was an accident of removing the week files, not a decision — and it is the one thing that leaves this
plan optimizing for *becoming* the engineer while saying nothing about *being seen as* one.

It comes back, but **thin, and sourced from work already being done**:

- **§5 already puts `alloy-*` in the tree as a differential-test oracle.** Differential testing produces
  a stream of mismatches for free. Each one resolves one of three ways: your bug (fix it), a spec
  ambiguity (**docs PR**), or their bug (**issue + fix PR**). That is the entire sourcing mechanism —
  no PR hunting, no scanning issue trackers for good-first-issues.
- **Quota: 2–3 merged PRs per product root**, not per week. Target repos follow the product:
  P4 → `crossbeam`/`loom` adjacent; P1 → `alloy-trie`, `reth-trie`; P2 → `revm`; P3 → `reth`, `alloy`;
  P5 → consensus/`stateright` ecosystem. **2026-12-12:** P6 → vLLM, SGLang, LMCache (§16).
  **2026-12-14, candidate for the P4 slot:** `loom` — `unpark` joins causality into the target even
  when it is not parked, which is stronger than std's documented rule (Release/Acquire only for a
  `park` that consumes the token). Repro: `reclaim/src/domain.rs` loom_tests; journal entry 48.
- **Rule: never grow a PR beyond the mismatch that produced it.** The PR track's job is a credible public
  trail, not a second product.
- **First visible milestone: P4 v0.5 + its first merged PRs, ~month 3–4** at 30 h/wk. That restores the
  external checkpoint the old plan had around W24–30, roughly six months earlier than before.

Costed at ~50 h per product (~250 h total) in §8 — real hours, not free.

**Three risks to watch:**

1. **P1 v1 (hand-written B+tree + WAL + recovery) is the longest stretch before visible payoff.**
   Mitigate with the `BTreeMap` scaffold at v0/v0.5: you get a matching mainnet state root **before**
   writing a single line of B+tree. When the real engine is swapped in, the tests are already there to
   catch it.
2. **P3 expands without limit** (snap sync, every fork, archive mode). Hard cap: v1 = sync from a
   checkpoint and hold the tip. No archive mode, no pre-Merge fork archaeology.
3. **P2 precompiles can burn time for nothing.** Borrow all the crypto; hand-write only the gas
   accounting and the host boundary.

---

## 8. Effort estimate — implementation only

Excludes: writing, reading, upstream PR work, job hunting. Pure "hands on the product" hours.

### Calibration anchor

**~11.2 KLOC of Rust** (src + tests + benches) was produced between 2026-04-23 and 2026-07-29 — about
14 calendar weeks. At a realistic 20–25 h/week that is **≈280–350 h for 11.2 KLOC**, i.e. **~25–30 h per
KLOC** for this kind of code — hand-written systems Rust with loom tests, benches, and correctness
pinned against real specs.

(The §9 pruning cut the tree to 6.6 KLOC. That does not change the rate: those hours were still spent,
and the learning they bought is why the surviving 6.6 KLOC is worth what it is. Calibrate on what was
*written*, not on what was *kept*.)

That rate is the basis for everything below. It is slow compared with ordinary application code, and it
should be: the verification burden (loom, proptest, differential tests against upstream) is most of the
cost, not the typing.

### Per product

Listed in execution order (§7), not numeric order.

| Stage | Scope | Estimate | Range |
|---|---|---:|---|
| **Finish `concurrent` + `time`** | semaphore, `SeqLock<T>`, Vyukov MPMC ring, SegQueue, channel + select, **`reclaim` crate (trait + hazard + epoch w/ typed API + Treiber stack + Harris set)**, skiplist, **EventCount + CachePadded/Backoff corrections**, time substrate | **272 h** | 226–336 |
| **P4 v0–v0.5 `matching-engine`** | book + order types + STP + triggers · intrusive price levels + object pool + zero-alloc apply loop | **180 h** | 150–250 |
| **P1 `ethdb`** | v0 nibbles/node/naive MPT · v0.5 HashBuilder+walker+proofs · **v1 pager+bufpool+B+tree+WAL+ARIES** · v1.5 MVCC · v2 parallel+sparse+pruning | **740 h** | 600–900 |
| **P2 `exec-vm`** | v0.5 interpreter+gas+journal · v1 full opcodes+precompiles+mainnet conformance · v1.5 block-STM | **470 h** | 400–600 |
| **P4 v1–v1.5** | thread-per-core runtime · `mmap-queue` + `messaging-aeron` · io_uring/AF_XDP + `latency-lab` | **560 h** | 450–700 |
| **P3 `eth-node`** | v0.5 RLPx+ECIES+discv4+eth/68 · v1 staged sync+txpool+Engine API · v1.5 snap sync | **550 h** | 450–750 |
| **P5 `perp-dex-core`** | oracle+risk+liquidation+ledger · VSR+VOPR · cluster assembly · BFT apex+model-check | **1000 h** | 800–1300 |
| **PR track** | 2–3 merged PRs per product, sourced from differential-test mismatches (§7) | **250 h** | 150–400 |
| | **Total** | **≈4022 h** | **3236–5216** |

### Cross-check

The archived 144-week plan budgets **≈4960 h** (30 h/wk × W1–72, 40 h/wk × W73–136, 30 h/wk × W137–144).
This estimate is ~79% of that — which is the right shape, since the old number also carried reading,
PR hunting, writing, and job search. Two independent routes landing within 25% of each other is
reassuring, not proof.

### Calendar, at various intensities

| Pace | Elapsed | Notes |
|---|---|---|
| 20 h/wk (your observed rate) | **~3.9 years** | |
| 30 h/wk | **~2.6 years** | |
| 40 h/wk | **~1.9 years** | full-time equivalent |

### When each product lands (30 h/wk, PR hours interleaved)

| Milestone | Cumulative | Elapsed |
|---|---:|---|
| SegQueue + `reclaim` done *(the 171 h in `plan/reclaim_ladder.md`)* | 171 h | ~1.3 months |
| `concurrent` + `time` done | 327 h | ~2.4 months |
| **P4 v0.5 — sub-µs allocation-free book + first merged PRs** ⭐ **first public artifact** | 547 h | **~4.2 months** |
| **P1 `ethdb` v2** — mainnet state root on your own storage engine | 1337 h | ~10.4 months |
| **P2 `exec-vm` v1.5** — self-contained block replay | 1857 h | ~14.4 months |
| **P4 v1.5** — thread-per-core, kernel bypass, measured p99 | 2467 h | ~18.9 months |
| **P3 `eth-node` v1.5** — holds mainnet tip *(cuttable)* | 3067 h | ~23.4 months |
| **P5 `perp-dex-core` v1.5** — replicated, BFT | 4117 h | ~31.4 months |

Cutting P3 (§7) removes ~600 h and pulls P5 to ~26 months. The `concurrent` row grew
180 → 272 h when the `reclaim` crate, EventCount and the two corrections were scheduled, then
272 → 327 h when the two SMR inventory audits, declared roots and the journal put link counting, the offload executor, the
sharded lists, the hashed guarded set, the fence interface and cohorts back in scope
(`plan/reclaim_ladder.md`, *What is ported, and what is not*); every row below it shifted by
the same ~92 h and then by a further 55 h.

### Extension crates (added 2026-11-16, detail in §11)

| Group | Scope | Estimate |
|---|---|---:|
| Rides an existing rung (P1–P5) | `concurrent`/`time`/`bufpool` additions, `radix`, `sim`, runtime + kernel-bypass additions, `blockio-direct`, `wire-sbe`, `feed-handler`, `query-columnar`, `lsm-core` additions, raw-device trie, `merkle-jmt`, Raft and Tendermint profiles, access-list scheduler, `p2p` additions | **1260 h** |
| Standalone, queued behind its product | `netstack-user`, `transport-rdma`, `backtest-sim`, `cache-tiered`, `kv-range`, `vector-index`, `replication-chain`, `consensus-dag`, `evm-jit` | **1520 h** |
| P6 `llm-serve` | all four steps plus `cluster-sched` | **990 h** |
| | **Extension total** | **≈3770 h** |

Committed tree (≈4022 h) + extensions (≈3770 h) ≈ **7800 h**: ~7.5 years at 20 h/wk, ~5.0 at 30 h/wk,
~3.7 at 40 h/wk.

**These extension numbers are much softer than the table above.** They are per-crate guesses at the
same 25–30 h/KLOC rate, made before any paper drill or acceptance test exists for them; the committed
rows were re-estimated from ladders. Treat 3770 h as an order of magnitude. The standalone group is a
backlog drawn from when its product is done, not a calendar commitment — only the first group moves
the milestone table above, by roughly +1260 h spread across P1–P5.

### P7 `trust-kernel` (added 2026-11-27, detail in §12)

| Group | Scope | Estimate |
|---|---|---:|
| P7 `trust-kernel` | nine new crates, the `ledger-deterministic` extension and the kernel assembly | **≈1010 h** |

Committed tree + extensions + P7 ≈ **8800 h**: ~8.5 years at 20 h/wk, ~5.6 at 30 h/wk, ~4.2 at
40 h/wk. Same softness as the extension table: per-crate guesses with no ladder behind them yet, and
P7 is security work, where the 1.5–2× bias below applies in full.

### How much to trust this

- **Firmest: P1 and P2.** The acceptance test is binary and external (a state root either matches or it
  does not), so scope cannot quietly drift.
- **Loosest: P3 and P5.** P3 is bounded only by a decision to stop; P5's cost is dominated by
  debugging distributed failures, which is not proportional to code volume. Treat the upper bound as
  the planning number for these two, not the midpoint.
- **Systematic bias: estimates for novel systems work run 1.5–2× low**, and this one is no exception.
  The honest read of 3930 h is "3150 if things go well, 5000+ if P3 and P5 fight back."
- **Biggest single lever: P3.** Dropping it saves ~600 h (build + its PR quota) and costs nothing structurally — no other
  product depends on it (§4: `eth-trie` and `exec-vm` feed it, not the reverse). It is the natural cut
  if the timeline needs to come down.

---

## 9. Current status

The workspace was pruned to exactly what §3/§4 consume — learning-only artifacts were removed
(recoverable from git history). Five crates remain:

| Crate | Layer | Contents |
|---|---|---|
| `eth-primitives` | 0 | `B256`/`U256`/`Address`/`FixedBytes`/`Bytes`/`BytesMut`/`Sealed`/`keccak256`/`b256!`/`address!` |
| `eth-rlp` | 0 | `Encodable`/`Decodable`/`Header` — hand-written, no derive |
| `concurrent-utils` | 1 (bottom) | `CachePadded`, `Backoff`, `Parker`, `MpmcRing` (bounded) — and, planned, `EventCount` and the bounded channel |
| `reclaim` | 1 | `Retirable`, `Reclaimer`, `Guard`, `Domain`, `Root`, `Leak`, the pile, the registry (C1–C3) |
| `concurrent` | 1 | `AtomicCell`, `Pod`, `Mutex`, `RwLock`, `Condvar`, `OnceFlag`, `Arc`, `Channel` (one-shot), SegQueue; re-exports `Parker` and `MpmcRing` |
| `bufpool` | 1 | `Page`, `PageBox`, `PageAllocator`, `LruEviction`, `ShardedCache`, `Account`, `StateCache` (was `eth-storage-cache`) |
| `backpressure` | 1 | `BackpressureStrategy`, `BoundedBuffer` (was `eth-network-codec`) |

**Removed:** `etherscanlite` (alloy-exploration CLI), `eth-primitives-derive` (proc macros — §5 frozen),
`eth-chain-state`, `dekker.rs` (drill #3), the tokio framing stack, the mutex/rwlock/local/shared cache
progression, `SimpleEncode`, and the Pin examples. `cargo test --workspace --all-features` is green.

**Layer 1, still to write before anything else starts (§7 puts P4 v0.5 next):**

- `SeqLock<T: Pod>` — the generic version of the SeqLock in the old `ChainHead`, which was hardcoded to
  `(B256, u64)`. `Pod` already exists in the crate for `AtomicCell`. Old fence reasoning is in git history.
- `semaphore` — ✅ sync version done (5 loom models, 8 std tests, all negative-controlled)
- `AsyncSemaphore` — **next up**; needs `block_on` + a loom-compatible `Waker` first (both reused by
  the P4 runtime)
- MPMC ring (Vyukov), `SegQueue` — ✅ queue mechanics done; reclamation blocked on `reclaim` below
- `reclaim` — **new Layer-1 crate.** One `Reclaim` trait, two implementations (hazard pointers,
  epoch), one shared immortal per-thread registry. Exists as its own crate because the two schemes
  must be swappable behind one interface for the A/B bench to isolate reclamation from layout, and
  because `concurrent` (SegQueue, skiplist) and `bufpool` both consume it. Contract and the
  192-mechanism source inventory: `notes/smr_inventory.md`, with every one of those rows given a
  disposition in `notes/smr_coverage.md`. A second client (Treiber stack) is part
  of the scope — a trait backing only SegQueue is not a trait. **Step ladder, acceptance tests and
  hour estimates: `plan/reclaim_ladder.md`, which is now the single plan for all remaining SegQueue work (171 h, implementation only) including link counting, the crossbeam layout and the DESTROY-bit steps.**
- `EventCount` — lock-free blocking handoff. `Parker` is 1:1 and cannot express "N consumers parked
  on one ring, wake one"; `Condvar` needs the mutex; `Semaphore` takes its `Mutex<State>` even when
  the waiter list is empty. Pack {epoch | waiter-count} in one word so notify is a single `fetch_add`
  and issues no syscall when nobody is parked, with publish-then-recheck closing the lost-wakeup
  window. **Blocks `channel + select` and the MPMC ring's N-consumer blocking story (W011 R4/D5
  specs Parker, which only answers 1 consumer).**
- channel + select, skiplist
- **Crate layout (2026-11-15), crossbeam's shape.** Dependencies point one way:
  `concurrent-utils` ← `reclaim` ← `concurrent`. Anything that needs no reclamation lives in
  `concurrent-utils`, so `reclaim` can use it; anything built on a reclaim scheme lives in
  `concurrent`. (crossbeam: `crossbeam-queue` and `crossbeam-channel` depend on
  `crossbeam-utils` only, and `crossbeam-epoch` keeps its own private queue.) Work items:
  1. ✅ 2026-11-15 **Moved `Parker` and the bounded MPMC ring** from `concurrent` to `concurrent-utils`
     (neither uses `reclaim`; `concurrent` re-exports them, so no user changed).
  2. **Build `EventCount` and the bounded channel** (Vyukov ring + `EventCount`, blocking
     `send`/`recv`) **in `concurrent-utils`.** The unbounded channel (on SegQueue) and `select`
     stay in `concurrent`.
  3. **Swap `reclaim`'s `ThreadExecutor`** from `std::sync::mpsc` to that bounded channel; a full
     channel runs the round inline (`plan/reclaim_c4.md`, "Decided outside a lesson"). `reclaim`
     also takes any `Executor` from the application, folly-style, so a channel from `concurrent`
     can still be plugged in from above.
     **2026-12-12:** "a full channel runs the round inline" no longer holds. The `Executor` contract
     (`plan/reclaim_c4_sketch.md` §9) forbids waiting in `execute` and forbids running a job nested
     inside a running job. A bounded channel that is full, called from inside its own job, must queue
     past its bound instead.
- Corrections to shipped code, from `notes/folly_gap_analysis.md`: `CachePadded` must use the
  *destructive* interference size (128 on x86 — adjacent line PAIRS interfere under RMW) and expose a
  second *constructive* constant for fields meant to share a line; `Backoff` must budget spin in
  cycles via rdtsc rather than iterations, which is what makes `SPIN_LIMIT` portable instead of
  documented-as-x86-tuned.
- `time` — Monotonic, Lamport, HLC, rdtsc

⬜ P1 not started.

> **On writing:** blog posts are an *output* of finished work, not an input to it. Nothing here is
> scheduled around them. When a product reaches a step worth writing about, the implementation
> conversation plus the measurement notes are the raw material — the post gets designed then, not now.

---

## 10. Path F: AI inference infra IC (hedge, added 2026-08-20)

> **Placement note:** optional path, evaluated only after the committed tree above; competes for
> artifact hours only in the M19–24 window per the conflict rule below.
>
> **2026-11-16:** `inference-engine` v0.5 is now P6 v0–v0.5 (§2). Everything below still governs that
> first sitting. P6 v1–v1.5 (KV-cache tiering, transfer, routing) are scheduled after P5 and are
> outside this section's gates.

- Status: official hedge alongside Path E. Does NOT replace Path E as default.
  Evaluated at M24 gate with same rigor as Paths A–E.
- Rationale: HFT ↔ AI infra convergence; value sits at systems layer
  (GPU scheduling, KV-cache, serving), not modeling layer. Reuses existing
  strengths: scheduling, latency, memory management, queue theory.

**Artifact gate (analog of matching-engine v1.0):**
- inference-engine v0.5, open-source, Rust: tokenizer + transformer forward
  pass + KV-cache + continuous batching. Runs a real open-weights 1–3B model
  end-to-end. CPU first, CUDA second. Follows workspace rules
  ("no primitive twice", inheritance ratios apply).

**M24 criteria (all three, mirror Path E structure):**
1. inference-engine v0.5 shipped and public
2. CS336 Assignment 1 + 2 completed, self-graded against official test suite
3. ≥1 market signal: inbound from inference provider / lab / HFT ML-infra
   team, OR significant repo engagement
- If criterion 3 fails → Path F ranks below Path E at gate, retained as
  optionality only (same demotion logic as Tempo three-condition gate).

**Coursework (prerequisite chain, minimum viable — no scope creep):**
- MIT 18.065 Matrix Methods (OCW) — only gaps, not full course
- Stanford CS231n — Assignments 1–2 ONLY (manual backprop in numpy)
- Stanford CS336 Spring 2026 (YouTube + github.com/stanford-cs336) —
  Assignments 1 (transformer/tokenizer) + 2 (Triton kernels, FlashAttention,
  distributed) ONLY. Skip A3–A5 (scaling laws, data, alignment).
- PMPP (Programming Massively Parallel Processors) + CUDA MODE lectures —
  GPU programming as 7th transferable skill (shares mental model with
  marketdata-kernelbypass W90)
- Explicitly SKIPPED: CS229, CS224n, CS224W (graph ML irrelevant to both
  paths), CS336 A3–A5
- Language rule: coursework in Python (test suites are the point);
  port to Rust only what earns it — tokenizer, data pipeline, inference
  engine itself. Never port kernels or training loops.

**Input sources (amend):** vLLM promoted from reading input to primary
  reference for Path F (scheduler, paged attention internals).

**Budget:** consumes the cross-ecosystem reading slot (3–4 hrs/wk from M6).
  Reth primary track untouched through M18. Zero budget from Tempo.

**Conflict rule (M19–24):** Path E and Path F compete for the same artifact
  hours. If at M20 both matching-engine and inference-engine are incomplete
  → cut one, keep whichever has market signal first. Do not run both to
  the gate half-finished.

**Path F targets (verify landscape at M22 — fast-moving):** inference
  providers (Together/Fireworks/Baseten-class), HFT firms' ML infra teams,
  labs. All open-source-friendly → post-Reth OSS non-negotiable holds.

---

## 11. Extension crates from the research map (added 2026-11-16)

The plan was diffed against a 65-product map of the open-source systems where the field's papers
actually land (kernel bypass, HFT, lock-free, storage, consensus, blockchain execution, LLM serving
and KV-cache, GPU scheduling, vector search). 37 items came out. Law 1 holds for all of them: where a
technique belongs to a crate that exists, it extends that crate; a new crate appears only where no
owner existed.

Status: **ext** = extends a crate already in §3 · **back** = was in the archived plan, fell out of the
tree in the 2026-10 reorganisation · **§10** = named in Path F, never placed in the tree · **new**.

| Layer | Crate | Status | Adds | Learn from | Built on / consumed by | Rung | h |
|---|---|---|---|---|---|---|---:|
| 1 | `concurrent` | ext | Chase-Lev deque; concurrent hash map | tokio, folly, libcds | P1 v2 thread pool, P3 txpool, `kv-paged` | before P1 v2 | 100 |
| 1 | `time` | back | hierarchical timing wheel | tokio, agrona, folly | runtime, `messaging-aeron`, consensus, P4 GTD | with `time` | 40 |
| 1 | `radix` | new | ART, optimistic lock coupling | exchange-core, DuckDB, SGLang | P4 order-id index, `query-columnar`, `prefix-cache` | P4 v1 | 100 |
| 1 | `sim` | back | deterministic clock / net / disk, one seed, fault injection | FoundationDB, TigerBeetle | P1 crash tests, `messaging-aeron`, `consensus-*`, `kv-range`, `cluster-sched` | before P1 v1 | 80 |
| 1 | `bufpool` | ext | S3-FIFO, W-TinyLFU, CLOCK; hugepage + NUMA mempool | CacheLib, RocksDB, DPDK | P1 v1.5, AF_XDP UMEM, `kv-paged` | P1 v1.5 | 60 |
| runtime | `runtime-thread-per-core` | ext | io_uring executor, `submit_to`, I/O priority classes | Seastar, glommio, monoio | P4, P5, P6 | P4 v1 | 80 |
| runtime | `marketdata-kernelbypass` | ext | XDP steering (📦 aya), UMEM, poll-mode model | xdp-tools, Cilium, DPDK, VPP | P4, `feed-handler` | P4 v1.5 | 40 |
| runtime | `netstack-user` | new | UDP/IP/ARP then TCP in user space on AF_XDP | Onload, Seastar, Demikernel | `feed-handler`, `messaging-aeron`, P5 | after P4 v1.5 | 200 |
| runtime | `transport-rdma` | new | verbs, RC QPs, memory registration, one-sided ops (soft-RoCE) | rdma-core, Mooncake, 3FS | `kv-transfer`, `replication-chain`, `messaging-aeron` | after P4 v1.5 | 120 |
| runtime | `blockio-direct` | new | O_DIRECT + registered buffers, NVMe passthrough, polling | SPDK, liburing, TigerBeetle, Monad | `wal`, `lsm-core`, `cache-tiered`, `kv-tier` | P1 v1, with `wal` | 80 |
| HFT | `wire-sbe` | back | SBE flyweight codec; ITCH / FIX parsers (§0: spec work, write once) | simple-binary-encoding, Aeron | P4, `feed-handler`, `messaging-aeron` | P4 v1 | 40 |
| HFT | `feed-handler` | new | L3 book from ITCH, A/B arbitration, gap recovery + snapshot. **2026-12-12:** a v0 first — a live exchange WebSocket feed on Tokio into P4's book, right after P4 v0.5 (§17, ~50 h, not in this row's 80) | NautilusTrader, hftbacktest, exchange-core | P4 benches, `backtest-sim` | P4 v1.5 | 80 |
| HFT | `backtest-sim` | new | event-driven replay, queue-position and latency models | hftbacktest, NautilusTrader | P4 as the venue, on `sim` | after P4 v1.5 | 120 |
| HFT | `query-columnar` | back | time partitioning, out-of-order ingest, morsel parallelism, column compression | QuestDB, DuckDB | P5 analytics, tick store for `backtest-sim` | P5 | 60 |
| storage | `lsm-core` + `bloom` | ext | WiscKey, compaction scheduling + rate limiter, ribbon filter | RocksDB, Pebble, TigerBeetle | P5 venue store, `kv-range` | P5 v0.5 | 80 |
| storage | `cache-tiered` | new | hybrid DRAM + flash cache, admission policy | CacheLib | `lsm-core` block cache, `kv-tier` | after P1 | 120 |
| storage | P1 `storage-engine` | ext | async trie on a raw device, benchmarked against the B+tree | Monad, reth | P1 | P1 v2 | 60 |
| storage | `merkle-jmt` | new | Jellyfish Merkle Tree | aptos-core | P5 state commitment; contrast with `eth-trie` | P5 v1.5 | 80 |
| storage | `kv-range` | back | the old `mini-db`: multi-group ranges, split / merge, placement, distributed txns | TiKV, FoundationDB | on `consensus-vsr`, `lsm-core`, `txn` | after P5 | 300 |
| storage | `vector-index` | back | the old `vector-db`: HNSW, Vamana / DiskANN on the pager, PQ | Faiss, DiskANN, hnswlib, Qdrant | P1 pager; retrieval for P6 | after P5 | 150 |
| consensus | `consensus-vsr` | ext | Raft profile (the old `consensus-raft`, folded in): joint consensus, learners, read index, leases | etcd, TiKV, Aeron Cluster | P5, `kv-range` | P5 v1 | 80 |
| consensus | `replication-chain` | new | CRAQ | 3FS | `kv-tier` | after P5 v1 | 60 |
| consensus | `consensus-bft` | ext | Tendermint profile, ABCI-style app boundary | CometBFT, dYdX v4 | P5 | P5 v1.5 | 60 |
| consensus | `consensus-dag` | new | Narwhal mempool, Bullshark, Mysticeti | Sui, aptos-core | P5 | after P5 v1.5 | 250 |
| execution | `exec-vm` | ext | declared-access-list scheduler beside Block-STM | Agave, Firedancer | P2, P5 | P2 v1.5 | 60 |
| execution | `evm-jit` | new | EVM bytecode → native (📦 cranelift) | Monad, revm | P2 | after P2 v1.5, lowest priority | 200 |
| execution | `p2p` | ext | QUIC (📦 quinn), erasure-coded propagation | Agave, Firedancer | P3, P5 | P3 v0.5 | 80 |
| P6 | `tensor-core` | §10 | tensor, SIMD matmul, quantized ops (📦 GGUF / safetensors loader) | llama.cpp, candle | P6 | P6 v0 | 200 |
| P6 | `tokenizer-bpe` | §10 | BPE | llama.cpp, candle | P6 | P6 v0 | 40 |
| P6 | `kv-paged` | new | PagedAttention: block table, ref-count, copy-on-write | vLLM | on `bufpool` | P6 v0.5 | 80 |
| P6 | `serve-sched` | §10 | continuous batching, preemption, tenant fairness, chunked prefill | vLLM, SGLang, TensorRT-LLM, Triton server | on `backpressure`, runtime | P6 v0.5 | 100 |
| P6 | `prefix-cache` | new | radix tree over token prefixes, ref-counted LRU | SGLang | on `radix`, `bufpool` eviction | P6 v1 | 60 |
| P6 | `kv-tier` | new | GPU → RAM → SSD → remote tiers; KV compression and streaming | LMCache, Dynamo | on `cache-tiered`, `blockio-direct` | P6 v1 | 100 |
| P6 | `gpu-backend` | new | CUDA backend over FFI + one fused attention kernel (§10: never port kernels wholesale — one, to understand it). **2026-12-12:** the kernel goes through three revisions, FA1 → FA2 → FA3, +80 h (§16) | flash-attention, Triton | P6 | P6 v1 | 150 |
| P6 | `serve-api` | new *(2026-12-12, §16)* | OpenAI-compatible endpoint, token streaming, incremental detokenize, sampler | vLLM, SGLang, llama.cpp server | `backpressure`, `serve-sched`, runtime | P6 v0.5 | 40 |
| P6 | `kv-transfer` | new | zero-copy multi-NIC KV transfer, prefill / decode split | Mooncake, Dynamo | on `transport-rdma` | P6 v1.5 | 80 |
| P6 | `route-kv-aware` | new | cache-aware router + load cost model | Dynamo, llm-d, AIBrix | on `radix` | P6 v1.5 | 80 |
| P6 | `cluster-sched` | new | gang scheduling, hierarchical queues, fair share, preemption, bin-packing — in a simulator | KAI Scheduler, Kueue, Volcano, SkyPilot | on `sim` | after P6 | 100 |
| | | | | | | **Total** | **3770** |

**2026-12-12:** the total is not recomputed. `serve-api` (40 h) and the `gpu-backend` (+80 h) and
`latency-lab` (+30 h) extensions are counted in §16's hours; `feed-handler` v0 (~50 h) in §17's.

**What P6 reuses from the committed tree** (the §4 matrix has no P6 column; this is it): `concurrent`,
`time`, `bufpool`, `backpressure`, `runtime-thread-per-core`, `latency-lab`, plus the extension crates
`radix`, `sim`, `cache-tiered`, `blockio-direct`, `transport-rdma`.

**Considered and left out:** RCU / QSBR as a third `Reclaimer` — already declined on the merits in
`plan/reclaim_ladder.md` (*RCU, specifically*), and nothing in the map changes that. GPU kernels beyond
the single fused attention kernel — §10's language rule stands.

Hours are rough; see the caveat in §8.

---

## 12. P7: `trust-kernel` (added 2026-11-27)

**What it is.** A financial kernel that sits *under* core banking. The application layer — core
banking, lending, cards, payment orchestration — is an untrusted client. The kernel's single promise:
**no one person, machine or credential can move money or change the rules.** People are not removed;
they move from *operating* the system to *governing* it, and only as a quorum, after a delay.

Open source (Apache-2.0), like every crate here.

### Design decisions from the 2026-11-27 review

The first sketch was a five-layer picture: app → kernel API → validate / policy / ledger / co-sign →
egress gate → root of trust. The review changed these points:

1. **Signing is not a step of the deterministic state machine.** Threshold signing is interactive and
   randomized. The state machine commits an *egress authorization*; each signer checks it against its
   own replica and produces its share outside the apply loop; the finished signature comes back in as
   an ordinary input.
2. **Signers are the replicas, and t = 2f+1.** The quorum that orders is the quorum that signs. There
   is no coordinator to trust.
3. **The rail's last mile is the real egress boundary.** NAPAS, SWIFT and card networks verify the
   *rail credential*, not a threshold signature. "Rails only run signed orders" holds only where the
   rail credential sits in an HSM whose own policy demands the kernel's signature, or where the rail
   verifies signatures natively (on-chain). `egress-gate` states which, per rail; anywhere else the
   adapter is inside the trusted base and the docs say so.
4. **Ingress was missing.** A forged inbound credit becomes a legitimate outbound payment.
   `ingress-gate`: credits enter only as rail-confirmed observations agreed by a quorum of independent
   observers; unconfirmed funds stay on hold.
5. **Intents are authenticated to the end customer where the product allows it** (the customer's own
   key, verified by the kernel). Then a fully compromised application layer cannot forge a customer
   transfer. Where that is not possible, policy limits are the only bound, and that is declared.
6. **Time comes from consensus only.** Velocity windows and timelocks never read a wall clock;
   proposer skew is bounded by the protocol.
7. **Halting is an attack surface.** "Easy to stop, hard to move" turns one compromised watcher into a
   denial of service. A halt pauses egress per rail (the ledger keeps accepting), is signed and
   attributed, and needs a quorum to lift. Safety over liveness is the declared choice.
8. **BFT assumes independent failures.** One binary, one admin team, one cloud is a common-mode
   failure that no f covers. Trust domains must differ in operator, infrastructure and keys. A
   deterministic bug in replica code is outside the BFT model — that is what `watcher` and `akechi`
   are for.
9. **Crypto is borrowed (§5).** The bugs that broke deployed threshold signing lived in the
   implementation of the math. `threshold-sign` hand-writes the DKG / session / resharing state
   machine and its abort handling over `frost-*`. Schnorr/EdDSA first; threshold ECDSA is borrowed or
   skipped.
10. **A TEE is defence in depth, never the root.** Every guarantee must hold with the enclave broken;
    `attest` only narrows who can run a replica.
11. **Governance is the residual human vector, on purpose.** Genesis ceremony, membership changes and
    recovery after a lost quorum are where people still decide. A slow rule change is the strongest
    attack on this design: timelock, watcher veto and public rule diffs are the answer.
12. **No personal data in the log.** Append-only plus hash-chained cannot erase. The ledger holds
    account ids, amounts and commitments; identity stays in the application layer.

### What it does not defend against

Stated in the README, not discovered by a reviewer:

- A customer deceived into authorizing a real transfer. The signature is valid and policy passes.
- A colluding full quorum. The outcome is a bounded loss and a halt, not zero.
- A wrong spec: a policy that permits a slow drain is obeyed faithfully.

### Crates

| Crate | Status | What | Learn from | Built on | Rung | h |
|---|---|---|---|---|---|---:|
| `ledger-deterministic` | ext | accounts, transfers, hold / post / void, hash-chained log, balance proofs | TigerBeetle | `wal`, `recovery`, `merkle-jmt` | P5 v0 (designed for P7) | 60 |
| `policy-engine` | new | deterministic evaluator: limits, velocity windows, allowlists; bounded evaluation cost | Cedar, OPA | consensus time | P7 v0 | 100 |
| `threshold-sign` | new | DKG, FROST signing sessions, resharing, identifiable abort (📦 `frost-*`) | ZF FROST | `p2p`, `sim` | P7 v0.5 | 120 |
| `egress-gate` | new | rail adapters, per-rail limits, the credential-binding statement of point 3; mock rail first | — | `threshold-sign` | P7 v0.5 | 80 |
| `ingress-gate` | new | quorum-attested inbound observations, holds on unconfirmed funds | — | `consensus-bft` | P7 v0.5 | 60 |
| `governance` | new | roles, quorum + timelock + veto, code-hash and policy registry, break-glass | on-chain timelock / multisig designs | `consensus-bft` | P7 v1 | 80 |
| `watcher` | new | second, independently written check of the ledger invariants; halt-only authority | N-version programming | event stream | P7 v1.5 | 120 |
| `attest` | new | reproducible build, code-hash check, quote verification (📦) | SLSA, Sigstore | `governance` registry | P7 v1.5 | 40 |
| `akechi` | new | the adversary harness below | TigerBeetle VOPR, FoundationDB, Twins, Jepsen | `sim`, P5 Byzantine suite, 📦 cargo-fuzz | grows from `sim` onward | 200 |
| `trust-kernel` | new | assembly: Intent / Query / Event API, proofs, cluster wiring | CometBFT ABCI | `consensus-bft` Tendermint profile | P7 v0 → v1 | 150 |
| | | | | | **Total** | **1010** |

**Reused untouched from the committed tree:** `concurrent`, `time`, `wal` + `recovery`, `lsm-core`,
`p2p`, `consensus-bft` (with its ABCI-style boundary — P7 is the second application on it),
`merkle-jmt`, `sim`, `runtime-thread-per-core`, and Stateright for the model check.

### `akechi` — the layer whose job is to bring the kernel down

Named for the general who was inside the walls. It is built alongside the kernel, not after it, and
it is published with it.

| Attacker | What it does | Built on |
|---|---|---|
| Fault simulation | partitions, crashes, disk corruption, clock skew, one seed | `sim` |
| Byzantine replicas | equivocation, withheld votes, forged messages, Twins | P5 Byzantine suite |
| Fuzz + differential | malformed intents and policies; kernel result vs `watcher` result | 📦 cargo-fuzz |
| Malicious signer | bad shares in DKG and signing, aborts, replays, nonce misuse | `threshold-sign` test parties |
| Insider / quorum | k approvers compromised; a signer shown one payload and asked to sign another | `governance` |
| Economic | drain kept just under velocity limits; racing the timelock | `policy-engine` |
| Supply chain | a replica started from an unregistered build | `attest` |
| Agent red team | LLM agents given the source and threat model, rewarded for an invariant violation in the simulator | all of the above |

**Invariants checked after every step of every attacker** (the same list `watcher` enforces):
conservation (entries sum to zero) · no egress without a committed authorization and t shares · hash
chain unbroken · every transfer inside policy · no rule change without quorum and elapsed timelock.

**The contract** — this table is the threat model and the acceptance test:

| Compromised | Required outcome |
|---|---|
| The whole application layer | No money leaves outside policy |
| ≤ f replicas | Safe and live |
| f+1 replicas | Halts; no loss |
| t−1 signers | Cannot sign |
| The build system | Replicas refuse the unregistered binary |
| A full quorum | Loss ≤ declared bound; watcher halts within the declared budget |

**Scorecard per run:** blast radius (money out), time to detect, time to halt. Every finding becomes
a permanent regression seed.

### Open decision

P7 against P6 v1–v1.5 after P5 (§7). Both queue behind P5 and neither blocks the other.

---

## 13. Backup track: Turso and Multigres (added 2026-12-08)

**Why it exists.** A job backup, reachable within about a year, that also feeds the tree. Nothing in
§1–§12 is removed. One thing is deferred (P3, see §7) and one rule gets a scoped exception (below).

**How the two map onto the tree**

- **Turso** (`tursodatabase/turso`, Rust rewrite of SQLite, now part of Supabase) → **P1 `ethdb`**.
  Pager, B-tree, WAL, MVCC and recovery are the same ground as P1 v1–v1.5. Read Turso's version of a
  module right before writing your own.
- **Multigres** (`multigres/multigres`, Go, Apache 2.0; consensus lives mainly in MultiOrch) →
  **P5 `perp-dex-core`** and the consensus crates. You port the consensus core to Rust yourself;
  that port is consensus-engine v0. Claude teaches and reviews, and writes none of the logic.

**Exception to the PR-track rule (§7).** §7 says no PR hunting and no good-first-issue scanning. Turso
is the one exception, because here the merged PRs are the goal, not a byproduct. It is limited to step
T2 below. From T4 on, PRs come the §7 way: from mismatches found by Turso's simulator and by
differential runs against SQLite.

### Turso ladder, in hours, up to the application

| Step | Work | Hours | Cumulative | Done when |
|---|---|---:|---:|---|
| **T0 Setup** | Check the Multiplier contract for IP / outside-work clauses. Clone, build, run unit tests, the simulator and the SQLite compatibility tests. Read `CONTRIBUTING.md` (including any rule on AI-assisted PRs) and the compatibility doc. Join the Discord. | 8 | 8 | Full test suite green locally |
| **T1 Map** | Trace one `SELECT` and one `INSERT` from parser → bytecode → B-tree cursor → pager → WAL. One page of notes per layer. | 22 | 30 | You can explain the path with no code open |
| **T2 First PRs** | 3 small merged PRs from `good first issue` / `compatibility` issues. Comment on the issue before starting. | 35 | 65 | **Gate A: 3 merged PRs** |
| **T3 Storage reading** | B-tree, pager, WAL, MVCC read in full, each paired with the matching P1 design note. | 30 | 95 | A design note per module, usable as P1 input |
| **T4 Storage PRs** | 2 medium merged PRs in storage / MVCC, sourced from simulator or differential-test failures. | 40 | 135 | **Gate B: 5 merged PRs, 2 in storage** |
| **T5 One substantial piece** | One larger contribution in an area the open role names: the Postgres compatibility layer, or reliability / testing infrastructure. | 50 | 185 | Merged, and a maintainer would recognise the name |
| **T6 Application** | CV, a short note to the maintainers, database deep-dive prep. | 15 | 200 | **Gate C: apply** |

**Gates**

- **Gate A (65 h), emergency-ready.** Thin, but you can apply if Multiplier becomes unworkable.
- **Gate B (135 h), credible.** Earliest point worth applying by choice.
- **Gate C (200 h), strong.** The planned application point.

**Decided 2026-12-08: start 2026-12-09, steady pace, no sprint.**
**Re-confirmed 2026-12-12** for the interview track (§17): Turso stays at 6 h/wk with no boost, and
Multigres still starts after Gate A.

| | Hours/week | Covers |
|---|---:|---|
| Multiplier | unchanged | the normal working day |
| Main line (§7 order) | 14 | `AsyncSemaphore` → `reclaim` → rest of `concurrent` + `time` → P4 v0–v0.5 |
| Turso | 6 | T0 → T6, in two fixed 3-hour blocks, not daily slivers |
| Multigres | 0 | until Gate A |

**Calendar at 6 h/wk from 2026-12-09** (one week off for Tết counted)

| Dates | Turso work | Cumulative |
|---|---|---:|
| 9–15 Dec 2026 | T0: contract search, clone, build, run all tests | 6 h |
| 16–22 Dec | T0 finish (contributing guide, Discord); T1 start | 12 h |
| 23 Dec – 12 Jan 2027 | T1: trace SELECT and INSERT, notes per layer | 30 h |
| 13 Jan – early Mar | T2: three small PRs, one open at a time | **65 h, Gate A ≈ early Mar 2027** |
| Mar – late May | T3 storage reading, T4 two storage PRs | **135 h, Gate B ≈ late May 2027** |
| Jun – early Aug | T5 one substantial piece, T6 application | **200 h, Gate C ≈ early Aug 2027** |

Optional boost, not taken by default: 10 Turso hours in each of the first two weeks pulls Gate A
about three weeks earlier and costs the main line 8 h. After Gate A, Turso may drop to 4 h/wk if
the main line is suffering; Gate C then moves to about Oct 2027.

**Trust level.** These are guesses on an unfamiliar codebase with no ladder behind them; the 1.5–2×
bias from §8 applies. Review latency is outside your control and is not counted. Re-estimate after T2,
when there is a real hours-per-merged-PR number.

**Cost to the main line.** 200 h is new work, about the size of P4 v0–v0.5. At 20 h/wk with 6 on
Turso, the main line runs at 14 h/wk, so every milestone in §8 lands roughly 40% later in calendar
terms until Gate C. T3 is partly P1 reading that would have been done anyway.

### Multigres ladder (hours are rough; no dates)

| Step | Work | Hours | Runs alongside |
|---|---|---:|---|
| **M0** | Enough Go to read it: goroutines, channels, context, interfaces, mapped to Rust | 10 | after Gate A |
| **M1** | Theory: Raft, Paxos, Flexible Paxos, Sugu Sougoumarane's "Consensus algorithms at scale" series | 30 | P1 |
| **M2** | Architecture: gateway, pooler, orchestrator, topology store; trace one write to durable commit | 15 | P1 |
| **M3** | MultiOrch deep dive: election, failover, split-brain; one design note per part | 50 | P2 |
| **M4** | Rust port of the consensus core, tested under `sim` | 100 | P4 v1–v1.5 |
| **M5** | Upstream issues / PRs from what M3–M4 turn up | 20 | from M3 on |

**Multigres does not start before Turso Gate A.** One outside codebase at a time until there are
merged PRs in the first.

**Weekly split after Gate A.** Main line 12 h, Turso 6 h, Multigres 2 h (M0 first); the calendar above
assumes Turso stays at 6 h until Gate C. After Gate C, Turso drops to maintenance (~2 h) and the main
line takes the hours back. Until Gate A: 14 / 6 / 0.

---

## 14. Turso component map (added 2026-12-10)

**What this is.** Every core component of `tursodatabase/turso`, mapped to the crate and rung in this
tree that covers the same ground, with the merged PRs worth replaying and the techniques this plan did
not yet name. Nothing in §1–§13 is removed. Techniques are added to existing rungs; components with no
home are listed as open decisions, not silently adopted.

**What it is built from.** The full git history at commit `c868177` (2026-12-10): 5,720 merged PRs
recovered from merge commits, with the files each one changed. Each merge commit carries the PR's
description, so the design rationale is readable offline:

```console
git log --merges --grep='Closes #968' -1      # the PR description for #968
git log --merges --first-parent -- core/storage/btree.rs   # every PR that touched the B-tree
```

Review comments and issue threads are not in git and were not read. Landmark PRs below were chosen by
title and by how much of the component they touched, not by reading every diff.

### Component → home in this tree

| Turso component | Size (Rust LOC) | Merged PRs | Since | Home in this tree | Status |
|---|---:|---:|---|---|---|
| B-tree (`core/storage/btree.rs`) | 16.7k | 443 | 2024-08 | P1 `storage-engine` btree, v1 | covered; techniques added below |
| Pager, page cache, buffer pool | 12.0k | 430 | 2024-08 | P1 `storage-engine` pager + Layer-1 `bufpool` | covered; techniques added |
| WAL and checksums | 10.9k | 265 | 2024-08 | P1 `storage-engine` wal + recovery, v1; reused by P4 v1 | covered; techniques added |
| On-disk format (`sqlite3_ondisk.rs`) | 2.8k | 232 | 2024-08 | P1 `storage-engine` page format | **not named before**; added |
| Vacuum and auto-vacuum | 3.1k | 53 | 2026-02 | P1 `storage-engine`, v2 pruning | **gap**; added |
| MVCC (`core/mvcc/`) | 34.5k | 527 | 2025-02 | P1 `storage-engine` txn, v1.5 | covered in name; techniques added |
| I/O backends (`core/io/`) | 9.3k | 197 | 2024-08 | `runtime-thread-per-core` io_uring executor, `blockio-direct` | covered; one pattern added |
| Multi-process WAL | 4.8k | 12 | 2026-04 | none | open decision |
| Encryption at rest | 2.1k | 30 | 2025-08 | none | open decision |
| Sorter, hash table, rowset | 8.5k | 119 | 2024-08 | `query-columnar` (§11) | techniques added |
| Optimizer | 22.5k | 382 | 2024-08 | `query-columnar` / `kv-range` (§11) | **gap**; open decision |
| Bytecode VM (`core/vdbe/`) | 47k | 1,292 | 2024-08 | none; sibling of P2's interpreter loop | read only |
| Translation (SQL → bytecode) | 98k | 1,646 | 2024-08 | none | read only |
| SQL parser | 16.9k | 243 | 2024-11 | none | read only |
| Simulator | 17.9k | 242 | 2024-08 | Layer-1 `sim` | covered; techniques added |
| Whopper (concurrent simulator) | 15.3k | 100 | 2025-09 | `sim` → P5 VOPR | covered; techniques added |
| Differential oracle and fuzzers | 40k | 240 | 2025-02 | §5 differential tests against `alloy-*` | covered; techniques added |
| TLA+ specifications | small | 2 | 2026-03 | P5 `model-check` | covered |
| Sync and CDC | 31.6k | 159 | 2025-07 | `log-distributed`, `replication-chain` (loosely) | read only |
| Incremental views (DBSP) | 11.4k | 198 | 2025-08 | none | read only |
| Index methods, full-text, vector | 12.6k | 113 | 2025-02 | `vector-index` (standalone, §11) | read only |
| JSON, extensions | 13.5k | 268 | 2024-08 | none | skip |
| Postgres frontend | 146k | 444 | 2026-07 | none | read only; matters for the Turso application |

Activity by half-year shows where the engine is still moving: MVCC went 9 → 134 → 189 → 195 merged PRs
from 2025H1 to 2026H2; the B-tree peaked in 2025H2 (167) and is now maintenance (86); the optimizer is
still accelerating (55 → 105 → 149).

### Replay lists — the PRs to read, in order

Read each list right before the rung it feeds. For each PR: read the description, then the diff, then
write the same mechanism in your own crate without looking.

**B-tree → P1 v1**

| PR | Date | What it introduces |
|---|---|---|
| #322 | 2024-09 | Overflow pages |
| #968 | 2025-02 | The SQLite balancing algorithm |
| #1147 | 2025-03 | Balancing after delete |
| #1176 | 2025-03 | Immutable record |
| #1476 | 2025-05 | Offset-based payload access across overflow pages |
| #2108, #2163, #2243 | 2025-07 | Interior-cell replacement at depth ≥ 3; parent overflow during balance — the bugs a first implementation has |
| #2411 | 2025-08 | Fast `defragment_page` |
| #2468, #2466, #2638 | 2025-08 | Write / delete / balance state machines cleaned up |
| #2510, #2509 | 2025-08 | `find_free_cell` and `free_cell_range` rewritten |
| #3041 | 2025-09 | `balance_quick` |
| #13013 | 2026-12 | Runtime-checked specs for B-tree, WAL and MVCC |

**Pager, cache, buffer pool → P1 v1 and `bufpool`**

| PR | Date | What it introduces |
|---|---|---|
| #1966 | 2025-07 | Asynchronous header access |
| #2420, #2419 | 2025-08 | Arena-backed buffer pool with a page bitmap, for fixed io_uring buffers and coalescing |
| #3792 | 2025-10 | Statement-level rollback through anonymous savepoints |
| #4211, #4341 | 2025-12 | Cache spilling |
| #5206 | 2026-02 | Named savepoints |
| #6626, #6671 | 2026-04 | Savepoint rollback under deterministic simulation; cache invalidation bug |

**WAL → P1 v1**

| PR | Date | What it introduces |
|---|---|---|
| #1184 | 2025-03 | WAL frame checksums |
| #1765 | 2025-06 | `wal_checkpoint` modes |
| #2521 | 2025-08 | Full checkpoint mode |
| #4436 | 2026-03 | TLA+ specification of WAL-mode transactions |
| #6049, #6236, #6538 | 2026-03 | Multi-process access: preparation, first version, Windows port |
| #8944 | 2026-09 | Group commit on by default (MVCC) |

**MVCC → P1 v1.5**

| PR | Date | What it introduces |
|---|---|---|
| #896 | 2025-02 | MVCC imported into the tree |
| #2429, #2446, #2642, #2672 | 2025-08 | Seek, exists, schema change, first working path |
| #3244, #3263 | 2025-09 | Blocking checkpoint |
| #4002 | 2025-11 | Row id as integer or record |
| #4067 | 2025-12 | Logical-log recovery and checkpointing for indexes |
| #4524 | 2026-01 | Savepoints in MVCC |
| #5109 | 2026-02 | Crash-recovery semantics defined; logical log rewritten |
| #5328 | 2026-02 | Hekaton commit-dependency tracking |
| #7583 | 2026-07 | Passive checkpoint |
| #7482, #7512, #7517 | 2026-06 | Allocator-generic store, fallible inserts, out-of-memory fault injector |

**I/O → `runtime-thread-per-core`, `blockio-direct`**

| PR | Date | What it introduces |
|---|---|---|
| #301, #307 | 2024-08 | Randomness and time behind the I/O trait, for deterministic simulation |
| #557, #922 | 2024-12 | io_uring: SQPOLL, static array for pending operations |
| #2348 | 2025-08 | State machines ahead of the completions refactor |
| #3560, #3703 | 2025-10 | Completion groups replace ad-hoc yielding |
| #4764 | 2026-01 | `fullfsync` on macOS |

**Deterministic simulation → `sim`**

| PR | Date | What it introduces |
|---|---|---|
| #623 | 2025-01 | Counterexample minimisation |
| #793, #973 | 2025-02 | Properties, including NoREC |
| #1276 | 2025-04 | Bug database |
| #1263 | 2025-04 | Deterministic clock |
| #1770, #1943 | 2025-06 | I/O latency injection |
| #2985 | 2025-09 | Whopper: deterministic simulation with concurrency |
| #5605 | 2026-02 | Elle checker, rw-register model, chaotic workloads |
| #5992 | 2026-03 | Yield injection at safe resumable boundaries |
| #7165 | 2026-06 | Recovery-heavy profile |
| #8513 | 2026-09 | Power loss |
| #11506 | 2026-11 | Swarm testing in CI |

**Query execution → `query-columnar`**

| PR | Date | What it introduces |
|---|---|---|
| #2128 | 2025-07 | External sorting |
| #3938 | 2025-11 | Rowset |
| #4072, #4063 | 2025-12 | Bloom filter; hash joins |
| #5981 | 2026-03 | Grace hash join for disk spilling |
| #1462 | 2025-05 | Optimizer restructured for join reordering |
| #4141, #4175 | 2025-12 | `ANALYZE`; greedy join ordering above 12 tables |
| #4958 | 2026-02 | Multi-index scan |

### Techniques added to the index (§6 rule: every technique has a home)

| Technique | Lives in | Turso reference |
|---|---|---|
| Slotted page: header, cell-pointer array, cell content growing backwards | `storage-engine` page format, P1 v1 | `sqlite3_ondisk.rs` |
| Varint and self-describing record format | `storage-engine` page format, P1 v1 | `read_varint`, #1176 |
| Overflow pages for large payloads | `storage-engine` btree, P1 v1 | #322, #1476 |
| Three-sibling balance, `balance_quick`, balance after delete | `storage-engine` btree, P1 v1 | #968, #3041, #1147 |
| Freelist, in-page free blocks, defragmentation | `storage-engine` pager + btree, P1 v1 | #2411, #2510 |
| WAL frame checksums and salts; commit marked on the last frame | `storage-engine` wal, P1 v1 | #1184 |
| Reader snapshots by read mark; frame lookup before the main file | `storage-engine` wal, P1 v1 | `wal.rs` |
| Checkpoint modes: passive, full, restart, truncate | `storage-engine` recovery, P1 v1 | #1765, #2521 |
| Savepoints: statement-level and named, with a sub-journal | `storage-engine` txn, P1 v1.5 | #3792, #5206 |
| Cache spilling of dirty pages before commit | `bufpool`, P1 v1 | #4211 |
| Arena buffer pool with bitmap, for registered io_uring buffers | `bufpool` + `blockio-direct` | #2419 |
| Non-blocking storage: re-entrant state machines returning `Done` or `IO` | `storage-engine` + `runtime-thread-per-core` | `IOResult`, #3560 |
| Hekaton-style MVCC: version chains, commit dependencies, logical log, blocking and passive checkpoint | `storage-engine` txn, P1 v1.5 | #5328, #5109, #7583 |
| Vacuum and auto-vacuum with pointer-map pages | `storage-engine`, P1 v2 pruning | `vacuum.rs` |
| Counterexample minimisation; bug database | `sim` | #623, #1276 |
| Oracles: differential, NoREC, double-check | `sim` + §5 differential tests | #973 |
| Fault classes: I/O latency, power loss, out-of-memory by allocation site, yield injection | `sim` (and `akechi` hooks, §12) | #1943, #8513, #7517, #5992 |
| Swarm testing; Elle history checking | `sim` → P5 VOPR | #11506, #5605 |
| Runtime-checked specifications inside the engine | `storage-engine`, P5 | #13013 |
| External merge sort; hash join with Grace spilling; rowset | `query-columnar` | #2128, #5981, #3938 |

Cost: these ride rungs that already exist, mostly P1 v1–v1.5 and `sim`. No hours are added to §8 here;
when the P1 v1 ladder is written, each row above becomes a step or an explicit "not ported" entry, the
way `plan/reclaim_ladder.md` treats the SMR inventory.

### Open decisions

1. **A SQL layer.** The parser, translation, bytecode VM and optimizer are 60% of Turso's engine code
   and have no home here. Default: read only, as far as Turso contributions need. A home would be a
   new product root or a large extension of `kv-range`; decide when P1 v1 lands, not now.
2. **Multi-process WAL.** No product in this tree shares one file between processes. Default: read
   only; it is where Turso's open data-loss bugs cluster, so it matters for contributions.
3. **Encryption at rest.** Closest consumer is P7. Default: defer to §12.
4. **Incremental views (DBSP).** No home. Default: skip.

### Amendments to §13 from the contribution analysis (2026-12-10)

Source: the "Turso contribution landscape" report of the same date, built from all 8,592 PRs and all
1,767 open issues.

- **Main lane is storage and I/O correctness**, not bytecode-VM performance. Outside PRs merge at 47%
  in storage; an automated pipeline lands CPU optimizations daily.
- **T1 weights the `INSERT`, commit, WAL and checkpoint path** above the `SELECT` path.
- **T2 is not good-first-issue hunting.** First-PR candidates are small storage or I/O behaviours with
  a SQLite reference (#12713, #12738, #12951) or a missing method on the Rust binding's `Connection`.
- **Gate A needs six to eight opened PRs, not three.** First PRs from new contributors merge 22% of
  the time; after one merge the rate is 67%.
- **T4 theme:** durability of a new database (#12940, #12939, #12651), or auto-vacuum (#12930, #12823,
  #12952).
- **T5 candidates:** WAL replay with checksums (#2533), out-of-disk simulation (#2662), page-modification
  safety property (#4240).

---

## 15. Multigres component map (added 2026-12-10)

**What this is.** The same treatment as §14, for `multigres/multigres` (Go, Apache 2.0): which parts
map to this tree, what to read in what order, what the Rust port covers, and how the Multigres ladder
in §13 changes. Built from the full git history (1,461 commits, 1,688 PRs) and all 41 open issues as
of 2026-12-10. Detail and numbers: the "Multigres contribution landscape" report of the same date.

### Component → home in this tree

| Multigres component | Source / test lines | Home in this tree | Status |
|---|---:|---|---|
| `go/common/consensus` — proposals, revocation, durability policies, WAL comparison | 2.9k / 7.4k | `consensus-vsr`, `consensus-bft` (P5); `governance` (P7) | **port** |
| `go/services/multiorch/consensus` — rule-change coordinator, leader fitness | ~1.4k | `consensus-vsr` view change / reconfiguration | **port** |
| `go/services/multiorch/recovery` — analyzers and actions loop | ~6k | P5 cluster assembly; `watcher` (P7) | read; borrow the pattern |
| `go/common/topoclient` — cluster metadata in etcd | 11.3k / 10.6k | none (P5 keeps membership in its own log) | read only |
| `multipooler` — per-Postgres agent | 60.2k / 76.5k | none | read as far as a bug needs |
| `multigateway`, wire protocol, SQL parser | 174k / 80k | none | skip |
| End-to-end tests | 25.9k / 66.1k | `sim` (as the thing `sim` replaces) | read for scenarios |

### Reading order (replaces the content of M1–M3 in §13)

1. `docs/ha/consensus-overview.md` — rules, cohorts, rogue cohorts, the preservation invariant
2. `docs/ha/state-model.md` — rule numbers and ordering, the revocation promise, positions
3. `docs/ha/rule-change.md` — recruit, promote, set primary, the durability checkpoint
4. `docs/ha/recovery.md`, `docs/ha/propagation.md`, then `docs/ha/decision-log/` (four entries)
5. `go/common/consensus/`: `durability.go` → `policy_at_least_n.go`, `policy_multi_cell.go` →
   `compare.go` → `revocation.go` → `outgoing_rule.go` → `proposals.go`, each with its `_test.go`
6. `go/services/multiorch/consensus/`: `rule_change.go` → `coordinator.go` → `leader_fitness.go`
7. Recent history, newest design first: #1659 (rank by WAL held), #1658 (freeze a stuck proposal's
   cohort), #1595 (refuse a revocation that weakens a stored promise), #1577 (recruit the incoming
   cohort while revoking), #1455 (detect a stuck leader by quorum-commit watermark), #813 (merge
   quorum rule into durability policy), #780 (the consensus messages)

Sugu Sougoumarane's "Consensus algorithms at scale" series stays as background before step 1.

### Port scope (M4)

Port steps 5 and 6 only: about 4.3k lines of Go. At this plan's 25–30 h/KLOC that is 110–130 h, so
M4's 100 h stands as a floor. The Go tests (7.4k lines for the package) are the acceptance suite: port
the table-driven cases first, then run both implementations on generated inputs and diff the outputs.
Every difference is your bug, a spec ambiguity, or their bug — the §7 sourcing rule, applied to
Multigres.

### Techniques added to the index (§6 rule)

| Technique | Lives in | Multigres reference |
|---|---|---|
| Rule = cohort + quorum policy; a rule change is a transaction in the log | `consensus-vsr` reconfiguration; `governance` (P7) | `docs/ha/state-model.md` |
| Revocation promise; safety stated as "no rogue cohort survives a rule change" | `consensus-vsr` view change; `consensus-bft` | `revocation.go`, `docs/ha/rule-change.md` |
| Failover and membership change as one operation | `consensus-vsr` | `rule_change.go` |
| Pluggable durability policies (at least N; multi-cell) | P5 cluster configuration | `policy_*.go` |
| Total order over diverged logs: term, then position | `consensus-vsr` log selection | `compare.go` |
| Externally certified revocation for bootstrap and operator override | P5 bootstrap; `governance` (P7) | `rule_change_certified.go` |
| Stuck-leader detection by quorum-commit watermark | P5 liveness | #1455 |
| Consensus as a pure package with no I/O | structure of `consensus-*`; `sim`; `model-check` | `go/common/consensus` |
| Recovery as analyzers → idempotent actions | P5 cluster assembly; `watcher` (P7) | `multiorch/recovery` |
| Decision log: one dated file per design decision | `notes/` | `docs/ha/decision-log` |

No hours are added to §8. These ride P5 v1 (VSR + VOPR) and P7; the port itself is §13's M4.

### Amendments to §13's Multigres ladder

- **Multigres is a learning source first, a contribution target second.** 26 of 1,225 merged PRs came
  from outside the team, and no outside contributor has a second merged PR. Of 32 outside PRs opened
  since June 2026, 20 are still waiting. No gate in this plan depends on a merged Multigres PR.
- **M5 is reports before fixes.** Reproduce an open failover issue with a failing end-to-end test and
  post it; ask before writing a fix. Candidates: #1728 (logins rejected when the primary crashes),
  #567 and #532 (filed by the project head), #1734 (detection path outlasts the gateway buffer).
- **PR mechanics:** conventional-commit title, DCO sign-off (`git commit -s`), 100% coverage of the
  change, an integration test, and an RFC issue first for anything beyond a minor fix.
- **Avoid** gateway compatibility and parser fixes; several outside PRs already wait on the same issues.
- **M0 (reading Go) is unchanged**, and still starts after Turso Gate A.

---

## 16. P6 direction: engine → result → product (added 2026-12-12)

> Nothing is removed. §2's P6 ladder, §10's gates and §11's crates all stand. This section records
> the decision of 2026-12-12 and adds only what those sections did not have.

**Decision.** The long-run use of P6 is a product (founder horizon ~2033), so the aim is to be able to
build the whole inference serving stack alone. The edge is the **system around the kernel** — memory,
scheduling, tail latency — not kernel math. FlashAttention is the model for the kind of result to aim
at: the same attention, rearranged to respect the memory hierarchy. That is `bufpool` thinking applied
to a GPU.

**Out of scope, on purpose:** training (autograd, tensor compiler, distributed training). §10's
language rule stands. A training root would be about the size of P5; it is not scheduled.

### Where the depth goes

The P6 hours in §11 are unchanged. This is the priority order when hours slip:

| Priority | Crates | Why |
|---|---|---|
| Protect | `kv-paged`, `prefix-cache`, `kv-tier`, `serve-sched` | The edge. Storage-engine and matching-engine skills transfer directly; this is where a new result can come from |
| Build once, cap it | `tensor-core`, `tokenizer-bpe`, `gpu-backend` | Needed to own the whole path and to measure honestly. Not where the result will come from |
| Keep thin | `serve-api` (new, below) | Plumbing on `backpressure` |
| Last | `kv-transfer`, `route-kv-aware`, `cluster-sched` | Multi-node; only after the single-node result |

### Additions

| Crate / item | Status | Adds | Learn from | Built on | Rung | h |
|---|---|---|---|---|---|---:|
| `serve-api` | new | OpenAI-compatible HTTP endpoint, token streaming, incremental detokenize, sampler (temperature, top-p, constrained output) | vLLM, SGLang, llama.cpp server | `backpressure`, `serve-sched`, runtime | P6 v0.5 | 40 |
| `gpu-backend` | ext | The one fused attention kernel is taken through three revisions, following the FlashAttention 1 → 2 → 3 papers; each revision ends with a measured comparison against the reference. Still one kernel — §11's "left out" line stands | flash-attention; CS336 A2 is the Python-side drill | P6 | P6 v1 | +80 |
| `latency-lab` | ext | Machine tuning as a written checklist: `isolcpus` / `nohz_full`, CPU and IRQ affinity, TLB and page-fault accounting, off-CPU and scheduler-latency tracing with eBPF, flamegraphs | Brendan Gregg's methods, DPDK tuning guides | every bar-(c) bench | P4 v1.5 | +30 |
| P6 result gate | new | See below | — | all of P6 v1 | P6 v1.2 | 60 |
| | | | | | **Scheduled total** | **≈210** |

**OS-kernel knowledge already has owners** — this is the check that nothing is missing, not new work:
hugepages and NUMA → `bufpool`; io_uring → `runtime-thread-per-core`; O_DIRECT and NVMe →
`blockio-direct`; XDP / eBPF steering → `marketdata-kernelbypass`; `perf`, rdtsc, coordinated omission
→ `latency-lab`. The `latency-lab` row above fills the one gap: tuning and tracing the machine itself.

### The public form of "measured, not asserted"

§0 rule 4 and the step ritual (§6) already require measurement. One addition, at **product** level,
not step level: when a product root reaches v1, it publishes

1. a benchmark anyone can rerun,
2. flamegraphs, and
3. a written bottleneck analysis — where the time went, and why.

This goes on the newsletter. Finding the bottleneck is the skill; the post is the proof.

### P6 v1.2 — the result gate

P6 v1 means the engine works. P6 is not **done** until:

- one result beats vLLM or SGLang on a public, reproducible benchmark, in one narrow niche; and
- the idea is offered upstream — the PR track (§7) gets P6 targets: **vLLM, SGLang, LMCache**, same
  quota of 2–3 merged PRs; and
- the write-up is published.

**Niche, in order of preference:**

1. **KV cache as a storage-engine problem** — tiering, eviction, prefix sharing (`kv-tier`,
   `prefix-cache`, on `cache-tiered`).
2. **p99 time-to-first-token under multi-tenant load** — admission, preemption, fairness
   (`serve-sched`). The matching-engine habit of optimising the tail, where most serving work
   optimises throughput.

**Before opening P6 v1:** re-survey vLLM, SGLang, LMCache and Dynamo. The 2026-11 map will be stale. If
niche 1 is taken, go to niche 2.

### Product rungs — backlog after P6 v1.2

Not scheduled; drawn from when a product idea exists. Hours are guesses.

| Rung | What | Reuses | h |
|---|---|---|---:|
| p1 | Tenant isolation: per-tenant limits, no cache leakage across tenants | `serve-sched`, `kv-paged`, `prefix-cache` | 60 |
| p2 | Metering and billing: tokens and GPU-seconds per tenant, exact | `ledger-deterministic`; the quote-to-cash background | 60 |
| p3 | Reliability: zero-downtime deploy, monitoring, failover | P5 cluster assembly, `watcher` pattern | 80 |
| p4 | GPU economics: utilisation, autoscaling, **cost per token as a tracked benchmark** | `cluster-sched`, rented GPUs | 40 |
| p5 | Security: protect weights and prompts | P7 `attest`, `egress-gate` | 40 |
| | | **Backlog total** | **≈280** |

Beside the plan, keep a running list of customer problems seen first-hand (payments integration, the
trust kernel). The engine is a tool; a company is built on the problem list.

### Hours

≈210 h scheduled and ≈280 h backlog. **Not added to §8**; same softness as §11.

### Open decisions

1. GPU hardware: rented by the hour, or a local card.
2. The open-weights model that all P6 benchmarks standardise on.
3. Whether a training root is ever added.

---

## 17. Interview track: Supabase and Keyrock (added 2026-12-12)

**Goal.** Be able to interview at **Supabase** and **Keyrock** as early as the plan allows, without
changing §7's order (kept by choice on 2026-12-12) and with P4 v0.5 still the first public
deliverable. One step is added: `feed-handler` v0 right after P4 v0.5. Everything else is already in
the plan; this section says which existing work each interview leans on.

### Supabase: through Turso and Multigres

Turso (now part of Supabase) and Multigres (Supabase's own Postgres HA / sharding project) **are**
the Supabase path; the route is §13, with the lanes and candidates in §14 and §15.

| What they look for | Evidence in this plan | Where |
|---|---|---|
| Merged work in their own code | Turso Gate A (first merges: Rust bindings or storage/I/O, #12713, #12738, #12951), then Gate B (storage/I/O fixes, durability theme #12940 / #12939 / #12651) | §13 T2–T4, §14 |
| One piece that carries your name | WAL replay with checksums (#2533), or simulator work (#2662, #4240) | §13 T5, §14 |
| Postgres compatibility (the role Turso names) | one small missing function, only after a record elsewhere | §14 "A caution on Postgres" |
| Consensus / HA depth | failover-bug reproductions with a failing end-to-end test (#1728, #1734, …); the consensus-core port to Rust | §13 M3–M5, §15 |
| Systems judgment in writing | the `reclaim` blog series (design decisions, loom/Miri evidence) | `plan/blog/reclaim` |

**Dates (6 h/wk, as decided):** Gate A ≈ early Mar 2027, **Gate B ≈ late May 2027 (earliest point
worth applying)**, Gate C ≈ early Aug 2027. Multigres from Gate A at 2 h/wk; it is for learning and
reports, not merge count.

### Keyrock: the matching engine plus live connectivity

Keyrock is a market maker that trades on 80+ exchanges in Rust. The posting (Rust Engineer —
Trading Systems, senior) asks for low-latency concurrent Rust, Tokio, exchange connectivity
(WebSocket / FIX / REST) and market data, and Linux performance work.

| What they look for | Evidence in this plan | Where |
|---|---|---|
| Low-latency, allocation-free order handling | **P4 v0.5**: sub-µs, zero-alloc apply loop, published bench | §2, §7 |
| Exchange connectivity and market data, on Tokio | **`feed-handler` v0** (below) | this section |
| Concurrency you can prove | SeqLock, MPMC ring, `reclaim`, each with loom / Miri evidence and a blog series | §9, `plan/blog/` |
| Linux latency work | `latency-lab` basics as P4's benches need them; the full machine-tuning checklist is P4 v1.5 (§16) | §11, §16 |

**`feed-handler` v0 (new step, ~50 h, right after P4 v0.5):**

| Piece | h |
|---|---:|
| Tokio + WebSocket client to one real exchange: reconnect, heartbeats, sequence-gap detection and recovery from a snapshot | 20–25 |
| Feed it into P4's book (snapshot + deltas); check the book against the exchange's own | 10–15 |
| Measure feed-to-book latency p50 / p99 on real traffic (not loopback); publish one blog post with the numbers | 10 |

Tokio here is a dated exception (§5): Keyrock asks for it, and it is the venue client, not the book.
The book and the v1.5 kernel-bypass path stay on the hand-written runtime. `feed-handler` v1.5 (L3
from ITCH, A/B arbitration) is unchanged in §11.

**Not covered by the plan:** production trading operations and AWS. Say so in the interview; do not
build around it.

**Location.** The posting is open to European time zones only. Ask Keyrock directly whether UTC+7
works, or watch their Singapore hub for an APAC role. Hours do not fix this; one email does.

**Dates (main line 14 h/wk, §7 order kept):** about 200–240 h of main-line work comes before P4
(the rest of C4, `reclaim` C5–C11 with benches and the crossbeam steps, then the rest of `concurrent`
+ `time`); P4 v0–v0.5 is 180 h; `feed-handler` v0 is ~50 h. As planned: P4 v0.5 ≈ Jul 2027 and
**Keyrock-ready ≈ Aug 2027**. With the 1.5–1.75× bias C4 showed (§8), late 2027 to early 2028.
Re-estimate when `reclaim` closes.

### Order of the two, in one line

Supabase is reachable first (Gate B ≈ late May 2027, on the 6 h/wk track that already runs); Keyrock
follows the main line (≈ Aug 2027 planned, later with the usual overrun).
