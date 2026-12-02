# M4 benchmark: tsp Raft against hand-written P

**Result:** checking the tsp port of P's Raft tutorial costs **1.01× per step** of checking the
hand-written P. The two explore identical schedules (the same number of steps per schedule
in every test, with the same seed), and they find the same bug on every seed, with no
significant difference in how quickly they find it. Lowering and compiling take about 6 ms,
against seconds of checking. The spec's goal, "the lowering overhead should be negligible",
holds after the fixes below; before them, it was 1.22×.

## Setup

- Models: `examples/tutorials/raft.ts` (tsp) and `bench/raft-p/` (P's `Tutorial/6_Raft`,
  unchanged, commit `260da928`).
- Harness: `crates/tsp-compiler/examples/bench.rs`. Both models go through the same snappea
  0.3.0 calls (`sema::compile`, `Checker::explore`, `Checker::finish`) with the same
  options and **one worker**, so the numbers compare the models, not the drivers. JSON
  traces are off for both, except in the driver section.
- Machine: Apple M1 Pro (10 cores), 32 GB, macOS 26.5, rustc 1.100.1, release build.

To reproduce (about 6 minutes):

```bash
cargo run --release --example bench -- examples/tutorials/raft.ts bench/raft-p \
  --seeds 5 --schedules 2000 \
  --failing oneClientThreeServersUnreliable,oneClientFiveServersUnreliable,twoClientsThreeServersUnreliable \
  --bug-text "was committed before but not in the new leader's log"
```

The bug-finding table below used `--seeds 20 --only bugs`. Without `--failing`, the harness
classifies tests itself, with an auto-strategy probe of the hand-written P.

## Size and front end

| | tsp | hand-written P |
|---|---|---|
| Model source, code lines (non-blank, non-comment) | 1,554 (TS) | 1,461 (P) |
| Generated P, code lines | 1,406 | n/a |
| Lower TS → P (median of 20) | 3.5 ms | n/a |
| Compile P with snappea (median of 20) | 2.1 ms | 3.6 ms |
| Front end total | 5.6 ms | 3.6 ms |

## Checking cost

Random strategy, seeds 1–5, 2,000 schedules per seed, the five tests that pass. Medians
over seeds. A step is a scheduling point of a fair schedule.

| Test | Model | ms | µs / schedule | steps / schedule | ns / step |
|---|---|---|---|---|---|
| oneClientOneServerReliable | tsp | 119 | 60 | 140 | 426 |
| | P | 118 | 59 | 140 | 422 |
| threeClientsOneServerReliable | tsp | 330 | 165 | 410 | 402 |
| | P | 325 | 163 | 410 | 397 |
| oneClientThreeServersReliable | tsp | 645 | 322 | 630 | 512 |
| | P | 641 | 321 | 630 | 510 |
| twoClientsThreeServersReliable | tsp | 1,422 | 711 | 1,454 | 489 |
| | P | 1,411 | 705 | 1,454 | 485 |
| oneClientFiveServersReliable | tsp | 2,151 | 1,076 | 1,679 | 638 |
| | P | 2,139 | 1,069 | 1,679 | 635 |

**tsp / P: 1.01× per schedule and per step** (median over tests; the range is 1.00–1.01×,
the same in a repeat run). The bug-finding, driver and CLI sections below were measured
before the nested-update lowering, at 1.04×.
Steps per schedule match exactly, so the port makes the same nondeterministic choices in
the same order as upstream, and the difference is only the cost of executing each step.

## Bug finding

Auto strategy (tsp's default), seeds 1–20, capped at 200,000 schedules, the three tests
that fail. Every run on both sides found SafetyLeaderCompleteness's "was committed before
but not in the new leader's log".

| Test | Model | median schedules to the bug | range | median ms |
|---|---|---|---|---|
| oneClientThreeServersUnreliable | tsp | 1,266 | 124–6,701 | 1,605 |
| | P | 1,386 | 156–7,498 | 1,753 |
| oneClientFiveServersUnreliable | tsp | 486 | 39–2,973 | 1,200 |
| | P | 314 | 61–3,329 | 759 |
| twoClientsThreeServersUnreliable | tsp | 482 | 50–3,805 | 1,039 |
| | P | 682 | 67–1,840 | 1,310 |

The spread within each model is far larger than the difference between them. A Mann–Whitney
U test on schedules to the bug finds no significant difference in any test (p = 0.60,
0.34, 0.42). Unlike random sampling, the auto strategy's search depends on the program's
shape, so the two don't follow the same schedules here. With 5 seeds, the medians had
suggested tsp was 3× faster; that was noise.

## tsp's driver

`tsp_compiler::check::check()` lowers, compiles, explores with the JSON trace on, and maps
the trace back to TS. Same test, seed and schedule budget as the bare checker on the
generated P, median of 5:

| Test | bare checker | + JSON trace | `check()` | `check()` / bare |
|---|---|---|---|---|
| oneClientFiveServersReliable (2,000 schedules) | 2,163 ms | 2,170 ms | 2,177 ms | 1.01× |
| oneClientFiveServersUnreliable (to the first bug) | 415 ms | 439 ms | 481 ms | 1.16× |

When there is a bug, the extra time is a fixed cost: about 25 ms for the JSON trace and
40 ms for mapping it to TS. It doesn't grow with the length of the search.

## Whole CLI, 10 workers

The sections above compare models through one shared driver. This one compares the
commands a user runs: `tsp check` on `raft.ts` against `snappea check` on the upstream
project and on tsp's generated P, all with 10 workers (`-j 10` / `--workers 10`), wall
clock including startup, lowering and compiling.

**Throughput** (oneClientFiveServersReliable, 50,000 random schedules): snappea runs about
8,600 schedules/s on upstream P and 8,300 on the generated P; tsp ran 6,764/s. The cause
was the allocator: snappea's binary uses mimalloc, and with 10 threads cloning P values the
system allocator contends. tsp's binary now uses mimalloc too and runs 8,000–8,400/s, the
same as snappea on the same P within run-to-run noise.

**Time to the first bug** (auto strategy, seeds 1–20, `--max-bugs 1`):

| Test | snappea, upstream P | snappea, generated P | tsp, raft.ts |
|---|---|---|---|
| oneClientThreeServersUnreliable | 0.26 s (0.05–1.43) | 0.27 s (0.13–0.83) | 0.35 s (0.10–1.26) |
| oneClientFiveServersUnreliable | 0.34 s (0.09–0.71) | 0.25 s (0.12–0.88) | 0.30 s (0.12–0.93) |
| twoClientsThreeServersUnreliable | 0.35 s (0.10–0.64) | 0.34 s (0.11–0.94) | 0.28 s (0.10–1.10) |

Medians, with the range. No pair differs significantly (Mann–Whitney, p ≥ 0.19; tsp
against snappea on the same generated P, p ≥ 0.72). A first run with 10 seeds had tsp
slower in two tests; with 20 seeds that went away. The options tsp leaves off
(`activity_coverage`, `snappea_reports`) only change reporting, not the search.

## What closed the gap: 1.22× → 1.01×

The first measurement was 1.22× per step. Profiling with `sample` showed the tsp side
cloning hash tables and vectors that the hand-written P mutates in place. The cause was
deep copies of collections, not the interpreter.

| Change | Per step |
|---|---|
| First port, first lowering | 1.22× |
| Site-marker `print`s removed (an experiment only, using `--gen-p`) | 1.19× |
| Port: SafetyLogMatching checks each pair of servers once, as upstream does | 1.15× |
| Lowering: in-place updates of locals and of multi-field `ctx.update` | 1.08× |
| Port: update `ctx.vars.x` directly instead of through a local alias | 1.04× |
| Lowering: nested map updates in place; the port writes its request caches inline | 1.01× |

- **Lowering, `x = append(x, v)` on a local**: lowered to `tmp = x; tmp += …; x = tmp`. While
  `x` still shares the value, mutating `tmp` copies all of it, so building a list in a loop
  was quadratic. It's now `x += (sizeof(x), v)`, and likewise for `put`, `add` and `remove`.
- **Lowering, multi-field `ctx.update`**: every field went through a temp, so that values
  see the vars from before the update. Now only a field that another value in the same
  update reads (syntactically, or through a ctx helper) is staged. The others are
  assigned in their turn, in place where they can be. The semantics models pin swaps,
  reads of a field updated in the same call, and helpers that write a var during an update.
- **Port, aliases**: `const seen = ctx.vars.lastSeenLogs; ctx.update({ lastSeenLogs:
  put(seen, …) })` copies the map, because `seen` still holds it. Writing
  `put(ctx.vars.lastSeenLogs, …)` with no alias alive is in place. A follower rebuilt its
  whole log in a local copy on every heartbeat; it now edits `ctx.vars.logs` as upstream
  edits `logs`.
- **Lowering, nested updates**: `put(m, k, put(getOr(m, k, d), k2, v))` built the inner
  map in a temp while `m` still held it, so each update copied the inner map. It's now
  `if (!(k in m)) { m[k] = d; } m[k][k2] = v;`, as P writes it (likewise for `add`,
  `remove` and `append` inside). When `k` or `d` contains a call, or another argument
  reads `m`, it keeps the copying form, since the rewrite evaluates `k` twice and inserts
  `d` before the inner arguments run. Raft's client request caches use this; they had
  built the inner map through a `const inner` alias, which still copies.
- **Site markers** cost about 1%, so they stay.

## Not covered

- Other models. The other four tutorials are small enough that checking takes
  milliseconds, so the ratio would be dominated by noise.
