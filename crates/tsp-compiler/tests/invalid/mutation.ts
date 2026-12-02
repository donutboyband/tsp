import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ vars: { xs: [] as number[] }, initial: "A", states: { A: { entry: (ctx) => { ctx.vars.xs.push(1); } } } });
