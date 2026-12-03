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
//! Statements without a `receive` stay as they are. All blocks share the body's frame, so
//! a local keeps its value across the wait. The P printer never sees the result: P has
//! `receive` itself.

use crate::diag::TsSpan;
use crate::ir::{Arm, BinOp, Body, Expr, Resume, Stmt, StmtKind};
use crate::ty::Ty;

/// `b` with its `receive`s cut into blocks; `ty_of` gives the type of a local or var.
pub fn split(b: &Body, ty_of: &dyn Fn(&Expr) -> Option<Ty>) -> Body {
    if !b.stmts.iter().any(has_receive) {
        return b.clone();
    }
    let mut s = Splitter {
        blocks: Vec::new(),
        suspends: Vec::new(),
        locals: b.locals.clone(),
        ty_of,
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

fn has_receive(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Receive(_) => true,
        StmtKind::If { arms, els } => {
            arms.iter().any(|a| a.body.iter().any(has_receive))
                || els.as_ref().is_some_and(|(b, _)| b.iter().any(has_receive))
        }
        StmtKind::While(_, b) | StmtKind::Foreach(_, _, b) => b.iter().any(has_receive),
        _ => false,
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
}

impl Splitter<'_> {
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
            if !has_receive(s) {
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
                let ty = (self.ty_of)(coll).unwrap_or(Ty::Seq(Box::new(Ty::Int)));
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
