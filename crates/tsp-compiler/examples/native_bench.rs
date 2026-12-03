//! Benchmarks of TSP's engine on the tutorial models.
//!
//! ```text
//! cargo run --release --example native_bench -- [--seeds 20] [--schedules 2000]
//!     [--bug-cap 20000] [--only throughput|bugs|search] [--depths 1,3,10,20]
//! ```
//!
//! Every run uses one worker, so timings don't depend on threads.
//!
//! 1. Checking cost on tests that pass: per schedule and per step.
//! 2. Bug finding: schedules and time to the first bug, per seed.
//! 3. Search: auto, POS and PCT at several depths, on the bugs random schedules miss.
//!
//! A step runs a whole handler, or makes one send, announce or create seen. Output is
//! Markdown.

use std::path::Path;
use std::time::{Duration, Instant};

use tsp_compiler::check::{CheckOptions, Strategy};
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
    code: code::Code,
}

fn model(name: &str, src: &str) -> Model {
    let lowered = lower(name, src)
        .lowered
        .unwrap_or_else(|| panic!("{name} failed to lower"));
    let code = code::resolve(&lowered.program).unwrap();
    Model { lowered, code }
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
        println!("| Test | ms | µs / schedule | steps / schedule | ns / step |");
        println!("|---|---|---|---|---|");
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
        for (m, t) in cases {
            {
                let runs: Vec<Run> = (1..=seeds)
                    .map(|s| {
                        let r = native(&m.code, t, s, a.schedules);
                        assert!(r.bug.is_none(), "{t}: unexpected bug");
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
                println!("| {t} | {wall:.0} | {per_sched:.1} | {steps:.0} | {per_step:.0} |");
            }
        }
        println!();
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
        println!("| Test | found | schedules to bug | ms to bug |");
        println!("|---|---|---|---|");
        let cases: Vec<(&Model, &str, usize)> = vec![
            (&tpc, "tcMultipleClientsNoFailure", a.bug_cap),
            (&cs_bug, "tcAbstractServer", a.bug_cap),
            (&esp_bug, "tcSaneUserUsingCoffeeMachine", a.bug_cap),
            (&raft, "oneClientThreeServersUnreliable", a.bug_cap),
        ];
        for (m, t, cap) in cases {
            {
                let runs: Vec<Run> = (1..=a.seeds).map(|s| native(&m.code, t, s, cap)).collect();
                let found: Vec<&Run> = runs.iter().filter(|r| r.bug.is_some()).collect();
                let sched = median(found.iter().map(|r| r.bug.unwrap() as f64).collect());
                let wall = median(found.iter().map(|r| ms(r.wall)).collect());
                println!(
                    "| {t} | {}/{} | {sched:.0} | {wall:.1} |",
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
        println!("| Test | Strategy | found | schedules to bug | ms to bug |");
        println!("|---|---|---|---|---|");
        type Runner<'m> = Box<dyn Fn(u32) -> Run + 'm>;
        let tests = [
            (&tpc, "tcMultipleClientsWithFailure"),
            (&raft, "oneClientThreeServersUnreliable"),
            (&raft, "oneClientFiveServersUnreliable"),
            (&raft, "twoClientsThreeServersUnreliable"),
        ];
        for (m, t) in tests {
            let cap = a.bug_cap;
            let mut rows: Vec<(String, Runner)> = vec![
                (
                    "auto".into(),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Auto, None)),
                ),
                (
                    "pos".into(),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Pos, None)),
                ),
            ];
            for d in a.depths.clone() {
                rows.push((
                    format!("pct {d}"),
                    Box::new(move |s| native_with(&m.code, t, s, cap, Strategy::Pct, Some(&[d]))),
                ));
            }
            for (i, (strat, f)) in rows.iter().enumerate() {
                let runs: Vec<Run> = (1..=a.seeds).map(f).collect();
                let found: Vec<&Run> = runs.iter().filter(|r| r.bug.is_some()).collect();
                let sched = median(found.iter().map(|r| r.bug.unwrap() as f64).collect());
                let wall = median(found.iter().map(|r| ms(r.wall)).collect());
                let name = if i == 0 { t } else { "" };
                println!(
                    "| {name} | {strat} | {}/{} | {sched:.0} | {wall:.1} |",
                    found.len(),
                    runs.len()
                );
            }
        }
    }
}
