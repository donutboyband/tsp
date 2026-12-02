import { events, machine, test, type MachineCtx } from "tsp";

export const E = events<{ Ping: { n: number } }>();

// A ctx helper that no handler uses.
function stray(ctx: MachineCtx<typeof E, {}, string>) {
  ctx.assert(true);
}

export const M = machine(E)({
  initial: "Idle",
  states: {
    Idle: { on: { Ping: (ctx, e) => ctx.assert(e.n >= 0) } },
  },
});

export const tc = test({ main: M, machines: [M] });
