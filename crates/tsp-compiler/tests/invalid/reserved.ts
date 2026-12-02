import { events, machine, test } from "tsp";
export const E = events<{ Ping: void }>();
export const M = machine(E)({ initial: "start", states: { start: {} } });
