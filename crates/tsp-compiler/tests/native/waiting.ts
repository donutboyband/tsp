// A client waits for a reply in a `waiting` state (P's blocking `receive`). The server
// may drop the request, so the run can end with the client still waiting: a deadlock.
// `tests/native.rs` also checks that a server that always answers passes.
import { events, machine, test, type MachineId } from "tsp";

export const E = events<{
  Request: { client: MachineId };
  Reply: void;
}>();

export const Server = machine(E)({
  initial: "Serving",
  states: {
    Serving: {
      on: {
        Request: (ctx, e) => {
          if (ctx.chooseBool()) {
            ctx.send(e.client, "Reply");
          }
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
        ctx.send(ctx.new(Server), "Request", { client: ctx.self });
        ctx.goto("AwaitingReply");
      },
    },
    AwaitingReply: {
      waiting: true,
      on: { Reply: (ctx) => ctx.goto("Done") },
    },
    Done: {},
  },
});

export const tcWaiting = test({ main: Client, machines: [Client, Server] });
