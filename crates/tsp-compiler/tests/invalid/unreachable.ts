import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ vars: { n: 0 }, initial: "A", states: { A: { entry: (ctx) => { ctx.goto("B"); ctx.update({ n: 1 }); } }, B: {} } });
