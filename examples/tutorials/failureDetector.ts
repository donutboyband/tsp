// Port of the P tutorial "4_FailureDetector" (https://github.com/p-org/P, Tutorial/4_FailureDetector,
// with Tutorial/Common/Timer and Tutorial/Common/FailureInjector).
// Copyright (c) 2015 P Developers, MIT License (see LICENSE-P.txt). Changes from upstream:
// - Events whose payload was a bare set or machine carry an object.
// - UnReliableSend is a ctx helper, shared by the detector and the nodes. The detector's
//   functions are written as loops in its handlers.
// Upstream's result, which `tests/tutorials.rs` checks: tcTest_FailureDetector reports a
// liveness bug in ReliableFailureDetector's hot state NodesShutDownButNotDetected. Pongs
// travel over an unreliable network, so a live node can be marked down while a halted one
// is waiting to be noticed, and the timer may keep the detector cycling.
import { events, machine, spec, test, add, remove, type MachineCtx, type MachineId } from "tsp";

export const E = events<{
  ePing: { fd: MachineId; trial: number };
  ePong: { node: MachineId; trial: number };
  eNotifyNodesDown: { nodes: ReadonlySet<MachineId> };
  // Timer
  eStartTimer: void;
  eCancelTimer: void;
  eTimeOut: void;
  eDelayedTimeOut: void;
  // FailureInjector
  eDelayNodeFailure: void;
  eShutDown: { node: MachineId };
}>();

// ---- Timer (Tutorial/Common/Timer) -----------------------------------------------------

export const Timer = machine(E)({
  vars: { client: null as MachineId | null },
  initial: "WaitForTimerRequests",
  states: {
    WaitForTimerRequests: {
      on: { eStartTimer: (ctx) => ctx.goto("TimerStarted") },
      ignore: ["eCancelTimer", "eDelayedTimeOut"],
    },
    TimerStarted: {
      entry: (ctx) => {
        // fire with a chance of 1/10 to avoid livelocks
        if (ctx.choose(10) === 0) {
          ctx.send(ctx.vars.client!, "eTimeOut");
          ctx.goto("WaitForTimerRequests");
        }
        ctx.send(ctx.self, "eDelayedTimeOut");
      },
      on: {
        eDelayedTimeOut: (ctx) => ctx.goto("TimerStarted"),
        eCancelTimer: (ctx) => ctx.goto("WaitForTimerRequests"),
      },
      defer: ["eStartTimer"],
    },
  },
});

// ---- Failure injector (Tutorial/Common/FailureInjector) --------------------------------

export const FailureInjector = machine(E)({
  vars: { nFailures: 0, nodes: new Set<MachineId>() as ReadonlySet<MachineId> },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.assert(ctx.vars.nFailures < ctx.vars.nodes.size);
        ctx.goto("FailOneNode");
      },
    },
    FailOneNode: {
      entry: (ctx) => {
        if (ctx.vars.nFailures === 0) {
          ctx.halt(); // done with all failures
        }
        if (ctx.chooseBool()) {
          const fail = ctx.choose(ctx.vars.nodes);
          ctx.send(fail, "eShutDown", { node: fail });
          ctx.update({ nodes: remove(ctx.vars.nodes, fail), nFailures: ctx.vars.nFailures - 1 });
        } else {
          ctx.send(ctx.self, "eDelayNodeFailure");
        }
      },
      on: { eDelayNodeFailure: (ctx) => ctx.goto("FailOneNode") },
    },
  },
});

// ---- Failure detector -----------------------------------------------------------------

// Tutorial/Common/FailureInjector's UnReliableSend: the network may drop the message.
function unReliableSendPing(ctx: MachineCtx<typeof E, {}, string>, target: MachineId, fd: MachineId, trial: number) {
  if (ctx.chooseBool()) {
    ctx.send(target, "ePing", { fd, trial });
  }
}

function unReliableSendPong(ctx: MachineCtx<typeof E, {}, string>, target: MachineId, node: MachineId, trial: number) {
  if (ctx.chooseBool()) {
    ctx.send(target, "ePong", { node, trial });
  }
}

// Answers each ping with a pong, over an unreliable network.
export const Node = machine(E)({
  initial: "WaitForPing",
  states: {
    WaitForPing: {
      on: {
        ePing: (ctx, req) => unReliableSendPong(ctx, req.fd, ctx.self, req.trial),
        eShutDown: (ctx) => ctx.halt(),
      },
    },
  },
});

// Keeps its view of the alive nodes up to date.
export const Client = machine(E)({
  vars: { myViewOfAliveNodes: new Set<MachineId>() as ReadonlySet<MachineId> },
  initial: "Init",
  states: {
    Init: {
      on: {
        eNotifyNodesDown: (ctx, e) => {
          let alive = ctx.vars.myViewOfAliveNodes;
          for (const n of e.nodes) {
            alive = remove(alive, n);
          }
          ctx.update({ myViewOfAliveNodes: alive });
        },
      },
    },
  },
});

// Pings the nodes in rounds. A node that misses three rounds of pings is reported down to
// every client.
export const FailureDetector = machine(E)({
  vars: {
    nodes: new Set<MachineId>() as ReadonlySet<MachineId>,
    clients: new Set<MachineId>() as ReadonlySet<MachineId>,
    // ping attempts made in this round
    attempts: 0,
    alive: new Set<MachineId>() as ReadonlySet<MachineId>,
    // nodes that answered in this round
    respInCurrRound: new Set<MachineId>() as ReadonlySet<MachineId>,
    timer: null as MachineId | null,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.update({ alive: ctx.vars.nodes, timer: ctx.new(Timer, { client: ctx.self }) });
        ctx.goto("SendPingsToAllNodes");
      },
    },
    SendPingsToAllNodes: {
      entry: (ctx) => {
        if (ctx.vars.alive.size === 0) {
          ctx.halt(); // no alive nodes, no work to do
        }
        // ping the nodes that haven't answered, over the unreliable network
        for (const n of ctx.vars.nodes) {
          if (ctx.vars.alive.has(n) && !ctx.vars.respInCurrRound.has(n)) {
            unReliableSendPing(ctx, n, ctx.self, ctx.vars.attempts);
          }
        }
        ctx.send(ctx.vars.timer!, "eStartTimer");
      },
      on: {
        ePong: (ctx, pong) => {
          // pongs from nodes already marked down don't count
          if (ctx.vars.alive.has(pong.node)) {
            ctx.update({ respInCurrRound: add(ctx.vars.respInCurrRound, pong.node) });
            if (ctx.vars.respInCurrRound.size === ctx.vars.alive.size) {
              // no change in this round
              ctx.send(ctx.vars.timer!, "eCancelTimer");
              ctx.goto("ResetAndStartAgain");
            }
          }
        },
        eTimeOut: (ctx) => {
          ctx.update({ attempts: ctx.vars.attempts + 1 });
          if (ctx.vars.respInCurrRound.size < ctx.vars.alive.size) {
            // at most three attempts
            if (ctx.vars.attempts < 3) {
              ctx.goto("SendPingsToAllNodes");
            }
            // ComputeNodesDownAndUpdateAliveSet
            let nodesDown: ReadonlySet<MachineId> = new Set();
            let alive = ctx.vars.alive;
            for (const n of ctx.vars.nodes) {
              if (alive.has(n) && !ctx.vars.respInCurrRound.has(n)) {
                alive = remove(alive, n);
                nodesDown = add(nodesDown, n);
              }
            }
            ctx.update({ alive });
            // notifications to clients are reliable
            for (const c of ctx.vars.clients) {
              ctx.send(c, "eNotifyNodesDown", { nodes: nodesDown });
            }
          }
          ctx.goto("ResetAndStartAgain");
        },
      },
    },
    ResetAndStartAgain: {
      entry: (ctx) => {
        ctx.update({ attempts: 0, respInCurrRound: new Set() });
        // wait between rounds
        ctx.send(ctx.vars.timer!, "eStartTimer");
      },
      on: { eTimeOut: (ctx) => ctx.goto("SendPingsToAllNodes") },
      // late pongs of a finished round
      ignore: ["ePong"],
    },
  },
});

// ---- Spec -----------------------------------------------------------------------------

// Liveness: every node the failure injector shuts down is eventually reported down.
export const ReliableFailureDetector = spec(E)({
  observes: ["eNotifyNodesDown", "eShutDown"],
  vars: {
    nodesShutdownAndNotDetected: new Set<MachineId>() as ReadonlySet<MachineId>,
    nodesDownDetected: new Set<MachineId>() as ReadonlySet<MachineId>,
  },
  initial: "AllShutdownNodesAreDetected",
  states: {
    AllShutdownNodesAreDetected: {
      on: {
        eNotifyNodesDown: (ctx, e) => {
          for (const n of e.nodes) {
            ctx.update({
              nodesShutdownAndNotDetected: remove(ctx.vars.nodesShutdownAndNotDetected, n),
              nodesDownDetected: add(ctx.vars.nodesDownDetected, n),
            });
          }
        },
        eShutDown: (ctx, { node }) => {
          if (!ctx.vars.nodesDownDetected.has(node)) {
            ctx.update({ nodesShutdownAndNotDetected: add(ctx.vars.nodesShutdownAndNotDetected, node) });
            ctx.goto("NodesShutDownButNotDetected");
          }
        },
      },
    },
    // some shut-down node hasn't been detected yet
    NodesShutDownButNotDetected: {
      hot: true,
      on: {
        eNotifyNodesDown: (ctx, e) => {
          for (const n of e.nodes) {
            ctx.update({
              nodesShutdownAndNotDetected: remove(ctx.vars.nodesShutdownAndNotDetected, n),
              nodesDownDetected: add(ctx.vars.nodesDownDetected, n),
            });
          }
          if (ctx.vars.nodesShutdownAndNotDetected.size === 0) {
            ctx.goto("AllShutdownNodesAreDetected");
          }
        },
        eShutDown: (ctx, { node }) => {
          if (!ctx.vars.nodesDownDetected.has(node)) {
            ctx.update({ nodesShutdownAndNotDetected: add(ctx.vars.nodesShutdownAndNotDetected, node) });
          }
        },
      },
    },
  },
});

// ---- Test driver ----------------------------------------------------------------------

// Upstream's SetupSystemWithFailureInjector with 3 nodes and 2 clients.
export const TestMultipleClients = machine(E)({
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        const numNodes = 3;
        const numClients = 2;
        let nodes: ReadonlySet<MachineId> = new Set();
        let i = 0;
        while (i < numNodes) {
          nodes = add(nodes, ctx.new(Node));
          i = i + 1;
        }
        let clients: ReadonlySet<MachineId> = new Set();
        i = 0;
        while (i < numClients) {
          clients = add(clients, ctx.new(Client, { myViewOfAliveNodes: nodes }));
          i = i + 1;
        }
        ctx.new(FailureDetector, { nodes, clients });
        ctx.new(FailureInjector, { nodes, nFailures: Math.trunc(nodes.size / 2) + 1 });
      },
    },
  },
});

export const tcTest_FailureDetector = test({
  main: TestMultipleClients,
  machines: [TestMultipleClients, FailureDetector, Node, Client, Timer, FailureInjector],
  assert: [ReliableFailureDetector],
});
