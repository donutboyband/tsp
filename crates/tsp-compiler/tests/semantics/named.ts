// Self-checking model for named handlers: module-level functions typed with
// MachineCtx/SpecMachineCtx, used by several states and machines.
import { events, machine, spec, test, type MachineCtx, type MachineId, type Payload, type SpecMachineCtx } from "tsp";

export const E = events<{
  Hello: { from: MachineId };
  Ping: { n: number };
  Pong: { n: number };
  Stop: void;
}>();

type Ev = typeof E;
type EchoVars = { client: MachineId | null; seen: number };
type EchoState = "Fresh" | "Warm";

function onHello(ctx: MachineCtx<Ev, EchoVars, EchoState>, e: Payload<Ev, "Hello">) {
  ctx.update({ client: e.from });
}

// Used by both states: it is lowered once per state, so `ctx.goto` and `ctx.vars` work in each.
function onPing(ctx: MachineCtx<Ev, EchoVars, EchoState>, { n }: Payload<Ev, "Ping">) {
  ctx.update({ seen: ctx.vars.seen + 1 });
  ctx.send(ctx.vars.client!, "Pong", { n: n + 1 });
  if (ctx.vars.seen >= 2) {
    ctx.goto("Warm");
  }
}

export const Echo = machine(E)<EchoVars, EchoState>({
  vars: { client: null, seen: 0 },
  initial: "Fresh",
  states: {
    Fresh: { on: { Hello: onHello, Ping: onPing } },
    Warm: { on: { Ping: onPing } },
  },
});

type ClientVars = { echo: MachineId | null; got: number };
type ClientState = "Talking" | "Finished";

function onPong(ctx: MachineCtx<Ev, ClientVars, ClientState>, e: Payload<Ev, "Pong">) {
  ctx.assert(e.n === ctx.vars.got * 10 + 1, "pong answers the matching ping");
  ctx.update({ got: ctx.vars.got + 1 });
  if (ctx.vars.got < 3) {
    ctx.send(ctx.vars.echo!, "Ping", { n: ctx.vars.got * 10 });
  } else {
    ctx.announce("Stop");
    ctx.goto("Finished");
  }
}

function start(ctx: MachineCtx<Ev, ClientVars, ClientState>) {
  const echo = ctx.new(Echo);
  ctx.update({ echo });
  ctx.send(echo, "Hello", { from: ctx.self });
  ctx.send(echo, "Ping", { n: 0 });
}

export const Client = machine(E)<ClientVars, ClientState>({
  vars: { echo: null, got: 0 },
  initial: "Talking",
  states: {
    Talking: { entry: start, on: { Pong: onPong } },
    Finished: { ignore: ["Pong"] },
  },
});

type CountVars = { pongs: number };
type CountState = "Counting";

function countPong(ctx: SpecMachineCtx<Ev, CountVars, CountState>) {
  ctx.update({ pongs: ctx.vars.pongs + 1 });
}

function checkStop(ctx: SpecMachineCtx<Ev, CountVars, CountState>) {
  ctx.assert(ctx.vars.pongs === 3, "three pongs before Stop");
}

export const PongCount = spec(E)<CountVars, CountState>({
  observes: ["Pong", "Stop"],
  vars: { pongs: 0 },
  initial: "Counting",
  states: { Counting: { on: { Pong: countPong, Stop: checkStop } } },
});

export const tcNamed = test({ main: Client, machines: [Client, Echo], assert: [PongCount] });
