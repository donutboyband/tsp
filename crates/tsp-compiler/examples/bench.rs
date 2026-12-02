//! M4 benchmark: a tsp model against the hand-written P it was ported from.
//!
//! ```text
//! cargo run --release --example bench -- examples/tutorials/raft.ts bench/raft-p \
//!     [--seeds 5] [--schedules 2000] [--bug-cap 200000] [--repeat 20]
//!     [--failing a,b] [--probe-cap 10000] [--only front|throughput|bugs|driver]
//!     [--gen-p other.p] [--bug-text "expected failure message"]
//! ```
//!
//! `--gen-p` replaces the generated P with a hand-edited copy, to measure what a change
//! to the lowering would buy before making it.
//!
//! Both models go through the same snappea calls with the same options (one worker, so
//! timings don't depend on thread scheduling), so the numbers compare the models, not the
//! drivers. It reports:
//!
//! 1. Front end: lowering the TS, and compiling the generated and the hand-written P.
//! 2. Checking cost on the tests that pass: per schedule and per step, random strategy,
//!    a fixed number of schedules per seed.
//! 3. Bug finding on the tests that fail: schedules and time to the first bug, auto
//!    strategy (tsp's default), per seed.
//! 4. tsp's driver: `tsp_compiler::check::check` (lowering, compiling, JSON trace on,
//!    trace mapping) against the bare checker on the same generated P.
//!
//! Output is Markdown, for `bench/RESULTS.md`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snappea::checker::engine::{Checker, CheckerOptions, WorkerPool};
use snappea::checker::strategy::StrategyKind;
use snappea::sema::Analysis;
use tsp_compiler::check::{check, compile_p, CheckOptions, Status, Strategy};
use tsp_compiler::lower::lower;

struct Args {
    ts: PathBuf,
    p_dir: PathBuf,
    seeds: u32,
    schedules: usize,
    bug_cap: usize,
    repeat: usize,
    /// Use this P file instead of the generated P, for ablation experiments.
    gen_p: Option<PathBuf>,
    /// Run only this section: front, throughput, bugs or driver.
    only: Option<String>,
    /// The tests expected to fail. Without it, a test fails if the auto strategy finds a
    /// bug in the hand-written P within `probe_cap` schedules.
    failing: Option<Vec<String>>,
    probe_cap: usize,
    /// Text every bug must contain, to check each seed found the same bug.
    bug_text: Option<String>,
}

fn args() -> Args {
    let mut it = std::env::args().skip(1);
    let mut pos = Vec::new();
    let mut a = Args {
        ts: PathBuf::new(),
        p_dir: PathBuf::new(),
        seeds: 5,
        schedules: 2000,
        bug_cap: 200_000,
        repeat: 20,
        gen_p: None,
        only: None,
        failing: None,
        probe_cap: 10_000,
        bug_text: None,
    };
    while let Some(x) = it.next() {
        let mut num = |name: &str| -> usize {
            it.next()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("{name} needs a number"))
        };
        match x.as_str() {
            "--seeds" => a.seeds = num("--seeds") as u32,
            "--schedules" => a.schedules = num("--schedules"),
            "--bug-cap" => a.bug_cap = num("--bug-cap"),
            "--repeat" => a.repeat = num("--repeat"),
            "--gen-p" => a.gen_p = it.next().map(PathBuf::from),
            "--probe-cap" => a.probe_cap = num("--probe-cap"),
            "--only" => a.only = it.next(),
            "--bug-text" => a.bug_text = it.next(),
            "--failing" => {
                a.failing = it
                    .next()
                    .map(|v| v.split(',').map(str::to_string).collect())
            }
            _ => pos.push(PathBuf::from(x)),
        }
    }
    let [ts, p_dir] = <[PathBuf; 2]>::try_from(pos)
        .unwrap_or_else(|_| panic!("usage: bench <model.ts> <P directory> [options]"));
    a.ts = ts;
    a.p_dir = p_dir;
    a
}

fn p_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "p") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn compile_upstream(files: &[(String, String)]) -> Analysis {
    let mut sm = snappea::syntax::SourceMap::new();
    for (name, text) in files {
        sm.add(name, text);
    }
    snappea::sema::compile(&sm, &snappea::sema::Options::default())
        .unwrap_or_else(|e| panic!("upstream P doesn't compile: {e:?}"))
}

/// Non-blank lines that aren't only a `//` comment.
fn code_lines(src: &str) -> usize {
    src.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .count()
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = xs.len();
    if n == 0 {
        f64::NAN
    } else if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Median wall time of `f` over `n` runs, in ms.
fn time_median<T>(n: usize, mut f: impl FnMut() -> T) -> f64 {
    median(
        (0..n)
            .map(|_| {
                let t = Instant::now();
                std::hint::black_box(f());
                ms(t.elapsed())
            })
            .collect(),
    )
}

struct Run {
    wall: Duration,
    schedules: usize,
    fair_schedules: usize,
    fair_steps: usize,
    first_bug: Option<usize>,
    bug: Option<String>,
}

/// One worker, so timings don't depend on thread scheduling.
fn run(
    a: &Analysis,
    test: &str,
    strategy: StrategyKind,
    seed: u32,
    iterations: usize,
    json_trace: bool,
) -> Run {
    let cases = a.program.test_cases();
    let tc = cases
        .iter()
        .find(|t| t.name == test)
        .unwrap_or_else(|| panic!("no test {test}"));
    let copts = CheckerOptions {
        iterations,
        seed,
        json_trace,
        strategy,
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
        fair_schedules: r.explored_fair_schedules,
        fair_steps: r.total_fair_steps,
        first_bug: res.first_bug_schedule,
        bug: r.bug_reports.first().cloned(),
    }
}

fn ratio(tsp: f64, p: f64) -> String {
    format!("{:.2}×", tsp / p)
}

fn main() {
    let a = args();
    let ts_src = std::fs::read_to_string(&a.ts).unwrap();
    let ts_name = a.ts.display().to_string();
    let files: Vec<(String, String)> = p_files(&a.p_dir)
        .into_iter()
        .map(|p| {
            (
                p.display().to_string(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect();
    let p_all: String = files
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let out = lower(&ts_name, &ts_src);
    let lowered = out.lowered.expect("the model lowers");
    let gen = match &a.gen_p {
        Some(f) => {
            compile_upstream(&[(f.display().to_string(), std::fs::read_to_string(f).unwrap())])
        }
        None => compile_p(&lowered).expect("the generated P compiles"),
    };
    let up = compile_upstream(&files);

    let mut tests: Vec<String> = gen
        .program
        .test_cases()
        .iter()
        .map(|t| t.name.clone())
        .filter(|n| up.program.test_cases().iter().any(|t| t.name == *n))
        .collect();
    tests.sort();
    let want = |section: &str| a.only.as_deref().is_none_or(|o| o == section);
    // Tests that find a bug are measured in section 3, the rest in section 2.
    let failing: Vec<String> = match &a.failing {
        Some(f) => tests.iter().filter(|t| f.contains(t)).cloned().collect(),
        None => tests
            .iter()
            .filter(|t| {
                run(&up, t, StrategyKind::Auto, 1, a.probe_cap, false)
                    .bug
                    .is_some()
            })
            .cloned()
            .collect(),
    };
    let passing: Vec<String> = tests
        .iter()
        .filter(|t| !failing.contains(t))
        .cloned()
        .collect();

    println!(
        "# M4 benchmark: `{}` against `{}`\n",
        ts_name,
        a.p_dir.display()
    );
    println!(
        "{} cores; seeds 1..={}; {} schedules per seed for throughput; bug search capped at {} schedules; one worker.\n",
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        a.seeds,
        a.schedules,
        a.bug_cap
    );

    // ---- 1. Size and front end -------------------------------------------------------
    if want("front") {
        println!("## Size and front end\n");
        println!("| | tsp | hand-written P |");
        println!("|---|---|---|");
        println!(
            "| Model source, code lines | {} (TS) | {} (P) |",
            code_lines(&ts_src),
            code_lines(&p_all)
        );
        println!(
            "| Generated P, code lines | {} | n/a |",
            code_lines(&lowered.p_source)
        );
        let t_lower = time_median(a.repeat, || lower(&ts_name, &ts_src));
        let t_gen = time_median(a.repeat, || compile_p(&lowered).is_ok());
        let t_up = time_median(a.repeat, || compile_upstream(&files));
        println!("| Lower TS → P (median ms) | {t_lower:.2} | n/a |");
        println!("| Compile P with snappea (median ms) | {t_gen:.2} | {t_up:.2} |");
        println!(
            "| Front end total (median ms) | {:.2} | {t_up:.2} |\n",
            t_lower + t_gen
        );
    }

    // ---- 2. Checking cost on passing tests ---------------------------------------------
    if want("throughput") {
        println!("## Checking cost (random strategy, passing tests)\n");
        println!("Medians over seeds. A step is a scheduling point of a fair schedule.\n");
        println!("| Test | Model | ms | µs / schedule | steps / schedule | ns / step |");
        println!("|---|---|---|---|---|---|");
        let mut per_step_ratios = Vec::new();
        let mut per_sched_ratios = Vec::new();
        for t in &passing {
            let mut rows = Vec::new();
            for (label, an) in [("tsp", &gen), ("P", &up)] {
                let runs: Vec<Run> = (1..=a.seeds)
                    .map(|s| run(an, t, StrategyKind::Random, s, a.schedules, false))
                    .collect();
                for r in &runs {
                    assert!(r.bug.is_none(), "{label} {t}: unexpected bug {:?}", r.bug);
                }
                let wall = median(runs.iter().map(|r| ms(r.wall)).collect());
                let per_sched = median(
                    runs.iter()
                        .map(|r| ms(r.wall) * 1e3 / r.schedules as f64)
                        .collect(),
                );
                let steps = median(
                    runs.iter()
                        .map(|r| r.fair_steps as f64 / r.fair_schedules.max(1) as f64)
                        .collect(),
                );
                let per_step = median(
                    runs.iter()
                        .map(|r| r.wall.as_nanos() as f64 / r.fair_steps.max(1) as f64)
                        .collect(),
                );
                println!(
                    "| {t} | {label} | {wall:.0} | {per_sched:.0} | {steps:.0} | {per_step:.0} |"
                );
                rows.push((per_sched, per_step));
            }
            per_sched_ratios.push(rows[0].0 / rows[1].0);
            per_step_ratios.push(rows[0].1 / rows[1].1);
        }
        println!(
            "\ntsp / P, median over tests: {} per schedule, {} per step.\n",
            ratio(median(per_sched_ratios.clone()), 1.0),
            ratio(median(per_step_ratios.clone()), 1.0)
        );
    }

    // ---- 3. Bug finding ---------------------------------------------------------------
    if want("bugs") {
        println!("## Bug finding (auto strategy, failing tests)\n");
        println!(
            "Per seed: schedules to the first bug, and time. `-` means no bug within the cap.\n"
        );
        println!(
        "| Test | Model | schedules to bug (per seed) | median schedules | median ms | every seed found it{} |",
        if a.bug_text.is_some() { " (with the expected message)" } else { "" }
    );
        println!("|---|---|---|---|---|---|");
        let mut bug_ratios = Vec::new();
        for t in &failing {
            let mut meds = Vec::new();
            for (label, an) in [("tsp", &gen), ("P", &up)] {
                let runs: Vec<Run> = (1..=a.seeds)
                    .map(|s| run(an, t, StrategyKind::Auto, s, a.bug_cap, false))
                    .collect();
                let found: Vec<&Run> = runs.iter().filter(|r| r.bug.is_some()).collect();
                let per_seed: Vec<String> = runs
                    .iter()
                    .map(|r| match (r.bug.is_some(), r.first_bug) {
                        (true, Some(n)) => n.to_string(),
                        (true, None) => "liveness".into(),
                        _ => "-".into(),
                    })
                    .collect();
                let med_s = median(
                    found
                        .iter()
                        .filter_map(|r| r.first_bug)
                        .map(|n| n as f64)
                        .collect(),
                );
                let med_ms = median(found.iter().map(|r| ms(r.wall)).collect());
                let same = found.len() == runs.len()
                    && found.iter().all(|r| {
                        r.bug
                            .as_deref()
                            .is_some_and(|b| a.bug_text.as_deref().is_none_or(|x| b.contains(x)))
                    });
                println!(
                    "| {t} | {label} | {} | {med_s:.0} | {med_ms:.0} | {} |",
                    per_seed.join(", "),
                    if same { "yes" } else { "no" }
                );
                meds.push(med_ms);
            }
            bug_ratios.push(meds[0] / meds[1]);
        }
        if !bug_ratios.is_empty() {
            println!(
                "\ntsp / P time to first bug, median over tests: {}.\n",
                ratio(median(bug_ratios), 1.0)
            );
        }
    }

    // ---- 4. tsp's driver -----------------------------------------------------------------
    if !want("driver") {
        return;
    }
    println!("## tsp's driver\n");
    println!("`check()` lowers, compiles, explores with the JSON trace on, and maps the trace to TS. Same test, seed and schedules as the bare checker on the generated P. Median of {} runs.\n", a.seeds);
    println!("| Test | bare checker ms | bare + JSON trace ms | `check()` ms | `check()` / bare |");
    println!("|---|---|---|---|---|");
    let driver_tests: Vec<&String> = passing
        .iter()
        .take(1)
        .chain(failing.iter().take(1))
        .collect();
    for t in driver_tests {
        let is_bug = failing.contains(t);
        let (strategy, n) = if is_bug {
            (StrategyKind::Auto, a.bug_cap)
        } else {
            (StrategyKind::Random, a.schedules)
        };
        let bare = median(
            (1..=a.seeds)
                .map(|_| ms(run(&gen, t, strategy, 1, n, false).wall))
                .collect(),
        );
        let json = median(
            (1..=a.seeds)
                .map(|_| ms(run(&gen, t, strategy, 1, n, true).wall))
                .collect(),
        );
        let opts = CheckOptions {
            test: Some(t.clone()),
            schedules: n,
            seed: 1,
            workers: 1,
            strategy: if is_bug {
                Strategy::Auto
            } else {
                Strategy::Random
            },
            ..Default::default()
        };
        let full = median(
            (1..=a.seeds)
                .map(|_| {
                    let t0 = Instant::now();
                    let out = lower(&ts_name, &ts_src);
                    let r = check(out.lowered.as_ref().unwrap(), &opts);
                    assert_eq!(matches!(r.status, Status::Bug(_)), is_bug, "{t}");
                    ms(t0.elapsed())
                })
                .collect(),
        );
        println!(
            "| {t}{} | {bare:.0} | {json:.0} | {full:.0} | {} |",
            if is_bug { " (to first bug)" } else { "" },
            ratio(full, bare)
        );
    }
}
