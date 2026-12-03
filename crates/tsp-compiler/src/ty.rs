//! Model types and their P spelling (see docs/MODELING.md).

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Str,
    /// `MachineId` or `MachineId | null`.
    Machine,
    /// The type of the `null` literal; it fits `Machine`.
    Null,
    /// A string-literal union, lowered to a P enum of this name.
    Enum(String),
    /// An object type, lowered to a named tuple. Fields keep declaration order.
    Tuple(Vec<(String, Ty)>),
    Seq(Box<Ty>),
    Set(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    /// No value (an event without a payload, a function without a result).
    Void,
}

impl Ty {
    /// The P type.
    pub fn p(&self) -> String {
        match self {
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "string".into(),
            Ty::Machine | Ty::Null => "machine".into(),
            Ty::Enum(n) => p_ident(n),
            Ty::Tuple(fields) => {
                let f: Vec<String> = fields
                    .iter()
                    .map(|(n, t)| format!("{}: {}", p_ident(n), t.p()))
                    .collect();
                format!("({})", f.join(", "))
            }
            Ty::Seq(t) => format!("seq[{}]", t.p()),
            Ty::Set(t) => format!("set[{}]", t.p()),
            Ty::Map(k, v) => format!("map[{}, {}]", k.p(), v.p()),
            Ty::Void => "void".into(),
        }
    }

    /// The type as a TS author would write it, for messages.
    pub fn ts(&self) -> String {
        match self {
            Ty::Int => "number".into(),
            Ty::Float => "Float".into(),
            Ty::Bool => "boolean".into(),
            Ty::Str => "string".into(),
            Ty::Machine => "MachineId".into(),
            Ty::Null => "null".into(),
            Ty::Enum(n) => n.clone(),
            Ty::Tuple(fields) => {
                let f: Vec<String> = fields
                    .iter()
                    .map(|(n, t)| format!("{n}: {}", t.ts()))
                    .collect();
                format!("{{ {} }}", f.join("; "))
            }
            Ty::Seq(t) => format!("ReadonlyArray<{}>", t.ts()),
            Ty::Set(t) => format!("ReadonlySet<{}>", t.ts()),
            Ty::Map(k, v) => format!("ReadonlyMap<{}, {}>", k.ts(), v.ts()),
            Ty::Void => "void".into(),
        }
    }

    /// Whether a value of type `self` can be stored where `want` is expected.
    pub fn fits(&self, want: &Ty) -> bool {
        match (self, want) {
            (Ty::Null, Ty::Machine) => true,
            (Ty::Tuple(a), Ty::Tuple(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((n1, t1), (n2, t2))| n1 == n2 && t1.fits(t2))
            }
            (Ty::Seq(a), Ty::Seq(b)) | (Ty::Set(a), Ty::Set(b)) => a.fits(b),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => k1.fits(k2) && v1.fits(v2),
            (a, b) => a == b,
        }
    }

    /// The element type a `for…of` or `ctx.choose(collection)` yields.
    pub fn element(&self) -> Option<Ty> {
        match self {
            Ty::Seq(t) | Ty::Set(t) => Some((**t).clone()),
            Ty::Map(k, _) => Some((**k).clone()),
            _ => None,
        }
    }
}

/// A model name as a P identifier: a P reserved word gets a `tsp_` prefix, so a model may
/// use any name and the emitted P stays valid.
pub fn p_ident(name: &str) -> String {
    if P_KEYWORDS.contains(&name) {
        format!("tsp_{name}")
    } else {
        name.to_string()
    }
}

/// P reserved words, so the emitted P stays valid. Declaration and field names that are
/// one are printed with a prefix ([`p_ident`]); vars and locals are renamed.
pub const P_KEYWORDS: &[&str] = &[
    "Lemma",
    "Proof",
    "Theorem",
    "announce",
    "any",
    "as",
    "assert",
    "assume",
    "axiom",
    "bool",
    "break",
    "case",
    "choose",
    "cold",
    "compose",
    "continue",
    "creates",
    "data",
    "default",
    "defer",
    "do",
    "else",
    "ensures",
    "entry",
    "enum",
    "event",
    "eventset",
    "except",
    "exists",
    "exit",
    "false",
    "float",
    "forall",
    "foreach",
    "format",
    "fun",
    "goto",
    "halt",
    "hidee",
    "hidei",
    "hot",
    "if",
    "ignore",
    "implementation",
    "in",
    "inflight",
    "int",
    "interface",
    "invariant",
    "is",
    "keys",
    "machine",
    "main",
    "map",
    "module",
    "new",
    "null",
    "observes",
    "on",
    "pairwise",
    "param",
    "paramtest",
    "print",
    "prove",
    "pure",
    "raise",
    "receive",
    "receives",
    "refines",
    "rename",
    "requires",
    "return",
    "safe",
    "scenario",
    "send",
    "sends",
    "sent",
    "seq",
    "set",
    "sizeof",
    "spec",
    "start",
    "state",
    "string",
    "targets",
    "test",
    "this",
    "to",
    "true",
    "type",
    "union",
    "using",
    "values",
    "var",
    "while",
    "wise",
    "with",
];
