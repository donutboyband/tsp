//! Runs Snap Pea on lowered P and maps the results back to TS locations.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;
use snappea::checker::engine::{Checker, CheckerOptions, WorkerPool};
use snappea::checker::strategy::StrategyKind;

use crate::diag::{Diagnostic, Location, TsSpan};
use crate::lower::{Lowered, INIT_STATE, SITE_MARKER};

#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// The test case; `None` picks the only one, or fails if there are several.
    pub test: Option<String>,
    pub schedules: usize,
    pub max_steps: Option<usize>,
    pub seed: u32,
    pub workers: usize,
    pub strategy: Strategy,
    pub engine: Engine,
    /// With the native engine: replay a bug it finds on Snap Pea, to confirm it
    /// ([`Bug::confirmation`]).
    pub confirm: bool,
}

/// Which checker runs the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    /// Snap Pea, on the generated P.
    #[default]
    Snappea,
    /// The experimental native engine ([`crate::native`]), on the IR.
    Native,
}

impl std::str::FromStr for Engine {
    type Err = String;
    fn from_str(s: &str) -> Result<Engine, String> {
        match s {
            "snappea" => Ok(Engine::Snappea),
            "native" => Ok(Engine::Native),
            other => Err(format!("unknown engine `{other}`: use snappea or native")),
        }
    }
}

/// How schedules are chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// Snap Pea's default portfolio (exhaustive search where it can finish, then guided
    /// sampling). It finds the P tutorials' bugs that random sampling misses.
    #[default]
    Auto,
    /// Independent random schedules.
    Random,
    /// PCT: random machine priorities with [`PCT_DEPTH`] priority change points per
    /// schedule, which reaches deep orderings far more often than random.
    Pct,
    /// POS (partial order sampling): random priorities per pending action, redrawn for
    /// the actions that race with the one that ran.
    Pos,
}

/// Priority change points per PCT schedule.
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
            engine: Engine::Snappea,
            confirm: false,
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
    /// For a native bug checked with [`CheckOptions::confirm`]: what Snap Pea made of
    /// the same schedule.
    pub confirmation: Option<Confirmation>,
}

/// Snap Pea's verdict on a schedule the native engine found a bug in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    /// Snap Pea found the same bug (kind, spec or machine, and message) in it.
    pub confirmed: bool,
    /// What Snap Pea found, or why the schedule couldn't be followed.
    pub note: String,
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

impl CheckReport {
    fn error(
        test_case: Option<String>,
        diagnostics: Vec<Diagnostic>,
        start: Instant,
    ) -> CheckReport {
        CheckReport {
            status: Status::Error,
            test_case,
            schedules: 0,
            duration_ms: start.elapsed().as_millis(),
            diagnostics,
        }
    }
}

/// The P file name used for generated source, so P locations are recognizable.
pub fn p_file_name(ts_file: &str) -> String {
    format!("{ts_file}.p")
}

/// Compiles the generated P with snappea's `sema`. An error here is a tsp bug or a model
/// error tsp doesn't catch yet; it is reported at the TS location the P line came from.
pub fn compile_p(lowered: &Lowered) -> Result<snappea::sema::Analysis, Vec<Diagnostic>> {
    let mut sm = snappea::syntax::SourceMap::new();
    let pname = p_file_name(&lowered.file);
    sm.add(&pname, &lowered.p_source);
    let p_index = crate::diag::LineIndex::new(&lowered.p_source);
    snappea::sema::compile(&sm, &snappea::sema::Options::default()).map_err(|e| {
        let to_diag = |span: Option<snappea::syntax::Span>,
                       message: String,
                       help: Option<String>| {
            let ts = span.and_then(|s| lowered.span_of_p_line(p_index.line_col(s.start).line));
            Diagnostic {
                severity: crate::diag::Severity::Error,
                code: "tsp/p-compile",
                message: clean(&message),
                help: help.or_else(|| Some("rerun with --emit-p to see the generated P".into())),
                span: ts,
            }
        };
        match e {
            snappea::sema::CompileError::Parse { message, span, .. } => {
                vec![to_diag(
                    Some(span),
                    format!("generated P doesn't parse (a tsp bug): {message}"),
                    None,
                )]
            }
            snappea::sema::CompileError::NotSupported { keyword, .. } => {
                vec![to_diag(
                    None,
                    format!("generated P uses unsupported `{keyword}`"),
                    None,
                )]
            }
            snappea::sema::CompileError::Analysis(a) => a
                .thrown
                .iter()
                .chain(a.collected.iter())
                .map(|d| to_diag(d.span, d.message.clone(), d.help.clone()))
                .collect(),
        }
    })
}

/// Checks `opts.test`, or every test in the model when it is `None`.
pub fn check_all(lowered: &Lowered, opts: &CheckOptions) -> Vec<CheckReport> {
    if opts.engine == Engine::Native {
        return crate::native::check_all(lowered, opts);
    }
    if opts.test.is_some() || lowered.tests.len() <= 1 {
        return vec![check(lowered, opts)];
    }
    lowered
        .tests
        .iter()
        .map(|(name, _)| {
            check(
                lowered,
                &CheckOptions {
                    test: Some(name.clone()),
                    ..opts.clone()
                },
            )
        })
        .collect()
}

pub fn check(lowered: &Lowered, opts: &CheckOptions) -> CheckReport {
    if opts.engine == Engine::Native {
        return crate::native::check(lowered, opts);
    }
    let start = Instant::now();
    let analysis = match compile_p(lowered) {
        Ok(a) => a,
        Err(d) => return CheckReport::error(opts.test.clone(), d, start),
    };
    let cases = analysis.program.test_cases();
    let tc = match &opts.test {
        Some(name) => cases.iter().find(|t| t.name == *name),
        None if cases.len() == 1 => cases.first(),
        None => None,
    };
    let Some(tc) = tc else {
        let names: Vec<&str> = cases.iter().map(|t| t.name.as_str()).collect();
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
        return CheckReport::error(
            opts.test.clone(),
            vec![Diagnostic::bare("tsp/test", msg)],
            start,
        );
    };
    let mut copts = CheckerOptions {
        iterations: opts.schedules,
        seed: opts.seed,
        json_trace: true,
        strategy: match opts.strategy {
            Strategy::Auto => StrategyKind::Auto,
            Strategy::Random => StrategyKind::Random,
            Strategy::Pct => StrategyKind::Pct,
            Strategy::Pos => StrategyKind::Pos,
        },
        strategy_bound: if opts.strategy == Strategy::Pct {
            PCT_DEPTH
        } else {
            0
        },
        ..Default::default()
    };
    if let Some(n) = opts.max_steps {
        copts.steps = snappea::checker::runtime::StepBounds::from_unfair(n);
    }
    run_snappea(lowered, &analysis, tc, &copts, opts.workers, start)
}

/// Runs Snap Pea on test `tc` with `copts`, and reports in TS terms.
pub(crate) fn run_snappea(
    lowered: &Lowered,
    analysis: &snappea::sema::Analysis,
    tc: &snappea::sema::TestCase,
    copts: &CheckerOptions,
    workers: usize,
    start: Instant,
) -> CheckReport {
    let workers = workers.max(1);
    let pool = WorkerPool::new(workers);
    let checker = Checker::new(&analysis.program);
    let mut sink = Vec::<String>::new();
    if let Err(e) = checker.announce(tc, copts, &mut sink) {
        return CheckReport::error(
            Some(tc.name.clone()),
            vec![Diagnostic::bare("tsp/checker", e)],
            start,
        );
    }
    let parts = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|i| {
                let (prog, tc, copts, pool) = (&analysis.program, tc, copts, &pool);
                s.spawn(move || {
                    Checker::new(prog).explore(tc, copts, pool, i, &mut Vec::<String>::new())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("checker worker panicked"))
            .collect::<Vec<_>>()
    });
    let mut explorations = Vec::new();
    for p in parts {
        match p {
            Ok(x) => explorations.push(x),
            Err(e) => {
                return CheckReport::error(
                    Some(tc.name.clone()),
                    vec![Diagnostic::bare("tsp/checker", e)],
                    start,
                )
            }
        }
    }
    let result = checker.finish(tc, copts, explorations);
    let r = &result.report;
    let schedules = r.explored_fair_schedules + r.explored_unfair_schedules;
    let status = if r.num_bugs == 0 {
        Status::Pass
    } else {
        Status::Bug(Box::new(bug(lowered, &result)))
    };
    CheckReport {
        status,
        test_case: Some(tc.name.clone()),
        schedules,
        duration_ms: start.elapsed().as_millis(),
        diagnostics: Vec::new(),
    }
}

/// Removes P-only noise from checker text (`PImplementation.` prefixes).
fn clean(s: &str) -> String {
    s.replace("PImplementation.", "")
}

/// Rewrites every `model.ts.p:L:C` in checker text to the TS location it came from, so a
/// generated-P location never reaches the user.
fn remap_text(lowered: &Lowered, s: &str) -> String {
    let pfile = p_file_name(&lowered.file);
    let s = clean(s);
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find(&pfile) {
        out.push_str(&rest[..i]);
        let after = &rest[i + pfile.len()..];
        // `:line:col`
        let digits = |t: &str| t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
        let parsed = after.strip_prefix(':').and_then(|a| {
            let n = digits(a);
            let line: u32 = a[..n].parse().ok()?;
            let b = a[n..].strip_prefix(':')?;
            let m = digits(b);
            let _col: u32 = b[..m].parse().ok()?;
            Some((line, 1 + n + 1 + m))
        });
        match parsed {
            Some((line, len)) => {
                match lowered.span_of_p_line(line) {
                    Some(sp) => out.push_str(&ts_loc(lowered, sp).to_string()),
                    None => out.push_str(&lowered.file),
                }
                rest = &after[len..];
            }
            None => {
                out.push_str(&lowered.file);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Payloads print enums as integers; decode them to member names using the payload type.
fn decode(lowered: &Lowered, v: &Value, ty: &crate::ty::Ty) -> Value {
    use crate::ty::Ty;
    match (ty, v) {
        (Ty::Enum(en), Value::Number(n)) => {
            let members = lowered
                .enums
                .iter()
                .find(|(name, _)| name == en)
                .map(|(_, m)| m.as_slice())
                .unwrap_or(&[]);
            n.as_u64()
                .and_then(|i| members.get(i as usize))
                .map(|m| Value::String(m.clone()))
                .unwrap_or_else(|| v.clone())
        }
        (Ty::Tuple(fields), Value::Object(obj)) => Value::Object(
            obj.iter()
                .map(|(k, x)| {
                    let t = fields.iter().find(|(f, _)| f == k).map(|(_, t)| t);
                    (
                        k.clone(),
                        t.map(|t| decode(lowered, x, t))
                            .unwrap_or_else(|| x.clone()),
                    )
                })
                .collect(),
        ),
        (Ty::Seq(t) | Ty::Set(t), Value::Array(xs)) => {
            Value::Array(xs.iter().map(|x| decode(lowered, x, t)).collect())
        }
        _ => v.clone(),
    }
}

fn ts_loc(lowered: &Lowered, span: crate::diag::TsSpan) -> Location {
    Location::from_span(&lowered.file, &lowered.index, span)
}

/// `Application(4)` → `Application`
fn machine_type(id: &str) -> &str {
    id.split('(').next().unwrap_or(id)
}

fn bug(lowered: &Lowered, result: &snappea::checker::engine::CheckResult) -> Bug {
    let r = &result.report;
    let message = remap_text(
        lowered,
        r.bug_reports.first().map(String::as_str).unwrap_or("bug"),
    );
    let id = r.bug_identities.first().cloned().flatten();
    let (kind, machine, state, mut location) = match &id {
        Some(id) => {
            let loc = id
                .line
                .and_then(|l| lowered.span_of_p_line(l))
                .map(|s| ts_loc(lowered, s));
            (
                id.kind.clone(),
                Some(id.machine.clone()),
                Some(id.state.clone()),
                loc,
            )
        }
        None => ("bug".to_string(), None, None, None),
    };
    // Fall back to the state's declaration.
    if location.is_none() {
        if let (Some(m), Some(s)) = (&machine, &state) {
            location = lowered
                .states
                .get(&(m.clone(), s.clone()))
                .map(|sp| ts_loc(lowered, *sp));
        }
    }
    let mut trace = result
        .json_trace
        .as_deref()
        .map(|t| trace(lowered, t))
        .unwrap_or_default();
    if let Some(last) = trace.iter_mut().rev().find(|s| s.kind == "bug") {
        last.location = location.clone();
        last.text = message.clone();
    }
    Bug {
        kind,
        message,
        machine,
        state: state.filter(|s| s != INIT_STATE),
        location,
        trace,
        confirmation: None,
    }
}

/// Converts snappea's `.trace.json` into TS-level steps.
fn trace(lowered: &Lowered, json: &str) -> Vec<TraceStep> {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut steps = Vec::new();
    // The exact call named by the site marker just before a send/raise/announce.
    let mut next_site: Option<TsSpan> = None;
    // Each machine's current state. Announce entries don't carry one.
    let mut current: HashMap<String, String> = HashMap::new();
    for e in entries {
        let ty = e["type"].as_str().unwrap_or("");
        let d = &e["details"];
        if ty == "Print" {
            if let Some(id) = d["log"].as_str().and_then(|l| l.strip_prefix(SITE_MARKER)) {
                next_site = id
                    .parse()
                    .ok()
                    .and_then(|i: u32| lowered.site_ids.get(&i).copied());
                continue;
            }
        }
        let s = |k: &str| d[k].as_str().map(clean);
        let machine = if ty.starts_with("Monitor") || ty == "CreateMonitor" {
            s("monitor")
        } else {
            s("id").or_else(|| s("sender"))
        };
        let mut state = s("state").or_else(|| s("endState"));
        if let (Some(m), Some(st)) = (&machine, &state) {
            current.insert(m.clone(), st.clone());
        }
        if ty == "Announce" {
            state = machine.as_ref().and_then(|m| current.get(m).cloned());
        }
        if state.as_deref() == Some(INIT_STATE) {
            continue; // the hidden init state
        }
        // A spec's hidden init state leaving for the declared initial state.
        if ty == "MonitorRaiseEvent" && d["event"].as_str() == Some("GotoStateEvent") {
            continue;
        }
        let kind = match ty {
            "CreateStateMachine" | "CreateMonitor" => "create",
            "SendEvent" => "send",
            "DequeueEvent" => "dequeue",
            "RaiseEvent" => "raise",
            "Announce" => "announce",
            "StateTransition" | "MonitorStateTransition"
                if d["isEntry"].as_bool() == Some(true) =>
            {
                "enter"
            }
            "StateTransition" | "MonitorStateTransition" => continue, // exits add noise
            "GotoState" => continue,
            "MonitorProcessEvent" => "monitor",
            "ReceiveEvent" | "WaitToReceive" => "receive",
            "AssertionFailure" | "Bug" | "Error" | "UnhandledEvent" => "bug",
            "Halt" => "halt",
            "StrategyDescription" | "TestingProcessStart" => continue,
            // An unhandled event logs three steps; the bug step that follows says it all.
            "PopStateUnhandledEvent" | "ExceptionThrown" => continue,
            _ => "other",
        };
        let event = s("event");
        let payload = match &d["payload"] {
            Value::Null => None,
            Value::String(p) if p == "null" => None,
            v => Some(
                match event.as_ref().and_then(|ev| lowered.payloads.get(ev)) {
                    Some(t) => decode(lowered, v, t),
                    None => v.clone(),
                },
            ),
        };
        let key = |m: &String, st: &String| (machine_type(m).to_string(), st.clone());
        let location = match (&machine, &state, kind) {
            (Some(m), Some(st), "enter") => lowered
                .states
                .get(&key(m, st))
                .map(|sp| ts_loc(lowered, *sp)),
            // The `ctx.send(...)` call. When a state has several for one event, a marker named it above.
            (_, _, "send" | "raise" | "announce") if next_site.is_some() => {
                next_site.take().map(|sp| ts_loc(lowered, sp))
            }
            (Some(m), Some(st), "send" | "raise" | "announce") => event
                .as_ref()
                .and_then(|ev| {
                    let (mt, st) = key(m, st);
                    lowered
                        .sites
                        .get(&(mt, st, kind.to_string(), ev.clone()))
                        .and_then(|v| v.first())
                })
                .map(|sp| ts_loc(lowered, *sp)),
            // The `on:` handler that handled it.
            (Some(m), Some(st), "dequeue" | "monitor") => event
                .as_ref()
                .and_then(|ev| {
                    let (mt, st) = key(m, st);
                    lowered.handlers.get(&(mt, st, ev.clone()))
                })
                .map(|sp| ts_loc(lowered, *sp)),
            (Some(m), _, "create") => lowered
                .machines
                .get(machine_type(m))
                .map(|sp| ts_loc(lowered, *sp)),
            _ => None,
        };
        steps.push(TraceStep {
            kind: kind.to_string(),
            machine,
            state,
            event,
            target: s("target"),
            payload,
            text: remap_text(
                lowered,
                d["log"]
                    .as_str()
                    .or_else(|| d["error"].as_str())
                    .unwrap_or(ty),
            ),
            location,
        });
    }
    steps
}
