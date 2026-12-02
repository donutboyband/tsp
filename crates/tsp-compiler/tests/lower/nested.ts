// `put(m, k, put(getOr(m, k, d), k2, v))` updates the inner collection in place, as P's
// `m[k][k2] = v` does, instead of copying it. Shapes where that could change the result
// keep the copying form.
import { events, machine, test, add, put, getOr, type MachineId } from "tsp";

export const E = events<{ Go: { from: MachineId; id: number } }>();

export const M = machine(E)({
  vars: {
    byFrom: new Map<MachineId, ReadonlyMap<number, number>>() as ReadonlyMap<MachineId, ReadonlyMap<number, number>>,
  },
  initial: "Run",
  states: {
    Run: {
      on: {
        Go: (ctx, e) => {
          const none: ReadonlyMap<number, number> = new Map();
          // in place
          ctx.update({ byFrom: put(ctx.vars.byFrom, e.from, put(getOr(ctx.vars.byFrom, e.from, none), e.id, 1)) });
          let ids: ReadonlyMap<number, ReadonlySet<number>> = new Map();
          ids = put(ids, e.id, add(getOr(ids, e.id, new Set()), e.id));
          // copying: the value reads the outer map
          ctx.update({ byFrom: put(ctx.vars.byFrom, e.from, put(getOr(ctx.vars.byFrom, e.from, none), 0, ctx.vars.byFrom.size)) });
        },
      },
    },
  },
});

export const tc = test({ main: M, machines: [M] });
