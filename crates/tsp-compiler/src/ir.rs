//! The typed program a TS model lowers to, before any target language.
//!
//! `lower` builds it from the TS and `p` prints it as P. It holds exactly what the model
//! means (machines, states, handlers, statements and typed expressions) and the TS span of
//! each statement, so another backend, such as a native checker, can run it without P.
//!
//! The statements are P-shaped: values are copied on assignment, collections are updated
//! in place (`Insert`, `Add`, `Remove`), and control flow is structured. Expressions are
//! side-effect free except `Call` (helpers may send and update vars), `New` and the
//! nondeterministic `Nondet`/`Choose`.

use crate::diag::TsSpan;
use crate::ty::Ty;

/// A whole lowered model.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// The TS file it came from.
    pub file: String,
    /// String-literal unions: name, members in declaration order.
    pub enums: Vec<(String, Vec<String>)>,
    pub events: Vec<Event>,
    /// Enums whose values are printed by name (templates, `console.log`), as TS does.
    pub enum_names: Vec<String>,
    /// Module-level pure functions.
    pub funs: Vec<Fun>,
    /// Machines and spec monitors, in declaration order.
    pub machines: Vec<Machine>,
    pub tests: Vec<Test>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub name: String,
    /// `Ty::Void` for an event without a payload.
    pub payload: Ty,
    pub span: TsSpan,
}

/// A function: a module-level helper, or a ctx helper inside its machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Fun {
    pub name: String,
    pub params: Vec<(String, Ty)>,
    /// `Ty::Void` for none.
    pub ret: Ty,
    pub body: Body,
    pub span: TsSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub name: String,
    pub span: TsSpan,
    /// A spec monitor: it observes events instead of receiving them.
    pub is_spec: bool,
    pub observes: Vec<String>,
    pub vars: Vec<Var>,
    /// Ctx helpers this machine calls.
    pub funs: Vec<Fun>,
    /// The state named `initial:`.
    pub initial: String,
    pub initial_span: TsSpan,
    /// When present, a hidden start state ([`crate::lower::INIT_STATE`]) runs this entry
    /// (var initializers, `ctx.new` fields), which ends with a goto to `initial`.
    pub init: Option<Handler>,
    pub states: Vec<State>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Var {
    /// The name in the program, which may differ from the TS name (P keywords are renamed).
    pub name: String,
    pub ty: Ty,
    pub span: TsSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub name: String,
    pub span: TsSpan,
    pub hot: bool,
    pub cold: bool,
    /// A machine state that is a blocking wait (P's `receive`): a run that ends with a
    /// machine here is a deadlock.
    pub waiting: bool,
    pub entry: Option<Handler>,
    pub exit: Option<Handler>,
    /// Event handlers: event name, handler.
    pub on: Vec<(String, Handler)>,
    pub ignore: Vec<(String, TsSpan)>,
    pub defer: Vec<(String, TsSpan)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Handler {
    pub span: TsSpan,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Test {
    pub name: String,
    pub span: TsSpan,
    pub main: String,
    /// Every machine in the test, `main` included.
    pub machines: Vec<String>,
    /// Spec monitors checked in the test.
    pub asserts: Vec<String>,
}

/// A handler or function body.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Body {
    /// The handler's parameter: an event payload, or the init state's `init` fields.
    pub param: Option<(String, Ty)>,
    /// Locals, all declared up front (P's rule), starting at their type's default.
    pub locals: Vec<(String, Ty)>,
    pub stmts: Vec<Stmt>,
    /// Continuation blocks, entered by `Jump` and `Suspend`. Empty in lowered code: the
    /// engine's receive pass ([`crate::native::split`]) makes them.
    pub blocks: Vec<Vec<Stmt>>,
    /// The waits `Suspend` names: for each, the events it takes.
    pub suspends: Vec<Vec<Resume>>,
}

/// One case of a `receive`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecvCase {
    pub event: String,
    /// The payload's name and type, for an event that has one.
    pub param: Option<(String, Ty)>,
    pub body: Vec<Stmt>,
    pub span: TsSpan,
}

/// How a suspended handler resumes on one event.
#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    pub event: String,
    /// The local that gets the payload.
    pub param: Option<String>,
    /// The block that runs next.
    pub block: u32,
    pub span: TsSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    /// The TS this statement came from.
    pub span: Option<TsSpan>,
    pub kind: StmtKind,
}

/// One `if` / `else if` arm.
#[derive(Debug, Clone, PartialEq)]
pub struct Arm {
    pub cond: Expr,
    pub body: Vec<Stmt>,
    pub span: Option<TsSpan>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// `place = value`, a copy.
    Assign(Expr, Expr),
    /// Inserts `value` at `index` of the seq at `place` (`index` = size appends).
    Insert(Expr, Expr, Expr),
    /// Adds `value` to the set at `place`.
    Add(Expr, Expr),
    /// Removes a key from the map, a value from the set, or an index from the seq at `place`.
    Remove(Expr, Expr),
    /// The first arm whose condition holds runs, else `els`.
    If {
        arms: Vec<Arm>,
        els: Option<(Vec<Stmt>, Option<TsSpan>)>,
    },
    While(Expr, Vec<Stmt>),
    /// Leaves the innermost loop unless the condition holds.
    BreakUnless(Expr),
    /// `for var in collection` (a seq's or set's elements).
    Foreach(String, Expr, Vec<Stmt>),
    Break,
    Continue,
    Return(Option<Expr>),
    Send {
        target: Expr,
        event: String,
        payload: Option<Expr>,
    },
    Raise {
        event: String,
        payload: Option<Expr>,
    },
    /// Announces an event to the spec monitors.
    Announce {
        event: String,
        payload: Option<Expr>,
    },
    /// Stops the machine.
    Halt,
    Goto(String),
    Assert(Expr, Option<Expr>),
    Print(Expr),
    /// Marks where a send/raise/announce happens, for traces (the id indexes the sites).
    Site(u32),
    /// An expression run for its effect: a call or `new`.
    Expr(Expr),
    /// P's `receive`: waits, inside the handler, for the first queued event among the
    /// cases (others stay queued), runs that case, and goes on after the statement.
    Receive(Vec<RecvCase>),
    /// Engine only (made from `Receive`): continue at a block of the body.
    Jump(u32),
    /// Engine only (made from `Receive`): stop the handler until one of
    /// `Body::suspends[i]`'s events arrives.
    Suspend(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

impl BinOp {
    pub fn text(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// A string, as text (no format escapes).
    Str(String),
    Null,
    /// A member of an enum: the enum, the member.
    Enum(String, String),
    /// The default value of a type (0, false, "", null, empty collection, all-default tuple).
    Default(Ty),
    /// A local or parameter.
    Local(String),
    /// A machine var.
    Var(String),
    /// The running machine.
    This,
    /// A nondeterministic boolean.
    Nondet,
    /// A nondeterministic int below n, or element of a collection.
    Choose(Box<Expr>),
    Field(Box<Expr>, String),
    /// A seq element by index, or a map value by key (the key must exist).
    Index(Box<Expr>, Box<Expr>),
    /// A named tuple, fields in type order.
    Tuple(Vec<(String, Expr)>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Parentheses written in the TS, kept so printed P groups the same way.
    Paren(Box<Expr>),
    /// Whether a value is a key of a map, a member of a set, or an element of a seq.
    In(Box<Expr>, Box<Expr>),
    Size(Box<Expr>),
    /// A map's keys, as a seq.
    Keys(Box<Expr>),
    /// A map's values, as a seq.
    Values(Box<Expr>),
    /// `format`: `{0}`-style placeholders filled with the args; literal braces are doubled.
    Format(String, Vec<Expr>),
    /// The name of an enum value, as a string (TS prints enums by name).
    EnumName(String, Box<Expr>),
    /// A function call: a module-level helper, or a ctx helper of this machine.
    Call(String, Vec<Expr>),
    /// Creates a machine, with its `ctx.new` fields.
    New(String, Option<Box<Expr>>),
}

impl Expr {
    pub fn boxed(self) -> Box<Expr> {
        Box::new(self)
    }

    /// A local, var or constant: reading it twice is the same as reading it once.
    pub fn is_simple(&self) -> bool {
        matches!(
            self,
            Expr::Local(_)
                | Expr::Var(_)
                | Expr::This
                | Expr::Bool(_)
                | Expr::Enum(..)
                | Expr::Null
        )
    }
}

impl Stmt {
    /// Applies `f` to every statement list nested in this one.
    pub fn blocks_mut(&mut self, f: &mut dyn FnMut(&mut Vec<Stmt>)) {
        match &mut self.kind {
            StmtKind::If { arms, els } => {
                for a in arms {
                    f(&mut a.body);
                }
                if let Some((b, _)) = els {
                    f(b);
                }
            }
            StmtKind::While(_, b) | StmtKind::Foreach(_, _, b) => f(b),
            StmtKind::Receive(cases) => {
                for c in cases {
                    f(&mut c.body);
                }
            }
            _ => {}
        }
    }
}
