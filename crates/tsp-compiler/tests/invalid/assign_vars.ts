import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ vars: { n: 0 }, initial: "A", states: { A: { entry: (ctx) => { ctx.vars.n = 1; } } } });
