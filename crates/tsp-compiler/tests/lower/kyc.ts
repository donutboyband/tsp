// An identity check with a flaky vendor and a timeout.
// A late VerifyResult can arrive after the timeout has rejected the application.
import { events, machine, spec, test, put, getOr, type MachineId } from "tsp";

type Status = "Pending" | "Approved" | "Rejected";

export const E = events<{
  VerifyReq: { appId: number; replyTo: MachineId };
  VerifyResult: { appId: number; passed: boolean };
  StartTimer: { replyTo: MachineId; appId: number };
  Timeout: { appId: number };
  AppApproved: { appId: number };
}>();

export const Application = machine(E)({
  vars: {
    appId: 1,
    vendor: null as MachineId | null,
    timer: null as MachineId | null,
    status: "Pending" as Status,
  },
  initial: "Submitted",
  states: {
    Submitted: {
      entry: (ctx) => {
        ctx.send(ctx.vars.vendor!, "VerifyReq", { appId: ctx.vars.appId, replyTo: ctx.self });
        ctx.send(ctx.vars.timer!, "StartTimer", { replyTo: ctx.self, appId: ctx.vars.appId });
        ctx.goto("AwaitingKyc");
      },
    },
    AwaitingKyc: {
      on: {
        VerifyResult: (ctx, e) => ctx.goto(e.passed ? "Approved" : "Rejected"),
        Timeout: (ctx) => ctx.goto("Rejected"),
      },
    },
    Approved: {
      entry: (ctx) => {
        ctx.update({ status: "Approved" });
        ctx.announce("AppApproved", { appId: ctx.vars.appId });
      },
      ignore: ["Timeout"],
    },
    Rejected: {
      entry: (ctx) => ctx.update({ status: "Rejected" }),
      ignore: ["VerifyResult", "Timeout"], // removing VerifyResult must make the checker report an unhandled event
    },
  },
});

export const FlakyVendor = machine(E)({
  initial: "Ready",
  states: {
    Ready: {
      on: {
        VerifyReq: (ctx, e) => {
          if (ctx.chooseBool()) {
            ctx.send(e.replyTo, "VerifyResult", { appId: e.appId, passed: ctx.chooseBool() });
          } // else: response dropped
        },
      },
    },
  },
});

export const Timer = machine(E)({
  initial: "Idle",
  states: {
    Idle: {
      on: {
        StartTimer: (ctx, e) => ctx.send(e.replyTo, "Timeout", { appId: e.appId }),
      },
    },
  },
});

export const Driver = machine(E)({
  initial: "Start",
  states: {
    Start: {
      entry: (ctx) => {
        const vendor = ctx.new(FlakyVendor);
        const timer = ctx.new(Timer);
        ctx.new(Application, { vendor, timer });
      },
    },
  },
});

export const NeverApproveWithoutPass = spec(E)({
  observes: ["VerifyResult", "AppApproved"],
  vars: { passed: new Map<number, boolean>() as ReadonlyMap<number, boolean> },
  initial: "Watching",
  states: {
    Watching: {
      on: {
        VerifyResult: (ctx, e) => ctx.update({ passed: put(ctx.vars.passed, e.appId, e.passed) }),
        AppApproved: (ctx, e) =>
          ctx.assert(getOr(ctx.vars.passed, e.appId, false), `app ${e.appId} approved without a passing check`),
      },
    },
  },
});

export const tcMain = test({
  main: Driver,
  machines: [Driver, Application, FlakyVendor, Timer],
  assert: [NeverApproveWithoutPass],
});
