# Native engine against Snap Pea

**Result:** with random schedules, the native engine (`tsp check --engine native`) costs
**0.98× Snap Pea per schedule** (median over 8 tests; range 0.54–1.27×). It is faster on
the small tutorials and up to 1.27× slower on the larger Raft clusters. It finds the same
bugs in about the same number of schedules. Neither engine finds the unreliable-Raft bug
with random schedules in 20 × 20,000 tries; Snap Pea's default `auto` strategy does.

So a native interpreter is not, by itself, a speedup. What the engine buys is control:
new search strategies (PCT, exhaustive search with state hashing) can be built on it
without going through P.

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
cargo run --release --example native_bench -- --seeds 20 --schedules 2000 --bug-cap 20000
```

## Checking cost

Random strategy, one worker, seeds 1–5, 2000 schedules per seed; medians over seeds.

| Test | Engine | ms | µs / schedule | steps / schedule | ns / step |
|---|---|---|---|---|---|
| tcSingleClientNoFailure | Snap Pea | 78 | 38.8 | 153 | 254 |
|  | native | 50 | 25.0 | 132 | 190 |
| tcMultipleClients | Snap Pea | 98 | 48.8 | 131 | 367 |
|  | native | 72 | 35.8 | 116 | 309 |
| tcCrazyUserUsingCoffeeMachine | Snap Pea | 17 | 8.3 | 35 | 238 |
|  | native | 9 | 4.5 | 30 | 151 |
| oneClientOneServerReliable | Snap Pea | 121 | 60.5 | 140 | 432 |
|  | native | 110 | 54.9 | 151 | 364 |
| threeClientsOneServerReliable | Snap Pea | 339 | 169.7 | 410 | 414 |
|  | native | 355 | 177.7 | 473 | 376 |
| oneClientThreeServersReliable | Snap Pea | 656 | 327.8 | 630 | 520 |
|  | native | 747 | 373.4 | 613 | 609 |
| twoClientsThreeServersReliable | Snap Pea | 1469 | 734.6 | 1454 | 504 |
|  | native | 1666 | 833.0 | 1375 | 606 |
| oneClientFiveServersReliable | Snap Pea | 2171 | 1085.6 | 1679 | 650 |
|  | native | 2762 | 1381.1 | 1553 | 883 |

native / Snap Pea per schedule: median 0.98× (range 0.54–1.27×)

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
