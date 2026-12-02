// Collection updates that write back to the same local or var are in place in P, so a
// loop of appends stays linear. Fields another value of the update reads are staged.
import { events, machine, test, add, append, put, type MachineId } from "tsp";

export const E = events<{ Go: { from: MachineId } }>();

function upTo(n: number): ReadonlyArray<number> {
  let xs: ReadonlyArray<number> = [];
  let i = 0;
  while (i < n) {
    xs = append(xs, i);
    i = i + 1;
  }
  return xs;
}

export const M = machine(E)({
  vars: {
    seen: new Set<MachineId>() as ReadonlySet<MachineId>,
    counts: new Map<MachineId, number>() as ReadonlyMap<MachineId, number>,
    total: 0,
    last: 0,
  },
  initial: "Run",
  states: {
    Run: {
      on: {
        Go: (ctx, e) => {
          // in place, direct, and staged (total is read by last)
          ctx.update({
            seen: add(ctx.vars.seen, e.from),
            counts: put(ctx.vars.counts, e.from, upTo(3).length),
            total: ctx.vars.total + 1,
            last: ctx.vars.total,
          });
        },
      },
    },
  },
});

export const tc = test({ main: M, machines: [M] });
