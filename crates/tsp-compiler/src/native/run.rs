//! Runs one schedule of a test: machines with event queues, spec monitors, and a random
//! scheduler.
//!
//! A step runs one machine until its next scheduling point, as in P. A machine handles
//! one dequeued event per step (with any events it raises and the states it enters); each
//! `send` or `create` it makes is a scheduling point, so they wait in its outbox and take
//! one later step each. As in P, the specs see a send a step before it is queued,
//! when the machine reaches it. An `announce` is not a scheduling point: the specs see it
//! in the same step as whatever came before it.

use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::Value as Json;

use super::code::{Body, Code, Handler, Ix, Piece, Test};
use super::value::{display, Value};
use crate::diag::TsSpan;
use crate::ir::BinOp;
use crate::lower::INIT_STATE;
use crate::ty::Ty;

/// SplitMix64: small, fast and good enough to pick schedules.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n` (n > 0).
    pub(super) fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 11) % n as u64) as usize
    }
}

#[derive(Debug, Clone)]
pub(super) struct Ev {
    id: Ix,
    payload: Value,
}

/// Something a machine did that others can see, delivered at its next step. A machine
/// runs each handler at once, so this queue keeps its effects in order: nothing it did
/// later can be seen before what it did earlier.
enum Action {
    Send {
        target: u32,
        ev: Ev,
        state: Ix,
        span: Option<TsSpan>,
    },
    Announce {
        ev: Ev,
        state: Ix,
        span: Option<TsSpan>,
    },
    /// A machine it created starts running.
    Create(u32),
}

/// A handler stopped in a `receive`: its body, its frame, and which wait it is in.
struct Recv<'c> {
    body: &'c Body,
    frame: Vec<Value>,
    wait: Ix,
}

struct Mach<'c> {
    decl: Ix,
    state: Ix,
    vars: Vec<Value>,
    queue: VecDeque<Ev>,
    /// Its actions not yet seen by others, one per step.
    outbox: VecDeque<Action>,
    /// Whether the specs have seen the send at the front of `outbox` (see [`Runtime::step`]).
    shown: bool,
    /// Its creation was delivered: it may run.
    born: bool,
    /// Whether its queue holds an event it can take now; `None` once the queue or its
    /// state changed.
    ready: std::cell::Cell<Option<bool>>,
    /// Not started yet: the payload of its start state's entry.
    start: Option<Value>,
    halted: bool,
    /// A handler waiting in a `receive`: until one of its events arrives, the machine
    /// takes nothing else.
    recv: Option<Recv<'c>>,
}

struct Mon {
    decl: Ix,
    state: Ix,
    vars: Vec<Value>,
    /// Steps spent in hot states since the last cold one.
    temperature: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Actor {
    Machine(usize),
    Monitor(usize),
    /// A module-level function: no vars, no machine.
    Pure,
}

/// A bug found in a schedule.
#[derive(Debug, Clone)]
pub struct Found {
    /// `assertion`, `unhandled-event`, `liveness` or `error`.
    pub kind: &'static str,
    pub message: String,
    pub machine: Option<String>,
    pub state: Option<String>,
    pub span: Option<TsSpan>,
}

/// One step of a recorded schedule.
#[derive(Debug, Clone)]
pub struct Step {
    pub kind: &'static str,
    pub machine: Option<String>,
    pub state: Option<String>,
    pub event: Option<String>,
    pub target: Option<String>,
    pub payload: Option<Json>,
    pub text: String,
    pub span: Option<TsSpan>,
}

/// PCT (probabilistic concurrency testing): machines get random priorities, the highest
/// enabled one runs, and at `depth` random steps the running machine drops to the lowest
/// priority. A bug that needs `depth` ordering constraints is found with probability at
/// least 1/(n·k^depth), for n machines and k steps, far better than random for deep bugs.
struct Pct {
    /// Machines, highest priority first.
    order: Vec<usize>,
    /// Steps at which the running machine's priority drops, sorted.
    change: Vec<usize>,
}

impl Pct {
    /// `depth` change points among the first `length` steps.
    fn new(rng: &mut Rng, depth: usize, length: usize) -> Pct {
        let mut change = Vec::with_capacity(depth);
        if length > 0 {
            while change.len() < depth.min(length) {
                let p = rng.below(length);
                if !change.contains(&p) {
                    change.push(p);
                }
            }
        }
        change.sort_unstable();
        Pct {
            order: Vec::new(),
            change,
        }
    }

    fn pick(&mut self, rng: &mut Rng, machines: usize, enabled: &[usize], step: usize) -> usize {
        // New machines take a random place below the first.
        for m in self.order.len()..machines {
            if self.order.is_empty() {
                self.order.push(m);
            } else {
                let i = rng.below(self.order.len()) + 1;
                self.order.insert(i, m);
            }
        }
        let is_enabled = |m: &usize| enabled.binary_search(m).is_ok();
        if let Ok(i) = self.change.binary_search(&step) {
            if enabled.len() == 1 {
                // Nothing to reorder: try the next step instead.
                self.change.remove(i);
                let mut p = step + 1;
                while self.change.binary_search(&p).is_ok() {
                    p += 1;
                }
                let j = self.change.binary_search(&p).unwrap_err();
                self.change.insert(j, p);
            } else if let Some(i) = self.order.iter().position(is_enabled) {
                let m = self.order.remove(i);
                self.order.push(m);
            }
        }
        *self
            .order
            .iter()
            .find(|m| is_enabled(m))
            .expect("an enabled machine")
    }
}

/// How a schedule skews its random choices (`$` and `choose`): toward their low or high
/// values, so some schedules are full of faults and others free of them.
#[derive(Debug, Clone, Copy)]
pub struct Skew {
    pub high: bool,
    /// A skewed bool takes the unlikely value once in `odds`.
    pub odds: usize,
    /// A skewed int is the even draw raised to this power (or mirrored for high).
    pub power: i32,
}

/// POS (partial order sampling): every machine's next action has a random priority and
/// the highest enabled one runs. After it runs, it and the actions that race with it
/// (other actions on the same machine's queue) draw new priorities; the rest keep
/// theirs. Racing actions are then ordered at random each time, while independent ones
/// don't reshuffle the schedule, so different orders of conflicting steps come up far
/// more evenly than under a random walk.
struct Pos {
    prio: Vec<u64>,
}

impl Pos {
    fn pick(&mut self, rng: &mut Rng, machines: usize, enabled: &[usize]) -> usize {
        while self.prio.len() < machines {
            self.prio.push(rng.next());
        }
        *enabled
            .iter()
            .max_by_key(|&&m| self.prio[m])
            .expect("an enabled machine")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Steps per schedule.
    pub max_steps: usize,
    /// Steps a spec may stay hot before it's a liveness bug.
    pub temperature: usize,
}

/// A bug was found (it is in `Runtime::bug`).
pub(super) struct Stop;

pub(super) type R<T> = Result<T, Stop>;

pub(super) enum Trans {
    Goto(Ix),
    Raise(Ev),
    Halt,
}

pub(super) enum Flow {
    Next,
    Break,
    Continue,
    Return(Value),
    Leave(Trans),
    /// Continue at a block of the handler (after a `receive`).
    Jump(Ix),
    /// Stop the handler in a `receive`, waiting for one of `Body::suspends[i]`.
    Suspend(Ix),
}

/// A step along an assignment's path.
pub(super) enum PathStep {
    Field(Ix),
    Seq(Value),
    Map(Value),
}

pub struct Runtime<'c> {
    pub(super) code: &'c Code,
    machines: Vec<Mach<'c>>,
    monitors: Vec<Mon>,
    rng: Rng,
    /// Records the schedule's steps, when replaying it for a report.
    pub trace: Option<Vec<Step>>,
    pub bug: Option<Found>,
    pub steps: usize,
    enabled: Vec<usize>,
    pct: Option<Pct>,
    pos: Option<Pos>,
    /// Whether each machine can run, kept up to date for the machines in `dirty`.
    can_run: Vec<bool>,
    /// Machines whose `can_run` may have changed: the one that ran, an event's target, a
    /// new or started machine.
    dirty: Vec<usize>,
    /// Spare frames, to run handlers and functions without allocating.
    frames: Vec<Vec<Value>>,
    /// Skews every random choice toward its low (`false`) or high (`true`) values.
    skew: Option<Skew>,
    /// Cached calls to pure module functions.
    pub(super) memo: super::memo::Memo,
    /// Bodies running, one inside another (a handler, then the functions it calls).
    depth: u32,
    /// Work done in the current step, and the actor taking it.
    work: u32,
    stepping: Actor,
}

/// Bodies running one inside another before the engine stops the recursion.
const MAX_DEPTH: u32 = 1_000;

/// Work one step may do before the engine stops it as endless: a step that never reaches
/// a scheduling point would hang the checker, and one that grows a collection as it goes
/// would use up memory. A unit is a loop iteration, a call, a transition or a send,
/// announce or create.
pub const MAX_WORK: u32 = 1_000_000;

impl<'c> Runtime<'c> {
    pub fn new(code: &'c Code, seed: u64, trace: bool) -> Runtime<'c> {
        Runtime {
            code,
            machines: Vec::new(),
            monitors: Vec::new(),
            rng: Rng::new(seed),
            trace: trace.then(Vec::new),
            bug: None,
            steps: 0,
            enabled: Vec::new(),
            pct: None,
            pos: None,
            frames: Vec::new(),
            can_run: Vec::new(),
            dirty: Vec::new(),
            skew: None,
            memo: Default::default(),
            depth: 0,
            work: 0,
            stepping: Actor::Pure,
        }
    }

    /// Schedules with PCT instead of uniformly at random: `depth` priority change points
    /// among the first `length` steps.
    /// Skews this schedule's random choices: toward the low
    /// values of every `choose(n)` and `true` for `$`, or the reverse. Every value stays
    /// possible, but a schedule can be full of injected faults or free of them, and a
    /// timer can go a long time without firing.
    pub fn with_skew(mut self, skew: Skew) -> Self {
        self.skew = Some(skew);
        self
    }

    /// A random bool, skewed if the schedule is: a low skew makes it `false` once in
    /// `odds`, a high one `true` once in `odds`.
    pub(super) fn choose_bool(&mut self) -> bool {
        match self.skew {
            None => self.rng.below(2) == 1,
            Some(s) if s.high => self.rng.below(s.odds) == 0,
            Some(s) => self.rng.below(s.odds) != 0,
        }
    }

    /// A random number below `n`, skewed if the schedule is (to the fourth power, half
    /// of the draws land in the lowest or highest 6%).
    fn choose_below(&mut self, n: usize) -> usize {
        let even = self.rng.below(n);
        let Some(s) = self.skew.filter(|_| n >= 2) else {
            return even;
        };
        let u = (even as f64 + 0.5) / n as f64;
        let v = if s.high {
            1.0 - (1.0 - u).powi(s.power)
        } else {
            u.powi(s.power)
        };
        ((v * n as f64) as usize).min(n - 1)
    }

    pub fn with_pos(mut self) -> Self {
        self.pos = Some(Pos { prio: Vec::new() });
        self
    }

    /// The machine whose queue `m`'s next step acts on: the target of a send it is about
    /// to make seen, a machine it created starting, or its own queue. `None` for an
    /// announce, which only specs see.
    fn next_target(&self, m: usize) -> Option<usize> {
        match self.machines[m].outbox.front() {
            Some(Action::Send { target, .. }) => Some(*target as usize - 1),
            Some(Action::Create(id)) => Some(*id as usize - 1),
            Some(Action::Announce { .. }) => None,
            None => Some(m),
        }
    }

    pub fn with_pct(mut self, depth: usize, length: usize) -> Self {
        self.pct = Some(Pct::new(&mut self.rng, depth, length));
        self
    }

    // ---- names -----------------------------------------------------------------------

    fn machine_name(&self, id: u32) -> String {
        match self.machines.get(id as usize - 1) {
            Some(m) => format!("{}({id})", self.code.machines[m.decl as usize].name),
            None => format!("machine({id})"),
        }
    }

    fn actor_name(&self, a: Actor) -> Option<String> {
        match a {
            Actor::Machine(m) => Some(self.machine_name(m as u32 + 1)),
            Actor::Monitor(i) => Some(
                self.code.machines[self.monitors[i].decl as usize]
                    .name
                    .clone(),
            ),
            Actor::Pure => None,
        }
    }

    pub(super) fn state_of(&self, a: Actor) -> Option<(Ix, Ix)> {
        match a {
            Actor::Machine(m) => Some((self.machines[m].decl, self.machines[m].state)),
            Actor::Monitor(i) => Some((self.monitors[i].decl, self.monitors[i].state)),
            Actor::Pure => None,
        }
    }

    fn state_name(&self, a: Actor) -> Option<String> {
        let (d, s) = self.state_of(a)?;
        Some(
            self.code.machines[d as usize].states[s as usize]
                .name
                .clone(),
        )
    }

    fn event_name(&self, e: Ix) -> String {
        self.code.events[e as usize].0.clone()
    }

    fn json(&self, v: &Value, ty: &Ty) -> Json {
        match (v, ty) {
            (Value::Null, _) => Json::Null,
            (Value::Bool(b), _) => Json::Bool(*b),
            (Value::Int(i), _) => Json::from(*i),
            (Value::Float(f), _) => Json::from(*f),
            (Value::Str(s), _) => Json::String(s.to_string()),
            (Value::Enum(e, i), _) => {
                Json::String(self.code.enums[*e as usize].1[*i as usize].clone())
            }
            (Value::Machine(id), _) => Json::String(self.machine_name(*id)),
            (Value::Tuple(xs), Ty::Tuple(fs)) => Json::Object(
                fs.iter()
                    .zip(xs.iter())
                    .map(|((n, t), x)| (n.clone(), self.json(x, t)))
                    .collect(),
            ),
            (Value::Seq(xs), Ty::Seq(t)) => {
                Json::Array(xs.iter().map(|x| self.json(x, t)).collect())
            }
            (Value::Set(xs), Ty::Set(t)) => {
                Json::Array(xs.iter().map(|x| self.json(x, t)).collect())
            }
            (Value::Map(m), Ty::Map(kt, vt)) => Json::Array(
                m.iter()
                    .map(|(k, x)| Json::Array(vec![self.json(k, kt), self.json(x, vt)]))
                    .collect(),
            ),
            _ => Json::Null,
        }
    }

    fn record(&mut self, step: impl FnOnce(&Self) -> Step) {
        if self.trace.is_some() {
            let s = step(self);
            if let Some(t) = &mut self.trace {
                t.push(s);
            }
        }
    }

    fn payload_json(&self, ev: &Ev) -> Option<Json> {
        let ty = &self.code.events[ev.id as usize].1;
        (*ty != Ty::Void).then(|| self.json(&ev.payload, ty))
    }

    // ---- bugs ------------------------------------------------------------------------

    fn fail(
        &mut self,
        kind: &'static str,
        message: String,
        a: Actor,
        span: Option<TsSpan>,
    ) -> Stop {
        // A module function has no machine: report the one whose step called it, as P
        // does.
        let a = match a {
            Actor::Pure => self.stepping,
            a => a,
        };
        let state = self.state_name(a).filter(|s| s != INIT_STATE);
        let found = Found {
            kind,
            message: message.clone(),
            machine: self.actor_name(a),
            state: state.clone(),
            span,
        };
        self.record(|_| Step {
            kind: "bug",
            machine: found.machine.clone(),
            state,
            event: None,
            target: None,
            payload: None,
            text: message,
            span,
        });
        self.bug = Some(found);
        Stop
    }

    pub(super) fn error(
        &mut self,
        a: Actor,
        span: Option<TsSpan>,
        message: impl Into<String>,
    ) -> Stop {
        self.fail("error", message.into(), a, span)
    }

    // ---- values ----------------------------------------------------------------------

    pub(super) fn vars(&mut self, a: Actor) -> &mut Vec<Value> {
        match a {
            Actor::Machine(m) => &mut self.machines[m].vars,
            Actor::Monitor(i) => &mut self.monitors[i].vars,
            Actor::Pure => unreachable!("a pure function reads no vars"),
        }
    }

    pub(super) fn vars_ref(&self, a: Actor) -> Option<&Vec<Value>> {
        match a {
            Actor::Machine(m) => Some(&self.machines[m].vars),
            Actor::Monitor(i) => Some(&self.monitors[i].vars),
            Actor::Pure => None,
        }
    }

    pub(super) fn binary(
        &mut self,
        op: BinOp,
        l: Value,
        r: Value,
        a: Actor,
        sp: Option<TsSpan>,
    ) -> R<Value> {
        use Value::{Bool, Float, Int};
        Ok(match (op, &l, &r) {
            (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, ..) => {
                Bool(super::compile::compare(op, &l, &r))
            }
            (BinOp::Add, Int(x), Int(y)) => Int(x.wrapping_add(*y)),
            (BinOp::Sub, Int(x), Int(y)) => Int(x.wrapping_sub(*y)),
            (BinOp::Mul, Int(x), Int(y)) => Int(x.wrapping_mul(*y)),
            (BinOp::Div | BinOp::Rem, Int(_), Int(0)) => {
                return Err(self.error(a, sp, "division by zero"))
            }
            (BinOp::Div, Int(x), Int(y)) => Int(x.wrapping_div(*y)),
            (BinOp::Rem, Int(x), Int(y)) => Int(x.wrapping_rem(*y)),
            (BinOp::Add, Float(x), Float(y)) => Float(x + y),
            (BinOp::Sub, Float(x), Float(y)) => Float(x - y),
            (BinOp::Mul, Float(x), Float(y)) => Float(x * y),
            (BinOp::Div, Float(x), Float(y)) => Float(x / y),
            (BinOp::Rem, Float(x), Float(y)) => Float(x % y),
            _ => return Err(self.error(a, sp, format!("`{}` on these values", op.text()))),
        })
    }

    /// A frame for `body`, its slots at their initial values.
    pub(super) fn frame(&mut self, body: &Body) -> Vec<Value> {
        let mut f = self.frames.pop().unwrap_or_default();
        f.extend_from_slice(&body.init);
        f
    }

    pub(super) fn release(&mut self, mut f: Vec<Value>) {
        f.clear();
        self.frames.push(f);
    }

    // ---- statements ------------------------------------------------------------------

    // ---- what compiled code calls ----------------------------------------------------

    /// Counts a unit of work against the current step's [`MAX_WORK`].
    #[inline(always)]
    pub(super) fn tick(&mut self, sp: Option<TsSpan>) -> R<()> {
        self.work += 1;
        if self.work > MAX_WORK {
            return Err(self.overworked(sp));
        }
        Ok(())
    }

    #[cold]
    fn overworked(&mut self, sp: Option<TsSpan>) -> Stop {
        let a = self.stepping;
        let name = self.actor_name(a).unwrap_or_default();
        let state = self.state_name(a).unwrap_or_default();
        self.error(
            a,
            sp,
            format!(
                "{name} in state {state} exceeded the work bound of {MAX_WORK} without \
                 reaching a scheduling point (possible infinite loop)"
            ),
        )
    }

    /// Starts counting a new step's work, done by `a`.
    fn begin(&mut self, a: Actor) {
        self.work = 0;
        self.stepping = a;
    }

    /// Runs `body`'s compiled statements in `frame`.
    pub(super) fn run_body(&mut self, a: Actor, body: &Body, frame: &mut Vec<Value>) -> R<Flow> {
        let run = body
            .run
            .0
            .as_ref()
            .expect("bodies are compiled with the code");
        self.tick(Some(body.span))?;
        // Unbounded recursion would overflow the worker's stack and abort the process.
        if self.depth >= MAX_DEPTH {
            return Err(self.error(
                a,
                Some(body.span),
                format!("calls nested {MAX_DEPTH} deep; the recursion likely never ends"),
            ));
        }
        self.depth += 1;
        let flow = run(self, a, frame);
        self.depth -= 1;
        flow
    }

    /// Runs block `i` of `body` in `frame`.
    fn run_block(&mut self, a: Actor, body: &Body, i: Ix, frame: &mut Vec<Value>) -> R<Flow> {
        let run = body.block_runs[i as usize]
            .0
            .as_ref()
            .expect("bodies are compiled with the code");
        self.tick(Some(body.span))?;
        self.depth += 1;
        let flow = run(self, a, frame);
        self.depth -= 1;
        flow
    }

    /// `choose(v)`: a number below `v`, or an element of the collection `v`.
    pub(super) fn choose_from(&mut self, a: Actor, v: Value, sp: Option<TsSpan>) -> R<Value> {
        let n = match &v {
            Value::Int(n) => (*n).max(0) as usize,
            Value::Seq(s) => s.len(),
            Value::Set(s) => s.len(),
            Value::Map(m) => m.len(),
            _ => 0,
        };
        if n == 0 {
            return Err(self.error(a, sp, "choose from nothing (an empty collection or 0)"));
        }
        let i = self.choose_below(n);
        Ok(match v {
            Value::Int(_) => Value::Int(i as i64),
            Value::Seq(s) => s[i].clone(),
            Value::Set(s) => s.iter().nth(i).cloned().unwrap_or(Value::Null),
            Value::Map(m) => m.keys().nth(i).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        })
    }

    /// Why `c[k]` has no value.
    pub(super) fn index_error(
        &mut self,
        a: Actor,
        c: &Value,
        k: &Value,
        sp: Option<TsSpan>,
    ) -> Stop {
        match (c, k) {
            (Value::Seq(s), Value::Int(i)) => self.error(
                a,
                sp,
                format!("index {i} is out of range (size {})", s.len()),
            ),
            (Value::Map(_), k) => {
                let mut key = String::new();
                let names = |id| self.machine_name(id);
                display(k, &mut key, &names);
                self.error(a, sp, format!("key {key} is not in the map"))
            }
            _ => self.error(a, sp, "index of a non-collection"),
        }
    }

    /// A format string filled with `vs`.
    pub(super) fn format(&self, pieces: &[Piece], vs: &[Value]) -> Value {
        let mut out = String::new();
        let names = |id| self.machine_name(id);
        for p in pieces {
            match p {
                Piece::Text(t) => out.push_str(t),
                Piece::Arg(i) => {
                    if let Some(v) = vs.get(*i) {
                        display(v, &mut out, &names);
                    }
                }
            }
        }
        Value::Str(out.into())
    }

    /// Applies `op` to the value at `steps` from a local (`local`) or var `root`;
    /// `insert` lets a last map step add the key.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_at(
        &mut self,
        a: Actor,
        f: &mut [Value],
        local: bool,
        root: Ix,
        steps: Vec<PathStep>,
        sp: Option<TsSpan>,
        insert: bool,
        op: impl FnOnce(&mut Value) -> Result<(), String>,
    ) -> R<()> {
        let root = if local {
            &mut f[root as usize]
        } else {
            &mut self.vars(a)[root as usize]
        };
        let res = (|| {
            let mut cur = root;
            let n = steps.len();
            for (j, st) in steps.into_iter().enumerate() {
                cur = match (cur, st) {
                    (Value::Tuple(t), PathStep::Field(i)) => &mut Rc::make_mut(t)[i as usize],
                    (Value::Seq(s), PathStep::Seq(Value::Int(i))) => {
                        let len = s.len();
                        match usize::try_from(i).ok().filter(|&i| i < len) {
                            Some(i) => &mut Rc::make_mut(s)[i],
                            None => return Err(format!("index {i} is out of range (size {len})")),
                        }
                    }
                    (Value::Map(m), PathStep::Map(k)) => {
                        let m = Rc::make_mut(m);
                        if insert && j + 1 == n {
                            m.get_or_null(k)
                        } else {
                            match m.get_mut(&k) {
                                Some(v) => v,
                                None => return Err("the key is not in the map".to_string()),
                            }
                        }
                    }
                    _ => return Err("an assignment to a value of the wrong shape".to_string()),
                };
            }
            op(cur)
        })();
        res.map_err(|e| self.error(a, sp, e))
    }

    /// `send target, ev, payload`: queued in the sender's outbox, seen at its next step.
    pub(super) fn send(
        &mut self,
        a: Actor,
        target: Value,
        ev: Ix,
        payload: Value,
        sp: Option<TsSpan>,
    ) -> R<()> {
        let Value::Machine(id) = target else {
            let name = self.event_name(ev);
            return Err(self.error(a, sp, format!("sends {name} to null")));
        };
        self.tick(sp)?;
        if let Actor::Machine(m) = a {
            let state = self.machines[m].state;
            self.machines[m].outbox.push_back(Action::Send {
                target: id,
                ev: Ev { id: ev, payload },
                state,
                span: sp,
            });
        }
        Ok(())
    }

    /// `raise ev, payload`: handled next, in the current state.
    pub(super) fn raise(&mut self, a: Actor, ev: Ix, payload: Value, sp: Option<TsSpan>) -> Flow {
        let ev = Ev { id: ev, payload };
        self.record(|rt| Step {
            kind: "raise",
            machine: rt.actor_name(a),
            state: rt.state_name(a),
            event: Some(rt.event_name(ev.id)),
            target: None,
            payload: rt.payload_json(&ev),
            text: format!(
                "{} raised event {}",
                rt.actor_name(a).unwrap_or_default(),
                rt.event_name(ev.id)
            ),
            span: sp,
        });
        Flow::Leave(Trans::Raise(ev))
    }

    /// `announce ev, payload`: seen by the specs now if nothing waits in the outbox, else
    /// right after the action before it.
    pub(super) fn announce(
        &mut self,
        a: Actor,
        ev: Ix,
        payload: Value,
        sp: Option<TsSpan>,
    ) -> R<()> {
        self.tick(sp)?;
        let ev = Ev { id: ev, payload };
        match a {
            Actor::Machine(m) => {
                let state = self.machines[m].state;
                let action = Action::Announce {
                    ev,
                    state,
                    span: sp,
                };
                if self.machines[m].outbox.is_empty() {
                    self.deliver(m, action)
                } else {
                    self.machines[m].outbox.push_back(action);
                    Ok(())
                }
            }
            _ => self.notify(&ev),
        }
    }

    /// A failed `assert`, with its message.
    pub(super) fn assert_failed(
        &mut self,
        a: Actor,
        msg: Option<Value>,
        sp: Option<TsSpan>,
    ) -> Stop {
        let msg = match msg {
            Some(Value::Str(s)) => s.to_string(),
            _ => String::new(),
        };
        let message = if msg.is_empty() {
            "Assertion Failed".to_string()
        } else {
            format!("Assertion Failed: {msg}")
        };
        self.fail("assertion", message, a, sp)
    }

    // ---- machines --------------------------------------------------------------------

    pub(super) fn create(&mut self, decl: Ix, payload: Value, creator: Actor) -> Value {
        let code = self.code;
        let m = &code.machines[decl as usize];
        self.machines.push(Mach {
            decl,
            state: m.start,
            vars: m.vars.clone(),
            queue: VecDeque::new(),
            outbox: VecDeque::new(),
            shown: false,
            born: false,
            ready: Default::default(),
            start: Some(payload),
            halted: false,
            recv: None,
        });
        let id = self.machines.len() as u32;
        self.can_run.push(false);
        self.dirty.push(id as usize - 1);
        match creator {
            Actor::Machine(c) => self.machines[c].outbox.push_back(Action::Create(id)),
            _ => self.born(id, creator),
        }
        Value::Machine(id)
    }

    /// Machine `id`'s creation is seen: it may start.
    fn born(&mut self, id: u32, creator: Actor) {
        let code = self.code;
        let x = &mut self.machines[id as usize - 1];
        x.born = true;
        self.dirty.push(id as usize - 1);
        let m = &code.machines[x.decl as usize];
        self.record(|rt| {
            let name = rt.machine_name(id);
            Step {
                kind: "create",
                machine: Some(name.clone()),
                state: None,
                event: None,
                target: None,
                payload: None,
                text: match rt.actor_name(creator) {
                    Some(c) => format!("{name} was created by {c}."),
                    None => format!("{name} was created."),
                },
                span: Some(m.span),
            }
        });
    }

    fn handler_at(&self, a: Actor, ev: Ix) -> Option<&'c Handler> {
        let (d, s) = self.state_of(a)?;
        let code = self.code;
        code.machines[d as usize].states[s as usize].on[ev as usize].as_ref()
    }

    fn can_take(&self, m: usize, ev: Ix) -> bool {
        if let Some(r) = &self.machines[m].recv {
            return r.body.suspends[r.wait as usize]
                .iter()
                .any(|x| x.event == ev);
        }
        !matches!(
            self.handler_at(Actor::Machine(m), ev),
            Some(Handler::Ignore | Handler::Defer)
        )
    }

    fn is_enabled(&self, m: usize) -> bool {
        let x = &self.machines[m];
        !x.outbox.is_empty()
            || (x.born && x.start.is_some())
            || (x.born && !x.halted && self.ready(m))
    }

    /// Whether `m`'s queue holds an event it can take in its state (cached).
    fn ready(&self, m: usize) -> bool {
        let x = &self.machines[m];
        if let Some(r) = x.ready.get() {
            return r;
        }
        let r = x.queue.iter().any(|e| self.can_take(m, e.id));
        x.ready.set(Some(r));
        r
    }

    /// The next event `m` can handle: ignored events before it are dropped, deferred ones
    /// stay.
    fn dequeue(&mut self, m: usize) -> Option<Ev> {
        self.machines[m].ready.set(None);
        if self.machines[m].recv.is_some() {
            // In a `receive` every other event waits, ignored ones included.
            let i = (0..self.machines[m].queue.len())
                .find(|&i| self.can_take(m, self.machines[m].queue[i].id))?;
            return self.machines[m].queue.remove(i);
        }
        let mut i = 0;
        while i < self.machines[m].queue.len() {
            let id = self.machines[m].queue[i].id;
            match self.handler_at(Actor::Machine(m), id) {
                Some(Handler::Ignore) => {
                    self.machines[m].queue.remove(i);
                }
                Some(Handler::Defer) => i += 1,
                _ => return self.machines[m].queue.remove(i),
            }
        }
        None
    }

    fn run_handler(&mut self, a: Actor, body: &'c Body, payload: Value) -> R<Flow> {
        let mut frame = self.frame(body);
        if body.takes_param {
            frame[0] = payload;
        }
        self.run_from(a, body, frame, None)
    }

    /// Runs a handler from its start (`block` None) or a block, following jumps, until it
    /// ends or stops in a `receive`.
    fn run_from(
        &mut self,
        a: Actor,
        body: &'c Body,
        mut frame: Vec<Value>,
        mut block: Option<Ix>,
    ) -> R<Flow> {
        loop {
            let flow = match block {
                None => self.run_body(a, body, &mut frame)?,
                Some(b) => self.run_block(a, body, b, &mut frame)?,
            };
            match flow {
                Flow::Jump(b) => block = Some(b),
                Flow::Suspend(wait) => {
                    if let Actor::Machine(m) = a {
                        self.machines[m].recv = Some(Recv { body, frame, wait });
                        self.machines[m].ready.set(None);
                    }
                    return Ok(Flow::Next);
                }
                Flow::Leave(t) => {
                    self.release(frame);
                    return Ok(Flow::Leave(t));
                }
                _ => {
                    self.release(frame);
                    return Ok(Flow::Next);
                }
            }
        }
    }

    /// Handles `ev` in the actor's current state.
    fn handle(&mut self, a: Actor, ev: Ev) -> R<Flow> {
        match self.handler_at(a, ev.id) {
            Some(Handler::Do(body)) => self.run_handler(a, body, ev.payload),
            Some(Handler::Ignore | Handler::Defer) => Ok(Flow::Next),
            None => {
                let (d, s) = self.state_of(a).expect("an actor with a state");
                let code = self.code;
                let span = Some(code.machines[d as usize].states[s as usize].span);
                // P's wording; the report gives the state.
                let msg = format!(
                    "{} received event '{}' that cannot be handled.",
                    self.actor_name(a).unwrap_or_default(),
                    self.event_name(ev.id),
                );
                Err(self.fail("unhandled-event", msg, a, span))
            }
        }
    }

    fn set_state(&mut self, a: Actor, s: Ix) {
        let code = self.code;
        match a {
            Actor::Machine(m) => {
                self.machines[m].state = s;
                self.machines[m].ready.set(None);
            }
            Actor::Monitor(i) => {
                self.monitors[i].state = s;
                if code.machines[self.monitors[i].decl as usize].states[s as usize].cold {
                    self.monitors[i].temperature = 0;
                }
            }
            Actor::Pure => {}
        }
        let (d, _) = self.state_of(a).expect("an actor with a state");
        let st = &code.machines[d as usize].states[s as usize];
        if st.name != INIT_STATE {
            self.record(|rt| Step {
                kind: "enter",
                machine: rt.actor_name(a),
                state: Some(st.name.clone()),
                event: None,
                target: None,
                payload: None,
                text: String::new(),
                span: Some(st.span),
            });
        }
    }

    /// Enters state `s` (running its entry with `payload`) and follows the transitions.
    fn enter(&mut self, a: Actor, s: Ix, payload: Value) -> R<()> {
        self.set_state(a, s);
        let flow = self.entry(a, payload)?;
        self.transitions(a, flow)
    }

    fn entry(&mut self, a: Actor, payload: Value) -> R<Flow> {
        let (d, s) = self.state_of(a).expect("an actor with a state");
        let code = self.code;
        match &code.machines[d as usize].states[s as usize].entry {
            Some(body) => self.run_handler(a, body, payload),
            None => Ok(Flow::Next),
        }
    }

    /// Follows gotos and raised events until a handler ends without one.
    fn transitions(&mut self, a: Actor, mut flow: Flow) -> R<()> {
        loop {
            if matches!(flow, Flow::Leave(_)) {
                self.tick(None)?;
            }
            flow = match flow {
                Flow::Leave(Trans::Goto(t)) => {
                    let (d, s) = self.state_of(a).expect("an actor with a state");
                    let code = self.code;
                    if let Some(exit) = &code.machines[d as usize].states[s as usize].exit {
                        self.run_handler(a, exit, Value::Null)?;
                    }
                    self.set_state(a, t);
                    self.entry(a, Value::Null)?
                }
                Flow::Leave(Trans::Raise(ev)) => self.handle(a, ev)?,
                Flow::Leave(Trans::Halt) => {
                    if let Actor::Machine(m) = a {
                        self.machines[m].halted = true;
                        self.machines[m].queue.clear();
                        self.record(|rt| Step {
                            kind: "halt",
                            machine: rt.actor_name(a),
                            state: rt.state_name(a),
                            event: None,
                            target: None,
                            payload: None,
                            text: format!("{} halted.", rt.actor_name(a).unwrap_or_default()),
                            span: None,
                        });
                    }
                    return Ok(());
                }
                _ => return Ok(()),
            };
        }
    }

    /// Delivers `ev` to the specs that observe it.
    fn notify(&mut self, ev: &Ev) -> R<()> {
        let code = self.code;
        for i in 0..self.monitors.len() {
            if !code.machines[self.monitors[i].decl as usize].observes[ev.id as usize] {
                continue;
            }
            let a = Actor::Monitor(i);
            let span = match self.handler_at(a, ev.id) {
                Some(Handler::Do(b)) => Some(b.span),
                _ => None,
            };
            self.record(|rt| Step {
                kind: "monitor",
                machine: rt.actor_name(a),
                state: rt.state_name(a),
                event: Some(rt.event_name(ev.id)),
                target: None,
                payload: rt.payload_json(ev),
                text: String::new(),
                span,
            });
            let flow = self.handle(a, ev.clone())?;
            self.transitions(a, flow)?;
        }
        Ok(())
    }

    /// Makes `m`'s next action seen: specs observe a send or announce, and a sent event
    /// joins its target's queue (unless the target halted).
    fn deliver(&mut self, m: usize, action: Action) -> R<()> {
        let decl = self.machines[m].decl as usize;
        let code = self.code;
        let state_name = |s: Ix| Some(code.machines[decl].states[s as usize].name.clone());
        let a = Actor::Machine(m);
        match action {
            Action::Send {
                target,
                ev,
                state,
                span,
            } => {
                if !std::mem::take(&mut self.machines[m].shown) {
                    self.show(m, target, &ev, state, span)?;
                }
                let t = target as usize - 1;
                if !self.machines[t].halted {
                    self.machines[t].queue.push_back(ev);
                    self.machines[t].ready.set(None);
                    self.dirty.push(t);
                }
            }
            Action::Announce { ev, state, span } => {
                self.record(|rt| Step {
                    kind: "announce",
                    machine: rt.actor_name(a),
                    state: state_name(state),
                    event: Some(rt.event_name(ev.id)),
                    target: None,
                    payload: rt.payload_json(&ev),
                    text: String::new(),
                    span,
                });
                self.notify(&ev)?;
            }
            Action::Create(id) => self.born(id, a),
        }
        Ok(())
    }

    /// The specs see machine `m`'s send of `ev` to `target`.
    fn show(&mut self, m: usize, target: u32, ev: &Ev, state: Ix, span: Option<TsSpan>) -> R<()> {
        let a = Actor::Machine(m);
        let decl = self.machines[m].decl as usize;
        let code = self.code;
        self.record(|rt| Step {
            kind: "send",
            machine: rt.actor_name(a),
            state: Some(code.machines[decl].states[state as usize].name.clone()),
            event: Some(rt.event_name(ev.id)),
            target: Some(rt.machine_name(target)),
            payload: rt.payload_json(ev),
            text: String::new(),
            span,
        });
        self.notify(ev)
    }

    /// Runs machine `m` to its next scheduling point.
    ///
    /// As in P, the specs see a send when the machine reaches it, a step before the
    /// event is queued: the first send of a handler in the step that ran the handler, and
    /// each later one in the step that made the action before it seen.
    fn step(&mut self, m: usize) -> R<()> {
        self.step_to_point(m)?;
        if self.machines[m].shown {
            return Ok(());
        }
        if let Some(Action::Send {
            target,
            ev,
            state,
            span,
        }) = self.machines[m].outbox.front()
        {
            let (target, ev, state, span) = (*target, ev.clone(), *state, *span);
            self.machines[m].shown = true;
            self.show(m, target, &ev, state, span)?;
        }
        Ok(())
    }

    fn step_to_point(&mut self, m: usize) -> R<()> {
        let a = Actor::Machine(m);
        if let Some(action) = self.machines[m].outbox.pop_front() {
            self.deliver(m, action)?;
            // Announces aren't scheduling points: they go with the action before them.
            while matches!(
                self.machines[m].outbox.front(),
                Some(Action::Announce { .. })
            ) {
                let action = self.machines[m].outbox.pop_front().expect("just seen");
                self.deliver(m, action)?;
            }
            return Ok(());
        }
        if let Some(payload) = self.machines[m].start.take() {
            let s = self.machines[m].state;
            return self.enter(a, s, payload);
        }
        let Some(ev) = self.dequeue(m) else {
            return Ok(());
        };
        if let Some(r) = self.machines[m].recv.take() {
            let res = r.body.suspends[r.wait as usize]
                .iter()
                .find(|x| x.event == ev.id)
                .expect("dequeued for this receive");
            self.record(|rt| Step {
                kind: "receive",
                machine: rt.actor_name(a),
                state: rt.state_name(a),
                event: Some(rt.event_name(ev.id)),
                target: None,
                payload: rt.payload_json(&ev),
                text: String::new(),
                span: Some(res.span),
            });
            let mut frame = r.frame;
            if let Some(slot) = res.slot {
                frame[slot as usize] = ev.payload;
            }
            let flow = self.run_from(a, r.body, frame, Some(res.block))?;
            return self.transitions(a, flow);
        }
        let span = match self.handler_at(a, ev.id) {
            Some(Handler::Do(b)) => Some(b.span),
            _ => None,
        };
        self.record(|rt| Step {
            kind: "dequeue",
            machine: rt.actor_name(a),
            state: rt.state_name(a),
            event: Some(rt.event_name(ev.id)),
            target: None,
            payload: rt.payload_json(&ev),
            text: String::new(),
            span,
        });
        let flow = self.handle(a, ev)?;
        self.transitions(a, flow)
    }

    fn hot(&self, i: usize) -> bool {
        let mo = &self.monitors[i];
        self.code.machines[mo.decl as usize].states[mo.state as usize].hot
    }

    /// A live machine left in a `waiting` state when nothing can run, if there is one.
    fn waiting_machine(&self) -> Option<usize> {
        self.machines.iter().position(|x| {
            x.born
                && !x.halted
                && x.start.is_none()
                && (x.recv.is_some()
                    || self.code.machines[x.decl as usize].states[x.state as usize].waiting)
        })
    }

    /// No machine can run and machine `m` is still in a blocking wait, as P reports a
    /// machine blocked in `receive`.
    fn deadlock(&mut self, m: usize) -> Stop {
        let a = Actor::Machine(m);
        let (d, s) = self.state_of(a).expect("a machine has a state");
        let name = self.actor_name(a).unwrap_or_default();
        let (span, what) = match &self.machines[m].recv {
            Some(r) => {
                let rs = &r.body.suspends[r.wait as usize];
                let evs: Vec<String> = rs.iter().map(|x| self.event_name(x.event)).collect();
                (rs.first().map(|x| x.span), evs.join(" or "))
            }
            None => (
                Some(self.code.machines[d as usize].states[s as usize].span),
                "an event".to_string(),
            ),
        };
        let msg = format!(
            "Deadlock detected. {name} is waiting to receive {what}, but no other machine can run."
        );
        self.fail("deadlock", msg, a, span)
    }

    fn liveness(&mut self, i: usize, at_end: bool) -> Stop {
        let a = Actor::Monitor(i);
        let (d, s) = self.state_of(a).expect("a monitor has a state");
        let span = Some(self.code.machines[d as usize].states[s as usize].span);
        let name = self.actor_name(a).unwrap_or_default();
        let state = self.state_name(a).unwrap_or_default();
        let msg = if at_end {
            format!("{name} detected liveness bug in hot state '{state}' at the end of program execution.")
        } else {
            format!("{name} detected potential liveness bug in hot state '{state}'.")
        };
        self.fail("liveness", msg, a, span)
    }

    fn schedule(&mut self, test: &Test, limits: Limits) -> R<()> {
        let code = self.code;
        for &spec in &test.specs {
            let m = &code.machines[spec as usize];
            self.monitors.push(Mon {
                decl: spec,
                state: m.start,
                vars: m.vars.clone(),
                temperature: 0,
            });
            let i = self.monitors.len() - 1;
            self.record(|_| Step {
                kind: "create",
                machine: Some(m.name.clone()),
                state: None,
                event: None,
                target: None,
                payload: None,
                text: format!("{} was created.", m.name),
                span: Some(m.span),
            });
            self.begin(Actor::Monitor(i));
            self.enter(Actor::Monitor(i), m.start, Value::Null)?;
        }
        self.create(test.main, Value::Null, Actor::Pure);
        loop {
            let mut enabled = std::mem::take(&mut self.enabled);
            enabled.clear();
            while let Some(m) = self.dirty.pop() {
                self.can_run[m] = self.is_enabled(m);
            }
            enabled.extend((0..self.machines.len()).filter(|&m| self.can_run[m]));
            if enabled.is_empty() {
                self.enabled = enabled;
                if let Some(m) = self.waiting_machine() {
                    return Err(self.deadlock(m));
                }
                if let Some(i) = (0..self.monitors.len()).find(|&i| self.hot(i)) {
                    return Err(self.liveness(i, true));
                }
                return Ok(());
            }
            if self.steps >= limits.max_steps {
                self.enabled = enabled;
                return Ok(());
            }
            let m = match (&mut self.pct, &mut self.pos) {
                (Some(p), _) => p.pick(&mut self.rng, self.machines.len(), &enabled, self.steps),
                (_, Some(p)) => p.pick(&mut self.rng, self.machines.len(), &enabled),
                _ => enabled[self.rng.below(enabled.len())],
            };
            if let Some(mut pos) = self.pos.take() {
                // Redraw the priorities of the actions that race with this one, before
                // it runs and changes what the machines do next.
                let t = self.next_target(m);
                for &n in &enabled {
                    if n == m || (t.is_some() && self.next_target(n) == t) {
                        pos.prio[n] = self.rng.next();
                    }
                }
                self.pos = Some(pos);
            }
            self.enabled = enabled;
            self.dirty.push(m);
            self.begin(Actor::Machine(m));
            self.step(m)?;
            self.steps += 1;
            for i in 0..self.monitors.len() {
                if self.hot(i) {
                    self.monitors[i].temperature += 1;
                    if self.monitors[i].temperature > limits.temperature {
                        return Err(self.liveness(i, false));
                    }
                }
            }
        }
    }

    /// Runs one schedule of `test`; afterwards `bug` holds what it found, if anything.
    pub fn run(&mut self, test: &Test, limits: Limits) {
        let _ = self.schedule(test, limits);
    }
}
