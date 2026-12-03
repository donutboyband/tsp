// Where ctx.receive can't go: in an expression, in an exit handler, with `return` in a
// case, and in a spec.
import { events, machine, spec, test } from "tsp";

export const E = events<{ Reply: { n: number }; Ping: void }>();

export const M = machine(E)({
  initial: "A",
  states: {
    A: {
      entry: (ctx) => {
        const n = ctx.receive("Reply").n + 1;
        ctx.receive({
          Reply: (r) => {
            if (r.n > 0) {
              return;
            }
          },
        });
        const p = ctx.receive("Ping");
      },
      exit: (ctx) => {
        ctx.receive("Ping");
      },
    },
  },
});

export const Watch = spec(E)({
  observes: ["Ping"],
  initial: "W",
  states: { W: { on: { Ping: (ctx) => ctx.receive("Reply") } } },
});

export const tc = test({ main: M, machines: [M], assert: [Watch] });
