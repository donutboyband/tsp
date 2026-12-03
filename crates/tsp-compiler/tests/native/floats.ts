// Floats compare as P compares them: `-0.0` equals `0.0`, also as a set element.
import { events, machine, test, add, type Float } from "tsp";

export const E = events<{ Go: void }>();

export const M = machine(E)({
  vars: { x: 0.0 as Float, z: 0.0 as Float },
  initial: "A",
  states: {
    A: {
      entry: (ctx) => {
        const y: Float = -ctx.vars.x;
        ctx.assert(y === ctx.vars.z, "negative zero equals zero");
        ctx.assert(!(y < ctx.vars.z) && y <= ctx.vars.z, "and is not below it");
        const s: ReadonlySet<Float> = add(add(new Set<Float>(), ctx.vars.z), y);
        ctx.assert(s.size === 1, "one set element");
      },
    },
  },
});

export const tcFloat = test({ main: M, machines: [M] });
