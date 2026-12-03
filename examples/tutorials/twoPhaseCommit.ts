// Port of the P tutorial "2_TwoPhaseCommit" (https://github.com/p-org/P, Tutorial/2_TwoPhaseCommit,
// with Tutorial/Common/Timer and Tutorial/Common/FailureInjector).
// Copyright (c) 2015 P Developers, MIT License (see LICENSE-P.txt). Changes from upstream:
// - Events whose payload was a bare int (eCommitTrans, eAbortTrans, ...) carry an object.
// - The client's blocking `receive` is a `waiting` state for the read response.
// - Coordinator functions (DoGlobalCommit, DoGlobalAbort, BroadcastToAllParticipants) are ctx
//   helpers. P's `event`/`any` broadcast becomes one broadcast per event. The shared test
//   setup is a named handler.
// Upstream's results, which `tests/tutorials.rs` checks: tcSingleClientNoFailure passes,
// tcMultipleClientsNoFailure fails ("Record read is not same as what was written": another
// client can overwrite the key between the write and the read), and
// tcMultipleClientsWithFailure fails Progress (a halted participant never answers).
import { events, machine, spec, test, add, put, remove, type MachineCtx, type MachineId, type Payload } from "tsp";

type TransStatus = "SUCCESS" | "ERROR" | "TIMEOUT";
type Trans = { key: string; val: number; transId: number };

export const E = events<{
  // clients <-> coordinator
  eWriteTransReq: { client: MachineId; trans: Trans };
  eWriteTransResp: { transId: number; status: TransStatus };
  eReadTransReq: { client: MachineId; key: string };
  eReadTransResp: { key: string; val: number; status: TransStatus };
  // coordinator <-> participants
  ePrepareReq: Trans;
  ePrepareResp: { participant: MachineId; transId: number; status: TransStatus };
  eCommitTrans: { transId: number };
  eAbortTrans: { transId: number };
  eInformCoordinator: { coordinator: MachineId };
  // Timer
  eStartTimer: void;
  eCancelTimer: void;
  eTimeOut: void;
  eDelayedTimeOut: void;
  // FailureInjector
  eDelayNodeFailure: void;
  eShutDown: { node: MachineId };
  // specs and test drivers
  eMonitor_AtomicityInitialize: { numParticipants: number };
  eSetup: { numClients: number; numParticipants: number; numTransPerClient: number; failParticipants: number };
}>();

// ---- Timer (Tutorial/Common/Timer) -----------------------------------------------------

// An OS timer: fires eventually, at a time the checker picks.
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

// Shuts down `nFailures` of `nodes`, at times the checker picks.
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

// ---- Coordinator ----------------------------------------------------------------------

type CoordinatorVars = {
  participants: ReadonlySet<MachineId>;
  // the write transaction being served
  currentClient: MachineId | null;
  currentTrans: Trans;
  // previously seen transaction ids
  seenTransIds: ReadonlySet<number>;
  timer: MachineId | null;
  countPrepareResponses: number;
};
type CoordinatorState = "Init" | "WaitForTransactions" | "WaitForPrepareResponses";
type CoordinatorCtx = MachineCtx<typeof E, CoordinatorVars, CoordinatorState>;

function doGlobalAbort(ctx: CoordinatorCtx, respStatus: TransStatus) {
  // ask every participant to abort, and fail the transaction
  const transId = ctx.vars.currentTrans.transId;
  for (const p of ctx.vars.participants) {
    ctx.send(p, "eAbortTrans", { transId });
  }
  ctx.send(ctx.vars.currentClient!, "eWriteTransResp", { transId, status: respStatus });
  if (respStatus !== "TIMEOUT") {
    ctx.send(ctx.vars.timer!, "eCancelTimer");
  }
}

function doGlobalCommit(ctx: CoordinatorCtx) {
  // ask every participant to commit, and answer the client
  const transId = ctx.vars.currentTrans.transId;
  for (const p of ctx.vars.participants) {
    ctx.send(p, "eCommitTrans", { transId });
  }
  ctx.send(ctx.vars.currentClient!, "eWriteTransResp", { transId, status: "SUCCESS" });
  ctx.send(ctx.vars.timer!, "eCancelTimer");
}

// Serves write transactions one at a time: prepare at every participant, then commit if all
// agree, else abort. A timeout aborts too. Reads go to a participant the checker picks.
export const Coordinator = machine(E)<CoordinatorVars, CoordinatorState>({
  vars: {
    participants: new Set(),
    currentClient: null,
    currentTrans: { key: "", val: 0, transId: 0 },
    seenTransIds: new Set(),
    timer: null,
    countPrepareResponses: 0,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        const timer = ctx.new(Timer, { client: ctx.self });
        ctx.update({ timer });
        // tell every participant who the coordinator is
        for (const p of ctx.vars.participants) {
          ctx.send(p, "eInformCoordinator", { coordinator: ctx.self });
        }
        ctx.goto("WaitForTransactions");
      },
    },
    WaitForTransactions: {
      on: {
        eWriteTransReq: (ctx, wTrans) => {
          // transaction ids must be unique
          if (ctx.vars.seenTransIds.has(wTrans.trans.transId)) {
            ctx.send(wTrans.client, "eWriteTransResp", { transId: wTrans.trans.transId, status: "TIMEOUT" });
            return;
          }
          ctx.update({ currentClient: wTrans.client, currentTrans: wTrans.trans });
          for (const p of ctx.vars.participants) {
            ctx.send(p, "ePrepareReq", wTrans.trans);
          }
          // start the timer while waiting for every participant
          ctx.send(ctx.vars.timer!, "eStartTimer");
          ctx.goto("WaitForPrepareResponses");
        },
        eReadTransReq: (ctx, rTrans) => {
          ctx.send(ctx.choose(ctx.vars.participants), "eReadTransReq", rTrans);
        },
      },
      // responses and timeouts of the previous transaction
      ignore: ["ePrepareResp", "eTimeOut"],
    },
    WaitForPrepareResponses: {
      // transactions are served one at a time
      defer: ["eWriteTransReq"],
      on: {
        ePrepareResp: (ctx, resp) => {
          // only responses for the current transaction count
          if (ctx.vars.currentTrans.transId === resp.transId) {
            if (resp.status === "SUCCESS") {
              ctx.update({ countPrepareResponses: ctx.vars.countPrepareResponses + 1 });
              if (ctx.vars.countPrepareResponses === ctx.vars.participants.size) {
                doGlobalCommit(ctx);
                ctx.goto("WaitForTransactions");
              }
            } else {
              doGlobalAbort(ctx, "ERROR");
              ctx.goto("WaitForTransactions");
            }
          }
        },
        eTimeOut: (ctx) => {
          doGlobalAbort(ctx, "TIMEOUT");
          ctx.goto("WaitForTransactions");
        },
        eReadTransReq: (ctx, rTrans) => {
          ctx.send(ctx.choose(ctx.vars.participants), "eReadTransReq", rTrans);
        },
      },
      exit: (ctx) => ctx.update({ countPrepareResponses: 0 }),
    },
  },
});

// ---- Participant ----------------------------------------------------------------------

// Keeps a key-value store updated by committed transactions. Accepts a prepare unless the
// key already holds a newer transaction.
export const Participant = machine(E)({
  vars: {
    kvStore: new Map<string, Trans>() as ReadonlyMap<string, Trans>,
    // write transactions neither committed nor aborted yet
    pendingWriteTrans: new Map<number, Trans>() as ReadonlyMap<number, Trans>,
    coordinator: null as MachineId | null,
  },
  initial: "Init",
  states: {
    Init: {
      on: {
        eInformCoordinator: (ctx, e) => {
          ctx.update({ coordinator: e.coordinator });
          ctx.goto("WaitForRequests");
        },
      },
      defer: ["eShutDown"],
    },
    WaitForRequests: {
      on: {
        eAbortTrans: (ctx, { transId }) => {
          ctx.assert(
            ctx.vars.pendingWriteTrans.has(transId),
            `Abort request for a non-pending transaction, transId: ${transId}`,
          );
          ctx.update({ pendingWriteTrans: remove(ctx.vars.pendingWriteTrans, transId) });
        },
        eCommitTrans: (ctx, { transId }) => {
          ctx.assert(
            ctx.vars.pendingWriteTrans.has(transId),
            `Commit request for a non-pending transaction, transId: ${transId}`,
          );
          const trans = ctx.vars.pendingWriteTrans.get(transId)!;
          ctx.update({
            kvStore: put(ctx.vars.kvStore, trans.key, trans),
            pendingWriteTrans: remove(ctx.vars.pendingWriteTrans, transId),
          });
        },
        ePrepareReq: (ctx, prepareReq) => {
          ctx.assert(
            !ctx.vars.pendingWriteTrans.has(prepareReq.transId),
            `Duplicate transaction ids not allowed!, received transId: ${prepareReq.transId}`,
          );
          ctx.update({ pendingWriteTrans: put(ctx.vars.pendingWriteTrans, prepareReq.transId, prepareReq) });
          const kv = ctx.vars.kvStore;
          if (!kv.has(prepareReq.key) || (kv.has(prepareReq.key) && prepareReq.transId > kv.get(prepareReq.key)!.transId)) {
            ctx.send(ctx.vars.coordinator!, "ePrepareResp", { participant: ctx.self, transId: prepareReq.transId, status: "SUCCESS" });
          } else {
            ctx.send(ctx.vars.coordinator!, "ePrepareResp", { participant: ctx.self, transId: prepareReq.transId, status: "ERROR" });
          }
        },
        eReadTransReq: (ctx, req) => {
          if (ctx.vars.kvStore.has(req.key)) {
            ctx.send(req.client, "eReadTransResp", { key: req.key, val: ctx.vars.kvStore.get(req.key)!.val, status: "SUCCESS" });
          } else {
            ctx.send(req.client, "eReadTransResp", { key: "", val: -1, status: "ERROR" });
          }
        },
        eShutDown: (ctx) => ctx.halt(),
      },
    },
  },
});

// ---- Specs ----------------------------------------------------------------------------

// Atomicity: a transaction is committed only if every participant agreed, and fails only if
// at least one refused.
export const AtomicityInvariant = spec(E)({
  observes: ["eWriteTransResp", "ePrepareResp", "eMonitor_AtomicityInitialize"],
  vars: {
    // transaction id -> response status -> number of participants that sent it
    participantsResponse: new Map<number, ReadonlyMap<TransStatus, number>>() as ReadonlyMap<
      number,
      ReadonlyMap<TransStatus, number>
    >,
    numParticipants: 0,
  },
  initial: "Init",
  states: {
    Init: {
      on: {
        eMonitor_AtomicityInitialize: (ctx, e) => {
          ctx.update({ numParticipants: e.numParticipants });
          ctx.goto("WaitForEvents");
        },
      },
    },
    WaitForEvents: {
      on: {
        ePrepareResp: (ctx, resp) => {
          const transId = resp.transId;
          if (!ctx.vars.participantsResponse.has(transId)) {
            const fresh: ReadonlyMap<TransStatus, number> = new Map();
            ctx.update({
              participantsResponse: put(ctx.vars.participantsResponse, transId, put(put(fresh, "SUCCESS", 0), "ERROR", 0)),
            });
          }
          const counts = ctx.vars.participantsResponse.get(transId)!;
          ctx.update({
            participantsResponse: put(
              ctx.vars.participantsResponse,
              transId,
              put(counts, resp.status, counts.get(resp.status)! + 1),
            ),
          });
        },
        eWriteTransResp: (ctx, resp) => {
          ctx.assert(
            ctx.vars.participantsResponse.has(resp.transId) || resp.status === "TIMEOUT",
            "Write transaction was responded to the client without receiving any responses from the participants!",
          );
          if (resp.status === "SUCCESS") {
            const counts = ctx.vars.participantsResponse.get(resp.transId)!;
            ctx.assert(
              counts.get("SUCCESS")! === ctx.vars.numParticipants,
              `Write transaction was responded as committed before receiving success from all participants. participants sent success: ${counts.get("SUCCESS")!}, participants sent error: ${counts.get("ERROR")!}`,
            );
          } else if (resp.status === "ERROR") {
            const counts = ctx.vars.participantsResponse.get(resp.transId)!;
            ctx.assert(
              counts.get("ERROR")! > 0,
              `Write transaction ${resp.transId} was responded as failed before receiving error from atleast one participant.participants sent success: ${counts.get("SUCCESS")!}, participants sent error: ${counts.get("ERROR")!}`,
            );
          }
          ctx.update({ participantsResponse: remove(ctx.vars.participantsResponse, resp.transId) });
        },
      },
    },
  },
});

// Progress (liveness): every transaction a client sends is eventually answered.
export const Progress = spec(E)({
  observes: ["eWriteTransReq", "eWriteTransResp"],
  vars: { pendingTransactions: 0 },
  initial: "Init",
  states: {
    Init: {
      on: {
        eWriteTransReq: (ctx) => {
          ctx.update({ pendingTransactions: ctx.vars.pendingTransactions + 1 });
          ctx.goto("WaitForResponses");
        },
      },
    },
    WaitForResponses: {
      hot: true,
      on: {
        eWriteTransResp: (ctx) => {
          ctx.update({ pendingTransactions: ctx.vars.pendingTransactions - 1 });
          if (ctx.vars.pendingTransactions === 0) {
            ctx.goto("AllTransactionsFinished");
          }
        },
        eWriteTransReq: (ctx) => ctx.update({ pendingTransactions: ctx.vars.pendingTransactions + 1 }),
      },
    },
    AllTransactionsFinished: {
      cold: true,
      on: {
        eWriteTransReq: (ctx) => {
          ctx.update({ pendingTransactions: ctx.vars.pendingTransactions + 1 });
          ctx.goto("WaitForResponses");
        },
      },
    },
  },
});

// ---- Client (test harness) ------------------------------------------------------------

// Issues N write transactions with random keys and values. After a successful write it
// reads the key back and checks the value.
export const Client = machine(E)({
  vars: {
    coordinator: null as MachineId | null,
    currTransaction: { key: "", val: 0, transId: 0 } as Trans,
    N: 0,
    id: 0,
  },
  initial: "SendWriteTransaction",
  states: {
    SendWriteTransaction: {
      entry: (ctx) => {
        // ChooseRandomTransaction; `id * 100 + N` is upstream's hack for unique ids
        const trans: Trans = { key: `${ctx.choose(10)}`, val: ctx.choose(10), transId: ctx.vars.id * 100 + ctx.vars.N };
        ctx.update({ currTransaction: trans });
        ctx.send(ctx.vars.coordinator!, "eWriteTransReq", { client: ctx.self, trans });
      },
      on: {
        eWriteTransResp: (ctx, writeResp) => {
          if (writeResp.status === "SUCCESS") {
            ctx.send(ctx.vars.coordinator!, "eReadTransReq", { client: ctx.self, key: ctx.vars.currTransaction.key });
            ctx.goto("ConfirmTransaction");
          }
          // has more work to do?
          if (ctx.vars.N > 0) {
            ctx.update({ N: ctx.vars.N - 1 });
            ctx.goto("SendWriteTransaction");
          }
          ctx.goto("Done");
        },
      },
    },
    // Upstream's `receive`: wait for the read of the key just written.
    ConfirmTransaction: {
      waiting: true,
      on: {
        eReadTransResp: (ctx, readResp) => {
          ctx.assert(
            readResp.key === ctx.vars.currTransaction.key && readResp.val === ctx.vars.currTransaction.val,
            `Record read is not same as what was written by the client:: read - ${readResp.val}, written - ${ctx.vars.currTransaction.val}`,
          );
          if (ctx.vars.N > 0) {
            ctx.update({ N: ctx.vars.N - 1 });
            ctx.goto("SendWriteTransaction");
          }
          ctx.goto("Done");
        },
      },
    },
    Done: {},
  },
});

// ---- Test drivers ---------------------------------------------------------------------

type DriverState = "Init";

// Upstream's SetUpTwoPhaseCommitSystem.
function setUpTwoPhaseCommitSystem(
  ctx: MachineCtx<typeof E, {}, DriverState>,
  config: Payload<typeof E, "eSetup">,
) {
  let participants: ReadonlySet<MachineId> = new Set();
  let i = 0;
  while (i < config.numParticipants) {
    participants = add(participants, ctx.new(Participant));
    i = i + 1;
  }
  // tell the spec how many participants there are
  ctx.announce("eMonitor_AtomicityInitialize", { numParticipants: config.numParticipants });
  const coordinator = ctx.new(Coordinator, { participants });
  i = 0;
  while (i < config.numClients) {
    ctx.new(Client, { coordinator, N: config.numTransPerClient, id: i + 1 });
    i = i + 1;
  }
  if (config.failParticipants > 0) {
    ctx.new(FailureInjector, { nodes: participants, nFailures: config.failParticipants });
  }
}

export const SingleClientNoFailure = machine(E)<{}, DriverState>({
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => ctx.raise("eSetup", { numClients: 1, numParticipants: 3, numTransPerClient: 2, failParticipants: 0 }),
      on: { eSetup: setUpTwoPhaseCommitSystem },
    },
  },
});

export const MultipleClientsNoFailure = machine(E)<{}, DriverState>({
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => ctx.raise("eSetup", { numClients: 2, numParticipants: 3, numTransPerClient: 2, failParticipants: 0 }),
      on: { eSetup: setUpTwoPhaseCommitSystem },
    },
  },
});

export const MultipleClientsWithFailure = machine(E)<{}, DriverState>({
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => ctx.raise("eSetup", { numClients: 2, numParticipants: 3, numTransPerClient: 2, failParticipants: 1 }),
      on: { eSetup: setUpTwoPhaseCommitSystem },
    },
  },
});

export const tcSingleClientNoFailure = test({
  main: SingleClientNoFailure,
  machines: [SingleClientNoFailure, Coordinator, Participant, Timer, Client, FailureInjector],
});

export const tcMultipleClientsNoFailure = test({
  main: MultipleClientsNoFailure,
  machines: [MultipleClientsNoFailure, Coordinator, Participant, Timer, Client, FailureInjector],
  assert: [AtomicityInvariant, Progress],
});

export const tcMultipleClientsWithFailure = test({
  main: MultipleClientsWithFailure,
  machines: [MultipleClientsWithFailure, Coordinator, Participant, Timer, Client, FailureInjector],
  assert: [Progress],
});
