//! The native engine on the semantics and liveness models, the tutorials with injected
//! faults, its search strategies and its limits. `tests/tutorials.rs` checks every
//! tutorial result with the default `auto` strategy.

use tsp_compiler::check::{check, CheckOptions, CheckReport, Status, Strategy};
use tsp_compiler::lower::lower;

fn source(path: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn tutorial(name: &str) -> String {
    source(&format!("../../examples/tutorials/{name}"))
}

fn inject(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "injection point `{from}`");
    src.replace(from, to)
}

fn run(src: &str, test: Option<&str>, seed: u32, workers: usize) -> CheckReport {
    run_with(src, test, seed, workers, Strategy::Random, 2000)
}

fn run_with(
    src: &str,
    test: Option<&str>,
    seed: u32,
    workers: usize,
    strategy: Strategy,
    schedules: usize,
) -> CheckReport {
    let out = lower("model.ts", src);
    let l = out
        .lowered
        .unwrap_or_else(|| panic!("lowering failed: {:?}", out.diagnostics));
    check(
        &l,
        &CheckOptions {
            test: test.map(String::from),
            schedules,
            seed,
            workers,
            strategy,
            ..Default::default()
        },
    )
}

/// What a result says, without schedule counts or traces.
fn outcome(r: &CheckReport) -> String {
    match &r.status {
        Status::Pass => "pass".into(),
        Status::Bug(b) => format!(
            "{} in {} {}",
            b.kind,
            b.machine.as_deref().unwrap_or("?"),
            b.state.as_deref().unwrap_or("?")
        ),
        Status::Error => format!("error {:?}", r.diagnostics),
    }
}

/// The outcome is `expected`.
fn outcome_is(src: &str, test: Option<&str>, expected: &str) {
    let native = outcome(&run(src, test, 1, 1));
    assert!(native.starts_with(expected), "{test:?}: {native}");
}

#[test]
fn semantics_and_liveness_models_pass() {
    for f in ["control", "helpers", "named", "values"] {
        outcome_is(&source(&format!("tests/semantics/{f}.ts")), None, "pass");
    }
    let retry = source("tests/liveness/retry.ts");
    outcome_is(&retry, None, "pass");
    let no_retry = inject(
        &retry,
        r#"ctx.send(ctx.vars.server!, "Request", { client: ctx.self }); // retry"#,
        "// no retry",
    );
    outcome_is(&no_retry, None, "liveness");
}

#[test]
fn tutorials_pass() {
    let cs = tutorial("clientServer.ts");
    for tc in ["tcSingleClient", "tcMultipleClients", "tcAbstractServer"] {
        outcome_is(&cs, Some(tc), "pass");
    }
    outcome_is(
        &tutorial("twoPhaseCommit.ts"),
        Some("tcSingleClientNoFailure"),
        "pass",
    );
    let esp = tutorial("espressoMachine.ts");
    for tc in [
        "tcSaneUserUsingCoffeeMachine",
        "tcCrazyUserUsingCoffeeMachine",
    ] {
        outcome_is(&esp, Some(tc), "pass");
    }
    outcome_is(
        &tutorial("raft.ts"),
        Some("oneClientThreeServersReliable"),
        "pass",
    );
}

#[test]
fn tutorial_faults_fail_the_same_way() {
    let cs = inject(
        &tutorial("clientServer.ts"),
        "if (balance - wReq.amount >= 10)",
        "if (balance - wReq.amount > 10)",
    );
    outcome_is(
        &cs,
        Some("tcAbstractServer"),
        "assertion in BankBalanceIsAlwaysCorrect",
    );
    outcome_is(
        &tutorial("twoPhaseCommit.ts"),
        Some("tcMultipleClientsNoFailure"),
        "assertion",
    );
    let esp = inject(
        &tutorial("espressoMachine.ts"),
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunGrind"),"#,
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunEspresso"),"#,
    );
    outcome_is(
        &esp,
        Some("tcSaneUserUsingCoffeeMachine"),
        "unhandled-event in EspressoMachineModesOfOperation Ready",
    );
}

/// A seed fixes the result: the same bug, schedule and trace with any number of workers.
#[test]
fn seeded_runs_replay() {
    let src = tutorial("twoPhaseCommit.ts");
    let tc = Some("tcMultipleClientsNoFailure");
    let a = run(&src, tc, 3, 1);
    let b = run(&src, tc, 3, 4);
    let (Status::Bug(x), Status::Bug(y)) = (&a.status, &b.status) else {
        panic!("expected bugs: {a:?} {b:?}")
    };
    assert_eq!(a.schedules, b.schedules);
    assert_eq!(x.message, y.message);
    assert_eq!(x.trace.len(), y.trace.len());
    assert!(x.trace.last().is_some_and(|s| s.kind == "bug"));
}

/// PCT finds the Raft bug random schedules miss, and replays it the same with any number
/// of workers.
#[test]
fn pct_finds_the_raft_bug() {
    let src = tutorial("raft.ts");
    let tc = Some("oneClientThreeServersUnreliable");
    let a = run_with(&src, tc, 1, 1, Strategy::Pct, 20_000);
    let Status::Bug(b) = &a.status else {
        panic!("expected the Raft bug, got {a:?}")
    };
    assert_eq!(b.kind, "assertion");
    assert_eq!(b.machine.as_deref(), Some("SafetyLeaderCompleteness"));
    assert!(b
        .message
        .contains("was committed before but not in the new leader's log"));
    let c = run_with(&src, tc, 1, 4, Strategy::Pct, 20_000);
    let Status::Bug(d) = &c.status else {
        panic!("expected the Raft bug with 4 workers, got {c:?}")
    };
    assert_eq!((a.schedules, &b.message), (c.schedules, &d.message));
    // `auto` mixes random and PCT schedules, and finds it too.
    let e = run_with(&src, tc, 1, 1, Strategy::Auto, 20_000);
    assert!(matches!(e.status, Status::Bug(_)), "{e:?}");
}

/// POS finds a bug, and the same schedule with any number of workers. (It doesn't find the
/// five-server Raft bug in 20,000 schedules.)
#[test]
fn pos_finds_a_bug_with_any_workers() {
    let src = tutorial("twoPhaseCommit.ts");
    let tc = Some("tcMultipleClientsNoFailure");
    let a = run_with(&src, tc, 1, 1, Strategy::Pos, 5_000);
    let Status::Bug(b) = &a.status else {
        panic!("expected the two-phase commit bug, got {a:?}")
    };
    assert!(
        b.message
            .contains("Record read is not same as what was written"),
        "{}",
        b.message
    );
    let c = run_with(&src, tc, 1, 4, Strategy::Pos, 5_000);
    let Status::Bug(d) = &c.status else {
        panic!("expected the two-phase commit bug with 4 workers, got {c:?}")
    };
    assert_eq!((a.schedules, &b.message), (c.schedules, &d.message));
}

/// A handler that loops or recurses forever stops with an error instead of hanging the
/// checker or using up memory.
#[test]
fn endless_loops_and_recursion_stop() {
    let src = |body: &str| {
        format!(
            r#"import {{ events, machine, test }} from "tsp";
export const E = events<{{ Go: void }}>();
function up(n: number): number {{
  return up(n + 1);
}}
export const M = machine(E)({{
  vars: {{ flag: false }},
  initial: "Init",
  states: {{
    Init: {{
      entry: (ctx) => {{
        {body}
      }},
    }},
  }},
}});
export const tcLoop = test({{ main: M, machines: [M] }});
"#
        )
    };
    let looping = src("let i = 0; while (i >= 0) { ctx.update({ flag: i > 5 }); i = i + 1; }");
    let r = run(&looping, None, 1, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected the loop to stop, got {r:?}")
    };
    assert!(
        b.message.contains("exceeded the work bound of 1000000"),
        "{}",
        b.message
    );
    let recursing = src(r#"ctx.assert(up(0) > 0, "never");"#);
    let r = run(&recursing, None, 1, 4);
    let Status::Bug(b) = &r.status else {
        panic!("expected the recursion to stop, got {r:?}")
    };
    assert!(
        b.message.contains("calls nested 1000 deep"),
        "{}",
        b.message
    );
}

/// An announce isn't a scheduling point: the specs see it before anything the machine
/// sends after it can come back.
#[test]
fn announces_go_with_the_action_before_them() {
    let src = source("tests/native/announce.ts");
    assert_eq!(outcome(&run(&src, None, 1, 1)), "pass");
}

/// A run that ends with a machine in a `waiting` state is a deadlock, as P reports a
/// machine blocked in `receive`; a machine idle in another state is not.
#[test]
fn a_run_that_ends_in_a_waiting_state_is_a_deadlock() {
    let src = source("tests/native/waiting.ts");
    let r = run(&src, None, 1, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a deadlock, got {r:?}")
    };
    assert_eq!(b.kind, "deadlock");
    assert_eq!(b.machine.as_deref(), Some("Client"));
    assert_eq!(b.state.as_deref(), Some("AwaitingReply"));
    assert!(b.message.contains("Client(1) is waiting"), "{}", b.message);
    // The server always answers: no deadlock.
    let answers = inject(&src, "if (ctx.chooseBool()) {", "if (true) {");
    assert_eq!(outcome(&run(&answers, None, 1, 1)), "pass");
    // Not marked `waiting`: the client may idle in AwaitingReply, as in P.
    let idle = inject(&src, "      waiting: true,\n", "");
    assert_eq!(outcome(&run(&idle, None, 1, 1)), "pass");
}

/// A handler waiting in `ctx.receive` when nothing can run is a deadlock, reported in the
/// state the handler belongs to, with the event it waits for and a `receive` trace step.
#[test]
fn a_run_that_ends_in_a_receive_is_a_deadlock() {
    let src = source("tests/native/receive.ts");
    let r = run(&src, None, 1, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a deadlock, got {r:?}")
    };
    assert_eq!(b.kind, "deadlock");
    assert_eq!(b.machine.as_deref(), Some("Client"));
    assert_eq!(b.state.as_deref(), Some("Asking"));
    assert!(
        b.message.contains("Client(1) is waiting to receive Reply"),
        "{}",
        b.message
    );
    // The server always answers: the handler resumes and the run passes.
    let answers = inject(&src, "if (ctx.chooseBool()) {", "if (true) {");
    assert_eq!(outcome(&run(&answers, None, 1, 1)), "pass");
    // The payload reaches the code after the receive, and the trace shows it arrive.
    let wrong = inject(&answers, "{ ok: true }", "{ ok: false }");
    let r = run(&wrong, None, 1, 1);
    assert_eq!(outcome(&r), "assertion in Client Asking");
    let Status::Bug(b) = &r.status else {
        unreachable!()
    };
    assert!(
        b.trace
            .iter()
            .any(|s| s.kind == "receive" && s.event.as_deref() == Some("Reply")),
        "{:?}",
        b.trace
    );
}

/// A goto cycle never reaches a scheduling point: the work bound stops it.
#[test]
fn goto_cycles_stop() {
    let src = r#"import { events, machine, test } from "tsp";
export const E = events<{ Go: void }>();
export const M = machine(E)({
  initial: "A",
  states: {
    A: { entry: (ctx) => ctx.goto("B") },
    B: { entry: (ctx) => ctx.goto("A") },
  },
});
export const tcPing = test({ main: M, machines: [M] });
"#;
    let r = run(src, None, 1, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected the cycle to stop, got {r:?}")
    };
    assert!(
        b.message.contains("exceeded the work bound"),
        "{}",
        b.message
    );
}

/// Floats compare by IEEE rules, as in P: `-0.0` equals `0.0`.
#[test]
fn floats_compare_as_in_p() {
    let src = source("tests/native/floats.ts");
    assert_eq!(outcome(&run(&src, None, 1, 1)), "pass");
}
