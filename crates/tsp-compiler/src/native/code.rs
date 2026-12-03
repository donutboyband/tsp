//! The IR resolved for running: names become indices (locals to frame slots, vars,
//! functions, events, states, enum members), tuple fields become positions, and format
//! strings are parsed once.

use std::collections::HashMap;
use std::rc::Rc;

use super::value::Value;
use crate::diag::TsSpan;
use crate::ir::{self, BinOp, Expr, StmtKind, UnOp};
use crate::lower::INIT_STATE;
use crate::ty::Ty;

pub type Ix = u32;

#[derive(Debug)]
pub enum E {
    Const(Value),
    Local(Ix),
    Var(Ix),
    This,
    Nondet,
    /// `choose(n)` or an element of a collection.
    Choose(Box<E>),
    Field(Box<E>, Ix),
    /// A seq element by index (`map` false), or a map value by key.
    Index(Box<E>, Box<E>, bool),
    Tuple(Vec<E>),
    Not(Box<E>),
    Neg(Box<E>),
    Bin(BinOp, Box<E>, Box<E>),
    In(Box<E>, Box<E>),
    Size(Box<E>),
    Keys(Box<E>),
    Values(Box<E>),
    Format(Rc<[Piece]>, Vec<E>),
    EnumName(Ix, Box<E>),
    /// A ctx helper of the running machine.
    CallHelper(Ix, Vec<E>),
    /// A module-level function.
    CallFun(Ix, Vec<E>),
    New(Ix, Option<Box<E>>),
}

/// A piece of a format string.
#[derive(Debug)]
pub enum Piece {
    Text(String),
    Arg(usize),
}

/// Where an assignment writes.
#[derive(Debug)]
pub enum Place {
    Local(Ix),
    Var(Ix),
    Field(Box<Place>, Ix),
    /// A seq element (`map` false) or a map entry.
    Index(Box<Place>, E, bool),
}

#[derive(Debug)]
pub struct S {
    pub span: Option<TsSpan>,
    pub kind: K,
}

#[derive(Debug)]
pub enum K {
    Assign(Place, E),
    Insert(Place, E, E),
    Add(Place, E),
    Remove(Place, E),
    If(Vec<(E, Vec<S>)>, Vec<S>),
    While(E, Vec<S>),
    BreakUnless(E),
    Foreach(Ix, E, Vec<S>),
    Break,
    Continue,
    Return(Option<E>),
    Send(E, Ix, Option<E>),
    Raise(Ix, Option<E>),
    Announce(Ix, Option<E>),
    Halt,
    Goto(Ix),
    Assert(E, Option<E>),
    Print(E),
    Eval(E),
    /// Continue at block `i` of the body.
    Jump(Ix),
    /// Stop the handler until an event of `Body::suspends[i]` arrives.
    Suspend(Ix),
}

/// How a suspended handler resumes on one event.
#[derive(Debug)]
pub struct Resume {
    pub event: Ix,
    /// The slot that gets the payload.
    pub slot: Option<Ix>,
    pub block: Ix,
    pub span: TsSpan,
}

/// A function or handler body.
#[derive(Debug)]
pub struct Body {
    /// Frame size: parameters first, then locals.
    pub slots: usize,
    /// Default values of the locals, by slot (parameters' entries are unused).
    pub init: Vec<Value>,
    pub stmts: Vec<S>,
    pub span: TsSpan,
    /// The handler takes the event payload (or the `ctx.new` fields) in slot 0.
    pub takes_param: bool,
    /// `stmts` compiled to closures ([`super::compile`]).
    pub run: super::compile::Compiled,
    /// Continuation blocks of a handler with a `receive` ([`super::split`]), and their
    /// compiled code.
    pub blocks: Vec<Vec<S>>,
    pub block_runs: Vec<super::compile::Compiled>,
    /// The waits its `Suspend`s name.
    pub suspends: Vec<Vec<Resume>>,
}

#[derive(Debug)]
pub struct Fun {
    pub name: String,
    pub params: usize,
    pub ret: Ty,
    pub body: Body,
    /// Calls are cached within a schedule ([`super::memo`]).
    pub memo: bool,
}

#[derive(Debug)]
pub enum Handler {
    Do(Body),
    Ignore,
    Defer,
}

#[derive(Debug)]
pub struct State {
    pub name: String,
    pub span: TsSpan,
    pub hot: bool,
    pub cold: bool,
    /// A blocking wait: ending a run here is a deadlock.
    pub waiting: bool,
    pub entry: Option<Body>,
    pub exit: Option<Body>,
    /// By event index.
    pub on: Vec<Option<Handler>>,
}

#[derive(Debug)]
pub struct Machine {
    pub name: String,
    pub span: TsSpan,
    pub is_spec: bool,
    /// By event index: whether the spec observes it.
    pub observes: Vec<bool>,
    pub vars: Vec<Value>,
    pub helpers: Vec<Fun>,
    pub states: Vec<State>,
    /// The state a new instance starts in (the hidden init state when there is one).
    pub start: Ix,
}

#[derive(Debug)]
pub struct Test {
    pub name: String,
    pub main: Ix,
    pub specs: Vec<Ix>,
}

#[derive(Debug)]
pub struct Code {
    pub events: Vec<(String, Ty)>,
    pub enums: Vec<(String, Vec<String>)>,
    pub funs: Vec<Fun>,
    pub machines: Vec<Machine>,
    pub tests: Vec<Test>,
}

/// The default value of `ty`.
pub fn default_value(ty: &Ty, enums: &[(String, Vec<String>)]) -> Value {
    match ty {
        Ty::Int => Value::Int(0),
        Ty::Float => Value::Float(0.0),
        Ty::Bool => Value::Bool(false),
        Ty::Str => Value::Str("".into()),
        Ty::Machine | Ty::Null | Ty::Void => Value::Null,
        Ty::Enum(n) => Value::Enum(enums.iter().position(|(e, _)| e == n).unwrap_or(0) as Ix, 0),
        Ty::Tuple(fs) => Value::Tuple(Rc::new(
            fs.iter().map(|(_, t)| default_value(t, enums)).collect(),
        )),
        Ty::Seq(_) => Value::Seq(Rc::default()),
        Ty::Set(_) => Value::Set(Rc::default()),
        Ty::Map(..) => Value::Map(Rc::default()),
    }
}

/// Parses a P format string: `{n}` placeholders, `{{` and `}}` for braces.
fn parse_format(fmt: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '{' => {
                let mut n = String::new();
                for d in chars.by_ref() {
                    if d == '}' {
                        break;
                    }
                    n.push(d);
                }
                if !text.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut text)));
                }
                out.push(Piece::Arg(n.parse().unwrap_or(0)));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    out
}

struct Resolver<'p> {
    prog: &'p ir::Program,
    event_ix: HashMap<&'p str, Ix>,
    fun_ix: HashMap<&'p str, Ix>,
    machine_ix: HashMap<&'p str, Ix>,
}

/// One body being resolved: its slots and the machine it runs in.
struct Scope<'p> {
    slots: HashMap<String, (Ix, Ty)>,
    machine: Option<&'p ir::Machine>,
    states: HashMap<&'p str, Ix>,
    helper_ix: HashMap<&'p str, Ix>,
}

type R<T> = Result<T, String>;

impl<'p> Resolver<'p> {
    fn enum_ix(&self, name: &str) -> Ix {
        self.prog
            .enums
            .iter()
            .position(|(n, _)| n == name)
            .unwrap_or(0) as Ix
    }

    fn event(&self, name: &str) -> R<Ix> {
        self.event_ix
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown event `{name}`"))
    }

    fn fun_sig(&self, sc: &Scope<'p>, name: &str) -> Option<(bool, Ix, &'p ir::Fun)> {
        if let (Some(m), Some(&i)) = (sc.machine, sc.helper_ix.get(name)) {
            return Some((true, i, &m.funs[i as usize]));
        }
        let i = *self.fun_ix.get(name)?;
        Some((false, i, &self.prog.funs[i as usize]))
    }

    fn var(&self, sc: &Scope<'p>, name: &str) -> R<(Ix, Ty)> {
        let m = sc.machine.ok_or("a var outside a machine")?;
        m.vars
            .iter()
            .position(|v| v.name == name)
            .map(|i| (i as Ix, m.vars[i].ty.clone()))
            .ok_or_else(|| format!("`{}` has no var `{name}`", m.name))
    }

    fn expr(&self, sc: &Scope<'p>, e: &Expr) -> R<(E, Ty)> {
        let b = |x: E| Box::new(x);
        Ok(match e {
            Expr::Int(n) => (E::Const(Value::Int(*n)), Ty::Int),
            Expr::Float(f) => (E::Const(Value::Float(*f)), Ty::Float),
            Expr::Bool(v) => (E::Const(Value::Bool(*v)), Ty::Bool),
            Expr::Str(s) => (E::Const(Value::Str(s.as_str().into())), Ty::Str),
            Expr::Null => (E::Const(Value::Null), Ty::Null),
            Expr::Enum(en, m) => {
                let e = self.enum_ix(en);
                let i = self.prog.enums[e as usize]
                    .1
                    .iter()
                    .position(|x| x == m)
                    .ok_or_else(|| format!("`{en}` has no member `{m}`"))?;
                (E::Const(Value::Enum(e, i as Ix)), Ty::Enum(en.clone()))
            }
            Expr::Default(t) => (E::Const(default_value(t, &self.prog.enums)), t.clone()),
            Expr::Local(n) => {
                let (i, t) = sc
                    .slots
                    .get(n)
                    .cloned()
                    .ok_or_else(|| format!("unknown local `{n}`"))?;
                (E::Local(i), t)
            }
            Expr::Var(n) => {
                let (i, t) = self.var(sc, n)?;
                (E::Var(i), t)
            }
            Expr::This => (E::This, Ty::Machine),
            Expr::Nondet => (E::Nondet, Ty::Bool),
            Expr::Choose(x) => {
                let (x, t) = self.expr(sc, x)?;
                let el = match &t {
                    Ty::Int => Ty::Int,
                    t => t.element().ok_or("choose from a non-collection")?,
                };
                (E::Choose(b(x)), el)
            }
            Expr::Field(x, f) => {
                let (x, t) = self.expr(sc, x)?;
                let Ty::Tuple(fs) = &t else {
                    return Err(format!("field `{f}` of a {}", t.ts()));
                };
                let i = fs
                    .iter()
                    .position(|(n, _)| n == f)
                    .ok_or_else(|| format!("no field `{f}`"))?;
                (E::Field(b(x), i as Ix), fs[i].1.clone())
            }
            Expr::Index(x, k) => {
                let (x, t) = self.expr(sc, x)?;
                let (k, _) = self.expr(sc, k)?;
                match t {
                    // A set by position, which only the receive pass writes.
                    Ty::Seq(el) | Ty::Set(el) => (E::Index(b(x), b(k), false), *el),
                    Ty::Map(_, v) => (E::Index(b(x), b(k), true), *v),
                    t => return Err(format!("indexing a {}", t.ts())),
                }
            }
            Expr::Tuple(fs) => {
                let mut es = Vec::new();
                let mut ts = Vec::new();
                for (n, x) in fs {
                    let (x, t) = self.expr(sc, x)?;
                    es.push(x);
                    ts.push((n.clone(), t));
                }
                (E::Tuple(es), Ty::Tuple(ts))
            }
            Expr::Unary(UnOp::Not, x) => (E::Not(b(self.expr(sc, x)?.0)), Ty::Bool),
            Expr::Unary(UnOp::Neg, x) => {
                let (x, t) = self.expr(sc, x)?;
                (E::Neg(b(x)), t)
            }
            Expr::Binary(op, l, r) => {
                let (l, lt) = self.expr(sc, l)?;
                let (r, _) = self.expr(sc, r)?;
                let t = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => lt,
                    _ => Ty::Bool,
                };
                (E::Bin(*op, b(l), b(r)), t)
            }
            Expr::Paren(x) => self.expr(sc, x)?,
            Expr::In(x, c) => {
                let (x, _) = self.expr(sc, x)?;
                let (c, _) = self.expr(sc, c)?;
                (E::In(b(x), b(c)), Ty::Bool)
            }
            Expr::Size(x) => (E::Size(b(self.expr(sc, x)?.0)), Ty::Int),
            Expr::Keys(x) => {
                let (x, t) = self.expr(sc, x)?;
                let Ty::Map(k, _) = t else {
                    return Err("keys of a non-map".into());
                };
                (E::Keys(b(x)), Ty::Seq(k))
            }
            Expr::Values(x) => {
                let (x, t) = self.expr(sc, x)?;
                let Ty::Map(_, v) = t else {
                    return Err("values of a non-map".into());
                };
                (E::Values(b(x)), Ty::Seq(v))
            }
            Expr::Format(fmt, args) => {
                let args = args
                    .iter()
                    .map(|a| self.expr(sc, a).map(|x| x.0))
                    .collect::<R<Vec<_>>>()?;
                (E::Format(parse_format(fmt).into(), args), Ty::Str)
            }
            Expr::EnumName(en, x) => (
                E::EnumName(self.enum_ix(en), b(self.expr(sc, x)?.0)),
                Ty::Str,
            ),
            Expr::Call(name, args) => {
                let (helper, i, f) = self
                    .fun_sig(sc, name)
                    .ok_or_else(|| format!("unknown function `{name}`"))?;
                let args = args
                    .iter()
                    .map(|a| self.expr(sc, a).map(|x| x.0))
                    .collect::<R<Vec<_>>>()?;
                let call = if helper {
                    E::CallHelper(i, args)
                } else {
                    E::CallFun(i, args)
                };
                (call, f.ret.clone())
            }
            Expr::New(m, init) => {
                let i = *self
                    .machine_ix
                    .get(m.as_str())
                    .ok_or_else(|| format!("unknown machine `{m}`"))?;
                let init = match init {
                    Some(x) => Some(b(self.expr(sc, x)?.0)),
                    None => None,
                };
                (E::New(i, init), Ty::Machine)
            }
        })
    }

    fn place(&self, sc: &Scope<'p>, e: &Expr) -> R<(Place, Ty)> {
        Ok(match e {
            Expr::Local(n) => {
                let (i, t) = sc
                    .slots
                    .get(n)
                    .cloned()
                    .ok_or_else(|| format!("unknown local `{n}`"))?;
                (Place::Local(i), t)
            }
            Expr::Var(n) => {
                let (i, t) = self.var(sc, n)?;
                (Place::Var(i), t)
            }
            Expr::Field(x, f) => {
                let (p, t) = self.place(sc, x)?;
                let Ty::Tuple(fs) = &t else {
                    return Err(format!("field `{f}` of a {}", t.ts()));
                };
                let i = fs
                    .iter()
                    .position(|(n, _)| n == f)
                    .ok_or_else(|| format!("no field `{f}`"))?;
                (Place::Field(Box::new(p), i as Ix), fs[i].1.clone())
            }
            Expr::Index(x, k) => {
                let (p, t) = self.place(sc, x)?;
                let (k, _) = self.expr(sc, k)?;
                match t {
                    Ty::Seq(el) => (Place::Index(Box::new(p), k, false), *el),
                    Ty::Map(_, v) => (Place::Index(Box::new(p), k, true), *v),
                    t => return Err(format!("indexing a {}", t.ts())),
                }
            }
            Expr::Paren(x) => self.place(sc, x)?,
            other => return Err(format!("can't assign to {other:?}")),
        })
    }

    fn opt(&self, sc: &Scope<'p>, e: &Option<Expr>) -> R<Option<E>> {
        e.as_ref()
            .map(|x| self.expr(sc, x).map(|r| r.0))
            .transpose()
    }

    fn stmts(&self, sc: &Scope<'p>, ss: &[ir::Stmt]) -> R<Vec<S>> {
        // Site markers only matter in emitted P; spans name calls here.
        ss.iter()
            .filter(|s| !matches!(s.kind, StmtKind::Site(_)))
            .map(|s| self.stmt(sc, s))
            .collect()
    }

    fn stmt(&self, sc: &Scope<'p>, s: &ir::Stmt) -> R<S> {
        let kind = match &s.kind {
            StmtKind::Assign(p, v) => K::Assign(self.place(sc, p)?.0, self.expr(sc, v)?.0),
            StmtKind::Insert(p, i, v) => K::Insert(
                self.place(sc, p)?.0,
                self.expr(sc, i)?.0,
                self.expr(sc, v)?.0,
            ),
            StmtKind::Add(p, v) => K::Add(self.place(sc, p)?.0, self.expr(sc, v)?.0),
            StmtKind::Remove(p, v) => K::Remove(self.place(sc, p)?.0, self.expr(sc, v)?.0),
            StmtKind::If { arms, els } => {
                let arms = arms
                    .iter()
                    .map(|a| Ok((self.expr(sc, &a.cond)?.0, self.stmts(sc, &a.body)?)))
                    .collect::<R<Vec<_>>>()?;
                let els = match els {
                    Some((b, _)) => self.stmts(sc, b)?,
                    None => Vec::new(),
                };
                K::If(arms, els)
            }
            StmtKind::While(c, b) => K::While(self.expr(sc, c)?.0, self.stmts(sc, b)?),
            StmtKind::BreakUnless(c) => K::BreakUnless(self.expr(sc, c)?.0),
            StmtKind::Foreach(v, c, b) => {
                let (i, _) = sc
                    .slots
                    .get(v)
                    .cloned()
                    .ok_or_else(|| format!("unknown loop variable `{v}`"))?;
                K::Foreach(i, self.expr(sc, c)?.0, self.stmts(sc, b)?)
            }
            StmtKind::Break => K::Break,
            StmtKind::Continue => K::Continue,
            StmtKind::Return(e) => K::Return(self.opt(sc, e)?),
            StmtKind::Send {
                target,
                event,
                payload,
            } => K::Send(
                self.expr(sc, target)?.0,
                self.event(event)?,
                self.opt(sc, payload)?,
            ),
            StmtKind::Raise { event, payload } => {
                K::Raise(self.event(event)?, self.opt(sc, payload)?)
            }
            StmtKind::Announce { event, payload } => {
                K::Announce(self.event(event)?, self.opt(sc, payload)?)
            }
            StmtKind::Halt => K::Halt,
            StmtKind::Goto(st) => K::Goto(
                *sc.states
                    .get(st.as_str())
                    .ok_or_else(|| format!("unknown state `{st}`"))?,
            ),
            StmtKind::Assert(c, m) => K::Assert(self.expr(sc, c)?.0, self.opt(sc, m)?),
            StmtKind::Print(e) => K::Print(self.expr(sc, e)?.0),
            StmtKind::Site(_) => unreachable!("filtered by stmts"),
            StmtKind::Expr(e) => K::Eval(self.expr(sc, e)?.0),
            StmtKind::Jump(i) => K::Jump(*i),
            StmtKind::Suspend(i) => K::Suspend(*i),
            StmtKind::Receive(_) => unreachable!("removed by the receive pass"),
        };
        Ok(S { span: s.span, kind })
    }

    /// A body whose frame holds `params` and then the body's own locals.
    fn body(
        &self,
        machine: Option<&'p ir::Machine>,
        params: &[(String, Ty)],
        b: &ir::Body,
        span: TsSpan,
    ) -> R<Body> {
        // Cut the body at its `receive`s; the pass needs the types of locals and vars.
        let ty_of = |e: &Expr| -> Option<Ty> {
            match e {
                Expr::Local(n) => b
                    .param
                    .iter()
                    .chain(params)
                    .chain(&b.locals)
                    .find(|(x, _)| x == n)
                    .map(|(_, t)| t.clone()),
                Expr::Var(n) => machine?
                    .vars
                    .iter()
                    .find(|v| v.name == *n)
                    .map(|v| v.ty.clone()),
                _ => None,
            }
        };
        let funs = machine.map_or(&[][..], |m| &m.funs[..]);
        let split = super::split::split(b, funs, &ty_of);
        let b = &split;
        let mut slots = HashMap::new();
        let mut init = Vec::new();
        let takes_param = b.param.is_some();
        for (n, t) in b.param.iter().chain(params).chain(&b.locals) {
            slots.insert(n.clone(), (init.len() as Ix, t.clone()));
            init.push(default_value(t, &self.prog.enums));
        }
        let mut sc = Scope {
            slots,
            machine,
            states: HashMap::new(),
            helper_ix: HashMap::new(),
        };
        if let Some(m) = machine {
            let base = usize::from(m.init.is_some());
            if m.init.is_some() {
                sc.states.insert(INIT_STATE, 0);
            }
            for (i, s) in m.states.iter().enumerate() {
                sc.states.insert(s.name.as_str(), (base + i) as Ix);
            }
            for (i, f) in m.funs.iter().enumerate() {
                sc.helper_ix.insert(f.name.as_str(), i as Ix);
            }
        }
        let mut suspends = Vec::new();
        for rs in &b.suspends {
            let mut out = Vec::new();
            for r in rs {
                out.push(Resume {
                    event: self.event(&r.event)?,
                    slot: r.param.as_ref().map(|p| sc.slots[p].0),
                    block: r.block,
                    span: r.span,
                });
            }
            suspends.push(out);
        }
        Ok(Body {
            slots: init.len(),
            init,
            stmts: self.stmts(&sc, &b.stmts)?,
            span,
            takes_param,
            run: Default::default(),
            blocks: b
                .blocks
                .iter()
                .map(|bl| self.stmts(&sc, bl))
                .collect::<R<_>>()?,
            block_runs: Vec::new(),
            suspends,
        })
    }

    fn fun(&self, machine: Option<&'p ir::Machine>, f: &ir::Fun) -> R<Fun> {
        Ok(Fun {
            name: f.name.clone(),
            params: f.params.len(),
            ret: f.ret.clone(),
            body: self.body(machine, &f.params, &f.body, f.span)?,
            memo: false,
        })
    }

    fn machine(&self, m: &'p ir::Machine) -> R<Machine> {
        let nev = self.prog.events.len();
        let handler_body = |h: &ir::Handler| self.body(Some(m), &[], &h.body, h.span);
        let mut states = Vec::new();
        if let Some(init) = &m.init {
            states.push(State {
                name: INIT_STATE.into(),
                span: m.initial_span,
                hot: false,
                cold: false,
                waiting: false,
                entry: Some(handler_body(init)?),
                exit: None,
                on: (0..nev).map(|_| None).collect(),
            });
        }
        for s in &m.states {
            let mut on: Vec<Option<Handler>> = (0..nev).map(|_| None).collect();
            for (ev, h) in &s.on {
                on[self.event(ev)? as usize] = Some(Handler::Do(handler_body(h)?));
            }
            for (ev, _) in &s.ignore {
                on[self.event(ev)? as usize] = Some(Handler::Ignore);
            }
            for (ev, _) in &s.defer {
                on[self.event(ev)? as usize] = Some(Handler::Defer);
            }
            states.push(State {
                name: s.name.clone(),
                span: s.span,
                hot: s.hot,
                cold: s.cold,
                waiting: s.waiting,
                entry: s.entry.as_ref().map(handler_body).transpose()?,
                exit: s.exit.as_ref().map(handler_body).transpose()?,
                on,
            });
        }
        let start = if m.init.is_some() {
            0
        } else {
            m.states
                .iter()
                .position(|s| s.name == m.initial)
                .ok_or_else(|| format!("`{}` has no state `{}`", m.name, m.initial))?
        };
        let mut observes = vec![false; nev];
        for ev in &m.observes {
            observes[self.event(ev)? as usize] = true;
        }
        Ok(Machine {
            name: m.name.clone(),
            span: m.span,
            is_spec: m.is_spec,
            observes,
            vars: m
                .vars
                .iter()
                .map(|v| default_value(&v.ty, &self.prog.enums))
                .collect(),
            helpers: m
                .funs
                .iter()
                .map(|f| self.fun(Some(m), f))
                .collect::<R<_>>()?,
            states,
            start: start as Ix,
        })
    }
}

/// Resolves `prog` for running.
pub fn resolve(prog: &ir::Program) -> Result<Code, String> {
    let r = Resolver {
        prog,
        event_ix: prog
            .events
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.as_str(), i as Ix))
            .collect(),
        fun_ix: prog
            .funs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str(), i as Ix))
            .collect(),
        machine_ix: prog
            .machines
            .iter()
            .enumerate()
            .map(|(i, m)| (m.name.as_str(), i as Ix))
            .collect(),
    };
    let machine_of = |n: &str| {
        r.machine_ix
            .get(n)
            .copied()
            .ok_or_else(|| format!("unknown machine `{n}`"))
    };
    let mut code = Code {
        events: prog
            .events
            .iter()
            .map(|e| (e.name.clone(), e.payload.clone()))
            .collect(),
        enums: prog.enums.clone(),
        funs: prog.funs.iter().map(|f| r.fun(None, f)).collect::<R<_>>()?,
        machines: prog
            .machines
            .iter()
            .map(|m| r.machine(m))
            .collect::<R<_>>()?,
        tests: prog
            .tests
            .iter()
            .map(|t| {
                Ok(Test {
                    name: t.name.clone(),
                    main: machine_of(&t.main)?,
                    specs: t.asserts.iter().map(|s| machine_of(s)).collect::<R<_>>()?,
                })
            })
            .collect::<R<_>>()?,
    };
    super::memo::analyze(&mut code);
    super::compile::compile(&mut code);
    Ok(code)
}
