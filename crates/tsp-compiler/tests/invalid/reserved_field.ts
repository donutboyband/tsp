import { events, machine, test } from "tsp";

type Mode = "On" | "Off";
export const E = events<{ Status: { state: Mode } }>();

export const M = machine(E)({
  initial: "Idle",
  states: { Idle: { on: { Status: (ctx, e) => ctx.assert(e.state === "On") } } },
});

export const tc = test({ main: M, machines: [M] });
