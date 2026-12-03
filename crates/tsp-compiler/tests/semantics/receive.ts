// Self-checking model for ctx.receive: waiting in the middle of a handler (in an entry
// and an event handler), in `while` and `for…of` loops with `continue` and `break`
// (nested too), with cases, inside an `if`, with a goto in a case, locals kept across
// waits, and other events left queued until the handler ends.
import { events, machine, test, type MachineId } from "tsp";

export const E = events<{
  Req: { from: MachineId; n: number };
  Resp: { v: number };
  Ping: { from: MachineId };
  Pong: { k: number };
  Noise: void;
  Again: void;
}>();

export const Server = machine(E)({
  initial: "Serve",
  states: {
    Serve: {
      on: {
        Req: (ctx, e) => ctx.send(e.from, "Resp", { v: e.n * 10 }),
        Ping: (ctx, e) => ctx.send(e.from, "Pong", { k: 1 }),
      },
    },
  },
});

export const Client = machine(E)({
  vars: {
    server: null as MachineId | null,
    ids: new Set<number>([5, 6, 7]),
    noise: 0,
    exits: 0,
    after: false,
  },
  initial: "Start",
  states: {
    Start: {
      entry: (ctx) => {
        const s = ctx.new(Server);
        ctx.update({ server: s });
        // Sent first, but it waits until the whole handler is done.
        ctx.send(ctx.self, "Noise");
        let total = 0;
        let i = 0;
        while (i < 3) {
          ctx.send(s, "Req", { from: ctx.self, n: i });
          const r = ctx.receive("Resp");
          total = total + r.v;
          i = i + 1;
        }
        ctx.assert(total === 30, `while with a receive: ${total}`);
        let seen = 0;
        for (const n of ctx.vars.ids) {
          if (n === 6) {
            continue;
          }
          ctx.send(s, "Req", { from: ctx.self, n });
          const r = ctx.receive("Resp");
          seen = seen + r.v;
          if (n === 7) {
            break;
          }
        }
        ctx.assert(seen === 120, `for…of with a receive: ${seen}`);
        // Nested loops that both wait, and a loop that doesn't wait inside one that does.
        let nested = 0;
        let a = 0;
        while (a < 2) {
          let b = 0;
          while (true) {
            if (b === 2) {
              break;
            }
            ctx.send(s, "Req", { from: ctx.self, n: 1 });
            const r = ctx.receive("Resp");
            nested = nested + r.v;
            b = b + 1;
          }
          let k = 0;
          while (k < 5) {
            k = k + 1;
            if (k === 3) {
              break;
            }
          }
          nested = nested + k;
          a = a + 1;
        }
        ctx.assert(nested === 46, `nested loops with receives: ${nested}`);
        ctx.assert(ctx.vars.noise === 0, "other events wait while the handler receives");
        ctx.send(s, "Ping", { from: ctx.self });
        let got = "";
        ctx.receive({
          Resp: () => {
            got = "resp";
          },
          Pong: (p) => {
            got = `pong ${p.k}`;
          },
        });
        ctx.assert(got === "pong 1", `the case for the event that came: ${got}`);
        ctx.send(ctx.self, "Again");
      },
      on: {
        Noise: (ctx) => ctx.update({ noise: ctx.vars.noise + 1 }),
        Again: (ctx) => {
          ctx.assert(ctx.vars.noise === 1, "Noise ran once the entry was done");
          const s = ctx.vars.server!;
          if (ctx.vars.noise > 0) {
            ctx.send(s, "Req", { from: ctx.self, n: 9 });
            ctx.receive({
              Resp: (r) => {
                if (r.v === 90) {
                  ctx.goto("Done");
                }
              },
            });
          }
          ctx.update({ after: true });
        },
      },
      exit: (ctx) => ctx.update({ exits: ctx.vars.exits + 1 }),
    },
    Done: {
      entry: (ctx) => {
        ctx.assert(ctx.vars.exits === 1, "exit runs at the goto, not at the receives");
        ctx.assert(!ctx.vars.after, "a goto in a case ends the handler");
      },
    },
  },
});

export const tcReceive = test({ main: Client, machines: [Client, Server] });
