# Native engine against Snap Pea

**Result:** with random schedules, the native engine (`tsp check --engine native`) costs
**0.67× Snap Pea per schedule** (median over 8 tests; range 0.42–0.74×), after the
optimizations below. It is faster on every test, by the most on the small tutorials. It finds the same
bugs in about the same number of schedules. Neither engine finds the unreliable-Raft bug
with random schedules in 20 × 20,000 tries; Snap Pea's default `auto` strategy does.

So a native interpreter is a modest speedup, not a large one. What the engine buys is control over
search. **With PCT added, it finds the Raft bug on every seed**, in about the time Snap
Pea's portfolio takes (see [Search strategies](#search-strategies)).

## Setup

- Harness: `crates/tsp-compiler/examples/native_bench.rs`. Both engines check the same
  lowered model: Snap Pea through the generated P (the calls `tsp check` makes, JSON
  traces off), native through the IR. Random strategy, **one worker**.
- Machine: Apple M1 Pro (10 cores), 32 GB, rustc 1.100.1, release build, mimalloc.
- Steps differ between engines: a Snap Pea step is a scheduling point (create, send,
  receive); a native step runs a whole handler, or makes one send, announce or create
  seen. Per-schedule cost is the comparable number; ns / step is shown for reference.

To reproduce (about 8 minutes):

```bash
cargo run --release --example native_bench -- --seeds 20 --schedules 2000 --bug-cap 20000 \
  --only throughput   # or bugs; search (about 15 minutes) used --seeds 5
```

## Checking cost

Random strategy, one worker, seeds 1–5, 2000 schedules per seed; medians over seeds.

| Test | Engine | ms | µs / schedule | steps / schedule | ns / step |
|---|---|---|---|---|---|
| tcSingleClientNoFailure | Snap Pea | 76 | 37.8 | 153 | 248 |
|  | native | 34 | 17.1 | 132 | 130 |
| tcMultipleClients | Snap Pea | 91 | 45.6 | 131 | 350 |
|  | native | 50 | 25.2 | 116 | 217 |
| tcCrazyUserUsingCoffeeMachine | Snap Pea | 16 | 8.0 | 35 | 229 |
|  | native | 7 | 3.3 | 30 | 112 |
| oneClientOneServerReliable | Snap Pea | 117 | 58.7 | 140 | 420 |
|  | native | 76 | 38.2 | 151 | 254 |
| threeClientsOneServerReliable | Snap Pea | 328 | 163.9 | 410 | 400 |
|  | native | 229 | 114.6 | 473 | 242 |
| oneClientThreeServersReliable | Snap Pea | 644 | 321.8 | 630 | 510 |
|  | native | 455 | 227.3 | 613 | 369 |
| twoClientsThreeServersReliable | Snap Pea | 1425 | 712.5 | 1454 | 488 |
|  | native | 995 | 497.4 | 1375 | 362 |
| oneClientFiveServersReliable | Snap Pea | 2166 | 1082.8 | 1679 | 640 |
|  | native | 1611 | 805.3 | 1553 | 517 |

native / Snap Pea per schedule: median 0.67× (range 0.42–0.74×)

Before the optimizations below, the same run gave 0.98× (range 0.54–1.27×), with
`oneClientFiveServersReliable` at 1,381 µs per schedule; it is now 805.

### Optimizations

Measured on `oneClientFiveServersReliable` (µs per schedule, 3 seeds × 1,000):

| Change | µs / schedule |
|---|---|
| Baseline | 1,373 |
| Read places (`v.log[i]`, `m.get(k)`, sizes, `in`, comparisons) by reference instead of cloning each container on the way; reuse frames; cache whether a machine's queue has an event it can take | 1,109 |
| Assign to a plain local or var without building a path | 1,063 |
| Recompute only the machines a step can affect (the one that ran, an event's target, a new machine) instead of every machine | 1,026 |
| Compile each body to closures once per check (`compile.rs`) instead of walking the tree, with closures specialized for stored-value reads, comparisons against constants, and plain assignments | 815 |

Closures gave about 1.25× over the tuned tree-walker, less than the 1.5–2× hoped for:
Rust's `match` dispatch was already cheap, and the remaining time is spread over the
closures, scheduling, and copying and comparing values, with no single hot spot. Every
change kept the schedules identical: each seed finds the same bug at the same schedule.

## Bug finding

Random strategy, one worker, seeds 1–20, at most 20000 schedules per seed. Medians over the seeds that found the bug.

| Test | Engine | found | schedules to bug | ms to bug |
|---|---|---|---|---|
| tcMultipleClientsNoFailure | Snap Pea | 20/20 | 371 | 32.7 |
|  | native | 20/20 | 428 | 26.8 |
| tcAbstractServer | Snap Pea | 20/20 | 8 | 0.1 |
|  | native | 20/20 | 4 | 0.0 |
| tcSaneUserUsingCoffeeMachine | Snap Pea | 20/20 | 2 | 0.0 |
|  | native | 20/20 | 1 | 0.0 |
| oneClientThreeServersUnreliable | Snap Pea | 0/20 | – | – |
|  | native | 0/20 | – | – |

[exited with code 0]

The injected client/server and espresso faults fail within a few schedules on both
engines, so their medians are noise. 2PC's bug takes a few hundred schedules on both; the
native engine gets there sooner in wall time because its schedules are cheaper.

## Where the time goes

A 4-second `sample` of `oneClientFiveServersReliable` (native):

- About half: the tree-walking interpreter itself (`eval` 33%, `stmt` 16%).
- About a quarter: values, mostly dropping, comparing (`BTreeMap` keys, `==`), cloning and
  allocating them.
- About 9%: finding enabled machines, which rescans every machine's queue each step.

These are ordinary interpreter costs. The obvious levers are evaluating places by reference
instead of cloning `Rc`s, keeping the enabled set incrementally, and compiling expressions
to closures or bytecode. None changes the conclusion above: a faster interpreter doesn't
find the Raft bug; a better search does.

## Search strategies

PCT (probabilistic concurrency testing) gives machines random priorities, always runs the
highest enabled one, and at *depth* random steps drops the running machine to the lowest
priority. It is unfair, so its schedules use the unfair step bound (a tenth of the fair
one) and skip the liveness temperature check. The native engine's `--strategy pct` uses
depth 10, as Snap Pea's does; `auto` runs a random schedule, then PCT at 10, then at 20,
in turn. Change points fall among the first *n* steps, *n* estimated from 8 random
schedules of the same seed, so every schedule replays from its index.

One worker, seeds 1–5, at most 20000 schedules per seed. Medians over the seeds that found the bug.

| Test | Engine | Strategy | found | schedules to bug | ms to bug |
|---|---|---|---|---|---|
| tcMultipleClientsWithFailure | Snap Pea | auto | 5/5 | 5 | 37.2 |
|  | Snap Pea | pct 10 | 5/5 | 1588 | 125.3 |
|  | native | auto | 5/5 | 1214 | 56.9 |
|  | native | pct 1 | 5/5 | 10585 | 473.8 |
|  | native | pct 3 | 5/5 | 3290 | 150.1 |
|  | native | pct 10 | 5/5 | 979 | 46.0 |
|  | native | pct 20 | 5/5 | 595 | 28.3 |
| oneClientThreeServersUnreliable | Snap Pea | auto | 5/5 | 207 | 288.6 |
|  | Snap Pea | pct 10 | 5/5 | 796 | 693.1 |
|  | native | auto | 5/5 | 2148 | 1208.1 |
|  | native | pct 1 | 0/5 | – | – |
|  | native | pct 3 | 3/5 | 14772 | 12086.4 |
|  | native | pct 10 | 5/5 | 295 | 150.0 |
|  | native | pct 20 | 5/5 | 1478 | 537.1 |
| oneClientFiveServersUnreliable | Snap Pea | auto | 5/5 | 262 | 661.0 |
|  | Snap Pea | pct 10 | 5/5 | 519 | 642.0 |
|  | native | auto | 5/5 | 1092 | 1482.6 |
|  | native | pct 1 | 0/5 | – | – |
|  | native | pct 3 | 2/5 | 3532 | 5714.3 |
|  | native | pct 10 | 5/5 | 611 | 644.2 |
|  | native | pct 20 | 5/5 | 238 | 204.1 |
| twoClientsThreeServersUnreliable | Snap Pea | auto | 5/5 | 564 | 1132.3 |
|  | Snap Pea | pct 10 | 5/5 | 1214 | 1540.5 |
|  | native | auto | 5/5 | 452 | 621.4 |
|  | native | pct 1 | 0/5 | – | – |
|  | native | pct 3 | 1/5 | 3042 | 5232.7 |
|  | native | pct 10 | 5/5 | 843 | 1021.2 |
|  | native | pct 20 | 5/5 | 138 | 128.4 |

- Random schedules never find the Raft bug (0 of 20 seeds above). PCT at depth 10 finds
  it on every seed, in about as many schedules as Snap Pea's PCT at depth 10, in less
  time. Depth 20 is faster still on two of the three tests.
- Depths 1 and 3 are too shallow: the bug needs several orderings forced at once.
- These `auto` rows are from the first mix (random, then depths 3, 10 and 20). Dropping
  depth 3, the current mix finds the bug on every seed (1–5) with these medians:

| Test | Snap Pea auto: schedules, ms | native auto: schedules, ms |
|---|---|---|
| oneClientThreeServersUnreliable | 207, 289 | 710, 270 |
| oneClientFiveServersUnreliable | 262, 661 | 561, 498 |
| twoClientsThreeServersUnreliable | 564, 1,132 | 686, 493 |

(Native: with skewed choices and after the optimizations; the skew changed which
schedules run, so these differ from the PCT-only rows above.)

- In 2PC with failures, both engines' PCT find the read/write assertion; Snap Pea's
  portfolio finds it in 5 schedules.

## Skewed choices, and why not cycle detection

Snap Pea's `auto` finds the failure detector's liveness bug without a cycle. A timer that
fires on `choose(10) === 0` goes about 16,000 rounds without firing until the spec has been
hot past the temperature bound. That happens because its portfolio skews each schedule's
random choices toward low or high values. Under a high skew, `choose(10)` almost never
returns 0. The native `auto` now does the same: each schedule leans low or high, in turn.
With it, the native engine reproduces every tutorial result: the failure detector's
liveness bug, 2PC-with-failure's liveness bug in `Progress`, and client/server's liveness
bug. `TSP_TEST_ENGINE=native cargo test --test tutorials` passes in 2.3 s, against 6.4 s
on Snap Pea.

Cycle detection (hash the whole state after each step; a fair return to an earlier state
with a spec hot throughout is a liveness bug) was built and dropped:

- It found nothing here. The failure detector's loop is not fair: its timer never takes
  the firing value, and Snap Pea's own cycle check rejects such loops too. The retry
  model's endless loop never repeats a state, because a drop counter keeps growing.
- Hashing the state every step made Raft checking about 5× slower (5.9 s against 1.2 s for
  1,000 schedules).

It would pay off with exhaustive search, where Snap Pea uses it, not with sampling.
