//! A native checker: runs the lowered program directly, without P or Snap Pea.
//!
//! `code` resolves the [`crate::ir::Program`] into indexed code, `compile` turns its
//! bodies into closures, `run` executes one
//! schedule of a test with a seeded random scheduler, and `check` here runs many schedules
//! (across worker threads) and replays the first buggy one to record its trace. Results use
//! the same [`CheckReport`] as the Snap Pea path, so reports print the same way.
//!
//! It is an experiment: Snap Pea stays the default checker and the reference for semantics.

pub mod code;
pub mod compile;
pub mod confirm;
pub mod memo;
pub mod run;
pub mod slots;
pub mod value;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::check::{Bug, CheckOptions, CheckReport, Status, Strategy, TraceStep, PCT_DEPTH};
use crate::diag::{Diagnostic, Location};
use crate::lower::Lowered;

/// Steps per unfair (PCT or POS) schedule when `--max-steps` isn't given, as in Snap Pea.
/// Fair (random) schedules get ten times as many, as Snap Pea's `StepBounds` does.
pub const MAX_STEPS: usize = 10_000;

/// The seed of schedule `i`: each schedule replays on its own from `(seed, i)`.
///
/// Both parts go through a mixer, so nearby seeds and indices give unrelated streams. (The
/// scheduler's SplitMix adds a fixed step to its state on every draw; a seed that only
/// added multiples of that step would make schedule `i + 1` replay schedule `i` one draw
/// later.)
pub fn schedule_seed(seed: u32, i: usize) -> u64 {
    mix(mix(seed as u64 ^ 0x5EED_0F75_C4ED_0000) ^ i as u64)
}

/// SplitMix64's finalizer: a bijection that spreads every input bit over the output.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// How each schedule of a check is run. Everything here follows from the options, the
/// seed and the model, so a schedule replays from its index alone. It is plain data, so a
/// check builds it once and shares it with every worker and the replay.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    strategy: Strategy,
    /// Random schedules: fair, with the liveness temperature check.
    fair: run::Limits,
    /// PCT schedules: unfair, so a tenth of the steps and no temperature check (a hot spec
    /// at the end of a run is still a bug).
    unfair: run::Limits,
    /// Steps of a typical schedule, where PCT places its change points.
    length: usize,
}

/// PCT depths (priority change points per schedule) in `auto`'s cycle, in order.
pub const PCT_DEPTHS: [usize; 4] = [10, 20, 30, 10];

/// Schedules in one round of `auto`'s cycle: a random schedule, then PCT at each of
/// [`PCT_DEPTHS`].
const AUTO_CYCLE: usize = PCT_DEPTHS.len() + 1;

/// `auto`'s skew: a skewed bool takes its unlikely value once in 8, and a skewed
/// `choose(n)` is the even draw to the fourth power.
const AUTO_SKEW_ODDS: usize = 8;
const AUTO_SKEW_POWER: i32 = 4;

/// What kind of schedule to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Random,
    /// PCT with this many priority change points.
    Pct(usize),
    Pos,
}

/// One schedule's settings.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub kind: Kind,
    pub skew: Option<run::Skew>,
}

impl Plan {
    pub fn new(code: &code::Code, test: &code::Test, opts: &CheckOptions) -> Plan {
        // `--max-steps` is the unfair bound, as in Snap Pea; fair schedules get ten times it.
        let unfair_steps = opts.max_steps.unwrap_or(MAX_STEPS).max(1);
        let fair_steps = unfair_steps.saturating_mul(10);
        let fair = run::Limits {
            max_steps: fair_steps,
            temperature: (fair_steps / 2).max(1),
        };
        let unfair = run::Limits {
            max_steps: unfair_steps,
            temperature: usize::MAX,
        };
        let mut plan = Plan {
            strategy: opts.strategy,
            fair,
            unfair,
            length: 0,
        };
        if opts.strategy != Strategy::Random {
            // Estimate the length from a few random schedules of the same seed.
            plan.length = (0..8)
                .map(|j| {
                    let mut rt = run::Runtime::new(code, schedule_seed(!opts.seed, j), false);
                    rt.run(test, unfair);
                    rt.steps
                })
                .max()
                .unwrap_or(0);
        }
        plan
    }

    /// How schedule `i` runs.
    ///
    /// `auto` cycles through a random schedule and PCT at each of [`PCT_DEPTHS`], and skews every schedule's random choices, low for one round of the cycle and high
    /// for the next. Drawing the kind, depth or skew strength per schedule instead was
    /// tried on `search_bench` and was no better (see `bench/NATIVE.md`). The settings
    /// depend only on the index, so the result is the same with any number of workers.
    pub fn settings(&self, i: usize) -> Settings {
        let (kind, skew) = match self.strategy {
            Strategy::Random => (Kind::Random, None),
            Strategy::Pct => (Kind::Pct(PCT_DEPTH), None),
            Strategy::Pos => (Kind::Pos, None),
            Strategy::Auto => {
                let kind = match i % AUTO_CYCLE {
                    0 => Kind::Random,
                    k => Kind::Pct(PCT_DEPTHS[k - 1]),
                };
                let skew = run::Skew {
                    high: (i / AUTO_CYCLE) % 2 == 1,
                    odds: AUTO_SKEW_ODDS,
                    power: AUTO_SKEW_POWER,
                };
                (kind, Some(skew))
            }
        };
        Settings { kind, skew }
    }

    /// Runs schedule `i`, recording its trace if `trace`.
    pub fn run<'c>(
        &self,
        code: &'c code::Code,
        test: &code::Test,
        seed: u32,
        i: usize,
        trace: bool,
    ) -> run::Runtime<'c> {
        self.run_settings(code, test, seed, i, self.settings(i), trace)
    }

    /// Runs schedule `i` with `settings`.
    pub fn run_settings<'c>(
        &self,
        code: &'c code::Code,
        test: &code::Test,
        seed: u32,
        i: usize,
        settings: Settings,
        trace: bool,
    ) -> run::Runtime<'c> {
        let mut rt = run::Runtime::new(code, schedule_seed(seed, i), trace);
        if let Some(skew) = settings.skew {
            rt = rt.with_skew(skew);
        }
        let (mut rt, lim) = match settings.kind {
            Kind::Pct(d) => (rt.with_pct(d, self.length), self.unfair),
            // POS can starve a machine whose action races with nothing: unfair.
            Kind::Pos => (rt.with_pos(), self.unfair),
            Kind::Random => (rt, self.fair),
        };
        rt.run(test, lim);
        rt
    }
}

/// Every test of the model, or just the one picked.
pub fn check_all(lowered: &Lowered, opts: &CheckOptions) -> Vec<CheckReport> {
    if opts.test.is_some() || lowered.program.tests.len() <= 1 {
        return vec![check(lowered, opts)];
    }
    lowered
        .program
        .tests
        .iter()
        .map(|t| {
            check(
                lowered,
                &CheckOptions {
                    test: Some(t.name.clone()),
                    ..opts.clone()
                },
            )
        })
        .collect()
}

fn error(test: Option<String>, code: &'static str, msg: String, start: Instant) -> CheckReport {
    CheckReport {
        status: Status::Error,
        test_case: test,
        schedules: 0,
        duration_ms: start.elapsed().as_millis(),
        diagnostics: vec![Diagnostic::bare(code, msg)],
    }
}

/// Stack for each thread that runs schedules. Handlers and functions run as nested
/// closures, so deep model recursion needs far more than a thread's default 2 MB,
/// above all in a debug build, before the engine's depth limit stops it. Only the
/// pages it uses become resident.
const STACK: usize = 64 << 20;

/// Checks one test, on a thread with a [`STACK`]-sized stack.
pub fn check(lowered: &Lowered, opts: &CheckOptions) -> CheckReport {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(s, || check_here(lowered, opts))
            .expect("spawn the checking thread")
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

fn check_here(lowered: &Lowered, opts: &CheckOptions) -> CheckReport {
    let start = Instant::now();
    let names: Vec<&str> = lowered
        .program
        .tests
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    let ti = match &opts.test {
        Some(n) => names.iter().position(|t| t == n),
        None if names.len() == 1 => Some(0),
        None => None,
    };
    let Some(ti) = ti else {
        let msg = match (&opts.test, names.is_empty()) {
            (_, true) => {
                "the model declares no test: add `export const tcMain = test({ main, machines })`"
                    .to_string()
            }
            (Some(n), _) => format!("no test named `{n}`; tests: {}", names.join(", ")),
            (None, _) => format!(
                "the model has several tests; pick one with --test ({})",
                names.join(", ")
            ),
        };
        return error(opts.test.clone(), "tsp/test", msg, start);
    };
    let test_name = names[ti].to_string();
    // Code holds `Rc` values, so it can't cross threads: this copy builds the plan and
    // replays the bug, and each worker resolves its own.
    let code = match code::resolve(&lowered.program) {
        Ok(c) => c,
        Err(e) => return error(Some(test_name), "tsp/native", e, start),
    };
    let test = &code.tests[ti];
    // Built once and shared: for PCT it runs the estimate schedules.
    let plan = Plan::new(&code, test, opts);
    let plan = &plan;
    let total = opts.schedules.max(1);
    let next = AtomicUsize::new(0);
    // The lowest schedule index that found a bug, so the result doesn't depend on threads.
    let first_bug = AtomicUsize::new(usize::MAX);
    let workers = opts.workers.max(1);
    std::thread::scope(|s| {
        for _ in 0..workers {
            let worker = std::thread::Builder::new().stack_size(STACK);
            worker
                .spawn_scoped(s, || {
                    let code = code::resolve(&lowered.program).expect("resolved once already");
                    let test = &code.tests[ti];
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= total || i >= first_bug.load(Ordering::Relaxed) {
                            break;
                        }
                        let rt = plan.run(&code, test, opts.seed, i, false);
                        if rt.bug.is_some() {
                            first_bug.fetch_min(i, Ordering::Relaxed);
                        }
                    }
                })
                .expect("spawn a checking worker");
        }
    });
    let found = first_bug.load(Ordering::Relaxed);
    if found == usize::MAX {
        return CheckReport {
            status: Status::Pass,
            test_case: Some(test_name),
            schedules: total,
            duration_ms: start.elapsed().as_millis(),
            diagnostics: Vec::new(),
        };
    }
    // Replay the buggy schedule, recording its steps.
    let mut rt = plan.run(&code, test, opts.seed, found, true);
    let decisions = rt.decisions.take().unwrap_or_default();
    let bug = rt
        .bug
        .take()
        .expect("a replayed schedule finds its bug again");
    let loc = |sp: Option<crate::diag::TsSpan>| {
        sp.map(|sp| Location::from_span(&lowered.file, &lowered.index, sp))
    };
    let trace = rt
        .trace
        .take()
        .unwrap_or_default()
        .into_iter()
        .map(|s| TraceStep {
            kind: s.kind.to_string(),
            machine: s.machine,
            state: s.state,
            event: s.event,
            target: s.target,
            payload: s.payload,
            text: s.text,
            location: loc(s.span),
        })
        .collect();
    let mut bug = Bug {
        kind: bug.kind.to_string(),
        message: bug.message,
        // The machine's type, as Snap Pea reports it; the trace names the instance.
        machine: bug
            .machine
            .map(|m| m.split('(').next().unwrap_or_default().to_string()),
        state: bug.state,
        location: loc(bug.span),
        trace,
        confirmation: None,
    };
    if opts.confirm {
        let fair = plan.settings(found).kind == Kind::Random;
        bug.confirmation = Some(confirm::on_snappea(
            lowered, opts, &test_name, &decisions, fair, &bug,
        ));
    }
    CheckReport {
        status: Status::Bug(Box::new(bug)),
        test_case: Some(test_name),
        schedules: found + 1,
        duration_ms: start.elapsed().as_millis(),
        diagnostics: Vec::new(),
    }
}
