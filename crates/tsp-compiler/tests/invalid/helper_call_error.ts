import { events, machine, test, type MachineCtx } from "tsp";

export const E = events<{ Ping: { n: number } }>();

function double(ctx: MachineCtx<typeof E, {}, string>, n: number): number {
  ctx.assert(n >= 0);
  return n * 2;
}

// The only call to `double` is in a statement tsp rejects. That is the one error: `double`
// isn't reported as unused.
export const M = machine(E)({
  initial: "Idle",
  states: {
    Idle: {
      on: {
        Ping: (ctx, e) => {
          let d: number;
          d = double(ctx, e.n);
          ctx.assert(d > 0);
        },
      },
    },
  },
});

export const tc = test({ main: M, machines: [M] });
