//! The native engine against Snap Pea, on the same lowered models.
//!
//! ```text
//! cargo run --release --example native_bench -- [--seeds 20] [--schedules 2000]
//!     [--bug-cap 20000] [--only throughput|bugs|search] [--depths 1,3,10,20]
//! ```
//!
//! Both run random schedules with one worker, so timings don't depend on threads; Snap
//! Pea runs the generated P through the same calls `tsp check` makes, minus JSON traces.
//!
//! 1. Checking cost on tests that pass: per schedule and per step.
//! 2. Bug finding: schedules and time to the first bug, per seed.
//! 3. Search: Snap Pea's auto, PCT and POS against native auto, POS and PCT at several depths, on
//!    the bugs random schedules miss.
//!
//! Steps differ between the engines. Snap Pea's step is a scheduling point (create, send,
//! receive). A native step runs a whole handler, or makes one send, announce or create
//! seen. Per-schedule cost is the comparable number. Output is Markdown.

use std::path::Path;
use std::time::{Duration, Instant};

use snappea::checker::engine::{Checker, CheckerOptions, WorkerPool};
use snappea::checker::strategy::StrategyKind;
use snappea::sema::Analysis;
use tsp_compiler::check::{compile_p, CheckOptions, Strategy};
use tsp_compiler::lower::{lower, Lowered};
use tsp_compiler::native::{code, Kind, Plan};

struct Args {
    seeds: u32,
    schedules: usize,
    bug_cap: usize,
    only: Option<String>,
    /// PCT depths to try in the search section.
    depths: Vec<usize>,
}

fn args() -> Args {
    let mut a = Args {
        seeds: 20,
        schedules: 2000,
        bug_cap: 20_000,
        only: None,
        depths: vec![1, 3, 10, 20],
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--seeds" => a.seeds = v.parse().unwrap(),
            "--schedules" => a.schedules = v.parse().unwrap(),
            "--bug-cap" => a.bug_cap = v.parse().unwrap(),
            "--only" => a.only = Some(v),
            "--depths" => a.depths = v.split(',').map(|d| d.parse().unwrap()).collect(),
            _ => panic!("unknown option {k}"),
        }
    }
    a
}

fn source(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/tutorials")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn inject(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "injection point `{from}`");
    src.replace(from, to)
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = xs.len();
    match n {
        0 => f64::NAN,
        _ if n % 2 == 1 => xs[n / 2],
        _ => (xs[n / 2 - 1] + xs[n / 2]) / 2.0,
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

struct Run {
    wall: Duration,
    schedules: usize,
    steps: usize,
    /// The 1-based schedule that found a bug, if one did.
    bug: Option<usize>,
}

fn snappea(a: &Analysis, test: &str, seed: u32, iterations: usize) -> Run {
    snappea_with(a, test, seed, iterations, StrategyKind::Random, 0)
}

fn snappea_with(
    a: &Analysis,
    test: &str,
    seed: u32,
    iterations: usize,
    strategy: StrategyKind,
    strategy_bound: usize,
) -> Run {
    let cases = a.program.test_cases();
    let tc = cases.iter().find(|t| t.name == test).expect("test");
    let copts = CheckerOptions {
        iterations,
        seed,
        json_trace: false,
        strategy,
        strategy_bound,
        ..Default::default()
    };
    let checker = Checker::new(&a.program);
    checker
        .announce(tc, &copts, &mut Vec::<String>::new())
        .unwrap();
    let pool = WorkerPool::new(1);
    let t = Instant::now();
    let part = checker
        .explore(tc, &copts, &pool, 0, &mut Vec::<String>::new())
        .unwrap();
    let res = checker.finish(tc, &copts, vec![part]);
    let wall = t.elapsed();
    let r = &res.report;
    Run {
        wall,
        schedules: r.explored_fair_schedules + r.explored_unfair_schedules,
        steps: r.total_fair_steps,
        bug: (r.num_bugs > 0).then(|| res.first_bug_schedule.unwrap_or(0) + 1),
    }
}

fn native(c: &code::Code, test: &str, seed: u32, iterations: usize) -> Run {
    native_with(c, test, seed, iterations, Strategy::Random, None)
}

/// Native schedules with `strategy`; `depths`, if given, overrides its PCT depths:
/// schedule i uses `depths[i % len]` (0 for a random schedule).
fn native_with(
    c: &code::Code,
    test: &str,
    seed: u32,
    iterations: usize,
    strategy: Strategy,
    depths: Option<&[usize]>,
) -> Run {
    let tc = c.tests.iter().find(|t| t.name == test).expect("test");
    let t = Instant::now();
    let opts = CheckOptions {
        strategy,
        seed,
        ..Default::default()
    };
    let plan = Plan::new(c, tc, &opts);
    let mut steps = 0;
    let mut bug = None;
    let mut schedules = 0;
    for i in 0..iterations {
        let mut settings = plan.settings(i);
        if let Some(ds) = depths {
            settings.kind = match ds[i % ds.len()] {
                0 => Kind::Random,
                d => Kind::Pct(d),
            };
        }
        let rt = plan.run_settings(c, tc, seed, i, settings, false);
        steps += rt.steps;
        schedules += 1;
        if rt.bug.is_some() {
            bug = Some(i + 1);
            break;
        }
    }
    Run {
        wall: t.elapsed(),
        schedules,
        steps,
        bug,
    }
}

struct Model {
    lowered: Lowered,
    p: Analysis,
    code: code::Code,
}

fn model(name: &str, src: &str) -> Model {
    let lowered = lower(name, src)
        .lowered
        .unwrap_or_else(|| panic!("{name} failed to lower"));
    let p = compile_p(&lowered).unwrap_or_else(|d| panic!("{name}: {d:?}"));
    let code = code::resolve(&lowered.program).unwrap();
    Model { lowered, p, code }
}

fn main() {
    let a = args();
    let raft = model("raft.ts", &source("raft.ts"));
    let tpc = model("twoPhaseCommit.ts", &source("twoPhaseCommit.ts"));
    let cs = model("clientServer.ts", &source("clientServer.ts"));
    let esp = model("espressoMachine.ts", &source("espressoMachine.ts"));
    let _ = &raft.lowered;

    if a.only.as_deref().is_none_or(|o| o == "throughput") {
        let seeds = a.seeds.min(5);
        println!(
            "## Checking cost\n\nRandom strategy, one worker, seeds 1–{seeds}, {} schedules per seed; medians over seeds.\n",
            a.schedules
        );
        println!("| Test | Engine | ms | µs / schedule | steps / schedule | ns / step |");
        println!("|---|---|---|---|---|---|");
        let cases: Vec<(&Model, &str)> = vec![
            (&tpc, "tcSingleClientNoFailure"),
            (&cs, "tcMultipleClients"),
            (&esp, "tcCrazyUserUsingCoffeeMachine"),
            (&raft, "oneClientOneServerReliable"),
            (&raft, "threeClientsOneServerReliable"),
            (&raft, "oneClientThreeServersReliable"),
            (&raft, "twoClientsThreeServersReliable"),
            (&raft, "oneClientFiveServersReliable"),
        ];
        let mut ratios = Vec::new();
        for (m, t) in cases {
            let mut per = Vec::new();
            for (label, is_native) in [("Snap Pea", false), ("native", true)] {
                let runs: Vec<Run> = (1..=seeds)
                    .map(|s| {
                        let r = if is_native {
                            native(&m.code, t, s, a.schedules)
                        } else {
                            snappea(&m.p, t, s, a.schedules)
                        };
                        assert!(r.bug.is_none(), "{t} {label}: unexpected bug");
                        r
                    })
                    .collect();
                let wall = median(runs.iter().map(|r| ms(r.wall)).collect());
                let per_sched = median(
                    runs.iter()
                        .map(|r| r.wall.as_secs_f64() * 1e6 / r.schedules as f64)
                        .collect(),
                );
                let steps = median(
                    runs.iter()
                        .map(|r| r.steps as f64 / r.schedules as f64)
                        .collect(),
                );
                let per_step = median(
                    runs.iter()
                        .map(|r| r.wall.as_nanos() as f64 / r.steps.max(1) as f64)
                        .collect(),
                );
                let name = if is_native { "" } else { t };
                println!(
                    "| {name} | {label} | {wall:.0} | {per_sched:.1} | {steps:.0} | {per_step:.0} |"
                );
                per.push(per_sched);
            }
            ratios.push(per[1] / per[0]);
        }
        println!(
            "\nnative / Snap Pea per schedule: median {:.2}× (range {:.2}–{:.2}×)\n",
            median(ratios.clone()),
            ratios.iter().cloned().fold(f64::INFINITY, f64::min),
            ratios.iter().cloned().fold(0.0, f64::max)
        );
    }

    if a.only.as_deref().is_none_or(|o| o == "bugs") {
        let cs_bug = model(
            "clientServer.ts",
            &inject(
                &source("clientServer.ts"),
                "if (balance - wReq.amount >= 10)",
                "if (balance - wReq.amount > 10)",
            ),
        );
        let esp_bug = model(
            "espressoMachine.ts",
            &inject(
                &source("espressoMachine.ts"),
                r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunGrind"),"#,
                r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunEspresso"),"#,
            ),
        );
        println!(
            "## Bug finding\n\nRandom strategy, one worker, seeds 1–{}, at most {} schedules per seed. Medians over the seeds that found the bug.\n",
            a.seeds, a.bug_cap
        );
        println!("| Test | Engine | found | schedules to bug | ms to bug |");
        println!("|---|---|---|---|---|");
        let cases: Vec<(&Model, &str, usize)> = vec![
            (&tpc, "tcMultipleClientsNoFailure", a.bug_cap),
            (&cs_bug, "tcAbstractServer", a.bug_cap),
            (&esp_bug, "tcSaneUserUsingCoffeeMachine", a.bug_cap),
            (&raft, "oneClientThreeServersUnreliable", a.bug_cap),
        ];
        for (m, t, cap) in cases {
            for (label, is_native) in [("Snap Pea", false), ("native", true)] {
                let runs: Vec<Run> = (1..=a.seeds)
                    .map(|s| {
                        if is_native {
                            native(&m.code, t, s, cap)
                        } else {
                            snappea(&m.p, t, s, cap)
                        }
                    })
                    .collect();
                let found: Vec<&Run> = runs.iter().filter(|r| r.bug.is_some()).collect();
                let sched = median(found.iter().map(|r| r.bug.unwrap() as f64).collect());
                let wall = median(found.iter().map(|r| ms(r.wall)).collect());
                let name = if is_native { "" } else { t };
                println!(
                    "| {name} | {label} | {}/{} | {sched:.0} | {wall:.1} |",
                    found.len(),
                    runs.len()
                );
            }
        }
    }

    if a.only.as_deref().is_none_or(|o| o == "search") {
        println!(
            "## Search strategies\n\nOne worker, seeds 1–{}, at most {} schedules per seed. Medians over the seeds that found the bug.\n",
            a.seeds, a.bug_cap
        );
        println!("| Test | Engine | Strategy | found | schedules to bug | ms to bug |");
        println!("|---|---|---|---|---|---|");
        type Runner<'m> = Box<dyn Fn(u32) -> Run + 'm>;
        let tests = [
            (&tpc, "tcMultipleClientsWithFailure"),
            (&raft, "oneClientThreeServersUnreliable"),
            (&raft, "oneClientFiveServersUnreliable"),
            (&raft, "twoClientsThreeServersUnreliable"),
        ];
        for (m, t) in tests {
            let cap = a.bug_cap;
            let mut rows: Vec<(&str, String, Runner)> = vec![
                (
                    "Snap Pea",
                    "auto".into(),
                    Box::new(move |s| snappea_with(&m.p, t, s, cap, StrategyKind::Auto, 0)),
                ),
                (
                    "Snap Pea",
                    "pct 10".into(),
                    Box::new(move |s| snappea_with(&m.p, t, s, cap, StrategyKind::Pct, 10)),
                ),
                (
                    "Snap Pea",
                    "pos".into(),
                    Box::new(move |s| snappea_with(&m.p, t, s, cap, StrategyKind::Pos, 0)),
                ),
                (
                    "native",
                    "auto".into(),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Auto, None)),
                ),
                (
                    "native",
                    "pos".into(),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Pos, None)),
                ),
            ];
            for d in a.depths.clone() {
                rows.push((
                    "native",
                    format!("pct {d}"),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Pct, Some(&[d]))),
                ));
            }
            for (i, (engine, strat, f)) in rows.iter().enumerate() {
                let runs: Vec<Run> = (1..=a.seeds).map(f).collect();
                let found: Vec<&Run> = runs.iter().filter(|r| r.bug.is_some()).collect();
                let sched = median(found.iter().map(|r| r.bug.unwrap() as f64).collect());
                let wall = median(found.iter().map(|r| ms(r.wall)).collect());
                let name = if i == 0 { t } else { "" };
                println!(
                    "| {name} | {engine} | {strat} | {}/{} | {sched:.0} | {wall:.1} |",
                    found.len(),
                    runs.len()
                );
            }
        }
    }
}
