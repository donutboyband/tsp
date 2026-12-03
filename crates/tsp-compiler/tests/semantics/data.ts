// Self-checking model for module data and shared vars: computed consts (from other
// consts, functions and collections), `vars` built from a const object, a spread and a
// function, `put` on an array, new sets and maps with entries, and string unions that
// share members.
import { events, machine, test, put, append, type MachineId } from "tsp";

type Light = "Off" | "On";
type Mode = "Off" | "Auto" | "Manual";
type Peer = { id: number; up: boolean };

const SERVERS = 3;
const QUORUM = Math.trunc(SERVERS / 2) + 1;
const NAMES: ReadonlyArray<string> = ["a", "b", "c"];
const PRIMES = new Set<number>([2, 3, 5, 7]);
const WEIGHTS = new Map<string, number>([
  ["a", 1],
  ["b", 2],
]);
const START: Mode = "Auto";

function peer(id: number): Peer {
  return { id, up: id < QUORUM };
}

const FIRST = peer(0);

function base(): { count: number; label: string } {
  return { count: QUORUM, label: "base" };
}

const COMMON = { retries: 2, light: "Off" as Light };

export const E = events<{ Go: void }>();

export const Node = machine(E)({
  vars: {
    ...COMMON,
    ...base(),
    mode: START,
    slots: [0, 0, 0] as ReadonlyArray<number>,
    owner: null as MachineId | null,
  },
  initial: "Run",
  states: {
    Run: {
      entry: (ctx) => {
        ctx.assert(QUORUM === 2, `a const computed from a const: ${QUORUM}`);
        ctx.assert(NAMES.length === 3 && NAMES[1] === "b", "an array const");
        ctx.assert(PRIMES.has(5) && !PRIMES.has(4) && PRIMES.size === 4, "a set built with entries");
        ctx.assert(WEIGHTS.get("b")! === 2 && WEIGHTS.size === 2, "a map built with entries");
        ctx.assert(FIRST.up && FIRST.id === 0, "a const from a function call");
        ctx.assert(ctx.vars.retries === 2 && ctx.vars.light === "Off", "vars spread from a const");
        ctx.assert(ctx.vars.count === 2 && ctx.vars.label === "base", "vars spread from a function");
        ctx.assert(ctx.vars.mode === "Auto", "a var from a const of a union type");
        const off: Mode = ctx.vars.retries > 0 ? "Off" : "Manual";
        ctx.assert(off === "Off" && ctx.vars.light === "Off", "unions share a member");
        ctx.update({ owner: ctx.self });
        ctx.update({ slots: put(ctx.vars.slots, 1, 7) });
        ctx.assert(ctx.vars.slots[1] === 7 && ctx.vars.slots[0] === 0, "put on an array, in place");
        const local = put(append(ctx.vars.slots, 9), 3, 8);
        ctx.assert(local[3] === 8 && ctx.vars.slots.length === 3, "put on an array copy");
        const evens = new Set<number>(ctx.vars.slots);
        ctx.assert(evens.size === 2 && evens.has(7), "a set from an array");
        const m = new Map<Light, number>([["On", 1]]);
        ctx.assert(m.get("On")! === 1 && !m.has("Off"), "a map from pairs, keyed by a union");
      },
    },
  },
});

export const Other = machine(E)({
  vars: COMMON,
  initial: "Idle",
  states: { Idle: {} },
});

export const Starter = machine(E)({
  initial: "Go",
  states: {
    Go: {
      entry: (ctx) => {
        ctx.new(Node);
        ctx.new(Other);
      },
    },
  },
});

export const tcData = test({ main: Starter, machines: [Starter, Node, Other] });
