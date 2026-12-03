# TSP engine: design notes and benchmarks

> **History.** TSP once lowered models to P and checked them with Snap Pea, and the engine
> was built and measured against it. TSP now uses only its own engine: Snap Pea, the
> `--engine` and `--confirm` flags, and the comparison harnesses are gone. The numbers
> below are the record of that work, taken with those harnesses. `native_bench` and
> `search_bench` still measure the engine on its own.

**Result:** with random schedules, the native engine (`tsp check --engine native`) costs
**0.50× Snap Pea per schedule** (median over 8 tests; range 0.41–0.51×), after the
optimizations below. It is faster on every test, by the most on the small tutorials. It finds the same
bugs in about the same number of schedules. Neither engine finds the unreliable-Raft bug
with random schedules in 20 × 20,000 tries; Snap Pea's default `auto` strategy does.

So a native interpreter is a modest speedup, not a large one. What the engine buys is control over
search: **native `auto` needs 0.85–1.3× as many schedules as Snap Pea's portfolio on the
three hard Raft bugs, and takes 3.7–4.6× less time** (see
[Search strategies](#search-strategies)). Earlier versions of this file claimed fewer
schedules than Snap Pea; those numbers came from two engine bugs, since fixed: announces
were delayed to a later step, which let POS reach orderings P doesn't allow, and schedule
seeds overlapped. Once fixed, POS found none of the Raft bugs, so `auto` replaced it with
more PCT (see [Retuning `auto`](#retuning-auto-without-pos)).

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
| tcSingleClientNoFailure | Snap Pea | 73 | 36.5 | 153 | 239 |
|  | native | 30 | 15.1 | 131 | 115 |
| tcMultipleClients | Snap Pea | 86 | 43.2 | 131 | 330 |
|  | native | 44 | 21.9 | 115 | 190 |
| tcCrazyUserUsingCoffeeMachine | Snap Pea | 16 | 7.9 | 35 | 227 |
|  | native | 7 | 3.3 | 28 | 117 |
| oneClientOneServerReliable | Snap Pea | 118 | 59.1 | 140 | 423 |
|  | native | 55 | 27.7 | 108 | 255 |
| threeClientsOneServerReliable | Snap Pea | 333 | 166.4 | 410 | 406 |
|  | native | 167 | 83.3 | 313 | 267 |
| oneClientThreeServersReliable | Snap Pea | 637 | 318.5 | 630 | 507 |
|  | native | 320 | 160.1 | 534 | 301 |
| twoClientsThreeServersReliable | Snap Pea | 1404 | 702.2 | 1454 | 483 |
|  | native | 710 | 354.9 | 1212 | 293 |
| oneClientFiveServersReliable | Snap Pea | 2158 | 1078.9 | 1679 | 644 |
|  | native | 1063 | 531.7 | 1445 | 368 |

native / Snap Pea per schedule: median 0.50× (range 0.41–0.51×)

This run is after the announce fix and the per-step work budget. It came out at 0.50×,
from 0.53×: an announce no longer takes a step of its own (five-server Raft runs 1,445
steps per schedule, from 1,553), and the budget's counter doesn't show.

Before the optimizations below, the same run gave 0.98× (range 0.54–1.27×), with
`oneClientFiveServersReliable` at 1,381 µs per schedule; it is now 532.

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

PCT (probabilistic concurrency testing) gives machines random priorities, always runs the
highest enabled one, and at *depth* random steps drops the running machine to the lowest
priority. It is unfair, so its schedules use the unfair step bound (a tenth of the fair
one) and skip the liveness temperature check. The native engine's `--strategy pct` uses
depth 10, as Snap Pea's does. Change points fall among the first *n* steps, *n*
estimated from 8 random schedules of the same seed, so every schedule replays from its
index.

POS (partial order sampling) gives each machine's next action a random priority and runs
the highest enabled one. After it runs, that machine and every enabled machine whose next
action is on the same queue (sends to the same target, or the target's own receive) draw
new priorities; the rest keep theirs. Like PCT it can starve a machine, so it uses the
unfair step bound. `--strategy pos` runs it on either engine (Snap Pea has its own POS).

`auto` takes turns between a random schedule and PCT at depths 10, 20, 30 and 10, and skews
each schedule's random choices low for one round and high for the next.

```bash
cargo run --release --example native_bench -- --seeds 10 --bug-cap 20000 --only search --depths 10,20
```

One worker, seeds 1–10, at most 20,000 schedules per seed. Medians over the seeds that
found the bug.

| Test | Engine | Strategy | found | schedules to bug | ms to bug |
|---|---|---|---|---|---|
| tcMultipleClientsWithFailure | Snap Pea | auto | 10/10 | 10 | 36.2 |
|  | Snap Pea | pct 10 | 10/10 | 1248 | 107.2 |
|  | Snap Pea | pos | 5/10 | 4120 | 362.3 |
|  | native | auto | 10/10 | 6 | 3.4 |
|  | native | pos | 10/10 | 630 | 18.4 |
|  | native | pct 10 | 10/10 | 628 | 19.1 |
|  | native | pct 20 | 10/10 | 984 | 30.9 |
| oneClientThreeServersUnreliable | Snap Pea | auto | 10/10 | 1145 | 1471.6 |
|  | Snap Pea | pct 10 | 10/10 | 2096 | 1701.2 |
|  | Snap Pea | pos | 0/10 | – | – |
|  | native | auto | 10/10 | 1354 | 395.9 |
|  | native | pos | 0/10 | – | – |
|  | native | pct 10 | 9/10 | 1720 | 377.4 |
|  | native | pct 20 | 8/10 | 2382 | 502.7 |
| oneClientFiveServersUnreliable | Snap Pea | auto | 10/10 | 340 | 931.5 |
|  | Snap Pea | pct 10 | 10/10 | 664 | 836.3 |
|  | Snap Pea | pos | 0/10 | – | – |
|  | native | auto | 10/10 | 439 | 240.3 |
|  | native | pos | 0/10 | – | – |
|  | native | pct 10 | 10/10 | 1142 | 500.0 |
|  | native | pct 20 | 10/10 | 760 | 307.3 |
| twoClientsThreeServersUnreliable | Snap Pea | auto | 10/10 | 690 | 1276.5 |
|  | Snap Pea | pct 10 | 10/10 | 1024 | 1344.8 |
|  | Snap Pea | pos | 0/10 | – | – |
|  | native | auto | 10/10 | 584 | 277.7 |
|  | native | pos | 0/10 | – | – |
|  | native | pct 10 | 10/10 | 434 | 176.4 |
|  | native | pct 20 | 10/10 | 757 | 234.7 |

- Native `auto` needs 1.18×, 1.29× and 0.85× Snap Pea's schedules on the three Raft
  tests, and 3.7–4.6× less time. On 2PC both find the bug in a handful (6 and 10).
- Neither engine's POS finds any Raft bug in 20,000 schedules. `--strategy pos` stays
  available, but `auto` no longer uses it.
- Native PCT alone at depth 10 or 20 is about as good as Snap Pea's PCT at 10 in
  schedules (better on the two-client test, worse on three servers), and faster in time.
- Results stay the same with any number of workers: each schedule's kind and seed come
  from its index.

### Retuning `auto` without POS

With POS in it, `auto` (random, PCT 10, PCT 20, POS) needed 1,903, 1,174 and 1,167
schedules on the three Raft tests in the table above. Mixes that replace POS, on
`search_bench` (13 corpus mutants and the 4 hard bugs, 40 seeds, at most 5,000
schedules; geometric means of median schedules):

| `auto` cycle | Corpus: found | Corpus | Hard: found | Hard bugs |
|---|---|---|---|---|
| random, PCT 10, 20, POS (old) | 437/520 | 30.1 | 155/160 | 250.4 |
| random, PCT 10, 20, 10 | 440/520 | **28.4** | 158/160 | 187.3 |
| random, PCT 10, 20, 30 | 438/520 | 31.7 | 157/160 | 176.8 |
| random, PCT 10, 30, 10 | 440/520 | 29.3 | 158/160 | 206.9 |
| random, PCT 10, 30 | 440/520 | 31.6 | 153/160 | 194.9 |
| **random, PCT 10, 20, 30, 10 (kept)** | 440/520 | 30.9 | 158/160 | **155.1** |

A 20-seed screen also tried random, PCT 10, 20 (no fourth arm; 247.8 on the hard bugs),
PCT 5 or 15 as the fourth arm (241.2, 198.6), and random, PCT 10, random, PCT 20 (215.1,
and it missed 4 of 80). The kept mix improves all three Raft bugs (at 40 seeds, medians
1,040, 339 and 274 schedules, from 2,022, 826 and 470) and leaves the corpus even: a
difference that size is within the noise noted below. Deeper PCT helps Raft, whose bug
needs several orderings forced at once; a second PCT 10 keeps the shallow schedules that
find most mutants.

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

With the current `auto`, one run (20 seeds, at most 5,000 schedules) found 220 of 260
corpus runs, geometric mean 29.3 schedules, and 79 of 80 hard-bug runs, geometric mean
173.8 schedules. Two Raft mutants (lines 435 and 824) were found by no seed.

The corpus tells strategies apart: several mutants are found by the first random
schedule but never by PCT or POS, whose unfair schedules skip the liveness temperature
check; others only by PCT or POS.

### Drawing settings per schedule: no better

Measured before the announce and seed fixes, so the numbers aren't comparable with the
ones above, though the variants were compared on equal terms.

`auto` then cycled through fixed settings: random, PCT 10, PCT 20, POS, with a skew that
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

## Confirming native bugs on Snap Pea (removed)

`--confirm` (since removed, with Snap Pea) replayed the schedule of a bug the native engine
found on Snap Pea and said whether it failed the same way. It is how the engine's semantics were cross-checked.
The native engine records the schedule's decisions: which machine stepped and how (ran
its start state, handled an event, made a send or create seen) and every `$` and
`choose`. A Snap Pea scheduling strategy then steers a Snap Pea run along them. Snap Pea
stops at each send and create where a native step runs a whole handler, so at each point
the strategy runs the machine of the next native step, checks that it is at the matching
kind of point (and that a send goes to the same machine), and hands out each machine's
choices in order. The decisions it made then replay through Snap Pea's own `Replay`
strategy, and the bug it reports is compared with the native one (kind, machine,
message without source locations; a native index or key error matches the .NET
exception Snap Pea reports for it).

Over the corpus and the hard bugs (5 seeds each, native `auto`), the first run confirmed
44 of 75 bugs. The misses were three semantic gaps and two reporting ones, all now fixed:

- Snap Pea's specs see a send when the machine reaches it, a step before the event is
  queued; native showed it to them only when it was queued. Native now matches.
- Native named an unhandled event's state in the message (Snap Pea reports it
  separately), and reported a runtime error inside a module function with no machine
  (Snap Pea names the machine that called it). Both now match.
- Index and key errors are reported as the .NET exceptions P throws on Snap Pea; the
  comparison treats them as the same failure.
- Native sets and maps iterated in sorted order, Snap Pea's in insertion-slot order (as
  .NET's `HashSet` and `Dictionary` do: a new entry takes the most recently freed slot,
  else the next one). A loop over a set sent in a different order, and `choose` picked a
  different element for the same index, so long Raft schedules drifted apart. Native
  sets and maps now keep the same slots (`native/slots.rs`); equality, ordering and
  hashing still ignore the order. Lookups scan up to 8 slots and use a hash index past
  that; per-schedule cost is unchanged (0.50× Snap Pea).

Before the set-order fix, 64 of 75 confirmed (the 11 misses were all hard Raft bugs).
With it, **all 75 bugs confirm**.

The search measurements above were taken before the send-timing change, which changes
when specs see sends.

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
