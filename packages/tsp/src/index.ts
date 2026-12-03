/**
 * TSP: write P-semantics models (communicating state machines) in TypeScript.
 *
 * This module exists for `tsc` and your editor. The `tsp` CLI reads model files
 * statically, lowers them to a typed IR and checks them with its native engine. Nothing
 * here runs during checking, and the functions below are thin stubs.
 *
 * Model data is immutable: P copies values on assignment, and TS shares references, so
 * `vars` are readonly and every change goes through `ctx.update(...)` or the
 * collection helpers (`put`, `add`, `remove`, `append`), which return new values.
 */

declare const machineIdBrand: unique symbol;
/** A reference to a running machine (P `machine`). */
export type MachineId = { readonly [machineIdBrand]: true };

declare const floatBrand: unique symbol;
/** Marks a number as P `float`. Plain `number` lowers to P `int`. */
export type Float = number & { readonly [floatBrand]?: true };

/** Event name → payload type. Use `void` for an event without a payload. */
export type EventMap = { [name: string]: object | void };

declare const eventsBrand: unique symbol;
export interface Events<M extends EventMap> {
  readonly [eventsBrand]?: M;
}

type EventName<M> = keyof M & string;
type PayloadArgs<M, K extends keyof M> = [M[K]] extends [void] ? [] : [payload: M[K]];

/** Declares the model's events once. Every `send` and handler is checked against it. */
export function events<M extends EventMap>(): Events<M> {
  return {};
}

declare const machineBrand: unique symbol;
export interface MachineDef<M extends EventMap = any, V = any, S extends string = string> {
  readonly [machineBrand]?: { events: M; vars: V; states: S };
}

declare const specBrand: unique symbol;
export interface SpecDef<M extends EventMap = any> {
  readonly [specBrand]?: M;
}

/**
 * A collection as handlers see it: read-only, since it changes only through the helpers
 * (`add`, `put`, ...) and `update`. So `vars: { seen: new Set<number>() }` needs no cast.
 */
export type Frozen<T> =
  T extends ReadonlyMap<infer K, infer W>
    ? ReadonlyMap<K, W>
    : T extends ReadonlySet<infer U>
      ? ReadonlySet<U>
      : T extends ReadonlyArray<infer U>
        ? ReadonlyArray<U>
        : T;

/** Machine or spec variables as handlers see them. */
export type FrozenVars<V> = { readonly [K in keyof V]: Frozen<V[K]> };

/** Operations every handler can use. */
interface BaseCtx<M extends EventMap, V, S extends string> {
  /** Machine variables. Read them here; change them with `update`. */
  readonly vars: FrozenVars<V>;
  /**
   * Leaves this handler and moves to another state (P `goto`). Like `return`, nothing after
   * it runs, so code after `ctx.goto(...)` is unreachable.
   */
  goto(state: S): never;
  /** Replaces some machine variables (P assignment). */
  update(patch: Partial<FrozenVars<V>>): void;
  /** Fails the check with `message` when `cond` is false (P `assert`). */
  assert(cond: boolean, message?: string): void;
}

/** Operations available inside machine handlers. */
export interface Ctx<M extends EventMap, V, S extends string> extends BaseCtx<M, V, S> {
  /** This machine (P `this`). */
  readonly self: MachineId;
  /** Enqueues an event on `target`'s inbox (P `send`). */
  send<K extends EventName<M>>(target: MachineId, event: K, ...payload: PayloadArgs<M, K>): void;
  /**
   * Leaves this handler and handles `event` in this machine right away, before its inbox
   * (P `raise`). Like `return`, nothing after it runs.
   */
  raise<K extends EventName<M>>(event: K, ...payload: PayloadArgs<M, K>): never;
  /**
   * Stops this machine for good (P `raise halt`): events sent to it later are dropped. Like
   * `return`, nothing after it runs.
   */
  halt(): never;
  /**
   * Waits here, in the middle of the handler, for `event`, and gives its payload (P
   * `receive`). Until it arrives every other event stays queued, and the handler goes on
   * with its locals intact. Write it as a statement, or as the whole value of a `const`,
   * `let` or assignment. If the run ends with the machine still waiting, because no
   * machine can run, the checker reports a deadlock. Not in exit handlers or ctx helpers.
   */
  receive<K extends EventName<M>>(event: K): M[K];
  /**
   * Waits for the first of several events and runs its case:
   * `ctx.receive({ Ok: (r) => { ... }, Failed: () => { ... } })`. A `return` in a case
   * isn't allowed (in P it would end the whole handler).
   */
  receive(cases: ReceiveCases<M>): void;
  /** Tells spec monitors about an event without sending it (P `announce`). */
  announce<K extends EventName<M>>(event: K, ...payload: PayloadArgs<M, K>): void;
  /** Creates a machine (P `new`). `init` sets some of its variables before it starts. */
  // A property, not a method: `new(...)` in an interface would declare a construct signature.
  readonly new: <IV>(machine: MachineDef<any, IV, any>, init?: Partial<FrozenVars<IV>>) => MachineId;
  /** A nondeterministic boolean (P `$`). The checker explores both values. */
  chooseBool(): boolean;
  /** A nondeterministic integer in [0, n) (P `choose(n)`). */
  choose(n: number): number;
  /** A nondeterministic element (P `choose(collection)`). For a map, a key. */
  choose<T>(collection: ReadonlyArray<T> | ReadonlySet<T>): T;
  choose<K>(collection: ReadonlyMap<K, unknown>): K;
}

/** Operations available inside spec monitor handlers. */
export interface SpecCtx<M extends EventMap, V, S extends string> extends BaseCtx<M, V, S> {}

/** The event map behind `events<...>()`: `EventsOf<typeof E>`. */
export type EventsOf<E> = E extends Events<infer M> ? M : never;

/**
 * The `ctx` type of a named handler declared outside `machine(...)`:
 *
 * ```ts
 * type ServerVars = { served: number };
 * type ServerState = "Serving" | "Done";
 * function onPing(ctx: MachineCtx<typeof E, ServerVars, ServerState>, e: Payload<typeof E, "Ping">) { ... }
 * export const Server = machine(E)<ServerVars, ServerState>({ ..., on: { Ping: onPing } });
 * ```
 */
export type MachineCtx<E extends Events<any>, V, S extends string> = Ctx<EventsOf<E>, V, S>;

/** The `ctx` type of a named spec handler. */
export type SpecMachineCtx<E extends Events<any>, V, S extends string> = SpecCtx<EventsOf<E>, V, S>;

/** The payload type of event `K`: `Payload<typeof E, "Ping">`. */
export type Payload<E extends Events<any>, K extends keyof EventsOf<E>> = EventsOf<E>[K];

/** The cases of `ctx.receive({...})`: event name → what to do with its payload. */
export type ReceiveCases<M extends EventMap> = {
  [K in EventName<M>]?: (e: M[K]) => void;
};

type Handlers<M extends EventMap, C> = {
  [K in EventName<M>]?: (ctx: C, e: M[K]) => void;
};

export interface StateDef<M extends EventMap, V, S extends string> {
  entry?: (ctx: Ctx<M, V, S>) => void;
  exit?: (ctx: Ctx<M, V, S>) => void;
  on?: Handlers<M, Ctx<M, V, S>>;
  /** Events dropped silently in this state. */
  ignore?: ReadonlyArray<EventName<M>>;
  /** Events left in the inbox until a later state handles them. */
  defer?: ReadonlyArray<EventName<M>>;
  /**
   * A blocking wait for a reply (P's `receive`): if the run ends with the machine still
   * here, because no machine can run, the checker reports a deadlock.
   */
  waiting?: boolean;
}

export interface SpecStateDef<M extends EventMap, V, S extends string> {
  entry?: (ctx: SpecCtx<M, V, S>) => void;
  exit?: (ctx: SpecCtx<M, V, S>) => void;
  on?: Handlers<M, SpecCtx<M, V, S>>;
  ignore?: ReadonlyArray<EventName<M>>;
  /** Liveness: the run must not end, or stay forever, in a hot state. */
  hot?: boolean;
  /** Liveness: a cold state is a good place to stay. */
  cold?: boolean;
}

export interface MachineConfig<M extends EventMap, V, S extends string> {
  vars?: V;
  initial: NoInfer<S>;
  states: { [K in S]: StateDef<M, V, S> };
}

export interface SpecConfig<M extends EventMap, V, S extends string> {
  observes: ReadonlyArray<EventName<M>>;
  vars?: V;
  initial: NoInfer<S>;
  states: { [K in S]: SpecStateDef<M, V, S> };
}

/** Declares a state machine: `machine(E)({ vars, initial, states })`. */
export function machine<M extends EventMap>(
  _events: Events<M>,
): <V extends object = {}, S extends string = string>(config: MachineConfig<M, V, S>) => MachineDef<M, V, S> {
  return () => ({});
}

/** Declares a spec monitor: `spec(E)({ observes, vars, initial, states })`. */
export function spec<M extends EventMap>(
  _events: Events<M>,
): <V extends object = {}, S extends string = string>(config: SpecConfig<M, V, S>) => SpecDef<M> {
  return () => ({});
}

export interface TestConfig {
  main: MachineDef;
  machines: ReadonlyArray<MachineDef>;
  assert?: ReadonlyArray<SpecDef>;
}

declare const testBrand: unique symbol;
export interface TestDef {
  readonly [testBrand]?: true;
}

/** Declares a test case. The exported name is the test name. */
export function test(_config: TestConfig): TestDef {
  return {};
}

// Immutable collection helpers. Each returns a new collection.

/** `m` with `k` set to `v`, or array `a` with element `i` replaced by `v` (`i` must be in range). */
export function put<K, V>(m: ReadonlyMap<K, V>, k: K, v: V): ReadonlyMap<K, V>;
export function put<T>(a: ReadonlyArray<T>, i: number, v: T): ReadonlyArray<T>;
export function put(c: any, k: any, v: any): any {
  if (Array.isArray(c)) {
    if (k < 0 || k >= c.length) throw new RangeError(`index ${k} is out of range`);
    return c.map((x, i) => (i === k ? v : x));
  }
  return new Map(c).set(k, v);
}

/** `s` with `v` added. */
export function add<T>(s: ReadonlySet<T>, v: T): ReadonlySet<T> {
  return new Set(s).add(v);
}

/** The collection without key `k` (map), element `k` (set) or index `k` (array). */
export function remove<K, V>(c: ReadonlyMap<K, V>, k: K): ReadonlyMap<K, V>;
export function remove<T>(c: ReadonlySet<T>, v: T): ReadonlySet<T>;
export function remove<T>(c: ReadonlyArray<T>, index: number): ReadonlyArray<T>;
export function remove(c: any, k: any): any {
  if (Array.isArray(c)) return c.filter((_, i) => i !== k);
  const copy = c instanceof Map ? new Map(c) : new Set(c);
  copy.delete(k);
  return copy;
}

/** `a` with `v` appended. */
export function append<T>(a: ReadonlyArray<T>, v: T): ReadonlyArray<T> {
  return [...a, v];
}

/** `m.get(k)` when `k` is present, else `fallback`. */
export function getOr<K, V>(m: ReadonlyMap<K, V>, k: K, fallback: V): V {
  return m.has(k) ? (m.get(k) as V) : fallback;
}
