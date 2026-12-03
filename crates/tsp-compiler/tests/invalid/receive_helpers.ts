// Where a helper that waits (ctx.receive) can't be called: inside an expression, in an
// exit handler, or from itself.
import { events, machine, test, type MachineCtx } from "tsp";

export const E = events<{ Reply: { n: number }; Go: void }>();

type Ctx = MachineCtx<typeof E, {}, string>;

function ask(ctx: Ctx): number {
  const r = ctx.receive("Reply");
  return r.n;
}

function again(ctx: Ctx, k: number) {
  ctx.receive("Reply");
  if (k > 0) {
    again(ctx, k - 1);
  }
}

export const M = machine(E)({
  initial: "A",
  states: {
    A: {
      entry: (ctx) => {
        const n = ask(ctx) + 1;
        again(ctx, n);
      },
      exit: (ctx) => {
        ask(ctx);
      },
    },
  },
});

export const tc = test({ main: M, machines: [M] });
