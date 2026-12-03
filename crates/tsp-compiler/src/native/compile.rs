//! Compiles resolved code to closures, once per check, so running a statement calls
//! code built for it instead of matching on its syntax each time.
//!
//! Expressions become `Ex` closures that produce a value. Operands (`Opnd`) that are
//! constants or name a stored value (a local, a var, or a field or element of one) are
//! read inline instead, by reference without copying where that is enough (comparisons,
//! sizes, membership, the next step of a path), and boolean expressions in conditions
//! compile to `Cd` closures that return a `bool`. Ints take plain `i64` paths before
//! the general ones. Statements become `St` closures that return how control continues.
//! The machinery around them (queues, transitions, specs, scheduling) stays in `run`.

use std::rc::Rc;

use super::code::{Body, Code, Handler, Ix, Piece, Place, E, K, S};
use super::run::{Actor, Flow, PathStep, Runtime, Trans, R};
use super::value::Value;
use crate::diag::TsSpan;
use crate::ir::BinOp;

type Sp = Option<TsSpan>;

type Frame = Vec<Value>;

/// Compiled code producing an `O`.
pub(super) type Fx<O> = Box<dyn Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<O>>;
/// An expression: its value.
pub(super) type Ex = Fx<Value>;
/// A condition: whether it holds.
type Cd = Fx<bool>;
/// A statement: how control continues after it.
pub(super) type St = Fx<Flow>;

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

fn st<F>(f: F) -> St
where
    F: Fn(&mut Runtime<'_>, Actor, &mut Frame) -> R<Flow> + 'static,
{
    Box::new(f)
}

/// Compiles every body in `code`.
pub fn compile(code: &mut Code) {
    fn body(b: &mut Body) {
        let mut uses = stmts_uses(&b.stmts, b.slots);
        for bl in &b.blocks {
            for s in bl {
                stmt_uses(s, &mut uses);
            }
        }
        fuse_keys(&mut b.stmts, &uses);
        for bl in &mut b.blocks {
            fuse_keys(bl, &uses);
        }
        b.run = Compiled(Some(block(&b.stmts)));
        b.block_runs = b
            .blocks
            .iter()
            .map(|bl| Compiled(Some(block(bl))))
            .collect();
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

// ---- fusing `keys` temporaries ----------------------------------------------------------

/// The lowering copies a map's keys into a temporary before looping over them
/// (`coll = keys(m); foreach (x in coll)`). Where that temporary is used nowhere else,
/// loop over `keys(m)` directly, which iterates the map without building the seq. The
/// loop holds its own reference to the map, so changes in the body don't affect it,
/// just as with the copy.
fn fuse_keys(ss: &mut Vec<S>, uses: &[u32]) {
    let mut i = 0;
    while i < ss.len() {
        match &mut ss[i].kind {
            K::If(arms, other) => {
                for (_, b) in arms.iter_mut() {
                    fuse_keys(b, uses);
                }
                fuse_keys(other, uses);
            }
            K::While(_, b) | K::Foreach(_, _, b) => fuse_keys(b, uses),
            _ => {}
        }
        let fusable = i + 1 < ss.len()
            && matches!(
                (&ss[i].kind, &ss[i + 1].kind),
                (K::Assign(Place::Local(c), E::Keys(_)), K::Foreach(_, E::Local(d), _))
                    if c == d && uses[*c as usize] == 2
            );
        if fusable {
            let K::Assign(_, keys) = ss.remove(i).kind else {
                unreachable!()
            };
            if let K::Foreach(_, c, b) = &mut ss[i].kind {
                *c = keys;
                fuse_keys(b, uses);
            }
        }
        i += 1;
    }
}

/// How many times each local slot is named (read or written) in `ss`.
fn stmts_uses(ss: &[S], slots: usize) -> Vec<u32> {
    let mut n = vec![0; slots];
    for s in ss {
        stmt_uses(s, &mut n);
    }
    n
}

fn stmt_uses(s: &S, n: &mut [u32]) {
    let ss = |b: &[S], n: &mut [u32]| b.iter().for_each(|s| stmt_uses(s, n));
    let opt = |e: &Option<E>, n: &mut [u32]| {
        if let Some(e) = e {
            expr_uses(e, n)
        }
    };
    match &s.kind {
        K::Assign(p, e) | K::Add(p, e) | K::Remove(p, e) => {
            place_uses(p, n);
            expr_uses(e, n);
        }
        K::Insert(p, a, b) => {
            place_uses(p, n);
            expr_uses(a, n);
            expr_uses(b, n);
        }
        K::If(arms, other) => {
            for (c, b) in arms {
                expr_uses(c, n);
                ss(b, n);
            }
            ss(other, n);
        }
        K::While(c, b) => {
            expr_uses(c, n);
            ss(b, n);
        }
        K::Foreach(x, c, b) => {
            n[*x as usize] += 1;
            expr_uses(c, n);
            ss(b, n);
        }
        K::BreakUnless(e) | K::Eval(e) | K::Print(e) => expr_uses(e, n),
        K::Assert(e, m) => {
            expr_uses(e, n);
            opt(m, n);
        }
        K::Send(t, _, e) => {
            expr_uses(t, n);
            opt(e, n);
        }
        K::Return(e) | K::Raise(_, e) | K::Announce(_, e) => opt(e, n),
        K::Break | K::Continue | K::Halt | K::Goto(_) | K::Jump(_) | K::Suspend(_) => {}
    }
}

fn place_uses(p: &Place, n: &mut [u32]) {
    match p {
        Place::Local(i) => n[*i as usize] += 1,
        Place::Var(_) => {}
        Place::Field(p, _) => place_uses(p, n),
        Place::Index(p, e, _) => {
            place_uses(p, n);
            expr_uses(e, n);
        }
    }
}

fn expr_uses(e: &E, n: &mut [u32]) {
    match e {
        E::Local(i) => n[*i as usize] += 1,
        E::Const(_) | E::Var(_) | E::This | E::Nondet => {}
        E::Choose(a)
        | E::Field(a, _)
        | E::Not(a)
        | E::Neg(a)
        | E::Size(a)
        | E::Keys(a)
        | E::Values(a)
        | E::EnumName(_, a) => expr_uses(a, n),
        E::Index(a, b, _) | E::Bin(_, a, b) | E::In(a, b) => {
            expr_uses(a, n);
            expr_uses(b, n);
        }
        E::Tuple(es) | E::Format(_, es) | E::CallHelper(_, es) | E::CallFun(_, es) => {
            es.iter().for_each(|e| expr_uses(e, n))
        }
        E::New(_, a) => {
            if let Some(a) = a {
                expr_uses(a, n)
            }
        }
    }
}

// ---- operands ------------------------------------------------------------------------

/// A stored value, read without a closure call: a local, a var, a tuple field of either,
/// or a field or element of another stored value.
enum Base {
    Local(usize),
    Var(usize),
    LocalField(usize, usize),
    VarField(usize, usize),
    Field(Box<Base>, usize),
    /// A seq element or map value, by a constant or stored key.
    Index(Box<Base>, Box<Leaf>),
}

impl Base {
    /// The value, by reference; `None` if it isn't there (the operand's closure then
    /// reports why).
    #[inline(always)]
    fn peek<'v>(&self, rt: &'v Runtime<'_>, a: Actor, f: &'v [Value]) -> Option<&'v Value> {
        match *self {
            Base::Local(i) => f.get(i),
            Base::Var(i) => rt.vars_ref(a)?.get(i),
            Base::LocalField(i, j) => field(f.get(i)?, j),
            Base::VarField(i, j) => field(rt.vars_ref(a)?.get(i)?, j),
            _ => self.deep(rt, a, f),
        }
    }

    #[inline(never)]
    fn deep<'v>(&self, rt: &'v Runtime<'_>, a: Actor, f: &'v [Value]) -> Option<&'v Value> {
        match self {
            Base::Field(x, j) => field(x.peek(rt, a, f)?, *j),
            Base::Index(x, k) => lookup(x.peek(rt, a, f)?, k.peek(rt, a, f)?),
            _ => self.peek(rt, a, f),
        }
    }
}

#[inline(always)]
fn field(v: &Value, j: usize) -> Option<&Value> {
    match v {
        Value::Tuple(t) => t.get(j),
        _ => None,
    }
}

/// `e` as a stored value, if it names one.
fn base(e: &E) -> Option<Base> {
    Some(match e {
        E::Local(i) => Base::Local(*i as usize),
        E::Var(i) => Base::Var(*i as usize),
        E::Field(x, j) => {
            let j = *j as usize;
            match &**x {
                E::Local(i) => Base::LocalField(*i as usize, j),
                E::Var(i) => Base::VarField(*i as usize, j),
                x => Base::Field(Box::new(base(x)?), j),
            }
        }
        E::Index(x, k, _) => {
            let x = base(x)?;
            let k = match leaf(k)? {
                Leaf::Size(_) => return None,
                k => k,
            };
            Base::Index(Box::new(x), Box::new(k))
        }
        _ => return None,
    })
}

/// An operand read inline: a constant, a stored value, or the size of one.
enum Leaf {
    Const(Value),
    Base(Base),
    Size(Base),
}

fn leaf(e: &E) -> Option<Leaf> {
    match e {
        E::Const(v) => Some(Leaf::Const(v.clone())),
        E::Size(x) => base(x).map(Leaf::Size),
        e => base(e).map(Leaf::Base),
    }
}

impl Leaf {
    #[inline(always)]
    fn peek<'s>(&'s self, rt: &'s Runtime<'_>, a: Actor, f: &'s [Value]) -> Option<&'s Value> {
        match self {
            Leaf::Const(v) => Some(v),
            Leaf::Base(b) => b.peek(rt, a, f),
            Leaf::Size(_) => None,
        }
    }

    #[inline(always)]
    fn int(&self, rt: &Runtime<'_>, a: Actor, f: &[Value]) -> Option<i64> {
        match self {
            Leaf::Const(Value::Int(i)) => Some(*i),
            Leaf::Const(_) => None,
            Leaf::Base(b) => match b.peek(rt, a, f)? {
                Value::Int(i) => Some(*i),
                _ => None,
            },
            Leaf::Size(b) => Some(size(b.peek(rt, a, f)?)),
        }
    }
}

/// An operand: read inline when it is a `Leaf`, else (or if the read fails, to report
/// why) by its closure.
struct Opnd {
    leaf: Option<Leaf>,
    slow: Ex,
}

fn opnd(e: &E, sp: Sp) -> Opnd {
    Opnd {
        leaf: leaf(e),
        slow: expr(e, sp),
    }
}

fn opnds(es: &[E], sp: Sp) -> Vec<Opnd> {
    es.iter().map(|e| opnd(e, sp)).collect()
}

fn opt(e: &Option<E>, sp: Sp) -> Option<Opnd> {
    e.as_ref().map(|e| opnd(e, sp))
}

impl Opnd {
    /// The value by reference, if it is stored or constant and there.
    #[inline(always)]
    fn peek<'s>(&'s self, rt: &'s Runtime<'_>, a: Actor, f: &'s [Value]) -> Option<&'s Value> {
        self.leaf.as_ref()?.peek(rt, a, f)
    }

    /// The value if it is an int that can be read inline.
    #[inline(always)]
    fn int(&self, rt: &Runtime<'_>, a: Actor, f: &[Value]) -> Option<i64> {
        self.leaf.as_ref()?.int(rt, a, f)
    }

    /// The value.
    #[inline(always)]
    fn get(&self, rt: &mut Runtime<'_>, a: Actor, f: &mut Frame) -> R<Value> {
        match &self.leaf {
            Some(Leaf::Const(v)) => return Ok(v.clone()),
            Some(Leaf::Base(b)) => {
                if let Some(v) = b.peek(rt, a, f) {
                    return Ok(v.clone());
                }
            }
            Some(Leaf::Size(b)) => {
                if let Some(v) = b.peek(rt, a, f) {
                    return Ok(Value::Int(size(v)));
                }
            }
            None => {}
        }
        (self.slow)(rt, a, f)
    }
}

/// `k` applied to `l` and `r`, evaluated in order, by reference where they allow.
#[inline(always)]
fn with2<T>(
    l: &Opnd,
    r: &Opnd,
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
    k: impl Fn(&Value, &Value) -> T,
) -> R<T> {
    if let (Some(x), Some(y)) = (l.peek(rt, a, f), r.peek(rt, a, f)) {
        return Ok(k(x, y));
    }
    let x = l.get(rt, a, f)?;
    if let Some(y) = r.peek(rt, a, f) {
        return Ok(k(&x, y));
    }
    let y = r.get(rt, a, f)?;
    Ok(k(&x, &y))
}

// ---- expressions ---------------------------------------------------------------------

fn lookup<'v>(c: &'v Value, k: &Value) -> Option<&'v Value> {
    match (c, k) {
        (Value::Seq(s), Value::Int(i)) => s.get(usize::try_from(*i).ok()?),
        (Value::Set(s), Value::Int(i)) => s.iter().nth(usize::try_from(*i).ok()?),
        (Value::Map(m), k) => m.get(k),
        _ => None,
    }
}

fn size(v: &Value) -> i64 {
    (match v {
        Value::Seq(s) => s.len(),
        Value::Set(s) => s.len(),
        Value::Map(m) => m.len(),
        Value::Str(s) => s.chars().count(),
        _ => 0,
    }) as i64
}

/// `e` as a closure; `sp` locates its errors (the statement it is in).
fn expr(e: &E, sp: Sp) -> Ex {
    // A stored value: read it in place, else evaluate step by step for the error.
    if let (E::Field(..) | E::Index(..), Some(b)) = (e, base(e)) {
        let slow = slow(e, sp);
        return ex(move |rt, a, f| {
            if let Some(v) = b.peek(rt, a, f) {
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
            let x = opnd(x, sp);
            ex(move |rt, a, f| {
                let v = x.get(rt, a, f)?;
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
            let (x, k) = (expr(x, sp), opnd(k, sp));
            ex(move |rt, a, f| {
                let c = x(rt, a, f)?;
                let k = k.get(rt, a, f)?;
                match lookup(&c, &k) {
                    Some(v) => Ok(v.clone()),
                    None => Err(rt.index_error(a, &c, &k, sp)),
                }
            })
        }
        E::Tuple(es) => {
            let es = opnds(es, sp);
            ex(move |rt, a, f| {
                let mut vs = Vec::with_capacity(es.len());
                for x in &es {
                    vs.push(x.get(rt, a, f)?);
                }
                Ok(Value::Tuple(Rc::new(vs)))
            })
        }
        E::Not(_) | E::In(..) => boolean(e, sp, Value::Bool),
        E::Neg(x) => {
            let x = opnd(x, sp);
            ex(move |rt, a, f| match x.get(rt, a, f)? {
                Value::Int(i) => Ok(Value::Int(i.wrapping_neg())),
                Value::Float(v) => Ok(Value::Float(-v)),
                _ => Err(rt.error(a, sp, "negating a non-number")),
            })
        }
        E::Bin(op, ..) if is_bool(*op) => boolean(e, sp, Value::Bool),
        E::Bin(op, l, r) => {
            let op = *op;
            let (l, r) = (opnd(l, sp), opnd(r, sp));
            ex(move |rt, a, f| arith(op, &l, &r, rt, a, f, sp))
        }
        E::Size(x) => {
            let x = opnd(x, sp);
            ex(move |rt, a, f| {
                if let Some(v) = x.peek(rt, a, f) {
                    return Ok(Value::Int(size(v)));
                }
                Ok(Value::Int(size(&x.get(rt, a, f)?)))
            })
        }
        E::Keys(x) => {
            let x = opnd(x, sp);
            ex(move |rt, a, f| {
                Ok(match x.get(rt, a, f)? {
                    Value::Map(m) => Value::Seq(Rc::new(m.keys().cloned().collect())),
                    _ => Value::Seq(Rc::default()),
                })
            })
        }
        E::Values(x) => {
            let x = opnd(x, sp);
            ex(move |rt, a, f| {
                Ok(match x.get(rt, a, f)? {
                    Value::Map(m) => Value::Seq(Rc::new(m.values().cloned().collect())),
                    _ => Value::Seq(Rc::default()),
                })
            })
        }
        E::Format(pieces, args) => {
            let pieces: Rc<[Piece]> = pieces.clone();
            let args = opnds(args, sp);
            ex(move |rt, a, f| {
                let mut vs = Vec::with_capacity(args.len());
                for x in &args {
                    vs.push(x.get(rt, a, f)?);
                }
                Ok(rt.format(&pieces, &vs))
            })
        }
        E::EnumName(en, x) => {
            let en = *en as usize;
            let x = opnd(x, sp);
            ex(move |rt, a, f| {
                Ok(match x.get(rt, a, f)? {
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
            let args = opnds(args, sp);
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
            let args = opnds(args, sp);
            ex(move |rt, a, f| {
                let code = rt.code;
                let fun = &code.funs[i];
                if fun.memo {
                    return call_memo(rt, a, f, i as u32, &fun.body, &args);
                }
                call(rt, a, f, &fun.body, &args, Actor::Pure)
            })
        }
        E::New(decl, init) => {
            let decl = *decl;
            let init = init.as_ref().map(|x| opnd(x, sp));
            ex(move |rt, a, f| {
                let payload = match &init {
                    Some(x) => x.get(rt, a, f)?,
                    None => Value::Null,
                };
                rt.tick(sp)?;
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
    args: &[Opnd],
    callee: Actor,
) -> R<Value> {
    let mut frame = rt.frame(body);
    for (i, x) in args.iter().enumerate() {
        frame[i] = x.get(rt, a, f)?;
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

/// [`call`] for a pure module function, through the schedule's cache.
fn call_memo(
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
    fun: u32,
    body: &Body,
    args: &[Opnd],
) -> R<Value> {
    // Look the arguments up before building a frame, which a hit doesn't need.
    let mut key: Vec<Value> = Vec::with_capacity(args.len());
    for x in args {
        key.push(x.get(rt, a, f)?);
    }
    if let Some(v) = rt.memo.get(fun, &key) {
        return Ok(v);
    }
    let mut frame = rt.frame(body);
    frame[..key.len()].clone_from_slice(&key);
    let v = match rt.run_body(Actor::Pure, body, &mut frame)? {
        Flow::Return(v) => v,
        _ => Value::Null,
    };
    rt.release(frame);
    rt.memo.put(fun, &key, &v);
    Ok(v)
}

fn is_cmp(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
}

/// Whether `op` produces a bool.
fn is_bool(op: BinOp) -> bool {
    is_cmp(op) || matches!(op, BinOp::And | BinOp::Or)
}

fn fcmp(op: BinOp, l: f64, r: f64) -> bool {
    match op {
        BinOp::Eq => l == r,
        BinOp::Ne => l != r,
        BinOp::Lt => l < r,
        BinOp::Le => l <= r,
        BinOp::Gt => l > r,
        _ => l >= r,
    }
}

#[inline(always)]
fn icmp(op: BinOp, l: i64, r: i64) -> bool {
    match op {
        BinOp::Eq => l == r,
        BinOp::Ne => l != r,
        BinOp::Lt => l < r,
        BinOp::Le => l <= r,
        BinOp::Gt => l > r,
        _ => l >= r,
    }
}

/// A comparison, as P makes it. Two floats compare by IEEE rules: `-0.0`
/// equals `0.0`, and NaN is unequal and unordered to everything, itself included. Other
/// values use [`Value`]'s total order.
#[inline(always)]
pub(super) fn compare(op: BinOp, l: &Value, r: &Value) -> bool {
    match (l, r) {
        (Value::Int(x), Value::Int(y)) => return icmp(op, *x, *y),
        (Value::Float(x), Value::Float(y)) => return fcmp(op, *x, *y),
        _ => {}
    }
    match op {
        BinOp::Eq => l == r,
        BinOp::Ne => l != r,
        BinOp::Lt => l < r,
        BinOp::Le => l <= r,
        BinOp::Gt => l > r,
        _ => l >= r,
    }
}

/// `op` on two ints, as `rt.binary` computes it; `None` where it doesn't apply (not
/// arithmetic, or division by zero, which `rt.binary` reports).
#[inline(always)]
fn int_op(op: BinOp, x: i64, y: i64) -> Option<i64> {
    Some(match op {
        BinOp::Add => x.wrapping_add(y),
        BinOp::Sub => x.wrapping_sub(y),
        BinOp::Mul => x.wrapping_mul(y),
        BinOp::Div if y != 0 => x.wrapping_div(y),
        BinOp::Rem if y != 0 => x.wrapping_rem(y),
        _ => return None,
    })
}

/// Arithmetic `op` on `l` and `r`.
#[inline(always)]
fn arith(
    op: BinOp,
    l: &Opnd,
    r: &Opnd,
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
    sp: Sp,
) -> R<Value> {
    if let (Some(x), Some(y)) = (l.int(rt, a, f), r.int(rt, a, f)) {
        if let Some(z) = int_op(op, x, y) {
            return Ok(Value::Int(z));
        }
    }
    let x = l.get(rt, a, f)?;
    let y = r.get(rt, a, f)?;
    if let (Value::Int(i), Value::Int(j)) = (&x, &y) {
        if let Some(z) = int_op(op, *i, *j) {
            return Ok(Value::Int(z));
        }
    }
    rt.binary(op, x, y, a, sp)
}

fn has(x: &Value, c: &Value) -> bool {
    match c {
        Value::Seq(s) => s.contains(x),
        Value::Set(s) => s.contains(x),
        Value::Map(m) => m.contains_key(x),
        _ => false,
    }
}

/// A condition: `e` as a bool.
fn cond(e: &E, sp: Sp) -> Cd {
    boolean(e, sp, |b| b)
}

/// `e`, a boolean expression, as a closure producing `out` of its truth, so conditions
/// get a `bool` and values a `Value::Bool` from the same code.
fn boolean<O: 'static, C>(e: &E, sp: Sp, out: C) -> Fx<O>
where
    C: Fn(bool) -> O + Copy + 'static,
{
    match e {
        E::Const(Value::Bool(b)) => {
            let b = *b;
            Box::new(move |_, _, _| Ok(out(b)))
        }
        E::Not(x) => {
            let x = cond(x, sp);
            Box::new(move |rt, a, f| Ok(out(!x(rt, a, f)?)))
        }
        E::Bin(BinOp::And, l, r) => {
            let (l, r) = (cond(l, sp), cond(r, sp));
            Box::new(move |rt, a, f| Ok(out(l(rt, a, f)? && r(rt, a, f)?)))
        }
        E::Bin(BinOp::Or, l, r) => {
            let (l, r) = (cond(l, sp), cond(r, sp));
            Box::new(move |rt, a, f| Ok(out(l(rt, a, f)? || r(rt, a, f)?)))
        }
        E::Bin(op, l, r) if is_cmp(*op) => {
            let op = *op;
            let (l, r) = (opnd(l, sp), opnd(r, sp));
            Box::new(move |rt, a, f| Ok(out(with2(&l, &r, rt, a, f, |x, y| compare(op, x, y))?)))
        }
        E::In(x, c) => {
            let (x, c) = (opnd(x, sp), opnd(c, sp));
            Box::new(move |rt, a, f| Ok(out(with2(&x, &c, rt, a, f, has)?)))
        }
        e => {
            let x = opnd(e, sp);
            Box::new(move |rt, a, f| {
                if let Some(v) = x.peek(rt, a, f) {
                    return Ok(out(v.as_bool()));
                }
                Ok(out(x.get(rt, a, f)?.as_bool()))
            })
        }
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
    Seq(Opnd),
    Map(Opnd),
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
            let k = opnd(k, sp);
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
            Step::Seq(k) => PathStep::Seq(k.get(rt, a, f)?),
            Step::Map(k) => PathStep::Map(k.get(rt, a, f)?),
        });
    }
    rt.update_at(a, f, p.local, p.root, steps, sp, insert, op)
}

fn stmt(s: &S) -> St {
    let sp = s.span;
    match &s.kind {
        K::Assign(Place::Local(i), e) => assign(true, *i as usize, e, sp),
        K::Assign(Place::Var(i), e) => assign(false, *i as usize, e, sp),
        K::Assign(p, e) => {
            let (p, e) = (path(p, sp), opnd(e, sp));
            st(move |rt, a, f| {
                let v = e.get(rt, a, f)?;
                update(rt, a, f, &p, sp, true, |slot| {
                    *slot = v;
                    Ok(())
                })?;
                Ok(Flow::Next)
            })
        }
        K::Insert(p, i, e) => {
            let (p, i, e) = (path(p, sp), opnd(i, sp), opnd(e, sp));
            st(move |rt, a, f| {
                let i = i.get(rt, a, f)?;
                let v = e.get(rt, a, f)?;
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
            let (p, e) = (path(p, sp), opnd(e, sp));
            st(move |rt, a, f| {
                let v = e.get(rt, a, f)?;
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
            let (p, e) = (path(p, sp), opnd(e, sp));
            st(move |rt, a, f| {
                let k = e.get(rt, a, f)?;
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
            let els = (!els.is_empty()).then(|| block(els));
            let mut arms: Vec<(Cd, St)> =
                arms.iter().map(|(c, b)| (cond(c, sp), block(b))).collect();
            if arms.len() == 1 {
                let (c, b) = arms.pop().expect("one arm");
                return st(move |rt, a, f| {
                    if c(rt, a, f)? {
                        return b(rt, a, f);
                    }
                    match &els {
                        Some(els) => els(rt, a, f),
                        None => Ok(Flow::Next),
                    }
                });
            }
            st(move |rt, a, f| {
                for (c, b) in &arms {
                    if c(rt, a, f)? {
                        return b(rt, a, f);
                    }
                }
                match &els {
                    Some(els) => els(rt, a, f),
                    None => Ok(Flow::Next),
                }
            })
        }
        K::While(c, b) => {
            let (c, b) = (cond(c, sp), block(b));
            st(move |rt, a, f| {
                while c(rt, a, f)? {
                    rt.tick(sp)?;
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
            let c = cond(c, sp);
            st(move |rt, a, f| {
                Ok(if c(rt, a, f)? {
                    Flow::Next
                } else {
                    Flow::Break
                })
            })
        }
        K::Foreach(i, c, b) => {
            let i = *i as usize;
            // `keys(m)` iterates the map's keys without collecting them into a seq.
            let (c, keys) = match c {
                E::Keys(m) => (opnd(m, sp), true),
                c => (opnd(c, sp), false),
            };
            let b = block(b);
            st(move |rt, a, f| match c.get(rt, a, f)? {
                Value::Map(m) => each(m.keys(), i, &b, sp, rt, a, f),
                _ if keys => Ok(Flow::Next),
                Value::Seq(s) => each(s.iter(), i, &b, sp, rt, a, f),
                Value::Set(s) => each(s.iter(), i, &b, sp, rt, a, f),
                _ => Ok(Flow::Next),
            })
        }
        K::Break => st(|_, _, _| Ok(Flow::Break)),
        K::Continue => st(|_, _, _| Ok(Flow::Continue)),
        K::Return(e) => {
            let e = opt(e, sp);
            st(move |rt, a, f| {
                Ok(Flow::Return(match &e {
                    Some(e) => e.get(rt, a, f)?,
                    None => Value::Null,
                }))
            })
        }
        K::Send(t, ev, p) => {
            let (t, ev, p) = (opnd(t, sp), *ev, opt(p, sp));
            st(move |rt, a, f| {
                let target = t.get(rt, a, f)?;
                let payload = match &p {
                    Some(p) => p.get(rt, a, f)?,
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
                    Some(p) => p.get(rt, a, f)?,
                    None => Value::Null,
                };
                Ok(rt.raise(a, ev, payload, sp))
            })
        }
        K::Announce(ev, p) => {
            let (ev, p) = (*ev, opt(p, sp));
            st(move |rt, a, f| {
                let payload = match &p {
                    Some(p) => p.get(rt, a, f)?,
                    None => Value::Null,
                };
                rt.announce(a, ev, payload, sp)?;
                Ok(Flow::Next)
            })
        }
        K::Halt => st(|_, _, _| Ok(Flow::Leave(Trans::Halt))),
        K::Jump(b) => {
            let b = *b;
            st(move |_, _, _| Ok(Flow::Jump(b)))
        }
        K::Suspend(i) => {
            let i = *i;
            st(move |_, _, _| Ok(Flow::Suspend(i)))
        }
        K::Goto(s) => {
            let s = *s;
            st(move |_, _, _| Ok(Flow::Leave(Trans::Goto(s))))
        }
        K::Assert(c, m) => {
            let (c, m) = (cond(c, sp), opt(m, sp));
            st(move |rt, a, f| {
                if c(rt, a, f)? {
                    return Ok(Flow::Next);
                }
                let msg = match &m {
                    Some(m) => Some(m.get(rt, a, f)?),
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

/// Runs `b` with each of `items` in slot `i`.
fn each<'x>(
    items: impl Iterator<Item = &'x Value>,
    i: usize,
    b: &St,
    sp: Sp,
    rt: &mut Runtime<'_>,
    a: Actor,
    f: &mut Frame,
) -> R<Flow> {
    for x in items {
        rt.tick(sp)?;
        f[i] = x.clone();
        match b(rt, a, f)? {
            Flow::Break => break,
            Flow::Next | Flow::Continue => {}
            other => return Ok(other),
        }
    }
    Ok(Flow::Next)
}

/// The slot `local[i] = ...` (`var[i]` if not `local`) writes.
#[inline(always)]
fn slot<'f>(
    rt: &'f mut Runtime<'_>,
    a: Actor,
    f: &'f mut Frame,
    local: bool,
    i: usize,
) -> &'f mut Value {
    if local {
        &mut f[i]
    } else {
        &mut rt.vars(a)[i]
    }
}

/// `local[i] = e` (`var[i] = e` if not `local`). `x = x +/- k` with `k` an int constant
/// updates an int in place; other arithmetic runs without an `Ex` call.
fn assign(local: bool, i: usize, e: &E, sp: Sp) -> St {
    if let E::Bin(op @ (BinOp::Add | BinOp::Sub), x, k) = e {
        let same = match &**x {
            E::Local(j) => local && *j as usize == i,
            E::Var(j) => !local && *j as usize == i,
            _ => false,
        };
        if let (true, E::Const(Value::Int(k))) = (same, &**k) {
            let (op, k) = (*op, *k);
            let d = if op == BinOp::Sub {
                k.wrapping_neg()
            } else {
                k
            };
            return st(move |rt, a, f| {
                let v = slot(rt, a, f, local, i);
                if let Value::Int(x) = v {
                    *x = x.wrapping_add(d);
                    return Ok(Flow::Next);
                }
                let x = v.clone();
                let v = rt.binary(op, x, Value::Int(k), a, sp)?;
                *slot(rt, a, f, local, i) = v;
                Ok(Flow::Next)
            });
        }
    }
    if let E::Bin(op, l, r) = e {
        if !is_bool(*op) {
            let op = *op;
            let (l, r) = (opnd(l, sp), opnd(r, sp));
            return st(move |rt, a, f| {
                let v = arith(op, &l, &r, rt, a, f, sp)?;
                *slot(rt, a, f, local, i) = v;
                Ok(Flow::Next)
            });
        }
    }
    let e = opnd(e, sp);
    st(move |rt, a, f| {
        let v = e.get(rt, a, f)?;
        *slot(rt, a, f, local, i) = v;
        Ok(Flow::Next)
    })
}
