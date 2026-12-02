//! Caches calls to pure module-level functions within one schedule.
//!
//! A module function runs without a machine, so it reads only its arguments. If it also
//! makes no random choice, prints nothing and creates nothing, its result depends only on
//! its arguments. Collections are copy-on-write, so an argument that hasn't changed is
//! the same allocation as last time: the cache keys collections by address and scalars
//! by value, and a call with the same key returns the stored result without running.
//!
//! The cache holds `Weak` references to the collections it keys on. They keep each
//! address from being reused while the entry exists (so a key never matches a different
//! collection), without counting as an owner: a later in-place update by the owner moves
//! the collection to a new allocation instead of copying it, and so misses.
//!
//! Only functions with a loop (directly or through a call) are cached, since a hash
//! lookup costs more than a few operations, and only scalar results are stored, so the
//! cache never shares a collection that the caller then has to copy to change. Errors
//! are never stored. The result is the same as running the call, so schedules don't
//! change.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::{Rc, Weak};

use super::code::{Code, Place, E, K, S};
use super::value::Value;

/// Marks the module functions worth caching ([`super::code::Fun::memo`]).
pub fn analyze(code: &mut Code) {
    let n = code.funs.len();
    let mut pure = vec![true; n];
    // Greatest fixpoint: a function is impure if it does something impure or calls an
    // impure function; recursion among pure functions stays pure.
    loop {
        let mut changed = false;
        for i in 0..n {
            if pure[i] && !stmts(&code.funs[i].body.stmts, true, &mut |e| ok(e, &pure)) {
                pure[i] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut costly: Vec<bool> = code.funs.iter().map(|f| loops(&f.body.stmts)).collect();
    loop {
        let mut changed = false;
        for i in 0..n {
            if !costly[i] && calls(&code.funs[i].body.stmts, &costly) {
                costly[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (i, f) in code.funs.iter_mut().enumerate() {
        f.memo = pure[i] && costly[i];
    }
}

/// Whether `e` itself is allowed in a pure function (its subexpressions are checked
/// separately).
fn ok(e: &E, pure: &[bool]) -> bool {
    match e {
        E::Nondet | E::Choose(_) | E::New(..) | E::CallHelper(..) | E::Var(_) | E::This => false,
        E::CallFun(i, _) => pure[*i as usize],
        _ => true,
    }
}

/// Whether every expression in `ss` passes `f` and, if `strict`, every statement is one
/// a pure function may run.
fn stmts(ss: &[S], strict: bool, f: &mut dyn FnMut(&E) -> bool) -> bool {
    ss.iter().all(|s| stmt(s, strict, f))
}

fn stmt(s: &S, strict: bool, f: &mut dyn FnMut(&E) -> bool) -> bool {
    let opt = |e: &Option<E>, f: &mut dyn FnMut(&E) -> bool| e.as_ref().is_none_or(|e| expr(e, f));
    match &s.kind {
        K::Assign(p, e) | K::Add(p, e) | K::Remove(p, e) => place(p, strict, f) && expr(e, f),
        K::Insert(p, a, b) => place(p, strict, f) && expr(a, f) && expr(b, f),
        K::If(arms, other) => {
            arms.iter().all(|(c, b)| expr(c, f) && stmts(b, strict, f)) && stmts(other, strict, f)
        }
        K::While(c, b) | K::Foreach(_, c, b) => expr(c, f) && stmts(b, strict, f),
        K::BreakUnless(e) | K::Eval(e) => expr(e, f),
        K::Assert(e, m) => expr(e, f) && opt(m, f),
        K::Return(e) => opt(e, f),
        K::Break | K::Continue => true,
        K::Halt | K::Goto(_) => !strict,
        K::Print(e) => !strict && expr(e, f),
        K::Send(t, _, e) => !strict && expr(t, f) && opt(e, f),
        K::Raise(_, e) | K::Announce(_, e) => !strict && opt(e, f),
    }
}

fn place(p: &Place, strict: bool, f: &mut dyn FnMut(&E) -> bool) -> bool {
    match p {
        Place::Local(_) => true,
        Place::Var(_) => !strict,
        Place::Field(p, _) => place(p, strict, f),
        Place::Index(p, e, _) => place(p, strict, f) && expr(e, f),
    }
}

fn expr(e: &E, f: &mut dyn FnMut(&E) -> bool) -> bool {
    if !f(e) {
        return false;
    }
    match e {
        E::Const(_) | E::Local(_) | E::Var(_) | E::This | E::Nondet => true,
        E::Choose(a)
        | E::Field(a, _)
        | E::Not(a)
        | E::Neg(a)
        | E::Size(a)
        | E::Keys(a)
        | E::Values(a)
        | E::EnumName(_, a) => expr(a, f),
        E::Index(a, b, _) | E::Bin(_, a, b) | E::In(a, b) => expr(a, f) && expr(b, f),
        E::Tuple(es) | E::Format(_, es) | E::CallHelper(_, es) | E::CallFun(_, es) => {
            es.iter().all(|e| expr(e, f))
        }
        E::New(_, a) => a.as_ref().is_none_or(|a| expr(a, f)),
    }
}

fn loops(ss: &[S]) -> bool {
    ss.iter().any(|s| match &s.kind {
        K::While(..) | K::Foreach(..) => true,
        K::If(arms, other) => arms.iter().any(|(_, b)| loops(b)) || loops(other),
        _ => false,
    })
}

/// Whether `ss` calls a function marked in `costly`.
fn calls(ss: &[S], costly: &[bool]) -> bool {
    !stmts(
        ss,
        false,
        &mut |e| !matches!(e, E::CallFun(i, _) if costly[*i as usize]),
    )
}

/// An argument as a cache key: a scalar by value, a collection by address.
#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum Key {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    Enum(u32, u32),
    Machine(u32),
    /// A string, tuple, seq, set or map: its rank and address.
    Shared(u8, usize),
}

/// Keeps a keyed collection's address from being reused. Never read: holding it is the
/// point.
#[allow(dead_code)]
enum Pin {
    Str(Weak<str>),
    Vec(Weak<Vec<Value>>),
    Set(Weak<BTreeSet<Value>>),
    Map(Weak<BTreeMap<Value, Value>>),
}

fn key(v: &Value) -> Key {
    match v {
        Value::Null => Key::Null,
        Value::Bool(b) => Key::Bool(*b),
        Value::Int(i) => Key::Int(*i),
        Value::Float(x) => Key::Float(x.to_bits()),
        Value::Enum(a, b) => Key::Enum(*a, *b),
        Value::Machine(m) => Key::Machine(*m),
        Value::Str(s) => Key::Shared(4, Rc::as_ptr(s) as *const u8 as usize),
        Value::Tuple(t) => Key::Shared(7, Rc::as_ptr(t) as usize),
        Value::Seq(s) => Key::Shared(8, Rc::as_ptr(s) as usize),
        Value::Set(s) => Key::Shared(9, Rc::as_ptr(s) as usize),
        Value::Map(m) => Key::Shared(10, Rc::as_ptr(m) as usize),
    }
}

fn pin(v: &Value) -> Option<Pin> {
    Some(match v {
        Value::Str(s) => Pin::Str(Rc::downgrade(s)),
        Value::Tuple(t) | Value::Seq(t) => Pin::Vec(Rc::downgrade(t)),
        Value::Set(s) => Pin::Set(Rc::downgrade(s)),
        Value::Map(m) => Pin::Map(Rc::downgrade(m)),
        _ => return None,
    })
}

fn scalar(v: &Value) -> bool {
    !matches!(
        v,
        Value::Tuple(_) | Value::Seq(_) | Value::Set(_) | Value::Map(_)
    )
}

/// Entries kept before the cache starts over, to bound its memory in a long schedule.
const LIMIT: usize = 4096;

struct Entry {
    result: Value,
    _pins: Vec<Pin>,
}

/// A fast multiplicative hasher: keys are a few small words, and nothing here is
/// attacker-chosen, so SipHash's protection isn't needed.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write_i64(&mut self, n: i64) {
        self.write_u64(n as u64);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// One schedule's cached calls.
#[derive(Default)]
pub struct Memo {
    map: HashMap<(u32, Vec<Key>), Entry, BuildHasherDefault<Fx>>,
    keys: Vec<Key>,
}

impl Memo {
    /// The cached result of calling function `fun` with `args`, if there is one.
    pub fn get(&mut self, fun: u32, args: &[Value]) -> Option<Value> {
        let mut k = std::mem::take(&mut self.keys);
        k.clear();
        k.extend(args.iter().map(key));
        let k = (fun, k);
        let hit = self.map.get(&k).map(|e| e.result.clone());
        self.keys = k.1;
        hit
    }

    /// Stores `result` for `fun` called with `args`, if it is a scalar.
    pub fn put(&mut self, fun: u32, args: &[Value], result: &Value) {
        if !scalar(result) {
            return;
        }
        if self.map.len() >= LIMIT {
            self.map.clear();
        }
        self.map.insert(
            (fun, args.iter().map(key).collect()),
            Entry {
                result: result.clone(),
                _pins: args.iter().filter_map(pin).collect(),
            },
        );
    }
}
