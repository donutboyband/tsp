import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ vars: { m: new Map<number, number>() }, initial: "A", states: { A: { on: { Ping: (ctx, e) => { const v = ctx.vars.m.get(e.n); } } } } });
