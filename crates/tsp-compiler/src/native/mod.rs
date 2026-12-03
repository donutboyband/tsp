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
pub mod memo;
pub mod run;
pub mod value;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::check::{Bug, CheckOptions, CheckReport, Status, Strategy, TraceStep, PCT_DEPTH};
use crate::diag::{Diagnostic, Location};
use crate::lower::Lowered;

/// Steps per schedule when `--max-steps` isn't given (Snap Pea's fair bound).
pub const MAX_STEPS: usize = 100_000;

/// The seed of schedule `i`: each schedule replays on its own from `(seed, i)`.
fn schedule_seed(seed: u32, i: usize) -> u64 {
    ((seed as u64) << 32) ^ (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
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

/// PCT depths: priority change points per schedule. `auto` cycles through a random
/// schedule, PCT at each of these depths and a POS schedule, and skews every schedule's
/// random choices (low for one round of the cycle, high for the next).
pub const PCT_DEPTHS: [usize; 2] = [10, 20];

/// Schedules in one round of `auto`'s cycle.
const AUTO_CYCLE: usize = PCT_DEPTHS.len() + 2;

impl Plan {
    pub fn new(code: &code::Code, test: &code::Test, opts: &CheckOptions) -> Plan {
        let max_steps = opts.max_steps.unwrap_or(MAX_STEPS);
        let fair = run::Limits {
            max_steps,
            temperature: (max_steps / 2).max(1),
        };
        let unfair = run::Limits {
            max_steps: (max_steps / 10).max(1),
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

    /// The PCT depth of schedule `i`, or `None` for a random schedule.
    pub fn depth(&self, i: usize) -> Option<usize> {
        match self.strategy {
            Strategy::Random => None,
            Strategy::Pct => Some(PCT_DEPTH),
            Strategy::Pos => None,
            Strategy::Auto => match i % AUTO_CYCLE {
                0 => None,
                k if k <= PCT_DEPTHS.len() => Some(PCT_DEPTHS[k - 1]),
                _ => None,
            },
        }
    }

    /// Whether schedule `i` is a POS schedule (when it isn't PCT).
    fn pos(&self, i: usize) -> bool {
        match self.strategy {
            Strategy::Pos => true,
            Strategy::Auto => i % AUTO_CYCLE == AUTO_CYCLE - 1,
            _ => false,
        }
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
        self.run_with(code, test, seed, i, self.depth(i), trace)
    }

    /// Runs schedule `i` with PCT at `depth`, or at random for `None`.
    pub fn run_with<'c>(
        &self,
        code: &'c code::Code,
        test: &code::Test,
        seed: u32,
        i: usize,
        depth: Option<usize>,
        trace: bool,
    ) -> run::Runtime<'c> {
        let mut rt = run::Runtime::new(code, schedule_seed(seed, i), trace);
        if self.strategy == Strategy::Auto {
            // Half the schedules lean low, half high, alternating with the depth cycle.
            let high = (i / AUTO_CYCLE) % 2 == 1;
            rt = rt.with_skew(high);
        }
        let (mut rt, lim) = match depth {
            Some(d) => (rt.with_pct(d, self.length), self.unfair),
            // POS can starve a machine whose action races with nothing: unfair.
            None if self.pos(i) => (rt.with_pos(), self.unfair),
            None => (rt, self.fair),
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

pub fn check(lowered: &Lowered, opts: &CheckOptions) -> CheckReport {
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
            s.spawn(|| {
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
            });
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
    CheckReport {
        status: Status::Bug(Box::new(Bug {
            kind: bug.kind.to_string(),
            message: bug.message,
            // The machine's type, as Snap Pea reports it; the trace names the instance.
            machine: bug
                .machine
                .map(|m| m.split('(').next().unwrap_or_default().to_string()),
            state: bug.state,
            location: loc(bug.span),
            trace,
        })),
        test_case: Some(test_name),
        schedules: found + 1,
        duration_ms: start.elapsed().as_millis(),
        diagnostics: Vec::new(),
    }
}
