// Self-checking model for vars types: an intersection as the declared vars type, vars
// inferred from collections without casts (machines and specs), a spec with declared
// vars, and tests whose machine and spec lists are shared consts.
import { events, machine, spec, test, add, put, append, type MachineId } from "tsp";

export const E = events<{ Seen: { n: number }; Done: void }>();

type Counts = { count: number };
type Peers = { peers: ReadonlySet<MachineId> };

export const Node = machine(E)<Counts & Peers, "Run">({
  vars: { count: 0, peers: new Set() },
  initial: "Run",
  states: {
    Run: {
      entry: (ctx) => {
        ctx.update({ peers: add(ctx.vars.peers, ctx.self), count: ctx.vars.count + 1 });
        ctx.assert(ctx.vars.peers.size === 1 && ctx.vars.count === 1, "an intersection vars type");
        ctx.announce("Seen", { n: ctx.vars.count });
      },
    },
  },
});

export const Tally = machine(E)({
  vars: { ids: new Set<number>(), byId: new Map<number, string>(), log: [0] },
  initial: "Run",
  states: {
    Run: {
      entry: (ctx) => {
        ctx.update({ ids: add(ctx.vars.ids, 3), byId: put(ctx.vars.byId, 3, "c"), log: append(ctx.vars.log, 3) });
        ctx.assert(ctx.vars.ids.has(3) && ctx.vars.byId.get(3)! === "c" && ctx.vars.log.length === 2, "inferred collection vars");
        ctx.new(Node);
        ctx.announce("Done");
      },
    },
  },
});

// Inferred spec vars, no casts.
export const SeenOnce = spec(E)({
  observes: ["Seen"],
  vars: { seen: new Set<number>() },
  initial: "Watch",
  states: {
    Watch: {
      on: {
        Seen: (ctx, e) => {
          ctx.assert(!ctx.vars.seen.has(e.n), "each count is seen once");
          ctx.update({ seen: add(ctx.vars.seen, e.n) });
        },
      },
    },
  },
});

// Declared spec vars.
export const Finished = spec(E)<{ done: ReadonlyMap<string, boolean> }, "Watch">({
  observes: ["Done"],
  vars: { done: new Map() },
  initial: "Watch",
  states: {
    Watch: {
      on: { Done: (ctx) => ctx.update({ done: put(ctx.vars.done, "tally", true) }) },
    },
  },
});

const SPECS = [SeenOnce, Finished];
const MACHINES = [Tally, Node];

export const tcVarsTypes = test({ main: Tally, machines: MACHINES, assert: [...SPECS] });
