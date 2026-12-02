import { events, machine, test, type MachineCtx } from "tsp";

export const E = events<{ Ping: { n: number } }>();
type S = "Idle" | "Busy";

// P functions can't change state.
function finish(ctx: MachineCtx<typeof E, {}, S>, n: number) {
  if (n > 3) {
    ctx.goto("Busy");
  }
}

function bump(n: number): number {
  return n + 1;
}

// A ctx helper that no handler uses.
function stray(ctx: MachineCtx<typeof E, {}, S>) {
  ctx.assert(true);
}

export const M = machine(E)<{}, S>({
  initial: "Idle",
  states: {
    Idle: {
      on: {
        Ping: (ctx, e) => {
          finish(ctx, bump(e.n));
        },
      },
    },
    Busy: {},
  },
});

export const tc = test({ main: M, machines: [M] });
