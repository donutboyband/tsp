// Liveness: the client's request is eventually answered. The network drops up to two
// requests; the client retries on a timeout, so the spec always leaves its hot state.
// `tests/check.rs` removes the retry and expects a liveness bug in `Waiting`.
import { events, machine, spec, test, type MachineId } from "tsp";

export const E = events<{
  Request: { client: MachineId };
  Response: void;
  Timeout: void;
  StartTimer: { client: MachineId };
  Asked: void;
  Answered: void;
}>();

export const Server = machine(E)({
  vars: { drops: 0 },
  initial: "Serving",
  states: {
    Serving: {
      on: {
        Request: (ctx, e) => {
          // A lossy network: up to two requests never arrive.
          if (ctx.vars.drops < 2 && ctx.chooseBool()) {
            ctx.update({ drops: ctx.vars.drops + 1 });
          } else {
            ctx.send(e.client, "Response");
          }
        },
      },
    },
  },
});

export const Timer = machine(E)({
  initial: "Idle",
  states: {
    Idle: {
      on: { StartTimer: (ctx, e) => ctx.send(e.client, "Timeout") },
    },
  },
});

export const Client = machine(E)({
  vars: { server: null as MachineId | null, timer: null as MachineId | null },
  initial: "Asking",
  states: {
    Asking: {
      entry: (ctx) => {
        const server = ctx.new(Server);
        const timer = ctx.new(Timer);
        ctx.update({ server, timer });
        ctx.announce("Asked");
        ctx.send(server, "Request", { client: ctx.self });
        ctx.send(timer, "StartTimer", { client: ctx.self });
      },
      on: {
        Response: (ctx) => {
          ctx.announce("Answered");
          ctx.goto("Done");
        },
        Timeout: (ctx) => {
          ctx.send(ctx.vars.server!, "Request", { client: ctx.self }); // retry
          ctx.send(ctx.vars.timer!, "StartTimer", { client: ctx.self });
        },
      },
    },
    Done: { ignore: ["Response", "Timeout"] },
  },
});

export const EventuallyAnswered = spec(E)({
  observes: ["Asked", "Answered"],
  initial: "Idle",
  states: {
    Idle: { on: { Asked: (ctx) => ctx.goto("Waiting") } },
    Waiting: { hot: true, on: { Answered: (ctx) => ctx.goto("Answered") } },
    Answered: { cold: true },
  },
});

export const tcLiveness = test({ main: Client, machines: [Client, Server, Timer], assert: [EventuallyAnswered] });
