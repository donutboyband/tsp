# Writing models

A TSP model is a `.ts` file that imports from `"tsp"`. It declares events, machines,
spec monitors and tests, and `tsp check` explores many interleavings of it. The semantics
are P's: if you know P, everything here maps one to one (the table below). If you don't,
read [P's docs](https://p-org.github.io/P/) on state machines for the mental model.

Worked examples: [`examples/payments/payments.ts`](../examples/payments/payments.ts)
(retries and idempotency), [`examples/kyc/kyc.ts`](../examples/kyc/kyc.ts) (an identity
check with a flaky vendor and a timeout) and the five P tutorials in
[`examples/tutorials/`](../examples/tutorials/) (client/server, two-phase commit, an
espresso machine, a failure detector, Raft).

## When to use it

Model a system when its bugs live in **interleavings**: messages that race, arrive late,
get lost or duplicated, components that crash or time out, retries that overlap. Typical
targets:

- **Payments:** no double charge under retries and timeouts; refunds never exceed the
  charge; a ledger and a processor agree after failures.
- **Identity checks and other vendor calls:** a late vendor answer after a timeout; a
  decision made without a passing check; a stuck application (liveness).
- **Workflows and sagas:** every step either completes or compensates; no step runs twice.
- **Replication and consensus:** leaders, quorums, logs (see the Raft tutorial).
- **Distributed transactions:** atomicity across participants (see two-phase commit).

You describe each component as a state machine and the property as a spec; the checker
finds a schedule that breaks it, or runs out of schedules without one. It is testing,
not proof: "no bugs in 10,000 schedules" is strong evidence, not a guarantee.

## The pieces

| TS | P | Notes |
|---|---|---|
| `const E = events<{ Pay: {...}; Done: void }>()` | `event` declarations | One event map per model; every send and handler is typed against it. |
| `machine(E)({ vars, initial, states })` | `machine` | `vars` gives initial values (and the types). |
| `states: { S: { entry, exit, on, ignore, defer, waiting } }` | `state S { entry; exit; on e do; ignore; defer }` | `on` maps event names to `(ctx, payload) => void`. `waiting: true` marks a state as a wait: a run that ends there is a deadlock. |
| `spec(E)({ observes, vars, initial, states })` | `spec ... observes` | States may be `hot: true` (must leave) or `cold: true`. |
| `export const tcX = test({ main, machines, assert })` | `test tcX [main=...]: assert ... in (union ...)` | The export name is the test name. `machines` lists every machine the test can create. Either list may be a module const (`const SPECS = [Safety, Progress]`) or spread one (`assert: [...SPECS, Extra]`). |

### `ctx` in a machine handler

| Call | Does |
|---|---|
| `ctx.vars.x` | Read a var (readonly). |
| `ctx.update({ x: v, y: w })` | Assign vars. Values are evaluated before any is assigned, so swaps work. |
| `ctx.send(target, "Ev", payload)` | Enqueue on `target`'s inbox. |
| `ctx.announce("Ev", payload)` | Tell the specs, without sending. |
| `ctx.new(M, { var: v })` | Create a machine, setting some of its vars; returns its `MachineId`. |
| `ctx.goto("S")` | Leave the handler and move to state `S` (runs `exit`, then `S`'s `entry`). |
| `ctx.raise("Ev", payload)` | Leave the handler and handle `Ev` now, before the inbox. |
| `const r = ctx.receive("Ev")` | Wait here, in the middle of the handler, for `Ev`, and take its payload (P's `receive`). |
| `ctx.receive({ A: (a) => {...}, B: () => {...} })` | Wait for the first of several events and run its case. |
| `ctx.halt()` | Stop this machine; later events to it are dropped. |
| `ctx.chooseBool()`, `ctx.choose(n)`, `ctx.choose(collection)` | Nondeterminism: the checker explores the alternatives. |
| `ctx.assert(cond, message)` | Fail the check when `cond` is false. |
| `ctx.self` | This machine's id. |

`goto`, `raise` and `halt` end the handler; code after them is rejected as unreachable.
A spec's `ctx` has only `vars`, `update`, `goto` and `assert`.

### Execution model

Each machine handles one event at a time, to completion. Its sends, creates and announces
take effect in order, and other machines can run between them: that's where races come
from. An event that arrives in a state with no handler for it, and that the state doesn't
`ignore` or `defer`, is an **unhandled-event** bug. `defer` leaves it in the inbox for a
later state; `ignore` drops it.

A machine that has to wait for a reply calls `ctx.receive`, P's blocking `receive`. The
handler stops there and goes on when the event arrives, with its locals as they were;
until then every other event stays queued (even ones the state ignores), and the state's
exit and entry don't run. It works anywhere in a state's entry or event handler: in an
`if`, a `switch` and in `while` and `for…of` loops. Write it as a statement, or as the
whole value of a `const`, `let` or assignment (`const r = ctx.receive("Reply")`); with
several events, pass an object of cases. A `return` inside a case isn't allowed, since in
P it would end the whole handler; a `goto` in a case ends the handler as anywhere else.
Exit handlers and specs can't receive.

A ctx helper can receive too, like a P function, so a request-and-reply exchange can be
written once: `function ask(ctx, to): number { ctx.send(to, "Req", ...); const r =
ctx.receive("Resp"); return r.v; }`. A helper that waits, or calls one that does, is
called like `ctx.receive` itself: as a statement or as the whole value of a `const`, `let`
or assignment, from an entry, an event handler or another such helper, not from an exit
handler. It can't call itself (use a loop).

If a run ends, with no machine able to run, while a machine is waiting in a `receive`,
that's a **deadlock** bug: the reply never came. A state marked `waiting: true` counts the
same way, for models that wait in a state of their own instead. A machine idle in an
ordinary state at the end of a run is fine.

Specs see the events they `observe`, from sends and announces, synchronously. A spec that
is in a `hot` state when the run ends, or that stays hot forever, is a **liveness** bug.

## Data

| TS type | Meaning |
|---|---|
| `number` | P `int`. Division truncates toward zero. |
| `Float` (from `"tsp"`) | P `float`. |
| `boolean`, `string` | As in P. Template literals work. |
| `"A" \| "B"` (a string union, ideally a named `type`) | A P enum; traces print the names. |
| `MachineId`, `MachineId \| null` | A machine reference; `null` is the only optional type. |
| `{ a: number; b: string }` | A named tuple (a value, copied on assignment). |
| `ReadonlyArray<T>` | P `seq`. `.length`, `.includes(x)`, `a[i]`, `for (const x of a)`. |
| `ReadonlySet<T>` | P `set`. `.size`, `.has(x)`, `for (const x of s)`. |
| `ReadonlyMap<K, V>` | P `map`. `.size`, `.has(k)`, `m.get(k)!`, `getOr(m, k, d)`, `.keys()`, `.values()`. |

Data is immutable in the TS, as P values are copied on assignment. Change a collection
with the helpers, which return a new one: `put(m, k, v)` (or `put(a, i, v)` to replace
an array element), `add(s, v)`, `remove(c, k)`, `append(a, v)`, and store it with
`ctx.update`. The compiler turns `ctx.update({ m: put(ctx.vars.m, k, v) })` into an
in-place update, so it is cheap. `new Set<T>([...])` (or from any array or set) and
`new Map<K, V>([[k, v], ...])` start a collection with entries.

Sets and maps iterate in P's order (insertion order, with freed slots reused), and
`choose` over them picks by that order.

## Code you can write

Handlers and helpers can use `const`/`let`, `if`/`else`, `switch` (no fall-through),
`while`, `for (const x of ...)`, `break`/`continue`, ternaries, arithmetic, comparisons,
`&&`/`||`/`!`, template literals and `Math.trunc`. `console.log` is accepted, but the
engine doesn't show its output yet.

**Module consts** can be any value a handler could compute without `ctx`: literals,
arithmetic on other consts, arrays, objects, sets and maps with entries, calls to helper
functions. Each use stands for the const's value, so `const QUORUM = Math.trunc(N / 2) + 1`
works wherever a number does. Annotate one (`const IDS: ReadonlyArray<number> = [...]`)
when its type can't be read from the value.

**Shared vars:** `vars` may name a module const that holds an object, spread one
(`vars: { ...COMMON, extra: 0 }`), or call a helper function that returns one, so
machines with the same vars declare them once. A var's type comes from
`machine(E)<Vars, States>(...)` (or `spec(E)<Vars, States>(...)`) if given, else from its
initial value. `Vars` may be an object type or an intersection of them (`Common & Own`).
Inferred collections need no cast: handlers see `new Set<number>()` as a
`ReadonlySet<number>`, so `ctx.update({ s: add(ctx.vars.s, 1) })` type-checks. Use `as`
only where the value says too little, e.g. `[] as ReadonlyArray<number>` or
`null as MachineId | null`.

**Named handlers** are module-level functions used as a state's handler, typed with
`MachineCtx<typeof E, Vars, States>` and `Payload<typeof E, "Ev">`. **Ctx helpers** are
module-level functions that take a ctx first and are called from handlers; they can send,
update vars and return values, but can't `goto`, `raise` or `halt` (return a value and
act on it in the handler). Plain helper functions (no ctx) work too. See the README's
"Named handlers" and "Ctx helpers" sections for examples.

**Rejected**, each with an error that says what to write instead (`tsp/<code>`): async
code, promises and timers (model waits as states and timers as machines), `Math.random`
and `Date` (use `ctx.choose*`), classes, `this`, closures and functions as values,
exceptions, mutation of vars or collections, `??` and optional chaining, destructuring
declarations, C-style `for`, `do…while`, interfaces, generic helpers, `any`, and module
state other than `const` declarations.

Names are free: a model may use P's reserved words (`state`, `scenario`, `start`, ...) and
reuse a string in several unions (`"Off"` in both `Light` and `Mode`). The P output
prefixes or qualifies them.

## Patterns

- **Lossy network:** in the receiver, `if (ctx.chooseBool()) { /* drop */ } else { send }`.
  Bound the drops with a counter var if a spec needs eventual progress: unbounded drops
  can starve any retry, which shows up as a liveness bug.
- **Request and reply:** send the request, then `const r = ctx.receive("Reply")` and go on
  in the same handler. A lost reply then shows up as a deadlock without writing a spec
  for it. To gather several replies, receive in a loop.
- **Timer:** a machine that answers `StartTimer` with `Timeout`. The checker decides when
  it fires relative to everything else, which is exactly the race you want to test.
- **Crash:** a machine that can `ctx.halt()` on a nondeterministic choice, or a failure
  injector machine that sends a crash event.
- **Safety property:** a spec that observes the relevant events (announce them if they
  aren't sent) and asserts the invariant on each.
- **Liveness property:** a spec with a `hot` state for "waiting for X" and a transition
  out when X happens.
- **Several scenarios:** one driver machine per test, each creating a different setup.

### Walkthrough: no double charge

`examples/payments/payments.ts` has a checkout that pays through a service over a lossy
network and retries on timeout with the same idempotency key. The service remembers each
key's answer. It passes:

```
$ tsp check examples/payments/payments.ts
pass tcPayments: no bugs in 1000 schedules (3 ms)
```

Make the service forget keys (change `if (!ctx.vars.answers.has(e.key))` to `if (true)`)
and the checker finds the double charge: an answer is lost, the timer fires, the retry
charges again.

```
bug in tcPayments (assertion): Assertion Failed: payment 1 was charged twice
  at payments.ts:114:11 (NoDoubleCharge in state Watching)
```

Remove the retry instead, and `EventuallySettled` reports a liveness bug: a lost answer
leaves the checkout waiting forever.

## Reading a failure

The trace lists every step of the failing schedule with its TS line:column: machines
created, states entered, events sent (with payloads and targets), handled, announced and
observed by specs. Read it from the bottom: the last steps show the violation, and the
steps before show how the schedule got there. `--json` gives the same trace as data.
To reproduce a run exactly, keep the same `--seed`, `--schedules` and `--strategy`; the
worker count doesn't matter.

If a model is slow to check, check the aliasing gotcha below, and lower `--max-steps` if
schedules are much longer than they need to be.

## Gotchas

- **Don't alias a var you update.** After `const seen = ctx.vars.m`,
  `ctx.update({ m: put(ctx.vars.m, k, v) })` copies the whole map, because values are
  copy-on-write and `seen` still holds the old one. Read `ctx.vars.m` directly in code
  that updates `m`. For a nested update, write `put(m, k, put(getOr(m, k, d), k2, v))`
  inline; building the inner map in a `const` first copies it.
- **`ctx.new(M, {...})` must pass the same fields everywhere it creates `M`**, since a P
  machine has one constructor payload type.
- **`m.get(k)` needs `!`** (a missing key fails the run) **or `getOr(m, k, fallback)`**,
  since plain `get` may be `undefined`.
