# tsp — TypeScript front end for P models

Write P-semantics models (communicating state machines, FIFO inboxes, nondeterminism, spec
monitors) in `.ts` files with full `tsc` checking. A Rust compiler parses them with **oxc**,
enforces a pure subset, lowers them to **P**, and checks them with **Snap Pea**. Every error,
assertion and trace step is reported at the original `.ts` location.

```
model.ts ─► oxc ─► subset check + lowering ─► P source + line map ─► snappea sema + checker
                                                                            │
         human output / --json ◄── remap P lines and names to TS ◄──────────┘
```

## Status

| Milestone | State |
|---|---|
| **M0** spike | Done. Hand-written P (`spikes/kyc.p`) and the TS port (`examples/kyc/kyc.ts`) both run through snappea. Deleting `"VerifyResult"` from `Rejected.ignore` reports `unhandled-event` at the TS `Rejected:` line, and restoring it passes. |
| **M1** core subset | Done except named handlers (rejected with a clear error for now). Two self-checking semantics models exercise every construct (see Tests). 22 invalid models check the rejections. |
| **M2** spans + output | Done: bug location, every trace step (sends at their `ctx.send` call, handled events at their `on:` handler, state entries at the state), enum values printed by name, no generated-P location in any output, `--json` schema v1, exit codes 0/1/2/3. |
| **M3** tutorials | Not started. |
| **M4** liveness/perf | `hot`/`cold` lower and `--workers N` runs parallel exploration, but there is no liveness test or benchmark yet. |
| **M5** npm | Not started. |

## Use

```bash
cargo build --release
./target/release/tsp check examples/kyc/kyc.ts            # pass, exit 0
./target/release/tsp check examples/kyc/kyc.ts --json     # machine-readable
./target/release/tsp check models/                        # every model file under a directory
./target/release/tsp lower examples/kyc/kyc.ts            # print the generated P
./target/release/tsp check model.ts --workers 0 --schedules 10000 --emit-p out/
```

- `check` runs every test in the file, or only `--test <name>`. In a directory it checks every
  `.ts` file that imports from `"tsp"` (skipping `node_modules`, hidden dirs and `.d.ts`).
- `--json` prints one report object for one test, or an array of them for several. Each
  report has the shape `{ schemaVersion, status: "pass"|"bug"|"error", file, testCase,
  schedules, durationMs, bug?: { kind, message, machine, state, location, trace }, diagnostics }`.
- Exit codes: 0 pass, 1 bug found, 2 model or compile error, 3 internal error. With several
  tests, the worst result wins.
- `--workers 0` uses every core.

Editor and type checking: `packages/tsp` holds the authoring library (types and thin stubs).
`npm run --prefix packages/tsp typecheck` checks the library, `examples/` and the test models.

## Layout

- `packages/tsp/src/index.ts`: the authoring API (`events`, `machine`, `spec`, `test`, `Ctx`,
  collection helpers). `tsc` infers state names, var types and event payloads, so a typo in
  any of them is a type error.
- `crates/tsp-compiler/src/`
  - `lower.rs`: collect declarations → lower handlers → emit P plus a line map. It is a
    whitelist: anything it can't lower is rejected with a located error.
  - `subset.rs`: the rejection messages (what, why, and what to write instead).
  - `check.rs`: snappea `sema::compile` + parallel `Checker::explore`/`finish`, with results
    remapped to TS.
  - `report.rs`: human and JSON output. `diag.rs`: TS locations and rendering.
  - `bin/tsp.rs`: the CLI. `ty.rs`: the type mapping and P's reserved words.
- `crates/tsp-compiler/examples/`: `spike.rs` dumps snappea's raw result for a `.p` or `.ts`
  file. `corpus.rs` lowers every file named on stdin and reports panics.

## Tests

`cargo test` runs:

- **Semantics models** (`tests/semantics/*.ts`): self-checking models whose `ctx.assert`s
  state what the TS means (integer division, enums, spread, collection helpers, short
  circuits, update order, loops, shadowing, raise, defer, exit, init fields, choose). They
  must pass. Then *each* assert is negated in turn, and the checker must report a bug at
  exactly that line with no generated-P location in the output. This catches lowering that
  produces P with different meaning.
- **Goldens**: `tests/lower/*.ts → *.p` (the generated P must also compile in snappea) and
  `tests/invalid/*.ts → *.stderr` (each must fail, every diagnostic located). Regenerate with
  `UPDATE=1 cargo test`.
- **End-to-end** (`tests/check.rs`): the KYC bug with 1 and 4 workers, spec assertion
  locations, JSON shape, enum names in trace payloads.
- **CLI contract** (`tests/cli.rs`): exit codes, JSON on stdout for bugs and errors, files
  with several tests, directory mode, `--emit-p`.

Robustness: `find ~/code -name '*.ts' | cargo run --release --example corpus` lowers
arbitrary TS. Over about 29,000 real-world files it reports no panics and no diagnostic
without a location. CI runs it on the repo and the TypeScript lib files.

## Lowering decisions (worth reviewing)

- **`ctx.goto` and `ctx.raise` end the handler**, like `return`, because that is what P
  does. Both return `never` in the TS API, and tsp rejects code after them in the same block
  (`tsp/unreachable`). `tsc` alone doesn't flag it, because it only uses `never` for control
  flow on explicitly typed callees, and `ctx` is contextually typed.
- **Value semantics**: model data is immutable. `ctx.vars` is readonly; changes go through
  `ctx.update({...})`, a spread, or `put`/`add`/`remove`/`append` (which return new values).
  `ctx.update({ m: put(ctx.vars.m, k, v) })` lowers to the in-place `m[k] = v;`. A
  multi-field `update` evaluates every value before assigning, so swaps work. Updates are
  visible immediately to later reads in the same handler.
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
- **Names**: P's reserved words come from snappea's lexer (`ty.rs`). A machine, state,
  event, test or function with a reserved name is an error. Vars and locals that collide
  with P names are renamed silently.
- `MachineId | null` is the only optional type in v1. Ambient declarations (`declare`,
  bodiless functions) are rejected: a model file holds the whole model.

## Known gaps and next steps

1. Named handlers (`on: { Ping: onPing }`). This needs a usable TS type for a handler declared
   outside `machine(...)`.
2. A send step with several `ctx.send` calls of the same event in one state points at the
   first one.
3. Liveness tests (hot/cold) and a benchmark against hand-written P (M4).
4. Port the P tutorials (M3), starting with ClientServer.
5. Ask Stephen Crowe about the stability of `sema::compile`, `Checker::explore`/`finish`,
   `CheckerOptions` and the `.trace.json` detail keys (0.3.x). This crate pins
   `snappea = "=0.3.0"` and oxc `=0.161.0`.

Snap Pea 0.3.0 needs Rust ≥ 1.87.

License: MIT OR Apache-2.0.
