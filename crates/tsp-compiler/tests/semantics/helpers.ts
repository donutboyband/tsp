// Self-checking model for ctx helpers: module-level functions that take a ctx and are called
// from handlers. Each machine that calls one gets its own P function.
import { events, machine, spec, test, add, type MachineCtx, type MachineId, type SpecMachineCtx } from "tsp";

export const E = events<{
  Hello: { from: MachineId };
  Ping: { n: number };
  Total: { sum: number };
  Seen: { n: number };
}>();

type Ev = typeof E;

// Shared by every machine: any vars, any states.
function broadcast(ctx: MachineCtx<Ev, {}, string>, to: ReadonlySet<MachineId>, n: number): number {
  let sent = 0;
  for (const p of to) {
    ctx.send(p, "Ping", { n });
    sent = sent + 1;
  }
  ctx.announce("Seen", { n: sent });
  return sent;
}

type HubVars = { peers: ReadonlySet<MachineId>; pinged: number; sum: number; marks: number; marked: number };
type HubState = "Gathering" | "Pinging";
type HubCtx = MachineCtx<Ev, HubVars, HubState>;

// Reads and updates this machine's vars, and calls another helper.
function pingAll(ctx: HubCtx, n: number) {
  const sent = broadcast(ctx, ctx.vars.peers, n);
  ctx.update({ pinged: ctx.vars.pinged + sent });
}

// Writes a var while an update's values are evaluated.
function mark(ctx: HubCtx): number {
  ctx.update({ marks: ctx.vars.marks + 100 });
  return 1;
}

function addPeer(ctx: HubCtx, peer: MachineId): boolean {
  const before = ctx.vars.peers.size;
  ctx.update({ peers: add(ctx.vars.peers, peer) });
  return ctx.vars.peers.size > before;
}

export const Hub = machine(E)<HubVars, HubState>({
  vars: { peers: new Set(), pinged: 0, sum: 0, marks: 0, marked: 0 },
  initial: "Gathering",
  states: {
    Gathering: {
      entry: (ctx) => {
        ctx.new(Peer, { hub: ctx.self });
        ctx.new(Peer, { hub: ctx.self });
        spawnEcho(ctx, 7);
      },
      on: {
        Hello: (ctx, e) => {
          ctx.assert(addPeer(ctx, e.from), "a new peer is added");
          ctx.assert(!addPeer(ctx, e.from), "adding a peer twice changes nothing");
          if (ctx.vars.peers.size === 2) {
            pingAll(ctx, 10);
            // the helper's update is visible after the call
            ctx.assert(ctx.vars.pinged === 2, "the helper updated pinged");
            // TS evaluates both values (mark adds 100 to marks), then assigns marks = 0.
            ctx.update({ marks: 0, marked: mark(ctx) });
            ctx.assert(ctx.vars.marks === 0 && ctx.vars.marked === 1, "an update assigns after a helper in it ran");
            ctx.goto("Pinging");
          }
        },
      },
    },
    Pinging: {
      on: {
        Total: (ctx, e) => {
          ctx.update({ sum: ctx.vars.sum + e.sum });
          if (ctx.vars.sum === 22) {
            pingAll(ctx, 0);
            ctx.assert(ctx.vars.pinged === 4, "second round");
          }
        },
        Hello: (ctx) => ctx.assert(false, "no Hello after gathering"),
      },
    },
  },
});

export const Peer = machine(E)({
  vars: { hub: null as MachineId | null, got: 0 },
  initial: "Up",
  states: {
    Up: {
      entry: (ctx) => ctx.send(ctx.vars.hub!, "Hello", { from: ctx.self }),
      on: {
        Ping: (ctx, e) => {
          ctx.update({ got: ctx.vars.got + 1 });
          if (e.n > 0) {
            // the same helper, in another machine
            const sent = broadcast(ctx, new Set<MachineId>(), 0);
            ctx.assert(sent === 0, "nobody to send to");
            ctx.send(ctx.vars.hub!, "Total", { sum: e.n + 1 });
          }
        },
      },
    },
  },
});

type CountVars = { seen: number; rounds: number };

function count(ctx: SpecMachineCtx<Ev, CountVars, "Counting">, n: number) {
  ctx.update({ seen: ctx.vars.seen + n, rounds: ctx.vars.rounds + 1 });
}

export const SeenCount = spec(E)<CountVars, "Counting">({
  observes: ["Seen"],
  vars: { seen: 0, rounds: 0 },
  initial: "Counting",
  states: {
    Counting: {
      on: {
        Seen: (ctx, e) => {
          count(ctx, e.n);
          ctx.assert(ctx.vars.seen <= 4, "at most two rounds of two pings");
          ctx.assert(ctx.vars.rounds <= 4, "two hub rounds and two empty peer broadcasts");
        },
      },
    },
  },
});

// A machine created only inside a helper: its init fields come from the helper's ctx.new.
export const Echo = machine(E)({
  vars: { start: 0, hub: null as MachineId | null },
  initial: "Up",
  states: {
    Up: {
      entry: (ctx) => {
        ctx.assert(ctx.vars.start === 7, "init fields set inside a helper reach the machine");
        ctx.assert(ctx.vars.hub !== null, "every field is passed");
      },
    },
  },
});

function spawnEcho(ctx: MachineCtx<Ev, {}, string>, start: number): MachineId {
  return ctx.new(Echo, { start, hub: ctx.self });
}

export const tcHelpers = test({ main: Hub, machines: [Hub, Peer, Echo], assert: [SeenCount] });
