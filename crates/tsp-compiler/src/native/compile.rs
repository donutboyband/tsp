//! Compiles resolved code to closures, once per check, so running a statement calls
//! code built for it instead of matching on its syntax each time.
//!
//! Expressions become `Ex` closures that produce a value. Expressions that name a stored
//! value (a local, a var, or a field or element of one) also get a reader (`Rd`), which
//! returns a reference without copying, for comparisons, sizes, membership and the next
//! step of a path. Statements become `St` closures that return how control continues.
//! The machinery around them (queues, transitions, specs, scheduling) stays in `run`.

use std::rc::Rc;

use super::code::{Body, Code, Handler, Ix, Piece, Place, E, K, S};
use super::run::{Actor, Flow, PathStep, Runtime, Trans, R};
use super::value::Value;
use crate::diag::TsSpan;
use crate::ir::BinOp;

type Sp = Option<TsSpan>;
type Frame = Vec<Value>;

/// An expression: its value.
pub(super) type Ex = Box<dyn Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<Value>>;
/// A stored value an expression names, by reference; `None` if it isn't there (the `Ex`
/// then reports why).
type Rd = Rc<dyn for<'v, 'c> Fn(&'v Runtime<'c>, Actor, &'v [Value]) -> Option<&'v Value>>;
/// A statement: how control continues after it.
pub(super) type St = Box<dyn Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<Flow>>;

/// A body's compiled statements.
#[derive(Default)]
pub struct Compiled(pub(super) Option<St>);

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "<compiled>"
        } else {
            "<not compiled>"
        })
    }
}

fn ex<F>(f: F) -> Ex
where
    F: Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<Value> + 'static,
{
    Box::new(f)
}

fn rd<F>(f: F) -> Rd
where
    F: for<'v, 'c> Fn(&'v Runtime<'c>, Actor, &'v [Value]) -> Option<&'v Value> + 'static,
{
    Rc::new(f)
}

fn st<F>(f: F) -> St
where
    F: Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<Flow> + 'static,
{
    Box::new(f)
}

/// Compiles every body in `code`.
pub fn compile(code: &mut Code) {
    fn body(b: &mut Body) {
        b.run = Compiled(Some(block(&b.stmts)));
    }
    for f in &mut code.funs {
        body(&mut f.body);
    }
    for m in &mut code.machines {
        for f in &mut m.helpers {
            body(&mut f.body);
        }
        for s in &mut m.states {
            if let Some(b) = &mut s.entry {
                body(b);
            }
            if let Some(b) = &mut s.exit {
                body(b);
            }
            for h in s.on.iter_mut().flatten() {
                if let Handler::Do(b) = h {
                    body(b);
                }
            }
        }
    }
}

// ---- expressions ---------------------------------------------------------------------

/// A reader for `e`, if it names a stored value.
fn reader(e: &E) -> Option<Rd> {
    Some(match e {
        E::Local(i) => {
            let i = *i as usize;
            rd(move |_, _, f| f.get(i))
        }
        E::Var(i) => {
            let i = *i as usize;
            rd(move |rt, a, _| rt.vars_ref(a)?.get(i))
        }
        E::Field(x, i) => {
            let x = reader(x)?;
            let i = *i as usize;
            rd(move |rt, a, f| match x(rt, a, f)? {
                Value::Tuple(t) => t.get(i),
                _ => None,
            })
        }
        E::Index(x, k, _) => {
            let x = reader(x)?;
            match &**k {
                E::Const(k) => {
                    let k = k.clone();
                    rd(move |rt, a, f| lookup(x(rt, a, f)?, &k))
                }
                k => {
                    let k = reader(k)?;
                    rd(move |rt, a, f| lookup(x(rt, a, f)?, k(rt, a, f)?))
                }
            }
        }
        _ => return None,
    })
}

fn lookup<'v>(c: &'v Value, k: &Value) -> Option<&'v Value> {
    match (c, k) {
        (Value::Seq(s), Value::Int(i)) => s.get(usize::try_from(*i).ok()?),
        (Value::Map(m), k) => m.get(k),
        _ => None,
    }
}

fn exprs(es: &[E], sp: Sp) -> Vec<Ex> {
    es.iter().map(|e| expr(e, sp)).collect()
}

fn opt(e: &Option<E>, sp: Sp) -> Option<Ex> {
    e.as_ref().map(|e| expr(e, sp))
}

/// `e` as a closure; `sp` locates its errors (the statement it is in).
fn expr(e: &E, sp: Sp) -> Ex {
    // A stored value: read it in place, else evaluate step by step for the error.
    if let (E::Field(..) | E::Index(..), Some(r)) = (e, reader(e)) {
        let slow = slow(e, sp);
        return ex(move |rt, a, f| {
            if let Some(v) = r(rt, a, f) {
                return Ok(v.clone());
            }
            slow(rt, a, f)
        });
    }
    slow(e, sp)
}

fn slow(e: &E, sp: Sp) -> Ex {
    match e {
        E::Const(v) => {
            let v = v.clone();
            ex(move |_, _, _| Ok(v.clone()))
        }
        E::Local(i) => {
            let i = *i as usize;
            ex(move |_, _, f| Ok(f[i].clone()))
        }
        E::Var(i) => {
            let i = *i as usize;
            ex(move |rt, a, _| Ok(rt.vars(a)[i].clone()))
        }
        E::This => ex(|_, a, _| {
            Ok(match a {
                Actor::Machine(m) => Value::Machine(m as u32 + 1),
                _ => Value::Null,
            })
        }),
        E::Nondet => ex(|rt, _, _| Ok(Value::Bool(rt.choose_bool()))),
        E::Choose(x) => {
            let x = expr(x, sp);
            ex(move |rt, a, f| {
                let v = x(rt, a, f)?;
                rt.choose_from(a, v, sp)
            })
        }
        E::Field(x, i) => {
            let x = expr(x, sp);
            let i = *i as usize;
            ex(move |rt, a, f| match x(rt, a, f)? {
                Value::Tuple(t) => Ok(t[i].clone()),
                _ => Err(rt.error(a, sp, "field of a non-tuple")),
            })
        }
        E::Index(x, k, _) => {
            let (x, k) = (expr(x, sp), expr(k, sp));
            ex(move |rt, a, f| {
                let c = x(rt, a, f)?;
                let k = k(rt, a, f)?;
                match lookup(&c, &k) {
                    Some(v) => Ok(v.clone()),
                    None => Err(rt.index_error(a, &c, &k, sp)),
                }
            })
        }
        E::Tuple(es) => {
            let es = exprs(es, sp);
            ex(move |rt, a, f| {
                let mut vs = Vec::with_capacity(es.len());
                for x in &es {
                    vs.push(x(rt, a, f)?);
                }
                Ok(Value::Tuple(Rc::new(vs)))
            })
        }
        E::Not(x) => {
            let x = expr(x, sp);
            ex(move |rt, a, f| Ok(Value::Bool(!x(rt, a, f)?.as_bool())))
        }
        E::Neg(x) => {
            let x = expr(x, sp);
            ex(move |rt, a, f| match x(rt, a, f)? {
                Value::Int(i) => Ok(Value::Int(i.wrapping_neg())),
                Value::Float(v) => Ok(Value::Float(-v)),
                _ => Err(rt.error(a, sp, "negating a non-number")),
            })
        }
        E::Bin(op, l, r) => binary(*op, l, r, sp),
        E::In(x, c) => {
            fn has(x: &Value, c: &Value) -> bool {
                match c {
                    Value::Seq(s) => s.contains(x),
                    Value::Set(s) => s.contains(x),
                    Value::Map(m) => m.contains_key(x),
                    _ => false,
                }
            }
            let (xr, cr) = (reader(x), reader(c));
            let (x, c) = (expr(x, sp), expr(c, sp));
            match (xr, cr) {
                (Some(xr), Some(cr)) => ex(move |rt, a, f| {
                    if let (Some(xv), Some(cv)) = (xr(rt, a, f), cr(rt, a, f)) {
                        return Ok(Value::Bool(has(xv, cv)));
                    }
                    let xv = x(rt, a, f)?;
                    let cv = c(rt, a, f)?;
                    Ok(Value::Bool(has(&xv, &cv)))
                }),
                (None, Some(cr)) => ex(move |rt, a, f| {
                    let xv = x(rt, a, f)?;
                    if let Some(cv) = cr(rt, a, f) {
                        return Ok(Value::Bool(has(&xv, cv)));
                    }
                    let cv = c(rt, a, f)?;
                    Ok(Value::Bool(has(&xv, &cv)))
                }),
                _ => ex(move |rt, a, f| {
                    let xv = x(rt, a, f)?;
                    let cv = c(rt, a, f)?;
                    Ok(Value::Bool(has(&xv, &cv)))
                }),
            }
        }
        E::Size(x) => {
            fn size(v: &Value) -> Value {
                Value::Int(match v {
                    Value::Seq(s) => s.len(),
                    Value::Set(s) => s.len(),
                    Value::Map(m) => m.len(),
                    Value::Str(s) => s.chars().count(),
                    _ => 0,
                } as i64)
            }
            let xr = reader(x);
            let x = expr(x, sp);
            match xr {
                Some(xr) => ex(move |rt, a, f| {
                    if let Some(v) = xr(rt, a, f) {
                        return Ok(size(v));
                    }
                    Ok(size(&x(rt, a, f)?))
                }),
                None => ex(move |rt, a, f| Ok(size(&x(rt, a, f)?))),
            }
        }
        E::Keys(x) => {
            let x = expr(x, sp);
            ex(move |rt, a, f| {
                Ok(match x(rt, a, f)? {
                    Value::Map(m) => Value::Seq(Rc::new(m.keys().cloned().collect())),
                    _ => Value::Seq(Rc::default()),
                })
            })
        }
        E::Values(x) => {
            let x = expr(x, sp);
            ex(move |rt, a, f| {
                Ok(match x(rt, a, f)? {
                    Value::Map(m) => Value::Seq(Rc::new(m.values().cloned().collect())),
                    _ => Value::Seq(Rc::default()),
                })
            })
        }
        E::Format(pieces, args) => {
            let pieces: Rc<[Piece]> = pieces.clone();
            let args = exprs(args, sp);
            ex(move |rt, a, f| {
                let mut vs = Vec::with_capacity(args.len());
                for x in &args {
                    vs.push(x(rt, a, f)?);
                }
                Ok(rt.format(&pieces, &vs))
            })
        }
        E::EnumName(en, x) => {
            let en = *en as usize;
            let x = expr(x, sp);
            ex(move |rt, a, f| {
                Ok(match x(rt, a, f)? {
                    Value::Enum(_, i) => Value::Str(
                        rt.code.enums[en]
                            .1
                            .get(i as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("")
                            .into(),
                    ),
                    _ => Value::Str("".into()),
                })
            })
        }
        E::CallHelper(i, args) => {
            let i = *i as usize;
            let args = exprs(args, sp);
            ex(move |rt, a, f| {
                let Some((decl, _)) = rt.state_of(a) else {
                    return Err(rt.error(a, sp, "a ctx helper outside a machine"));
                };
                let code = rt.code;
                call(
                    rt,
                    a,
                    f,
                    &code.machines[decl as usize].helpers[i].body,
                    &args,
                    a,
                )
            })
        }
        E::CallFun(i, args) => {
            let i = *i as usize;
            let args = exprs(args, sp);
            ex(move |rt, a, f| {
                let code = rt.code;
                call(rt, a, f, &code.funs[i].body, &args, Actor::Pure)
            })
        }
        E::New(decl, init) => {
            let decl = *decl;
            let init = init.as_ref().map(|x| expr(x, sp));
            ex(move |rt, a, f| {
                let payload = match &init {
                    Some(x) => x(rt, a, f)?,
                    None => Value::Null,
                };
                Ok(rt.create(decl, payload, a))
            })
        }
    }
}

/// Runs `body` as `callee` with `args` (evaluated in the caller's frame `f`) in its first
/// slots; its result, or null.
fn call(
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
    body: &Body,
    args: &[Ex],
    callee: Actor,
) -> R<Value> {
    let mut frame = rt.frame(body);
    for (i, x) in args.iter().enumerate() {
        frame[i] = x(rt, a, f)?;
    }
    match rt.run_body(callee, body, &mut frame)? {
        Flow::Return(v) => {
            rt.release(frame);
            Ok(v)
        }
        _ => {
            rt.release(frame);
            Ok(Value::Null)
        }
    }
}

fn compare(op: BinOp, l: &Value, r: &Value) -> bool {
    match op {
        BinOp::Eq => l == r,
        BinOp::Ne => l != r,
        BinOp::Lt => l < r,
        BinOp::Le => l <= r,
        BinOp::Gt => l > r,
        _ => l >= r,
    }
}

fn binary(op: BinOp, l: &E, r: &E, sp: Sp) -> Ex {
    let is_cmp = matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    );
    if is_cmp {
        // Compare stored values in place.
        let (lr, rr) = (reader(l), reader(r));
        let (lc, rc) = (
            matches!(l, E::Const(_)).then(|| l),
            matches!(r, E::Const(_)).then(|| r),
        );
        let (le, re) = (expr(l, sp), expr(r, sp));
        match (lr, rr, lc, rc) {
            (Some(lr), Some(rr), ..) => {
                return ex(move |rt, a, f| {
                    if let (Some(x), Some(y)) = (lr(rt, a, f), rr(rt, a, f)) {
                        return Ok(Value::Bool(compare(op, x, y)));
                    }
                    let (x, y) = (le(rt, a, f)?, re(rt, a, f)?);
                    Ok(Value::Bool(compare(op, &x, &y)))
                })
            }
            (Some(lr), None, _, Some(E::Const(k))) => {
                let k = k.clone();
                return ex(move |rt, a, f| {
                    if let Some(x) = lr(rt, a, f) {
                        return Ok(Value::Bool(compare(op, x, &k)));
                    }
                    let x = le(rt, a, f)?;
                    Ok(Value::Bool(compare(op, &x, &k)))
                });
            }
            (None, Some(rr), Some(E::Const(k)), _) => {
                let k = k.clone();
                return ex(move |rt, a, f| {
                    if let Some(y) = rr(rt, a, f) {
                        return Ok(Value::Bool(compare(op, &k, y)));
                    }
                    let y = re(rt, a, f)?;
                    Ok(Value::Bool(compare(op, &k, &y)))
                });
            }
            _ => {
                return ex(move |rt, a, f| {
                    let (x, y) = (le(rt, a, f)?, re(rt, a, f)?);
                    Ok(Value::Bool(compare(op, &x, &y)))
                })
            }
        }
    }
    let (l, r) = (expr(l, sp), expr(r, sp));
    match op {
        BinOp::And => ex(move |rt, a, f| {
            if !l(rt, a, f)?.as_bool() {
                return Ok(Value::Bool(false));
            }
            r(rt, a, f)
        }),
        BinOp::Or => ex(move |rt, a, f| {
            if l(rt, a, f)?.as_bool() {
                return Ok(Value::Bool(true));
            }
            r(rt, a, f)
        }),
        _ => ex(move |rt, a, f| {
            let x = l(rt, a, f)?;
            let y = r(rt, a, f)?;
            match (op, &x, &y) {
                (BinOp::Add, Value::Int(x), Value::Int(y)) => Ok(Value::Int(x.wrapping_add(*y))),
                (BinOp::Sub, Value::Int(x), Value::Int(y)) => Ok(Value::Int(x.wrapping_sub(*y))),
                _ => rt.binary(op, x, y, a, sp),
            }
        }),
    }
}

// ---- statements ----------------------------------------------------------------------

fn block(ss: &[S]) -> St {
    let mut ss: Vec<St> = ss.iter().map(stmt).collect();
    match ss.len() {
        0 => st(|_, _, _| Ok(Flow::Next)),
        1 => ss.pop().expect("one statement"),
        _ => st(move |rt, a, f| {
            for s in &ss {
                match s(rt, a, f)? {
                    Flow::Next => {}
                    other => return Ok(other),
                }
            }
            Ok(Flow::Next)
        }),
    }
}

/// One step of a compiled assignment path.
enum Step {
    Field(Ix),
    Seq(Ex),
    Map(Ex),
}

/// A place: its root (a local if `true`, else a var) and the steps from it.
struct Path {
    local: bool,
    root: Ix,
    steps: Vec<Step>,
}

fn path(p: &Place, sp: Sp) -> Path {
    match p {
        Place::Local(i) => Path {
            local: true,
            root: *i,
            steps: Vec::new(),
        },
        Place::Var(i) => Path {
            local: false,
            root: *i,
            steps: Vec::new(),
        },
        Place::Field(x, i) => {
            let mut p = path(x, sp);
            p.steps.push(Step::Field(*i));
            p
        }
        Place::Index(x, k, map) => {
            let mut p = path(x, sp);
            let k = expr(k, sp);
            p.steps.push(if *map { Step::Map(k) } else { Step::Seq(k) });
            p
        }
    }
}

/// Applies `op` to the value at `p`; `insert` lets a last map step add the key.
fn update(
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
    p: &Path,
    sp: Sp,
    insert: bool,
    op: impl FnOnce(&mut Value) -> Result<(), String>,
) -> R<()> {
    let mut steps = Vec::with_capacity(p.steps.len());
    for s in &p.steps {
        steps.push(match s {
            Step::Field(i) => PathStep::Field(*i),
            Step::Seq(k) => PathStep::Seq(k(rt, a, f)?),
            Step::Map(k) => PathStep::Map(k(rt, a, f)?),
        });
    }
    rt.update_at(a, f, p.local, p.root, steps, sp, insert, op)
}

fn stmt(s: &S) -> St {
    let sp = s.span;
    match &s.kind {
        K::Assign(Place::Local(i), e) => {
            let i = *i as usize;
            let e = expr(e, sp);
            st(move |rt, a, f| {
                f[i] = e(rt, a, f)?;
                Ok(Flow::Next)
            })
        }
        K::Assign(Place::Var(i), e) => {
            let i = *i as usize;
            let e = expr(e, sp);
            st(move |rt, a, f| {
                let v = e(rt, a, f)?;
                rt.vars(a)[i] = v;
                Ok(Flow::Next)
            })
        }
        K::Assign(p, e) => {
            let (p, e) = (path(p, sp), expr(e, sp));
            st(move |rt, a, f| {
                let v = e(rt, a, f)?;
                update(rt, a, f, &p, sp, true, |slot| {
                    *slot = v;
                    Ok(())
                })?;
                Ok(Flow::Next)
            })
        }
        K::Insert(p, i, e) => {
            let (p, i, e) = (path(p, sp), expr(i, sp), expr(e, sp));
            st(move |rt, a, f| {
                let i = i(rt, a, f)?;
                let v = e(rt, a, f)?;
                update(rt, a, f, &p, sp, false, |slot| match (slot, i) {
                    (Value::Seq(s), Value::Int(i)) if i >= 0 && i as usize <= s.len() => {
                        Rc::make_mut(s).insert(i as usize, v);
                        Ok(())
                    }
                    (Value::Seq(s), Value::Int(i)) => {
                        Err(format!("insert at {i} is out of range (size {})", s.len()))
                    }
                    _ => Err("insert into a non-seq".into()),
                })?;
                Ok(Flow::Next)
            })
        }
        K::Add(p, e) => {
            let (p, e) = (path(p, sp), expr(e, sp));
            st(move |rt, a, f| {
                let v = e(rt, a, f)?;
                update(rt, a, f, &p, sp, false, |slot| match slot {
                    Value::Set(s) => {
                        Rc::make_mut(s).insert(v);
                        Ok(())
                    }
                    _ => Err("add to a non-set".into()),
                })?;
                Ok(Flow::Next)
            })
        }
        K::Remove(p, e) => {
            let (p, e) = (path(p, sp), expr(e, sp));
            st(move |rt, a, f| {
                let k = e(rt, a, f)?;
                update(rt, a, f, &p, sp, false, |slot| match (slot, k) {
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
                Ok(Flow::Next)
            })
        }
        K::If(arms, els) => {
            let arms: Vec<(Ex, St)> = arms.iter().map(|(c, b)| (expr(c, sp), block(b))).collect();
            let els = block(els);
            st(move |rt, a, f| {
                for (c, b) in &arms {
                    if c(rt, a, f)?.as_bool() {
                        return b(rt, a, f);
                    }
                }
                els(rt, a, f)
            })
        }
        K::While(c, b) => {
            let (c, b) = (expr(c, sp), block(b));
            st(move |rt, a, f| {
                while c(rt, a, f)?.as_bool() {
                    match b(rt, a, f)? {
                        Flow::Break => break,
                        Flow::Next | Flow::Continue => {}
                        other => return Ok(other),
                    }
                }
                Ok(Flow::Next)
            })
        }
        K::BreakUnless(c) => {
            let c = expr(c, sp);
            st(move |rt, a, f| {
                Ok(if c(rt, a, f)?.as_bool() {
                    Flow::Next
                } else {
                    Flow::Break
                })
            })
        }
        K::Foreach(i, c, b) => {
            let i = *i as usize;
            let (c, b) = (expr(c, sp), block(b));
            st(move |rt, a, f| {
                let items: Rc<Vec<Value>> = match c(rt, a, f)? {
                    Value::Seq(s) => s,
                    Value::Set(s) => Rc::new(s.iter().cloned().collect()),
                    Value::Map(m) => Rc::new(m.keys().cloned().collect()),
                    _ => Rc::default(),
                };
                for x in items.iter() {
                    f[i] = x.clone();
                    match b(rt, a, f)? {
                        Flow::Break => break,
                        Flow::Next | Flow::Continue => {}
                        other => return Ok(other),
                    }
                }
                Ok(Flow::Next)
            })
        }
        K::Break => st(|_, _, _| Ok(Flow::Break)),
        K::Continue => st(|_, _, _| Ok(Flow::Continue)),
        K::Return(e) => {
            let e = opt(e, sp);
            st(move |rt, a, f| {
                Ok(Flow::Return(match &e {
                    Some(e) => e(rt, a, f)?,
                    None => Value::Null,
                }))
            })
        }
        K::Send(t, ev, p) => {
            let (t, ev, p) = (expr(t, sp), *ev, opt(p, sp));
            st(move |rt, a, f| {
                let target = t(rt, a, f)?;
                let payload = match &p {
                    Some(p) => p(rt, a, f)?,
                    None => Value::Null,
                };
                rt.send(a, target, ev, payload, sp)?;
                Ok(Flow::Next)
            })
        }
        K::Raise(ev, p) => {
            let (ev, p) = (*ev, opt(p, sp));
            st(move |rt, a, f| {
                let payload = match &p {
                    Some(p) => p(rt, a, f)?,
                    None => Value::Null,
                };
                Ok(rt.raise(a, ev, payload, sp))
            })
        }
        K::Announce(ev, p) => {
            let (ev, p) = (*ev, opt(p, sp));
            st(move |rt, a, f| {
                let payload = match &p {
                    Some(p) => p(rt, a, f)?,
                    None => Value::Null,
                };
                rt.announce(a, ev, payload, sp)?;
                Ok(Flow::Next)
            })
        }
        K::Halt => st(|_, _, _| Ok(Flow::Leave(Trans::Halt))),
        K::Goto(s) => {
            let s = *s;
            st(move |_, _, _| Ok(Flow::Leave(Trans::Goto(s))))
        }
        K::Assert(c, m) => {
            let (c, m) = (expr(c, sp), opt(m, sp));
            st(move |rt, a, f| {
                if c(rt, a, f)?.as_bool() {
                    return Ok(Flow::Next);
                }
                let msg = match &m {
                    Some(m) => Some(m(rt, a, f)?),
                    None => None,
                };
                Err(rt.assert_failed(a, msg, sp))
            })
        }
        K::Print(e) | K::Eval(e) => {
            let e = expr(e, sp);
            st(move |rt, a, f| {
                e(rt, a, f)?;
                Ok(Flow::Next)
            })
        }
    }
}
