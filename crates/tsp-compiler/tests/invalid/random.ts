import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ initial: "A", states: { A: { entry: (ctx) => { if (Math.random() > 0.5) { ctx.goto("A"); } } } } });
