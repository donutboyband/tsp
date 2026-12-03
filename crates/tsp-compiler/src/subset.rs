//! The TS subset's rejection messages (see docs/MODELING.md). Each says what was found,
//! why it can't be modeled, and what to write instead. The lowering is a whitelist:
//! anything it does not know how to lower is rejected, and the constructs below get these
//! specific messages.

use crate::diag::{Diagnostic, TsSpan};

pub fn async_fn(span: TsSpan) -> Diagnostic {
    Diagnostic::error("tsp/no-async", span, "async functions can't be modeled: P handlers run to completion")
        .help("model the wait as a state that handles the reply event, e.g. `AwaitingReply: { on: { Reply: ... } }`")
}

pub fn await_expr(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-async",
        span,
        "`await` can't be modeled: P handlers run to completion",
    )
    .help("send a request event, then handle the reply event in a later state")
}

pub fn promise(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-async",
        span,
        "Promises can't be modeled: P machines communicate only by events",
    )
    .help("send a request event and handle the reply event in a later state")
}

pub fn class(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-class",
        span,
        "classes aren't part of the model subset",
    )
    .help("use `machine(E)({ ... })` for stateful components and plain object types for data")
}

pub fn this(span: TsSpan) -> Diagnostic {
    Diagnostic::error("tsp/no-this", span, "`this` isn't available in a model")
        .help("use `ctx.self` for this machine's id and `ctx.vars` for its variables")
}

pub fn random(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-random",
        span,
        "Math.random() can't be modeled: the checker must control every choice",
    )
    .help("use ctx.chooseBool() or ctx.choose(n) instead of Math.random()")
}

pub fn date(span: TsSpan) -> Diagnostic {
    Diagnostic::error("tsp/no-time", span, "wall-clock time can't be modeled: the checker explores every ordering")
        .help("model time as a Timer machine that sends a Timeout event, and let the checker pick when it arrives")
}

pub fn timer(span: TsSpan, name: &str) -> Diagnostic {
    Diagnostic::error("tsp/no-timers", span, format!("`{name}` can't be modeled: there is no real time in a model"))
        .help("model the timer as a machine that sends a Timeout event; the checker explores every arrival order")
}

pub fn io(span: TsSpan, name: &str) -> Diagnostic {
    Diagnostic::error("tsp/no-io", span, format!("`{name}` does I/O, which can't be modeled"))
        .help("model the external system as a machine that receives request events and sends response events")
}

pub fn any(span: TsSpan) -> Diagnostic {
    Diagnostic::error("tsp/no-any", span, "`any` can't be lowered: every value in a model needs a concrete type")
        .help("write the type out: number, boolean, string, a string-literal union, an object type, or a collection")
}

pub fn exceptions(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-exceptions",
        span,
        "exceptions can't be modeled: P has no throw or catch",
    )
    .help("use ctx.assert(cond, message) to report a bug, or model the failure as an event")
}

pub fn generator(span: TsSpan) -> Diagnostic {
    Diagnostic::error("tsp/no-generators", span, "generators can't be modeled")
        .help("model each step as a state, and move between them with ctx.goto")
}

pub fn accessor(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-accessors",
        span,
        "getters and setters can't be modeled: reading a value must not run code",
    )
    .help("use a plain property, or a helper function declared at module level")
}

pub fn mutation(span: TsSpan, what: &str, instead: &str) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-mutation",
        span,
        format!("{what} mutates a value in place: P copies values while TS shares references, so model data is immutable"),
    )
    .help(instead.to_string())
}

pub fn closure(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-closure",
        span,
        "functions aren't values in a model: P has no closures",
    )
    .help("declare a helper `function` at module level and call it by name")
}

pub fn outer_let(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-outer-state",
        span,
        "module-level `let` is mutable state shared outside the model",
    )
    .help("keep state in a machine's `vars`, or make it a `const`")
}

pub fn import(span: TsSpan, source: &str) -> Diagnostic {
    Diagnostic::error(
        "tsp/import",
        span,
        format!("imports from \"{source}\" aren't allowed in a model file"),
    )
    .help("import only from \"tsp\"; declare pure helpers as functions in this file")
}

pub fn dynamic_key(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/dynamic-key",
        span,
        "dynamic property access on an object can't be lowered: P tuple fields are static",
    )
    .help("use `obj.field`, or a ReadonlyMap if the keys are data")
}

pub fn optional_chain(span: TsSpan) -> Diagnostic {
    Diagnostic::error(
        "tsp/no-optional-chain",
        span,
        "optional chaining isn't supported",
    )
    .help("compare with null explicitly, e.g. `if (x !== null) { ... }`")
}
