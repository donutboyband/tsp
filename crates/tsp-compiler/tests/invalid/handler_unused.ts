import { events, machine, test, type MachineCtx, type Payload } from "tsp";

export const E = events<{ Ping: { n: number } }>();
type S = "Idle";

function onPing(ctx: MachineCtx<typeof E, {}, S>, e: Payload<typeof E, "Ping">) {
  ctx.assert(e.n > 0);
}

function helper(n: number): number {
  return n + 1;
}

export const M = machine(E)({
  initial: "Idle",
  states: { Idle: { on: { Ping: helper } } },
});

export const tc = test({ main: M, machines: [M] });
