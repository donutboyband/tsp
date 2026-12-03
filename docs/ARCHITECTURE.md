# Architecture

TSP is one Rust crate, `crates/tsp-compiler` (library `tsp_compiler`, binary `tsp`), plus
the TypeScript authoring package `packages/tsp`. The TS package only gives `tsc` and
editors types; nothing in it runs during checking.

```
model.ts
  │  oxc parser (oxc_* =0.161.0)
  ▼
lower.rs ── subset.rs (rejections), ty.rs (types)
  │  collect declarations → type and lower handlers → typed IR, every statement with its TS span
  ▼
ir.rs  (Program: events, enums, machines, specs, states, handlers, functions, tests)
  ├──► p.rs        P source + line map (tsp lower, --emit-p; not used to check)
  ▼
native/split.rs    cut handler bodies at each receive into blocks the engine can stop between
native/code.rs     resolve names to indexes (machines, states, events, vars, functions)
native/compile.rs  turn each body into closures, once per check
native/run.rs      run one schedule (Runtime)
native/mod.rs      Plan: strategy and seed per schedule; run schedules across workers;
                   replay the first buggy one with tracing on
  ▼
check.rs (CheckReport, Bug, TraceStep) ──► report.rs (human, JSON) ──► bin/tsp.rs (CLI)
```

## Lowering (`lower.rs`)

`lower::lower(file, src) -> LowerOutput { lowered: Option<Lowered>, diagnostics, index }`.
It parses with oxc, collects the model's top-level declarations (`events`, `machine`,
`spec`, `test`, type aliases, named handlers, helpers, consts), then lowers every
handler and helper to IR. It is a **whitelist**: anything it doesn't know how to lower is
reported as a located diagnostic (`subset.rs` holds the specific ones), and a file with
any error produces no `Lowered`.

Notable translations: var initializers run in a hidden start state (`lower::INIT_STATE`); `ctx.update` with
`put`/`add`/`remove`/`append` on the same var becomes an in-place update; string unions
become enums; each machine that calls a ctx helper gets its own copy of it.

`Lowered` carries the IR (`program`), the P source (`p_source`), the test list with spans,
and a `LineIndex` for turning byte spans into line:column.

## The engine (`native/`)

### Resolution and compilation

`code::resolve(&Program) -> Code` gives every machine, state, event, var and function an
index. `compile.rs` turns each statement and expression into a boxed closure over the
`Runtime`, so a schedule runs without matching on IR. `memo.rs` caches calls to pure
functions within a schedule.

Before resolution, `split.rs` rewrites each body that holds a `receive`. The code before
a `receive` ends in `Suspend(i)`; each case becomes a block that runs the case and jumps
to a block holding the rest. An `if`, `while` or `for…of` with a `receive` inside is
rebuilt from blocks (a loop gets a head block that tests the condition; `break` and
`continue` become jumps; `for…of` walks a copy of the collection by index). All blocks
share the body's frame, so locals survive the wait. A call to a ctx helper that waits
(`ir::waiting_funs`) is inlined first: its params and locals get fresh names, and each
`return` stores the result and jumps to the code after the call. Bodies without a `receive` are left
as they are. `p.rs` never sees the split: it prints P's own `receive`, and gives names P
reserves a `tsp_` prefix (`ty::p_ident`) and union members P can't share an
`<Union>_<member>` name.

### Values (`value.rs`, `slots.rs`)

`Value` is `Null | Bool | Int(i64) | Float(f64) | Str | Enum | Machine | Tuple | Seq | Set |
Map`. Compound values are `Rc` and copy-on-write (`Rc::make_mut`), which gives P's
value semantics cheaply. `SlotSet`/`SlotMap` keep entries in .NET's slot order (a new
entry takes the most recently freed slot, else the next one), so iteration and `choose`
match P; equality, ordering and hashing ignore the order. Float comparison in the model
is IEEE (`compile::compare`); `Ord` on values is total so floats can be keys.

### One schedule (`run.rs`)

A **step** runs one machine to its next scheduling point:

- A machine's first step runs its start state's entry. After that, a step dequeues one
  event and handles it to completion, including raises, transitions, entries and exits.
- A handler that reaches a `receive` stops there: the machine keeps its frame and the
  blocks to resume (`Mach.recv`). Until it resumes it can only dequeue the events its
  cases name; everything else stays queued. Taking one fills the case's parameter and
  runs on from the case's block, in the same state (no exit or entry).
- `send` and `create` are scheduling points: they go into the machine's outbox and each
  takes one later step to deliver. Specs see a send when the machine reaches it (at the
  end of the step that produced it), as in P.
- `announce` is not a scheduling point: it goes with the action before it, or right away
  if the outbox is empty.

At each step the scheduler picks an enabled machine (one with a pending start, outbox
entry or dequeueable event) by the schedule's strategy. Nondeterministic choices
(`chooseBool`, `choose`) draw from the schedule's RNG (SplitMix64), skewed in `auto`.

Bugs: a failed `assert` (`assertion`), an event with no handler (`unhandled-event`), a
run that ends with a machine waiting in a `receive` or in a `waiting` state (`deadlock`, checked first), a spec hot at the end of the schedule or hot for more than half the fair step bound
(`liveness`), and runtime errors such as a missing map key, an index out of range, or a
step over the work bound (`error`). Work is counted per step (`MAX_WORK = 1_000_000`
loop iterations, calls, transitions and sends); call depth is capped at 1,000.

With tracing on, the runtime records a `Step` for every create, state entry, send,
dequeue, receive, raise, announce, spec observation and halt, each with its TS span.

### Many schedules (`mod.rs`)

`Plan` decides each schedule's settings from `(seed, index)` alone:

- Seeds: `schedule_seed(seed, i)`, a SplitMix64 mix, so schedule `i` is reproducible on
  its own.
- Bounds: `MAX_STEPS = 10_000` steps for unfair (PCT, POS) schedules, 10× for fair
  (random) ones. `--max-steps` sets the unfair bound.
- Strategies: `random`, `pct` (depth `--pct-depth`, default `PCT_DEPTH = 10`), `pos`, and
  `auto`, which cycles random → PCT 1×, 2×, 3×, 1× that depth (`PCT_DEPTHS`) and alternates the skew of random choices
  low/high per cycle.

Workers pull schedule indexes from a shared counter and record the lowest buggy index
(`fetch_min`); schedules past it are skipped. The lowest buggy schedule is then replayed
with tracing. So the reported bug, schedule count and trace are the same for any number
of workers.

## Reporting

`check::CheckReport { status: Pass | Bug(Bug) | Error, test_case, schedules, duration_ms,
diagnostics }`. `report::human` prints it (first 40 and last 60 trace steps);
`report::json` gives schema version 1 (documented in [CLI.md](CLI.md)). Every location is
a TS location: spans come from the IR, never from generated P.

## Tests and benchmarks

See [AGENTS.md](../AGENTS.md#tests) for what each test file covers, and
[bench/NATIVE.md](../bench/NATIVE.md) for the engine's measurements and the design
decisions they drove (step granularity, the `auto` cycle, skewed choices, work bounds,
slot order).
