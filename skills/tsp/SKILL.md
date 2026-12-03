---
name: tsp
description: Write, port and check P-style state-machine models in TypeScript with TSP (`tsp check`, `import ... from "tsp"`). Use this whenever a task involves modeling a distributed system, protocol or workflow as communicating state machines to find races, lost messages, deadlocks or liveness bugs; porting a P (p-org/P) project to TS; or reading `tsp check` output, traces and errors (`tsp/<code>`), even if the user only says "model this flow", "check this protocol for races" or "why does tsp report a deadlock".
---

# TSP: models in TypeScript, checked natively

TSP lets you write P-semantics models (machines with FIFO inboxes, nondeterministic
choices, spec monitors) as ordinary `.ts` files that import from `"tsp"`, and checks them
with a native engine: `tsp check model.ts` runs thousands of schedules per second and
reports any failed assertion, unhandled event, deadlock or liveness violation with a trace
at the TS line and column. The TS is never executed: the CLI parses it, enforces a small
pure subset, and runs the result. So two checks matter: `tsc` (types) and `tsp check`
(the subset and the behavior).

Full references, in the TSP repo (github.com/donutboyband/tsp): `docs/MODELING.md`
(API, data, subset, patterns), `docs/CLI.md` (flags, JSON schema, exit codes),
`examples/` (generic models and five ported P tutorials). Read them when this page
doesn't answer something; don't guess at syntax the subset may reject.

## Setup

- **CLI:** `tsp` on PATH, or build it from a TSP checkout: `scripts/setup.sh` (Rust ≥
  1.87) gives `target/release/tsp`; `scripts/setup.sh --install` puts it on PATH.
- **Types:** the `tsp` package isn't on npm. Point a `tsconfig.json` next to the models at
  the checkout's `packages/tsp/src/index.ts`:

  ```json
  {
    "compilerOptions": {
      "target": "ES2022", "module": "NodeNext", "moduleResolution": "NodeNext",
      "strict": true, "noEmit": true, "skipLibCheck": true, "allowUnreachableCode": false,
      "paths": { "tsp": ["<path to tsp checkout>/packages/tsp/src/index.ts"] }
    },
    "include": ["**/*.ts"]
  }
  ```

  `tsp check` itself needs no tsconfig or Node; `tsc` is for editor errors and types.

## The loop

1. **Model** the system: one machine per actor, events for messages, nondeterminism for
   everything the environment decides (drops, crashes, timeouts, user input), specs for
   what must always or eventually hold.
2. **`tsc -p .`** and **`tsp check model.ts --json`**. Fix errors before reading results:
   a `tsp/<code>` error names the construct, why it can't be modeled, and what to write.
3. **On a bug,** read the trace bottom-up (the last steps are the violation) and decide
   whether it's a real bug in the design or a modeling mistake (a missing `ignore`, a
   spec that's too strict, an environment that's too hostile). Say which, with the trace
   steps that show it.
4. **On a pass,** prove the spec has teeth: break the model the way the spec should catch
   (remove the retry, skip the idempotency check) and confirm `tsp check` fails with the
   expected message. A spec that never fails checks nothing.
5. Raise `--schedules` (default 1000) before trusting a pass on a large model; 10,000+
   is cheap.

Exit codes: 0 pass, 1 bug, 2 model or compile error, 3 internal error.

## A model

```ts
import { events, machine, spec, test, add, type MachineCtx, type MachineId } from "tsp";

export const E = events<{
  Charge: { from: MachineId; id: number };
  Charged: { id: number };
  Paid: { id: number }; // announced to specs
}>();

// The payment service: charges each id once, however often it's asked.
export const Service = machine(E)({
  vars: { done: new Set<number>() },
  initial: "Serve",
  states: {
    Serve: {
      on: {
        Charge: (ctx, e) => {
          if (!ctx.vars.done.has(e.id)) {
            ctx.update({ done: add(ctx.vars.done, e.id) });
            ctx.announce("Paid", { id: e.id });
          }
          // the network may lose the reply
          if (ctx.chooseBool()) {
            ctx.send(e.from, "Charged", { id: e.id });
          }
        },
      },
    },
  },
});

type Ctx = MachineCtx<typeof E, { service: MachineId | null }, string>;

// Sends a charge and waits for the reply (a ctx helper may receive, like a P function).
function charge(ctx: Ctx, id: number) {
  ctx.send(ctx.vars.service!, "Charge", { from: ctx.self, id });
  ctx.receive("Charged");
}

export const Checkout = machine(E)({
  vars: { service: null as MachineId | null },
  initial: "Pay",
  states: {
    Pay: {
      entry: (ctx) => {
        ctx.update({ service: ctx.new(Service) });
        charge(ctx, 1);
      },
    },
  },
});

// Safety: no id is paid twice.
export const PaidOnce = spec(E)({
  observes: ["Paid"],
  vars: { paid: new Set<number>() },
  initial: "Watch",
  states: {
    Watch: {
      on: {
        Paid: (ctx, e) => {
          ctx.assert(!ctx.vars.paid.has(e.id), `payment ${e.id} was charged twice`);
          ctx.update({ paid: add(ctx.vars.paid, e.id) });
        },
      },
    },
  },
});

export const tcCheckout = test({ main: Checkout, machines: [Checkout, Service], assert: [PaidOnce] });
```

This one has a bug on purpose: a lost reply leaves `Checkout` waiting in `ctx.receive`
forever, which `tsp check` reports as a **deadlock**. The fix is the design's, not the
checker's: a timer and a retry with the same id (see the patterns below).

## The API in one table

| Write | Means |
|---|---|
| `events<{ A: {...}; B: void }>()` | The model's events, once. Every send and handler is typed against it. |
| `machine(E)({ vars, initial, states })` | A machine. `machine(E)<Vars, States>(...)` declares the types; else they're inferred from `vars`. |
| `states: { S: { entry, exit, on, ignore, defer } }` | `on: { A: (ctx, payload) => ... }`; `ignore: ["B"]` drops B here, `defer: ["B"]` keeps it queued. |
| `ctx.vars.x`, `ctx.update({ x, y })` | Read and assign vars (all values computed before any is assigned). |
| `ctx.send(to, "A", payload)`, `ctx.announce("A", payload)` | Message a machine; tell specs without sending. |
| `ctx.new(M, { var: v })` | Create a machine; returns its `MachineId`. |
| `ctx.goto("S")`, `ctx.raise("A", p)`, `ctx.halt()` | End the handler: change state, handle `A` now, stop the machine. |
| `const r = ctx.receive("A")`, `ctx.receive({ A: (a) => {...}, B: () => {...} })` | Wait mid-handler for an event (P's `receive`); other events stay queued. |
| `ctx.chooseBool()`, `ctx.choose(n)`, `ctx.choose(collection)` | Nondeterminism: the checker explores the alternatives. |
| `ctx.assert(cond, msg)`, `ctx.self` | Fail the run; this machine's id. |
| `spec(E)({ observes, vars, initial, states })` | A monitor. States may be `hot: true` (must be left eventually) or `cold: true`. A spec's ctx has `vars`, `update`, `goto`, `assert`. |
| `export const tcX = test({ main, machines, assert })` | A test named by its export. `machines` lists every machine it can create; `assert` its specs. Either may be a const list or spread one. |

Data: `number` (P int; `/` truncates), `Float`, `boolean`, `string`, string-literal
unions (P enums), `MachineId | null`, object types (P named tuples, copied on
assignment), `ReadonlyArray`, `ReadonlySet`, `ReadonlyMap`. Collections are immutable:
change them with `put(m, k, v)` / `put(a, i, v)`, `add(s, v)`, `remove(c, k)`,
`append(a, v)` and store the result with `ctx.update`. Read maps with `m.get(k)!` or
`getOr(m, k, fallback)`. `new Set<T>([...])` and `new Map<K, V>([[k, v]])` take entries.

Module `const`s can be any value computable without `ctx` (`const QUORUM =
Math.trunc(N / 2) + 1`); `vars` can spread a const object or a helper's result, so
machines share var declarations. Plain functions (no ctx) are pure helpers; functions
that take a ctx first are **ctx helpers**: they can send, update vars, receive and
return values, but not `goto`, `raise` or `halt` (return a value and let the handler act).

## The subset: what to write instead

The checker can only explore what it can see, so models are pure and explicit. These are
rejected with a located error: async/promises/timers (a timer is a machine that answers
`StartTimer` with `Timeout`), `Math.random`/`Date` (use `ctx.choose*`), classes, `this`,
closures and functions as values, exceptions, mutating vars or collections (use the
helpers), `??` and `?.`, destructuring, C-style `for` and `do…while` (use `while` and
`for…of`), interfaces, generics in helpers, `any`, and module state other than `const`.

Waiting has rules, because a wait suspends the whole handler:

- `ctx.receive(...)`, and calls to ctx helpers that receive, go where a statement goes or
  as the whole value of a `const`, `let` or assignment: `const r = ask(ctx)`, not
  `ask(ctx) + 1`.
- Not in exit handlers or specs; no `return` inside a receive case; a waiting helper can't
  call itself (use a loop).

## Patterns

- **Lossy network:** `if (ctx.chooseBool()) { send }` on the receiving side, or a
  network machine in between. Bound drops with a counter if a spec needs progress, or
  every retry can be starved (a liveness bug that says more about the environment than
  the design).
- **Request and reply:** send, then `ctx.receive("Reply")` (in the handler or a helper).
  A reply that never comes is reported as a deadlock with no spec needed.
- **Timeout and retry:** a Timer machine; the client receives `{ Reply: ..., Timeout:
  ... }` in a loop and resends on `Timeout`. The checker decides when the timer fires
  relative to everything else, which is the race worth testing. A retry means duplicate
  replies and stale timeouts arrive later: `ignore` them in the states that follow, or
  they're unhandled-event bugs.
- **Crash:** `ctx.halt()` on a nondeterministic choice, or a failure-injector machine.
- **Safety spec:** observe the relevant events (announce internal ones) and assert the
  invariant on each.
- **Liveness spec:** a `hot` state for "waiting for X" that moves to a cold state when X
  happens. A run that ends in, or stays too long in, a hot state is a liveness bug.
- **Scenarios:** one driver machine per test, each building a different setup.

## Reading results

`--json` gives `{ status: "pass"|"bug"|"error", testCase, schedules, bug?: { kind,
message, machine, state, location, trace: [step] }, diagnostics }`. Bug kinds:

- `assertion`: a `ctx.assert` failed (in a machine or spec).
- `unhandled-event`: an event arrived in a state with no handler and no `ignore`/`defer`.
  Often a modeling gap (a late reply after a timeout): decide whether the state should
  ignore it, defer it, or whether the design really mishandles it.
- `deadlock`: the run ended with a machine waiting in `ctx.receive` (or a `waiting: true`
  state) and nothing else able to run: the awaited event was lost or never sent.
- `liveness`: a spec was hot at the end of the run or for too long.
- `error`: a runtime error (missing map key, index out of range, a step over the work
  bound) at its location.

Each trace step has `kind` (`create`, `enter`, `send`, `dequeue`, `receive`, `raise`,
`announce`, `monitor`, `halt`, `bug`), `machine`, `state`, `event`, `payload` and a TS
`location`. When you report a bug, quote the few steps that cause it, not the whole trace.

## Search settings

`tsp check` uses every core by default and the same `--seed`, `--schedules` and
`--strategy` reproduce a result exactly, whatever the worker count. `--strategy auto`
(default) mixes random schedules with PCT at several depths and finds every bug in P's
tutorials; keep it unless you have a reason. `--strategy pct --pct-depth N` searches
deeper orderings (default N = 10; low depths like 3 miss bugs that need more
reorderings). `--max-steps N` bounds a schedule; lower it for models with long idle
loops. `--test name` checks one test; a directory checks every model file in it.

## Porting from P

| P | TSP |
|---|---|
| `event e: T;` | a key of the `events<{...}>()` map; a bare `int` payload becomes `{ n: number }` |
| `machine M { var x: int; start state S {...} }` | `machine(E)({ vars: { x: 0 }, initial: "S", states: { S: {...} } })` |
| `on e do (p) {...}`, `on e goto S`, `ignore e`, `defer e` | `on: { e: (ctx, p) => ... }`, `e: (ctx) => ctx.goto("S")`, `ignore: ["e"]`, `defer: ["e"]` |
| `receive { case e: (p) {...} }` | `ctx.receive({ e: (p) => {...} })`, in handlers or ctx helpers |
| `fun f(...)` that sends or receives | a ctx helper `function f(ctx, ...)` |
| a function that ends in `goto` or `raise halt` | a helper that does the work and returns; the handler does the `goto`/`halt` |
| `goto S, payload` | store the payload in a var, then `ctx.goto("S")` (goto carries none) |
| `$`, `choose(n)`, `choose(set)` | `ctx.chooseBool()`, `ctx.choose(n)`, `ctx.choose(set)` |
| `announce e, p;`, `spec S observes e {...}` | `ctx.announce("e", p)`, `spec(E)({ observes: ["e"], ... })` |
| `hot state`, `cold state` | `hot: true`, `cold: true` |
| `new M(payload)` | `ctx.new(M, { ...vars to set })`: every creation of `M` passes the same fields |
| `test tc [main=M]: assert S in (union ...)` | `export const tc = test({ main: M, machines: [...], assert: [S] })` |
| module substitution (`A -> B`) | one driver machine per variant |
| `fun f(e: event, payload: any)` | one helper per event, or a loop at its only call |

Port test by test and check each against P's documented result (passes, the bug it
should find) before moving on.

## Gotchas

- `m.get(k)` needs `!` or `getOr`; a missing key fails the run.
- Don't alias a var you're about to update (`const m = ctx.vars.m` then
  `ctx.update({ m: put(ctx.vars.m, ...) })` copies the whole map); read `ctx.vars.m`
  directly.
- Empty collections and `null` need their type: `[] as ReadonlyArray<number>`,
  `null as MachineId | null` (or declare `machine(E)<Vars, States>`). Non-empty ones and
  `new Set<number>()` don't.
- `goto`, `raise` and `halt` end the handler; code after them is rejected as unreachable.
