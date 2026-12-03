# `tsp` CLI reference

The `tsp` binary is built from `crates/tsp-compiler` (`cargo build --release` puts it at
`target/release/tsp`; `scripts/setup.sh --install` puts it on your PATH).

```
tsp check <file.ts|dir> [--test <name>] [--schedules N] [--max-steps N] [--seed N]
          [--workers N] [--strategy auto|random|pct|pos] [--pct-depth N] [--json]
          [--emit-p <dir>]
tsp lower <file.ts> [-o out.p]
tsp list-tests <file.ts> [--json]
```

## `tsp check`

Lowers each model file and checks its tests by running many schedules (interleavings
and nondeterministic choices) on TSP's engine. It stops a test at its first bug and
prints the failing schedule as a trace, at TS locations.

| Option | Default | Meaning |
|---|---|---|
| `<file.ts>` | | One model file. |
| `<dir>` | | Every `.ts` file under it that imports from `"tsp"`, skipping `node_modules`, hidden directories and `.d.ts` files. |
| `--test <name>` | every test | Check one test (the exported `test(...)` name). |
| `--schedules N` | 1000 | Schedules to run per test. |
| `--max-steps N` | 10000 | Steps per PCT or POS schedule; random schedules get 10N. A schedule that reaches the bound ends without a bug, unless a spec is in a hot state (a liveness bug). |
| `--seed N` | 0 | Seed for the schedule generator. The same seed, schedules and strategy give the same result. |
| `--workers N` | 0 (every core) | Checker threads. The result (bug, schedule index, trace) doesn't depend on it. |
| `--strategy` | `auto` | How schedules are chosen; see below. |
| `--pct-depth N` | 10 | PCT's priority change points per schedule. `auto` uses N, 2N, 3N and N. |
| `--json` | off | Machine-readable output on stdout (see below). |
| `--emit-p <dir>` | off | Also write each model as P source to `<dir>/<stem>.p`. Checking doesn't use it. |

### Strategies

- `auto`: takes turns between a random schedule and PCT at depths 10, 20, 30 and 10
  (with `--pct-depth N`: N, 2N, 3N, N), and
  skews each schedule's `chooseBool`/`choose` toward low or high values, so some
  schedules are full of injected faults and others free of them. Use this unless you are
  measuring something.
- `random`: independent uniformly random schedules.
- `pct`: PCT with 10 priority change points per schedule (`--pct-depth`) (random machine priorities that
  change at random steps). Good at deep orderings.
- `pos`: partial order sampling (random priorities per pending action, redrawn for the
  actions that race with the one that ran).

### Limits that turn into bugs

A step that does more than 1,000,000 units of work (loop iterations, calls, transitions,
sends) without reaching a scheduling point, or calls nested 1,000 deep, stops the
schedule with an `error` bug that says so. This catches infinite loops and runaway
recursion instead of hanging.

### Human output

A pass:

```
pass tcMain: no bugs in 1000 schedules (2 ms)
```

A bug: the kind, message and location, then the trace. Each step names the machine
instance (`Client(6)`), what happened, the payload with enum values by name, and the TS
line:column it came from. Long traces (liveness bugs can run to the step bound) show the
first 40 and last 60 steps; `--json` has every step.

```
bug in tcMultipleClientsNoFailure (assertion): Assertion Failed: Record read is not same ...
  at examples/tutorials/twoPhaseCommit.ts:432:11 (Client in state ConfirmTransaction)
found after 279 schedules (31 ms)

trace:
    1. AtomicityInvariant was created.  291:14
   ...
   18. Client(6) sends eWriteTransReq { client: Client(6), trans: { ... } } to Coordinator(5)  411:9
```

With several tests or files, each report is printed in turn, followed by a
`N tests: P pass, B bug, E error` summary. Color is on for terminals; set `NO_COLOR` to
turn it off.

Lowering errors print as `file:line:col: error[tsp/code]: message`, with the source line,
a caret and a `help:` line saying what to write instead. Every diagnostic has a location.

### JSON output (`--json`)

One report object for a single test, or an array of them for several. Schema version 1
(`schemaVersion` changes only on breaking edits):

```jsonc
{
  "schemaVersion": 1,
  "status": "pass" | "bug" | "error",
  "file": "examples/kyc/kyc.ts",
  "testCase": "tcMain",             // null if no test could be picked
  "schedules": 1000,                // schedules run (for a bug: up to and including it)
  "durationMs": 2,
  "bug": {                          // only when status is "bug"
    "kind": "assertion" | "unhandled-event" | "deadlock" | "liveness" | "error",
    "message": "...",
    "machine": "Client",            // the machine or spec type
    "state": "ConfirmTransaction",
    "location": Location | null,
    "trace": [Step, ...]
  },
  "diagnostics": [Diagnostic, ...]  // for status "error"
}
```

- `Location`: `{ file, line, column, endLine, endColumn }` (1-based).
- `Step`: `{ step, kind, machine, state, event, target, payload, text, location }`.
  `kind` is one of `create`, `enter`, `send`, `dequeue`, `receive` (an event a handler
  waiting in `ctx.receive` takes), `raise`, `announce`, `monitor`, `halt`, `bug`. `payload` is the event payload as JSON (enum values as their names,
  machines as `"Name(id)"`); `text` is the one-line description the human output shows.
- `Diagnostic`: `{ severity, code, message, help, location }`. `code` is stable
  (`tsp/no-async`, `tsp/unknown-event`, ...).

A file that fails to lower produces a report with `status: "error"` and its diagnostics.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Every test passed. |
| 1 | A bug was found. |
| 2 | A model or usage error: the model doesn't lower, a test name is wrong, bad flags. |
| 3 | Internal error: a bug in TSP. Report it with the model. |

With several tests, the worst result wins (3 > 2 > 1 > 0).

## `tsp lower`

Prints the model as P source (or writes it to `-o out.p`). For reading, or for use with
P's own tools; `tsp check` doesn't need it. `ctx.receive` prints as P's `receive`; a
`waiting` state prints as an ordinary state. Names P reserves get a `tsp_` prefix, and a
union member P can't share (one in several unions, or named like an event) is printed as
`<Union>_<member>`. Exits 2 with diagnostics if the model doesn't lower.

## `tsp list-tests`

Prints the model's test names, one per line, or with `--json` an array of
`{ name, location }`.

## Recipes

```bash
tsp check models/                                  # every model under a directory
tsp check model.ts --test tcRetry --schedules 20000
tsp check model.ts --json | jq '.bug.trace[-5:]'   # the last steps of a failing trace
tsp check model.ts --seed 7 --workers 1            # reproduce a run exactly
tsp check model.ts --strategy pct --max-steps 2000 # deep orderings, shorter schedules
tsp check model.ts --strategy pct --pct-depth 30   # bugs that need more reorderings
```

In CI, run `tsp check <dir> --json` and fail on a non-zero exit code; the JSON has
everything needed to show the failing trace.
