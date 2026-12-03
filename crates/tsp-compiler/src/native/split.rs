//! The receive pass: turns a handler body with `receive` statements into blocks the
//! engine can stop between.
//!
//! A `receive` waits in the middle of a handler, so the handler has to stop there and
//! carry on later with its locals intact. The pass cuts the body at each `receive`: the
//! code before it ends with `Suspend(i)`, and each case becomes a block that runs the
//! case and then jumps to a block holding the rest. Control flow around a `receive` is
//! rebuilt from blocks too:
//!
//! - `if` with a `receive` in a branch: every branch ends by jumping to the code after it.
//! - `while` with a `receive` in its body: a head block tests the condition and either
//!   runs the body (which jumps back to the head) or leaves. `break` and `continue` in
//!   it become jumps.
//! - `for…of` with a `receive` in its body: the same, over a copy of the collection and
//!   an index.
//!
//! - A call to a ctx helper that waits (it receives, or calls a helper that does): the
//!   helper's body is inlined, with its params and locals renamed, and its `return`s
//!   assigning the result and jumping to the code after the call.
//!
//! Statements without a `receive` stay as they are. All blocks share the body's frame, so
//! a local keeps its value across the wait. The P printer never sees the result: P has
//! `receive` itself.

use std::collections::{HashMap, HashSet};

use crate::diag::TsSpan;
use crate::ir::{self, Arm, BinOp, Body, Expr, Fun, Resume, Stmt, StmtKind};
use crate::ty::Ty;

/// `b` with its `receive`s cut into blocks. `funs` are the machine's ctx helpers, and
/// `ty_of` gives the type of a local or var.
pub fn split(b: &Body, funs: &[Fun], ty_of: &dyn Fn(&Expr) -> Option<Ty>) -> Body {
    let waits = ir::waiting_funs(funs);
    if !ir::stmts_wait(&b.stmts, &waits) {
        return b.clone();
    }
    let mut s = Splitter {
        blocks: Vec::new(),
        suspends: Vec::new(),
        locals: b.locals.clone(),
        ty_of,
        funs,
        waits,
    };
    let stmts = s.seq(&b.stmts, Next::End, None);
    Body {
        param: b.param.clone(),
        locals: s.locals,
        stmts,
        blocks: s.blocks,
        suspends: s.suspends,
    }
}

/// What runs after a statement list.
#[derive(Clone, Copy)]
enum Next {
    /// The handler ends.
    End,
    /// Jump to this block.
    Block(u32),
}

impl Next {
    fn stmt(self, span: Option<TsSpan>) -> Stmt {
        Stmt {
            span,
            kind: match self {
                Next::End => StmtKind::Return(None),
                Next::Block(b) => StmtKind::Jump(b),
            },
        }
    }
}

/// A loop being rebuilt from blocks: where `continue` and `break` go.
#[derive(Clone, Copy)]
struct Loop {
    head: u32,
    exit: Next,
}

struct Splitter<'t> {
    blocks: Vec<Vec<Stmt>>,
    suspends: Vec<Vec<Resume>>,
    locals: Vec<(String, Ty)>,
    ty_of: &'t dyn Fn(&Expr) -> Option<Ty>,
    funs: &'t [Fun],
    /// The helpers in `funs` that wait.
    waits: HashSet<String>,
}

impl Splitter<'_> {
    fn has_receive(&self, s: &Stmt) -> bool {
        ir::stmts_wait(std::slice::from_ref(s), &self.waits)
    }

    fn ty(&self, e: &Expr) -> Option<Ty> {
        if let Expr::Local(n) = e {
            if let Some((_, t)) = self.locals.iter().find(|(x, _)| x == n) {
                return Some(t.clone());
            }
        }
        (self.ty_of)(e)
    }

    fn block(&mut self) -> u32 {
        self.blocks.push(Vec::new());
        (self.blocks.len() - 1) as u32
    }

    fn local(&mut self, base: &str, ty: Ty) -> String {
        let mut n = format!("{base}$");
        let mut i = 1;
        while self.locals.iter().any(|(x, _)| *x == n) {
            n = format!("{base}${i}");
            i += 1;
        }
        self.locals.push((n.clone(), ty));
        n
    }

    /// `stmts`, then `next`.
    fn seq(&mut self, stmts: &[Stmt], next: Next, lp: Option<Loop>) -> Vec<Stmt> {
        let mut out = Vec::new();
        for (i, s) in stmts.iter().enumerate() {
            if !self.has_receive(s) {
                out.push(escape(s, lp));
                continue;
            }
            let rest = &stmts[i + 1..];
            let after = if rest.is_empty() {
                next
            } else {
                let b = self.block();
                let code = self.seq(rest, next, lp);
                self.blocks[b as usize] = code;
                Next::Block(b)
            };
            self.compound(s, after, lp, &mut out);
            return out;
        }
        out.push(next.stmt(stmts.last().and_then(|s| s.span)));
        out
    }

    /// A statement that contains a `receive`, followed by `after`.
    fn compound(&mut self, s: &Stmt, after: Next, lp: Option<Loop>, out: &mut Vec<Stmt>) {
        let span = s.span;
        let at = |kind| Stmt { span, kind };
        if let Some((f, args, place)) = s.waiting_call(&self.waits) {
            let (f, args, place) = (f.to_string(), args.to_vec(), place.cloned());
            self.inline(span, &f, &args, place, after, out);
            return;
        }
        match &s.kind {
            StmtKind::Receive(cases) => {
                let i = self.suspends.len();
                self.suspends.push(Vec::new());
                let mut resumes = Vec::new();
                for c in cases {
                    let b = self.block();
                    let param = c.param.as_ref().map(|(n, t)| {
                        if !self.locals.iter().any(|(x, _)| x == n) {
                            self.locals.push((n.clone(), t.clone()));
                        }
                        n.clone()
                    });
                    // A case body is a closure in the TS, so `break` can't leave it.
                    let code = self.seq(&c.body, after, None);
                    self.blocks[b as usize] = code;
                    resumes.push(Resume {
                        event: c.event.clone(),
                        param,
                        block: b,
                        span: c.span,
                    });
                }
                self.suspends[i] = resumes;
                out.push(at(StmtKind::Suspend(i as u32)));
            }
            StmtKind::If { arms, els } => {
                let arms = arms
                    .iter()
                    .map(|a| Arm {
                        cond: a.cond.clone(),
                        body: self.seq(&a.body, after, lp),
                        span: a.span,
                    })
                    .collect();
                let (eb, esp) = match els {
                    Some((b, sp)) => (self.seq(b, after, lp), *sp),
                    None => (vec![after.stmt(span)], span),
                };
                out.push(at(StmtKind::If {
                    arms,
                    els: Some((eb, esp)),
                }));
            }
            StmtKind::While(c, body) => {
                let head = self.block();
                let inner = Loop { head, exit: after };
                let code = self.seq(body, Next::Block(head), Some(inner));
                self.blocks[head as usize] = vec![at(StmtKind::If {
                    arms: vec![Arm {
                        cond: c.clone(),
                        body: code,
                        span,
                    }],
                    els: Some((vec![after.stmt(span)], span)),
                })];
                out.push(at(StmtKind::Jump(head)));
            }
            StmtKind::Foreach(v, coll, body) => {
                let ty = self.ty(coll).unwrap_or(Ty::Seq(Box::new(Ty::Int)));
                let copy = self.local("coll", ty);
                let ix = self.local("i", Ty::Int);
                out.push(at(StmtKind::Assign(
                    Expr::Local(copy.clone()),
                    coll.clone(),
                )));
                out.push(at(StmtKind::Assign(Expr::Local(ix.clone()), Expr::Int(0))));
                let head = self.block();
                let inner = Loop { head, exit: after };
                let mut code = vec![
                    at(StmtKind::Assign(
                        Expr::Local(v.clone()),
                        Expr::Index(
                            Expr::Local(copy.clone()).boxed(),
                            Expr::Local(ix.clone()).boxed(),
                        ),
                    )),
                    at(StmtKind::Assign(
                        Expr::Local(ix.clone()),
                        Expr::Binary(
                            BinOp::Add,
                            Expr::Local(ix.clone()).boxed(),
                            Expr::Int(1).boxed(),
                        ),
                    )),
                ];
                code.extend(self.seq(body, Next::Block(head), Some(inner)));
                let more = Expr::Binary(
                    BinOp::Lt,
                    Expr::Local(ix).boxed(),
                    Expr::Size(Expr::Local(copy).boxed()).boxed(),
                );
                self.blocks[head as usize] = vec![at(StmtKind::If {
                    arms: vec![Arm {
                        cond: more,
                        body: code,
                        span,
                    }],
                    els: Some((vec![after.stmt(span)], span)),
                })];
                out.push(at(StmtKind::Jump(head)));
            }
            _ => unreachable!("only these statements hold a receive"),
        }
    }

    /// A call to waiting helper `f`, followed by `after`: the helper's body in place, with
    /// its result (if any) stored in `place`.
    fn inline(
        &mut self,
        span: Option<TsSpan>,
        f: &str,
        args: &[Expr],
        place: Option<Expr>,
        after: Next,
        out: &mut Vec<Stmt>,
    ) {
        let at = |kind| Stmt { span, kind };
        let fun = self
            .funs
            .iter()
            .find(|x| x.name == f)
            .expect("a waiting call names a helper")
            .clone();
        // Fresh names for the helper's params and locals, so they don't meet the caller's.
        let mut bound = fun.params.clone();
        bound.extend(fun.body.locals.iter().cloned());
        case_params(&fun.body.stmts, &mut bound);
        let mut names = HashMap::new();
        for (n, t) in bound {
            if let std::collections::hash_map::Entry::Vacant(e) = names.entry(n) {
                let fresh = self.local(&format!("{f}_{}", e.key()), t);
                e.insert(fresh);
            }
        }
        for ((p, _), a) in fun.params.iter().zip(args) {
            out.push(at(StmtKind::Assign(
                Expr::Local(names[p].clone()),
                a.clone(),
            )));
        }
        let ret = (fun.ret != Ty::Void).then(|| self.local(&format!("{f}_ret"), fun.ret.clone()));
        let cont = match (&place, &ret) {
            (Some(place), Some(ret)) => {
                let b = self.block();
                self.blocks[b as usize] = vec![
                    at(StmtKind::Assign(place.clone(), Expr::Local(ret.clone()))),
                    after.stmt(span),
                ];
                Next::Block(b)
            }
            _ => after,
        };
        let rename = |n: &str| names.get(n).cloned().unwrap_or_else(|| n.to_string());
        let mut body = fun.body.stmts.clone();
        for s in &mut body {
            s.walk_mut(
                &mut |e| {
                    if let Expr::Local(n) = e {
                        if let Some(x) = names.get(n.as_str()) {
                            *n = x.clone();
                        }
                    }
                },
                &rename,
            );
        }
        let body = returns(body, ret.as_deref(), cont);
        // The helper's own loops have their own `break` and `continue`.
        out.extend(self.seq(&body, cont, None));
    }
}

/// The payload params of the `receive` cases in `stmts`, at any depth.
fn case_params(stmts: &[Stmt], out: &mut Vec<(String, Ty)>) {
    for s in stmts {
        if let StmtKind::Receive(cases) = &s.kind {
            out.extend(cases.iter().filter_map(|c| c.param.clone()));
        }
        for b in s.blocks() {
            case_params(b, out);
        }
    }
}

/// An inlined helper's body with each `return` storing its value in `ret` and going on
/// at `cont`, the code after the call.
fn returns(stmts: Vec<Stmt>, ret: Option<&str>, cont: Next) -> Vec<Stmt> {
    let mut out = Vec::new();
    for mut s in stmts {
        if let StmtKind::Return(e) = &s.kind {
            if let (Some(r), Some(e)) = (ret, e) {
                out.push(Stmt {
                    span: s.span,
                    kind: StmtKind::Assign(Expr::Local(r.to_string()), e.clone()),
                });
            }
            out.push(cont.stmt(s.span));
            continue;
        }
        s.blocks_mut(&mut |b| *b = returns(std::mem::take(b), ret, cont));
        out.push(s);
    }
    out
}

/// `s` (which holds no `receive`) with the `break` and `continue` that leave `lp` turned
/// into jumps, since `lp` is now built from blocks.
fn escape(s: &Stmt, lp: Option<Loop>) -> Stmt {
    let Some(lp) = lp else {
        return s.clone();
    };
    let kind = match &s.kind {
        StmtKind::Break => return lp.exit.stmt(s.span),
        StmtKind::Continue => StmtKind::Jump(lp.head),
        StmtKind::BreakUnless(c) => StmtKind::If {
            arms: vec![Arm {
                cond: Expr::Unary(crate::ir::UnOp::Not, Expr::Paren(c.clone().boxed()).boxed()),
                body: vec![lp.exit.stmt(s.span)],
                span: s.span,
            }],
            els: None,
        },
        StmtKind::If { arms, els } => StmtKind::If {
            arms: arms
                .iter()
                .map(|a| Arm {
                    cond: a.cond.clone(),
                    body: a.body.iter().map(|x| escape(x, Some(lp))).collect(),
                    span: a.span,
                })
                .collect(),
            els: els
                .as_ref()
                .map(|(b, sp)| (b.iter().map(|x| escape(x, Some(lp))).collect(), *sp)),
        },
        // A loop inside has its own `break` and `continue`.
        other => other.clone(),
    };
    Stmt { span: s.span, kind }
}
