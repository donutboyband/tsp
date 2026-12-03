// Names P reserves or can't share are fine in a model: the P output prefixes or
// qualifies them.
import { events, machine, test } from "tsp";

type Phase = "Ping" | "Idle" | "in-progress";
type Light = "Idle" | "On" | "Off";
export const E = events<{ Ping: void; Status: { state: Light; phase: Phase } }>();

export const M = machine(E)({
  vars: { p: "Idle" as Phase, l: "Idle" as Light },
  initial: "start",
  states: {
    start: {
      entry: (ctx) => ctx.send(ctx.self, "Status", { state: "On", phase: "in-progress" }),
      on: {
        Status: (ctx, e) => {
          ctx.assert(e.state === "On" && e.phase !== "Idle", "the payload keeps its members");
          ctx.update({ p: e.phase, l: "Off" });
          ctx.goto("receive");
        },
      },
    },
    receive: {},
  },
});

export const scenario = test({ main: M, machines: [M] });
