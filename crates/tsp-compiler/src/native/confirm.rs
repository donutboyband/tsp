//! Confirms a native bug on Snap Pea, the reference for semantics.
//!
//! The native engine replays its buggy schedule recording every decision (which machine
//! stepped, and how, and each `$` and `choose`). [`Follow`], a Snap Pea scheduling
//! strategy, then steers a Snap Pea run along that schedule. Snap Pea's steps are finer:
//! where a native step runs a whole handler, Snap Pea stops at each send and create, and
//! may dequeue an event at the end of one step and handle it in the next. So at each of its scheduling points `Follow`
//! runs the machine of the next native step, which must be at the kind of point where
//! that step starts (a send at a `Send` point, a dequeue at `Receive` or, if the machine
//! was idle, at `Stop`). Choices are handed out per machine
//! in order, since a machine makes them in the same order in both engines. If the two
//! runs ever disagree (a machine native stepped can't run in Snap Pea, or is at the wrong
//! kind of point), the schedule can't be followed, and the note says where.
//!
//! The decisions `Follow` made then replay through Snap Pea's own `Replay` strategy,
//! which reports the bug the usual way, and its kind, machine and message are compared
//! with the native bug's. A match is good evidence the bug is real: Snap Pea ran the
//! same interleaving and the same choices and failed the same way. A mismatch means the
//! engines disagree on something, which is a native bug unless shown otherwise.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use snappea::checker::engine::{Checker, CheckerOptions};
use snappea::checker::runtime::{Config, Runtime, SchedKind, Setup, StepBounds};
use snappea::checker::strategy::{OpInfo, ScheduleStep, ScheduleTrace, Strategy, StrategyKind};

use super::run::{Decision, StepKind};
use crate::check::{compile_p, run_snappea, Bug, CheckOptions, Confirmation, Status};
use crate::lower::Lowered;

/// Scheduling points `Follow` lets the last native machine run past the end of the
/// native schedule: a native step runs a whole handler, so a bug late in it shows in a
/// later Snap Pea step.
const MAX_EXTRA: usize = 256;

#[derive(Debug, Clone, Copy)]
enum Choice {
    Bool(bool),
    Int(usize),
}

/// Steers a Snap Pea run along a native schedule.
struct Follow {
    steps: Vec<(usize, StepKind)>,
    /// The next native step to match.
    next: usize,
    /// Each machine's choices, in order; the last queue is for choices made before any
    /// machine ran (a spec's start).
    choices: Vec<VecDeque<Choice>>,
    /// Each native machine's Snap Pea operation, once it exists.
    op_of: Vec<Option<u64>>,
    machine_of: HashMap<u64, usize>,
    /// Operation ids below this have been seen.
    seen: u64,
    /// Machines whose creation Snap Pea is making, in order: the next new operations.
    children: VecDeque<usize>,
    current: u64,
    extra: usize,
    /// Stop where the native schedule ends, rather than letting its last machine go on.
    stop_at_end: bool,
    fair: bool,
    trace: Vec<ScheduleStep>,
    error: Option<String>,
}

impl Follow {
    fn new(decisions: &[Decision], fair: bool, stop_at_end: bool) -> Follow {
        let mut n = 0;
        for d in decisions {
            if let Decision::Step { machine, kind } = d {
                n = n.max(machine + 1);
                if let StepKind::Create(c) = kind {
                    n = n.max(c + 1);
                }
            }
        }
        let mut choices = vec![VecDeque::new(); n + 1];
        let mut steps = Vec::new();
        for d in decisions {
            match *d {
                Decision::Step { machine, kind } => steps.push((machine, kind)),
                Decision::Bool { machine, value } => {
                    choices[machine.unwrap_or(n)].push_back(Choice::Bool(value))
                }
                Decision::Int { machine, value } => {
                    choices[machine.unwrap_or(n)].push_back(Choice::Int(value))
                }
            }
        }
        Follow {
            steps,
            next: 0,
            choices,
            op_of: vec![None; n],
            machine_of: HashMap::new(),
            seen: 0,
            // The test task creates the main machine, native machine 0.
            children: VecDeque::from([0]),
            current: 0,
            extra: 0,
            stop_at_end,
            fair,
            trace: Vec::new(),
            error: None,
        }
    }

    fn fail<T>(&mut self, why: String, placeholder: T) -> T {
        if self.error.is_none() {
            self.error = Some(why);
        }
        placeholder
    }

    fn pick(&mut self, ops: &[OpInfo]) -> Option<u64> {
        let find = |id: u64| ops.iter().find(|o| o.id == id && o.enabled).copied();
        // The test task: native has no such step.
        if find(0).is_some() {
            return Some(0);
        }
        let Some(&(m, kind)) = self.steps.get(self.next) else {
            if !ops.iter().any(|o| o.enabled) || self.stop_at_end {
                return None;
            }
            let last = self.steps.last().and_then(|&(m, _)| self.op_of[m]);
            if let Some(op) = last.filter(|&op| find(op).is_some()) {
                if self.extra < MAX_EXTRA {
                    self.extra += 1;
                    return Some(op);
                }
            }
            return self.fail(
                format!(
                    "Snap Pea's run went on past the end of the native schedule ({} steps) \
                     without failing",
                    self.steps.len()
                ),
                None,
            );
        };
        let Some(op) = self.op_of.get(m).copied().flatten() else {
            return self.fail(
                format!(
                    "native step {} runs machine {}, which Snap Pea hasn't created",
                    self.next,
                    m + 1
                ),
                None,
            );
        };
        let Some(info) = find(op) else {
            let at: Vec<String> = ops
                .iter()
                .map(|o| {
                    let who = self.machine_of.get(&o.id).map_or(0, |m| m + 1);
                    let state = if o.enabled { "ready" } else { "blocked" };
                    format!("{who} {state} at {:?}", o.kind)
                })
                .collect();
            return self.fail(
                format!(
                    "native step {} ({kind:?}) runs machine {}, which can't run there in \
                     Snap Pea (machines: {})",
                    self.next,
                    m + 1,
                    at.join(", ")
                ),
                None,
            );
        };
        match (kind, info.kind) {
            (StepKind::Send(t), SchedKind::Send) => {
                let to = self.op_of.get(t).copied().flatten();
                if info.receiver.is_some() && info.receiver != to {
                    let to = |op: Option<u64>| {
                        op.and_then(|op| self.machine_of.get(&op))
                            .map_or("?".to_string(), |m| (m + 1).to_string())
                    };
                    let snappea = to(info.receiver);
                    return self.fail(
                        format!(
                            "native step {} sends from machine {} to machine {}, but Snap \
                             Pea's next send from it goes to machine {snappea}",
                            self.next,
                            m + 1,
                            t + 1
                        ),
                        None,
                    );
                }
                self.next += 1
            }
            (StepKind::Start, SchedKind::Start)
            // A machine that went idle (`Stop`) dequeues and handles in one step when it
            // wakes; one that dequeued at the end of its last step stopped at `Receive`.
            | (StepKind::Dequeue, SchedKind::Receive | SchedKind::Default | SchedKind::Stop) => {
                self.next += 1
            }
            (StepKind::Create(c), SchedKind::Create) => {
                self.next += 1;
                self.children.push_back(c);
            }
            (k, at) => {
                return self.fail(
                    format!(
                        "native step {} is a {k:?} by machine {}, but Snap Pea has that \
                         machine at a {at:?} point",
                        self.next,
                        m + 1
                    ),
                    None,
                )
            }
        }
        Some(op)
    }

    fn choice(&mut self) -> Option<Choice> {
        let q = match self.machine_of.get(&self.current) {
            Some(&m) => m,
            None => self.choices.len() - 1,
        };
        self.choices[q].pop_front()
    }
}

impl Strategy for Follow {
    fn next_operation(&mut self, _current: u64, ops: &[OpInfo]) -> Option<u64> {
        if self.error.is_some() {
            return None;
        }
        // Operations come sorted by id, and a new one is a machine just created.
        let seen = self.seen;
        for o in ops.iter().filter(|o| o.id >= seen) {
            if o.id != 0 {
                let Some(m) = self.children.pop_front() else {
                    return self.fail(
                        format!(
                            "Snap Pea created a machine (operation {}) native didn't",
                            o.id
                        ),
                        None,
                    );
                };
                if let Some(slot) = self.op_of.get_mut(m) {
                    *slot = Some(o.id);
                }
                self.machine_of.insert(o.id, m);
            }
            self.seen = o.id + 1;
        }
        let pick = self.pick(ops);
        if let Some(id) = pick {
            self.trace.push(ScheduleStep::Operation(id));
            self.current = id;
        }
        pick
    }

    fn next_bool(&mut self, _max: i32) -> bool {
        match self.choice() {
            Some(Choice::Bool(b)) => {
                self.trace.push(ScheduleStep::Bool(b));
                b
            }
            other => self.fail(
                format!("Snap Pea made a `$` choice where native made {other:?}"),
                false,
            ),
        }
    }

    fn next_int(&mut self, max: i32) -> i32 {
        match self.choice() {
            Some(Choice::Int(i)) if (i as i64) < max.max(1) as i64 => {
                self.trace.push(ScheduleStep::Int(i as i32));
                i as i32
            }
            other => self.fail(
                format!("Snap Pea made a choice below {max} where native made {other:?}"),
                0,
            ),
        }
    }

    fn prepare_next_iteration(&mut self) -> bool {
        false
    }

    fn scheduled_steps(&self) -> usize {
        self.trace
            .iter()
            .filter(|s| matches!(s, ScheduleStep::Operation(_)))
            .count()
    }

    fn has_reached_max_steps(&self) -> bool {
        false
    }

    fn is_fair(&self) -> bool {
        self.fair
    }

    fn description(&self) -> String {
        "a native schedule".into()
    }

    fn replay_error(&self) -> Option<String> {
        self.error.clone()
    }

    fn diverged(&self) -> bool {
        self.error.is_some()
    }
}

/// Runs the native schedule `decisions` (fair if `fair`) on Snap Pea, and says whether it
/// fails there as `bug` does.
pub fn on_snappea(
    lowered: &Lowered,
    opts: &CheckOptions,
    test: &str,
    decisions: &[Decision],
    fair: bool,
    bug: &Bug,
) -> Confirmation {
    let no = |note: String| Confirmation {
        confirmed: false,
        note,
    };
    let analysis = match compile_p(lowered) {
        Ok(a) => a,
        Err(_) => return no("the model doesn't compile for Snap Pea".into()),
    };
    let prog = &analysis.program;
    let cases = prog.test_cases();
    let Some(tc) = cases.iter().find(|t| t.name == test) else {
        return no(format!("Snap Pea has no test `{test}`"));
    };
    let (module, Some(main)) = prog.test_case_module(tc) else {
        return no(format!("Snap Pea's test `{test}` has no main machine"));
    };
    // A liveness bug is about where the schedule ends: stop there, and have Snap Pea
    // treat the end as the step bound, so a spec still hot there fails.
    let liveness = bug.kind == "liveness";
    let steps = StepBounds::from_unfair(opts.max_steps.unwrap_or(super::MAX_STEPS));
    let config = Config {
        steps,
        ..Config::default()
    };
    let checker = Checker::new(prog);
    let mut follow = Follow::new(decisions, fair, liveness);
    {
        let setup = Setup {
            assignment: prog.test_case_assignment(tc),
            ..Setup::default()
        };
        let mut rt = Runtime::new(prog, &checker.code, module, &config, &mut follow, setup);
        rt.run_test(main, &tc.name);
    }
    if let Some(e) = follow.error {
        return no(format!("Snap Pea couldn't follow the schedule: {e}"));
    }
    let copts = CheckerOptions {
        iterations: 1,
        json_trace: false,
        strategy: StrategyKind::Replay,
        replay: Some(ScheduleTrace {
            is_fair: fair,
            steps: follow.trace,
            ..Default::default()
        }),
        replay_bound_at_end: liveness,
        steps,
        ..Default::default()
    };
    let r = run_snappea(lowered, &analysis, tc, &copts, 1, Instant::now());
    match &r.status {
        Status::Bug(b) if same_bug(b, bug) => Confirmation {
            confirmed: true,
            note: "Snap Pea fails the same way on the same schedule".into(),
        },
        Status::Bug(b) => no(format!(
            "Snap Pea finds a different bug on the same schedule: {} in {}: {} (native: {} \
             in {}: {})",
            b.kind,
            b.machine.as_deref().unwrap_or("?"),
            b.message,
            bug.kind,
            bug.machine.as_deref().unwrap_or("?"),
            bug.message
        )),
        Status::Pass => no("Snap Pea finds no bug on the same schedule".into()),
        Status::Error => no(format!(
            "Snap Pea couldn't replay the schedule: {}",
            r.diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
}

/// Whether Snap Pea's bug `theirs` is the native `ours`: the same kind, machine and
/// message, or the same runtime error, which Snap Pea reports as the .NET exception P
/// throws.
fn same_bug(theirs: &Bug, ours: &Bug) -> bool {
    if theirs.machine != ours.machine {
        return false;
    }
    if theirs.kind == ours.kind {
        return same_text(&theirs.message, &ours.message);
    }
    let exception = |name: &str| theirs.kind.ends_with(name);
    ours.kind == "error"
        && ((ours.message.contains("out of range") && exception("ArgumentOutOfRangeException"))
            || (ours.message.contains("not in the map") && exception("KeyNotFoundException")))
}

/// Whether two bug messages say the same, apart from source locations (Snap Pea puts the
/// assertion's `file.ts:line:col` in its message; native reports it separately).
fn same_text(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .filter(|w| !is_location(w))
            .map(String::from)
            .collect()
    };
    words(a) == words(b)
}

/// `path.ts:12:5`.
fn is_location(w: &str) -> bool {
    let mut parts = w.rsplitn(3, ':');
    let (Some(col), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    num(col) && num(line) && file.ends_with(".ts")
}
