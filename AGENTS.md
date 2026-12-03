# AGENTS.md: working on TSP

Orientation for coding agents (and people) picking up this repo. Read this first, then
the doc for the area you're touching.

## What TSP is

TSP lets you write **P-semantics models** (communicating state machines with FIFO inboxes,
nondeterministic choices and spec monitors) in ordinary TypeScript, with full `tsc` and
editor support, and checks them with **TSP's own native engine**, written in Rust. A model
is a `.ts` file that imports from `"tsp"`; `tsp check model.ts` runs many schedules of
each test and reports any assertion failure, unhandled event, liveness violation or
runtime error with a trace at the original TS locations.

Pipeline: `model.ts` → oxc parse → subset check and lowering (`lower.rs`) → typed IR
(`ir.rs`) → native engine (`native/`) → report (`report.rs`). `tsp lower` can also print
the IR as P source (`p.rs`), but checking doesn't use P or any external checker.

It exists because P's own checker was far too slow for modeling large architectures:
TSP checks a schedule 126–460× faster than `p check` on P's tutorials, and finds the
Raft bugs in under a second that `p check`'s default search misses in 5 minutes (see
[bench/PCHECK.md](bench/PCHECK.md)).

## Ground rules

- **Personal side project, public repo.** Keep it on personal accounts and hardware. The
  GitHub repo is public, so everything committed is public: no secrets, local paths or
  personal details. Don't publish packages (npm, crates.io) without the owner's say-so.
- **Generic examples only.** Example and test models stay generic: payments, identity
  checks, generic vendors, P's tutorials. Never include employer-proprietary flows,
  systems or names.
- **Be gentle with memory.** Heavy runs have frozen the dev machine before.
  - Never run heavy jobs in parallel (two builds, a build and a benchmark, two benchmarks).
  - Build with `-j 4` (the scripts default to `JOBS=4`).
  - Benchmarks: at most 4 threads, with the RSS watchdog:
    `--threads 4 --max-rss-mb 3000` for `search_bench`.
  - Wrap long or risky runs in a timeout, e.g. `perl -e 'alarm 600; exec @ARGV' <cmd>`
    (macOS has no `timeout`).
- **Commits:** imperative subject line, a body that says what changed and why. Run
  `scripts/check.sh` before committing.

## Setup

```bash
scripts/setup.sh            # checks Rust ≥ 1.87, builds target/release/tsp, npm ci, smoke test
scripts/setup.sh --install  # also cargo-installs tsp onto PATH
scripts/check.sh            # before committing: fmt, clippy -D warnings, tests, TS typecheck, corpus
scripts/check.sh --fast     # fmt, clippy and tests only
```

Node/npm is only needed for the authoring package's typecheck (`packages/tsp`); the
compiler and checker are pure Rust.

## Repo map

| Path | What's there |
|---|---|
| `crates/tsp-compiler/src/lower.rs` | The big one (~5k lines): collects declarations, enforces the subset, lowers handlers to IR, emits P and a line map. A whitelist: anything it can't lower is a located error. |
| `crates/tsp-compiler/src/ir.rs` | The typed IR: machines, specs, states, handlers, statements, expressions, each with its TS span. |
| `crates/tsp-compiler/src/native/` | The engine. `split.rs` cuts bodies at each `receive` into blocks; `code.rs` resolves IR to indexed code; `compile.rs` turns bodies into closures; `run.rs` runs one schedule; `mod.rs` plans strategies and runs schedules across workers; `value.rs` and `slots.rs` are P values (copy-on-write; sets and maps in P's slot order); `memo.rs` caches pure calls. |
| `crates/tsp-compiler/src/check.rs` | `CheckOptions`, `Strategy`, and the report types (`CheckReport`, `Bug`, `TraceStep`). |
| `crates/tsp-compiler/src/report.rs` | Human and JSON output. `diag.rs`: diagnostics and TS locations. `subset.rs`: rejection messages. `ty.rs`: types and P reserved words. `p.rs`: P printer. |
| `crates/tsp-compiler/src/bin/tsp.rs` | The CLI. |
| `crates/tsp-compiler/tests/` | Integration tests (see below) and their model files. |
| `crates/tsp-compiler/examples/` | `native_bench.rs`, `search_bench.rs` (benchmarks), `corpus.rs` (lowering robustness). |
| `packages/tsp/src/index.ts` | The authoring API (`events`, `machine`, `spec`, `test`, `ctx`, collection helpers). Types only matter; the functions are stubs. |
| `examples/` | `payments/payments.ts` (retries and idempotency), `kyc/kyc.ts` (an identity check with a flaky vendor) and `tutorials/` (ports of five P tutorials, MIT). |
| `bench/` | `PCHECK.md` (against P's own checker), `NATIVE.md` (engine design notes and measurements) and `search-corpus.json` (read by `search_bench`). |
| `skills/tsp/` | A skill for agents that *use* TSP (write, port, check models). Keep it in step with `docs/MODELING.md` and `docs/CLI.md` when the API or CLI changes. |
| `docs/` | [CLI.md](docs/CLI.md), [MODELING.md](docs/MODELING.md), [ARCHITECTURE.md](docs/ARCHITECTURE.md). |

## Tests

`cargo test -j 4` (about a minute) runs:

- `tests/check.rs`: end-to-end checks, JSON shape, trace locations, liveness, and the
  **semantics models** (`tests/semantics/*.ts`): self-checking models that must pass, then
  each `ctx.assert` is negated in turn and must fail at exactly its line.
- `tests/tutorials.rs`: the P tutorial results (passes, injected faults, Raft's bug).
- `tests/native.rs`: engine specifics: strategies, worker independence, work bounds,
  announce timing, float comparison.
- `tests/golden.rs`: `tests/lower/*.ts → *.p` and `tests/invalid/*.ts → *.stderr`.
  Regenerate with `UPDATE=1 cargo test --test golden` and review the diff.
- `tests/cli.rs`: the CLI contract (exit codes, JSON, directory mode, `--emit-p`).
- Unit tests in `native/slots.rs`.

## Common tasks

- **Support a new TS construct:** lower it in `lower.rs` to existing IR if possible; if it
  needs new IR, add it to `ir.rs`, print it in `p.rs`, resolve it in `native/code.rs` and
  run it in `native/compile.rs`. Add a case to a semantics model (`tests/semantics/`)
  that asserts what it means, and a golden if the P output matters.
- **Reject something with a better message:** add a constructor in `subset.rs` with a
  stable `tsp/<code>`, a `help` that says what to write instead, and a
  `tests/invalid/<name>.ts` + `.stderr` golden.
- **Change engine semantics:** `native/run.rs` (steps, sends, specs, liveness) or
  `native/compile.rs` (expressions and statements). P's semantics are the reference: if
  behavior differs from P, TSP is wrong. Add a test in `tests/native.rs` and keep
  `tests/tutorials.rs` passing.
- **Change search:** `native/mod.rs` (`Plan`, `auto` cycle, PCT depths, skew). Measure
  with `search_bench` before and after; see the measurement notes in `bench/NATIVE.md`.
- **Change output:** `report.rs`. The JSON schema is a contract (`schemaVersion`); additive
  changes are fine, breaking ones bump the version. Update [docs/CLI.md](docs/CLI.md).

## Benchmarks

```bash
cargo build --release --examples -j 4
perl -e 'alarm 1800; exec @ARGV' ./target/release/examples/native_bench --seeds 5 --schedules 2000
perl -e 'alarm 3600; exec @ARGV' ./target/release/examples/search_bench run --seeds 20 --cap 5000 --threads 4 --max-rss-mb 3000
```

One at a time, never alongside a build.

## Style

Code comments and docs are plain, specific English: say what the code does and why, give
the number rather than an adjective, no filler. Match the surrounding code. Errors for
model authors say what was found, why it can't be modeled, and what to write instead.
