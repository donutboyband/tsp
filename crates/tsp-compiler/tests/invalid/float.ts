import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
export const M = machine(E)({ vars: { n: 1.5 }, initial: "A", states: { A: {} } });
