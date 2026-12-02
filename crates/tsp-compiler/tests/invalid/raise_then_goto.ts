import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ initial: "A", states: { A: { on: { Ping: (ctx, e) => { ctx.raise("Ping", { n: e.n }); ctx.goto("A"); } } } } });
