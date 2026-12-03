# Native engine against Snap Pea

**Result:** with random schedules, the native engine (`tsp check --engine native`) costs
**0.53× Snap Pea per schedule** (median over 8 tests; range 0.39–0.60×), after the
optimizations below. It is faster on every test, by the most on the small tutorials. It finds the same
bugs in about the same number of schedules. Neither engine finds the unreliable-Raft bug
with random schedules in 20 × 20,000 tries; Snap Pea's default `auto` strategy does.

So a native interpreter is a modest speedup, not a large one. What the engine buys is control over
search. The search comparisons below were measured before two fixes, and need to be run
again before they say anything (see [Search strategies](#search-strategies)): native
announces were delayed to a later step, which let POS reach bug orderings Snap Pea can't,
and schedule seeds overlapped, so schedule *i + 1* replayed schedule *i* one draw later.
(The default step bounds were already Snap Pea's; only an explicit `--max-steps` differed.)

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
| tcSingleClientNoFailure | Snap Pea | 74 | 36.8 | 153 | 241 |
|  | native | 29 | 14.6 | 132 | 111 |
| tcMultipleClients | Snap Pea | 87 | 43.6 | 131 | 334 |
|  | native | 42 | 21.2 | 116 | 183 |
| tcCrazyUserUsingCoffeeMachine | Snap Pea | 15 | 7.7 | 35 | 221 |
|  | native | 6 | 3.0 | 30 | 100 |
| oneClientOneServerReliable | Snap Pea | 113 | 56.3 | 140 | 403 |
|  | native | 62 | 31.1 | 151 | 207 |
| threeClientsOneServerReliable | Snap Pea | 321 | 160.7 | 410 | 392 |
|  | native | 191 | 95.7 | 473 | 202 |
| oneClientThreeServersReliable | Snap Pea | 631 | 315.6 | 630 | 506 |
|  | native | 339 | 169.4 | 613 | 278 |
| twoClientsThreeServersReliable | Snap Pea | 1403 | 701.6 | 1454 | 482 |
|  | native | 751 | 375.3 | 1375 | 273 |
| oneClientFiveServersReliable | Snap Pea | 2132 | 1065.9 | 1679 | 636 |
|  | native | 1108 | 553.9 | 1553 | 356 |

native / Snap Pea per schedule: median 0.53× (range 0.39–0.60×)

Before the optimizations below, the same run gave 0.98× (range 0.54–1.27×), with
`oneClientFiveServersReliable` at 1,381 µs per schedule; it is now 554.

### Optimizations

Measured on `oneClientFiveServersReliable` (µs per schedule; 3 seeds × 1,000 for the
first five rows, the 5 × 2,000 run above for the later ones):

| Change | µs / schedule |
|---|---|
| Baseline | 1,373 |
| Read places (`v.log[i]`, `m.get(k)`, sizes, `in`, comparisons) by reference instead of cloning each container on the way; reuse frames; cache whether a machine's queue has an event it can take | 1,109 |
| Assign to a plain local or var without building a path | 1,063 |
| Recompute only the machines a step can affect (the one that ran, an event's target, a new machine) instead of every machine | 1,026 |
| Compile each body to closures once per check (`compile.rs`) instead of walking the tree, with closures specialized for stored-value reads, comparisons against constants, and plain assignments | 815 |
| Read simple operands (literals, locals, vars, fields, `this`) inline instead of through a closure; compile conditions straight to `bool`; run integer arithmetic and comparisons on `i64` first; update `x = x ± k` in place; iterate a map's keys without copying them. Plus a release profile with fat LTO and one codegen unit | 656 |
| Cache calls to pure module functions within a schedule, keyed by argument identity (`memo.rs`) | 603 |
| Loop over a map's keys directly where the lowering copied them into a temporary used only by that loop (`coll = keys(m); foreach (x in coll)`) | 552 |
| Look up a cached call before building its frame, which a hit doesn't need | −4% (see below) |

The frame row is smaller than the drift between separate benchmark runs (a few percent),
so it was measured as a paired A/B instead: both builds alternated on the same seeds, six
rounds each. Five-server Raft took 0.959× the time (0.958–0.963 across seeds 1–4) and
three-server 0.982×. The table above was run afterwards and shows 554 µs, against 552 µs
in the previous run.

LTO alone was worth 4–9%. Fat
LTO makes a release rebuild take about 28 s instead of 5 s. `tsp check --engine native`
now uses every core by default: the five-server unreliable Raft bug (seed 1) takes 0.14 s
on one worker and 0.03 s on ten.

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

A 6-second `sample` of `oneClientFiveServersReliable` (native, after the closure
compiler, LTO and inlined operands), one worker:

- About 48%: spec monitors. Almost all of it is `SafetyLogMatching`, which on every
  `eNotifyLog` compares each pair of stored logs (10 pairs with five servers). It stores
  only the first log each server reports, so after every server has reported, it repeats
  the same passing comparisons.
- About 34%: machine handlers.
- About 11%: the scheduling loop.
- Spread through the above: dropping values (about 8%), comparing them (about 7%), and
  copying a seq when copy-on-write fires (about 4%).

The pure-function cache (`memo.rs`) skips repeated `checkLogMatching` calls: a module
function with a loop that makes no random choice, prints nothing and creates nothing
returns the same scalar for the same arguments, and an unchanged log is the same
allocation. It cut that spec's time by about 29% and the whole test by about 8%, less
than hoped: most of the spec's cost is its own nested loop over the map's keys and the
lookups, not the comparison. Snap Pea does the same work for this spec.

Part of that loop's cost was the lowering's key copies: each `for (const k of
m.keys())` becomes `coll = keys(m); foreach (k in coll)`, so the spec built six seqs of
keys per notification. Where the temporary is used only by its loop, the native engine
now iterates the map itself. That cut the spec from about 48% of the run to about 34%.
What remains is its inherent work: ten pairs per notification, each with two map
lookups and a cache lookup.

Comparisons such as `logsA[i] !== logsB[i]` already read both elements in place
(`with2` in `compile.rs`), so they copy nothing. Most of what remains as copying is frame
setup: each handler or function call fills a pooled frame with its locals' defaults and
drops them on release, about 12% of the run in total.
Replacing the defaults of locals that are always set before they are read with `null`
(so no default collection is shared and released) made no measurable difference in a
paired A/B (0.996× on five-server Raft), so it was dropped. Raft's frames are small (3–9
slots for most bodies, 20 at most); the cost is the number of frames, a few thousand per
schedule at roughly 25 ns each. Cutting it would take a single value stack instead of
pooled frames, or running some calls without a frame.

## Search strategies

> **Stale.** Everything in this section was measured before the fixes listed at the
> top. Since then announces go with the action before them (as in Snap Pea) and seeds
> are mixed. Native POS no longer finds the
> five-server Raft bug in 150,000 schedules (seeds 1–2), and Snap Pea's POS doesn't
> in 20,000 either; native PCT and `auto` still find it (seeds 1–3, in 3–1,011
> schedules). The tables need to be measured again.

PCT (probabilistic concurrency testing) gives machines random priorities, always runs the
highest enabled one, and at *depth* random steps drops the running machine to the lowest
priority. It is unfair, so its schedules use the unfair step bound (a tenth of the fair
one) and skip the liveness temperature check. The native engine's `--strategy pct` uses
depth 10, as Snap Pea's does; `auto` runs a random schedule, then PCT at 10, then at 20,
then POS (below), in turn. Change points fall among the first *n* steps, *n* estimated from 8 random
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

### POS, and a fresh comparison

POS (partial order sampling) gives each machine's next action a random priority and runs
the highest enabled one. After it runs, that machine and every enabled machine whose next
action is on the same queue (sends to the same target, or the target's own receive) draw
new priorities; the rest keep theirs. Conflicting steps are then reordered at random
each time, while independent steps don't reshuffle the schedule. Like PCT it can starve
a machine, so it uses the unfair step bound. `--strategy pos` runs it on either engine
(Snap Pea has its own POS).

One worker, seeds 1–10, at most 20,000 schedules; medians of schedules to the bug and ms
to the bug (all 10 seeds found it unless noted):

| Test | Snap Pea auto | Snap Pea pos | native pos | native auto, before | native auto, with POS |
|---|---|---|---|---|---|
| tcMultipleClientsWithFailure (2PC) | 10, 362 ms | 4,119 (5/10) | 1,047, 34 ms | 4, 19 ms | 5, 20 ms |
| oneClientThreeServersUnreliable | 1,144, 1,450 ms | 0/10 | 399, 104 ms | 587, 177 ms | 583, 198 ms |
| oneClientFiveServersUnreliable | 338, 920 ms | 0/10 | 266, 154 ms | 470, 320 ms | 288, 202 ms |
| twoClientsThreeServersUnreliable | 690, 1,328 ms | 0/10 | 473, 286 ms | 360, 206 ms | 228, 142 ms |

- Over 10 seeds, the earlier native `auto` (random, then PCT at 10 and 20) already needed
  fewer schedules than Snap Pea's portfolio on three of the four tests; the 5-seed table
  above overstated the gap. Five-server Raft was the exception.
- Native POS alone is the best single strategy on Raft, but slow on 2PC, whose bug the
  skewed random and PCT schedules find in a handful. So `auto` now takes turns between a
  random schedule, PCT at 10, PCT at 20, and POS. That fixed five-server Raft (470 to 288
  schedules) and helped the two-client test (360 to 228), with the others about even. The
  native engine now needs fewer schedules than Snap Pea's portfolio on all four, and
  takes 2–18× less time.
- Snap Pea's POS found none of the Raft bugs. Its POS works on Snap Pea's finer steps;
  here, one machine's handler is one step and every action on the same queue counts as a
  race, which seems to suit message-passing protocols better.
- Results stay the same with any number of workers: each schedule's kind and seed come
  from its index.

### A benchmark of injected bugs

Four bugs, three of them the same Raft bug, are too few to tune a search on. `search_bench`
(`crates/tsp-compiler/examples/search_bench.rs`) injects small bugs into the tutorials'
passing tests: a flipped comparison, `&&` for `||`, an off-by-one, a flipped boolean, a
dropped one-line send. It keeps the mutants that still lower, screens each with random,
PCT, POS and `auto` schedules (2 seeds, 3,000 schedules each), and keeps those that some
strategy finds but not within 5 schedules every time. Screening with every strategy
keeps the corpus from favoring the one being tuned. Of 138 sampled mutants, 109 were never
found (most change code the tests don't reach, or change nothing observable), 16 were
trivial and 13 were kept, in `bench/search-corpus.json`.

```bash
cargo run --release --example search_bench -- make-corpus   # about 5 minutes
cargo run --release --example search_bench -- run --seeds 20 --cap 5000 --out results.tsv
```

`run` checks the 13 mutants and the 4 hard tutorial bugs over 20 seeds each, at most
5,000 schedules per run, one worker per run on 4 threads (about 20 s). It reports the
share found and the geometric mean, over cases, of the median schedules to the bug,
counting a miss as twice the cap. Both runners cap their own memory (`--max-rss-mb`,
3 GB by default) and use at most 4 threads.

The corpus tells strategies apart: several mutants are found by the first random
schedule but never by PCT or POS, whose unfair schedules skip the liveness temperature
check; others only by PCT or POS.

### Drawing settings per schedule: no better

`auto` cycles through fixed settings: random, PCT 10, PCT 20, POS, with a skew that
alternates between low and high each round (a bool takes its unlikely value once in 8,
and `choose(n)` leans to the fourth power). Drawing settings per schedule instead mixes
more kinds of schedule, and often beats a single tuned setting elsewhere. Three
variants, each from a stream seeded by the schedule's index:

| Variant | Corpus: found | Corpus: geo-mean schedules | Hard bugs: geo-mean schedules |
|---|---|---|---|
| Fixed cycle (kept) | 221/260 | **28.3** | 94.9 |
| Kind (1:2:1), PCT depth (5–30) and skew strength (1 in 4/8/16; power 2/4/8) all drawn | 220/260 | 57.0 | 91.1 |
| Fixed kind order; depth and skew strength drawn | 223/260 | 35.6 | 87.5 |
| Fixed kind order; only the depth drawn | 222/260 | 29.9 | 91.1 |

- Drawing the kind lost the cycle's first schedule, a fair random one, which finds
  several mutants at once: their medians went from 1 to 3–4 schedules.
- Varying the skew strength slowed the espresso mutants, whose bugs depend on how the
  user's random choices fall (54 to 314 schedules at the median for one).
- Drawing only the depth came out even. Single cases swing by up to about 75% between
  variants that shouldn't affect them (the two-client Raft bug: 168 and 292), so with 20
  seeds a difference under about a third on one case is noise.

So `auto` keeps its fixed cycle. The settings now go through `Plan::settings` (a `Kind`
and a `Skew` per schedule), so trying another mix is a small change measured with
`search_bench`.

### Endless loops and recursion

Some mutants make a handler loop or recurse forever. The engine had no limit inside a
handler, so such a schedule never ended, and a loop that grew a collection used memory
without bound: screening the first corpus on every core ran a machine out of memory. Each
step now has a work budget, like Snap Pea's work bound: 1,000,000 units, a unit being a
loop iteration (`while` or `for`), a call, a goto or raise, or a send, announce or
create. A step that uses it up without reaching a scheduling point stops the schedule
with Snap Pea's error ("exceeded the work bound … (possible infinite loop)"), which also
catches goto and raise cycles that the old per-loop limit missed. Calls nested 1,000
deep stop it too, naming the function. A loop that copies a growing collection each time
around (`xs = [...xs, i]`) is quadratic, so it can take a long time to reach the bound.
Checks and their
workers run on 64 MB stacks, so the depth limit trips before the stack overflows, even
in a debug build.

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
