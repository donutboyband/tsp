# TSP

TSP lets you write P-semantics models (communicating state machines, FIFO inboxes,
nondeterminism, spec monitors) in `.ts` files with full `tsc` checking, and checks them with
its own native engine. A Rust compiler parses the models with **oxc**, enforces a pure
subset, lowers them to a typed IR, and the engine runs many schedules of each test directly
on that IR. Every error, assertion and trace step is reported at the original `.ts` location.

```
model.ts ─► oxc ─► subset check + lowering ─► typed IR ─► TSP native engine
                                                │                 │
                                                ▼                 ▼
                                  P source (tsp lower)   human output / --json, at TS locations
```

The CLI is `tsp`; the authoring package is `tsp` (`packages/tsp`).

## Get started

```bash
git clone https://github.com/donutboyband/tsp && cd tsp
scripts/setup.sh                 # checks Rust ≥ 1.87, builds the CLI, installs the TS package's dev deps
./target/release/tsp check examples/payments/payments.ts
```

| Doc | For |
|---|---|
| [docs/MODELING.md](docs/MODELING.md) | Writing models: the API, data types, what the subset allows, patterns, use cases. |
| [docs/CLI.md](docs/CLI.md) | Every command and flag, output formats, the JSON schema, exit codes. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | How lowering and the engine work, module by module. |
| [AGENTS.md](AGENTS.md) | Orientation for contributors and coding agents: rules, layout, tests, common tasks. |
| [bench/NATIVE.md](bench/NATIVE.md) | Engine measurements and the design decisions behind them. |

## Status

| Milestone | State |
|---|---|
| **M0** spike | Done. The KYC model (`examples/kyc/kyc.ts`): deleting `"VerifyResult"` from `Rejected.ignore` reports `unhandled-event` at the TS `Rejected:` line, and restoring it passes. |
| **M1** core subset | Done, including named handlers. Four self-checking semantics models exercise every construct (see Tests). 25 invalid models check the rejections. |
| **M2** spans + output | Done: bug location, every trace step (sends and announces at the exact call that ran, handled events at their `on:` handler, state entries at the state), enum values printed by name, no generated-P location in any output, `--json` schema v1, exit codes 0/1/2/3. |
| **M3** tutorials | Done: ClientServer, TwoPhaseCommit, EspressoMachine, FailureDetector and Raft are ported (`examples/tutorials/`) and give upstream's results, including with upstream's injected faults. |
| **M4** liveness/perf | Liveness works: a run that ends in a hot state and a run that stays hot forever are both reported (`tests/liveness/`). `--workers N` runs schedules in parallel, with the same result for any worker count. Benchmarks and design notes: [`bench/NATIVE.md`](bench/NATIVE.md). |
| **M5** npm | Not started. |

## Use

```bash
cargo build --release
./target/release/tsp check examples/payments/payments.ts  # pass, exit 0
./target/release/tsp check examples/kyc/kyc.ts            # pass, exit 0
./target/release/tsp check examples/kyc/kyc.ts --json     # machine-readable
./target/release/tsp check models/                        # every model file under a directory
./target/release/tsp lower examples/kyc/kyc.ts            # print the model as P
./target/release/tsp check model.ts --workers 0 --schedules 10000 --emit-p out/
```

- `check` runs every test in the file, or only `--test <name>`. In a directory it checks every
  `.ts` file that imports from `"tsp"` (skipping `node_modules`, hidden dirs and `.d.ts`).
- `--json` prints one report object for one test, or an array of them for several. Each
  report has the shape `{ schemaVersion, status: "pass"|"bug"|"error", file, testCase,
  schedules, durationMs, bug?: { kind, message, machine, state, location, trace }, diagnostics }`.
- Exit codes: 0 pass, 1 bug found, 2 model or compile error, 3 internal error. With several
  tests, the worst result wins.
- `--workers N` runs N checker threads; the default, `--workers 0`, uses every core. The
  result (bug, schedule index and trace) is the same with any number of workers.
- `--strategy auto` (the default) takes turns between a random schedule and PCT at depths
  10, 20, 30 and 10, and skews each schedule's `$` and `choose` toward low or high values,
  so a schedule can be full of injected faults or free of them. It reproduces every
  tutorial result, Raft's bug included. `--strategy random` samples independent random
  schedules, and misses some tutorial bugs that auto finds. `--strategy pct` runs PCT
  (random machine priorities, 10 priority change points per schedule). `--strategy pos`
  runs POS (partial order sampling: random priorities per pending action, redrawn for the
  actions that race with the one that ran).
- `--max-steps N` bounds a schedule: N steps for PCT and POS schedules, 10N for random ones
  (default N = 10,000). A step that does more than 1,000,000 units of work (loop
  iterations, calls, transitions, sends) without reaching a scheduling point, or calls
  nested 1,000 deep, stops the schedule with an error instead of hanging.
- Sets and maps enumerate in P's order (insertion slots, as .NET's `HashSet` and
  `Dictionary` keep them), so loops and `choose` over them behave as they would in P.
- `--emit-p <dir>` and `tsp lower` write the model as P source, for reading or for P's own
  tools; checking doesn't use it.
- Human output shows the first 40 and last 60 steps of a long trace (a liveness bug can run
  to the step bound); `--json` always has the full trace.

Editor and type checking: `packages/tsp` holds the authoring library (types and thin stubs).
`npm run --prefix packages/tsp typecheck` checks the library, `examples/` and the test models.

## Named handlers

A handler can be a module-level function, shared by several states or machines. Type its
`ctx` with `MachineCtx` (or `SpecMachineCtx` in a spec) and its event with `Payload`:

```ts
type ServerVars = { served: number };
type ServerState = "Serving" | "Draining";

function onPing(ctx: MachineCtx<typeof E, ServerVars, ServerState>, e: Payload<typeof E, "Ping">) {
  ctx.update({ served: ctx.vars.served + 1 });
  ctx.send(e.from, "Pong");
}

export const Server = machine(E)<ServerVars, ServerState>({
  vars: { served: 0 },
  initial: "Serving",
  states: { Serving: { on: { Ping: onPing } }, Draining: { on: { Ping: onPing } } },
});
```

`tsc` checks the function against each state that uses it (a wrong state name in `goto`, or
the handler on an event with another payload, is a type error). tsp lowers it once per state
that uses it. A function whose first parameter is a ctx and that no state uses is an error.

## Ctx helpers

A module-level function that takes a ctx first and is *called* from handlers is a ctx
helper. It can send, announce, create machines, choose, assert, and read and update vars.
Each machine that calls it gets its own P function. To share a helper across machines with
different vars and states, type its ctx loosely:

```ts
function broadcast(ctx: MachineCtx<typeof E, {}, string>, to: ReadonlySet<MachineId>, n: number): number {
  for (const p of to) {
    ctx.send(p, "Ping", { n });
  }
  return to.size;
}

// in a handler:
const sent = broadcast(ctx, ctx.vars.peers, 10);
```

A P function can't change its machine's state, so `ctx.goto`, `ctx.raise` and `ctx.halt`
are errors inside a helper: return a value and act on it in the handler. Updates a helper
makes are visible to the handler after the call. Trace steps for sends inside a helper
point at the helper's `ctx.send`, whichever state called it. A function that takes a ctx
but is neither a state's handler nor called by one is an error.

## P tutorials (M3)

`examples/tutorials/` ports five of P's tutorials (MIT, attribution and license in each file
and in `LICENSE-P.txt`). Each gives upstream P's results, and `tests/tutorials.rs` pins
them:

| Tutorial | Upstream result | TSP port |
|---|---|---|
| ClientServer | With the `>= 10` fix and upstream's "Hint 3", all three tests pass. Upstream's injected bug (`> 10`, "hint: bug") fails tcAbstractServer: "Bank must accept the withdraw request". Without Hint 3, tcSingleClient reports a liveness bug in `PendingReqs`. | Same three results. |
| TwoPhaseCommit | tcSingleClientNoFailure passes. tcMultipleClientsNoFailure fails: "Record read is not same as what was written". tcMultipleClientsWithFailure: Progress liveness bug in `WaitForResponses`. | Same. |
| EspressoMachine | tcSaneUser and tcCrazyUser pass. Injecting "espresso button skips grinding" makes the spec fail in `Ready` on `eInCoffeeBrewingState`. | Same, with the same injected fault. |
| FailureDetector | Liveness bug in `NodesShutDownButNotDetected`. | Same. |
| Raft | The five `*Reliable` tests pass. The three `*Unreliable` tests (leader crashes, spurious election timeouts) fail SafetyLeaderCompleteness: an entry "was committed before but not in the new leader's log", after about 2,000 to 4,000 schedules. | Same, after a similar number of schedules. The test checks the reliable ones with 1,000 schedules each. |

What the ports had to change, and why:

- **`receive`** (a blocking wait inside a handler) becomes a state that handles the awaited
  events and defers the rest, which is what `receive` does.
- **Functions that send** (`DoGlobalCommit`, `PerformOperationOnCoffeeMaker`,
  `UnReliableSend`, Raft's server functions) are ctx helpers. P's generic
  `fun f(e: event, payload: any)` becomes one helper per event, or a loop at its only call.
  Shared test setup is a named handler or a helper.
- **Functions that end in a `goto`** (Raft's `becomeFollower`, `reset`) do their updates as
  a helper, and the handler does the `goto`. Raft's Timer, which stored an `event` value,
  sends the one event every user passes it.
- **Module substitution** (`AbstractBankServer -> BankServer`) becomes a driver per variant.
  Each test's machines must be closed over what they create, so only the `new` differs
  between drivers.
- **Payloads that were a bare int, set or machine** carry a one-field object.
- **Optional objects** (`tWithDrawReq` before the first request) are a one-element array,
  because v1 only supports `MachineId | null`.

## Layout

- `packages/tsp/src/index.ts`: the authoring API (`events`, `machine`, `spec`, `test`, `Ctx`,
  collection helpers). `tsc` infers state names, var types and event payloads, so a typo in
  any of them is a type error.
- `crates/tsp-compiler/src/`
  - `lower.rs`: collect declarations → lower handlers to IR → emit P plus a line map. It
    is a whitelist: anything it can't lower is rejected with a located error.
  - `ir.rs`: the typed program a model lowers to (machines, states, handlers, statements,
    expressions, each statement with its TS span), independent of P. `p.rs` prints it as
    P. The IR is also exposed as `Lowered::program`, for other backends.
  - `native/`: the TSP engine. `code.rs` resolves the IR to indexed code,
    `value.rs` holds copy-on-write values with P's ordering and printing, `compile.rs`
    turns each body into closures once per check, `memo.rs` caches calls to pure
    functions within a schedule, `run.rs` runs one
    schedule (a machine runs a handler at once; its sends and creates are seen one per
    step, in order, and an announce goes with whatever came before it, since it isn't a
    scheduling point), and `mod.rs` runs schedules across workers and replays the
    first bug for its trace.
  - `subset.rs`: the rejection messages (what, why, and what to write instead).
  - `check.rs`: check options, strategies and the report types, shared by the CLI and the
    engine.
  - `report.rs`: human and JSON output. `diag.rs`: TS locations and rendering.
  - `bin/tsp.rs`: the CLI. `ty.rs`: the type mapping and P's reserved words.
- `crates/tsp-compiler/examples/`: `corpus.rs` lowers every file named on stdin and
  reports panics. `native_bench.rs` measures checking cost, bug finding and search
  strategies; `search_bench.rs` measures search over a corpus of injected bugs
  ([`bench/NATIVE.md`](bench/NATIVE.md)).
- `bench/`: the engine's benchmark notes (`NATIVE.md`) and the search corpus
  (`search-corpus.json`, read by `search_bench`).

## Tests

`cargo test` runs:

- **Semantics models** (`tests/semantics/*.ts`): self-checking models whose `ctx.assert`s
  state what the TS means (integer division, enums, spread, collection helpers, short
  circuits, update order, loops, shadowing, raise, defer, exit, init fields, choose, named
  handlers, ctx helpers). They
  must pass. Then *each* assert is negated in turn, and the checker must report a bug at
  exactly that line with no generated-P location in the output. This catches lowering that
  produces P with different meaning.
- **Goldens**: `tests/lower/*.ts → *.p` and
  `tests/invalid/*.ts → *.stderr` (each must fail, every diagnostic located). Regenerate with
  `UPDATE=1 cargo test`.
- **End-to-end** (`tests/check.rs`): the KYC bug with 1 and 4 workers, spec assertion
  locations, JSON shape, enum names in trace payloads, the exact send site when a state has
  several or the send is inside a ctx helper, and liveness (`tests/liveness/retry.ts`: passes with retries; without them the run
  ends hot; with a network that always drops it stays hot forever).
- **Tutorials** (`tests/tutorials.rs`): the M3 results in the table above.
- **CLI contract** (`tests/cli.rs`): exit codes, JSON on stdout for bugs and errors, files
  with several tests, directory mode, `--emit-p`.

Robustness: `find ~/code -name '*.ts' | cargo run --release --example corpus` lowers
arbitrary TS. Over about 29,000 real-world files it reports no panics and no diagnostic
without a location. `scripts/check.sh` runs it on the repo's own TS files.

## Lowering decisions (worth reviewing)

- **`ctx.goto` and `ctx.raise` end the handler**, like `return`, because that is what P
  does. Both return `never` in the TS API, and TSP rejects code after them in the same block
  (`tsp/unreachable`). `tsc` alone doesn't flag it, because it only uses `never` for control
  flow on explicitly typed callees, and `ctx` is contextually typed.
- **Value semantics**: model data is immutable. `ctx.vars` is readonly; changes go through
  `ctx.update({...})`, a spread, or `put`/`add`/`remove`/`append` (which return new values).
  `ctx.update({ m: put(ctx.vars.m, k, v) })` lowers to the in-place `m[k] = v;`, and so
  does `x = append(x, v)` (or `put`, `add`, `remove`) on a local. A nested update,
  `put(m, k, put(getOr(m, k, d), k2, v))`, lowers to
  `if (!(k in m)) { m[k] = d; } m[k][k2] = v;` when `k` and `d` have no calls and the
  inner arguments don't read `m`; write it inline, since building the inner value in a
  `const` first copies it. A multi-field `update`
  evaluates every value before assigning, so swaps work: a field that another value in
  the update reads (directly, or by passing the ctx to a helper) goes through a temp, and
  the rest are assigned in turn. Updates are visible immediately to later reads in the
  same handler.
- **Performance tip: don't alias a var you update.** After `const seen = ctx.vars.m`,
  `ctx.update({ m: put(ctx.vars.m, k, v) })` copies the whole map, because P values are
  copy-on-write and `seen` still holds it. Read `ctx.vars.m` directly in code that updates
  `m`.
- **Var initializers and `ctx.new` fields** run in a hidden start state `TspInit`, which
  `goto`s the declared initial state. That way re-entering the initial state doesn't reset
  vars. Traces hide it. Every `ctx.new(M, {...})` must pass the same fields, because P gives a
  machine one constructor payload type.
- **Enums**: a string union becomes a P enum named after its `type` alias, or
  `Machine_var` when it is inline. P prints enum values as integers, so templates and
  `console.log` call a generated `TspName_<Enum>` function, and trace payloads are decoded
  using each event's payload type. P enum members are global, so overlapping unions, and
  members that share a name with an event, are errors that say how to fix them.
- **Numbers**: `number` → P `int`. Division truncates toward zero, as `Math.trunc(a / b)`
  would. `Float` → `float`. Fractional literals in `int` positions are rejected.
- **`m.get(k)`** is rejected because it may be `undefined`. Write `m.get(k)!` (P fails the run
  if the key is missing) or `getOr(m, k, fallback)`.
- **Names**: P's reserved words are listed in `ty.rs`, so the emitted P stays valid. A machine, state,
  event, test, function or object field with a reserved name (`state` is a common one) is
  an error. Vars and locals that collide with P names are renamed silently.
- **Exact send sites**: when one state sends the same event from several places, or a send
  is inside a ctx helper, TSP puts a hidden `print "@tsp-site N";` before it. The trace uses
  it to name the call that ran, and hides it. Other sends get no markers.
- **`ctx.halt()`** is P's `raise halt`: the machine stops, and later events to it are
  dropped. Like `goto`, it ends the handler.
- **`Math.trunc(a / b)`** on ints is `a / b`, since int division already truncates.
- `MachineId | null` is the only optional type in v1. Ambient declarations (`declare`,
  bodiless functions) are rejected: a model file holds the whole model.

## Known gaps and next steps

1. Optional objects (`T | null` for non-machine `T`), P's `any` and `event` values, and
   locals declared without a value.
2. A warning for a var aliased by a local while it is updated in place would catch the
   copies described in the performance tip, including an inner map built in a `const`
   before a nested update.
3. Show `console.log` output in traces: it lowers to P's `print`, but the engine evaluates
   it and drops the result.
4. An exhaustive mode for small models, so a pass can say "proved" instead of "no bugs in
   N schedules".

TSP pins oxc `=0.161.0` and needs Rust ≥ 1.87.

License: MIT OR Apache-2.0.
