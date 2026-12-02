import { events, machine, test } from "tsp";
export const E = events<{ Ping: { n: number } }>();
let counter = 0;
