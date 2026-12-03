// A checkout that pays through a payment service over a lossy network, retrying on a
// timeout. The service remembers each idempotency key, so a retry gets the first answer
// instead of a second charge. Two specs check it:
// - NoDoubleCharge (safety): a key is charged at most once.
// - EventuallySettled (liveness): every checkout eventually gets an answer.
// docs/MODELING.md walks through it, including the bug the checker finds when the
// service stops remembering keys.
import { events, machine, spec, test, put, add, getOr, type MachineId } from "tsp";

export const E = events<{
  Pay: { client: MachineId; key: number; amount: number };
  PayResult: { key: number; approved: boolean };
  StartTimer: { client: MachineId; key: number };
  Timeout: { key: number };
  // Announced for the specs.
  Charged: { key: number; amount: number };
  Requested: { key: number };
  Settled: { key: number };
}>();

export const PaymentService = machine(E)({
  vars: {
    // Idempotency key → the answer already given.
    answers: new Map<number, boolean>() as ReadonlyMap<number, boolean>,
    drops: 0,
  },
  initial: "Serving",
  states: {
    Serving: {
      on: {
        Pay: (ctx, e) => {
          let approved = getOr(ctx.vars.answers, e.key, false);
          if (!ctx.vars.answers.has(e.key)) {
            // A new payment: the card network approves or declines it.
            approved = ctx.chooseBool();
            if (approved) {
              ctx.announce("Charged", { key: e.key, amount: e.amount });
            }
            ctx.update({ answers: put(ctx.vars.answers, e.key, approved) });
          }
          // A lossy network: up to two answers are lost on the way back.
          if (ctx.vars.drops < 2 && ctx.chooseBool()) {
            ctx.update({ drops: ctx.vars.drops + 1 });
          } else {
            ctx.send(e.client, "PayResult", { key: e.key, approved });
          }
        },
      },
    },
  },
});

export const Timer = machine(E)({
  initial: "Idle",
  states: {
    Idle: {
      on: { StartTimer: (ctx, e) => ctx.send(e.client, "Timeout", { key: e.key }) },
    },
  },
});

export const Checkout = machine(E)({
  vars: {
    key: 0,
    amount: 0,
    service: null as MachineId | null,
    timer: null as MachineId | null,
  },
  initial: "Paying",
  states: {
    Paying: {
      entry: (ctx) => {
        ctx.announce("Requested", { key: ctx.vars.key });
        ctx.send(ctx.vars.service!, "Pay", { client: ctx.self, key: ctx.vars.key, amount: ctx.vars.amount });
        ctx.send(ctx.vars.timer!, "StartTimer", { client: ctx.self, key: ctx.vars.key });
      },
      on: {
        PayResult: (ctx) => {
          ctx.announce("Settled", { key: ctx.vars.key });
          ctx.goto("Done");
        },
        Timeout: (ctx) => {
          // Retry with the same idempotency key.
          ctx.send(ctx.vars.service!, "Pay", { client: ctx.self, key: ctx.vars.key, amount: ctx.vars.amount });
          ctx.send(ctx.vars.timer!, "StartTimer", { client: ctx.self, key: ctx.vars.key });
        },
      },
    },
    Done: { ignore: ["PayResult", "Timeout"] },
  },
});

export const Driver = machine(E)({
  initial: "Start",
  states: {
    Start: {
      entry: (ctx) => {
        const service = ctx.new(PaymentService);
        ctx.new(Checkout, { key: 1, amount: 25, service, timer: ctx.new(Timer) });
        ctx.new(Checkout, { key: 2, amount: 40, service, timer: ctx.new(Timer) });
      },
    },
  },
});

export const NoDoubleCharge = spec(E)({
  observes: ["Charged"],
  vars: { charged: new Set<number>() as ReadonlySet<number> },
  initial: "Watching",
  states: {
    Watching: {
      on: {
        Charged: (ctx, e) => {
          ctx.assert(!ctx.vars.charged.has(e.key), `payment ${e.key} was charged twice`);
          ctx.update({ charged: add(ctx.vars.charged, e.key) });
        },
      },
    },
  },
});

export const EventuallySettled = spec(E)({
  observes: ["Requested", "Settled"],
  vars: { open: 0 },
  initial: "Idle",
  states: {
    Idle: {
      on: {
        Requested: (ctx) => {
          ctx.update({ open: ctx.vars.open + 1 });
          ctx.goto("Waiting");
        },
      },
    },
    Waiting: {
      hot: true,
      on: {
        Requested: (ctx) => ctx.update({ open: ctx.vars.open + 1 }),
        Settled: (ctx) => {
          ctx.update({ open: ctx.vars.open - 1 });
          if (ctx.vars.open === 0) {
            ctx.goto("Idle");
          }
        },
      },
    },
  },
});

export const tcPayments = test({
  main: Driver,
  machines: [Driver, PaymentService, Timer, Checkout],
  assert: [NoDoubleCharge, EventuallySettled],
});
