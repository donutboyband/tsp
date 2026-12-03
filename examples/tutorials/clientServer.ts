// Port of the P tutorial "1_ClientServer" (https://github.com/p-org/P, Tutorial/1_ClientServer).
// Copyright (c) 2015 P Developers, MIT License (see LICENSE-P.txt). Changes from upstream:
// - `ReadBankBalance` used a blocking `receive`; BankServer waits in its own state instead,
//   deferring other requests, which is what `receive` does.
// - The `AbstractBankServer -> BankServer` module swap is a driver that creates the
//   abstract server.
// - Upstream's "Hint 3" is applied: each client makes at most four withdrawals, so request
//   ids stay unique (upstream's `accountId * 100` ids collide after 100 requests).
// - AbstractBankServer has the fix for upstream's injected bug (`> 10` should be `>= 10`).
//   `tests/tutorials.rs` puts the bug back and expects the same failure as upstream.
import {
  events,
  machine,
  spec,
  test,
  add,
  put,
  remove,
  type MachineCtx,
  type MachineId,
  type Payload,
} from "tsp";

type WithDrawRespStatus = "WITHDRAW_SUCCESS" | "WITHDRAW_ERROR";
type WithDrawReq = { source: MachineId; accountId: number; amount: number; rId: number };
type WithDrawResp = { status: WithDrawRespStatus; accountId: number; balance: number; rId: number };

export const E = events<{
  // client <-> bank server
  eWithDrawReq: WithDrawReq;
  eWithDrawResp: WithDrawResp;
  // bank server <-> database
  eUpdateQuery: { accountId: number; balance: number };
  eReadQuery: { accountId: number };
  eReadQueryResp: { accountId: number; balance: number };
  // initializes BankBalanceIsAlwaysCorrect with every account's starting balance
  eSpec_BankBalanceIsAlwaysCorrect_Init: { balances: ReadonlyMap<number, number> };
  // test drivers
  eSetup: { numClients: number };
  eStartClients: { server: MachineId };
}>();

// ---- Client ---------------------------------------------------------------------------

export const Client = machine(E)({
  vars: {
    server: null as MachineId | null,
    accountId: 0,
    nextReqId: 0,
    currentBalance: 0,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        // hacky (as upstream): request ids are unique because account ids are
        ctx.update({ nextReqId: ctx.vars.accountId * 100 + 1 });
        ctx.goto("WithdrawMoney");
      },
    },
    WithdrawMoney: {
      entry: (ctx) => {
        // with 10 or less, wait for deposits before withdrawing more
        if (ctx.vars.currentBalance <= 10) {
          ctx.goto("NoMoneyToWithDraw");
        }
        // a random amount between 1 and the current balance
        ctx.send(ctx.vars.server!, "eWithDrawReq", {
          source: ctx.self,
          accountId: ctx.vars.accountId,
          amount: ctx.choose(ctx.vars.currentBalance) + 1,
          rId: ctx.vars.nextReqId,
        });
        ctx.update({ nextReqId: ctx.vars.nextReqId + 1 });
      },
      on: {
        eWithDrawResp: (ctx, resp) => {
          // the bank always leaves at least 10 in an account
          ctx.assert(resp.balance >= 10, "Bank balance must be greater than 10!!");
          if (resp.status === "WITHDRAW_SUCCESS") {
            ctx.update({ currentBalance: resp.balance });
          } else {
            // a failed withdrawal leaves the balance unchanged
            ctx.assert(
              ctx.vars.currentBalance === resp.balance,
              `Withdraw failed BUT the account balance changed! client thinks: ${ctx.vars.currentBalance}, bank balance: ${resp.balance}`,
            );
          }
          if (ctx.vars.currentBalance > 10 && ctx.vars.nextReqId < ctx.vars.accountId * 100 + 5) {
            ctx.goto("WithdrawMoney");
          }
        },
      },
    },
    NoMoneyToWithDraw: {
      entry: (ctx) => {
        ctx.assert(
          ctx.vars.currentBalance === 10,
          "Hmm, I still have money that I can withdraw but I have reached NoMoneyToWithDraw state!",
        );
      },
    },
  },
});

// ---- Bank server and database ---------------------------------------------------------

export const Database = machine(E)({
  vars: { server: null as MachineId | null, balance: new Map<number, number>() as ReadonlyMap<number, number> },
  initial: "Init",
  states: {
    Init: {
      on: {
        eUpdateQuery: (ctx, query) => {
          ctx.assert(ctx.vars.balance.has(query.accountId), "Invalid accountId received in the update query!");
          ctx.update({ balance: put(ctx.vars.balance, query.accountId, query.balance) });
        },
        eReadQuery: (ctx, query) => {
          ctx.assert(ctx.vars.balance.has(query.accountId), "Invalid accountId received in the read query!");
          ctx.send(ctx.vars.server!, "eReadQueryResp", {
            accountId: query.accountId,
            balance: ctx.vars.balance.get(query.accountId)!,
          });
        },
      },
    },
  },
});

// Uses a database to store balances. A withdrawal reads the balance, then updates it.
export const BankServer = machine(E)({
  vars: {
    database: null as MachineId | null,
    initialBalance: new Map<number, number>() as ReadonlyMap<number, number>,
    // the request waiting for its balance read (at most one)
    pending: [] as ReadonlyArray<WithDrawReq>,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        const database = ctx.new(Database, { server: ctx.self, balance: ctx.vars.initialBalance });
        ctx.update({ database });
        ctx.goto("WaitForWithdrawRequests");
      },
    },
    WaitForWithdrawRequests: {
      on: {
        eWithDrawReq: (ctx, wReq) => {
          ctx.update({ pending: [wReq] });
          ctx.send(ctx.vars.database!, "eReadQuery", { accountId: wReq.accountId });
          ctx.goto("ReadingBalance");
        },
      },
    },
    // Upstream's blocking `receive`: other requests wait until the balance arrives.
    ReadingBalance: {
      waiting: true,
      defer: ["eWithDrawReq"],
      on: {
        eReadQueryResp: (ctx, resp) => {
          const wReq = ctx.vars.pending[0]!;
          const currentBalance = resp.balance;
          if (currentBalance - wReq.amount >= 10) {
            ctx.send(ctx.vars.database!, "eUpdateQuery", {
              accountId: wReq.accountId,
              balance: currentBalance - wReq.amount,
            });
            ctx.send(wReq.source, "eWithDrawResp", {
              status: "WITHDRAW_SUCCESS",
              accountId: wReq.accountId,
              balance: currentBalance - wReq.amount,
              rId: wReq.rId,
            });
          } else {
            ctx.send(wReq.source, "eWithDrawResp", {
              status: "WITHDRAW_ERROR",
              accountId: wReq.accountId,
              balance: currentBalance,
              rId: wReq.rId,
            });
          }
          ctx.goto("WaitForWithdrawRequests");
        },
      },
    },
  },
});

// Keeps balances itself: the same interface as BankServer without the database.
export const AbstractBankServer = machine(E)({
  vars: { balance: new Map<number, number>() as ReadonlyMap<number, number> },
  initial: "WaitForWithdrawRequests",
  states: {
    WaitForWithdrawRequests: {
      on: {
        eWithDrawReq: (ctx, wReq) => {
          ctx.assert(ctx.vars.balance.has(wReq.accountId), "Invalid accountId received in the withdraw request!");
          const balance = ctx.vars.balance.get(wReq.accountId)!;
          if (balance - wReq.amount >= 10) {
            ctx.update({ balance: put(ctx.vars.balance, wReq.accountId, balance - wReq.amount) });
            ctx.send(wReq.source, "eWithDrawResp", {
              status: "WITHDRAW_SUCCESS",
              accountId: wReq.accountId,
              balance: balance - wReq.amount,
              rId: wReq.rId,
            });
          } else {
            ctx.send(wReq.source, "eWithDrawResp", {
              status: "WITHDRAW_ERROR",
              accountId: wReq.accountId,
              balance,
              rId: wReq.rId,
            });
          }
        },
      },
    },
  },
});

// ---- Specs ----------------------------------------------------------------------------

// Safety: the balance the bank reports is always right, and the bank only rejects a
// withdrawal that would take the balance below 10.
export const BankBalanceIsAlwaysCorrect = spec(E)({
  observes: ["eWithDrawReq", "eWithDrawResp", "eSpec_BankBalanceIsAlwaysCorrect_Init"],
  vars: {
    bankBalance: new Map<number, number>() as ReadonlyMap<number, number>,
    pendingWithDraws: new Map<number, WithDrawReq>() as ReadonlyMap<number, WithDrawReq>,
  },
  initial: "Init",
  states: {
    Init: {
      on: {
        eSpec_BankBalanceIsAlwaysCorrect_Init: (ctx, e) => {
          ctx.update({ bankBalance: e.balances });
          ctx.goto("WaitForWithDrawReqAndResp");
        },
      },
    },
    WaitForWithDrawReqAndResp: {
      on: {
        eWithDrawReq: (ctx, req) => {
          ctx.assert(
            ctx.vars.bankBalance.has(req.accountId),
            `Unknown accountId ${req.accountId} in the withdraw request.`,
          );
          ctx.update({ pendingWithDraws: put(ctx.vars.pendingWithDraws, req.rId, req) });
        },
        eWithDrawResp: (ctx, resp) => {
          ctx.assert(
            ctx.vars.bankBalance.has(resp.accountId),
            `Unknown accountId ${resp.accountId} in the withdraw response!`,
          );
          ctx.assert(ctx.vars.pendingWithDraws.has(resp.rId), `Unknown rId ${resp.rId} in the withdraw response!`);
          ctx.assert(resp.balance >= 10, "Bank balance in all accounts must always be greater than or equal to 10!!");
          const before = ctx.vars.bankBalance.get(resp.accountId)!;
          const amount = ctx.vars.pendingWithDraws.get(resp.rId)!.amount;
          if (resp.status === "WITHDRAW_SUCCESS") {
            ctx.assert(
              resp.balance === before - amount,
              `Bank balance for the account ${resp.accountId} is ${resp.balance} and not the expected value ${before - amount}, Bank is lying!`,
            );
            ctx.update({ bankBalance: put(ctx.vars.bankBalance, resp.accountId, resp.balance) });
          } else {
            // the bank may only reject a withdrawal that would drop the balance below 10
            ctx.assert(
              before - amount < 10,
              `Bank must accept the withdraw request for ${amount}, bank balance is ${before}!`,
            );
            ctx.assert(
              before === resp.balance,
              `Withdraw failed BUT the account balance changed! actual: ${before}, bank said: ${resp.balance}`,
            );
          }
        },
      },
    },
  },
});

// Liveness: every withdrawal request is eventually answered.
export const GuaranteedWithDrawProgress = spec(E)({
  observes: ["eWithDrawReq", "eWithDrawResp"],
  vars: { pendingWDReqs: new Set<number>() as ReadonlySet<number> },
  initial: "NopendingRequests",
  states: {
    NopendingRequests: {
      on: {
        eWithDrawReq: (ctx, req) => {
          ctx.update({ pendingWDReqs: add(ctx.vars.pendingWDReqs, req.rId) });
          ctx.goto("PendingReqs");
        },
      },
    },
    PendingReqs: {
      hot: true,
      on: {
        eWithDrawResp: (ctx, resp) => {
          ctx.assert(ctx.vars.pendingWDReqs.has(resp.rId), `unexpected rId: ${resp.rId} received`);
          ctx.update({ pendingWDReqs: remove(ctx.vars.pendingWDReqs, resp.rId) });
          if (ctx.vars.pendingWDReqs.size === 0) {
            ctx.goto("NopendingRequests");
          }
        },
        eWithDrawReq: (ctx, req) => {
          ctx.update({ pendingWDReqs: add(ctx.vars.pendingWDReqs, req.rId) });
        },
      },
    },
  },
});

// ---- Test drivers ---------------------------------------------------------------------

// Each driver picks the accounts, creates its own server (only the `new` differs between
// drivers, so each test's machines are closed), then starts the clients. The shared steps
// are named handlers.
type DriverVars = { balances: ReadonlyMap<number, number> };
type DriverState = "Init" | "CreateServer" | "Running";
type DriverCtx = MachineCtx<typeof E, DriverVars, DriverState>;

// Upstream's CreateRandomInitialAccounts: at least 10 in each account.
function createAccounts(ctx: DriverCtx, e: Payload<typeof E, "eSetup">) {
  let balances: ReadonlyMap<number, number> = new Map();
  let i = 0;
  while (i < e.numClients) {
    balances = put(balances, i, ctx.choose(100) + 10);
    i = i + 1;
  }
  ctx.update({ balances });
  // initialize the specs before any client sends a request
  ctx.announce("eSpec_BankBalanceIsAlwaysCorrect_Init", { balances });
  ctx.goto("CreateServer");
}

function startClients(ctx: DriverCtx, e: Payload<typeof E, "eStartClients">) {
  for (const accountId of ctx.vars.balances.keys()) {
    ctx.new(Client, { server: e.server, accountId, currentBalance: ctx.vars.balances.get(accountId)! });
  }
  ctx.goto("Running");
}

export const TestWithSingleClient = machine(E)<DriverVars, DriverState>({
  vars: { balances: new Map() },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => ctx.raise("eSetup", { numClients: 1 }),
      on: { eSetup: createAccounts },
    },
    CreateServer: {
      entry: (ctx) => ctx.raise("eStartClients", { server: ctx.new(BankServer, { initialBalance: ctx.vars.balances }) }),
      on: { eStartClients: startClients },
    },
    Running: {},
  },
});

export const TestWithMultipleClients = machine(E)<DriverVars, DriverState>({
  vars: { balances: new Map() },
  initial: "Init",
  states: {
    Init: {
      // between 2 and 4 clients
      entry: (ctx) => ctx.raise("eSetup", { numClients: ctx.choose(3) + 2 }),
      on: { eSetup: createAccounts },
    },
    CreateServer: {
      entry: (ctx) => ctx.raise("eStartClients", { server: ctx.new(BankServer, { initialBalance: ctx.vars.balances }) }),
      on: { eStartClients: startClients },
    },
    Running: {},
  },
});

// Upstream swaps the module (`AbstractBankServer -> BankServer`); here the driver differs.
export const TestWithAbstractServer = machine(E)<DriverVars, DriverState>({
  vars: { balances: new Map() },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => ctx.raise("eSetup", { numClients: 1 }),
      on: { eSetup: createAccounts },
    },
    CreateServer: {
      entry: (ctx) => ctx.raise("eStartClients", { server: ctx.new(AbstractBankServer, { balance: ctx.vars.balances }) }),
      on: { eStartClients: startClients },
    },
    Running: {},
  },
});

export const tcSingleClient = test({
  main: TestWithSingleClient,
  machines: [TestWithSingleClient, Client, BankServer, Database],
  assert: [BankBalanceIsAlwaysCorrect, GuaranteedWithDrawProgress],
});

export const tcMultipleClients = test({
  main: TestWithMultipleClients,
  machines: [TestWithMultipleClients, Client, BankServer, Database],
  assert: [BankBalanceIsAlwaysCorrect, GuaranteedWithDrawProgress],
});

export const tcAbstractServer = test({
  main: TestWithAbstractServer,
  machines: [TestWithAbstractServer, Client, AbstractBankServer],
  assert: [BankBalanceIsAlwaysCorrect, GuaranteedWithDrawProgress],
});
