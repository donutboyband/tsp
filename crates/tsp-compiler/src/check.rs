//! Checking options and reports, shared by the CLI and the engine ([`crate::native`]).

use serde_json::Value;

use crate::diag::{Diagnostic, Location};
use crate::lower::Lowered;

#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// The test case; `None` picks the only one, or fails if there are several.
    pub test: Option<String>,
    pub schedules: usize,
    pub max_steps: Option<usize>,
    pub seed: u32,
    pub workers: usize,
    pub strategy: Strategy,
    /// Priority change points per PCT schedule (`pct`), and the base of `auto`'s PCT
    /// depths (one, two and three times it).
    pub pct_depth: usize,
}

/// How schedules are chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// Rounds of random and PCT schedules at several depths, with skewed choices
    /// (see `native::check`). It finds the P tutorials' bugs that random sampling misses.
    #[default]
    Auto,
    /// Independent random schedules.
    Random,
    /// PCT: random machine priorities with `pct_depth` (default [`PCT_DEPTH`]) priority
    /// change points per schedule, which reaches deep orderings far more often than random.
    Pct,
    /// POS (partial order sampling): random priorities per pending action, redrawn for
    /// the actions that race with the one that ran.
    Pos,
}

/// Priority change points per PCT schedule, unless `--pct-depth` says otherwise.
pub const PCT_DEPTH: usize = 10;

impl std::str::FromStr for Strategy {
    type Err = String;
    fn from_str(s: &str) -> Result<Strategy, String> {
        match s {
            "auto" => Ok(Strategy::Auto),
            "random" => Ok(Strategy::Random),
            "pct" => Ok(Strategy::Pct),
            "pos" => Ok(Strategy::Pos),
            other => Err(format!(
                "unknown strategy `{other}`: use auto, random, pct or pos"
            )),
        }
    }
}

impl Default for CheckOptions {
    fn default() -> Self {
        CheckOptions {
            test: None,
            schedules: 1000,
            max_steps: None,
            seed: 0,
            workers: 1,
            strategy: Strategy::Auto,
            pct_depth: PCT_DEPTH,
        }
    }
}

/// One step of a failing schedule, in TS terms.
#[derive(Debug, Clone)]
pub struct TraceStep {
    /// `create`, `send`, `dequeue`, `raise`, `announce`, `enter`, `exit`, `monitor`, `bug`, …
    pub kind: String,
    /// The machine or spec instance, e.g. `Application(4)`.
    pub machine: Option<String>,
    pub state: Option<String>,
    pub event: Option<String>,
    pub target: Option<String>,
    pub payload: Option<Value>,
    /// The checker's own log line, with P names cleaned up.
    pub text: String,
    pub location: Option<Location>,
}

#[derive(Debug, Clone)]
pub struct Bug {
    /// `assertion`, `unhandled-event`, `liveness`, `deadlock`, …
    pub kind: String,
    pub message: String,
    pub machine: Option<String>,
    pub state: Option<String>,
    pub location: Option<Location>,
    pub trace: Vec<TraceStep>,
}

#[derive(Debug, Clone)]
pub enum Status {
    Pass,
    Bug(Box<Bug>),
    /// The model doesn't compile or can't run.
    Error,
}

#[derive(Debug, Clone)]
pub struct CheckReport {
    pub status: Status,
    pub test_case: Option<String>,
    pub schedules: usize,
    pub duration_ms: u128,
    pub diagnostics: Vec<Diagnostic>,
}

/// The P file name used for generated source, so P locations are recognizable.
pub fn p_file_name(ts_file: &str) -> String {
    format!("{ts_file}.p")
}

/// Checks `opts.test`, or every test in the model when it is `None`.
pub fn check_all(lowered: &Lowered, opts: &CheckOptions) -> Vec<CheckReport> {
    crate::native::check_all(lowered, opts)
}

/// Checks `opts.test`, or the model's only test.
pub fn check(lowered: &Lowered, opts: &CheckOptions) -> CheckReport {
    crate::native::check(lowered, opts)
}
