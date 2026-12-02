//! Runs one schedule of a test: machines with event queues, spec monitors, and a random
//! scheduler.
//!
//! A step runs one machine until its next scheduling point, as in P: a `send` notifies
//! the specs at once and delivers the event at the sender's next step; a machine handles
//! one dequeued event per step (with any events it raises and the states it enters).

use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::Value as Json;

use super::code::{Body, Code, Handler, Ix, Piece, Place, Test, E, K, S};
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
    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 11) % n as u64) as usize
    }
}

#[derive(Debug, Clone)]
struct Ev {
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

struct Mach {
    decl: Ix,
    state: Ix,
    vars: Vec<Value>,
    queue: VecDeque<Ev>,
    /// Its actions not yet seen by others, one per step.
    outbox: VecDeque<Action>,
    /// Its creation was delivered: it may run.
    born: bool,
    /// Whether its queue holds an event it can take now; `None` once the queue or its
    /// state changed.
    ready: std::cell::Cell<Option<bool>>,
    /// Not started yet: the payload of its start state's entry.
    start: Option<Value>,
    halted: bool,
}

struct Mon {
    decl: Ix,
    state: Ix,
    vars: Vec<Value>,
    /// Steps spent in hot states since the last cold one.
    temperature: usize,
}

#[derive(Clone, Copy)]
enum Actor {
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

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Steps per schedule.
    pub max_steps: usize,
    /// Steps a spec may stay hot before it's a liveness bug.
    pub temperature: usize,
}

/// A bug was found (it is in `Runtime::bug`).
struct Stop;

type R<T> = Result<T, Stop>;

enum Trans {
    Goto(Ix),
    Raise(Ev),
    Halt,
}

enum Flow {
    Next,
    Break,
    Continue,
    Return(Value),
    Leave(Trans),
}

/// A step along an assignment's path.
enum PathStep {
    Field(Ix),
    Seq(Value),
    Map(Value),
}

pub struct Runtime<'c> {
    code: &'c Code,
    machines: Vec<Mach>,
    monitors: Vec<Mon>,
    rng: Rng,
    /// Records the schedule's steps, when replaying it for a report.
    pub trace: Option<Vec<Step>>,
    pub bug: Option<Found>,
    pub steps: usize,
    enabled: Vec<usize>,
    pct: Option<Pct>,
    /// Whether each machine can run, kept up to date for the machines in `dirty`.
    can_run: Vec<bool>,
    /// Machines whose `can_run` may have changed: the one that ran, an event's target, a
    /// new or started machine.
    dirty: Vec<usize>,
    /// Spare frames, to run handlers and functions without allocating.
    frames: Vec<Vec<Value>>,
    /// Skews every random choice toward its low (`false`) or high (`true`) values.
    skew: Option<bool>,
}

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
            frames: Vec::new(),
            can_run: Vec::new(),
            dirty: Vec::new(),
            skew: None,
        }
    }

    /// Schedules with PCT instead of uniformly at random: `depth` priority change points
    /// among the first `length` steps.
    /// Skews this schedule's random choices, as Snap Pea's portfolio does: toward the low
    /// values of every `choose(n)` and `true` for `$`, or the reverse. Every value stays
    /// possible, but a schedule can be full of injected faults or free of them, and a
    /// timer can go a long time without firing.
    pub fn with_skew(mut self, high: bool) -> Self {
        self.skew = Some(high);
        self
    }

    /// A random bool, skewed 7:1 if the schedule is.
    fn choose_bool(&mut self) -> bool {
        match self.skew {
            None => self.rng.below(2) == 1,
            Some(false) => self.rng.below(8) != 0,
            Some(true) => self.rng.below(8) == 0,
        }
    }

    /// A random number below `n`, skewed (to the fourth power: half of the draws land in
    /// the lowest or highest 6%) if the schedule is.
    fn choose_below(&mut self, n: usize) -> usize {
        let even = self.rng.below(n);
        let Some(high) = self.skew.filter(|_| n >= 2) else {
            return even;
        };
        let u = (even as f64 + 0.5) / n as f64;
        let v = if high {
            1.0 - (1.0 - u).powi(4)
        } else {
            u.powi(4)
        };
        ((v * n as f64) as usize).min(n - 1)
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

    fn state_of(&self, a: Actor) -> Option<(Ix, Ix)> {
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

    fn error(&mut self, a: Actor, span: Option<TsSpan>, message: impl Into<String>) -> Stop {
        self.fail("error", message.into(), a, span)
    }

    // ---- values ----------------------------------------------------------------------

    fn vars(&mut self, a: Actor) -> &mut Vec<Value> {
        match a {
            Actor::Machine(m) => &mut self.machines[m].vars,
            Actor::Monitor(i) => &mut self.monitors[i].vars,
            Actor::Pure => unreachable!("a pure function reads no vars"),
        }
    }

    fn vars_ref(&self, a: Actor) -> Option<&Vec<Value>> {
        match a {
            Actor::Machine(m) => Some(&self.machines[m].vars),
            Actor::Monitor(i) => Some(&self.monitors[i].vars),
            Actor::Pure => None,
        }
    }

    /// The value of `e` without copying, when it names one already stored: a local, a
    /// var, or a field or element of one (with a key that is itself such a value).
    /// `None` when it isn't, or on any error, which `eval` then reports.
    fn peek<'v>(&'v self, a: Actor, f: &'v [Value], e: &'v E) -> Option<&'v Value> {
        match e {
            E::Const(v) => Some(v),
            E::Local(i) => f.get(*i as usize),
            E::Var(i) => self.vars_ref(a)?.get(*i as usize),
            E::Field(x, i) => match self.peek(a, f, x)? {
                Value::Tuple(t) => t.get(*i as usize),
                _ => None,
            },
            E::Index(x, k, _) => match (self.peek(a, f, x)?, self.peek(a, f, k)?) {
                (Value::Seq(s), Value::Int(i)) => s.get(usize::try_from(*i).ok()?),
                (Value::Map(m), k) => m.get(k),
                _ => None,
            },
            _ => None,
        }
    }

    fn eval(&mut self, a: Actor, f: &mut Vec<Value>, e: &E, sp: Option<TsSpan>) -> R<Value> {
        if let E::Field(..) | E::Index(..) = e {
            if let Some(v) = self.peek(a, f, e) {
                return Ok(v.clone());
            }
        }
        Ok(match e {
            E::Const(v) => v.clone(),
            E::Local(i) => f[*i as usize].clone(),
            E::Var(i) => self.vars(a)[*i as usize].clone(),
            E::This => match a {
                Actor::Machine(m) => Value::Machine(m as u32 + 1),
                _ => Value::Null,
            },
            E::Nondet => Value::Bool(self.choose_bool()),
            E::Choose(x) => {
                let v = self.eval(a, f, x, sp)?;
                let n = match &v {
                    Value::Int(n) => (*n).max(0) as usize,
                    Value::Seq(s) => s.len(),
                    Value::Set(s) => s.len(),
                    Value::Map(m) => m.len(),
                    _ => 0,
                };
                if n == 0 {
                    return Err(self.error(
                        a,
                        sp,
                        "choose from nothing (an empty collection or 0)",
                    ));
                }
                let i = self.choose_below(n);
                match v {
                    Value::Int(_) => Value::Int(i as i64),
                    Value::Seq(s) => s[i].clone(),
                    Value::Set(s) => s.iter().nth(i).cloned().unwrap_or(Value::Null),
                    Value::Map(m) => m.keys().nth(i).cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                }
            }
            E::Field(x, i) => match self.eval(a, f, x, sp)? {
                Value::Tuple(t) => t[*i as usize].clone(),
                _ => return Err(self.error(a, sp, "field of a non-tuple")),
            },
            E::Index(x, k, _) => {
                let c = self.eval(a, f, x, sp)?;
                let k = self.eval(a, f, k, sp)?;
                match (&c, &k) {
                    (Value::Seq(s), Value::Int(i)) => {
                        match usize::try_from(*i).ok().and_then(|i| s.get(i)) {
                            Some(v) => v.clone(),
                            None => {
                                return Err(self.error(
                                    a,
                                    sp,
                                    format!("index {i} is out of range (size {})", s.len()),
                                ))
                            }
                        }
                    }
                    (Value::Map(m), k) => match m.get(k) {
                        Some(v) => v.clone(),
                        None => {
                            let mut key = String::new();
                            let names = |id| self.machine_name(id);
                            display(k, &mut key, &names);
                            return Err(self.error(a, sp, format!("key {key} is not in the map")));
                        }
                    },
                    _ => return Err(self.error(a, sp, "index of a non-collection")),
                }
            }
            E::Tuple(es) => {
                let mut vs = Vec::with_capacity(es.len());
                for x in es {
                    vs.push(self.eval(a, f, x, sp)?);
                }
                Value::Tuple(Rc::new(vs))
            }
            E::Not(x) => Value::Bool(!self.eval(a, f, x, sp)?.as_bool()),
            E::Neg(x) => match self.eval(a, f, x, sp)? {
                Value::Int(i) => Value::Int(i.wrapping_neg()),
                Value::Float(v) => Value::Float(-v),
                _ => return Err(self.error(a, sp, "negating a non-number")),
            },
            E::Bin(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                l,
                r,
            ) if self.peek(a, f, l).is_some() && self.peek(a, f, r).is_some() => {
                let (l, r) = (self.peek(a, f, l).unwrap(), self.peek(a, f, r).unwrap());
                Value::Bool(match op {
                    BinOp::Eq => l == r,
                    BinOp::Ne => l != r,
                    BinOp::Lt => l < r,
                    BinOp::Le => l <= r,
                    BinOp::Gt => l > r,
                    _ => l >= r,
                })
            }
            E::Bin(op, l, r) => {
                let l = self.eval(a, f, l, sp)?;
                match op {
                    BinOp::And if !l.as_bool() => return Ok(Value::Bool(false)),
                    BinOp::Or if l.as_bool() => return Ok(Value::Bool(true)),
                    BinOp::And | BinOp::Or => return self.eval(a, f, r, sp),
                    _ => {}
                }
                let r = self.eval(a, f, r, sp)?;
                self.binary(*op, l, r, a, sp)?
            }
            E::In(x, c) => {
                let has = |x: &Value, c: &Value| match c {
                    Value::Seq(s) => s.contains(x),
                    Value::Set(s) => s.contains(x),
                    Value::Map(m) => m.contains_key(x),
                    _ => false,
                };
                if let (Some(x), Some(c)) = (self.peek(a, f, x), self.peek(a, f, c)) {
                    return Ok(Value::Bool(has(x, c)));
                }
                let x = self.eval(a, f, x, sp)?;
                if let Some(c) = self.peek(a, f, c) {
                    return Ok(Value::Bool(has(&x, c)));
                }
                let c = self.eval(a, f, c, sp)?;
                Value::Bool(has(&x, &c))
            }
            E::Size(x) => {
                let size = |v: &Value| match v {
                    Value::Seq(s) => s.len(),
                    Value::Set(s) => s.len(),
                    Value::Map(m) => m.len(),
                    Value::Str(s) => s.chars().count(),
                    _ => 0,
                } as i64;
                match self.peek(a, f, x) {
                    Some(v) => Value::Int(size(v)),
                    None => Value::Int(size(&self.eval(a, f, x, sp)?)),
                }
            }
            E::Keys(x) => match self.eval(a, f, x, sp)? {
                Value::Map(m) => Value::Seq(Rc::new(m.keys().cloned().collect())),
                _ => Value::Seq(Rc::default()),
            },
            E::Values(x) => match self.eval(a, f, x, sp)? {
                Value::Map(m) => Value::Seq(Rc::new(m.values().cloned().collect())),
                _ => Value::Seq(Rc::default()),
            },
            E::Format(pieces, args) => {
                let mut vs = Vec::with_capacity(args.len());
                for x in args {
                    vs.push(self.eval(a, f, x, sp)?);
                }
                let mut out = String::new();
                let names = |id| self.machine_name(id);
                for p in pieces.iter() {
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
            E::EnumName(en, x) => match self.eval(a, f, x, sp)? {
                Value::Enum(_, i) => Value::Str(
                    self.code.enums[*en as usize]
                        .1
                        .get(i as usize)
                        .map(|s| s.as_str())
                        .unwrap_or("")
                        .into(),
                ),
                _ => Value::Str("".into()),
            },
            E::CallHelper(i, args) => {
                let Some((decl, _)) = self.state_of(a) else {
                    return Err(self.error(a, sp, "a ctx helper outside a machine"));
                };
                let code = self.code;
                let body = &code.machines[decl as usize].helpers[*i as usize].body;
                self.call(a, f, body, args, a, sp)?
            }
            E::CallFun(i, args) => {
                let code = self.code;
                self.call(a, f, &code.funs[*i as usize].body, args, Actor::Pure, sp)?
            }
            E::New(decl, init) => {
                let payload = match init {
                    Some(x) => self.eval(a, f, x, sp)?,
                    None => Value::Null,
                };
                self.create(*decl, payload, a)
            }
        })
    }

    fn binary(&mut self, op: BinOp, l: Value, r: Value, a: Actor, sp: Option<TsSpan>) -> R<Value> {
        use Value::{Bool, Float, Int};
        Ok(match (op, &l, &r) {
            (BinOp::Eq, ..) => Bool(l == r),
            (BinOp::Ne, ..) => Bool(l != r),
            (BinOp::Lt, ..) => Bool(l < r),
            (BinOp::Le, ..) => Bool(l <= r),
            (BinOp::Gt, ..) => Bool(l > r),
            (BinOp::Ge, ..) => Bool(l >= r),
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
    fn frame(&mut self, body: &Body) -> Vec<Value> {
        let mut f = self.frames.pop().unwrap_or_default();
        f.extend_from_slice(&body.init);
        f
    }

    fn release(&mut self, mut f: Vec<Value>) {
        f.clear();
        self.frames.push(f);
    }

    /// Runs `body` with `args` (evaluated in the caller's frame `f`) in its first slots;
    /// its result, or null.
    fn call(
        &mut self,
        a: Actor,
        f: &mut Vec<Value>,
        body: &Body,
        args: &[E],
        callee: Actor,
        sp: Option<TsSpan>,
    ) -> R<Value> {
        let mut frame = self.frame(body);
        for (i, x) in args.iter().enumerate() {
            frame[i] = self.eval(a, f, x, sp)?;
        }
        let flow = self.block(callee, &mut frame, &body.stmts)?;
        self.release(frame);
        match flow {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::Null),
        }
    }

    // ---- statements ------------------------------------------------------------------

    fn block(&mut self, a: Actor, f: &mut Vec<Value>, ss: &[S]) -> R<Flow> {
        for s in ss {
            match self.stmt(a, f, s)? {
                Flow::Next => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Next)
    }

    /// Evaluates the keys along `p`: its root (local or var) and the steps from it.
    fn path(
        &mut self,
        a: Actor,
        f: &mut Vec<Value>,
        p: &Place,
        sp: Option<TsSpan>,
        out: &mut Vec<PathStep>,
    ) -> R<(bool, Ix)> {
        match p {
            Place::Local(i) => Ok((true, *i)),
            Place::Var(i) => Ok((false, *i)),
            Place::Field(x, i) => {
                let root = self.path(a, f, x, sp, out)?;
                out.push(PathStep::Field(*i));
                Ok(root)
            }
            Place::Index(x, k, map) => {
                let root = self.path(a, f, x, sp, out)?;
                let k = self.eval(a, f, k, sp)?;
                out.push(if *map {
                    PathStep::Map(k)
                } else {
                    PathStep::Seq(k)
                });
                Ok(root)
            }
        }
    }

    /// Applies `op` to the value at place `p`; `insert` lets a last map step add the key.
    fn update(
        &mut self,
        a: Actor,
        f: &mut Vec<Value>,
        p: &Place,
        sp: Option<TsSpan>,
        insert: bool,
        op: impl FnOnce(&mut Value) -> Result<(), String>,
    ) -> R<()> {
        let mut steps = Vec::new();
        let (local, i) = self.path(a, f, p, sp, &mut steps)?;
        let root = if local {
            &mut f[i as usize]
        } else {
            &mut self.vars(a)[i as usize]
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
                            m.entry(k).or_insert(Value::Null)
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

    fn stmt(&mut self, a: Actor, f: &mut Vec<Value>, s: &S) -> R<Flow> {
        let sp = s.span;
        match &s.kind {
            K::Assign(Place::Local(i), e) => {
                let v = self.eval(a, f, e, sp)?;
                f[*i as usize] = v;
            }
            K::Assign(Place::Var(i), e) => {
                let v = self.eval(a, f, e, sp)?;
                self.vars(a)[*i as usize] = v;
            }
            K::Assign(p, e) => {
                let v = self.eval(a, f, e, sp)?;
                self.update(a, f, p, sp, true, |slot| {
                    *slot = v;
                    Ok(())
                })?;
            }
            K::Insert(p, i, e) => {
                let i = self.eval(a, f, i, sp)?;
                let v = self.eval(a, f, e, sp)?;
                self.update(a, f, p, sp, false, |slot| match (slot, i) {
                    (Value::Seq(s), Value::Int(i)) if i >= 0 && i as usize <= s.len() => {
                        Rc::make_mut(s).insert(i as usize, v);
                        Ok(())
                    }
                    (Value::Seq(s), Value::Int(i)) => {
                        Err(format!("insert at {i} is out of range (size {})", s.len()))
                    }
                    _ => Err("insert into a non-seq".into()),
                })?;
            }
            K::Add(p, e) => {
                let v = self.eval(a, f, e, sp)?;
                self.update(a, f, p, sp, false, |slot| match slot {
                    Value::Set(s) => {
                        Rc::make_mut(s).insert(v);
                        Ok(())
                    }
                    _ => Err("add to a non-set".into()),
                })?;
            }
            K::Remove(p, e) => {
                let k = self.eval(a, f, e, sp)?;
                self.update(a, f, p, sp, false, |slot| match (slot, k) {
                    (Value::Map(m), k) => {
                        Rc::make_mut(m).remove(&k);
                        Ok(())
                    }
                    (Value::Set(s), k) => {
                        Rc::make_mut(s).remove(&k);
                        Ok(())
                    }
                    (Value::Seq(s), Value::Int(i)) if i >= 0 && (i as usize) < s.len() => {
                        Rc::make_mut(s).remove(i as usize);
                        Ok(())
                    }
                    (Value::Seq(s), Value::Int(i)) => {
                        Err(format!("remove at {i} is out of range (size {})", s.len()))
                    }
                    _ => Err("remove from a non-collection".into()),
                })?;
            }
            K::If(arms, els) => {
                for (c, b) in arms {
                    if self.eval(a, f, c, sp)?.as_bool() {
                        return self.block(a, f, b);
                    }
                }
                return self.block(a, f, els);
            }
            K::While(c, b) => {
                while self.eval(a, f, c, sp)?.as_bool() {
                    match self.block(a, f, b)? {
                        Flow::Break => break,
                        Flow::Next | Flow::Continue => {}
                        other => return Ok(other),
                    }
                }
            }
            K::BreakUnless(c) => {
                if !self.eval(a, f, c, sp)?.as_bool() {
                    return Ok(Flow::Break);
                }
            }
            K::Foreach(i, c, b) => {
                let items: Rc<Vec<Value>> = match self.eval(a, f, c, sp)? {
                    Value::Seq(s) => s,
                    Value::Set(s) => Rc::new(s.iter().cloned().collect()),
                    Value::Map(m) => Rc::new(m.keys().cloned().collect()),
                    _ => Rc::default(),
                };
                for x in items.iter() {
                    f[*i as usize] = x.clone();
                    match self.block(a, f, b)? {
                        Flow::Break => break,
                        Flow::Next | Flow::Continue => {}
                        other => return Ok(other),
                    }
                }
            }
            K::Break => return Ok(Flow::Break),
            K::Continue => return Ok(Flow::Continue),
            K::Return(e) => {
                let v = match e {
                    Some(e) => self.eval(a, f, e, sp)?,
                    None => Value::Null,
                };
                return Ok(Flow::Return(v));
            }
            K::Send(t, ev, p) => {
                let target = self.eval(a, f, t, sp)?;
                let payload = match p {
                    Some(p) => self.eval(a, f, p, sp)?,
                    None => Value::Null,
                };
                let Value::Machine(id) = target else {
                    let name = self.event_name(*ev);
                    return Err(self.error(a, sp, format!("sends {name} to null")));
                };
                let ev = Ev { id: *ev, payload };
                if let Actor::Machine(m) = a {
                    let state = self.machines[m].state;
                    self.machines[m].outbox.push_back(Action::Send {
                        target: id,
                        ev,
                        state,
                        span: sp,
                    });
                }
            }
            K::Raise(ev, p) => {
                let payload = match p {
                    Some(p) => self.eval(a, f, p, sp)?,
                    None => Value::Null,
                };
                let ev = Ev { id: *ev, payload };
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
                return Ok(Flow::Leave(Trans::Raise(ev)));
            }
            K::Announce(ev, p) => {
                let payload = match p {
                    Some(p) => self.eval(a, f, p, sp)?,
                    None => Value::Null,
                };
                let ev = Ev { id: *ev, payload };
                match a {
                    Actor::Machine(m) => {
                        let state = self.machines[m].state;
                        self.machines[m].outbox.push_back(Action::Announce {
                            ev,
                            state,
                            span: sp,
                        });
                    }
                    _ => self.notify(&ev)?,
                }
            }
            K::Halt => return Ok(Flow::Leave(Trans::Halt)),
            K::Goto(st) => return Ok(Flow::Leave(Trans::Goto(*st))),
            K::Assert(c, m) => {
                if !self.eval(a, f, c, sp)?.as_bool() {
                    let msg = match m {
                        Some(m) => match self.eval(a, f, m, sp)? {
                            Value::Str(s) => s.to_string(),
                            _ => String::new(),
                        },
                        None => String::new(),
                    };
                    let message = if msg.is_empty() {
                        "Assertion Failed".to_string()
                    } else {
                        format!("Assertion Failed: {msg}")
                    };
                    return Err(self.fail("assertion", message, a, sp));
                }
            }
            K::Print(e) => {
                self.eval(a, f, e, sp)?;
            }
            K::Eval(e) => {
                self.eval(a, f, e, sp)?;
            }
        }
        Ok(Flow::Next)
    }

    // ---- machines --------------------------------------------------------------------

    fn create(&mut self, decl: Ix, payload: Value, creator: Actor) -> Value {
        let code = self.code;
        let m = &code.machines[decl as usize];
        self.machines.push(Mach {
            decl,
            state: m.start,
            vars: m.vars.clone(),
            queue: VecDeque::new(),
            outbox: VecDeque::new(),
            born: false,
            ready: Default::default(),
            start: Some(payload),
            halted: false,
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

    fn run_handler(&mut self, a: Actor, body: &Body, payload: Value) -> R<Flow> {
        let mut frame = self.frame(body);
        if body.takes_param {
            frame[0] = payload;
        }
        let flow = self.block(a, &mut frame, &body.stmts)?;
        self.release(frame);
        match flow {
            Flow::Leave(t) => Ok(Flow::Leave(t)),
            _ => Ok(Flow::Next),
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
                let msg = format!(
                    "{} received event '{}' that cannot be handled in state '{}'",
                    self.actor_name(a).unwrap_or_default(),
                    self.event_name(ev.id),
                    self.state_name(a).unwrap_or_default()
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
                self.record(|rt| Step {
                    kind: "send",
                    machine: rt.actor_name(a),
                    state: state_name(state),
                    event: Some(rt.event_name(ev.id)),
                    target: Some(rt.machine_name(target)),
                    payload: rt.payload_json(&ev),
                    text: String::new(),
                    span,
                });
                self.notify(&ev)?;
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

    /// Runs machine `m` to its next scheduling point.
    fn step(&mut self, m: usize) -> R<()> {
        let a = Actor::Machine(m);
        if let Some(action) = self.machines[m].outbox.pop_front() {
            return self.deliver(m, action);
        }
        if let Some(payload) = self.machines[m].start.take() {
            let s = self.machines[m].state;
            return self.enter(a, s, payload);
        }
        let Some(ev) = self.dequeue(m) else {
            return Ok(());
        };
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
                if let Some(i) = (0..self.monitors.len()).find(|&i| self.hot(i)) {
                    return Err(self.liveness(i, true));
                }
                return Ok(());
            }
            if self.steps >= limits.max_steps {
                self.enabled = enabled;
                return Ok(());
            }
            let m = match &mut self.pct {
                Some(p) => p.pick(&mut self.rng, self.machines.len(), &enabled, self.steps),
                None => enabled[self.rng.below(enabled.len())],
            };
            self.enabled = enabled;
            self.dirty.push(m);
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
