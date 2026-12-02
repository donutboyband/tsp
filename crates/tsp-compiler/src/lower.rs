//! TS model → P source text, with a map from every generated P line back to TS.
//!
//! Three passes: `collect` reads the module's declarations (types, events, machines,
//! specs, tests, helpers); `lower_bodies` lowers every handler and helper to P lines;
//! `emit` assembles the P program. The lowering is a whitelist: a construct it does not
//! know is rejected with a located diagnostic (see `subset`).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

use crate::diag::{Diagnostic, LineIndex, TsSpan};
use crate::subset;
use crate::ty::{Ty, P_KEYWORDS};

/// The name of the hidden start state that initializes a machine's variables.
pub const INIT_STATE: &str = "TspInit";

/// (machine, state, op, event): where a `ctx.send`/`raise`/`announce` happens.
/// The text of a site marker `print`, followed by the site id.
pub const SITE_MARKER: &str = "@tsp-site ";

pub type SiteKey = (String, String, String, String);

/// The result of lowering one `.ts` file.
#[derive(Debug, Clone)]
pub struct Lowered {
    pub file: String,
    pub index: LineIndex,
    pub p_source: String,
    /// For each P line (index 0 = line 1), the TS span it came from.
    pub line_spans: Vec<Option<TsSpan>>,
    pub machines: BTreeMap<String, TsSpan>,
    /// (machine or spec, state) → TS span of the state's key.
    pub states: HashMap<(String, String), TsSpan>,
    pub events: BTreeMap<String, TsSpan>,
    /// Each event's payload type, to print enum values in traces by name.
    pub payloads: BTreeMap<String, Ty>,
    /// (machine, state, op, event) → the TS spans of `ctx.send`/`raise`/`announce` calls,
    /// where op is "send", "raise" or "announce". Traces point their steps here.
    pub sites: HashMap<SiteKey, Vec<TsSpan>>,
    /// `print "@tsp-site N"` markers placed before sends that share a site key, so a trace
    /// step can name the exact call.
    pub site_ids: HashMap<u32, TsSpan>,
    /// (machine, state, event) → the TS span of the `on:` handler.
    pub handlers: HashMap<(String, String, String), TsSpan>,
    pub tests: Vec<(String, TsSpan)>,
    pub enums: Vec<(String, Vec<String>)>,
}

impl Lowered {
    /// The TS span of 1-based P line `line`.
    pub fn span_of_p_line(&self, line: u32) -> Option<TsSpan> {
        let i = (line as usize).checked_sub(1)?;
        // A line without a span of its own (a closing brace) belongs to the nearest line above.
        self.line_spans
            .get(..=i.min(self.line_spans.len().saturating_sub(1)))?
            .iter()
            .rev()
            .flatten()
            .next()
            .copied()
    }
}

pub struct LowerOutput {
    pub index: LineIndex,
    pub lowered: Option<Lowered>,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn lower(file: &str, src: &str) -> LowerOutput {
    let index = LineIndex::new(src);
    let alloc = Allocator::default();
    let ret = Parser::new(&alloc, src, SourceType::ts()).parse();
    if !ret.diagnostics.is_empty() {
        let diagnostics = ret
            .diagnostics
            .iter()
            .map(|d| {
                let span = d
                    .labels
                    .first()
                    .map(|l| TsSpan::new(l.offset(), l.offset() + l.len()));
                Diagnostic {
                    severity: crate::diag::Severity::Error,
                    code: "tsp/syntax",
                    message: d.message.to_string(),
                    help: d.help.as_ref().map(|h| h.to_string()),
                    span,
                }
            })
            .collect();
        return LowerOutput {
            index,
            lowered: None,
            diagnostics,
        };
    }
    let mut m = Module::new(file, src);
    m.collect(&ret.program);
    if m.diags.borrow().is_empty() {
        m.lower_bodies();
        // A call that failed to lower isn't recorded, so its helper would look unused.
        if m.diags.borrow().is_empty() {
            m.check_unused_ctx_fns();
        }
    }
    let mut diagnostics = m.diags.take();
    // A named handler is lowered once per state that uses it; report each problem once.
    let mut seen = HashSet::new();
    diagnostics
        .retain(|d| seen.insert((d.code, d.span.map(|s| (s.start, s.end)), d.message.clone())));
    if !diagnostics.is_empty() {
        return LowerOutput {
            index,
            lowered: None,
            diagnostics,
        };
    }
    let lowered = m.emit(index.clone());
    LowerOutput {
        index,
        lowered: Some(lowered),
        diagnostics,
    }
}

// ---------------------------------------------------------------------------------------
// Declarations

#[derive(Clone, Copy)]
enum FnRef<'a> {
    Arrow(&'a ArrowFunctionExpression<'a>),
    Func(&'a Function<'a>),
}

impl<'a> FnRef<'a> {
    fn params(&self) -> &'a FormalParameters<'a> {
        match self {
            FnRef::Arrow(a) => &a.params,
            FnRef::Func(f) => &f.params,
        }
    }
}

struct VarDecl<'a> {
    name: String,
    pname: String,
    ty: Ty,
    init: &'a Expression<'a>,
    span: TsSpan,
}

struct Handler<'a> {
    event: String,
    span: TsSpan,
    f: FnRef<'a>,
}

#[derive(Default)]
struct StateDecl<'a> {
    name: String,
    span: TsSpan,
    entry: Option<(TsSpan, FnRef<'a>)>,
    exit: Option<(TsSpan, FnRef<'a>)>,
    on: Vec<Handler<'a>>,
    ignore: Vec<(String, TsSpan)>,
    defer: Vec<(String, TsSpan)>,
    hot: bool,
    cold: bool,
}

struct MachineDecl<'a> {
    name: String,
    span: TsSpan,
    is_spec: bool,
    vars: Vec<VarDecl<'a>>,
    initial: String,
    initial_span: TsSpan,
    states: Vec<StateDecl<'a>>,
    observes: Vec<(String, TsSpan)>,
}

struct EventDecl {
    name: String,
    payload: Ty,
    span: TsSpan,
}

struct TestDecl {
    name: String,
    span: TsSpan,
    main: (String, TsSpan),
    machines: Vec<(String, TsSpan)>,
    asserts: Vec<(String, TsSpan)>,
}

/// A ctx helper lowered for one machine.
struct HelperBody {
    params: Vec<(String, Ty)>,
    ret: Ty,
    body: Body,
}

#[derive(Clone)]
struct HelperSig {
    /// The parameters after `ctx`.
    params: Vec<(String, Ty)>,
    ret: Ty,
}

struct FuncDecl<'a> {
    name: String,
    span: TsSpan,
    params: Vec<(String, Ty)>,
    ret: Ty,
    f: &'a Function<'a>,
}

/// One line of generated P, with the TS span it came from.
#[derive(Clone)]
struct Line {
    indent: usize,
    text: String,
    span: Option<TsSpan>,
}

/// A lowered handler or function body.
struct Body {
    param: Option<(String, Ty)>,
    locals: Vec<(String, Ty)>,
    lines: Vec<Line>,
}

struct Module<'a> {
    file: String,
    /// The TS source, for cheap syntactic questions about an expression's text.
    src: String,
    diags: RefCell<Vec<Diagnostic>>,
    aliases: HashMap<String, &'a TSTypeAliasDeclaration<'a>>,
    resolving: RefCell<HashSet<String>>,
    /// Enums in declaration order: name, members.
    enums: RefCell<Vec<(String, Vec<String>)>>,
    events_bindings: HashSet<String>,
    events: Vec<EventDecl>,
    machines: Vec<MachineDecl<'a>>,
    tests: Vec<TestDecl>,
    funcs: Vec<FuncDecl<'a>>,
    /// Module-level functions whose first parameter is a ctx: lowered in each state that uses them.
    handler_fns: HashMap<String, &'a Function<'a>>,
    used_handlers: RefCell<HashSet<String>>,
    /// Events whose payload type was rejected.
    broken_events: HashSet<String>,
    /// Signatures of ctx helpers (ctx functions that handlers call), resolved on first call.
    helper_sigs: RefCell<HashMap<String, Option<HelperSig>>>,
    /// (machine, helper) pairs: each gets its own P function inside that machine.
    helper_uses: RefCell<std::collections::BTreeSet<(String, String)>>,
    helper_bodies: HashMap<(String, String), HelperBody>,
    /// Site markers that always stay: sends inside ctx helpers, whose caller's state varies.
    forced_sites: RefCell<HashSet<usize>>,
    /// Aliases used as a machine's state-name type; they don't become P enums by themselves.
    state_aliases: HashSet<String>,
    consts: HashMap<String, (String, Ty)>,
    /// Fields passed to `ctx.new(M, {...})`, per machine: the first call's fields and span.
    init_fields: RefCell<HashMap<String, (Vec<String>, TsSpan)>>,
    /// Enums whose values are printed (templates, console.log): each gets a name function.
    printed_enums: RefCell<std::collections::BTreeSet<String>>,
    sites: RefCell<HashMap<SiteKey, Vec<TsSpan>>>,
    /// Every recorded site, by marker id.
    site_list: RefCell<Vec<(SiteKey, TsSpan)>>,
    /// Lowered bodies, keyed by (machine, state, slot) where slot is "entry", "exit" or "on:E".
    bodies: HashMap<(String, String, String), Body>,
    init_bodies: HashMap<String, Body>,
    func_bodies: HashMap<String, Body>,
    /// Names in P's global scope; locals and vars that collide are renamed.
    globals: HashSet<String>,
}

fn key_name(k: &PropertyKey) -> Option<String> {
    match k {
        PropertyKey::StaticIdentifier(id) => Some(id.name.as_str().to_string()),
        PropertyKey::StringLiteral(s) => Some(js(s.value)),
        _ => None,
    }
}

/// A JS string's text; lone surrogates (rare in models) print as replacement characters.
fn js(s: oxc_str::JSStr) -> String {
    s.display().to_string()
}

fn strip_parens<'b, 'a>(mut e: &'b Expression<'a>) -> &'b Expression<'a> {
    while let Expression::ParenthesizedExpression(p) = e {
        e = &p.expression;
    }
    e
}

fn ident_name<'b>(e: &'b Expression) -> Option<&'b str> {
    match strip_parens(e) {
        Expression::Identifier(id) => Some(id.name.as_str()),
        _ => None,
    }
}

fn string_lit(e: &Expression) -> Option<String> {
    match strip_parens(e) {
        Expression::StringLiteral(s) => Some(js(s.value)),
        _ => None,
    }
}

fn arg_expr<'b, 'a>(a: &'b Argument<'a>) -> Option<&'b Expression<'a>> {
    a.as_expression()
}

/// `name<...>(args)` → name
fn callee_ident<'b>(c: &'b CallExpression) -> Option<&'b str> {
    ident_name(&c.callee)
}

fn p_string(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_escape(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}

impl<'a> Module<'a> {
    fn new(file: &str, src: &str) -> Module<'a> {
        Module {
            file: file.to_string(),
            src: src.to_string(),
            diags: RefCell::new(Vec::new()),
            aliases: HashMap::new(),
            resolving: RefCell::new(HashSet::new()),
            enums: RefCell::new(Vec::new()),
            events_bindings: HashSet::new(),
            events: Vec::new(),
            machines: Vec::new(),
            tests: Vec::new(),
            funcs: Vec::new(),
            handler_fns: HashMap::new(),
            used_handlers: RefCell::new(HashSet::new()),
            broken_events: HashSet::new(),
            helper_sigs: RefCell::new(HashMap::new()),
            helper_uses: RefCell::new(Default::default()),
            helper_bodies: HashMap::new(),
            forced_sites: RefCell::new(HashSet::new()),
            state_aliases: HashSet::new(),
            consts: HashMap::new(),
            init_fields: RefCell::new(HashMap::new()),
            printed_enums: RefCell::new(Default::default()),
            sites: RefCell::new(HashMap::new()),
            site_list: RefCell::new(Vec::new()),
            bodies: HashMap::new(),
            init_bodies: HashMap::new(),
            func_bodies: HashMap::new(),
            globals: P_KEYWORDS.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn err(&self, d: Diagnostic) {
        self.diags.borrow_mut().push(d);
    }

    fn machine(&self, name: &str) -> Option<&MachineDecl<'a>> {
        self.machines.iter().find(|m| m.name == name)
    }

    fn event(&self, name: &str) -> Option<&EventDecl> {
        self.events.iter().find(|e| e.name == name)
    }

    fn func(&self, name: &str) -> Option<&FuncDecl<'a>> {
        self.funcs.iter().find(|f| f.name == name)
    }

    fn enum_of_member(&self, member: &str) -> Option<String> {
        self.enums
            .borrow()
            .iter()
            .find(|(_, ms)| ms.iter().any(|m| m == member))
            .map(|(n, _)| n.clone())
    }

    fn enum_members(&self, name: &str) -> Vec<String> {
        self.enums
            .borrow()
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.clone())
            .unwrap_or_default()
    }

    // ---- types ------------------------------------------------------------------------

    /// Resolves a TS type annotation. `hint` names an enum made from an anonymous union.
    fn resolve(&self, t: &TSType<'a>, hint: &str) -> Option<Ty> {
        let span: TsSpan = t.span().into();
        match t {
            TSType::TSNumberKeyword(_) => Some(Ty::Int),
            TSType::TSBooleanKeyword(_) => Some(Ty::Bool),
            TSType::TSStringKeyword(_) => Some(Ty::Str),
            TSType::TSVoidKeyword(_) | TSType::TSUndefinedKeyword(_) => Some(Ty::Void),
            TSType::TSAnyKeyword(_) => {
                self.err(subset::any(span));
                None
            }
            TSType::TSParenthesizedType(p) => self.resolve(&p.type_annotation, hint),
            TSType::TSTypeLiteral(lit) => {
                let mut fields = Vec::new();
                for m in &lit.members {
                    match m {
                        TSSignature::TSPropertySignature(p) => {
                            let Some(name) = key_name(&p.key) else {
                                self.err(Diagnostic::error(
                                    "tsp/type",
                                    p.span,
                                    "computed keys aren't supported in model types",
                                ));
                                return None;
                            };
                            if p.optional {
                                self.err(
                                    Diagnostic::error("tsp/optional", p.span, "optional fields aren't supported yet")
                                        .help("give the field a value; for a machine reference use `MachineId | null`"),
                                );
                                return None;
                            }
                            let Some(ann) = &p.type_annotation else {
                                self.err(Diagnostic::error(
                                    "tsp/type",
                                    p.span,
                                    "this field needs a type",
                                ));
                                return None;
                            };
                            if !self.field_name_ok(&name, p.key.span().into()) {
                                return None;
                            }
                            let ty =
                                self.resolve(&ann.type_annotation, &format!("{hint}_{name}"))?;
                            fields.push((name, ty));
                        }
                        _ => {
                            self.err(
                                Diagnostic::error("tsp/type", m.span(), "only plain properties are allowed in model types")
                                    .help("methods, index signatures and call signatures can't be lowered to a P tuple"),
                            );
                            return None;
                        }
                    }
                }
                if fields.is_empty() {
                    return Some(Ty::Void);
                }
                Some(Ty::Tuple(fields))
            }
            TSType::TSArrayType(a) => Some(Ty::Seq(Box::new(self.resolve(&a.element_type, hint)?))),
            TSType::TSTypeOperatorType(op) => {
                // `readonly T[]`
                self.resolve(&op.type_annotation, hint)
            }
            TSType::TSUnionType(u) => self.resolve_union(u, span, hint),
            TSType::TSLiteralType(l) => match &l.literal {
                TSLiteral::StringLiteral(s) => self.enum_for(vec![js(s.value)], hint, span),
                _ => {
                    self.err(Diagnostic::error(
                        "tsp/type",
                        span,
                        "literal types other than strings aren't supported",
                    ));
                    None
                }
            },
            TSType::TSTypeReference(r) => {
                let TSTypeName::IdentifierReference(id) = &r.type_name else {
                    self.err(Diagnostic::error(
                        "tsp/type",
                        span,
                        "qualified type names aren't supported",
                    ));
                    return None;
                };
                let name = id.name.as_str();
                let args: Vec<&TSType<'a>> = r
                    .type_arguments
                    .as_ref()
                    .map(|a| a.params.iter().collect())
                    .unwrap_or_default();
                let arg = |i: usize| -> Option<Ty> {
                    match args.get(i) {
                        Some(t) => self.resolve(t, hint),
                        None => {
                            self.err(Diagnostic::error(
                                "tsp/type",
                                span,
                                format!("`{name}` needs type arguments"),
                            ));
                            None
                        }
                    }
                };
                match name {
                    "MachineId" => Some(Ty::Machine),
                    "Float" => Some(Ty::Float),
                    "ReadonlyArray" | "Array" => Some(Ty::Seq(Box::new(arg(0)?))),
                    "ReadonlySet" | "Set" => Some(Ty::Set(Box::new(arg(0)?))),
                    "ReadonlyMap" | "Map" => {
                        let k = arg(0)?;
                        Some(Ty::Map(Box::new(k), Box::new(arg(1)?)))
                    }
                    "Readonly" => arg(0),
                    "Promise" => {
                        self.err(subset::promise(span));
                        None
                    }
                    "Date" => {
                        self.err(subset::date(span));
                        None
                    }
                    _ => {
                        if let Some(alias) = self.aliases.get(name) {
                            if !self.resolving.borrow_mut().insert(name.to_string()) {
                                self.err(Diagnostic::error("tsp/type", span, format!("type `{name}` refers to itself"))
                                    .help("P has no recursive types; use a ReadonlyMap keyed by id instead"));
                                return None;
                            }
                            let r = self.resolve(&alias.type_annotation, name);
                            self.resolving.borrow_mut().remove(name);
                            r
                        } else {
                            self.err(Diagnostic::error("tsp/type", span, format!("unknown type `{name}`"))
                                .help("declare it with `type` in this file, or use a type from \"tsp\""));
                            None
                        }
                    }
                }
            }
            _ => {
                self.err(Diagnostic::error("tsp/type", span, "this type can't be lowered to P").help(
                    "use number, boolean, string, MachineId, a string-literal union, an object type, ReadonlyArray, ReadonlySet or ReadonlyMap",
                ));
                None
            }
        }
    }

    fn resolve_union(&self, u: &TSUnionType<'a>, span: TsSpan, hint: &str) -> Option<Ty> {
        let mut strings = Vec::new();
        let mut has_null = false;
        let mut others = Vec::new();
        for t in &u.types {
            match t {
                TSType::TSLiteralType(l) => match &l.literal {
                    TSLiteral::StringLiteral(s) => strings.push(js(s.value)),
                    _ => others.push(t),
                },
                TSType::TSNullKeyword(_) => has_null = true,
                _ => others.push(t),
            }
        }
        if !strings.is_empty() && others.is_empty() && !has_null {
            return self.enum_for(strings, hint, span);
        }
        if has_null && strings.is_empty() && others.len() == 1 {
            let inner = self.resolve(others[0], hint)?;
            if inner == Ty::Machine {
                return Some(Ty::Machine);
            }
            self.err(
                Diagnostic::error("tsp/optional", span, format!("`{} | null` isn't supported yet", inner.ts()))
                    .help("v1 supports only `MachineId | null`; use a sentinel value or a separate boolean flag"),
            );
            return None;
        }
        self.err(
            Diagnostic::error("tsp/union", span, "this union can't be lowered to P").help(
                "a union must be all string literals (lowered to an enum) or `MachineId | null`",
            ),
        );
        None
    }

    /// The enum with exactly `members`, created if new. P enum members are global, so a
    /// member may belong to only one enum.
    /// When `t` is a handler's ctx type (`Ctx`, `SpecCtx`, `MachineCtx`, `SpecMachineCtx`, or
    /// an alias of one), the aliases it names as state names.
    fn ctx_type(&self, t: &TSType<'a>, depth: usize) -> Option<Vec<String>> {
        let TSType::TSTypeReference(r) = t else {
            return None;
        };
        let TSTypeName::IdentifierReference(i) = &r.type_name else {
            return None;
        };
        match i.name.as_str() {
            "Ctx" | "SpecCtx" | "MachineCtx" | "SpecMachineCtx" => Some(
                r.type_arguments
                    .as_ref()
                    .and_then(|a| a.params.get(2))
                    .and_then(|s| match s {
                        TSType::TSTypeReference(sr) => match &sr.type_name {
                            TSTypeName::IdentifierReference(si) => {
                                Some(si.name.as_str().to_string())
                            }
                            _ => None,
                        },
                        _ => None,
                    })
                    .into_iter()
                    .collect(),
            ),
            other if depth < 8 => {
                let a = self.aliases.get(other)?;
                self.ctx_type(&a.type_annotation, depth + 1)
            }
            _ => None,
        }
    }

    /// Object fields become P tuple fields, which can't be P reserved words.
    fn field_name_ok(&self, name: &str, span: TsSpan) -> bool {
        if P_KEYWORDS.contains(&name) {
            self.err(
                Diagnostic::error(
                    "tsp/reserved",
                    span,
                    format!("`{name}` is a reserved word in P, so it can't name a field"),
                )
                .help(format!(
                    "rename the field, e.g. `{name}_` or a more specific name"
                )),
            );
            return false;
        }
        true
    }

    fn enum_for(&self, mut members: Vec<String>, hint: &str, span: TsSpan) -> Option<Ty> {
        let mut seen = HashSet::new();
        members.retain(|m| seen.insert(m.clone()));
        let mut sorted = members.clone();
        sorted.sort();
        for (name, ms) in self.enums.borrow().iter() {
            let mut s = ms.clone();
            s.sort();
            if s == sorted {
                return Some(Ty::Enum(name.clone()));
            }
        }
        for m in &members {
            if let Some(other) = self.enum_of_member(m) {
                self.err(
                    Diagnostic::error(
                        "tsp/enum-overlap",
                        span,
                        format!("\"{m}\" is also a member of the string union `{other}`, and P enum members must be unique"),
                    )
                    .help(format!("declare one `type` alias for the shared union and reuse it, or rename \"{m}\" in one of them")),
                );
                return None;
            }
            if !is_p_ident(m) {
                self.err(Diagnostic::error(
                    "tsp/enum-member",
                    span,
                    format!("\"{m}\" isn't a valid P identifier, so it can't be an enum member"),
                ));
                return None;
            }
        }
        let name = if hint.is_empty() {
            "Enum".to_string()
        } else {
            hint.to_string()
        };
        let mut unique = name.clone();
        let mut i = 2;
        while self.enums.borrow().iter().any(|(n, _)| *n == unique) {
            unique = format!("{name}{i}");
            i += 1;
        }
        self.enums.borrow_mut().push((unique.clone(), members));
        Some(Ty::Enum(unique))
    }

    // ---- pass 1: collect --------------------------------------------------------------

    fn collect(&mut self, program: &'a Program<'a>) {
        let mut decls: Vec<(&'a Declaration<'a>, bool)> = Vec::new();
        for stmt in &program.body {
            match stmt {
                Statement::ImportDeclaration(imp) => {
                    let src = js(imp.source.value);
                    if src != "tsp" {
                        self.err(subset::import(imp.span.into(), &src));
                    }
                }
                Statement::ExportDeclaration(e) => decls.push((&e.declaration, true)),
                Statement::ExportNamedDeclaration(e) if e.specifiers.is_empty() => {}
                Statement::VariableDeclaration(_)
                | Statement::FunctionDeclaration(_)
                | Statement::TSTypeAliasDeclaration(_)
                | Statement::ClassDeclaration(_)
                | Statement::TSInterfaceDeclaration(_)
                | Statement::TSEnumDeclaration(_) => {
                    let d = stmt.as_declaration().expect("declaration");
                    decls.push((d, false));
                }
                Statement::EmptyStatement(_) => {}
                other => self.err(
                    Diagnostic::error("tsp/module", other.span(), "only declarations are allowed at the top level of a model")
                        .help("declare events, types, machines, specs, tests and helper functions; put logic in handlers"),
                ),
            }
        }
        // Type aliases first: everything else may refer to them.
        for (d, _) in &decls {
            if let Declaration::TSTypeAliasDeclaration(a) = d {
                if a.type_parameters.is_some() {
                    self.err(Diagnostic::error(
                        "tsp/type",
                        a.span,
                        "generic type aliases aren't supported",
                    ));
                }
                self.aliases.insert(a.id.name.as_str().to_string(), a);
            }
        }
        // Named handlers, and the state-name aliases their ctx types and `machine(E)<V, S>` name.
        for (d, _) in &decls {
            match d {
                Declaration::FunctionDeclaration(f) => {
                    let first = f
                        .params
                        .items
                        .first()
                        .and_then(|p| p.type_annotation.as_ref());
                    if let (Some(id), Some(t)) = (&f.id, first) {
                        if let Some(states) = self.ctx_type(&t.type_annotation, 0) {
                            self.handler_fns.insert(id.name.as_str().to_string(), f);
                            self.state_aliases.extend(states);
                        }
                    }
                }
                Declaration::VariableDeclaration(v) => {
                    for decl in &v.declarations {
                        if let Some(Expression::CallExpression(c)) =
                            decl.init.as_ref().map(strip_parens)
                        {
                            if let (Expression::CallExpression(_), Some(targs)) =
                                (&c.callee, &c.type_arguments)
                            {
                                if let Some(TSType::TSTypeReference(r)) = targs.params.get(1) {
                                    if let TSTypeName::IdentifierReference(i) = &r.type_name {
                                        self.state_aliases.insert(i.name.as_str().to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // Named string unions become enums named after their alias. State-name aliases are
        // only validated: they become enums only if model data uses them.
        let mut alias_names: Vec<&String> = self.aliases.keys().collect();
        alias_names.sort_by_key(|n| self.aliases[*n].span.start);
        for name in alias_names {
            let a = self.aliases[name];
            if matches!(
                a.type_annotation,
                TSType::TSUnionType(_) | TSType::TSLiteralType(_)
            ) {
                if self.state_aliases.contains(name) {
                    let saved = self.enums.borrow().clone();
                    let _ = self.resolve(&a.type_annotation, name);
                    *self.enums.borrow_mut() = saved;
                } else {
                    let _ = self.resolve(&a.type_annotation, name);
                }
            }
        }
        // Then every other alias, so a bad one is reported even if nothing uses it yet.
        let mut rest: Vec<&TSTypeAliasDeclaration<'a>> = self.aliases.values().copied().collect();
        rest.sort_by_key(|a| a.span.start);
        for a in rest {
            // `typeof E` and handler ctx types are only for tsc.
            if matches!(a.type_annotation, TSType::TSTypeQuery(_))
                || self.ctx_type(&a.type_annotation, 0).is_some()
            {
                continue;
            }
            if !matches!(
                a.type_annotation,
                TSType::TSUnionType(_) | TSType::TSLiteralType(_)
            ) {
                let _ = self.resolve(&a.type_annotation, a.id.name.as_str());
            }
        }
        // Globals that locals must not shadow.
        for (d, _) in &decls {
            match d {
                Declaration::VariableDeclaration(v) => {
                    for decl in &v.declarations {
                        if let BindingPattern::BindingIdentifier(id) = &decl.id {
                            self.globals.insert(id.name.as_str().to_string());
                        }
                    }
                }
                Declaration::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        self.globals.insert(id.name.as_str().to_string());
                    }
                }
                _ => {}
            }
        }
        for (d, _) in &decls {
            self.collect_decl(d);
        }
        for (_, ms) in self.enums.borrow().iter() {
            for m in ms {
                self.globals.insert(m.clone());
            }
        }
        for e in &self.events {
            self.globals.insert(e.name.clone());
        }
        for (n, _) in self.enums.borrow().iter() {
            self.globals.insert(n.clone());
        }
        // Name vars only now: inline unions inside `vars` add enum members to the globals.
        for m in &mut self.machines {
            for v in &mut m.vars {
                v.pname = if self.globals.contains(&v.name) {
                    format!("v_{}", v.name)
                } else {
                    v.name.clone()
                };
            }
        }
        self.check_names();
        self.check_references();
    }

    fn collect_decl(&mut self, d: &'a Declaration<'a>) {
        match d {
            Declaration::TSTypeAliasDeclaration(_) => {}
            Declaration::ClassDeclaration(c) => self.err(subset::class(c.span.into())),
            Declaration::TSInterfaceDeclaration(i) => self.err(
                Diagnostic::error("tsp/interface", i.span, "interfaces aren't supported in models yet")
                    .help(format!("write `type {} = {{ ... }}` instead", i.id.name.as_str())),
            ),
            Declaration::TSEnumDeclaration(e) => self.err(
                Diagnostic::error("tsp/ts-enum", e.span, "TS `enum` isn't supported")
                    .help("use a string-literal union, e.g. `type Status = \"Pending\" | \"Done\"`; it lowers to a P enum"),
            ),
            Declaration::FunctionDeclaration(f) => self.collect_function(f),
            Declaration::VariableDeclaration(v) => {
                if v.declare {
                    self.err(
                        Diagnostic::error("tsp/ambient", v.span, "`declare` values come from outside the model")
                            .help("give the const a literal value in this file"),
                    );
                    return;
                }
                if v.kind != VariableDeclarationKind::Const {
                    self.err(subset::outer_let(v.span.into()));
                    return;
                }
                for decl in &v.declarations {
                    let BindingPattern::BindingIdentifier(id) = &decl.id else {
                        self.err(Diagnostic::error("tsp/module", decl.span, "destructuring isn't allowed at module level"));
                        continue;
                    };
                    let name = id.name.as_str().to_string();
                    let Some(init) = &decl.init else {
                        self.err(Diagnostic::error("tsp/module", decl.span, "a module-level const needs a value"));
                        continue;
                    };
                    self.collect_const(name, decl.span.into(), init);
                }
            }
            other => self.err(Diagnostic::error("tsp/module", other.span(), "this declaration isn't supported in a model")),
        }
    }

    fn collect_function(&mut self, f: &'a Function<'a>) {
        let span: TsSpan = f.span.into();
        if f.r#async {
            self.err(subset::async_fn(span));
            return;
        }
        if f.generator {
            self.err(subset::generator(span));
            return;
        }
        let Some(id) = &f.id else { return };
        let name = id.name.as_str().to_string();
        if f.declare || f.body.is_none() {
            self.err(
                Diagnostic::error("tsp/ambient", span, "a function without a body can't be lowered")
                    .help("model files hold the whole model: write the body (P has no overloads or external functions)"),
            );
            return;
        }
        if f.type_parameters.is_some() {
            self.err(Diagnostic::error(
                "tsp/generic",
                span,
                "generic helper functions aren't supported yet",
            ));
            return;
        }
        // A function whose first parameter is a ctx is a named handler; it is lowered where used.
        if self.handler_fns.contains_key(&name) {
            return;
        }
        let mut params = Vec::new();
        for p in &f.params.items {
            let BindingPattern::BindingIdentifier(pid) = &p.pattern else {
                self.err(Diagnostic::error(
                    "tsp/param",
                    p.span,
                    "helper parameters must be plain names",
                ));
                return;
            };
            let Some(ann) = &p.type_annotation else {
                self.err(
                    Diagnostic::error(
                        "tsp/param",
                        p.span,
                        "helper parameters need a type annotation",
                    )
                    .help("P functions are typed; write e.g. `(n: number)`"),
                );
                return;
            };
            let pname = pid.name.as_str().to_string();
            let Some(ty) = self.resolve(&ann.type_annotation, &format!("{name}_{pname}")) else {
                return;
            };
            params.push((pname, ty));
        }
        if f.params.rest.is_some() {
            self.err(Diagnostic::error(
                "tsp/param",
                span,
                "rest parameters aren't supported",
            ));
            return;
        }
        let ret = match &f.return_type {
            Some(r) => match self.resolve(&r.type_annotation, &format!("{name}_result")) {
                Some(t) => t,
                None => return,
            },
            None => {
                self.err(
                    Diagnostic::error(
                        "tsp/return-type",
                        span,
                        format!("helper `{name}` needs a return type annotation"),
                    )
                    .help("write `function f(...): number { ... }`, or `: void`"),
                );
                return;
            }
        };
        self.funcs.push(FuncDecl {
            name,
            span,
            params,
            ret,
            f,
        });
    }

    fn collect_const(&mut self, name: String, span: TsSpan, init: &'a Expression<'a>) {
        let e = strip_parens(init);
        match e {
            Expression::NumericLiteral(n) if n.value.fract() == 0.0 => {
                self.consts.insert(name, (format!("{}", n.value as i64), Ty::Int));
            }
            Expression::BooleanLiteral(b) => {
                self.consts.insert(name, (b.value.to_string(), Ty::Bool));
            }
            Expression::StringLiteral(s) => {
                self.consts.insert(name, (p_string(&js(s.value)), Ty::Str));
            }
            Expression::CallExpression(c) => {
                if callee_ident(c) == Some("events") {
                    self.collect_events(name, c);
                } else if callee_ident(c) == Some("test") {
                    self.collect_test(name, span, c);
                } else if let Expression::CallExpression(inner) = strip_parens(&c.callee) {
                    match callee_ident(inner) {
                        Some(kind @ ("machine" | "spec")) => {
                            let ev = inner.arguments.first().and_then(arg_expr).and_then(ident_name);
                            if !ev.is_some_and(|n| self.events_bindings.contains(n)) {
                                self.err(
                                    Diagnostic::error("tsp/events", inner.span, format!("`{kind}(...)` takes the model's events"))
                                        .help("declare `const E = events<{ ... }>()` above, then write `machine(E)({ ... })`"),
                                );
                                return;
                            }
                            self.collect_machine(name, span, kind == "spec", c);
                        }
                        _ => self.err(Diagnostic::error("tsp/module", span, "unknown declaration")),
                    }
                } else {
                    self.err(
                        Diagnostic::error("tsp/module", c.span, "a module-level const must be a model declaration or a literal")
                            .help("use events<...>(), machine(E)({...}), spec(E)({...}), test({...}), or a number/string/boolean literal"),
                    );
                }
            }
            _ => self.err(
                Diagnostic::error("tsp/module", e.span(), "a module-level const must be a model declaration or a literal")
                    .help("use events<...>(), machine(E)({...}), spec(E)({...}), test({...}), or a number/string/boolean literal"),
            ),
        }
    }

    fn collect_events(&mut self, binding: String, c: &'a CallExpression<'a>) {
        let Some(targs) = &c.type_arguments else {
            self.err(
                Diagnostic::error(
                    "tsp/events",
                    c.span,
                    "events<...>() needs a type argument: the event map",
                )
                .help("write `events<{ Ping: { from: MachineId }; Done: void }>()`"),
            );
            return;
        };
        let lit = match targs.params.first() {
            Some(TSType::TSTypeLiteral(l)) => l,
            Some(TSType::TSTypeReference(r)) => {
                let alias = match &r.type_name {
                    TSTypeName::IdentifierReference(i) => {
                        self.aliases.get(i.name.as_str()).copied()
                    }
                    _ => None,
                };
                match alias.map(|a| &a.type_annotation) {
                    Some(TSType::TSTypeLiteral(l)) => l,
                    _ => {
                        self.err(Diagnostic::error(
                            "tsp/events",
                            r.span,
                            "the event map must be an object type",
                        ));
                        return;
                    }
                }
            }
            _ => {
                self.err(Diagnostic::error(
                    "tsp/events",
                    c.span,
                    "the event map must be an object type",
                ));
                return;
            }
        };
        self.events_bindings.insert(binding);
        for m in &lit.members {
            let TSSignature::TSPropertySignature(p) = m else {
                self.err(Diagnostic::error(
                    "tsp/events",
                    m.span(),
                    "each event is a property: `Name: { ...payload }`",
                ));
                continue;
            };
            let Some(name) = key_name(&p.key) else {
                continue;
            };
            let payload = match &p.type_annotation {
                Some(a) => match self.resolve(&a.type_annotation, &name) {
                    Some(t) => t,
                    None => {
                        // already reported; uses of the event shouldn't add errors
                        self.broken_events.insert(name);
                        continue;
                    }
                },
                None => Ty::Void,
            };
            if self.events.iter().any(|e| e.name == name) {
                self.err(Diagnostic::error(
                    "tsp/events",
                    p.span,
                    format!("event `{name}` is declared twice"),
                ));
                continue;
            }
            self.events.push(EventDecl {
                name,
                payload,
                span: p.span.into(),
            });
        }
    }

    fn collect_test(&mut self, name: String, span: TsSpan, c: &'a CallExpression<'a>) {
        let Some(Expression::ObjectExpression(obj)) =
            c.arguments.first().and_then(arg_expr).map(strip_parens)
        else {
            self.err(Diagnostic::error(
                "tsp/test",
                c.span,
                "test(...) takes an object: { main, machines, assert }",
            ));
            return;
        };
        let mut main = None;
        let mut machines = Vec::new();
        let mut asserts = Vec::new();
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/test",
                    p.span(),
                    "spread isn't allowed here",
                ));
                continue;
            };
            let key = key_name(&p.key).unwrap_or_default();
            let names = |e: &Expression| -> Option<Vec<(String, TsSpan)>> {
                match strip_parens(e) {
                    Expression::ArrayExpression(a) => a
                        .elements
                        .iter()
                        .map(|el| {
                            el.as_expression().and_then(|x| {
                                ident_name(x).map(|n| (n.to_string(), x.span().into()))
                            })
                        })
                        .collect(),
                    _ => None,
                }
            };
            match key.as_str() {
                "main" => match ident_name(&p.value) {
                    Some(n) => main = Some((n.to_string(), p.value.span().into())),
                    None => self.err(Diagnostic::error(
                        "tsp/test",
                        p.value.span(),
                        "`main` must name a machine",
                    )),
                },
                "machines" => match names(&p.value) {
                    Some(v) => machines = v,
                    None => self.err(Diagnostic::error(
                        "tsp/test",
                        p.value.span(),
                        "`machines` must be an array of machine names",
                    )),
                },
                "assert" => match names(&p.value) {
                    Some(v) => asserts = v,
                    None => self.err(Diagnostic::error(
                        "tsp/test",
                        p.value.span(),
                        "`assert` must be an array of spec names",
                    )),
                },
                _ => self.err(
                    Diagnostic::error("tsp/test", p.span, format!("unknown test option `{key}`"))
                        .help("a test takes `main`, `machines` and `assert`"),
                ),
            }
        }
        let Some(main) = main else {
            self.err(Diagnostic::error(
                "tsp/test",
                c.span,
                "a test needs `main`: the machine that starts the run",
            ));
            return;
        };
        self.tests.push(TestDecl {
            name,
            span,
            main,
            machines,
            asserts,
        });
    }

    fn collect_machine(
        &mut self,
        name: String,
        span: TsSpan,
        is_spec: bool,
        c: &'a CallExpression<'a>,
    ) {
        let kind = if is_spec { "spec" } else { "machine" };
        let Some(Expression::ObjectExpression(obj)) =
            c.arguments.first().and_then(arg_expr).map(strip_parens)
        else {
            self.err(Diagnostic::error(
                "tsp/machine",
                c.span,
                format!("{kind}(E)(...) takes an object literal"),
            ));
            return;
        };
        let mut md = MachineDecl {
            name: name.clone(),
            span,
            is_spec,
            vars: Vec::new(),
            initial: String::new(),
            initial_span: span,
            states: Vec::new(),
            observes: Vec::new(),
        };
        // `machine(E)<Vars, States>({...})`: the declared var types win over inference.
        let declared: Option<Vec<(String, Ty)>> =
            match c.type_arguments.as_ref().and_then(|t| t.params.first()) {
                Some(TSType::TSTypeLiteral(l)) if l.members.is_empty() => Some(Vec::new()),
                Some(t) => match self.resolve(t, &name) {
                    Some(Ty::Tuple(fields)) => Some(fields),
                    Some(_) => {
                        self.err(Diagnostic::error(
                            "tsp/vars",
                            t.span(),
                            "the vars type must be an object type",
                        ));
                        None
                    }
                    None => None,
                },
                None => None,
            };
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/machine",
                    p.span(),
                    "spread and methods aren't allowed in a declaration",
                ));
                continue;
            };
            let key = key_name(&p.key).unwrap_or_default();
            match key.as_str() {
                "vars" => self.collect_vars(&mut md, &p.value, declared.as_deref()),
                "initial" => match string_lit(&p.value) {
                    Some(s) => {
                        md.initial = s;
                        md.initial_span = p.value.span().into();
                    }
                    None => self.err(Diagnostic::error(
                        "tsp/machine",
                        p.value.span(),
                        "`initial` must be a state name string",
                    )),
                },
                "states" => self.collect_states(&mut md, &p.value),
                "observes" if is_spec => match strip_parens(&p.value) {
                    Expression::ArrayExpression(a) => {
                        for el in &a.elements {
                            match el.as_expression().and_then(string_lit) {
                                Some(s) => md.observes.push((s, el.span().into())),
                                None => self.err(Diagnostic::error(
                                    "tsp/spec",
                                    el.span(),
                                    "`observes` lists event names",
                                )),
                            }
                        }
                    }
                    _ => self.err(Diagnostic::error(
                        "tsp/spec",
                        p.value.span(),
                        "`observes` must be an array of event names",
                    )),
                },
                _ => self.err(
                    Diagnostic::error(
                        "tsp/machine",
                        p.span,
                        format!("unknown {kind} option `{key}`"),
                    )
                    .help(if is_spec {
                        "a spec takes `observes`, `vars`, `initial` and `states`"
                    } else {
                        "a machine takes `vars`, `initial` and `states`"
                    }),
                ),
            }
        }
        if md.initial.is_empty() {
            self.err(Diagnostic::error(
                "tsp/machine",
                c.span,
                format!("{kind} `{name}` needs `initial`: its start state"),
            ));
        } else if !md.states.iter().any(|s| s.name == md.initial) {
            self.err(Diagnostic::error(
                "tsp/machine",
                md.initial_span,
                format!("no state named `{}`", md.initial),
            ));
        }
        if is_spec && md.observes.is_empty() {
            self.err(Diagnostic::error(
                "tsp/spec",
                c.span,
                format!("spec `{name}` must observe at least one event"),
            ));
        }
        self.machines.push(md);
    }

    fn collect_vars(
        &mut self,
        md: &mut MachineDecl<'a>,
        e: &'a Expression<'a>,
        declared: Option<&[(String, Ty)]>,
    ) {
        let Expression::ObjectExpression(obj) = strip_parens(e) else {
            self.err(Diagnostic::error(
                "tsp/vars",
                e.span(),
                "`vars` must be an object literal of initial values",
            ));
            return;
        };
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/vars",
                    p.span(),
                    "spread and methods aren't allowed in `vars`",
                ));
                continue;
            };
            let Some(name) = key_name(&p.key) else {
                self.err(Diagnostic::error(
                    "tsp/vars",
                    p.span,
                    "computed keys aren't allowed in `vars`",
                ));
                continue;
            };
            let hint = format!("{}_{}", md.name, name);
            let ty = match declared.and_then(|d| d.iter().find(|(f, _)| *f == name)) {
                Some((_, t)) => t.clone(),
                None => {
                    let Some(ty) = self.init_type(&p.value, &hint) else {
                        continue;
                    };
                    ty
                }
            };
            let pname = if self.globals.contains(&name) {
                format!("v_{name}")
            } else {
                name.clone()
            };
            md.vars.push(VarDecl {
                name,
                pname,
                ty,
                init: &p.value,
                span: p.span.into(),
            });
        }
    }

    /// The type of a variable from its initial value.
    fn init_type(&self, e: &'a Expression<'a>, hint: &str) -> Option<Ty> {
        let e = strip_parens(e);
        match e {
            Expression::TSAsExpression(a) => self.resolve(&a.type_annotation, hint),
            Expression::TSSatisfiesExpression(a) => self.resolve(&a.type_annotation, hint),
            Expression::NumericLiteral(n) => {
                if n.value.fract() != 0.0 {
                    self.err(Diagnostic::error("tsp/float", n.span, "a fractional number in an `int` position")
                        .help("plain `number` lowers to P int; write `1.5 as Float` for a float variable"));
                    return None;
                }
                Some(Ty::Int)
            }
            Expression::UnaryExpression(u) if u.operator == UnaryOperator::UnaryNegation => {
                self.init_type(&u.argument, hint)
            }
            Expression::BooleanLiteral(_) => Some(Ty::Bool),
            Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => Some(Ty::Str),
            Expression::NewExpression(n) => self.new_collection_type(n, hint),
            Expression::ObjectExpression(o) => {
                let mut fields = Vec::new();
                for p in &o.properties {
                    let ObjectPropertyKind::ObjectProperty(p) = p else {
                        self.err(Diagnostic::error(
                            "tsp/vars",
                            p.span(),
                            "spread isn't allowed in an initial value",
                        ));
                        return None;
                    };
                    let k = key_name(&p.key)?;
                    if !self.field_name_ok(&k, p.key.span().into()) {
                        return None;
                    }
                    fields.push((k.clone(), self.init_type(&p.value, &format!("{hint}_{k}"))?));
                }
                Some(Ty::Tuple(fields))
            }
            Expression::NullLiteral(n) => {
                self.err(
                    Diagnostic::error("tsp/vars", n.span, "`null` needs a type to lower to P")
                        .help("write `null as MachineId | null`"),
                );
                None
            }
            _ => {
                self.err(
                    Diagnostic::error("tsp/vars", e.span(), "can't tell this variable's type from its initial value")
                        .help("add a type with `as`, e.g. `[] as ReadonlyArray<number>` or `\"Idle\" as Status`"),
                );
                None
            }
        }
    }

    fn new_collection_type(&self, n: &NewExpression<'a>, hint: &str) -> Option<Ty> {
        let span: TsSpan = n.span.into();
        let Some(callee) = ident_name(&n.callee) else {
            self.err(subset::class(span));
            return None;
        };
        let targs: Vec<&TSType<'a>> = n
            .type_arguments
            .as_ref()
            .map(|a| a.params.iter().collect())
            .unwrap_or_default();
        match callee {
            "Map" | "Set" if !n.arguments.is_empty() => {
                self.err(Diagnostic::error("tsp/collection", span, format!("`new {callee}(...)` with initial entries isn't supported yet"))
                    .help(format!("start from `new {callee}<...>()` and add entries in the initial state's entry")));
                None
            }
            "Map" if targs.len() == 2 => {
                let k = self.resolve(targs[0], hint)?;
                Some(Ty::Map(
                    Box::new(k),
                    Box::new(self.resolve(targs[1], hint)?),
                ))
            }
            "Set" if targs.len() == 1 => Some(Ty::Set(Box::new(self.resolve(targs[0], hint)?))),
            "Map" | "Set" => {
                self.err(
                    Diagnostic::error(
                        "tsp/collection",
                        span,
                        format!("`new {callee}()` needs type arguments"),
                    )
                    .help(format!(
                        "write e.g. `new {callee}<number{}>()`",
                        if callee == "Map" { ", boolean" } else { "" }
                    )),
                );
                None
            }
            "Date" => {
                self.err(subset::date(span));
                None
            }
            "Promise" => {
                self.err(subset::promise(span));
                None
            }
            _ => {
                self.err(subset::class(span));
                None
            }
        }
    }

    fn handler_ref(&self, e: &'a Expression<'a>) -> Option<FnRef<'a>> {
        match strip_parens(e) {
            Expression::ArrowFunctionExpression(a) => {
                if a.r#async {
                    self.err(subset::async_fn(a.span.into()));
                    return None;
                }
                Some(FnRef::Arrow(a))
            }
            Expression::FunctionExpression(f) => {
                if f.r#async {
                    self.err(subset::async_fn(f.span.into()));
                    return None;
                }
                if f.generator {
                    self.err(subset::generator(f.span.into()));
                    return None;
                }
                Some(FnRef::Func(f))
            }
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                match self.handler_fns.get(name) {
                    Some(f) => {
                        self.used_handlers.borrow_mut().insert(name.to_string());
                        Some(FnRef::Func(f))
                    }
                    None => {
                        self.err(
                            Diagnostic::error(
                                "tsp/handler",
                                id.span,
                                format!("`{name}` isn't a named handler"),
                            )
                            .help("declare `function name(ctx: MachineCtx<typeof E, Vars, States>, e: Payload<typeof E, \"Event\">) { ... }` at module level, or write the handler inline"),
                        );
                        None
                    }
                }
            }
            other => {
                self.err(Diagnostic::error(
                    "tsp/handler",
                    other.span(),
                    "a handler must be an arrow function `(ctx, e) => ...`",
                ));
                None
            }
        }
    }

    fn collect_states(&mut self, md: &mut MachineDecl<'a>, e: &'a Expression<'a>) {
        let Expression::ObjectExpression(obj) = strip_parens(e) else {
            self.err(Diagnostic::error(
                "tsp/states",
                e.span(),
                "`states` must be an object literal",
            ));
            return;
        };
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/states",
                    p.span(),
                    "spread and methods aren't allowed in `states`",
                ));
                continue;
            };
            let Some(sname) = key_name(&p.key) else {
                self.err(Diagnostic::error(
                    "tsp/states",
                    p.span,
                    "state names must be static",
                ));
                continue;
            };
            if sname == INIT_STATE {
                self.err(Diagnostic::error(
                    "tsp/states",
                    p.key.span(),
                    format!("`{INIT_STATE}` is reserved by tsp"),
                ));
                continue;
            }
            let mut sd = StateDecl {
                name: sname.clone(),
                span: p.key.span().into(),
                ..Default::default()
            };
            let Expression::ObjectExpression(body) = strip_parens(&p.value) else {
                self.err(Diagnostic::error(
                    "tsp/states",
                    p.value.span(),
                    "a state is an object: { entry, exit, on, ignore, defer }",
                ));
                continue;
            };
            for sp in &body.properties {
                let ObjectPropertyKind::ObjectProperty(sp) = sp else {
                    let (span, method) = match sp {
                        ObjectPropertyKind::MethodProperty(m) => (m.span, true),
                        _ => (sp.span(), false),
                    };
                    let d = Diagnostic::error(
                        "tsp/states",
                        span,
                        "spread and methods aren't allowed in a state",
                    );
                    self.err(if method {
                        d.help("write `entry: (ctx) => { ... }`")
                    } else {
                        d
                    });
                    continue;
                };
                let k = key_name(&sp.key).unwrap_or_default();
                let event_list = |this: &Self, v: &'a Expression<'a>| -> Vec<(String, TsSpan)> {
                    match strip_parens(v) {
                        Expression::ArrayExpression(a) => a
                            .elements
                            .iter()
                            .filter_map(|el| match el.as_expression().and_then(string_lit) {
                                Some(s) => Some((s, el.span().into())),
                                None => {
                                    this.err(Diagnostic::error(
                                        "tsp/states",
                                        el.span(),
                                        "expected an event name",
                                    ));
                                    None
                                }
                            })
                            .collect(),
                        _ => {
                            this.err(Diagnostic::error(
                                "tsp/states",
                                v.span(),
                                "expected an array of event names",
                            ));
                            Vec::new()
                        }
                    }
                };
                match k.as_str() {
                    "entry" => sd.entry = self.handler_ref(&sp.value).map(|f| (sp.span.into(), f)),
                    "exit" => sd.exit = self.handler_ref(&sp.value).map(|f| (sp.span.into(), f)),
                    "on" => {
                        let Expression::ObjectExpression(on) = strip_parens(&sp.value) else {
                            self.err(Diagnostic::error(
                                "tsp/states",
                                sp.value.span(),
                                "`on` maps event names to handlers",
                            ));
                            continue;
                        };
                        for h in &on.properties {
                            let ObjectPropertyKind::ObjectProperty(h) = h else {
                                self.err(Diagnostic::error(
                                    "tsp/states",
                                    h.span(),
                                    "write `Event: (ctx, e) => { ... }`",
                                ));
                                continue;
                            };
                            let Some(ev) = key_name(&h.key) else { continue };
                            if let Some(f) = self.handler_ref(&h.value) {
                                sd.on.push(Handler {
                                    event: ev,
                                    span: h.span.into(),
                                    f,
                                });
                            }
                        }
                    }
                    "ignore" => sd.ignore = event_list(self, &sp.value),
                    "defer" if !md.is_spec => sd.defer = event_list(self, &sp.value),
                    "hot" | "cold" if md.is_spec => match strip_parens(&sp.value) {
                        Expression::BooleanLiteral(b) => {
                            if k == "hot" {
                                sd.hot = b.value
                            } else {
                                sd.cold = b.value
                            }
                        }
                        _ => self.err(Diagnostic::error(
                            "tsp/states",
                            sp.value.span(),
                            format!("`{k}` must be true or false"),
                        )),
                    },
                    _ => self.err(
                        Diagnostic::error(
                            "tsp/states",
                            sp.span,
                            format!("unknown state option `{k}`"),
                        )
                        .help(if md.is_spec {
                            "a spec state takes `entry`, `exit`, `on`, `ignore`, `hot` and `cold`"
                        } else {
                            "a state takes `entry`, `exit`, `on`, `ignore` and `defer`"
                        }),
                    ),
                }
            }
            if sd.hot && sd.cold {
                self.err(Diagnostic::error(
                    "tsp/states",
                    sd.span,
                    "a state can't be both hot and cold",
                ));
            }
            md.states.push(sd);
        }
    }

    /// Rejects declaration names P can't use: reserved words, and enum members that clash
    /// with an event (P puts both in one scope).
    fn check_names(&self) {
        let reserved = |name: &str, what: &str, span: TsSpan| {
            if P_KEYWORDS.contains(&name) {
                self.err(
                    Diagnostic::error(
                        "tsp/reserved",
                        span,
                        format!("`{name}` is a reserved word in P, so it can't name a {what}"),
                    )
                    .help("rename it"),
                );
            }
        };
        for e in &self.events {
            reserved(&e.name, "event", e.span);
        }
        for m in &self.machines {
            reserved(&m.name, if m.is_spec { "spec" } else { "machine" }, m.span);
            for s in &m.states {
                reserved(&s.name, "state", s.span);
            }
        }
        for f in &self.funcs {
            reserved(&f.name, "function", f.span);
        }
        for t in &self.tests {
            reserved(&t.name, "test", t.span);
        }
        for (en, members) in self.enums.borrow().iter() {
            for m in members {
                if P_KEYWORDS.contains(&m.as_str()) {
                    let span: TsSpan = self
                        .aliases
                        .get(en)
                        .map(|a| a.span.into())
                        .unwrap_or_default();
                    self.err(Diagnostic::error("tsp/reserved", span, format!("\"{m}\" is a reserved word in P, so it can't be a member of `{en}`"))
                        .help("rename the string"));
                }
                if let Some(e) = self.event(m) {
                    self.err(Diagnostic::error("tsp/name-clash", e.span, format!("event `{m}` has the same name as a member of the string union `{en}`"))
                        .help("P puts events and enum members in one scope; rename the event or the string"));
                }
            }
        }
    }

    /// A function that takes a ctx must be a handler of some state or called by one.
    fn check_unused_ctx_fns(&self) {
        let called: HashSet<String> = self
            .helper_uses
            .borrow()
            .iter()
            .map(|(_, h)| h.clone())
            .collect();
        let mut unused: Vec<&&'a Function<'a>> = self
            .handler_fns
            .iter()
            .filter(|(n, _)| !self.used_handlers.borrow().contains(*n) && !called.contains(*n))
            .map(|(_, f)| f)
            .collect();
        unused.sort_by_key(|f| f.span.start);
        for f in unused {
            let name = f.id.as_ref().map(|i| i.name.as_str()).unwrap_or_default();
            self.err(
                Diagnostic::error(
                    "tsp/handler",
                    f.id.as_ref().map(|i| i.span).unwrap_or(f.span),
                    format!("`{name}` takes a ctx, but no state uses it as a handler and no handler calls it"),
                )
                .help("use it in a state (`on: { Ping: onPing }`), call it from a handler (`broadcast(ctx, ...)`), or delete it"),
            );
        }
    }

    /// The parameters (after ctx) and result type of ctx helper `name`; reports problems once.
    fn helper_sig(&self, name: &str) -> Option<HelperSig> {
        if let Some(s) = self.helper_sigs.borrow().get(name) {
            return s.clone();
        }
        let sig = self.resolve_helper_sig(name);
        self.helper_sigs
            .borrow_mut()
            .insert(name.to_string(), sig.clone());
        sig
    }

    fn resolve_helper_sig(&self, name: &str) -> Option<HelperSig> {
        let f = *self.handler_fns.get(name)?;
        if f.params.rest.is_some() {
            self.err(Diagnostic::error(
                "tsp/param",
                f.params.span,
                "rest parameters aren't supported",
            ));
            return None;
        }
        let mut params = Vec::new();
        for p in f.params.items.iter().skip(1) {
            let BindingPattern::BindingIdentifier(pid) = &p.pattern else {
                self.err(Diagnostic::error(
                    "tsp/param",
                    p.span,
                    "helper parameters must be plain names",
                ));
                return None;
            };
            let Some(ann) = &p.type_annotation else {
                self.err(Diagnostic::error(
                    "tsp/param",
                    p.span,
                    "helper parameters need a type annotation",
                ));
                return None;
            };
            let pname = pid.name.as_str().to_string();
            let ty = self.resolve(&ann.type_annotation, &format!("{name}_{pname}"))?;
            params.push((pname, ty));
        }
        let ret = match &f.return_type {
            Some(r) => self.resolve(&r.type_annotation, &format!("{name}_result"))?,
            None => Ty::Void,
        };
        Some(HelperSig { params, ret })
    }

    fn known_event(&self, name: &str) -> bool {
        self.event(name).is_some() || self.broken_events.contains(name)
    }

    /// Checks names that refer to events, machines and specs.
    fn check_references(&self) {
        for m in &self.machines {
            for s in &m.states {
                for (ev, span) in s.ignore.iter().chain(&s.defer) {
                    if !self.known_event(ev) {
                        self.err(Diagnostic::error(
                            "tsp/unknown-event",
                            *span,
                            format!("no event named `{ev}`"),
                        ));
                    }
                }
                for h in &s.on {
                    if !self.known_event(&h.event) {
                        self.err(Diagnostic::error(
                            "tsp/unknown-event",
                            h.span,
                            format!("no event named `{}`", h.event),
                        ));
                    }
                }
            }
            for (ev, span) in &m.observes {
                if !self.known_event(ev) {
                    self.err(Diagnostic::error(
                        "tsp/unknown-event",
                        *span,
                        format!("no event named `{ev}`"),
                    ));
                }
            }
        }
        for t in &self.tests {
            let is_machine = |n: &str| self.machine(n).is_some_and(|m| !m.is_spec);
            if !is_machine(&t.main.0) {
                self.err(Diagnostic::error(
                    "tsp/test",
                    t.main.1,
                    format!("`{}` isn't a machine", t.main.0),
                ));
            }
            for (n, s) in &t.machines {
                if !is_machine(n) {
                    self.err(Diagnostic::error(
                        "tsp/test",
                        *s,
                        format!("`{n}` isn't a machine"),
                    ));
                }
            }
            for (n, s) in &t.asserts {
                if !self.machine(n).is_some_and(|m| m.is_spec) {
                    self.err(Diagnostic::error(
                        "tsp/test",
                        *s,
                        format!("`{n}` isn't a spec"),
                    ));
                }
            }
        }
    }

    // ---- pass 2: bodies ---------------------------------------------------------------

    fn lower_bodies(&mut self) {
        let mut bodies = HashMap::new();
        let mut init_bodies = HashMap::new();
        let mut func_bodies = HashMap::new();
        for f in &self.funcs {
            let mut cx = FnCx::new(self, None);
            cx.ret = Some(f.ret.clone());
            for (n, t) in &f.params {
                let pn = cx.fresh(n);
                cx.bind(
                    n,
                    Binding {
                        code: pn.clone(),
                        ty: t.clone(),
                        mutable: false,
                    },
                );
                cx.params.push((pn, t.clone()));
            }
            if let Some(body) = &f.f.body {
                cx.stmts(&body.statements);
            }
            func_bodies.insert(f.name.clone(), cx.finish(None));
        }
        for m in &self.machines {
            for s in &m.states {
                for (slot, f) in s
                    .entry
                    .iter()
                    .map(|(_, f)| ("entry".to_string(), f))
                    .chain(s.exit.iter().map(|(_, f)| ("exit".to_string(), f)))
                {
                    if let Some(b) = self.lower_handler(m, &s.name, *f, None) {
                        bodies.insert((m.name.clone(), s.name.clone(), slot), b);
                    }
                }
                for h in &s.on {
                    let Some(ev) = self.event(&h.event) else {
                        continue;
                    };
                    if let Some(b) = self.lower_handler(m, &s.name, h.f, Some(ev)) {
                        bodies.insert(
                            (m.name.clone(), s.name.clone(), format!("on:{}", h.event)),
                            b,
                        );
                    }
                }
            }
        }
        // ctx helpers, once per machine that calls them (helpers may call more helpers).
        let mut helper_bodies = HashMap::new();
        loop {
            let pending: Vec<(String, String)> = self
                .helper_uses
                .borrow()
                .iter()
                .filter(|k| !helper_bodies.contains_key(*k))
                .cloned()
                .collect();
            if pending.is_empty() {
                break;
            }
            for (mn, hn) in pending {
                let lowered = self.lower_helper(&mn, &hn);
                helper_bodies.insert((mn, hn), lowered);
            }
        }
        // Var initializers run last: `ctx.new` calls in handlers and helpers decide each
        // machine's init fields. (Initializers have no ctx, so they call no helpers.)
        for m in &self.machines {
            if let Some(b) = self.lower_init(m) {
                init_bodies.insert(m.name.clone(), b);
            }
        }
        // Keep a site marker only where one state sends the same event from several places,
        // or inside a ctx helper.
        let keep: HashSet<String> = {
            let sites = self.sites.borrow();
            let forced = self.forced_sites.borrow();
            self.site_list
                .borrow()
                .iter()
                .enumerate()
                .filter(|(i, (k, _))| {
                    forced.contains(i) || sites.get(k).is_some_and(|v| v.len() > 1)
                })
                .map(|(i, _)| format!("print \"{SITE_MARKER}{i}\";"))
                .collect()
        };
        for b in bodies
            .values_mut()
            .chain(init_bodies.values_mut())
            .chain(helper_bodies.values_mut().map(|h| &mut h.body))
        {
            b.lines.retain(|l| {
                !l.text.starts_with(&format!("print \"{SITE_MARKER}")) || keep.contains(&l.text)
            });
        }
        self.bodies = bodies;
        self.init_bodies = init_bodies;
        self.helper_bodies = helper_bodies;
        self.func_bodies = func_bodies;
    }

    /// Ctx helper `hn` as a P function of machine `mn`.
    fn lower_helper(&self, mn: &str, hn: &str) -> HelperBody {
        let m = self.machine(mn).expect("helper caller is a machine");
        let f = self.handler_fns[hn];
        let sig = self
            .helper_sig(hn)
            .expect("called helpers have a signature");
        let mut cx = FnCx::new(self, Some(m));
        cx.in_helper = true;
        cx.ret = Some(sig.ret.clone());
        if let Some(BindingPattern::BindingIdentifier(id)) =
            f.params.items.first().map(|p| &p.pattern)
        {
            cx.ctx_name = Some(id.name.as_str().to_string());
        }
        for (n, t) in &sig.params {
            let pn = cx.fresh(n);
            cx.bind(
                n,
                Binding {
                    code: pn.clone(),
                    ty: t.clone(),
                    mutable: false,
                },
            );
            cx.params.push((pn, t.clone()));
        }
        if let Some(body) = &f.body {
            cx.stmts(&body.statements);
        }
        let params = cx.params.clone();
        HelperBody {
            params,
            ret: sig.ret,
            body: cx.finish(None),
        }
    }

    fn lower_handler(
        &self,
        m: &MachineDecl<'a>,
        state: &str,
        f: FnRef<'a>,
        ev: Option<&EventDecl>,
    ) -> Option<Body> {
        let mut cx = FnCx::new(self, Some(m));
        cx.state = Some(state.to_string());
        let params = f.params();
        let max = if ev.is_some() { 2 } else { 1 };
        if params.items.len() > max || params.rest.is_some() {
            self.err(Diagnostic::error(
                "tsp/handler",
                params.span,
                if ev.is_some() {
                    "an event handler takes `(ctx, e)`"
                } else {
                    "entry and exit take `(ctx)`"
                },
            ));
            return None;
        }
        if let Some(p) = params.items.first() {
            match &p.pattern {
                BindingPattern::BindingIdentifier(id) => {
                    cx.ctx_name = Some(id.name.as_str().to_string())
                }
                _ => {
                    self.err(
                        Diagnostic::error(
                            "tsp/handler",
                            p.span,
                            "destructuring `ctx` isn't supported",
                        )
                        .help("name it and call its operations: `(ctx) => ctx.send(...)`"),
                    );
                    return None;
                }
            }
        }
        let mut param = None;
        if let (Some(p), Some(ev)) = (params.items.get(1), ev) {
            if ev.payload == Ty::Void {
                self.err(Diagnostic::error(
                    "tsp/handler",
                    p.span,
                    format!("event `{}` has no payload", ev.name),
                ));
                return None;
            }
            match &p.pattern {
                BindingPattern::BindingIdentifier(id) => {
                    let n = id.name.as_str();
                    let pn = cx.fresh(n);
                    cx.bind(
                        n,
                        Binding {
                            code: pn.clone(),
                            ty: ev.payload.clone(),
                            mutable: false,
                        },
                    );
                    param = Some((pn, ev.payload.clone()));
                }
                BindingPattern::ObjectPattern(obj) => {
                    let Ty::Tuple(fields) = &ev.payload else {
                        self.err(Diagnostic::error(
                            "tsp/handler",
                            p.span,
                            "only object payloads can be destructured",
                        ));
                        return None;
                    };
                    let pn = cx.fresh("payload");
                    for prop in &obj.properties {
                        let (Some(k), BindingPattern::BindingIdentifier(local)) =
                            (key_name(&prop.key), &prop.value)
                        else {
                            self.err(Diagnostic::error(
                                "tsp/handler",
                                prop.span,
                                "write `{ field }` or `{ field: name }`",
                            ));
                            return None;
                        };
                        let Some((_, t)) = fields.iter().find(|(f, _)| *f == k) else {
                            self.err(Diagnostic::error(
                                "tsp/handler",
                                prop.span,
                                format!("the payload has no field `{k}`"),
                            ));
                            return None;
                        };
                        cx.bind(
                            local.name.as_str(),
                            Binding {
                                code: format!("{pn}.{k}"),
                                ty: t.clone(),
                                mutable: false,
                            },
                        );
                    }
                    if obj.rest.is_some() {
                        self.err(Diagnostic::error(
                            "tsp/handler",
                            p.span,
                            "rest patterns aren't supported",
                        ));
                        return None;
                    }
                    param = Some((pn, ev.payload.clone()));
                }
                _ => {
                    self.err(Diagnostic::error(
                        "tsp/handler",
                        p.span,
                        "write `(ctx, e)` or `(ctx, { field })`",
                    ));
                    return None;
                }
            }
        }
        match f {
            FnRef::Arrow(a) => match &a.body {
                ArrowFunctionBody::FunctionBody(b) => cx.stmts(&b.statements),
                body => {
                    let e = body.as_expression().expect("expression body");
                    cx.cur = Some(e.span().into());
                    cx.expr_stmt(e);
                }
            },
            FnRef::Func(func) => {
                if let Some(b) = &func.body {
                    cx.stmts(&b.statements);
                }
            }
        }
        if cx.failed {
            return None;
        }
        Some(cx.finish(param))
    }

    /// The hidden start state's entry: var initializers, `ctx.new` init fields, goto initial.
    fn lower_init(&self, m: &MachineDecl<'a>) -> Option<Body> {
        // A bare `ctx.new(M)` records no fields; only a non-empty set needs a constructor payload.
        let fields = self
            .init_fields
            .borrow()
            .get(&m.name)
            .map(|(f, _)| f.clone())
            .filter(|f| !f.is_empty());
        let mut cx = FnCx::new(self, Some(m));
        let mut any = false;
        for v in &m.vars {
            if is_default_init(v.init) {
                continue;
            }
            cx.cur = Some(v.span);
            if let Some(pe) = cx.expr(v.init, Some(&v.ty)) {
                cx.push(format!("{} = {};", v.pname, pe.code));
                any = true;
            }
        }
        let mut param = None;
        if let Some(fields) = fields {
            // Fields use the vars' P names: a var named like a P keyword is renamed.
            let ty = Ty::Tuple(
                fields
                    .iter()
                    .filter_map(|f| m.vars.iter().find(|v| v.name == *f))
                    .map(|v| (v.pname.clone(), v.ty.clone()))
                    .collect(),
            );
            cx.cur = Some(m.span);
            for f in &fields {
                let v = m
                    .vars
                    .iter()
                    .find(|v| v.name == *f)
                    .expect("checked at ctx.new");
                cx.push(format!("{0} = init.{0};", v.pname));
            }
            param = Some(("init".to_string(), ty));
            any = true;
        }
        if !any || cx.failed {
            return None;
        }
        cx.cur = Some(m.initial_span);
        cx.push(format!("goto {};", m.initial));
        Some(cx.finish(param))
    }

    // ---- pass 3: emit -----------------------------------------------------------------

    fn emit(&self, index: LineIndex) -> Lowered {
        let mut w = Writer::default();
        w.line(
            0,
            format!("// Generated by tsp from {}. Do not edit.", self.file),
            None,
        );
        for (name, members) in self.enums.borrow().iter() {
            w.line(0, format!("enum {name} {{ {} }}", members.join(", ")), None);
        }
        if !self.enums.borrow().is_empty() {
            w.blank();
        }
        for e in &self.events {
            let text = match &e.payload {
                Ty::Void => format!("event {};", e.name),
                t => format!("event {}: {};", e.name, t.p()),
            };
            w.line(0, text, Some(e.span));
        }
        w.blank();
        for en in self.printed_enums.borrow().iter() {
            // P's format prints enum values as integers; TS prints the string.
            w.line(
                0,
                format!("fun {}(v: {en}): string {{", enum_name_fn(en)),
                None,
            );
            let members = self.enum_members(en);
            for m in &members[..members.len().saturating_sub(1)] {
                w.line(
                    1,
                    format!("if (v == {m}) {{ return {}; }}", p_string(m)),
                    None,
                );
            }
            if let Some(last) = members.last() {
                w.line(1, format!("return {};", p_string(last)), None);
            }
            w.line(0, "}".into(), None);
            w.blank();
        }
        for f in &self.funcs {
            let Some(b) = self.func_bodies.get(&f.name) else {
                continue;
            };
            let params: Vec<String> = f
                .params
                .iter()
                .map(|(n, t)| format!("{n}: {}", t.p()))
                .collect();
            let ret = if f.ret == Ty::Void {
                String::new()
            } else {
                format!(": {}", f.ret.p())
            };
            w.line(
                0,
                format!("fun {}({}){ret} {{", f.name, params.join(", ")),
                Some(f.span),
            );
            w.body(1, b);
            w.line(0, "}".into(), None);
            w.blank();
        }
        let mut states = HashMap::new();
        let mut machines = BTreeMap::new();
        for m in &self.machines {
            machines.insert(m.name.clone(), m.span);
            let header = if m.is_spec {
                let obs: Vec<&str> = m.observes.iter().map(|(e, _)| e.as_str()).collect();
                format!("spec {} observes {} {{", m.name, obs.join(", "))
            } else {
                format!("machine {} {{", m.name)
            };
            w.line(0, header, Some(m.span));
            for v in &m.vars {
                w.line(1, format!("var {}: {};", v.pname, v.ty.p()), Some(v.span));
            }
            let mut helpers: Vec<(&String, &HelperBody)> = self
                .helper_bodies
                .iter()
                .filter(|((mn, _), _)| *mn == m.name)
                .map(|((_, hn), v)| (hn, v))
                .collect();
            helpers.sort_by_key(|(hn, _)| self.handler_fns[hn.as_str()].span.start);
            for (
                hn,
                HelperBody {
                    params,
                    ret,
                    body: b,
                },
            ) in helpers
            {
                let params: Vec<String> = params
                    .iter()
                    .map(|(n, t)| format!("{n}: {}", t.p()))
                    .collect();
                let ret = if *ret == Ty::Void {
                    String::new()
                } else {
                    format!(": {}", ret.p())
                };
                let span = self.handler_fns[hn.as_str()].span.into();
                w.line(
                    1,
                    format!("fun {hn}({}){ret} {{", params.join(", ")),
                    Some(span),
                );
                w.body(2, b);
                w.line(1, "}".into(), None);
            }
            let init = self.init_bodies.get(&m.name);
            if let Some(b) = init {
                w.line(
                    1,
                    format!("start state {INIT_STATE} {{"),
                    Some(m.initial_span),
                );
                w.handler(2, "entry", b, Some(m.span));
                w.line(1, "}".into(), None);
            }
            for s in &m.states {
                states.insert((m.name.clone(), s.name.clone()), s.span);
                let mut prefix = String::new();
                if init.is_none() && s.name == m.initial {
                    prefix.push_str("start ");
                }
                if s.hot {
                    prefix.push_str("hot ");
                }
                if s.cold {
                    prefix.push_str("cold ");
                }
                w.line(1, format!("{prefix}state {} {{", s.name), Some(s.span));
                if let (Some((span, _)), Some(b)) = (
                    &s.entry,
                    self.bodies
                        .get(&(m.name.clone(), s.name.clone(), "entry".into())),
                ) {
                    w.handler(2, "entry", b, Some(*span));
                }
                if let (Some((span, _)), Some(b)) = (
                    &s.exit,
                    self.bodies
                        .get(&(m.name.clone(), s.name.clone(), "exit".into())),
                ) {
                    w.handler(2, "exit", b, Some(*span));
                }
                for h in &s.on {
                    if let Some(b) = self.bodies.get(&(
                        m.name.clone(),
                        s.name.clone(),
                        format!("on:{}", h.event),
                    )) {
                        w.handler(2, &format!("on {} do", h.event), b, Some(h.span));
                    }
                }
                for (ev, span) in &s.ignore {
                    w.line(2, format!("ignore {ev};"), Some(*span));
                }
                for (ev, span) in &s.defer {
                    w.line(2, format!("defer {ev};"), Some(*span));
                }
                w.line(1, "}".into(), None);
            }
            w.line(0, "}".into(), None);
            w.blank();
        }
        let mut tests = Vec::new();
        for t in &self.tests {
            let mut ms: Vec<&str> = t.machines.iter().map(|(n, _)| n.as_str()).collect();
            if !ms.contains(&t.main.0.as_str()) {
                ms.insert(0, &t.main.0);
            }
            let asserts = if t.asserts.is_empty() {
                String::new()
            } else {
                let a: Vec<&str> = t.asserts.iter().map(|(n, _)| n.as_str()).collect();
                format!("assert {} in ", a.join(", "))
            };
            w.line(
                0,
                format!(
                    "test {} [main = {}]: {asserts}{{ {} }};",
                    t.name,
                    t.main.0,
                    ms.join(", ")
                ),
                Some(t.span),
            );
            tests.push((t.name.clone(), t.span));
        }
        Lowered {
            file: self.file.clone(),
            index,
            p_source: w.out,
            line_spans: w.spans,
            machines,
            states,
            events: self
                .events
                .iter()
                .map(|e| (e.name.clone(), e.span))
                .collect(),
            payloads: self
                .events
                .iter()
                .map(|e| (e.name.clone(), e.payload.clone()))
                .collect(),
            sites: self.sites.borrow().clone(),
            site_ids: {
                let sites = self.sites.borrow();
                self.site_list
                    .borrow()
                    .iter()
                    .enumerate()
                    .filter(|(i, (k, _))| {
                        self.forced_sites.borrow().contains(i)
                            || sites.get(k).is_some_and(|v| v.len() > 1)
                    })
                    .map(|(i, (_, sp))| (i as u32, *sp))
                    .collect()
            },
            handlers: self
                .machines
                .iter()
                .flat_map(|m| {
                    m.states.iter().flat_map(move |s| {
                        s.on.iter().map(move |h| {
                            ((m.name.clone(), s.name.clone(), h.event.clone()), h.span)
                        })
                    })
                })
                .collect(),
            tests,
            enums: self.enums.borrow().clone(),
        }
    }
}

/// The generated function that turns a value of enum `en` into its name.
fn enum_name_fn(en: &str) -> String {
    format!("TspName_{en}")
}

fn is_p_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_')
        && c.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Whether a var initializer equals P's default value, so it needs no assignment.
fn is_default_init(e: &Expression) -> bool {
    match strip_parens(e) {
        Expression::TSAsExpression(a) => {
            is_default_init(&a.expression)
                && !matches!(strip_parens(&a.expression), Expression::StringLiteral(_))
        }
        Expression::TSSatisfiesExpression(a) => is_default_init(&a.expression),
        Expression::NullLiteral(_) => true,
        Expression::NumericLiteral(n) => n.value == 0.0,
        Expression::BooleanLiteral(b) => !b.value,
        Expression::StringLiteral(s) => s.value.is_empty(),
        Expression::NewExpression(n) => n.arguments.is_empty(),
        Expression::ArrayExpression(a) => a.elements.is_empty(),
        _ => false,
    }
}

#[derive(Default)]
struct Writer {
    out: String,
    spans: Vec<Option<TsSpan>>,
}

impl Writer {
    fn line(&mut self, indent: usize, text: String, span: Option<TsSpan>) {
        self.out.push_str(&"  ".repeat(indent));
        self.out.push_str(&text);
        self.out.push('\n');
        self.spans.push(span);
    }

    fn blank(&mut self) {
        self.out.push('\n');
        self.spans.push(None);
    }

    fn body(&mut self, indent: usize, b: &Body) {
        for (n, t) in &b.locals {
            self.line(indent, format!("var {n}: {};", t.p()), None);
        }
        for l in &b.lines {
            self.line(indent + l.indent, l.text.clone(), l.span);
        }
    }

    fn handler(&mut self, indent: usize, head: &str, b: &Body, span: Option<TsSpan>) {
        let param = match &b.param {
            Some((n, t)) => format!(" ({n}: {})", t.p()),
            None => String::new(),
        };
        self.line(indent, format!("{head}{param} {{"), span);
        // Local declarations map to the handler, so an error in one points at it.
        for (n, t) in &b.locals {
            self.line(indent + 1, format!("var {n}: {};", t.p()), span);
        }
        for l in &b.lines {
            self.line(indent + 1 + l.indent, l.text.clone(), l.span);
        }
        self.line(indent, "}".into(), None);
    }
}

// ---------------------------------------------------------------------------------------
// Function bodies

#[derive(Clone)]
struct Binding {
    code: String,
    ty: Ty,
    mutable: bool,
}

struct PE {
    code: String,
    ty: Ty,
}

impl PE {
    fn new(code: impl Into<String>, ty: Ty) -> PE {
        PE {
            code: code.into(),
            ty,
        }
    }
}

struct FnCx<'m, 'a> {
    m: &'m Module<'a>,
    machine: Option<&'m MachineDecl<'a>>,
    ctx_name: Option<String>,
    scopes: Vec<HashMap<String, Binding>>,
    /// Locals whose declaration failed: later uses report nothing more.
    poisoned: HashSet<String>,
    params: Vec<(String, Ty)>,
    locals: Vec<(String, Ty)>,
    taken: HashSet<String>,
    lines: Vec<Line>,
    indent: usize,
    cur: Option<TsSpan>,
    ret: Option<Ty>,
    loops: usize,
    failed: bool,
    /// The state whose handler is being lowered (None in helpers and the init state).
    state: Option<String>,
    /// Lowering a ctx helper: a P function, which can't change state.
    in_helper: bool,
}

impl<'m, 'a> FnCx<'m, 'a> {
    fn new(m: &'m Module<'a>, machine: Option<&'m MachineDecl<'a>>) -> FnCx<'m, 'a> {
        let mut taken: HashSet<String> = m.globals.clone();
        for mm in &m.machines {
            taken.insert(mm.name.clone());
            for s in &mm.states {
                taken.insert(s.name.clone());
            }
        }
        if let Some(md) = machine {
            for v in &md.vars {
                taken.insert(v.pname.clone());
            }
        }
        taken.insert("init".into());
        FnCx {
            m,
            machine,
            ctx_name: None,
            scopes: vec![HashMap::new()],
            params: Vec::new(),
            locals: Vec::new(),
            taken,
            lines: Vec::new(),
            indent: 0,
            cur: None,
            ret: None,
            loops: 0,
            state: None,
            in_helper: false,
            failed: false,
            poisoned: HashSet::new(),
        }
    }

    fn err(&mut self, d: Diagnostic) {
        self.failed = true;
        self.m.err(d);
    }

    /// Records where a send/raise/announce happens, for trace locations, and emits a site
    /// marker before it. Markers stay only where a state has several sites for one event.
    fn site(&mut self, op: &str, event: &str, span: TsSpan) {
        // In a ctx helper the sender's state is the caller's, so the marker always stays.
        let st = match &self.state {
            Some(st) => Some(st.clone()),
            None if self.in_helper => Some(String::new()),
            None => None,
        };
        if let (Some(m), Some(st)) = (self.machine, st) {
            let key = (m.name.clone(), st, op.to_string(), event.to_string());
            self.m
                .sites
                .borrow_mut()
                .entry(key.clone())
                .or_default()
                .push(span);
            let id = {
                let mut list = self.m.site_list.borrow_mut();
                list.push((key, span));
                list.len() - 1
            };
            if self.in_helper {
                self.m.forced_sites.borrow_mut().insert(id);
            }
            self.push(format!("print \"{SITE_MARKER}{id}\";"));
        }
    }

    fn is_spec(&self) -> bool {
        self.machine.is_some_and(|m| m.is_spec)
    }

    fn fresh(&mut self, base: &str) -> String {
        let base = if is_p_ident(base) {
            base.to_string()
        } else {
            "l".to_string()
        };
        let mut name = base.clone();
        let mut i = 1;
        while self.taken.contains(&name) {
            name = format!("{base}_{i}");
            i += 1;
        }
        self.taken.insert(name.clone());
        name
    }

    fn local(&mut self, base: &str, ty: Ty) -> String {
        let n = self.fresh(base);
        self.locals.push((n.clone(), ty));
        n
    }

    fn bind(&mut self, name: &str, b: Binding) {
        self.scopes
            .last_mut()
            .expect("scope")
            .insert(name.to_string(), b);
    }

    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn push(&mut self, text: String) {
        self.lines.push(Line {
            indent: self.indent,
            text,
            span: self.cur,
        });
    }

    fn finish(self, param: Option<(String, Ty)>) -> Body {
        Body {
            param,
            locals: self.locals,
            lines: self.lines,
        }
    }

    fn is_ctx(&self, e: &Expression) -> bool {
        matches!((ident_name(e), &self.ctx_name), (Some(n), Some(c)) if n == c)
    }

    /// Whether evaluating `e` may read (or, through a ctx helper, write) machine var
    /// `name`. Syntactic and conservative: `ctx.vars.<other>`, `ctx.self` and the
    /// nondeterministic choices are the only uses of the ctx that don't count.
    fn may_touch_var(&self, e: &Expression, name: &str) -> bool {
        let Some(ctx) = self.ctx_name.as_deref() else {
            return false; // no ctx in scope: no way to reach the vars
        };
        let sp = e.span();
        let Some(text) = self.m.src.get(sp.start as usize..sp.end as usize) else {
            return true;
        };
        let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let mut rest = text;
        let mut offset = 0;
        while let Some(i) = rest.find(ctx) {
            let at = offset + i;
            let before = text[..at].chars().next_back();
            let after = &text[at + ctx.len()..];
            offset = at + ctx.len();
            rest = &text[offset..];
            if before.is_some_and(|c| is_id(c) || c == '.')
                || after.chars().next().is_some_and(is_id)
            {
                continue; // part of another identifier or a property name
            }
            let member = |t: &str| -> Option<String> {
                let t = t.trim_start().strip_prefix('.')?.trim_start();
                let n = t.find(|c: char| !is_id(c)).unwrap_or(t.len());
                (n > 0).then(|| t[..n].to_string())
            };
            match member(after).as_deref() {
                Some("self" | "choose" | "chooseBool") => {}
                Some("vars") => {
                    let t = after.trim_start().strip_prefix('.').unwrap().trim_start();
                    match member(&t["vars".len()..]) {
                        Some(f) if f != name => {}
                        _ => return true,
                    }
                }
                _ => return true,
            }
        }
        false
    }

    /// `ctx.a.b` → ["a", "b"]
    fn ctx_path(&self, e: &Expression) -> Option<Vec<String>> {
        match strip_parens(e) {
            Expression::StaticMemberExpression(s) => self.ctx_path_member(s),
            _ => None,
        }
    }

    fn ctx_path_member(&self, s: &StaticMemberExpression) -> Option<Vec<String>> {
        let mut p = if self.is_ctx(&s.object) {
            Vec::new()
        } else {
            self.ctx_path(&s.object)?
        };
        p.push(s.property.name.as_str().to_string());
        Some(p)
    }

    fn var(&self, name: &str) -> Option<&'m VarDecl<'a>> {
        self.machine
            .and_then(|m| m.vars.iter().find(|v| v.name == name))
    }

    // ---- statements -------------------------------------------------------------------

    fn stmts(&mut self, stmts: &'a [Statement<'a>]) {
        for (i, s) in stmts.iter().enumerate() {
            self.stmt(s);
            // P's goto, raise and return end the handler; code after them would silently not run.
            if let (Some(what), Some(next)) = (self.ends_handler(s), stmts.get(i + 1)) {
                self.err(
                    Diagnostic::error(
                        "tsp/unreachable",
                        next.span(),
                        format!("unreachable: {what} ends the handler, so this never runs"),
                    )
                    .help(format!(
                        "move this before {what}, or into another state's entry"
                    )),
                );
                return;
            }
        }
    }

    /// Whether `s` always leaves the handler, and what it is.
    fn ends_handler(&self, s: &Statement) -> Option<&'static str> {
        match s {
            Statement::ReturnStatement(_) => Some("`return`"),
            Statement::ExpressionStatement(e) => self.ends_handler_expr(&e.expression),
            Statement::BlockStatement(b) => b.body.last().and_then(|l| self.ends_handler(l)),
            Statement::IfStatement(i) => {
                let a = self.ends_handler(&i.consequent)?;
                i.alternate
                    .as_ref()
                    .and_then(|alt| self.ends_handler(alt))
                    .map(|_| a)
            }
            _ => None,
        }
    }

    fn ends_handler_expr(&self, e: &Expression) -> Option<&'static str> {
        match strip_parens(e) {
            Expression::CallExpression(c) => match self.ctx_path(&c.callee)?.as_slice() {
                [op] if op == "goto" => Some("ctx.goto"),
                [op] if op == "raise" => Some("ctx.raise"),
                [op] if op == "halt" => Some("ctx.halt"),
                _ => None,
            },
            Expression::ConditionalExpression(c) => {
                let a = self.ends_handler_expr(&c.consequent)?;
                self.ends_handler_expr(&c.alternate).map(|_| a)
            }
            _ => None,
        }
    }

    fn block(&mut self, s: &'a Statement<'a>) {
        self.indent += 1;
        self.scopes.push(HashMap::new());
        match s {
            Statement::BlockStatement(b) => self.stmts(&b.body),
            other => self.stmt(other),
        }
        self.scopes.pop();
        self.indent -= 1;
    }

    fn stmt(&mut self, s: &'a Statement<'a>) {
        let span: TsSpan = s.span().into();
        self.cur = Some(span);
        match s {
            Statement::BlockStatement(b) => {
                self.scopes.push(HashMap::new());
                self.stmts(&b.body);
                self.scopes.pop();
            }
            Statement::EmptyStatement(_) => {}
            Statement::ExpressionStatement(e) => self.expr_stmt(&e.expression),
            Statement::VariableDeclaration(v) => self.var_decl(v),
            Statement::IfStatement(i) => {
                let Some(c) = self.cond(&i.test) else { return };
                self.cur = Some(span);
                self.push(format!("if ({c}) {{"));
                self.block(&i.consequent);
                if let Some(alt) = &i.alternate {
                    self.cur = Some(alt.span().into());
                    self.push("} else {".into());
                    self.block(alt);
                }
                self.push("}".into());
            }
            Statement::WhileStatement(w) => {
                let mark = self.lines.len();
                let Some(c) = self.cond(&w.test) else { return };
                self.cur = Some(span);
                self.loops += 1;
                if self.lines.len() > mark {
                    // The condition needs statements: re-evaluate them every iteration.
                    let pre: Vec<Line> = self.lines.drain(mark..).collect();
                    self.push("while (true) {".into());
                    for mut l in pre {
                        l.indent += 1;
                        self.lines.push(l);
                    }
                    self.indent += 1;
                    self.push(format!("if (!({c})) {{ break; }}"));
                    self.indent -= 1;
                } else {
                    self.push(format!("while ({c}) {{"));
                }
                self.block(&w.body);
                self.push("}".into());
                self.loops -= 1;
            }
            Statement::ForOfStatement(f) => self.for_of(f),
            Statement::ReturnStatement(r) => match (&r.argument, self.ret.clone()) {
                (None, _) => self.push("return;".into()),
                (Some(a), Some(rt)) if rt != Ty::Void => {
                    if let Some(pe) = self.expr(a, Some(&rt)) {
                        self.check_fits(&pe, &rt, a.span().into());
                        self.push(format!("return {};", pe.code));
                    }
                }
                (Some(a), _) => self.err(
                    Diagnostic::error("tsp/return", a.span(), "handlers don't return values")
                        .help("use `return;` to stop the handler early"),
                ),
            },
            Statement::BreakStatement(b) => {
                if b.label.is_some() || self.loops == 0 {
                    self.err(Diagnostic::error(
                        "tsp/break",
                        span,
                        "`break` is only allowed in a loop or switch",
                    ));
                } else {
                    self.push("break;".into());
                }
            }
            Statement::ContinueStatement(c) => {
                if c.label.is_some() || self.loops == 0 {
                    self.err(Diagnostic::error(
                        "tsp/continue",
                        span,
                        "`continue` is only allowed in a loop",
                    ));
                } else {
                    self.push("continue;".into());
                }
            }
            Statement::SwitchStatement(sw) => self.switch(sw),
            Statement::ThrowStatement(_) | Statement::TryStatement(_) => {
                self.err(subset::exceptions(span))
            }
            Statement::ForStatement(_) => self.err(
                Diagnostic::error("tsp/for", span, "C-style `for` loops aren't supported")
                    .help("use `for (const x of collection)` or a `while` loop"),
            ),
            Statement::ForInStatement(_) => self.err(
                Diagnostic::error("tsp/for", span, "`for…in` isn't supported")
                    .help("use `for (const k of m.keys())` over a ReadonlyMap"),
            ),
            Statement::DoWhileStatement(_) => self.err(
                Diagnostic::error("tsp/do-while", span, "`do…while` isn't supported yet")
                    .help("use a `while` loop"),
            ),
            Statement::FunctionDeclaration(_) => self.err(subset::closure(span)),
            Statement::ClassDeclaration(_) => self.err(subset::class(span)),
            _ => self.err(Diagnostic::error(
                "tsp/statement",
                span,
                "this statement isn't part of the model subset",
            )),
        }
    }

    fn cond(&mut self, e: &'a Expression<'a>) -> Option<String> {
        let pe = self.expr(e, Some(&Ty::Bool))?;
        if pe.ty != Ty::Bool {
            self.err(
                Diagnostic::error(
                    "tsp/condition",
                    e.span(),
                    format!("a condition must be a boolean, not {}", pe.ty.ts()),
                )
                .help("compare explicitly, e.g. `x !== null` or `n > 0`"),
            );
            return None;
        }
        Some(pe.code)
    }

    fn var_decl(&mut self, v: &'a VariableDeclaration<'a>) {
        let mutable = match v.kind {
            VariableDeclarationKind::Const => false,
            VariableDeclarationKind::Let => true,
            _ => {
                self.err(Diagnostic::error(
                    "tsp/var",
                    v.span,
                    "use `const` or `let`, not `var`",
                ));
                return;
            }
        };
        for d in &v.declarations {
            self.cur = Some(d.span.into());
            let BindingPattern::BindingIdentifier(id) = &d.id else {
                self.err(
                    Diagnostic::error(
                        "tsp/destructure",
                        d.span,
                        "destructuring declarations aren't supported yet",
                    )
                    .help("read fields one at a time: `const a = obj.a;`"),
                );
                continue;
            };
            let name = id.name.as_str();
            let want = match &d.type_annotation {
                Some(a) => match self.m.resolve(&a.type_annotation, name) {
                    Some(t) => Some(t),
                    None => {
                        self.failed = true;
                        self.poisoned.insert(name.to_string());
                        continue;
                    }
                },
                None => None,
            };
            let Some(init) = &d.init else {
                self.err(
                    Diagnostic::error("tsp/var", d.span, "a local needs an initial value")
                        .help("pick it with a conditional (`const x = c ? a : b`), or start from a default and reassign"),
                );
                self.poisoned.insert(name.to_string());
                continue;
            };
            let Some(pe) = self.expr(init, want.as_ref()) else {
                self.poisoned.insert(name.to_string());
                continue;
            };
            let ty = match want {
                Some(w) => {
                    self.check_fits(&pe, &w, init.span().into());
                    w
                }
                None => pe.ty.clone(),
            };
            if ty == Ty::Null || ty == Ty::Void {
                self.err(
                    Diagnostic::error("tsp/var", d.span, "can't tell this local's type")
                        .help("annotate it, e.g. `let m: MachineId | null = null`"),
                );
                self.poisoned.insert(name.to_string());
                continue;
            }
            let pn = self.local(name, ty.clone());
            self.push(format!("{pn} = {};", pe.code));
            self.bind(
                name,
                Binding {
                    code: pn,
                    ty,
                    mutable,
                },
            );
        }
    }

    fn for_of(&mut self, f: &'a ForOfStatement<'a>) {
        let span: TsSpan = f.span.into();
        if f.r#await {
            self.err(subset::await_expr(span));
            return;
        }
        let ForStatementLeft::VariableDeclaration(decl) = &f.left else {
            self.err(Diagnostic::error(
                "tsp/for",
                f.left.span(),
                "write `for (const x of collection)`",
            ));
            return;
        };
        let Some(BindingPattern::BindingIdentifier(id)) = decl.declarations.first().map(|d| &d.id)
        else {
            self.err(
                Diagnostic::error(
                    "tsp/for",
                    decl.span,
                    "destructuring in `for…of` isn't supported yet",
                )
                .help("iterate `m.keys()` and read `m.get(k)!` inside the loop"),
            );
            return;
        };
        let Some(coll) = self.expr(&f.right, None) else {
            return;
        };
        let elem = match &coll.ty {
            Ty::Seq(t) | Ty::Set(t) => (**t).clone(),
            Ty::Map(..) => {
                self.err(
                    Diagnostic::error(
                        "tsp/for",
                        f.right.span(),
                        "iterating a map directly isn't supported",
                    )
                    .help("iterate `m.keys()` or `m.values()`"),
                );
                return;
            }
            t => {
                self.err(Diagnostic::error(
                    "tsp/for",
                    f.right.span(),
                    format!("can't iterate a {}", t.ts()),
                ));
                return;
            }
        };
        let pn = self.local(id.name.as_str(), elem.clone());
        self.cur = Some(span);
        // P can't iterate an expression that isn't a variable reliably; copy it first.
        let src = if is_p_ident(&coll.code) {
            coll.code
        } else {
            let t = self.local("coll", coll.ty.clone());
            self.push(format!("{t} = {};", coll.code));
            t
        };
        self.push(format!("foreach ({pn} in {src}) {{"));
        self.loops += 1;
        self.scopes.push(HashMap::new());
        self.bind(
            id.name.as_str(),
            Binding {
                code: pn,
                ty: elem,
                mutable: false,
            },
        );
        self.block(&f.body);
        self.scopes.pop();
        self.loops -= 1;
        self.push("}".into());
    }

    fn switch(&mut self, sw: &'a SwitchStatement<'a>) {
        let span: TsSpan = sw.span.into();
        let Some(disc) = self.expr(&sw.discriminant, None) else {
            return;
        };
        let d = if is_p_ident(&disc.code) {
            disc.code.clone()
        } else {
            let t = self.local("sw", disc.ty.clone());
            self.push(format!("{t} = {};", disc.code));
            t
        };
        // Group fall-through labels: `case "A": case "B": body`.
        let mut groups: Vec<(Vec<&'a Expression<'a>>, bool, &'a [Statement<'a>], TsSpan)> =
            Vec::new();
        let mut pending: Vec<&'a Expression<'a>> = Vec::new();
        let mut pending_default = false;
        for (i, c) in sw.cases.iter().enumerate() {
            match &c.test {
                Some(t) => pending.push(t),
                None => pending_default = true,
            }
            if c.consequent.is_empty() && i + 1 < sw.cases.len() {
                continue;
            }
            let mut body: &'a [Statement<'a>] = &c.consequent;
            let ends =
                |s: &Statement| matches!(s, Statement::BreakStatement(b) if b.label.is_none());
            if let Some(last) = body.last() {
                if ends(last) {
                    body = &body[..body.len() - 1];
                } else if self.ends_handler(last).is_none() && i + 1 < sw.cases.len() {
                    self.err(
                        Diagnostic::error(
                            "tsp/switch",
                            c.span,
                            "fall-through between switch cases isn't supported",
                        )
                        .help("end each case with `break` or `return`"),
                    );
                    return;
                }
            }
            if body
                .iter()
                .any(|s| matches!(s, Statement::BreakStatement(_)))
            {
                self.err(Diagnostic::error(
                    "tsp/switch",
                    c.span,
                    "`break` in the middle of a case isn't supported",
                ));
                return;
            }
            groups.push((
                std::mem::take(&mut pending),
                pending_default,
                body,
                c.span.into(),
            ));
            pending_default = false;
        }
        let mut first = true;
        let mut default_body = None;
        for (tests, is_default, body, cspan) in groups {
            if is_default {
                default_body = Some((body, cspan));
                if tests.is_empty() {
                    continue;
                }
            }
            let mut conds = Vec::new();
            for t in tests {
                let Some(pe) = self.expr(t, Some(&disc.ty)) else {
                    return;
                };
                conds.push(format!("{d} == {}", pe.code));
            }
            self.cur = Some(cspan);
            self.push(format!(
                "{}if ({}) {{",
                if first { "" } else { "} else " },
                conds.join(" || ")
            ));
            first = false;
            self.indent += 1;
            self.scopes.push(HashMap::new());
            self.stmts(body);
            self.scopes.pop();
            self.indent -= 1;
            self.cur = Some(span);
        }
        if let Some((body, cspan)) = default_body {
            self.cur = Some(cspan);
            if !first {
                self.push("} else {".into());
                self.indent += 1;
            }
            self.scopes.push(HashMap::new());
            self.stmts(body);
            self.scopes.pop();
            if !first {
                self.indent -= 1;
            }
        }
        if !first {
            self.push("}".into());
        }
    }

    fn assign_target(&mut self, t: &'a AssignmentTarget<'a>) -> Option<Binding> {
        match t {
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                let name = id.name.as_str();
                match self.lookup(name).cloned() {
                    Some(b) if b.mutable => Some(b),
                    Some(_) => {
                        self.err(
                            Diagnostic::error(
                                "tsp/assign",
                                id.span,
                                format!("`{name}` is a const"),
                            )
                            .help("declare it with `let` to reassign it"),
                        );
                        None
                    }
                    None if self.poisoned.contains(name) => {
                        self.failed = true;
                        None
                    }
                    None => {
                        self.err(subset::outer_let(id.span.into()));
                        None
                    }
                }
            }
            other => {
                let span: TsSpan = other.span().into();
                if let Some(MemberExpression::StaticMemberExpression(s)) =
                    other.as_member_expression()
                {
                    if matches!(strip_parens(&s.object), Expression::ThisExpression(_)) {
                        self.err(subset::this(span));
                        return None;
                    }
                }
                let is_var = match other.as_member_expression() {
                    Some(MemberExpression::StaticMemberExpression(s)) => {
                        self.ctx_path(&s.object).is_some_and(|p| p == ["vars"])
                    }
                    _ => false,
                };
                if is_var {
                    self.err(subset::mutation(
                        span,
                        "assigning to ctx.vars",
                        "use `ctx.update({ field: value })`",
                    ));
                } else {
                    self.err(subset::mutation(span, "assigning to a property", "build a new value with a spread, `{ ...obj, field: value }`, and store it with `ctx.update` or a `let`"));
                }
                None
            }
        }
    }

    fn expr_stmt(&mut self, e: &'a Expression<'a>) {
        let span: TsSpan = e.span().into();
        match strip_parens(e) {
            Expression::CallExpression(c) => self.call_stmt(c),
            Expression::AssignmentExpression(a) => {
                let Some(b) = self.assign_target(&a.left) else {
                    return;
                };
                // `x = append(x, v)` and friends update the local in place.
                if a.operator == AssignmentOperator::Assign {
                    if let Some(stmt) = self.local_in_place(&b, &a.right) {
                        if let Some(stmt) = stmt {
                            self.cur = Some(span);
                            self.push(stmt);
                        }
                        return;
                    }
                }
                let Some(rhs) = self.expr(&a.right, Some(&b.ty)) else {
                    return;
                };
                let code = match a.operator {
                    AssignmentOperator::Assign => {
                        self.check_fits(&rhs, &b.ty, a.right.span().into());
                        rhs.code
                    }
                    AssignmentOperator::Addition => format!("{} + {}", b.code, rhs.code),
                    AssignmentOperator::Subtraction => format!("{} - {}", b.code, rhs.code),
                    AssignmentOperator::Multiplication => format!("{} * {}", b.code, rhs.code),
                    AssignmentOperator::Division => format!("{} / {}", b.code, rhs.code),
                    AssignmentOperator::Remainder => format!("{} % {}", b.code, rhs.code),
                    _ => {
                        self.err(Diagnostic::error(
                            "tsp/assign",
                            span,
                            "this assignment operator isn't supported",
                        ));
                        return;
                    }
                };
                self.push(format!("{} = {code};", b.code));
            }
            Expression::UpdateExpression(u) => {
                let target = match &u.argument {
                    SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                        let name = id.name.as_str();
                        self.lookup(name).cloned().filter(|b| b.mutable)
                    }
                    _ => None,
                };
                let Some(b) = target else {
                    self.err(subset::mutation(
                        span,
                        "`++`/`--` on this value",
                        "only a local `let` can be incremented",
                    ));
                    return;
                };
                let op = if u.operator == UpdateOperator::Increment {
                    "+"
                } else {
                    "-"
                };
                self.push(format!("{} = {} {op} 1;", b.code, b.code));
            }
            Expression::ConditionalExpression(c) => {
                let Some(t) = self.cond(&c.test) else { return };
                self.push(format!("if ({t}) {{"));
                self.indent += 1;
                self.expr_stmt(&c.consequent);
                self.indent -= 1;
                self.push("} else {".into());
                self.indent += 1;
                self.expr_stmt(&c.alternate);
                self.indent -= 1;
                self.push("}".into());
            }
            Expression::LogicalExpression(l) if l.operator != LogicalOperator::Coalesce => {
                let Some(t) = self.cond(&l.left) else { return };
                let neg = if l.operator == LogicalOperator::Or {
                    "!"
                } else {
                    ""
                };
                self.push(format!("if ({neg}({t})) {{"));
                self.indent += 1;
                self.expr_stmt(&l.right);
                self.indent -= 1;
                self.push("}".into());
            }
            Expression::AwaitExpression(_) => self.err(subset::await_expr(span)),
            _ => {
                // Lower it anyway so a forbidden construct gets its specific message.
                if self.expr(e, None).is_some() {
                    self.err(
                        Diagnostic::error("tsp/no-effect", span, "this expression has no effect")
                            .help("call a ctx operation, assign a `let`, or remove it"),
                    );
                }
            }
        }
    }

    fn event_arg(&mut self, c: &'a CallExpression<'a>, idx: usize) -> Option<&'m EventDecl> {
        let Some(a) = c.arguments.get(idx).and_then(arg_expr) else {
            self.err(Diagnostic::error(
                "tsp/event",
                c.span,
                "expected an event name",
            ));
            return None;
        };
        let Some(name) = string_lit(a) else {
            self.err(
                Diagnostic::error(
                    "tsp/event",
                    a.span(),
                    "the event must be a string literal naming an event",
                )
                .help("the checker reads event names statically"),
            );
            return None;
        };
        match self.m.event(&name) {
            Some(e) => Some(e),
            None => {
                self.err(Diagnostic::error(
                    "tsp/unknown-event",
                    a.span(),
                    format!("no event named `{name}`"),
                ));
                None
            }
        }
    }

    /// `, payload` for send/raise/announce, or "" for an event without one.
    fn payload_arg(
        &mut self,
        c: &'a CallExpression<'a>,
        idx: usize,
        ev: &EventDecl,
    ) -> Option<String> {
        let arg = c.arguments.get(idx).and_then(arg_expr);
        match (&ev.payload, arg) {
            (Ty::Void, None) => Some(String::new()),
            (Ty::Void, Some(a)) => {
                self.err(Diagnostic::error(
                    "tsp/payload",
                    a.span(),
                    format!("event `{}` has no payload", ev.name),
                ));
                None
            }
            (t, None) => {
                self.err(Diagnostic::error(
                    "tsp/payload",
                    c.span,
                    format!("event `{}` needs a payload of type {}", ev.name, t.ts()),
                ));
                None
            }
            (t, Some(a)) => {
                let pe = self.expr(a, Some(t))?;
                self.check_fits(&pe, t, a.span().into());
                Some(format!(", {}", pe.code))
            }
        }
    }

    fn call_stmt(&mut self, c: &'a CallExpression<'a>) {
        let span: TsSpan = c.span.into();
        if let Some(path) = self.ctx_path(&c.callee).filter(|p| p.len() == 1) {
            let op = path.join(".");
            let spec_forbidden = matches!(
                op.as_str(),
                "send" | "raise" | "new" | "chooseBool" | "choose" | "announce" | "halt"
            );
            if self.is_spec() && spec_forbidden {
                self.err(Diagnostic::error("tsp/spec-op", span, format!("spec monitors can't use ctx.{op}"))
                    .help("a spec only observes events: it updates its vars, changes state and asserts"));
                return;
            }
            if self.in_helper && matches!(op.as_str(), "goto" | "raise" | "halt") {
                self.err(
                    Diagnostic::error(
                        "tsp/helper",
                        span,
                        format!("ctx.{op} can't be used in a ctx helper: a P function can't change its machine's state"),
                    )
                    .help(format!("return a value and call ctx.{op} in the handler")),
                );
                return;
            }
            match op.as_str() {
                "send" => {
                    let Some(target) = c.arguments.first().and_then(arg_expr) else {
                        self.err(Diagnostic::error("tsp/send", span, "ctx.send(target, event, payload)"));
                        return;
                    };
                    let Some(t) = self.expr(target, Some(&Ty::Machine)) else { return };
                    if t.ty != Ty::Machine {
                        self.err(Diagnostic::error("tsp/send", target.span(), format!("the target must be a MachineId, not {}", t.ty.ts())));
                        return;
                    }
                    let Some(ev) = self.event_arg(c, 1) else { return };
                    let Some(p) = self.payload_arg(c, 2, ev) else { return };
                    self.cur = Some(span);
                    self.site("send", &ev.name, span);
                    self.push(format!("send {}, {}{p};", t.code, ev.name));
                }
                "raise" | "announce" => {
                    let Some(ev) = self.event_arg(c, 0) else { return };
                    let Some(p) = self.payload_arg(c, 1, ev) else { return };
                    self.cur = Some(span);
                    self.site(&op, &ev.name, span);
                    self.push(format!("{op} {}{p};", ev.name));
                }
                "halt" => {
                    if !c.arguments.is_empty() {
                        self.err(Diagnostic::error("tsp/halt", span, "ctx.halt() takes no arguments"));
                        return;
                    }
                    self.cur = Some(span);
                    self.push("raise halt;".to_string());
                }
                "goto" => {
                    let Some(a) = c.arguments.first().and_then(arg_expr) else {
                        self.err(Diagnostic::error("tsp/goto", span, "ctx.goto(state)"));
                        return;
                    };
                    self.goto(a);
                }
                "update" => self.update(c),
                "assert" => {
                    let Some(a) = c.arguments.first().and_then(arg_expr) else {
                        self.err(Diagnostic::error("tsp/assert", span, "ctx.assert(condition, message)"));
                        return;
                    };
                    let Some(cond) = self.cond(a) else { return };
                    let msg = match c.arguments.get(1).and_then(arg_expr) {
                        Some(m) => match self.expr(m, Some(&Ty::Str)) {
                            Some(pe) if pe.ty == Ty::Str => format!(", {}", pe.code),
                            Some(_) => {
                                self.err(Diagnostic::error("tsp/assert", m.span(), "the message must be a string"));
                                return;
                            }
                            None => return,
                        },
                        None => String::new(),
                    };
                    self.cur = Some(span);
                    self.push(format!("assert {cond}{msg};"));
                }
                "new" => {
                    if let Some(pe) = self.new_machine(c) {
                        self.push(format!("{};", pe.code));
                    }
                }
                "chooseBool" | "choose" | "self" | "vars" => {
                    self.err(Diagnostic::error("tsp/no-effect", span, format!("ctx.{op} has no effect as a statement"))
                        .help("use its value, e.g. `if (ctx.chooseBool()) { ... }`"));
                }
                _ => self.err(Diagnostic::error("tsp/ctx", c.callee.span(), format!("ctx has no operation `{op}`"))
                    .help("ctx offers send, raise, announce, goto, update, assert, new, chooseBool, choose, self and vars")),
            }
            return;
        }
        if let Some(name) = callee_ident(c) {
            if self.m.handler_fns.contains_key(name) {
                if let Some(pe) = self.call_helper(c, name) {
                    if pe.ty == Ty::Void {
                        self.push(format!("{};", pe.code));
                    } else {
                        // a helper may have effects, so its unused result is fine
                        let t = self.tmp(pe.ty.clone());
                        self.push(format!("{t} = {};", pe.code));
                    }
                }
                return;
            }
            if let Some(f) = self.m.func(name) {
                let f_ret = f.ret.clone();
                if let Some(pe) = self.call_func(c, name) {
                    if f_ret != Ty::Void {
                        self.err(Diagnostic::error("tsp/no-effect", span, format!("the result of `{name}(...)` is unused"))
                            .help("helpers are pure, so calling one without using its result does nothing"));
                        return;
                    }
                    self.push(format!("{};", pe.code));
                }
                return;
            }
        }
        if let Expression::StaticMemberExpression(s) = strip_parens(&c.callee) {
            let method = s.property.name.as_str();
            if ident_name(&s.object) == Some("console")
                && matches!(method, "log" | "info" | "warn" | "error")
            {
                let parts: Option<Vec<PE>> = c
                    .arguments
                    .iter()
                    .filter_map(arg_expr)
                    .map(|a| self.expr(a, None))
                    .collect();
                let Some(parts) = parts else { return };
                let fmt: Vec<String> = (0..parts.len()).map(|i| format!("{{{i}}}")).collect();
                let args: Vec<String> = parts.into_iter().map(|p| self.show(p)).collect();
                self.cur = Some(span);
                if args.is_empty() {
                    self.push("print \"\";".into());
                } else {
                    self.push(format!(
                        "print format({}, {});",
                        p_string(&fmt.join(" ")),
                        args.join(", ")
                    ));
                }
                return;
            }
            let mutating = [
                ("push", "append(arr, v)"),
                ("pop", "remove(arr, sizeof - 1)"),
                ("shift", "remove(arr, 0)"),
                ("unshift", "a spread: [v, ...arr]"),
                ("splice", "remove(arr, i)"),
                ("sort", "a sorted copy built in a helper"),
                ("reverse", "a reversed copy built in a helper"),
                ("fill", "a new array"),
                ("set", "put(m, k, v)"),
                ("delete", "remove(collection, key)"),
                ("add", "add(s, v)"),
                ("clear", "an empty collection"),
            ];
            if let Some((_, instead)) = mutating.iter().find(|(m, _)| *m == method) {
                self.err(subset::mutation(
                    span,
                    &format!("`.{method}()`"),
                    &format!("use {instead} and store the result with ctx.update"),
                ));
                return;
            }
        }
        if self.call(c, None).is_some() {
            self.err(
                Diagnostic::error(
                    "tsp/no-effect",
                    span,
                    "this call's result is unused, so it has no effect",
                )
                .help("use its value, or call a ctx operation"),
            );
        }
    }

    fn goto(&mut self, a: &'a Expression<'a>) {
        match strip_parens(a) {
            Expression::StringLiteral(s) => {
                let name = js(s.value);
                let Some(md) = self.machine else { return };
                if !md.states.iter().any(|st| st.name == name) {
                    self.err(Diagnostic::error(
                        "tsp/goto",
                        s.span,
                        format!("`{}` has no state `{name}`", md.name),
                    ));
                    return;
                }
                self.cur = Some(a.span().into());
                self.push(format!("goto {name};"));
            }
            Expression::ConditionalExpression(c) => {
                let Some(t) = self.cond(&c.test) else { return };
                self.push(format!("if ({t}) {{"));
                self.indent += 1;
                self.goto(&c.consequent);
                self.indent -= 1;
                self.push("} else {".into());
                self.indent += 1;
                self.goto(&c.alternate);
                self.indent -= 1;
                self.push("}".into());
            }
            other => self.err(
                Diagnostic::error(
                    "tsp/goto",
                    other.span(),
                    "the target state must be a string literal",
                )
                .help("for a choice, write `ctx.goto(cond ? \"A\" : \"B\")` or use `if`"),
            ),
        }
    }

    fn update(&mut self, c: &'a CallExpression<'a>) {
        let span: TsSpan = c.span.into();
        let Some(Expression::ObjectExpression(obj)) =
            c.arguments.first().and_then(arg_expr).map(strip_parens)
        else {
            self.err(Diagnostic::error(
                "tsp/update",
                span,
                "ctx.update takes an object literal: `ctx.update({ field: value })`",
            ));
            return;
        };
        let mut assigns: Vec<(&'m VarDecl<'a>, &'a Expression<'a>)> = Vec::new();
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/update",
                    p.span(),
                    "spread isn't allowed in ctx.update; list the fields",
                ));
                return;
            };
            let Some(k) = key_name(&p.key) else {
                self.err(subset::dynamic_key(p.span.into()));
                return;
            };
            let Some(v) = self.var(&k) else {
                let mname = self.machine.map(|m| m.name.clone()).unwrap_or_default();
                self.err(Diagnostic::error(
                    "tsp/update",
                    p.key.span(),
                    format!("`{mname}` has no var `{k}`"),
                ));
                return;
            };
            assigns.push((v, &p.value));
        }
        if assigns.len() == 1 {
            let (v, e) = assigns[0];
            // `ctx.update({ m: put(ctx.vars.m, k, v) })` updates in place.
            if self.in_place(v, e) {
                return;
            }
            let Some(pe) = self.expr(e, Some(&v.ty)) else {
                return;
            };
            self.check_fits(&pe, &v.ty, e.span().into());
            self.cur = Some(span);
            self.push(format!("{} = {};", v.pname, pe.code));
            return;
        }
        // Several fields: every value sees the vars as they were before the update
        // (`{a: b, b: a}` swaps). A field no other value reads is assigned in its turn (in
        // place when it can be); the others are staged in temps and assigned at the end.
        let read_by_other: Vec<bool> = (0..assigns.len())
            .map(|i| {
                assigns
                    .iter()
                    .enumerate()
                    .any(|(j, (_, e))| j != i && self.may_touch_var(e, &assigns[i].0.name))
            })
            .collect();
        let mut staged = Vec::new();
        for (i, (v, e)) in assigns.into_iter().enumerate() {
            if !read_by_other[i] {
                if self.in_place(v, e) {
                    continue;
                }
                let Some(pe) = self.expr(e, Some(&v.ty)) else {
                    return;
                };
                self.check_fits(&pe, &v.ty, e.span().into());
                self.cur = Some(span);
                self.push(format!("{} = {};", v.pname, pe.code));
                continue;
            }
            let Some(pe) = self.expr(e, Some(&v.ty)) else {
                return;
            };
            self.check_fits(&pe, &v.ty, e.span().into());
            let t = self.local(&format!("new_{}", v.name), v.ty.clone());
            self.cur = Some(span);
            self.push(format!("{t} = {};", pe.code));
            staged.push((v.pname.clone(), t));
        }
        for (pn, t) in staged {
            self.push(format!("{pn} = {t};"));
        }
    }

    /// Lowers `put(ctx.vars.x, k, v)` and friends stored back into `x` as an in-place P update.
    fn in_place(&mut self, v: &'m VarDecl<'a>, e: &'a Expression<'a>) -> bool {
        let Expression::CallExpression(c) = strip_parens(e) else {
            return false;
        };
        let Some(f @ ("put" | "add" | "remove" | "append")) = callee_ident(c) else {
            return false;
        };
        if self.m.func(f).is_some() {
            return false;
        }
        let Some(first) = c.arguments.first().and_then(arg_expr) else {
            return false;
        };
        if self
            .ctx_path(first)
            .is_none_or(|p| p != ["vars".to_string(), v.name.clone()])
        {
            return false;
        }
        let span: TsSpan = c.span.into();
        let name = v.name.clone();
        let same = |this: &Self, e: &Expression| {
            this.ctx_path(e).is_some_and(|p| p == ["vars".to_string(), name.clone()])
        };
        let touches = |this: &Self, e: &Expression| this.may_touch_var(e, &name);
        let stmt = match self.nested_update(f, &v.pname, &v.ty, c, span, &same, &touches) {
            Some(stmt) => stmt,
            None => self.collection_update(f, &v.pname, &v.ty, c, span),
        };
        let Some(stmt) = stmt else {
            return true;
        };
        self.cur = Some(span);
        self.push(stmt);
        true
    }

    /// `put(m, k, put(getOr(m, k, d), k2, v))` (or `add`, `remove`, `append` inside), stored
    /// back into `m`: an update of the inner collection in place,
    /// `if (!(k in m)) { m[k] = d; } m[k][k2] = v;`. Building the inner value as an
    /// expression would copy it, since `m` still holds it. `None` when `c` isn't of that
    /// shape or the rewrite could change what it computes: `k` and `d` must be free of
    /// calls (they're evaluated twice, and `d` only when `k` is missing), and nothing but the
    /// two `m`s may touch `m` (they'd see `d` inserted early). Otherwise `Some` of the last
    /// statement, with the insertion already pushed (`Some(None)` after an error).
    #[allow(clippy::too_many_arguments)]
    fn nested_update(
        &mut self,
        f: &str,
        target: &str,
        ty: &Ty,
        c: &'a CallExpression<'a>,
        span: TsSpan,
        same: &dyn Fn(&Self, &Expression) -> bool,
        touches: &dyn Fn(&Self, &Expression) -> bool,
    ) -> Option<Option<String>> {
        if f != "put" || c.arguments.len() != 3 {
            return None;
        }
        let Ty::Map(kt, vt) = ty else {
            return None;
        };
        let key = arg_expr(&c.arguments[1])?;
        let Expression::CallExpression(ic) = strip_parens(arg_expr(&c.arguments[2])?) else {
            return None;
        };
        let g @ ("put" | "add" | "remove" | "append") = callee_ident(ic)? else {
            return None;
        };
        if self.m.func(g).is_some() || self.m.func("getOr").is_some() {
            return None;
        }
        let Expression::CallExpression(gc) = strip_parens(ic.arguments.first().and_then(arg_expr)?)
        else {
            return None;
        };
        if callee_ident(gc) != Some("getOr") || gc.arguments.len() != 3 {
            return None;
        }
        let (gm, gk, gd) = (
            arg_expr(&gc.arguments[0])?,
            arg_expr(&gc.arguments[1])?,
            arg_expr(&gc.arguments[2])?,
        );
        let text = |e: &Expression| {
            let sp = e.span();
            self.m.src.get(sp.start as usize..sp.end as usize).map(str::trim)
        };
        let pure = |e: &Expression| {
            text(e).is_some_and(|t| {
                let t = t.replace("new Map()", "").replace("new Set()", "");
                !t.contains(['(', '=']) && !t.contains("++") && !t.contains("--")
            }) && !touches(self, e)
        };
        if !same(self, gm) || text(gk).is_none() || text(gk) != text(key) || !pure(key) || !pure(gd)
        {
            return None;
        }
        if ic.arguments.iter().skip(1).filter_map(arg_expr).any(|e| touches(self, e)) {
            return None;
        }
        let kk = self.expr(key, Some(kt));
        let dd = self.expr(gd, Some(vt));
        let (Some(kk), Some(dd)) = (kk, dd) else {
            return Some(None);
        };
        let slot = format!("{target}[{}]", kk.code);
        let Some(stmt) = self.collection_update(g, &slot, vt, ic, ic.span.into()) else {
            return Some(None);
        };
        self.cur = Some(span);
        self.push(format!("if (!({} in {target})) {{", kk.code));
        self.indent += 1;
        self.push(format!("{slot} = {};", dd.code));
        self.indent -= 1;
        self.push("}".into());
        Some(Some(stmt))
    }

    /// `x = put(x, k, v)` (or `add`, `remove`, `append`) on a local `x`: `Some(stmt)` with the
    /// in-place P statement (`None` inside after an error), or `None` when it doesn't apply.
    /// Copying `x` into a temp and mutating that would copy the whole collection.
    fn local_in_place(&mut self, b: &Binding, rhs: &'a Expression<'a>) -> Option<Option<String>> {
        let Expression::CallExpression(c) = strip_parens(rhs) else {
            return None;
        };
        let f @ ("put" | "add" | "remove" | "append") = callee_ident(c)? else {
            return None;
        };
        if self.m.func(f).is_some() {
            return None;
        }
        let first = c.arguments.first().and_then(arg_expr)?;
        let name = ident_name(first)?;
        if self.lookup(name).map(|x| &x.code) != Some(&b.code) {
            return None;
        }
        let span: TsSpan = c.span.into();
        let (code, ty) = (b.code.clone(), b.ty.clone());
        let local = name.to_string();
        let same = |this: &Self, e: &Expression| {
            ident_name(e).and_then(|n| this.lookup(n)).map(|x| &x.code) == Some(&code)
        };
        // Syntactic: any mention of the local's name counts.
        let touches = |this: &Self, e: &Expression| {
            let sp = e.span();
            this.m.src.get(sp.start as usize..sp.end as usize).is_none_or(|t| {
                t.match_indices(local.as_str()).any(|(i, _)| {
                    let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
                    !t[..i].chars().next_back().is_some_and(|c| is_id(c) || c == '.')
                        && !t[i + local.len()..].chars().next().is_some_and(is_id)
                })
            })
        };
        if let Some(stmt) = self.nested_update(f, &code, &ty, c, span, &same, &touches) {
            return Some(stmt);
        }
        Some(self.collection_update(f, &code, &ty, c, span))
    }

    /// The P statement that applies `put`/`add`/`remove`/`append` to the variable `target`.
    fn collection_update(
        &mut self,
        f: &str,
        target: &str,
        ty: &Ty,
        c: &'a CallExpression<'a>,
        span: TsSpan,
    ) -> Option<String> {
        let args: Vec<&'a Expression<'a>> =
            c.arguments.iter().skip(1).filter_map(arg_expr).collect();
        let need = |n: usize, this: &mut Self| -> bool {
            if args.len() != n {
                this.err(Diagnostic::error(
                    "tsp/collection",
                    span,
                    format!("`{f}` takes {} arguments", n + 1),
                ));
                false
            } else {
                true
            }
        };
        match (f, ty) {
            ("put", Ty::Map(k, v)) => {
                if !need(2, self) {
                    return None;
                }
                let kk = self.expr(args[0], Some(k))?;
                let vv = self.expr(args[1], Some(v))?;
                Some(format!("{target}[{}] = {};", kk.code, vv.code))
            }
            ("add", Ty::Set(t)) => {
                if !need(1, self) {
                    return None;
                }
                let x = self.expr(args[0], Some(t))?;
                Some(format!("{target} += ({});", x.code))
            }
            ("append", Ty::Seq(t)) => {
                if !need(1, self) {
                    return None;
                }
                let x = self.expr(args[0], Some(t))?;
                Some(format!("{target} += (sizeof({target}), {});", x.code))
            }
            ("remove", Ty::Map(k, _)) | ("remove", Ty::Set(k)) => {
                if !need(1, self) {
                    return None;
                }
                let x = self.expr(args[0], Some(k))?;
                Some(format!("{target} -= ({});", x.code))
            }
            ("remove", Ty::Seq(_)) => {
                if !need(1, self) {
                    return None;
                }
                let x = self.expr(args[0], Some(&Ty::Int))?;
                Some(format!("{target} -= ({});", x.code))
            }
            _ => {
                self.err(Diagnostic::error(
                    "tsp/collection",
                    span,
                    format!("`{f}` doesn't apply to a {}", ty.ts()),
                ));
                None
            }
        }
    }

    fn new_machine(&mut self, c: &'a CallExpression<'a>) -> Option<PE> {
        let span: TsSpan = c.span.into();
        let Some(mname) = c.arguments.first().and_then(arg_expr).and_then(ident_name) else {
            self.err(Diagnostic::error(
                "tsp/new",
                span,
                "ctx.new takes a machine declared in this file",
            ));
            return None;
        };
        let Some(target) = self.m.machine(mname).filter(|m| !m.is_spec) else {
            self.err(Diagnostic::error(
                "tsp/new",
                span,
                format!("`{mname}` isn't a machine"),
            ));
            return None;
        };
        let init = c.arguments.get(1).and_then(arg_expr);
        let Some(init) = init else {
            if let Some((fields, first)) = self.m.init_fields.borrow().get(mname) {
                if !fields.is_empty() {
                    let first = *first;
                    let msg = format!("every ctx.new({mname}, ...) must pass the same fields; another call passes {{ {} }}", fields.join(", "));
                    self.m.err(
                        Diagnostic::error("tsp/new", span, msg).help("pass the same fields here"),
                    );
                    let _ = first;
                    self.failed = true;
                    return None;
                }
            }
            self.m
                .init_fields
                .borrow_mut()
                .entry(mname.to_string())
                .or_insert((Vec::new(), span));
            return Some(PE::new(format!("new {mname}()"), Ty::Machine));
        };
        let Expression::ObjectExpression(obj) = strip_parens(init) else {
            self.err(Diagnostic::error(
                "tsp/new",
                init.span(),
                "the init values must be an object literal: `{ field: value }`",
            ));
            return None;
        };
        let mut given: Vec<(String, &'a Expression<'a>, TsSpan)> = Vec::new();
        for p in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else {
                self.err(Diagnostic::error(
                    "tsp/new",
                    p.span(),
                    "spread isn't allowed here; list the fields",
                ));
                return None;
            };
            let Some(k) = key_name(&p.key) else {
                self.err(subset::dynamic_key(p.span.into()));
                return None;
            };
            if !target.vars.iter().any(|v| v.name == k) {
                self.err(Diagnostic::error(
                    "tsp/new",
                    p.span,
                    format!("`{mname}` has no var `{k}`"),
                ));
                return None;
            }
            given.push((k, &p.value, p.span.into()));
        }
        // Fields in the target's var order.
        let mut fields: Vec<String> = target
            .vars
            .iter()
            .filter(|v| given.iter().any(|(k, _, _)| *k == v.name))
            .map(|v| v.name.clone())
            .collect();
        fields.dedup();
        {
            let mut map = self.m.init_fields.borrow_mut();
            match map.get(mname) {
                Some((prev, _)) if *prev != fields => {
                    let msg = format!(
                        "every ctx.new({mname}, ...) must pass the same fields: this passes {{ {} }}, another passes {{ {} }}",
                        fields.join(", "),
                        prev.join(", ")
                    );
                    drop(map);
                    self.err(Diagnostic::error("tsp/new", init.span(), msg)
                        .help("P gives a machine one constructor payload type; pass the same set of fields everywhere"));
                    return None;
                }
                Some(_) => {}
                None => {
                    map.insert(mname.to_string(), (fields.clone(), span));
                }
            }
        }
        if fields.is_empty() {
            return Some(PE::new(format!("new {mname}()"), Ty::Machine));
        }
        let mut parts = Vec::new();
        for f in &fields {
            let v = target.vars.iter().find(|v| v.name == *f).expect("checked");
            let (_, e, _) = given.iter().find(|(k, _, _)| k == f).expect("given");
            let pe = self.expr(e, Some(&v.ty))?;
            self.check_fits(&pe, &v.ty, e.span().into());
            parts.push(format!("{} = {}", v.pname, pe.code));
        }
        let tuple = if parts.len() == 1 {
            format!("({},)", parts[0])
        } else {
            format!("({})", parts.join(", "))
        };
        Some(PE::new(format!("new {mname}({tuple})"), Ty::Machine))
    }

    /// A call of ctx helper `name`: `name(ctx, args...)` from a handler or another helper.
    fn call_helper(&mut self, c: &'a CallExpression<'a>, name: &str) -> Option<PE> {
        let span: TsSpan = c.span.into();
        let Some(m) = self.machine else {
            self.err(
                Diagnostic::error(
                    "tsp/helper",
                    span,
                    format!("`{name}` takes a ctx, so only handlers can call it"),
                )
                .help("pass values to pure helpers, and keep sends and var updates in handlers"),
            );
            return None;
        };
        let first_is_ctx = c
            .arguments
            .first()
            .and_then(arg_expr)
            .is_some_and(|a| matches!(strip_parens(a), Expression::Identifier(i) if Some(i.name.as_str()) == self.ctx_name.as_deref()));
        if !first_is_ctx {
            self.err(Diagnostic::error(
                "tsp/helper",
                span,
                format!("pass this handler's ctx first: `{name}(ctx, ...)`"),
            ));
            return None;
        }
        let Some(sig) = self.m.helper_sig(name) else {
            self.failed = true;
            return None;
        };
        if c.arguments.len() != sig.params.len() + 1 {
            self.err(Diagnostic::error(
                "tsp/call",
                span,
                format!("`{name}` takes ctx and {} more arguments", sig.params.len()),
            ));
            return None;
        }
        let mut args = Vec::new();
        for (a, (_, t)) in c.arguments.iter().skip(1).zip(&sig.params) {
            let Some(e) = arg_expr(a) else {
                self.err(Diagnostic::error(
                    "tsp/call",
                    a.span(),
                    "spread arguments aren't supported",
                ));
                return None;
            };
            let pe = self.expr(e, Some(t))?;
            self.check_fits(&pe, t, e.span().into());
            args.push(pe.code);
        }
        self.m
            .helper_uses
            .borrow_mut()
            .insert((m.name.clone(), name.to_string()));
        Some(PE::new(format!("{name}({})", args.join(", ")), sig.ret))
    }

    fn call_func(&mut self, c: &'a CallExpression<'a>, name: &str) -> Option<PE> {
        let f = self.m.func(name)?;
        if c.arguments.len() != f.params.len() {
            self.err(Diagnostic::error(
                "tsp/call",
                c.span,
                format!("`{name}` takes {} arguments", f.params.len()),
            ));
            return None;
        }
        let mut args = Vec::new();
        for (a, (_, t)) in c.arguments.iter().zip(&f.params) {
            let Some(e) = arg_expr(a) else {
                self.err(Diagnostic::error(
                    "tsp/call",
                    a.span(),
                    "spread arguments aren't supported",
                ));
                return None;
            };
            let pe = self.expr(e, Some(t))?;
            self.check_fits(&pe, t, e.span().into());
            args.push(pe.code);
        }
        Some(PE::new(
            format!("{name}({})", args.join(", ")),
            f.ret.clone(),
        ))
    }

    fn check_fits(&mut self, pe: &PE, want: &Ty, span: TsSpan) {
        if !pe.ty.fits(want) {
            self.err(Diagnostic::error(
                "tsp/type-mismatch",
                span,
                format!("expected {}, found {}", want.ts(), pe.ty.ts()),
            ));
        }
    }

    // ---- expressions ------------------------------------------------------------------

    /// The P expression that prints `pe` the way TS would (enums by name).
    fn show(&mut self, pe: PE) -> String {
        match &pe.ty {
            Ty::Enum(en) => {
                self.m.printed_enums.borrow_mut().insert(en.clone());
                format!("{}({})", enum_name_fn(en), pe.code)
            }
            _ => pe.code,
        }
    }

    fn tmp(&mut self, ty: Ty) -> String {
        self.local("tmp", ty)
    }

    fn expr(&mut self, e: &'a Expression<'a>, want: Option<&Ty>) -> Option<PE> {
        let span: TsSpan = e.span().into();
        match e {
            Expression::ParenthesizedExpression(p) => {
                let inner = self.expr(&p.expression, want)?;
                Some(PE::new(format!("({})", inner.code), inner.ty))
            }
            Expression::NumericLiteral(n) => {
                if n.value.fract() != 0.0 || want == Some(&Ty::Float) {
                    if want != Some(&Ty::Float) {
                        self.err(Diagnostic::error("tsp/float", span, "a fractional number in an `int` position")
                            .help("plain `number` lowers to P int (integer division, P overflow); use the `Float` type for floats"));
                        return None;
                    }
                    let s = format!("{}", n.value);
                    return Some(PE::new(
                        if s.contains('.') { s } else { format!("{s}.0") },
                        Ty::Float,
                    ));
                }
                Some(PE::new(format!("{}", n.value as i64), Ty::Int))
            }
            Expression::StringLiteral(s) => {
                let v = js(s.value);
                let v = v.as_str();
                if let Some(Ty::Enum(en)) = want {
                    if self.m.enum_members(en).iter().any(|m| m == v) {
                        return Some(PE::new(v, Ty::Enum(en.clone())));
                    }
                    self.err(Diagnostic::error(
                        "tsp/enum",
                        span,
                        format!("\"{v}\" isn't a member of `{en}`"),
                    ));
                    return None;
                }
                Some(PE::new(p_string(v), Ty::Str))
            }
            Expression::BooleanLiteral(b) => Some(PE::new(b.value.to_string(), Ty::Bool)),
            Expression::NullLiteral(_) => Some(PE::new("null", Ty::Null)),
            Expression::TemplateLiteral(t) => {
                let mut fmt = String::new();
                let mut args = Vec::new();
                for (i, q) in t.quasis.iter().enumerate() {
                    let raw = q
                        .value
                        .cooked
                        .map(js)
                        .unwrap_or_else(|| q.value.raw.as_str().to_string());
                    fmt.push_str(&format_escape(&raw));
                    if let Some(x) = t.expressions.get(i) {
                        let pe = self.expr(x, None)?;
                        fmt.push_str(&format!("{{{}}}", args.len()));
                        let shown = self.show(pe);
                        args.push(shown);
                    }
                }
                if args.is_empty() {
                    return Some(PE::new(p_string(&fmt), Ty::Str));
                }
                Some(PE::new(
                    format!("format({}, {})", p_string(&fmt), args.join(", ")),
                    Ty::Str,
                ))
            }
            Expression::Identifier(id) => self.ident(id.name.as_str(), span),
            Expression::StaticMemberExpression(s) => self.static_member(s, span),
            Expression::ComputedMemberExpression(c) => {
                if c.optional {
                    self.err(subset::optional_chain(span));
                    return None;
                }
                let obj = self.expr(&c.object, None)?;
                match &obj.ty {
                    Ty::Seq(t) => {
                        let i = self.expr(&c.expression, Some(&Ty::Int))?;
                        Some(PE::new(format!("{}[{}]", obj.code, i.code), (**t).clone()))
                    }
                    Ty::Tuple(fields) => match string_lit(&c.expression) {
                        Some(k) => match fields.iter().find(|(f, _)| *f == k) {
                            Some((_, t)) => Some(PE::new(format!("{}.{k}", obj.code), t.clone())),
                            None => {
                                self.err(Diagnostic::error(
                                    "tsp/field",
                                    span,
                                    format!("no field `{k}`"),
                                ));
                                None
                            }
                        },
                        None => {
                            self.err(subset::dynamic_key(span));
                            None
                        }
                    },
                    Ty::Map(..) => {
                        self.err(Diagnostic::error(
                            "tsp/map-index",
                            span,
                            "index a ReadonlyMap with `m.get(k)!` or `getOr(m, k, fallback)`",
                        ));
                        None
                    }
                    t => {
                        self.err(Diagnostic::error(
                            "tsp/index",
                            span,
                            format!("can't index a {}", t.ts()),
                        ));
                        None
                    }
                }
            }
            Expression::PrivateFieldExpression(_) => {
                self.err(subset::class(span));
                None
            }
            Expression::TSNonNullExpression(n) => {
                // `m.get(k)!` reads a key that must exist (P fails the run if it doesn't).
                if let Expression::CallExpression(c) = strip_parens(&n.expression) {
                    if let Expression::StaticMemberExpression(s) = strip_parens(&c.callee) {
                        if s.property.name.as_str() == "get" && c.arguments.len() == 1 {
                            let obj = self.expr(&s.object, None)?;
                            if let Ty::Map(k, v) = &obj.ty {
                                let key = self.expr(arg_expr(&c.arguments[0])?, Some(k))?;
                                return Some(PE::new(
                                    format!("{}[{}]", obj.code, key.code),
                                    (**v).clone(),
                                ));
                            }
                        }
                    }
                }
                self.expr(&n.expression, want)
            }
            Expression::TSAsExpression(a) => {
                if matches!(&a.type_annotation, TSType::TSTypeReference(r) if matches!(&r.type_name, TSTypeName::IdentifierReference(i) if i.name.as_str() == "const"))
                {
                    return self.expr(&a.expression, want);
                }
                let Some(t) = self.m.resolve(&a.type_annotation, "Local") else {
                    self.failed = true;
                    return None;
                };
                let pe = self.expr(&a.expression, Some(&t))?;
                self.check_fits(&pe, &t, a.expression.span().into());
                Some(PE::new(pe.code, t))
            }
            Expression::TSSatisfiesExpression(a) => self.expr(&a.expression, want),
            Expression::CallExpression(c) => self.call(c, want),
            Expression::NewExpression(n) => {
                // `const m: ReadonlyMap<K, V> = new Map()` takes its type from the annotation.
                let from_want = n.type_arguments.is_none()
                    && n.arguments.is_empty()
                    && match (&n.callee, want) {
                        (Expression::Identifier(c), Some(Ty::Map(..))) => c.name == "Map",
                        (Expression::Identifier(c), Some(Ty::Set(_))) => c.name == "Set",
                        _ => false,
                    };
                let ty = if from_want {
                    want.cloned()
                } else {
                    self.m.new_collection_type(n, "Local")
                };
                let ty = match (ty, want) {
                    (Some(t), _) => t,
                    (None, _) => {
                        self.failed = true;
                        return None;
                    }
                };
                Some(PE::new(format!("default({})", ty.p()), ty))
            }
            Expression::ObjectExpression(o) => self.object(o, want, span),
            Expression::ArrayExpression(a) => self.array(a, want, span),
            Expression::BinaryExpression(b) => self.binary(b, span),
            Expression::LogicalExpression(l) => {
                let op = match l.operator {
                    LogicalOperator::And => "&&",
                    LogicalOperator::Or => "||",
                    LogicalOperator::Coalesce => {
                        self.err(
                            Diagnostic::error("tsp/coalesce", span, "`??` isn't supported")
                                .help("compare with null explicitly: `x !== null ? x : fallback`"),
                        );
                        return None;
                    }
                };
                let left = self.expr(&l.left, Some(&Ty::Bool))?;
                let mark = self.lines.len();
                let right = self.expr(&l.right, Some(&Ty::Bool))?;
                for (pe, x) in [(&left, &l.left), (&right, &l.right)] {
                    if pe.ty != Ty::Bool {
                        self.err(
                            Diagnostic::error(
                                "tsp/logical",
                                x.span(),
                                format!("`{op}` needs booleans, found {}", pe.ty.ts()),
                            )
                            .help("compare explicitly, e.g. `x !== null`"),
                        );
                        return None;
                    }
                }
                if self.lines.len() > mark {
                    // The right side needs statements: run them only when it is evaluated.
                    let pre: Vec<Line> = self.lines.drain(mark..).collect();
                    let t = self.tmp(Ty::Bool);
                    self.push(format!("{t} = {};", left.code));
                    let guard = if op == "&&" {
                        t.clone()
                    } else {
                        format!("!{t}")
                    };
                    self.push(format!("if ({guard}) {{"));
                    for mut line in pre {
                        line.indent += 1;
                        self.lines.push(line);
                    }
                    self.indent += 1;
                    self.push(format!("{t} = {};", right.code));
                    self.indent -= 1;
                    self.push("}".into());
                    return Some(PE::new(t, Ty::Bool));
                }
                Some(PE::new(
                    format!("{} {op} {}", left.code, right.code),
                    Ty::Bool,
                ))
            }
            Expression::UnaryExpression(u) => {
                let (op, want_ty) = match u.operator {
                    UnaryOperator::LogicalNot => ("!", Some(Ty::Bool)),
                    UnaryOperator::UnaryNegation => ("-", None),
                    UnaryOperator::UnaryPlus => ("", None),
                    _ => {
                        self.err(Diagnostic::error(
                            "tsp/operator",
                            span,
                            format!("`{}` isn't supported in a model", u.operator.as_str()),
                        ));
                        return None;
                    }
                };
                let inner = self.expr(&u.argument, want_ty.as_ref().or(want))?;
                let ok = match op {
                    "!" => inner.ty == Ty::Bool,
                    _ => matches!(inner.ty, Ty::Int | Ty::Float),
                };
                if !ok {
                    self.err(Diagnostic::error(
                        "tsp/operator",
                        span,
                        format!("`{op}` doesn't apply to {}", inner.ty.ts()),
                    ));
                    return None;
                }
                Some(PE::new(format!("{op}{}", inner.code), inner.ty))
            }
            Expression::ConditionalExpression(c) => {
                let test = self.cond(&c.test)?;
                let mark = self.lines.len();
                let a = self.expr(&c.consequent, want)?;
                let a_pre: Vec<Line> = self.lines.drain(mark..).collect();
                let b = self.expr(&c.alternate, want.or(Some(&a.ty)))?;
                let b_pre: Vec<Line> = self.lines.drain(mark..).collect();
                let ty = match (want, &a.ty, &b.ty) {
                    (Some(w), _, _) => w.clone(),
                    (None, Ty::Null, t) | (None, t, Ty::Null) => t.clone(),
                    (None, t, _) => t.clone(),
                };
                if !a.ty.fits(&ty) || !b.ty.fits(&ty) {
                    self.err(Diagnostic::error(
                        "tsp/type-mismatch",
                        span,
                        format!(
                            "the branches have different types: {} and {}",
                            a.ty.ts(),
                            b.ty.ts()
                        ),
                    ));
                    return None;
                }
                let t = self.tmp(ty.clone());
                self.push(format!("if ({test}) {{"));
                for (pre, v) in [(a_pre, a.code), (b_pre, b.code)]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (pre, v))| ((i, pre), v))
                {
                    let (i, pre) = pre;
                    if i == 1 {
                        self.push("} else {".into());
                    }
                    for mut line in pre {
                        line.indent += 1;
                        self.lines.push(line);
                    }
                    self.indent += 1;
                    self.push(format!("{t} = {v};"));
                    self.indent -= 1;
                }
                self.push("}".into());
                Some(PE::new(t, ty))
            }
            Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {
                self.err(subset::closure(span));
                None
            }
            Expression::AwaitExpression(_) => {
                self.err(subset::await_expr(span));
                None
            }
            Expression::ThisExpression(_) => {
                self.err(subset::this(span));
                None
            }
            Expression::ClassExpression(_) | Expression::Super(_) => {
                self.err(subset::class(span));
                None
            }
            Expression::YieldExpression(_) => {
                self.err(subset::generator(span));
                None
            }
            Expression::ChainExpression(_) => {
                self.err(subset::optional_chain(span));
                None
            }
            Expression::AssignmentExpression(_) | Expression::UpdateExpression(_) => {
                self.err(
                    Diagnostic::error(
                        "tsp/assign",
                        span,
                        "assignments are statements in a model, not expressions",
                    )
                    .help("move the assignment to its own line"),
                );
                None
            }
            Expression::ImportExpression(_) => {
                self.err(subset::import(span, "(dynamic)"));
                None
            }
            _ => {
                self.err(Diagnostic::error(
                    "tsp/expression",
                    span,
                    "this expression isn't part of the model subset",
                ));
                None
            }
        }
    }

    fn ident(&mut self, name: &str, span: TsSpan) -> Option<PE> {
        if let Some(b) = self.lookup(name) {
            return Some(PE::new(b.code.clone(), b.ty.clone()));
        }
        if self.ctx_name.as_deref() == Some(name) {
            self.err(
                Diagnostic::error("tsp/ctx", span, "`ctx` isn't a value: use its operations")
                    .help("e.g. ctx.send(...), ctx.vars.x, ctx.self"),
            );
            return None;
        }
        if let Some((code, ty)) = self.m.consts.get(name) {
            return Some(PE::new(code.clone(), ty.clone()));
        }
        if self.m.machine(name).is_some() {
            self.err(
                Diagnostic::error(
                    "tsp/machine-value",
                    span,
                    format!("`{name}` is a machine declaration, not a value"),
                )
                .help(format!("create one with `ctx.new({name})`")),
            );
            return None;
        }
        match name {
            "undefined" => self.err(Diagnostic::error("tsp/undefined", span, "`undefined` can't be modeled")
                .help("use `null` for a missing MachineId")),
            "Math" => self.err(subset::random(span)),
            "Date" => self.err(subset::date(span)),
            "setTimeout" | "setInterval" | "queueMicrotask" | "setImmediate" => self.err(subset::timer(span, name)),
            "fetch" | "process" | "require" | "fs" | "XMLHttpRequest" | "WebSocket" => self.err(subset::io(span, name)),
            "Promise" => self.err(subset::promise(span)),
            _ if self.poisoned.contains(name) => self.failed = true,
            _ => self.err(Diagnostic::error("tsp/unknown-name", span, format!("`{name}` isn't defined in the model"))
                .help("a handler can use ctx, its event, its own locals, module consts and helper functions")),
        }
        None
    }

    fn static_member(&mut self, s: &'a StaticMemberExpression<'a>, span: TsSpan) -> Option<PE> {
        if s.optional {
            self.err(subset::optional_chain(span));
            return None;
        }
        let prop = s.property.name.as_str();
        if let Some(path) = self.ctx_path_member(s) {
            match path
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["vars", v] => {
                    return match self.var(v) {
                        Some(vd) => Some(PE::new(vd.pname.clone(), vd.ty.clone())),
                        None => {
                            let mname = self.machine.map(|m| m.name.clone()).unwrap_or_default();
                            self.err(Diagnostic::error(
                                "tsp/vars",
                                span,
                                format!("`{mname}` has no var `{v}`"),
                            ));
                            None
                        }
                    };
                }
                ["self"] => {
                    if self.is_spec() {
                        self.err(Diagnostic::error(
                            "tsp/spec-op",
                            span,
                            "spec monitors have no ctx.self",
                        ));
                        return None;
                    }
                    return Some(PE::new("this", Ty::Machine));
                }
                ["vars"] => {
                    self.err(Diagnostic::error(
                        "tsp/vars",
                        span,
                        "read one variable at a time: `ctx.vars.name`",
                    ));
                    return None;
                }
                _ => {
                    // e.g. ctx.vars.rec.field: fall through to the tuple case below.
                    if path.first().map(|p| p.as_str()) != Some("vars") {
                        self.err(Diagnostic::error("tsp/ctx", span, format!("ctx has no `{}`", path.join(".")))
                            .help("ctx offers send, raise, announce, goto, update, assert, new, chooseBool, choose, self and vars"));
                        return None;
                    }
                }
            }
        }
        match ident_name(&s.object) {
            Some("Math") if prop == "random" => {
                self.err(subset::random(span));
                return None;
            }
            Some("Date") => {
                self.err(subset::date(span));
                return None;
            }
            Some("Promise") => {
                self.err(subset::promise(span));
                return None;
            }
            Some("console" | "process" | "fs") => {
                self.err(subset::io(
                    span,
                    &format!("{}.{prop}", ident_name(&s.object).unwrap_or_default()),
                ));
                return None;
            }
            _ => {}
        }
        let obj = self.expr(&s.object, None)?;
        match (&obj.ty, prop) {
            (Ty::Seq(_), "length") | (Ty::Set(_) | Ty::Map(..), "size") => {
                Some(PE::new(format!("sizeof({})", obj.code), Ty::Int))
            }
            (Ty::Tuple(fields), _) => match fields.iter().find(|(f, _)| f == prop) {
                Some((_, t)) => Some(PE::new(format!("{}.{prop}", obj.code), t.clone())),
                None => {
                    self.err(Diagnostic::error(
                        "tsp/field",
                        span,
                        format!("{} has no field `{prop}`", obj.ty.ts()),
                    ));
                    None
                }
            },
            (t, _) => {
                self.err(Diagnostic::error(
                    "tsp/member",
                    span,
                    format!("`.{prop}` isn't supported on {}", t.ts()),
                ));
                None
            }
        }
    }

    fn call(&mut self, c: &'a CallExpression<'a>, want: Option<&Ty>) -> Option<PE> {
        let span: TsSpan = c.span.into();
        if c.optional {
            self.err(subset::optional_chain(span));
            return None;
        }
        if let Some(path) = self.ctx_path(&c.callee).filter(|p| p.len() == 1) {
            let op = path.join(".");
            if self.is_spec() && matches!(op.as_str(), "chooseBool" | "choose" | "new") {
                self.err(Diagnostic::error("tsp/spec-op", span, format!("spec monitors can't use ctx.{op}"))
                    .help("a spec only observes events: it updates its vars, changes state and asserts"));
                return None;
            }
            return match op.as_str() {
                "chooseBool" => Some(PE::new("$", Ty::Bool)),
                "choose" => {
                    let Some(a) = c.arguments.first().and_then(arg_expr) else {
                        self.err(Diagnostic::error(
                            "tsp/choose",
                            span,
                            "ctx.choose(n) or ctx.choose(collection)",
                        ));
                        return None;
                    };
                    let pe = self.expr(a, None)?;
                    match &pe.ty {
                        Ty::Int => Some(PE::new(format!("choose({})", pe.code), Ty::Int)),
                        t => match t.element() {
                            Some(el) => Some(PE::new(format!("choose({})", pe.code), el)),
                            None => {
                                self.err(Diagnostic::error(
                                    "tsp/choose",
                                    a.span(),
                                    format!("can't choose from a {}", t.ts()),
                                ));
                                None
                            }
                        },
                    }
                }
                "new" => self.new_machine(c),
                _ => {
                    self.err(Diagnostic::error(
                        "tsp/statement-op",
                        span,
                        format!("ctx.{op} returns nothing; call it as a statement"),
                    ));
                    None
                }
            };
        }
        if let Some(name) = callee_ident(c) {
            if self.m.handler_fns.contains_key(name) {
                let pe = self.call_helper(c, name)?;
                if pe.ty == Ty::Void {
                    self.err(Diagnostic::error(
                        "tsp/call",
                        span,
                        format!("`{name}` returns nothing, so it can't be used as a value"),
                    ));
                    return None;
                }
                return Some(pe);
            }
            if self.m.func(name).is_some() {
                return self.call_func(c, name);
            }
            if let f @ ("put" | "add" | "remove" | "append" | "getOr") = name {
                return self.collection_fn(f, c, want);
            }
            if matches!(
                name,
                "setTimeout" | "setInterval" | "queueMicrotask" | "setImmediate"
            ) {
                self.err(subset::timer(span, name));
                return None;
            }
            if matches!(name, "fetch" | "require") {
                self.err(subset::io(span, name));
                return None;
            }
        }
        if let Expression::StaticMemberExpression(s) = strip_parens(&c.callee) {
            let method = s.property.name.as_str();
            match (ident_name(&s.object), method) {
                (Some("Math"), "random") => {
                    self.err(subset::random(span));
                    return None;
                }
                (Some("Date"), _) => {
                    self.err(subset::date(span));
                    return None;
                }
                (Some("Promise"), _) => {
                    self.err(subset::promise(span));
                    return None;
                }
                // `/` on ints already truncates toward zero, so `Math.trunc(a / b)` is `a / b`.
                (Some("Math"), "trunc") if c.arguments.len() == 1 => {
                    let a = arg_expr(&c.arguments[0])?;
                    let pe = self.expr(a, Some(&Ty::Int))?;
                    if pe.ty != Ty::Int {
                        self.err(Diagnostic::error(
                            "tsp/math",
                            span,
                            format!(
                                "Math.trunc takes an int expression here, not {}",
                                pe.ty.ts()
                            ),
                        ));
                        return None;
                    }
                    return Some(pe);
                }
                (Some("Math"), _) => {
                    self.err(
                        Diagnostic::error(
                            "tsp/math",
                            span,
                            format!("Math.{method} isn't supported yet"),
                        )
                        .help("write it as a helper function with integer arithmetic"),
                    );
                    return None;
                }
                _ => {}
            }
            if method == "then" || method == "catch" {
                self.err(subset::promise(span));
                return None;
            }
            let obj = self.expr(&s.object, None)?;
            let args: Vec<&'a Expression<'a>> = c.arguments.iter().filter_map(arg_expr).collect();
            match (&obj.ty, method, args.len()) {
                (Ty::Map(k, _), "has", 1) | (Ty::Set(k), "has", 1) => {
                    let x = self.expr(args[0], Some(k))?;
                    return Some(PE::new(format!("({} in {})", x.code, obj.code), Ty::Bool));
                }
                (Ty::Seq(t), "includes", 1) => {
                    let x = self.expr(args[0], Some(t))?;
                    return Some(PE::new(format!("({} in {})", x.code, obj.code), Ty::Bool));
                }
                (Ty::Map(k, _), "keys", 0) => {
                    return Some(PE::new(format!("keys({})", obj.code), Ty::Seq(k.clone())))
                }
                (Ty::Map(_, v), "values", 0) => {
                    return Some(PE::new(format!("values({})", obj.code), Ty::Seq(v.clone())))
                }
                (Ty::Map(..), "get", 1) => {
                    self.err(Diagnostic::error("tsp/map-get", span, "`m.get(k)` may be undefined, which P can't represent")
                        .help("write `m.get(k)!` when the key must exist (the run fails if it doesn't), or `getOr(m, k, fallback)`"));
                    return None;
                }
                _ => {}
            }
            let mutating = [
                "push", "pop", "shift", "unshift", "splice", "sort", "reverse", "fill", "set",
                "delete", "add", "clear",
            ];
            if mutating.contains(&method) {
                self.err(subset::mutation(span, &format!("`.{method}()`"), "use the helpers from \"tsp\" (put, add, remove, append), which return new values"));
                return None;
            }
            self.err(Diagnostic::error(
                "tsp/method",
                span,
                format!("`.{method}()` isn't supported on {}", obj.ty.ts()),
            ));
            return None;
        }
        self.err(Diagnostic::error("tsp/call", span, "only ctx operations, helper functions declared in this file and the \"tsp\" collection helpers can be called"));
        None
    }

    /// `put`, `add`, `remove`, `append` and `getOr` as expressions: copy into a temp, update it.
    fn collection_fn(
        &mut self,
        f: &str,
        c: &'a CallExpression<'a>,
        want: Option<&Ty>,
    ) -> Option<PE> {
        let span: TsSpan = c.span.into();
        let Some(first) = c.arguments.first().and_then(arg_expr) else {
            self.err(Diagnostic::error(
                "tsp/collection",
                span,
                format!("`{f}` needs a collection"),
            ));
            return None;
        };
        let coll = self.expr(first, if f == "getOr" { None } else { want })?;
        if f == "getOr" {
            let Ty::Map(k, v) = &coll.ty else {
                self.err(Diagnostic::error(
                    "tsp/collection",
                    first.span(),
                    "getOr takes a ReadonlyMap",
                ));
                return None;
            };
            if c.arguments.len() != 3 {
                self.err(Diagnostic::error(
                    "tsp/collection",
                    span,
                    "getOr(m, key, fallback)",
                ));
                return None;
            }
            let key = self.expr(arg_expr(&c.arguments[1])?, Some(k))?;
            let fb = self.expr(arg_expr(&c.arguments[2])?, Some(v))?;
            let t = self.tmp((**v).clone());
            self.push(format!("if ({} in {}) {{", key.code, coll.code));
            self.indent += 1;
            self.push(format!("{t} = {}[{}];", coll.code, key.code));
            self.indent -= 1;
            self.push("} else {".into());
            self.indent += 1;
            self.push(format!("{t} = {};", fb.code));
            self.indent -= 1;
            self.push("}".into());
            return Some(PE::new(t, (**v).clone()));
        }
        let t = self.tmp(coll.ty.clone());
        self.push(format!("{t} = {};", coll.code));
        let stmt = self.collection_update(f, &t, &coll.ty.clone(), c, span)?;
        self.push(stmt);
        Some(PE::new(t, coll.ty))
    }

    fn object(
        &mut self,
        o: &'a ObjectExpression<'a>,
        want: Option<&Ty>,
        span: TsSpan,
    ) -> Option<PE> {
        // Without an expected type, infer the tuple from the fields.
        let fields: Vec<(String, Ty)> = match want {
            Some(Ty::Tuple(f)) => f.clone(),
            Some(t) => {
                self.err(Diagnostic::error(
                    "tsp/type-mismatch",
                    span,
                    format!("expected {}, found an object", t.ts()),
                ));
                return None;
            }
            None => Vec::new(),
        };
        let mut base: Option<PE> = None;
        let mut given: Vec<(String, &'a Expression<'a>, TsSpan)> = Vec::new();
        for (i, p) in o.properties.iter().enumerate() {
            match p {
                ObjectPropertyKind::SpreadProperty(s) => {
                    if i != 0 {
                        self.err(Diagnostic::error(
                            "tsp/spread",
                            s.span,
                            "a spread must come first: `{ ...base, field: value }`",
                        ));
                        return None;
                    }
                    base = Some(self.expr(&s.argument, want)?);
                }
                ObjectPropertyKind::ObjectProperty(p) => {
                    let Some(k) = key_name(&p.key) else {
                        self.err(subset::dynamic_key(p.span.into()));
                        return None;
                    };
                    given.push((k, &p.value, p.span.into()));
                }
                ObjectPropertyKind::MethodProperty(m) => {
                    self.err(if m.kind == ObjectMethodKind::Method {
                        subset::closure(m.span.into())
                    } else {
                        subset::accessor(m.span.into())
                    });
                    return None;
                }
            }
        }
        if let Some(b) = base {
            let Ty::Tuple(bf) = &b.ty else {
                self.err(Diagnostic::error(
                    "tsp/spread",
                    span,
                    format!("can't spread a {}", b.ty.ts()),
                ));
                return None;
            };
            let bf = bf.clone();
            let t = self.tmp(b.ty.clone());
            self.push(format!("{t} = {};", b.code));
            for (k, e, fspan) in given {
                let Some((_, ft)) = bf.iter().find(|(n, _)| *n == k) else {
                    self.err(Diagnostic::error(
                        "tsp/field",
                        fspan,
                        format!("{} has no field `{k}`", b.ty.ts()),
                    ));
                    return None;
                };
                let pe = self.expr(e, Some(ft))?;
                self.check_fits(&pe, ft, e.span().into());
                self.push(format!("{t}.{k} = {};", pe.code));
            }
            return Some(PE::new(t, b.ty));
        }
        let mut out = Vec::new();
        let mut tys = Vec::new();
        if want.is_some() {
            for (k, _, fspan) in &given {
                if !fields.iter().any(|(n, _)| n == k) {
                    self.err(Diagnostic::error(
                        "tsp/field",
                        *fspan,
                        format!("unexpected field `{k}`"),
                    ));
                    return None;
                }
            }
            for (n, t) in &fields {
                let Some((_, e, _)) = given.iter().find(|(k, _, _)| k == n) else {
                    self.err(Diagnostic::error(
                        "tsp/field",
                        span,
                        format!("missing field `{n}`"),
                    ));
                    return None;
                };
                let pe = self.expr(e, Some(t))?;
                self.check_fits(&pe, t, e.span().into());
                out.push(format!("{n} = {}", pe.code));
                tys.push((n.clone(), t.clone()));
            }
        } else {
            for (k, e, _) in &given {
                let pe = self.expr(e, None)?;
                if pe.ty == Ty::Null {
                    self.err(
                        Diagnostic::error("tsp/type", e.span(), "can't tell this field's type")
                            .help("annotate the object's type"),
                    );
                    return None;
                }
                out.push(format!("{k} = {}", pe.code));
                tys.push((k.clone(), pe.ty));
            }
        }
        if out.is_empty() {
            self.err(Diagnostic::error(
                "tsp/object",
                span,
                "empty objects can't be lowered to P",
            ));
            return None;
        }
        let code = if out.len() == 1 {
            format!("({},)", out[0])
        } else {
            format!("({})", out.join(", "))
        };
        Some(PE::new(code, Ty::Tuple(tys)))
    }

    fn array(&mut self, a: &'a ArrayExpression<'a>, want: Option<&Ty>, span: TsSpan) -> Option<PE> {
        let elem = match want {
            Some(Ty::Seq(t)) => Some((**t).clone()),
            Some(t) => {
                self.err(Diagnostic::error(
                    "tsp/type-mismatch",
                    span,
                    format!("expected {}, found an array", t.ts()),
                ));
                return None;
            }
            None => None,
        };
        if a.elements.is_empty() {
            let Some(el) = elem else {
                self.err(
                    Diagnostic::error(
                        "tsp/array",
                        span,
                        "can't tell this empty array's element type",
                    )
                    .help("write `[] as ReadonlyArray<number>`"),
                );
                return None;
            };
            let ty = Ty::Seq(Box::new(el));
            return Some(PE::new(format!("default({})", ty.p()), ty));
        }
        let mut elem = elem;
        let mut items: Vec<(bool, String)> = Vec::new();
        for el in &a.elements {
            match el {
                ArrayExpressionElement::SpreadElement(s) => {
                    let want_seq = elem.clone().map(|t| Ty::Seq(Box::new(t)));
                    let pe = self.expr(&s.argument, want_seq.as_ref())?;
                    let Ty::Seq(t) = &pe.ty else {
                        self.err(Diagnostic::error(
                            "tsp/spread",
                            s.span,
                            format!("can't spread a {} into an array", pe.ty.ts()),
                        ));
                        return None;
                    };
                    elem.get_or_insert((**t).clone());
                    items.push((true, pe.code));
                }
                ArrayExpressionElement::Elision(e) => {
                    self.err(Diagnostic::error(
                        "tsp/array",
                        e.span,
                        "array holes aren't supported",
                    ));
                    return None;
                }
                _ => {
                    let x = el.as_expression()?;
                    let pe = self.expr(x, elem.as_ref())?;
                    if let Some(t) = &elem {
                        self.check_fits(&pe, t, x.span().into());
                    } else {
                        elem = Some(pe.ty.clone());
                    }
                    items.push((false, pe.code));
                }
            }
        }
        let ty = Ty::Seq(Box::new(elem.expect("non-empty")));
        let t = self.tmp(ty.clone());
        self.push(format!("{t} = default({});", ty.p()));
        for (spread, code) in items {
            if spread {
                let x = self.local("x", ty.element().expect("seq"));
                self.push(format!("foreach ({x} in {code}) {{"));
                self.indent += 1;
                self.push(format!("{t} += (sizeof({t}), {x});"));
                self.indent -= 1;
                self.push("}".into());
            } else {
                self.push(format!("{t} += (sizeof({t}), {code});"));
            }
        }
        Some(PE::new(t, ty))
    }

    fn binary(&mut self, b: &'a BinaryExpression<'a>, span: TsSpan) -> Option<PE> {
        use BinaryOperator as B;
        let op = b.operator;
        let is_eq = matches!(
            op,
            B::StrictEquality | B::StrictInequality | B::Equality | B::Inequality
        );
        if is_eq {
            // Lower the side with a type first, so a string literal on the other side can be an enum member.
            let lit_left = matches!(
                strip_parens(&b.left),
                Expression::StringLiteral(_) | Expression::NullLiteral(_)
            );
            let (l, r) = if lit_left {
                let r = self.expr(&b.right, None)?;
                let l = self.expr(&b.left, Some(&r.ty))?;
                (l, r)
            } else {
                let l = self.expr(&b.left, None)?;
                let r = self.expr(&b.right, Some(&l.ty))?;
                (l, r)
            };
            if !(l.ty.fits(&r.ty) || r.ty.fits(&l.ty)) {
                self.err(Diagnostic::error(
                    "tsp/type-mismatch",
                    span,
                    format!("can't compare {} with {}", l.ty.ts(), r.ty.ts()),
                ));
                return None;
            }
            let pop = if matches!(op, B::StrictEquality | B::Equality) {
                "=="
            } else {
                "!="
            };
            return Some(PE::new(format!("{} {pop} {}", l.code, r.code), Ty::Bool));
        }
        let l = self.expr(&b.left, None)?;
        let r = self.expr(&b.right, Some(&l.ty))?;
        let num = |t: &Ty| matches!(t, Ty::Int | Ty::Float);
        let (pop, ty) = match op {
            B::Addition if l.ty == Ty::Str || r.ty == Ty::Str => {
                let (a, b) = (self.show(l), self.show(r));
                return Some(PE::new(
                    format!("format(\"{{0}}{{1}}\", {a}, {b})"),
                    Ty::Str,
                ));
            }
            B::Addition => ("+", l.ty.clone()),
            B::Subtraction => ("-", l.ty.clone()),
            B::Multiplication => ("*", l.ty.clone()),
            B::Division => ("/", l.ty.clone()),
            B::Remainder => ("%", l.ty.clone()),
            B::LessThan => ("<", Ty::Bool),
            B::LessEqualThan => ("<=", Ty::Bool),
            B::GreaterThan => (">", Ty::Bool),
            B::GreaterEqualThan => (">=", Ty::Bool),
            B::In => {
                self.err(
                    Diagnostic::error("tsp/operator", span, "the `in` operator isn't supported")
                        .help("use `m.has(k)` for a ReadonlyMap or ReadonlySet"),
                );
                return None;
            }
            B::Instanceof => {
                self.err(subset::class(span));
                return None;
            }
            _ => {
                self.err(Diagnostic::error(
                    "tsp/operator",
                    span,
                    format!("`{}` isn't supported in a model", op.as_str()),
                ));
                return None;
            }
        };
        if !num(&l.ty) || l.ty != r.ty {
            self.err(Diagnostic::error(
                "tsp/operator",
                span,
                format!(
                    "`{pop}` needs two numbers of the same type, found {} and {}",
                    l.ty.ts(),
                    r.ty.ts()
                ),
            ));
            return None;
        }
        Some(PE::new(format!("{} {pop} {}", l.code, r.code), ty))
    }
}
