import { events, machine, test } from "tsp";
type Phase = "Ping" | "Idle";
export const E = events<{ Ping: void }>();
export const M = machine(E)({ vars: { p: "Idle" as Phase }, initial: "A", states: { A: {} } });
