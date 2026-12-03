import { events, machine, spec, test, type MachineId } from "tsp";

export const E = events<{
  Request: { client: MachineId };
  Response: void;
  Asked: void;
}>();

export const Server = machine(E)({
  initial: "Serving",
  states: {
    Serving: {
      on: {
        Request: (ctx, e) => {
          ctx.send(e.client, "Response");
        },
      },
    },
  },
});

export const Client = machine(E)({
  initial: "Asking",
  states: {
    Asking: {
      entry: (ctx) => {
        const server = ctx.new(Server);
        ctx.send(server, "Request", { client: ctx.self });
        ctx.announce("Asked");
      },
      on: {
        Response: (ctx) => {
          ctx.goto("Done");
        },
      },
    },
    Done: { ignore: ["Response"] },
  },
});

export const AskedFirst = spec(E)({
  observes: ["Asked", "Response"],
  initial: "Idle",
  states: {
    Idle: {
      on: {
        Asked: (ctx) => ctx.goto("Waiting"),
        Response: (ctx) => ctx.assert(false, "response seen before asked"),
      },
    },
    Waiting: { on: { Response: (ctx) => ctx.goto("Finished") } },
    Finished: {},
  },
});

export const tcOrder = test({ main: Client, machines: [Client, Server], assert: [AskedFirst] });
