// Self-checking model for ctx helpers that wait: a helper that receives and returns the
// payload, early returns, a helper called in a loop and twice in one handler, a helper
// that calls another one, one that receives in its own loop and with cases, and locals
// of the same name in the helper and its caller.
import { events, machine, test, type MachineCtx, type MachineId } from "tsp";

export const E = events<{
  Req: { from: MachineId; n: number };
  Resp: { v: number };
  Ping: { from: MachineId };
  Pong: { k: number };
  Noise: void;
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

type Ctx = MachineCtx<typeof E, { server: MachineId | null; noise: number; calls: number }, string>;

// Sends a request and waits for its response.
function request(ctx: Ctx, n: number): number {
  ctx.update({ calls: ctx.vars.calls + 1 });
  if (n < 0) {
    return -1;
  }
  ctx.send(ctx.vars.server!, "Req", { from: ctx.self, n });
  const r = ctx.receive("Resp");
  return r.v;
}

// Sums the responses for 0..k-1, through `request`.
function sum(ctx: Ctx, k: number): number {
  let total = 0;
  let n = 0;
  while (n < k) {
    const r = request(ctx, n);
    total = total + r;
    n = n + 1;
  }
  return total;
}

// Waits in its own loop, without a return value.
function drain(ctx: Ctx, k: number) {
  let i = 0;
  while (i < k) {
    ctx.send(ctx.vars.server!, "Ping", { from: ctx.self });
    ctx.receive({
      Pong: () => {},
      Resp: () => {
        i = k;
      },
    });
    i = i + 1;
  }
}

export const Client = machine(E)({
  vars: { server: null as MachineId | null, noise: 0, calls: 0 },
  initial: "Start",
  states: {
    Start: {
      entry: (ctx) => {
        ctx.update({ server: ctx.new(Server) });
        ctx.send(ctx.self, "Noise");
        const n = 7;
        const a = request(ctx, 2);
        ctx.assert(a === 20, `a helper's result: ${a}`);
        ctx.assert(n === 7, "the caller's local keeps its value");
        let b = 0;
        b = request(ctx, 3);
        ctx.assert(b === 30, `assigned from a helper: ${b}`);
        const neg = request(ctx, -5);
        ctx.assert(neg === -1, "an early return");
        let total = 0;
        for (const k of [1, 2]) {
          const r = request(ctx, k);
          total = total + r;
        }
        ctx.assert(total === 30, `a helper in a loop: ${total}`);
        const s = sum(ctx, 3);
        ctx.assert(s === 30, `a helper that calls a helper: ${s}`);
        drain(ctx, 2);
        ctx.assert(ctx.vars.calls === 8, `calls: ${ctx.vars.calls}`);
        ctx.assert(ctx.vars.noise === 0, "other events wait while a helper receives");
      },
      on: {
        Noise: (ctx) => ctx.update({ noise: ctx.vars.noise + 1 }),
      },
    },
  },
});

export const tcReceiveHelpers = test({ main: Client, machines: [Client, Server] });
