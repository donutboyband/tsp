// A client sends a request and waits for the reply with ctx.receive, inside its entry.
// The server may drop the request, so the run can end with the client still waiting: a
// deadlock. `tests/native.rs` also checks that a server that always answers passes.
import { events, machine, test, type MachineId } from "tsp";

export const E = events<{
  Request: { client: MachineId };
  Reply: { ok: boolean };
}>();

export const Server = machine(E)({
  initial: "Serving",
  states: {
    Serving: {
      on: {
        Request: (ctx, e) => {
          if (ctx.chooseBool()) {
            ctx.send(e.client, "Reply", { ok: true });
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
        const r = ctx.receive("Reply");
        ctx.assert(r.ok, "the reply says ok");
        ctx.goto("Done");
      },
    },
    Done: {},
  },
});

export const tcReceive = test({ main: Client, machines: [Client, Server] });
