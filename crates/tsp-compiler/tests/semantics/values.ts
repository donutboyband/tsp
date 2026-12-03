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
    nn: 0,
    mm: new Map<number, ReadonlyMap<number, number>>() as ReadonlyMap<number, ReadonlyMap<number, number>>,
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
        ctx.assert(`{x}` === "{x}" && `a{${1}}` === "a{1}", "braces in templates are text");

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
        // The loop sees the keys as they were when it started, even if the body adds some.
        let visits = 0;
        for (const k of ctx.vars.m.keys()) {
          ctx.update({ m: put(ctx.vars.m, k + 10, false) });
          visits += 1;
        }
        ctx.assert(visits === 1 && ctx.vars.m.size === 2, "map keys are a snapshot");
        ctx.update({ m: remove(ctx.vars.m, 15) });

        // Short-circuit: the right side (which reads a missing key) must not run.
        ctx.assert(!(ctx.vars.m.has(99) && ctx.vars.m.get(99)!), "&& short-circuits");
        ctx.assert(ctx.vars.m.has(5) || getOr(ctx.vars.m, 99, false), "|| short-circuits");

        // A multi-field update reads every value before assigning any.
        ctx.update({ a: ctx.vars.b, b: ctx.vars.a });
        ctx.assert(ctx.vars.a === 2 && ctx.vars.b === 1, "update swaps");

        // `x = append(x, ...)` and friends update a local in place; copies stay unchanged.
        let ys = ctx.vars.xs;
        const zs = ys;
        ys = append(ys, ys.length);
        ys = append(ys, ys.length);
        ctx.assert(ys.length === 2 && ys[1] === 1 && zs.length === 0, "local append leaves copies alone");
        let ms = ctx.vars.m;
        ms = put(ms, 7, ms.has(7));
        ms = remove(ms, 5);
        ctx.assert(ms.size === 1 && !ms.get(7)! && ctx.vars.m.has(5), "local put and remove");
        // In a multi-field update, a field another value reads keeps its old value for that read.
        ctx.update({ xs: append(ctx.vars.xs, 1), n: ctx.vars.xs.length });
        ctx.assert(ctx.vars.xs.length === 1 && ctx.vars.n === 0, "n reads xs from before the update");
        ctx.update({ n: ctx.vars.nn + 1, nn: 5 });
        ctx.assert(ctx.vars.n === 1 && ctx.vars.nn === 5, "nn is read by n, though n is a prefix of it");
        ctx.update({ seen: add(ctx.vars.seen, 2), a: 10, b: ctx.vars.a });
        ctx.assert(ctx.vars.seen.size === 2 && ctx.vars.a === 10 && ctx.vars.b === 2, "in place, direct and staged fields together");

        // Nested updates of a map of maps are in place; an alias keeps the old value.
        const none: ReadonlyMap<number, number> = new Map();
        ctx.update({ mm: put(ctx.vars.mm, 1, put(getOr(ctx.vars.mm, 1, none), 10, 100)) });
        const mm0 = ctx.vars.mm;
        ctx.update({ mm: put(ctx.vars.mm, 1, put(getOr(ctx.vars.mm, 1, none), 11, 110)) });
        ctx.update({ mm: put(ctx.vars.mm, 2, remove(getOr(ctx.vars.mm, 2, none), 3)) });
        ctx.assert(ctx.vars.mm.size === 2 && ctx.vars.mm.get(1)!.size === 2 && ctx.vars.mm.get(2)!.size === 0, "nested put and remove");
        ctx.assert(mm0.get(1)!.size === 1 && !mm0.has(2), "alias keeps the map from before");
        // A value that reads the map sees it before the inner map is inserted.
        ctx.update({ mm: put(ctx.vars.mm, 3, put(getOr(ctx.vars.mm, 3, none), 0, ctx.vars.mm.size)) });
        ctx.assert(ctx.vars.mm.get(3)!.get(0)! === 2, "value reads the outer map from before");
        let local = ctx.vars.mm;
        local = put(local, 1, put(getOr(local, 1, none), 10, -1));
        local = put(local, 4, put(getOr(local, 4, none), 0, local.size));
        ctx.assert(local.get(1)!.get(10)! === -1 && local.get(4)!.get(0)! === 3, "nested update of a local");
        ctx.assert(ctx.vars.mm.get(1)!.get(10)! === 100, "the var is untouched by the local's update");
        let sets: ReadonlyMap<number, ReadonlySet<number>> = new Map();
        sets = put(sets, clamp(9, 0, 5), add(getOr(sets, clamp(9, 0, 5), new Set()), 1));
        sets = put(sets, 5, add(getOr(sets, 5, new Set()), 2));
        ctx.assert(sets.size === 1 && sets.get(5)!.size === 2, "a key with a call takes the copying path, same result");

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
