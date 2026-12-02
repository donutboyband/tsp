import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ initial: "A", states: { A: { entry: async (ctx) => { await ctx.goto("A"); } } } });
