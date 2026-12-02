// Self-checking model: each ctx.assert states what the TS means. If the generated P
// behaves differently, the checker reports a bug and the test fails.
import { events, machine, test, put, add, remove, append, getOr } from "tsp";

type Level = "Low" | "Mid" | "High";
type Point = { x: number; y: number };

const LIMIT = 3;
const GREETING = "hi";

function clamp(n: number, lo: number, hi: number): number {
  if (n < lo) {
    return lo;
  }
  if (n > hi) {
    return hi;
  }
  return n;
}

function levelOf(n: number): Level {
  switch (n) {
    case 0:
      return "Low";
    case 1:
    case 2:
      return "Mid";
    default:
      return "High";
  }
}

function sum(xs: ReadonlyArray<number>): number {
  let total = 0;
  for (const x of xs) {
    total += x;
  }
  return total;
}

export const E = events<{ Go: void }>();

export const Values = machine(E)({
  vars: {
    n: 7,
    level: "Low" as Level,
    p: { x: 1, y: 2 } as Point,
    xs: [] as ReadonlyArray<number>,
    seen: new Set<number>() as ReadonlySet<number>,
    m: new Map<number, boolean>() as ReadonlyMap<number, boolean>,
    a: 1,
    b: 2,
    // Same name as a member of Level: the var must not shadow the enum member in P.
    High: 5,
  },
  initial: "Run",
  states: {
    Run: {
      entry: (ctx) => {
        // Integer arithmetic: `number` is P int; division truncates toward zero.
        ctx.assert(ctx.vars.n / 2 === 3, "7 / 2 is 3");
        ctx.assert(-ctx.vars.n / 2 === -3, "-7 / 2 truncates to -3");
        ctx.assert(Math.trunc(-ctx.vars.n / 2) === -3, "Math.trunc of an int division is the division");
        ctx.assert(ctx.vars.n % 4 === 3, "7 % 4 is 3");
        ctx.assert(clamp(10, 0, LIMIT) === 3 && clamp(-1, 0, LIMIT) === 0 && clamp(2, 0, LIMIT) === 2, "clamp");

        // Enums from string unions, with the literal on either side.
        ctx.assert(levelOf(0) === "Low" && "Mid" === levelOf(2) && levelOf(9) === "High", "switch with grouped cases");
        ctx.update({ level: ctx.vars.n > 5 ? "High" : "Low" });
        ctx.assert(ctx.vars.level === "High", "ternary into an enum var");
        ctx.assert(ctx.vars.High === 5 && ctx.vars.level !== "Low", "a var named like an enum member");
        ctx.assert(`${ctx.vars.level}/${GREETING}` === "High/hi", "enums print as names in templates");

        // Tuples and spread.
        const moved: Point = { ...ctx.vars.p, x: 10 };
        ctx.assert(moved.x === 10 && moved.y === 2, "spread overrides one field");
        ctx.assert(ctx.vars.p.x === 1, "spread copies: the original is unchanged");

        // Collections are values: helpers return new collections.
        const xs2 = append(append(ctx.vars.xs, 4), 5);
        ctx.assert(xs2.length === 2 && ctx.vars.xs.length === 0, "append copies");
        ctx.assert(sum(xs2) === 9 && xs2[1] === 5 && xs2.includes(4), "seq read");
        const xs3 = [...xs2, 6, 7];
        ctx.assert(xs3.length === 4 && xs3[3] === 7, "array spread literal");
        ctx.assert(remove(xs3, 0)[0] === 5, "remove by index");
        ctx.update({ seen: add(add(ctx.vars.seen, 1), 1) });
        ctx.assert(ctx.vars.seen.size === 1 && ctx.vars.seen.has(1) && !ctx.vars.seen.has(2), "set");
        ctx.update({ m: put(ctx.vars.m, 5, true) });
        ctx.assert(ctx.vars.m.get(5)! && getOr(ctx.vars.m, 6, false) === false, "map get");
        ctx.assert(remove(ctx.vars.m, 5).size === 0 && ctx.vars.m.size === 1, "map remove copies");
        let keysum = 0;
        for (const k of ctx.vars.m.keys()) {
          keysum += k;
        }
        ctx.assert(keysum === 5, "iterate map keys");

        // Short-circuit: the right side (which reads a missing key) must not run.
        ctx.assert(!(ctx.vars.m.has(99) && ctx.vars.m.get(99)!), "&& short-circuits");
        ctx.assert(ctx.vars.m.has(5) || getOr(ctx.vars.m, 99, false), "|| short-circuits");

        // A multi-field update reads every value before assigning any.
        ctx.update({ a: ctx.vars.b, b: ctx.vars.a });
        ctx.assert(ctx.vars.a === 2 && ctx.vars.b === 1, "update swaps");

        // Loops, block scoping, shadowing and early exits.
        let i = 0;
        let found = -1;
        while (i < 10) {
          const i2 = i * i;
          if (i2 > 20) {
            found = i;
            break;
          }
          i++;
        }
        ctx.assert(found === 5, "while with break");
        const shadow = 1;
        {
          const shadow = 2;
          ctx.assert(shadow === 2, "inner shadow");
        }
        ctx.assert(shadow === 1, "outer binding intact");
        ctx.goto("Done");
      },
    },
    Done: {},
  },
});

export const tcValues = test({ main: Values, machines: [Values] });
