// Port of the P tutorial "3_EspressoMachine" (https://github.com/p-org/P, Tutorial/3_EspressoMachine).
// Copyright (c) 2015 P Developers, MIT License (see LICENSE-P.txt). Changes from upstream:
// - Each blocking `receive` is a `waiting` state that handles the events it names and
//   defers the others, which is what `receive` does.
// - PerformOperationOnCoffeeMaker is a ctx helper shared by both users.
// - Events whose payload was a bare value carry an object.
// Upstream's results, which `tests/tutorials.rs` checks: tcSaneUserUsingCoffeeMachine and
// tcCrazyUserUsingCoffeeMachine pass.
import { events, machine, spec, test, type MachineCtx, type MachineId } from "tsp";

type CoffeeMakerState = "NotWarmedUp" | "Ready" | "NoBeansError" | "NoWaterError";

export const E = events<{
  // control panel -> coffee maker
  eWarmUpReq: void;
  eGrindBeansReq: void;
  eStartEspressoReq: void;
  eStartSteamerReq: void;
  eStopSteamerReq: void;
  // coffee maker -> control panel (eEspressoCompleted also goes on to the user)
  eGrindBeansCompleted: void;
  eEspressoCompleted: void;
  eWarmUpCompleted: void;
  eNoWaterError: void;
  eNoBeansError: void;
  eWarmerError: void;
  // user <-> control panel
  eEspressoButtonPressed: void;
  eSteamerButtonOff: void;
  eSteamerButtonOn: void;
  eOpenGroundsDoor: void;
  eCloseGroundsDoor: void;
  eResetCoffeeMaker: void;
  eCoffeeMakerError: { status: CoffeeMakerState };
  eCoffeeMakerReady: void;
  eCoffeeMachineUser: { user: MachineId };
  // tell the spec which mode the coffee maker is in
  eInWarmUpState: void;
  eInReadyState: void;
  eInBeansGrindingState: void;
  eInCoffeeBrewingState: void;
  eErrorHappened: void;
  eResetPerformed: void;
}>();

// ---- Coffee maker ---------------------------------------------------------------------

// Does what the control panel asks, unless it is out of beans or water (the checker
// decides when).
export const EspressoCoffeeMaker = machine(E)({
  vars: { controller: null as MachineId | null },
  initial: "WaitForRequests",
  states: {
    WaitForRequests: {
      on: {
        eWarmUpReq: (ctx) => ctx.send(ctx.vars.controller!, "eWarmUpCompleted"),
        eGrindBeansReq: (ctx) => {
          // HasBeans()
          if (!ctx.chooseBool()) {
            ctx.send(ctx.vars.controller!, "eNoBeansError");
          } else {
            ctx.send(ctx.vars.controller!, "eGrindBeansCompleted");
          }
        },
        eStartEspressoReq: (ctx) => {
          // HasWater()
          if (!ctx.chooseBool()) {
            ctx.send(ctx.vars.controller!, "eNoWaterError");
          } else {
            ctx.send(ctx.vars.controller!, "eEspressoCompleted");
          }
        },
        eStartSteamerReq: (ctx) => {
          if (!ctx.chooseBool()) {
            ctx.send(ctx.vars.controller!, "eNoWaterError");
          }
        },
        eStopSteamerReq: () => {
          // steamer stopped
        },
      },
    },
  },
});

// ---- Control panel --------------------------------------------------------------------

// Turns the user's button presses into coffee maker requests, and reports back.
export const CoffeeMakerControlPanel = machine(E)({
  vars: {
    coffeeMaker: null as MachineId | null,
    coffeeMakerState: "NotWarmedUp" as CoffeeMakerState,
    currentUser: null as MachineId | null,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.update({ coffeeMaker: ctx.new(EspressoCoffeeMaker, { controller: ctx.self }) });
      },
      // WaitForUser: upstream's `receive`
      waiting: true,
      on: {
        eCoffeeMachineUser: (ctx, e) => {
          ctx.update({ currentUser: e.user });
          ctx.goto("WarmUpCoffeeMaker");
        },
      },
      defer: [
        "eEspressoButtonPressed",
        "eSteamerButtonOff",
        "eSteamerButtonOn",
        "eOpenGroundsDoor",
        "eCloseGroundsDoor",
        "eResetCoffeeMaker",
      ],
    },
    WarmUpCoffeeMaker: {
      entry: (ctx) => {
        ctx.announce("eInWarmUpState");
        ctx.send(ctx.vars.coffeeMaker!, "eWarmUpReq");
      },
      on: { eWarmUpCompleted: (ctx) => ctx.goto("CoffeeMakerReady") },
      defer: ["eOpenGroundsDoor", "eCloseGroundsDoor"],
      ignore: [
        "eEspressoButtonPressed",
        "eSteamerButtonOff",
        "eSteamerButtonOn",
        "eResetCoffeeMaker",
        "eNoBeansError",
        "eNoWaterError",
        "eGrindBeansCompleted",
      ],
    },
    CoffeeMakerReady: {
      entry: (ctx) => {
        ctx.announce("eInReadyState");
        ctx.update({ coffeeMakerState: "Ready" });
        ctx.send(ctx.vars.currentUser!, "eCoffeeMakerReady");
      },
      on: {
        eOpenGroundsDoor: (ctx) => ctx.goto("CoffeeMakerDoorOpened"),
        eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunGrind"),
        eSteamerButtonOn: (ctx) => ctx.goto("CoffeeMakerRunSteam"),
      },
      ignore: ["eSteamerButtonOff", "eCloseGroundsDoor", "eWarmUpCompleted", "eResetCoffeeMaker", "eNoBeansError", "eNoWaterError"],
    },
    CoffeeMakerRunGrind: {
      entry: (ctx) => {
        ctx.announce("eInBeansGrindingState");
        ctx.send(ctx.vars.coffeeMaker!, "eGrindBeansReq");
      },
      on: {
        eNoBeansError: (ctx) => {
          ctx.update({ coffeeMakerState: "NoBeansError" });
          ctx.goto("EncounteredError");
        },
        eNoWaterError: (ctx) => {
          ctx.update({ coffeeMakerState: "NoWaterError" });
          ctx.goto("EncounteredError");
        },
        eGrindBeansCompleted: (ctx) => ctx.goto("CoffeeMakerRunEspresso"),
      },
      defer: ["eOpenGroundsDoor", "eCloseGroundsDoor", "eEspressoButtonPressed"],
      ignore: ["eSteamerButtonOn", "eSteamerButtonOff", "eWarmUpCompleted", "eResetCoffeeMaker"],
    },
    CoffeeMakerRunEspresso: {
      entry: (ctx) => {
        ctx.announce("eInCoffeeBrewingState");
        ctx.send(ctx.vars.coffeeMaker!, "eStartEspressoReq");
      },
      on: {
        eEspressoCompleted: (ctx) => {
          ctx.send(ctx.vars.currentUser!, "eEspressoCompleted");
          ctx.goto("CoffeeMakerReady");
        },
        eNoWaterError: (ctx) => {
          ctx.update({ coffeeMakerState: "NoWaterError" });
          ctx.goto("EncounteredError");
        },
      },
      defer: ["eOpenGroundsDoor", "eCloseGroundsDoor", "eEspressoButtonPressed"],
      ignore: ["eSteamerButtonOn", "eSteamerButtonOff", "eWarmUpCompleted", "eResetCoffeeMaker"],
    },
    CoffeeMakerRunSteam: {
      entry: (ctx) => ctx.send(ctx.vars.coffeeMaker!, "eStartSteamerReq"),
      on: {
        eSteamerButtonOff: (ctx) => {
          ctx.send(ctx.vars.coffeeMaker!, "eStopSteamerReq");
          ctx.goto("CoffeeMakerReady");
        },
        eNoWaterError: (ctx) => {
          ctx.update({ coffeeMakerState: "NoWaterError" });
          ctx.goto("EncounteredError");
        },
      },
      defer: ["eOpenGroundsDoor", "eCloseGroundsDoor"],
      ignore: ["eEspressoButtonPressed", "eSteamerButtonOn"],
    },
    CoffeeMakerDoorOpened: {
      on: {
        eCloseGroundsDoor: (ctx) => {
          ctx.assert(ctx.vars.coffeeMakerState !== "NotWarmedUp");
          ctx.assert(ctx.vars.coffeeMakerState === "Ready");
          ctx.goto("CoffeeMakerReady");
        },
      },
      ignore: ["eEspressoButtonPressed", "eSteamerButtonOn", "eSteamerButtonOff"],
    },
    EncounteredError: {
      entry: (ctx) => {
        ctx.announce("eErrorHappened");
        ctx.send(ctx.vars.currentUser!, "eCoffeeMakerError", { status: ctx.vars.coffeeMakerState });
      },
      on: {
        eResetCoffeeMaker: (ctx) => {
          ctx.announce("eResetPerformed");
          ctx.goto("WarmUpCoffeeMaker");
        },
      },
      ignore: [
        "eEspressoButtonPressed",
        "eSteamerButtonOn",
        "eSteamerButtonOff",
        "eOpenGroundsDoor",
        "eCloseGroundsDoor",
        "eWarmUpCompleted",
        "eEspressoCompleted",
        "eGrindBeansCompleted",
        "eNoBeansError",
        "eNoWaterError",
      ],
    },
  },
});

// ---- Spec -----------------------------------------------------------------------------

// The coffee maker moves WarmUp -> Ready -> GrindBeans -> MakeCoffee -> Ready. After an
// error it stays in Error until reset, then warms up again.
export const EspressoMachineModesOfOperation = spec(E)({
  observes: ["eInWarmUpState", "eInReadyState", "eInBeansGrindingState", "eInCoffeeBrewingState", "eErrorHappened", "eResetPerformed"],
  initial: "StartUp",
  states: {
    StartUp: { on: { eInWarmUpState: (ctx) => ctx.goto("WarmUp") } },
    WarmUp: {
      on: {
        eErrorHappened: (ctx) => ctx.goto("Error"),
        eInReadyState: (ctx) => ctx.goto("Ready"),
      },
    },
    Ready: {
      ignore: ["eInReadyState"],
      on: {
        eInBeansGrindingState: (ctx) => ctx.goto("BeanGrinding"),
        eErrorHappened: (ctx) => ctx.goto("Error"),
      },
    },
    BeanGrinding: {
      on: {
        eInCoffeeBrewingState: (ctx) => ctx.goto("MakingCoffee"),
        eErrorHappened: (ctx) => ctx.goto("Error"),
      },
    },
    MakingCoffee: {
      on: {
        eInReadyState: (ctx) => ctx.goto("Ready"),
        eErrorHappened: (ctx) => ctx.goto("Error"),
      },
    },
    Error: {
      on: { eResetPerformed: (ctx) => ctx.goto("StartUp") },
      ignore: ["eErrorHappened"],
    },
  },
});

// ---- Users (test harness) -------------------------------------------------------------

type CoffeeMakerOperation = "CM_PressEspressoButton" | "CM_PressSteamerButton" | "CM_PressResetButton" | "CM_ClearGrounds";

function performOperationOnCoffeeMaker(
  ctx: MachineCtx<typeof E, {}, string>,
  coffeeMakerCP: MachineId,
  op: CoffeeMakerOperation,
) {
  if (op === "CM_PressEspressoButton") {
    ctx.send(coffeeMakerCP, "eEspressoButtonPressed");
  } else if (op === "CM_PressSteamerButton") {
    ctx.send(coffeeMakerCP, "eSteamerButtonOn");
    // wait a while, then release the button
    ctx.send(coffeeMakerCP, "eSteamerButtonOff");
  } else if (op === "CM_ClearGrounds") {
    ctx.send(coffeeMakerCP, "eOpenGroundsDoor");
    // empty the grounds and close the door
    ctx.send(coffeeMakerCP, "eCloseGroundsDoor");
  } else {
    ctx.send(coffeeMakerCP, "eResetCoffeeMaker");
  }
}

// Makes two cups, resetting the machine after an error, then clears the grounds.
export const SaneUser = machine(E)({
  vars: { coffeeMakerPanel: null as MachineId | null, cups: 2 },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.send(ctx.vars.coffeeMakerPanel!, "eCoffeeMachineUser", { user: ctx.self });
        ctx.goto("LetsMakeCoffee");
      },
    },
    LetsMakeCoffee: {
      entry: (ctx) => {
        if (ctx.vars.cups > 0) {
          ctx.goto("WaitForCoffeeMakerToBeReady");
        }
        performOperationOnCoffeeMaker(ctx, ctx.vars.coffeeMakerPanel!, "CM_ClearGrounds");
        ctx.halt();
      },
    },
    // upstream's WaitForCoffeeMakerToBeReady: `receive`
    WaitForCoffeeMakerToBeReady: {
      waiting: true,
      on: {
        eCoffeeMakerReady: (ctx) => {
          performOperationOnCoffeeMaker(ctx, ctx.vars.coffeeMakerPanel!, "CM_PressEspressoButton");
          ctx.goto("WaitForEspresso");
        },
        eCoffeeMakerError: (ctx) => ctx.halt(),
      },
      defer: ["eEspressoCompleted"],
    },
    // the `receive` after pressing the espresso button
    WaitForEspresso: {
      waiting: true,
      on: {
        eEspressoCompleted: (ctx) => {
          ctx.update({ cups: ctx.vars.cups - 1 });
          ctx.goto("LetsMakeCoffee");
        },
        eCoffeeMakerError: (ctx) => {
          performOperationOnCoffeeMaker(ctx, ctx.vars.coffeeMakerPanel!, "CM_PressResetButton");
          ctx.goto("LetsMakeCoffee");
        },
      },
      defer: ["eCoffeeMakerReady"],
    },
  },
});

// Presses random buttons.
export const CrazyUser = machine(E)({
  vars: { coffeeMakerPanel: null as MachineId | null, numOperations: 0 },
  initial: "StartPressingButtons",
  states: {
    StartPressingButtons: {
      entry: (ctx) => {
        const panel = ctx.vars.coffeeMakerPanel!;
        ctx.send(panel, "eCoffeeMachineUser", { user: ctx.self });
        while (ctx.vars.numOperations > 0) {
          // PickRandomOperationToPerform (upstream's choose(3) never picks CM_ClearGrounds)
          const i = ctx.choose(3);
          const op: CoffeeMakerOperation =
            i === 0 ? "CM_PressEspressoButton" : i === 1 ? "CM_PressSteamerButton" : "CM_PressResetButton";
          performOperationOnCoffeeMaker(ctx, panel, op);
          ctx.update({ numOperations: ctx.vars.numOperations - 1 });
        }
      },
      ignore: ["eCoffeeMakerError", "eEspressoCompleted", "eCoffeeMakerReady"],
    },
  },
});

// ---- Test drivers ---------------------------------------------------------------------

export const TestWithSaneUser = machine(E)({
  initial: "Init",
  states: {
    Init: { entry: (ctx) => {
      ctx.new(SaneUser, { coffeeMakerPanel: ctx.new(CoffeeMakerControlPanel) });
    } },
  },
});

export const TestWithCrazyUser = machine(E)({
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.new(CrazyUser, { coffeeMakerPanel: ctx.new(CoffeeMakerControlPanel), numOperations: 5 });
      },
    },
  },
});

export const tcSaneUserUsingCoffeeMachine = test({
  main: TestWithSaneUser,
  machines: [TestWithSaneUser, CoffeeMakerControlPanel, EspressoCoffeeMaker, SaneUser, CrazyUser],
  assert: [EspressoMachineModesOfOperation],
});

export const tcCrazyUserUsingCoffeeMachine = test({
  main: TestWithCrazyUser,
  machines: [TestWithCrazyUser, CoffeeMakerControlPanel, EspressoCoffeeMaker, SaneUser, CrazyUser],
  assert: [EspressoMachineModesOfOperation],
});
