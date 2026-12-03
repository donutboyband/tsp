//! The native engine (`--engine native`) against Snap Pea, both with random schedules: the
//! same models pass, and the same injected faults fail the same way.
//!
//! `TSP_TEST_ENGINE=native cargo test --test check --test tutorials` also runs the
//! end-to-end and tutorial tests on the native engine, which reproduces every tutorial
//! result with its `auto` strategy (PCT and skewed choices).

use tsp_compiler::check::{check, CheckOptions, CheckReport, Engine, Status, Strategy};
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

fn run(src: &str, test: Option<&str>, engine: Engine, seed: u32, workers: usize) -> CheckReport {
    run_with(src, test, engine, seed, workers, Strategy::Random, 2000)
}

fn run_with(
    src: &str,
    test: Option<&str>,
    engine: Engine,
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
            engine,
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

/// Both engines give the same outcome, and it is `expected`.
fn same(src: &str, test: Option<&str>, expected: &str) {
    let native = outcome(&run(src, test, Engine::Native, 1, 1));
    let snappea = outcome(&run(src, test, Engine::Snappea, 1, 1));
    assert_eq!(native, snappea, "{test:?}");
    assert!(native.starts_with(expected), "{test:?}: {native}");
}

#[test]
fn semantics_and_liveness_models_pass() {
    for f in ["control", "helpers", "named", "values"] {
        same(&source(&format!("tests/semantics/{f}.ts")), None, "pass");
    }
    let retry = source("tests/liveness/retry.ts");
    same(&retry, None, "pass");
    let no_retry = inject(
        &retry,
        r#"ctx.send(ctx.vars.server!, "Request", { client: ctx.self }); // retry"#,
        "// no retry",
    );
    same(&no_retry, None, "liveness");
}

#[test]
fn tutorials_pass() {
    let cs = tutorial("clientServer.ts");
    for tc in ["tcSingleClient", "tcMultipleClients", "tcAbstractServer"] {
        same(&cs, Some(tc), "pass");
    }
    same(
        &tutorial("twoPhaseCommit.ts"),
        Some("tcSingleClientNoFailure"),
        "pass",
    );
    let esp = tutorial("espressoMachine.ts");
    for tc in [
        "tcSaneUserUsingCoffeeMachine",
        "tcCrazyUserUsingCoffeeMachine",
    ] {
        same(&esp, Some(tc), "pass");
    }
    same(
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
    same(
        &cs,
        Some("tcAbstractServer"),
        "assertion in BankBalanceIsAlwaysCorrect",
    );
    same(
        &tutorial("twoPhaseCommit.ts"),
        Some("tcMultipleClientsNoFailure"),
        "assertion",
    );
    let esp = inject(
        &tutorial("espressoMachine.ts"),
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunGrind"),"#,
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunEspresso"),"#,
    );
    same(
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
    let a = run(&src, tc, Engine::Native, 3, 1);
    let b = run(&src, tc, Engine::Native, 3, 4);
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
    let a = run_with(&src, tc, Engine::Native, 1, 1, Strategy::Pct, 20_000);
    let Status::Bug(b) = &a.status else {
        panic!("expected the Raft bug, got {a:?}")
    };
    assert_eq!(b.kind, "assertion");
    assert_eq!(b.machine.as_deref(), Some("SafetyLeaderCompleteness"));
    assert!(b
        .message
        .contains("was committed before but not in the new leader's log"));
    let c = run_with(&src, tc, Engine::Native, 1, 4, Strategy::Pct, 20_000);
    let Status::Bug(d) = &c.status else {
        panic!("expected the Raft bug with 4 workers, got {c:?}")
    };
    assert_eq!((a.schedules, &b.message), (c.schedules, &d.message));
    // `auto` mixes random and PCT schedules, and finds it too.
    let e = run_with(&src, tc, Engine::Native, 1, 1, Strategy::Auto, 20_000);
    assert!(matches!(e.status, Status::Bug(_)), "{e:?}");
}

/// POS finds a bug, and the same schedule with any number of workers. (It no longer finds
/// the five-server Raft bug in 20,000 schedules, and neither does Snap Pea's POS: it used
/// to only because announces were delayed to a later step.)
#[test]
fn pos_finds_a_bug_with_any_workers() {
    let src = tutorial("twoPhaseCommit.ts");
    let tc = Some("tcMultipleClientsNoFailure");
    let a = run_with(&src, tc, Engine::Native, 1, 1, Strategy::Pos, 5_000);
    let Status::Bug(b) = &a.status else {
        panic!("expected the two-phase commit bug, got {a:?}")
    };
    assert!(
        b.message
            .contains("Record read is not same as what was written"),
        "{}",
        b.message
    );
    let c = run_with(&src, tc, Engine::Native, 1, 4, Strategy::Pos, 5_000);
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
    let r = run(&looping, None, Engine::Native, 1, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected the loop to stop, got {r:?}")
    };
    assert!(
        b.message.contains("exceeded the work bound of 1000000"),
        "{}",
        b.message
    );
    let recursing = src(r#"ctx.assert(up(0) > 0, "never");"#);
    let r = run(&recursing, None, Engine::Native, 1, 4);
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
    let theirs = run(&src, None, Engine::Snappea, 1, 1);
    let ours = run(&src, None, Engine::Native, 1, 1);
    assert_eq!(outcome(&ours), outcome(&theirs));
    assert_eq!(outcome(&ours), "pass");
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
    let r = run(src, None, Engine::Native, 1, 1);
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
    let theirs = run(&src, None, Engine::Snappea, 1, 1);
    let ours = run(&src, None, Engine::Native, 1, 1);
    assert_eq!(outcome(&theirs), "pass");
    assert_eq!(outcome(&ours), outcome(&theirs));
}

/// Native bugs replay on Snap Pea (`--confirm`) and fail the same way there: an
/// assertion, and liveness bugs at the end of a schedule and from a hot spec.
#[test]
fn native_bugs_confirm_on_snappea() {
    for (model, test) in [
        ("twoPhaseCommit.ts", "tcMultipleClientsNoFailure"),
        ("twoPhaseCommit.ts", "tcMultipleClientsWithFailure"),
        ("failureDetector.ts", "tcTest_FailureDetector"),
    ] {
        let out = lower("model.ts", &tutorial(model));
        let l = out.lowered.expect("lowers");
        let r = check(
            &l,
            &CheckOptions {
                test: Some(test.into()),
                schedules: 5000,
                seed: 1,
                workers: 2,
                engine: Engine::Native,
                confirm: true,
                ..Default::default()
            },
        );
        let Status::Bug(b) = &r.status else {
            panic!("{test}: expected a bug, got {r:?}")
        };
        let c = b.confirmation.as_ref().expect("confirmed or not");
        assert!(c.confirmed, "{test}: {}", c.note);
    }
}
