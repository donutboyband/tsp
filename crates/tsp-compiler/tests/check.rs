//! End-to-end: TS model → P → Snap Pea, with results mapped back to TS.

use tsp_compiler::check::{check, CheckOptions, Status};
use tsp_compiler::lower::lower;

/// The checker under test: Snap Pea, or the native engine with `TSP_TEST_ENGINE=native`.
fn engine() -> tsp_compiler::check::Engine {
    std::env::var("TSP_TEST_ENGINE")
        .map(|e| e.parse().expect("TSP_TEST_ENGINE"))
        .unwrap_or_default()
}

const KYC: &str = include_str!("lower/kyc.ts");

fn run(src: &str, workers: usize) -> tsp_compiler::check::CheckReport {
    let out = lower("kyc.ts", src);
    let l = out
        .lowered
        .unwrap_or_else(|| panic!("lowering failed: {:?}", out.diagnostics));
    check(
        &l,
        &CheckOptions {
            schedules: 2000,
            seed: 7,
            workers,
            engine: engine(),
            ..Default::default()
        },
    )
}

fn line_of(src: &str, needle: &str) -> u32 {
    src.lines().position(|l| l.contains(needle)).expect(needle) as u32 + 1
}

#[test]
fn kyc_passes() {
    let r = run(KYC, 1);
    assert!(matches!(r.status, Status::Pass), "{r:?}");
    assert!(r.schedules > 0);
}

/// SPEC M0: deleting `ignore: ["VerifyResult"]` reports a bug; restoring it passes.
#[test]
fn kyc_without_ignore_reports_unhandled_event_at_the_ts_state() {
    let buggy = KYC.replace(
        r#"ignore: ["VerifyResult", "Timeout"],"#,
        r#"ignore: ["Timeout"],"#,
    );
    assert_ne!(buggy, KYC);
    for workers in [1, 4] {
        let r = run(&buggy, workers);
        let Status::Bug(b) = &r.status else {
            panic!("expected a bug with {workers} workers, got {r:?}")
        };
        assert_eq!(b.kind, "unhandled-event");
        assert_eq!(b.machine.as_deref(), Some("Application"));
        assert_eq!(b.state.as_deref(), Some("Rejected"));
        let loc = b.location.as_ref().expect("location");
        assert_eq!(loc.file, "kyc.ts");
        assert_eq!(loc.line, line_of(&buggy, "    Rejected: {"));
        assert!(b.message.contains("VerifyResult") && !b.message.contains("PImplementation"));
        // The trace hides the generated init state and ends at the bug.
        assert!(b
            .trace
            .iter()
            .all(|s| s.state.as_deref() != Some("TspInit")));
        assert!(b
            .trace
            .iter()
            .any(|s| s.kind == "enter" && s.state.as_deref() == Some("Rejected")));
        assert!(b.trace.iter().all(|s| s.machine.as_deref() != Some("?")));
    }
}

#[test]
fn spec_assertion_maps_to_the_ts_assert() {
    // Approve on any result, passing or not: the safety spec must catch it.
    let buggy = KYC.replace(
        r#"VerifyResult: (ctx, e) => ctx.goto(e.passed ? "Approved" : "Rejected"),"#,
        r#"VerifyResult: (ctx, e) => ctx.goto("Approved"),"#,
    );
    assert_ne!(buggy, KYC);
    let r = run(&buggy, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a bug, got {r:?}")
    };
    assert!(
        b.message.contains("approved without a passing check"),
        "{}",
        b.message
    );
    let loc = b.location.as_ref().expect("location");
    assert_eq!(loc.line, line_of(&buggy, "ctx.assert(getOr("), "{b:?}");
}

#[test]
fn json_report_has_the_stable_shape() {
    let buggy = KYC.replace(
        r#"ignore: ["VerifyResult", "Timeout"],"#,
        r#"ignore: ["Timeout"],"#,
    );
    let out = lower("kyc.ts", &buggy);
    let l = out.lowered.unwrap();
    let r = check(
        &l,
        &CheckOptions {
            schedules: 2000,
            seed: 7,
            engine: engine(),
            ..Default::default()
        },
    );
    let v = tsp_compiler::report::json("kyc.ts", &l.index, &r);
    assert_eq!(v["status"], "bug");
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["testCase"], "tcMain");
    assert_eq!(v["bug"]["kind"], "unhandled-event");
    assert_eq!(v["bug"]["location"]["file"], "kyc.ts");
    assert!(v["bug"]["trace"].as_array().unwrap().len() > 5);
    assert_eq!(tsp_compiler::report::exit_code(&r), 1);
}

fn semantics_models() -> Vec<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/semantics");
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "ts"))
        .collect();
    v.sort();
    v
}

/// Each semantics model asserts what its TS means; the generated P must agree.
#[test]
fn semantics_models_pass() {
    for path in semantics_models() {
        let src = std::fs::read_to_string(&path).unwrap();
        let out = lower("model.ts", &src);
        let l = out
            .lowered
            .unwrap_or_else(|| panic!("{}: {:?}", path.display(), out.diagnostics));
        let r = check(
            &l,
            &CheckOptions {
                schedules: 500,
                seed: 1,
                workers: 2,
                engine: engine(),
                ..Default::default()
            },
        );
        assert!(
            matches!(r.status, Status::Pass),
            "{}: {:#?}",
            path.display(),
            r
        );
    }
}

/// Breaking any one assertion must be reported at that line, with no generated-P location in
/// the message or trace.
#[test]
fn every_semantics_assert_is_live_and_located() {
    for path in semantics_models() {
        let src = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<(usize, &str)> = src
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains("ctx.assert(") && !l.contains("ctx.assert(false"))
            .collect();
        assert!(!lines.is_empty());
        for (i, line) in lines {
            // `ctx.assert(cond, msg)` → `ctx.assert(!(cond), msg)`; every message is a literal.
            let start = line.find("ctx.assert(").unwrap() + "ctx.assert(".len();
            let end = line
                .rfind(", \"")
                .or_else(|| line.rfind(", `"))
                .expect("assert message");
            let negated = format!("{}!({}){}", &line[..start], &line[start..end], &line[end..]);
            let broken = src.replacen(line, &negated, 1);
            let out = lower("model.ts", &broken);
            let l = out
                .lowered
                .unwrap_or_else(|| panic!("{}:{}: {:?}", path.display(), i + 1, out.diagnostics));
            let r = check(
                &l,
                &CheckOptions {
                    schedules: 500,
                    seed: 1,
                    engine: engine(),
                    ..Default::default()
                },
            );
            let Status::Bug(b) = &r.status else {
                panic!("{}:{}: negated assert still passes", path.display(), i + 1)
            };
            assert_eq!(
                b.location.as_ref().map(|l| l.line),
                Some(i as u32 + 1),
                "{}:{} {b:#?}",
                path.display(),
                i + 1
            );
            let json = tsp_compiler::report::json("model.ts", &l.index, &r).to_string();
            assert!(
                !json.contains("model.ts.p"),
                "{}:{}: a P location leaked: {json}",
                path.display(),
                i + 1
            );
        }
    }
}

#[test]
fn trace_payloads_print_enum_names() {
    let src = r#"
import { events, machine, test } from "tsp";
type Light = "Red" | "Green";
export const E = events<{ Set: { light: Light; n: number } }>();
export const M = machine(E)({
  initial: "A",
  states: {
    A: {
      entry: (ctx) => ctx.send(ctx.self, "Set", { light: "Green", n: 1 }),
      on: { Set: (ctx, e) => ctx.assert(e.light === "Red", `got ${e.light}`) },
    },
  },
});
export const tc = test({ main: M, machines: [M] });
"#;
    let l = lower("m.ts", src).lowered.unwrap();
    let r = check(&l, &CheckOptions::default());
    let Status::Bug(b) = &r.status else {
        panic!("{r:?}")
    };
    assert!(b.message.ends_with("got Green"), "{}", b.message);
    let send = b
        .trace
        .iter()
        .find(|s| s.kind == "send")
        .expect("send step");
    assert_eq!(send.payload.as_ref().unwrap()["light"], "Green");
}

/// A state that sends one event from two places: the trace names the call that ran.
#[test]
fn trace_names_the_send_that_ran_when_a_state_has_several() {
    let src = r#"import { events, machine, test } from "tsp";
export const E = events<{ Go: { n: number } }>();
export const B = machine(E)({
  initial: "Wait",
  states: { Wait: { on: { Go: (ctx, e) => ctx.assert(e.n !== 2, "n is not 2") } } },
});
export const A = machine(E)({
  initial: "Run",
  states: {
    Run: {
      entry: (ctx) => {
        const b = ctx.new(B);
        if (ctx.chooseBool()) {
          ctx.send(b, "Go", { n: 1 }); // first
        } else {
          ctx.send(b, "Go", { n: 2 }); // second
        }
      },
    },
  },
});
export const tc = test({ main: A, machines: [A, B] });
"#;
    let r = run(src, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a bug, got {r:?}")
    };
    let send = b
        .trace
        .iter()
        .find(|s| s.kind == "send")
        .expect("a send step");
    assert_eq!(
        send.location.as_ref().unwrap().line,
        line_of(src, "// second")
    );
    // Markers are internal: no step shows them.
    assert!(b.trace.iter().all(|s| s.kind != "other"), "{:?}", b.trace);
    // A state with one site per event gets no markers.
    let kyc = lower("kyc.ts", KYC).lowered.unwrap();
    assert!(!kyc.p_source.contains("@tsp-site"));
}

const RETRY: &str = include_str!("liveness/retry.ts");

/// Liveness (hot/cold): the retrying client always gets its answer.
#[test]
fn liveness_passes_with_retry() {
    let r = run(RETRY, 2);
    assert!(matches!(r.status, Status::Pass), "{r:?}");
}

/// Without the retry, a dropped request leaves the spec hot when the run ends.
#[test]
fn liveness_bug_when_the_run_ends_in_a_hot_state() {
    let src = RETRY.replace(
        r#"ctx.send(ctx.vars.server!, "Request", { client: ctx.self }); // retry"#,
        "// no retry",
    );
    assert_ne!(src, RETRY);
    let r = run(&src, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a liveness bug, got {r:?}")
    };
    assert_eq!(b.kind, "liveness");
    assert_eq!(b.state.as_deref(), Some("Waiting"));
    assert_eq!(
        b.location.as_ref().unwrap().line,
        line_of(&src, "    Waiting: {")
    );
}

/// If the network always drops, the client retries forever: a hot cycle.
#[test]
fn liveness_bug_when_a_run_stays_hot_forever() {
    let src = RETRY.replace(
        "ctx.vars.drops < 2 && ctx.chooseBool()",
        "ctx.vars.drops >= 0",
    );
    assert_ne!(src, RETRY);
    let r = run(&src, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a liveness bug, got {r:?}")
    };
    assert_eq!(b.kind, "liveness");
    assert_eq!(b.state.as_deref(), Some("Waiting"));
}

/// A send inside a ctx helper is located at the helper's `ctx.send`, whichever state called it.
#[test]
fn trace_locates_sends_inside_ctx_helpers() {
    let src = r#"import { events, machine, test, type MachineCtx, type MachineId } from "tsp";
export const E = events<{ Go: { n: number } }>();
type S = "One" | "Two";
function go(ctx: MachineCtx<typeof E, { b: MachineId | null }, S>, n: number) {
  ctx.send(ctx.vars.b!, "Go", { n }); // helper send
}
export const B = machine(E)({
  initial: "Wait",
  states: { Wait: { on: { Go: (ctx, e) => ctx.assert(e.n !== 2, "n is not 2") } } },
});
export const A = machine(E)<{ b: MachineId | null }, S>({
  vars: { b: null },
  initial: "One",
  states: {
    One: {
      entry: (ctx) => {
        ctx.update({ b: ctx.new(B) });
        go(ctx, 1);
        ctx.goto("Two");
      },
    },
    Two: { entry: (ctx) => go(ctx, 2) },
  },
});
export const tc = test({ main: A, machines: [A, B] });
"#;
    let r = run(src, 1);
    let Status::Bug(b) = &r.status else {
        panic!("expected a bug, got {r:?}")
    };
    let sends: Vec<_> = b.trace.iter().filter(|s| s.kind == "send").collect();
    assert_eq!(sends.len(), 2, "{:?}", b.trace);
    for s in sends {
        assert_eq!(
            s.location.as_ref().unwrap().line,
            line_of(src, "// helper send")
        );
        assert_eq!(s.machine.as_deref().map(|m| m.starts_with('A')), Some(true));
    }
}
