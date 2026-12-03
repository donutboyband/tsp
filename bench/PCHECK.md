# TSP against `p check`

P's own checker (`p check`, P 3.1.0 from NuGet, .NET 8) on upstream's tutorial sources
(p-org/P commit `260da928`, the version `examples/tutorials/` ports), against
`tsp check` on the ports. Measured on an Apple M1 Pro (10 cores, 32 GB), one run
at a time.

**Result:** TSP checks a schedule **126–460× faster** on like-for-like tests, and with its
default `auto` strategy finds every tutorial bug in well under a second. `p check` with
its default random strategy found the 2PC bugs, but not the failure detector's liveness
bug in 10,000 schedules or any of the three Raft bugs in 5 minutes each.

## Cost per schedule

Random schedules, one thread each (`p check -s N --seed S`; `tsp check --strategy random
--workers 1 --schedules 10N --seed S`), medians over seeds 1–3. Each side's own elapsed
time: `p check`'s "Elapsed" line (about 0.5 s of it is startup and JIT), TSP's
`durationMs`.

| Test | `p check` | TSP | TSP faster by |
|---|---|---|---|
| Espresso tcCrazyUserUsingCoffeeMachine | 1.27 ms | 2.8 µs | 460× |
| 2PC tcSingleClientNoFailure | 3.79 ms | 13.2 µs | 288× |
| Raft oneClientOneServerReliable | 4.56 ms | 23.4 µs | 194× |
| Raft threeClientsOneServerReliable | 12.5 ms | 70.5 µs | 178× |
| Raft twoClientsThreeServersReliable | 52.3 ms | 325 µs | 161× |
| Raft oneClientThreeServersReliable | 22.9 ms | 145 µs | 158× |
| Raft oneClientFiveServersReliable | 59.7 ms | 475 µs | 126× |

Both sides take the same number of scheduling points per schedule on these tests (2PC
151 vs 153, Raft three clients 407 vs 410), so the work is comparable. ClientServer is
left out: upstream's test takes 428 points per schedule to the port's 131 (10.2 ms vs
18.3 µs, 558×, not like for like).

The ratio falls as models grow: `p check` pays a large fixed cost per schedule, and per
step the gap is about 100× (five-server Raft: about 35 µs per step against 0.33 µs). Most
of the gap is .NET's actor runtime against compiled Rust: Snap Pea, an earlier Rust
checker for P, was already 60–230× faster than `p check` on these tests, and TSP is about
2× faster than Snap Pea ([NATIVE.md](NATIVE.md)). `p check` also records "timelines" for
its feedback strategies by default; no flags were tuned.

## Time to the first bug

Seeds 1–3, at most 10,000 schedules; `p check` also had a 300 s timeout (`-t 300`). `p
check` ran its default strategy (random); TSP ran its default (`auto`) and random.
Medians over the seeds that found the bug.

| Test | `p check` random | TSP `auto` | TSP random |
|---|---|---|---|
| 2PC tcMultipleClientsNoFailure (assertion) | 3/3, 272 schedules, 3.1 s | 3/3, 9 schedules, 1 ms | 3/3, 380 schedules, 13 ms |
| 2PC tcMultipleClientsWithFailure | 3/3 deadlock, 5 schedules, 0.14 s | 3/3, 6 schedules, 20 ms (1 deadlock, 2 `Progress` liveness) | 3/3 deadlock, 6 schedules, under 1 ms |
| FailureDetector (liveness) | 0/3 in 10,000 (47 s each) | 3/3, 6 schedules, 20 ms | 0/3 in 10,000 |
| Raft oneClientThreeServersUnreliable | 0/3 in 300 s (about 9,300 schedules) | 3/3, 2,224 schedules, 0.54 s | 0/3 in 10,000 |
| Raft oneClientFiveServersUnreliable | 0/3 in 300 s (about 3,700) | 3/3, 695 schedules, 0.34 s | 0/3 in 10,000 |
| Raft twoClientsThreeServersUnreliable | 0/3 in 300 s (about 3,500) | 3/3, 223 schedules, 0.11 s | 0/3 in 10,000 |

Caveats:

- This is `p check`'s default strategy. P also has PCT (`--sch-pct N`), POS and feedback
  strategies, which may find the Raft and failure-detector bugs; they weren't run. The
  fair comparison of search is TSP random against `p check` random, and the speed
  comparison is the table above.
- On 2PC tcMultipleClientsWithFailure, P 3.1 reports a deadlock: a participant has been
  shut down, a client's read request is forwarded to it and dropped, and the client waits
  in P's blocking `receive` with nothing else able to run. TSP reports the same deadlock
  for a machine left in a `waiting` state, which the port uses for that `receive`. Before
  TSP had `waiting` states it couldn't report this, and TSP random found nothing on this
  test in 10,000 schedules. TSP `auto` also finds upstream's documented bug, `Progress`
  hot in `WaitForResponses`, reached when the timer's `choose(10)` never comes up 0
  (skewed choices make that likely).

## Reproducing

Install P (`dotnet tool install --global P`), check out `Tutorial/` from p-org/P at
`260da928f67569ca7a8c0039a02d0bad7cde6096`, and run `p compile` in each tutorial
directory. Then, per test and seed:

```bash
# in Tutorial/6_Raft
p check -tc oneClientOneServerReliable -s 2000 --seed 1          # cost: the "Elapsed" line
p check -tc oneClientThreeServersUnreliable -s 10000 -t 300 --seed 1   # bug finding
# in this repo
tsp check examples/tutorials/raft.ts --test oneClientOneServerReliable \
  --strategy random --workers 1 --schedules 20000 --seed 1 --json   # durationMs, schedules
tsp check examples/tutorials/raft.ts --test oneClientThreeServersUnreliable \
  --workers 1 --schedules 10000 --seed 1 --json
```

Run them one at a time: `p check` uses about 1.8 cores and 100 MB.
