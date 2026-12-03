// `waiting` is a machine state option; a spec state can't block.
import { events, spec, machine, test } from "tsp";

export const E = events<{ Ping: void }>();

export const Watcher = spec(E)({
  observes: ["Ping"],
  initial: "Idle",
  states: { Idle: { waiting: true, ignore: ["Ping"] } },
});

export const M = machine(E)({ initial: "A", states: { A: {} } });

export const tcMain = test({ main: M, machines: [M], assert: [Watcher] });
