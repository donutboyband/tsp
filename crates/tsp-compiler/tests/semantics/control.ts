// Self-checking model for event flow: raise, defer, goto ending a handler, exit handlers,
// ctx.new init fields, choose and payload destructuring.
import { events, machine, test, type MachineId } from "tsp";

export const E = events<{
  Start: { peer: MachineId };
  Work: { n: number };
  Later: void;
  Ack: { total: number };
  Internal: { k: number };
}>();

export const Worker = machine(E)({
  vars: { boss: null as MachineId | null, total: 0, exits: 0, base: 0 },
  initial: "Busy",
  states: {
    Busy: {
      entry: (ctx) => {
        // Init fields arrive before the first state's entry runs.
        ctx.assert(ctx.vars.boss !== null && ctx.vars.base === 100, "ctx.new init fields are set");
      },
      // Later is held in the inbox until a state handles it.
      defer: ["Later"],
      on: {
        Work: (ctx, { n }) => {
          ctx.update({ total: ctx.vars.total + n });
          if (ctx.vars.total >= 3) {
            ctx.raise("Internal", { k: ctx.vars.total });
          }
          ctx.assert(ctx.vars.total < 3, "raise ends the handler: this only runs below 3");
        },
        Internal: (ctx, e) => {
          ctx.assert(e.k === ctx.vars.total, "raised payload");
          ctx.goto("Idle");
        },
      },
      exit: (ctx) => ctx.update({ exits: ctx.vars.exits + 1 }),
    },
    Idle: {
      on: {
        Later: (ctx) => {
          ctx.assert(ctx.vars.exits === 1, "exit ran once");
          ctx.send(ctx.vars.boss!, "Ack", { total: ctx.vars.total + ctx.vars.base });
        },
        Work: (ctx) => ctx.assert(false, "no Work after Idle"),
      },
    },
  },
});

export const Boss = machine(E)({
  vars: { worker: null as MachineId | null },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        const w = ctx.new(Worker, { boss: ctx.self, base: 100 });
        ctx.update({ worker: w });
        // Later is sent first but deferred until the worker is Idle.
        ctx.send(w, "Later");
        const n = ctx.choose(2) + 1; // 1 or 2
        ctx.assert(n >= 1 && n <= 2, "choose(2) is 0 or 1");
        ctx.send(w, "Work", { n });
        ctx.send(w, "Work", { n: 2 });
        ctx.goto("Waiting");
      },
    },
    Waiting: {
      on: {
        Ack: (ctx, e) => {
          ctx.assert(e.total === 103 || e.total === 104, `unexpected total ${e.total}`);
          ctx.goto("Finished");
        },
      },
    },
    Finished: {},
  },
});

export const tcControl = test({ main: Boss, machines: [Boss, Worker] });
