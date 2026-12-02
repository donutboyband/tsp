//! A native checker: runs the lowered program directly, without P or Snap Pea.
//!
//! `code` resolves the [`crate::ir::Program`] into indexed code, `run` executes one
//! schedule of a test with a seeded random scheduler, and `check` here runs many schedules
//! (across worker threads) and replays the first buggy one to record its trace. Results use
//! the same [`CheckReport`] as the Snap Pea path, so reports print the same way.
//!
//! It is an experiment: Snap Pea stays the default checker and the reference for semantics.

pub mod code;
pub mod run;
pub mod value;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::check::{Bug, CheckOptions, CheckReport, Status, TraceStep};
use crate::diag::{Diagnostic, Location};
use crate::lower::Lowered;

/// Steps per schedule when `--max-steps` isn't given (Snap Pea's fair bound).
pub const MAX_STEPS: usize = 100_000;

/// The seed of schedule `i`: each schedule replays on its own from `(seed, i)`.
fn schedule_seed(seed: u32, i: usize) -> u64 {
    ((seed as u64) << 32) ^ (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn limits(opts: &CheckOptions) -> run::Limits {
    let max_steps = opts.max_steps.unwrap_or(MAX_STEPS);
    run::Limits {
        max_steps,
        temperature: (max_steps / 2).max(1),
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
    // Code holds `Rc` values, so each worker resolves its own copy.
    if let Err(e) = code::resolve(&lowered.program) {
        return error(Some(test_name), "tsp/native", e, start);
    }
    let lim = limits(opts);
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
                    let mut rt = run::Runtime::new(&code, schedule_seed(opts.seed, i), false);
                    rt.run(test, lim);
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
    let code = code::resolve(&lowered.program).expect("resolved once already");
    let mut rt = run::Runtime::new(&code, schedule_seed(opts.seed, found), true);
    rt.run(&code.tests[ti], lim);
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
