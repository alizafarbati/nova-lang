//! Static type checker (gradual, opt-in) - see `docs/TYPE_SYSTEM_DESIGN.md`.
//!
//! The checker runs between import expansion and bytecode compilation. It is
//! read-only: it never mutates the AST and its result is a list of
//! [`Diagnostic`]s. In [`Mode::Dynamic`] the checker is not invoked at all.
//!
//! Modes:
//! - `dynamic` - not run (default; exactly the historic behaviour),
//! - `gradual` - annotated bindings/params/returns are hard (errors),
//!   inferred types are soft (conflicts widen silently),
//! - `strict` - inference is hard as well; missing `fn` param/return hints,
//!   conflicting inferred assignments and undefined names are errors.
//!
//! No type information reaches code generation; accepted programs compile to
//! the same bytecode with or without the checker.

use std::collections::HashMap;

use crate::ast::*;
use crate::builtin_types::{self, BuiltinSig, PS, RS};

/// Maximum number of members kept in a union before it collapses to `any`.
pub const MAX_UNION: usize = 4;
/// Maximum number of diagnostics emitted per check run.
pub const MAX_DIAGS: usize = 50;

/// Typing mode selected by CLI flag / `NOVA_TYPECHECK` / `nova.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dynamic,
    Gradual,
    Strict,
}

impl Mode {
    /// Parse a mode name (`dynamic`, `gradual`, `strict`).
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dynamic" | "none" | "off" => Some(Mode::Dynamic),
            "gradual" => Some(Mode::Gradual),
            "strict" => Some(Mode::Strict),
            _ => None,
        }
    }

    /// Canonical lowercase name.
    #[allow(dead_code)]
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Dynamic => "dynamic",
            Mode::Gradual => "gradual",
            Mode::Strict => "strict",
        }
    }

    /// Mode from the `NOVA_TYPECHECK` environment variable, when set.
    pub fn from_env() -> Option<Mode> {
        std::env::var("NOVA_TYPECHECK").ok().and_then(|v| Mode::parse(&v))
    }
}

static CLI_MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();

/// Record the `--typecheck[=MODE]` CLI override (first call wins).
pub fn set_cli_mode(m: Mode) {
    let _ = CLI_MODE.set(m);
}

/// Parse `[types] mode = "..."` out of a `nova.toml` document.
pub fn mode_from_toml(text: &str) -> Option<Mode> {
    let mut in_types = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_types = line.eq_ignore_ascii_case("[types]");
            continue;
        }
        if !in_types {
            continue;
        }
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim();
            if key == "mode" {
                let val = line[eq + 1..]
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim();
                return Mode::parse(val);
            }
        }
    }
    None
}

/// `[types] mode` from `nova.toml` in the current directory, if present.
pub fn mode_from_file() -> Option<Mode> {
    let text = std::fs::read_to_string("nova.toml").ok()?;
    mode_from_toml(&text)
}

/// Effective typing mode: CLI flag > `NOVA_TYPECHECK` > `nova.toml` > `dynamic`.
pub fn effective_mode() -> Mode {
    if let Some(m) = CLI_MODE.get() {
        return *m;
    }
    if let Some(m) = Mode::from_env() {
        return m;
    }
    mode_from_file().unwrap_or(Mode::Dynamic)
}

/// Severity of a type-checker diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// One type-checker diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable diagnostic code (`E08xx` or `W08xx`).
    pub code: &'static str,
    /// Severity level (`Error` or `Warning`).
    pub severity: Severity,
    /// 1-based source line.
    pub line: usize,
    /// 1-based source column (resolved from source via [`resolve_columns`], defaults to 1).
    pub col: usize,
    /// Human-readable message (no `line N:` prefix).
    pub message: String,
    /// One-line hint.
    pub hint: &'static str,
    /// Optional source file label.
    pub file: Option<String>,
}

impl Diagnostic {
    /// Render as the CLI text form `line N: message`.
    pub fn text(&self) -> String {
        format!("line {}: {}", self.line, self.message)
    }
}

/// Hint text attached to a diagnostic code.
pub fn code_hint(code: &'static str) -> &'static str {
    match code {
        "E0800" => "Change the value or the annotation so the types match.",
        "E0801" => "Pass an argument of the declared type, or relax the parameter hint.",
        "E0802" => "Return the declared type on every path, or update the return hint.",
        "E0803" => "Use operands the operator accepts (check the operator table in TYPE_SYSTEM_DESIGN.md).",
        "E0804" => "Only arrays, strings, ranges and maps can be indexed.",
        "E0805" => "Pass the number of arguments the function or builtin expects.",
        "E0806" => "Call a function value instead of a non-callable value.",
        "E0807" => "Iterate over an array, string, range or map.",
        "E0808" => "Access fields on a map (structs are maps).",
        "E0809" => "Use a key of the type the map declares, or widen the map type.",
        "E0810" => "Add a type hint (`name: TYPE` / `-> TYPE`) or use gradual mode.",
        "E0811" => "Keep assignments consistent, or annotate the binding to make it hard.",
        "E0812" => "Declare the variable before using it (or use gradual mode).",
        "W0801" => "Wrap the captured state in an array or map (e.g. `let st = [0]`) so closures share mutations.",
        _ => "Fix the type error.",
    }
}

// ---------------------------------------------------------------------------
// Type representation
// ---------------------------------------------------------------------------

/// Static type. `Any` is the gradual top; `Never` the bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Any,
    Never,
    Nil,
    Bool,
    Int,
    Float,
    Str,
    Range,
    Array(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Fn(FnSig),
    /// Generic type parameter (`T` inside `fn f<T>(x: T) -> T`).
    Param(String),
    Union(Vec<Type>),
}

/// Function signature used by `Type::Fn`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnSig {
    pub params: Vec<Type>,
    pub ret: Box<Type>,
    pub variadic: bool,
}

impl Type {
    /// Map a base name (`int`, `string`, ...) to a type; unknown names map to
    /// `any` (the parser already rejects unknown hint names).
    pub fn from_base_name(name: &str) -> Type {
        match name {
            "int" => Type::Int,
            "float" => Type::Float,
            "string" => Type::Str,
            "bool" => Type::Bool,
            "array" => Type::Array(Box::new(Type::Any)),
            "map" => Type::Map(Box::new(Type::Any), Box::new(Type::Any)),
            "nil" => Type::Nil,
            _ => Type::Any,
        }
    }

    /// Convert a surface hint (`int`, `int[]`, `map`, ...) to a type.
    pub fn from_hint(h: &TypeHint) -> Type {
        Self::from_hint_with_params(h, &[])
    }

    /// Convert a surface hint while treating names in `type_params` as `Type::Param`.
    pub fn from_hint_with_params(h: &TypeHint, type_params: &[String]) -> Type {
        if h.name == "any" {
            return Type::Any;
        }
        let mut base = if type_params.iter().any(|tp| tp == &h.name) {
            Type::Param(h.name.clone())
        } else {
            Type::from_base_name(&h.name)
        };
        for _ in 0..h.dims {
            base = Type::Array(Box::new(base));
        }
        base
    }

    /// Human-readable canonical form (`int[]`, `map<string, int>`, ...).
    pub fn display(&self) -> String {
        match self {
            Type::Any => "any".to_string(),
            Type::Never => "never".to_string(),
            Type::Nil => "nil".to_string(),
            Type::Bool => "bool".to_string(),
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Str => "string".to_string(),
            Type::Range => "range".to_string(),
            Type::Array(t) => match **t {
                Type::Union(_) => format!("({})[]", t.display()),
                _ => format!("{}[]", t.display()),
            },
            Type::Map(k, v) => {
                if **k == Type::Any && **v == Type::Any {
                    "map".to_string()
                } else {
                    format!("map<{}, {}>", k.display(), v.display())
                }
            }
            Type::Fn(sig) => sig.display(),
            Type::Param(p) => p.clone(),
            Type::Union(ts) => ts
                .iter()
                .map(|t| t.display())
                .collect::<Vec<_>>()
                .join(" | "),
        }
    }

    /// `true` for `int`, `float`, or a union made only of those.
    pub fn is_numeric(&self) -> bool {
        match self {
            Type::Int | Type::Float => true,
            Type::Union(ts) => !ts.is_empty() && ts.iter().all(|t| t.is_numeric()),
            _ => false,
        }
    }

    /// `true` when the value is known to be callable (or is `any`).
    pub fn is_callable(&self) -> bool {
        match self {
            Type::Fn(_) | Type::Any => true,
            Type::Union(ts) => ts.iter().any(|t| t.is_callable()),
            _ => false,
        }
    }

    /// Does the type contain `any` anywhere?
    #[allow(dead_code)]
    pub fn has_any(&self) -> bool {
        match self {
            Type::Any => true,
            Type::Array(t) => t.has_any(),
            Type::Map(k, v) => k.has_any() || v.has_any(),
            Type::Union(ts) => ts.iter().any(|t| t.has_any()),
            _ => false,
        }
    }
}

impl FnSig {
    pub fn display(&self) -> String {
        let ps: Vec<String> = self.params.iter().map(|p| p.display()).collect();
        format!("fn({}) -> {}", ps.join(", "), self.ret.display())
    }
}

const MAX_DISPLAY_DEPTH: usize = 8;

impl Type {
    /// Depth-limited display used inside diagnostics to avoid runaway output.
    pub fn short(&self) -> String {
        self.short_depth(0)
    }

    fn short_depth(&self, d: usize) -> String {
        if d >= MAX_DISPLAY_DEPTH {
            return "...".to_string();
        }
        match self {
            Type::Array(t) => format!("{}[]", t.short_depth(d + 1)),
            Type::Map(k, v) => {
                if **k == Type::Any && **v == Type::Any {
                    "map".to_string()
                } else {
                    format!("map<{}, {}>", k.short_depth(d + 1), v.short_depth(d + 1))
                }
            }
            Type::Union(ts) => ts
                .iter()
                .map(|t| t.short_depth(d + 1))
                .collect::<Vec<_>>()
                .join(" | "),
            other => other.display(),
        }
    }
}

fn flatten_union(t: Type, out: &mut Vec<Type>) {
    match t {
        Type::Union(ts) => {
            for x in ts {
                flatten_union(x, out);
            }
        }
        other => out.push(other),
    }
}

fn type_rank(t: &Type) -> (u8, String) {
    let r = match t {
        Type::Any => 0,
        Type::Never => 1,
        Type::Nil => 2,
        Type::Bool => 3,
        Type::Int => 4,
        Type::Float => 5,
        Type::Str => 6,
        Type::Range => 7,
        Type::Array(_) => 8,
        Type::Map(_, _) => 9,
        Type::Fn(_) => 10,
        Type::Param(_) => 11,
        Type::Union(_) => 12,
    };
    (r, t.display())
}

/// Normalize a list of types into a union: flatten, drop `never`, collapse to
/// `any` if any member is `any`, dedupe, sort canonically and cap at
/// [`MAX_UNION`] (beyond that the union becomes `any`).
pub fn union_of(parts: Vec<Type>) -> Type {
    let mut flat = Vec::new();
    let mut had_never = false;
    for p in parts {
        if p == Type::Never {
            had_never = true;
        }
        flatten_union(p, &mut flat);
    }
    if flat.iter().any(|t| *t == Type::Any) {
        return Type::Any;
    }
    let kept_never = flat.iter().any(|t| *t == Type::Never);
    flat.retain(|t| *t != Type::Never);
    let mut dedup: Vec<Type> = Vec::new();
    for t in flat {
        if !dedup.iter().any(|x| x == &t) {
            dedup.push(t);
        }
    }
    if dedup.is_empty() {
        return if kept_never || had_never {
            Type::Never
        } else {
            Type::Never
        };
    }
    if dedup.len() > MAX_UNION {
        return Type::Any;
    }
    dedup.sort_by(|a, b| type_rank(a).cmp(&type_rank(b)));
    if dedup.len() == 1 {
        dedup.pop().unwrap()
    } else {
        Type::Union(dedup)
    }
}

/// Is `actual` assignable to `expected` under gradual consistency?
pub fn assignable(actual: &Type, expected: &Type) -> bool {
    if actual == expected {
        return true;
    }
    if *actual == Type::Any || *expected == Type::Any {
        return true;
    }
    if *actual == Type::Never {
        return true;
    }
    if let Type::Union(ts) = expected {
        return ts.iter().any(|t| assignable(actual, t));
    }
    if let Type::Union(ts) = actual {
        return ts.iter().all(|t| assignable(t, expected));
    }
    match (actual, expected) {
        (Type::Array(a), Type::Array(b)) => assignable(a, b) && assignable(b, a),
        (Type::Map(k1, v1), Type::Map(k2, v2)) => {
            assignable(k1, k2)
                && assignable(k2, k1)
                && assignable(v1, v2)
                && assignable(v2, v1)
        }
        (Type::Fn(a), Type::Fn(b)) => {
            if a.params.len() != b.params.len() {
                return false;
            }
            let params_ok = a
                .params
                .iter()
                .zip(b.params.iter())
                .all(|(pa, pb)| assignable(pb, pa));
            params_ok && assignable(&a.ret, &b.ret)
        }
        (Type::Param(a), Type::Param(b)) => a == b,
        _ => false,
    }
}

fn subst_type(t: &Type, subst: &HashMap<String, Type>) -> Type {
    match t {
        Type::Param(p) => subst.get(p).cloned().unwrap_or_else(|| t.clone()),
        Type::Array(e) => Type::Array(Box::new(subst_type(e, subst))),
        Type::Map(k, v) => Type::Map(
            Box::new(subst_type(k, subst)),
            Box::new(subst_type(v, subst)),
        ),
        Type::Fn(sig) => Type::Fn(FnSig {
            params: sig.params.iter().map(|p| subst_type(p, subst)).collect(),
            ret: Box::new(subst_type(&sig.ret, subst)),
            variadic: sig.variadic,
        }),
        Type::Union(ts) => union_of(ts.iter().map(|x| subst_type(x, subst)).collect()),
        other => other.clone(),
    }
}

/// Bind generic type parameters by unifying `formal` against `actual`.
/// Returns `Err(expected)` when a type parameter is bound inconsistently.
fn unify_param(
    formal: &Type,
    actual: &Type,
    subst: &mut HashMap<String, Type>,
) -> Result<(), Type> {
    if *actual == Type::Any {
        return Ok(());
    }
    match formal {
        Type::Param(name) => match subst.get(name) {
            None => {
                subst.insert(name.clone(), actual.clone());
                Ok(())
            }
            Some(prev) => {
                if assignable(actual, prev) {
                    Ok(())
                } else if assignable(prev, actual) {
                    subst.insert(name.clone(), actual.clone());
                    Ok(())
                } else {
                    Err(prev.clone())
                }
            }
        },
        Type::Array(fe) => match actual {
            Type::Array(ae) => unify_param(fe, ae, subst),
            _ => Ok(()),
        },
        Type::Map(fk, fv) => match actual {
            Type::Map(ak, av) => {
                unify_param(fk, ak, subst)?;
                unify_param(fv, av, subst)
            }
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

fn contains_param(t: &Type) -> bool {
    match t {
        Type::Param(_) => true,
        Type::Array(e) => contains_param(e),
        Type::Map(k, v) => contains_param(k) || contains_param(v),
        Type::Fn(sig) => sig.params.iter().any(contains_param) || contains_param(&sig.ret),
        Type::Union(ts) => ts.iter().any(contains_param),
        _ => false,
    }
}

#[derive(Clone, Debug)]
enum NarrowOp {
    Is(Type),
    Not(Type),
}

fn narrow_type(cur: &Type, op: &NarrowOp) -> Type {
    match op {
        NarrowOp::Is(target) => match cur {
            Type::Any => target.clone(),
            Type::Union(ts) => {
                if ts.iter().any(|t| assignable(t, target)) {
                    target.clone()
                } else {
                    cur.clone()
                }
            }
            _ => target.clone(),
        },
        NarrowOp::Not(excluded) => match cur {
            Type::Union(ts) => {
                let kept: Vec<Type> = ts.iter().filter(|t| *t != excluded).cloned().collect();
                if kept.is_empty() {
                    cur.clone()
                } else {
                    union_of(kept)
                }
            }
            other if other == excluded => Type::Never,
            other => other.clone(),
        },
    }
}

fn type_from_typename_str(s: &str) -> Option<Type> {
    match s {
        "nil" => Some(Type::Nil),
        "bool" => Some(Type::Bool),
        "int" => Some(Type::Int),
        "float" => Some(Type::Float),
        "string" => Some(Type::Str),
        "array" => Some(Type::Array(Box::new(Type::Any))),
        "map" => Some(Type::Map(Box::new(Type::Any), Box::new(Type::Any))),
        "range" => Some(Type::Range),
        _ => None,
    }
}

fn narrow_from_cond(cond: &Expr, positive: bool) -> Vec<(String, NarrowOp)> {
    match cond {
        Expr::Unary {
            op: UnOp::Not,
            expr,
            ..
        } => narrow_from_cond(expr, !positive),
        Expr::Binary {
            op: BinOp::And,
            left,
            right,
            ..
        } if positive => {
            let mut out = narrow_from_cond(left, true);
            out.extend(narrow_from_cond(right, true));
            out
        }
        Expr::Binary {
            op: BinOp::Or,
            left,
            right,
            ..
        } if !positive => {
            let mut out = narrow_from_cond(left, false);
            out.extend(narrow_from_cond(right, false));
            out
        }
        Expr::Binary {
            op: op @ (BinOp::Eq | BinOp::Ne),
            left,
            right,
            ..
        } => {
            let is_eq = (*op == BinOp::Eq) == positive;
            // x == nil / x != nil
            let nil_var = match (left.as_ref(), right.as_ref()) {
                (Expr::Var(n), Expr::Nil) | (Expr::Nil, Expr::Var(n)) => Some(n.as_str()),
                _ => None,
            };
            if let Some(name) = nil_var {
                let nop = if is_eq {
                    NarrowOp::Is(Type::Nil)
                } else {
                    NarrowOp::Not(Type::Nil)
                };
                return vec![(name.to_string(), nop)];
            }
            // type(x) == "int" / type(x) != "string"
            let type_check = match (left.as_ref(), right.as_ref()) {
                (
                    Expr::Call { callee, args, .. },
                    Expr::Str(tn),
                )
                | (
                    Expr::Str(tn),
                    Expr::Call { callee, args, .. },
                ) if matches!(callee.as_ref(), Expr::Var(fn_name) if fn_name == "type")
                    && args.len() == 1 =>
                {
                    if let (Expr::Var(var_name), Some(t)) =
                        (&args[0], type_from_typename_str(tn))
                    {
                        Some((var_name.clone(), t))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some((var_name, t)) = type_check {
                let nop = if is_eq {
                    NarrowOp::Is(t)
                } else {
                    NarrowOp::Not(t)
                };
                return vec![(var_name, nop)];
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Least upper bound used by inference. Any `any` absorbs; `never` is
/// neutral; containers join element-wise.
pub fn join(a: &Type, b: &Type) -> Type {
    if a == b {
        return a.clone();
    }
    if *a == Type::Never {
        return b.clone();
    }
    if *b == Type::Never {
        return a.clone();
    }
    if *a == Type::Any || *b == Type::Any {
        return Type::Any;
    }
    match (a, b) {
        (Type::Array(x), Type::Array(y)) => Type::Array(Box::new(join(x, y))),
        (Type::Map(k1, v1), Type::Map(k2, v2)) => {
            Type::Map(Box::new(join(k1, k2)), Box::new(join(v1, v2)))
        }
        (Type::Fn(x), Type::Fn(y)) if x.params.len() == y.params.len() => Type::Fn(FnSig {
            params: x
                .params
                .iter()
                .zip(y.params.iter())
                .map(|(p, q)| join(p, q))
                .collect(),
            ret: Box::new(join(&x.ret, &y.ret)),
            variadic: x.variadic || y.variadic,
        }),
        _ => union_of(vec![a.clone(), b.clone()]),
    }
}

// ---------------------------------------------------------------------------
// Checker state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Binding {
    ty: Type,
    hard: bool,
}

#[derive(Clone, Debug)]
struct FnInfo {
    type_params: Vec<String>,
    params: Vec<String>,
    param_types: Vec<Type>,
    param_hard: Vec<bool>,
    ret: Type,
    ret_hard: bool,
}

#[derive(Clone, Debug)]
struct RetCtx {
    #[allow(dead_code)]
    name: String,
    ret: Type,
    hard: bool,
}

struct Checker {
    mode: Mode,
    silent: u32,
    diags: Vec<Diagnostic>,
    file: Option<String>,
    globals: HashMap<String, Binding>,
    fn_infos: HashMap<String, FnInfo>,
    scopes: Vec<HashMap<String, Binding>>,
    rets: Vec<RetCtx>,
    ret_collect: Vec<Vec<Type>>,
    cur_line: usize,
}

fn stmt_line(s: &Stmt) -> usize {
    match s {
        Stmt::Let { line, .. } => *line,
        Stmt::Fn { line, .. } => *line,
        Stmt::If { line, .. } => *line,
        Stmt::While { line, .. } => *line,
        Stmt::DoWhile { line, .. } => *line,
        Stmt::For { line, .. } => *line,
        Stmt::Return { line, .. } => *line,
        Stmt::Break { line, .. } => *line,
        Stmt::Continue { line, .. } => *line,
        Stmt::Assign { line, .. } => *line,
        Stmt::ExprStmt { line, .. } => *line,
        Stmt::Throw { line, .. } => *line,
        Stmt::Try { line, .. } => *line,
        Stmt::Import { line, .. } => *line,
        Stmt::Block(_) => 0,
    }
}

fn is_native_name(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "len"
            | "push"
            | "pop"
            | "str"
            | "int"
            | "float"
            | "type"
            | "assert"
            | "range"
            | "filter"
            | "reduce"
            | "for_each"
    )
}

fn is_known_builtin(name: &str) -> bool {
    is_native_name(name) || crate::builtins::names().iter().any(|n| *n == name)
}

fn binop_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Pow => "**",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::BitAnd => "&",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::Coalesce => "??",
    }
}

fn literal_truthiness(e: &Expr) -> Option<bool> {
    match e {
        Expr::Bool(b) => Some(*b),
        Expr::Int(n) => Some(*n != 0),
        Expr::Float(f) => Some(*f != 0.0),
        Expr::Str(s) => Some(!s.is_empty()),
        Expr::Nil => Some(false),
        _ => None,
    }
}

impl Checker {
    fn new(mode: Mode, file: Option<String>) -> Checker {
        Checker {
            mode,
            silent: 0,
            diags: Vec::new(),
            file,
            globals: HashMap::new(),
            fn_infos: HashMap::new(),
            scopes: Vec::new(),
            rets: Vec::new(),
            ret_collect: Vec::new(),
            cur_line: 1,
        }
    }

    fn diag(&mut self, code: &'static str, line: usize, message: String) {
        if self.silent > 0 || self.diags.len() >= MAX_DIAGS {
            return;
        }
        // Gradual mode enforces annotations only. Diagnostics that depend on
        // inferred (soft) types or builtin signatures are strict-mode only.
        if self.mode != Mode::Strict
            && matches!(
                code,
                "E0803" | "E0804" | "E0805" | "E0806" | "E0807" | "E0808" | "E0809"
            )
        {
            return;
        }
        if self
            .diags
            .iter()
            .any(|d| d.code == code && d.line == line && d.message == message)
        {
            return;
        }
        self.diags.push(Diagnostic {
            code,
            severity: Severity::Error,
            line,
            col: 1,
            message,
            hint: code_hint(code),
            file: self.file.clone(),
        });
    }

    /// Emit a diagnostic only in strict mode (inference / builtin-signature
    /// based checks; gradual mode only enforces explicit annotations).
    fn soft_diag(&mut self, code: &'static str, line: usize, message: String) {
        if self.mode == Mode::Strict {
            self.diag(code, line, message);
        }
    }

    // ---- scopes ----------------------------------------------------------

    fn lookup(&self, name: &str) -> Option<Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    fn define(&mut self, name: &str, ty: Type, hard: bool) {
        let b = Binding { ty, hard };
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), b);
        } else {
            self.globals.insert(name.to_string(), b);
        }
    }

    fn update_binding(&mut self, name: &str, ty: Type) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(b) = scope.get_mut(name) {
                b.ty = ty;
                return;
            }
        }
        if let Some(b) = self.globals.get_mut(name) {
            b.ty = ty;
        }
    }

    // ---- collection pass -------------------------------------------------

    fn collect_top(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            if let Stmt::Let {
                name,
                hint,
                kind,
                ..
            } = s
            {
                match kind {
                    LetKind::Plain | LetKind::Const => {
                        let (ty, hard) = match hint {
                            Some(h) => (Type::from_hint(h), true),
                            None => (Type::Any, false),
                        };
                        self.globals.entry(name.clone()).or_insert(Binding { ty, hard });
                    }
                    _ => {}
                }
            }
        }
        self.collect_fns(stmts);
    }

    fn collect_fns(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.collect_fns_stmt(s);
        }
    }

    fn collect_fns_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Fn {
                name,
                params,
                body,
                hints,
                ..
            } => {
                if !self.fn_infos.contains_key(name) {
                    let mut param_types = Vec::with_capacity(params.len());
                    let mut param_hard = Vec::with_capacity(params.len());
                    for i in 0..params.len() {
                        match hints.params.get(i).and_then(|h| h.as_ref()) {
                            Some(h) => {
                                param_types.push(Type::from_hint_with_params(h, &hints.type_params));
                                param_hard.push(true);
                            }
                            None => {
                                param_types.push(Type::Any);
                                param_hard.push(false);
                            }
                        }
                    }
                    let (ret, ret_hard) = match &hints.ret {
                        Some(h) => (Type::from_hint_with_params(h, &hints.type_params), true),
                        None => (Type::Any, false),
                    };
                    self.fn_infos.insert(
                        name.clone(),
                        FnInfo {
                            type_params: hints.type_params.clone(),
                            params: params.clone(),
                            param_types,
                            param_hard,
                            ret,
                            ret_hard,
                        },
                    );
                }
                self.collect_fns(body);
            }
            Stmt::If { then, els, .. } => {
                self.collect_fns(then);
                if let Some(e) = els {
                    self.collect_fns(e);
                }
            }
            Stmt::While { body, .. } => self.collect_fns(body),
            Stmt::For { body, .. } => self.collect_fns(body),
            Stmt::Try {
                body, catch_body, ..
            } => {
                self.collect_fns(body);
                self.collect_fns(catch_body);
            }
            Stmt::Block(b) => self.collect_fns(b),
            _ => {}
        }
    }

    // ---- return inference pre-pass --------------------------------------

    fn infer_all_returns(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.infer_returns_stmt(s);
        }
    }

    fn infer_returns_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Fn { name, body, .. } => {
                self.infer_returns_stmt_list(body);
                let needs = self
                    .fn_infos
                    .get(name)
                    .map(|i| !i.ret_hard)
                    .unwrap_or(false);
                if needs {
                    let inferred = self.infer_fn_ret(name, body);
                    if let Some(info) = self.fn_infos.get_mut(name) {
                        info.ret = inferred;
                    }
                }
            }
            Stmt::If { then, els, .. } => {
                self.infer_returns_stmt_list(then);
                if let Some(e) = els {
                    self.infer_returns_stmt_list(e);
                }
            }
            Stmt::While { body, .. } => self.infer_returns_stmt_list(body),
            Stmt::For { body, .. } => self.infer_returns_stmt_list(body),
            Stmt::Try {
                body, catch_body, ..
            } => {
                self.infer_returns_stmt_list(body);
                self.infer_returns_stmt_list(catch_body);
            }
            Stmt::Block(b) => self.infer_returns_stmt_list(b),
            _ => {}
        }
    }

    fn infer_returns_stmt_list(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.infer_returns_stmt(s);
        }
    }

    fn infer_fn_ret(&mut self, name: &str, body: &[Stmt]) -> Type {
        self.silent += 1;
        let saved_scopes = std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let saved_rets = std::mem::replace(
            &mut self.rets,
            vec![RetCtx {
                name: name.to_string(),
                ret: Type::Any,
                hard: false,
            }],
        );
        let saved_col = std::mem::replace(&mut self.ret_collect, vec![Vec::new()]);
        // Params are `any` during inference so hints never block inference.
        let params = self
            .fn_infos
            .get(name)
            .map(|i| i.params.clone())
            .unwrap_or_default();
        for p in params {
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(p, Binding { ty: Type::Any, hard: false });
            }
        }
        let _ = self.check_stmts(body);
        let mut rets = self.ret_collect.pop().unwrap_or_default();
        if body_may_fall_through(body) {
            rets.push(Type::Nil);
        }
        let inferred = if rets.is_empty() {
            Type::Never
        } else {
            union_of(rets)
        };
        self.scopes = saved_scopes;
        self.rets = saved_rets;
        self.ret_collect = saved_col;
        self.silent -= 1;
        inferred
    }

    // ---- statements ------------------------------------------------------

    fn check_toplevel(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.cur_line = stmt_line(s);
            match s {
                Stmt::ExprStmt { expr, .. } => {
                    let _ = self.infer_expr(expr);
                }
                _ => self.check_stmt(s),
            }
        }
    }

    /// Check a list of statements; returns the type of a trailing
    /// `ExprStmt` (the block's value), or `nil`.
    fn apply_narrows(&mut self, facts: &[(String, NarrowOp)]) -> Vec<(String, usize, Binding)> {
        let mut saved = Vec::new();
        for (name, op) in facts {
            if let Some(idx) = self.scopes.iter().rposition(|sc| sc.contains_key(name)) {
                let prev = self.scopes[idx][name].clone();
                let next_ty = narrow_type(&prev.ty, op);
                saved.push((name.clone(), idx, prev.clone()));
                self.scopes[idx].insert(
                    name.clone(),
                    Binding {
                        ty: next_ty,
                        hard: prev.hard,
                    },
                );
            } else if let Some(prev) = self.globals.get(name).cloned() {
                let next_ty = narrow_type(&prev.ty, op);
                saved.push((name.clone(), usize::MAX, prev.clone()));
                self.globals.insert(
                    name.clone(),
                    Binding {
                        ty: next_ty,
                        hard: prev.hard,
                    },
                );
            }
        }
        saved
    }

    fn restore_narrows(&mut self, saved: Vec<(String, usize, Binding)>) {
        for (name, idx, prev) in saved.into_iter().rev() {
            if idx == usize::MAX {
                self.globals.insert(name, prev);
            } else if let Some(sc) = self.scopes.get_mut(idx) {
                sc.insert(name, prev);
            }
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) -> Type {
        let mut last = Type::Nil;
        let mut early_saved: Vec<(String, usize, Binding)> = Vec::new();
        let n = stmts.len();
        for (i, s) in stmts.iter().enumerate() {
            self.cur_line = stmt_line(s);
            match s {
                Stmt::ExprStmt { expr, .. } => {
                    let t = self.infer_expr(expr);
                    if i + 1 == n {
                        last = t;
                    }
                }
                Stmt::If { cond, then, els, .. } => {
                    self.check_stmt(s);
                    // Early-return / throw narrowing for the rest of this block.
                    if els.is_none() && !body_may_fall_through(then) {
                        let facts = narrow_from_cond(cond, false);
                        early_saved.extend(self.apply_narrows(&facts));
                    } else if let Some(e) = els {
                        if !body_may_fall_through(e) && body_may_fall_through(then) {
                            let facts = narrow_from_cond(cond, true);
                            early_saved.extend(self.apply_narrows(&facts));
                        }
                    }
                }
                _ => self.check_stmt(s),
            }
        }
        self.restore_narrows(early_saved);
        last
    }

    fn check_block(&mut self, stmts: &[Stmt]) -> Type {
        self.scopes.push(HashMap::new());
        let t = self.check_stmts(stmts);
        self.scopes.pop();
        t
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let {
                name,
                init,
                line,
                kind,
                hint,
            } => {
                let init_ty = self.infer_expr(init);
                let hint_ty = hint.as_ref().map(Type::from_hint);
                if let Some(ht) = &hint_ty {
                    if !assignable(&init_ty, ht) {
                        self.diag(
                            "E0800",
                            *line,
                            format!(
                                "type mismatch: expected {}, found {}",
                                ht.short(),
                                init_ty.short()
                            ),
                        );
                    }
                }
                match kind {
                    LetKind::Plain | LetKind::Const => {
                        let ty = hint_ty.clone().unwrap_or(init_ty);
                        self.define(name, ty, hint_ty.is_some());
                    }
                    LetKind::Array(pl) => {
                        let (elem, hard) = match &hint_ty {
                            Some(Type::Array(t)) => ((**t).clone(), true),
                            _ => (Type::Any, false),
                        };
                        let names: Vec<String> = pl.iter().cloned().collect();
                        for n in names {
                            self.define(&n, elem.clone(), hard);
                        }
                    }
                    LetKind::Map(pl) => {
                        let (val, hard) = match &hint_ty {
                            Some(Type::Map(_, v)) => ((**v).clone(), true),
                            _ => (Type::Any, false),
                        };
                        let names: Vec<String> = pl.iter().cloned().collect();
                        for n in names {
                            self.define(&n, val.clone(), hard);
                        }
                    }
                }
            }
            Stmt::Fn {
                name,
                params,
                body,
                line,
                ..
            } => {
                self.check_fn_body(name, params, body, *line);
            }
            Stmt::If {
                cond,
                then,
                els,
                ..
            } => {
                let _ = self.infer_expr(cond);
                let then_facts = narrow_from_cond(cond, true);
                let saved_then = self.apply_narrows(&then_facts);
                self.check_block(then);
                self.restore_narrows(saved_then);
                if let Some(e) = els {
                    let else_facts = narrow_from_cond(cond, false);
                    let saved_else = self.apply_narrows(&else_facts);
                    self.check_block(e);
                    self.restore_narrows(saved_else);
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                let _ = self.infer_expr(cond);
                self.check_block(body);
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                line,
                ..
            } => {
                let it_ty = self.infer_expr(iter);
                let elem = self.iter_elem(&it_ty, *line);
                self.scopes.push(HashMap::new());
                if let Some(ix) = index {
                    self.define(ix, Type::Int, false);
                }
                self.define(var, elem, false);
                let _ = self.check_stmts(body);
                self.scopes.pop();
            }
            Stmt::Return { value, line } => {
                let ty = match value {
                    Some(e) => self.infer_expr(e),
                    None => Type::Nil,
                };
                if let Some(ctx) = self.rets.last().cloned() {
                    if ctx.hard {
                        if !assignable(&ty, &ctx.ret) {
                            self.diag(
                                "E0802",
                                *line,
                                format!(
                                    "return type mismatch: expected {}, found {}",
                                    ctx.ret.short(),
                                    ty.short()
                                ),
                            );
                        }
                    } else if let Some(col) = self.ret_collect.last_mut() {
                        col.push(ty);
                    }
                }
            }
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Assign {
                target,
                op,
                value,
                line,
            } => {
                self.check_assign(target, *op, value, *line);
            }
            Stmt::ExprStmt { expr, .. } => {
                let _ = self.infer_expr(expr);
            }
            Stmt::Throw { value, .. } => {
                let _ = self.infer_expr(value);
            }
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                ..
            } => {
                self.check_block(body);
                self.scopes.push(HashMap::new());
                self.define(catch_name, Type::Str, false);
                let _ = self.check_stmts(catch_body);
                self.scopes.pop();
                if let Some(f) = finally_body {
                    self.check_block(f);
                }
            }
            Stmt::Block(b) => {
                self.check_block(b);
            }
            Stmt::Import { .. } => {}
        }
    }

    fn check_fn_body(&mut self, name: &str, params: &[String], body: &[Stmt], line: usize) {
        let info = match self.fn_infos.get(name).cloned() {
            Some(i) => i,
            None => {
                // Should not happen (collect walks nested fns), but stay safe.
                FnInfo {
                    type_params: Vec::new(),
                    params: params.to_vec(),
                    param_types: vec![Type::Any; params.len()],
                    param_hard: vec![false; params.len()],
                    ret: Type::Any,
                    ret_hard: false,
                }
            }
        };
        if self.mode == Mode::Strict {
            for (i, p) in params.iter().enumerate() {
                if !info.param_hard.get(i).copied().unwrap_or(false) {
                    self.diag(
                        "E0810",
                        line,
                        format!(
                            "missing type annotation for parameter '{}' of '{}'",
                            p, name
                        ),
                    );
                }
            }
            if !info.ret_hard {
                self.diag(
                    "E0810",
                    line,
                    format!("missing type annotation for return type of '{}'", name),
                );
            }
        }
        let mut scope = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            let ty = info
                .param_types
                .get(i)
                .cloned()
                .unwrap_or(Type::Any);
            let hard = info.param_hard.get(i).copied().unwrap_or(false);
            scope.insert(p.clone(), Binding { ty, hard });
        }
        let saved_scopes = std::mem::replace(&mut self.scopes, vec![scope]);
        let saved_rets = std::mem::replace(
            &mut self.rets,
            vec![RetCtx {
                name: name.to_string(),
                ret: info.ret.clone(),
                hard: info.ret_hard,
            }],
        );
        let saved_col = std::mem::replace(&mut self.ret_collect, vec![Vec::new()]);
        let _ = self.check_stmts(body);
        if info.ret_hard && body_may_fall_through(body) && !is_nil_type(&info.ret) {
            self.diag(
                "E0802",
                line,
                format!(
                    "function '{}' can complete without returning {}",
                    name,
                    info.ret.short()
                ),
            );
        }
        self.scopes = saved_scopes;
        self.rets = saved_rets;
        self.ret_collect = saved_col;
    }

    fn check_assign(&mut self, target: &AssignTarget, op: AssignOp, value: &Expr, line: usize) {
        match target {
            AssignTarget::Var(name) => {
                let vt = self.infer_expr(value);
                let resolved: Option<(Type, bool)> = match op {
                    AssignOp::Set => Some((vt, false)),
                    _ => {
                        let old = self.lookup(name).map(|b| b.ty).unwrap_or(Type::Any);
                        let bop = assign_to_binop(op);
                        let pow_ok = matches!(value, Expr::Int(n) if *n >= 0);
                        let res = self.bin_ty(bop, &old, &vt, pow_ok, line);
                        Some((res, false))
                    }
                };
                let (result_ty, _) = resolved.unwrap();
                if let Some(b) = self.lookup(name) {
                    if b.hard {
                        if !assignable(&result_ty, &b.ty) {
                            self.diag(
                                "E0800",
                                line,
                                format!(
                                    "cannot assign value of type {} to '{}': expected {}",
                                    result_ty.short(),
                                    name,
                                    b.ty.short()
                                ),
                            );
                        }
                    } else {
                        if self.mode == Mode::Strict && !assignable(&result_ty, &b.ty) {
                            self.diag(
                                "E0811",
                                line,
                                format!(
                                    "type mismatch: '{}' inferred as {}, found {}",
                                    name,
                                    b.ty.short(),
                                    result_ty.short()
                                ),
                            );
                        }
                        let widened = join(&b.ty, &result_ty);
                        self.update_binding(name, widened);
                    }
                }
            }
            AssignTarget::Index { target, index } => {
                let tt = self.infer_expr(target);
                let it = self.infer_expr(index);
                let elem = self.index_ty(&tt, &it, index, line);
                let vt = self.infer_expr(value);
                if op != AssignOp::Set {
                    let bop = assign_to_binop(op);
                    let pow_ok = matches!(value, Expr::Int(n) if *n >= 0);
                    let _ = self.bin_ty(bop, &elem, &vt, pow_ok, line);
                }
            }
        }
    }

    // ---- expressions -----------------------------------------------------

    fn var_type(&mut self, name: &str, line: usize) -> Type {
        if let Some(b) = self.lookup(name) {
            return b.ty;
        }
        if let Some(info) = self.fn_infos.get(name) {
            return Type::Fn(FnSig {
                params: info.param_types.clone(),
                ret: Box::new(info.ret.clone()),
                variadic: false,
            });
        }
        if is_known_builtin(name) {
            return Type::Any;
        }
        if self.mode == Mode::Strict {
            self.diag("E0812", line, format!("undefined variable '{}' (not declared)", name));
        }
        Type::Any
    }

    fn infer_expr(&mut self, e: &Expr) -> Type {
        match e {
            Expr::Int(_) => Type::Int,
            Expr::Float(_) => Type::Float,
            Expr::Str(_) => Type::Str,
            Expr::Bool(_) => Type::Bool,
            Expr::Nil => Type::Nil,
            Expr::Var(name) => { let ln = self.cur_line; self.var_type(name, ln) }
            Expr::Unary { op, expr, line } => {
                self.cur_line = *line;
                let t = self.infer_expr(expr);
                self.unary_ty(*op, &t, *line)
            }
            Expr::Binary {
                op,
                left,
                right,
                line,
            } => {
                self.cur_line = *line;
                let l = self.infer_expr(left);
                let r = self.infer_expr(right);
                let pow_ok = matches!(op, BinOp::Pow)
                    && matches!(right.as_ref(), Expr::Int(n) if *n >= 0);
                if matches!(op, BinOp::Coalesce) {
                    return if l == Type::Nil { r } else { join(&l, &r) };
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    let lt = literal_truthiness(left);
                    return self.and_or_ty(*op, lt, &r);
                }
                self.bin_ty(*op, &l, &r, pow_ok, *line)
            }
            Expr::Call { callee, args, line } => self.call_expr(callee, args, *line),
            Expr::MethodCall {
                target,
                method,
                args,
                line,
            } => {
                self.cur_line = *line;
                let target_ty = self.infer_expr(target);
                let mut arg_tys = Vec::with_capacity(args.len() + 1);
                arg_tys.push(target_ty.clone());
                for a in args {
                    arg_tys.push(self.infer_expr(a));
                }
                // Maps may carry callable fields shadowing UFCS names; treat map/any receivers flexibly.
                if matches!(target_ty, Type::Any | Type::Map(..)) {
                    return Type::Any;
                }
                if let Some(info) = self.fn_infos.get(method.as_str()).cloned() {
                    return self.call_user_fn_tys(method, &info, &arg_tys, *line);
                }
                if let Some(sig) = builtin_types::signature(method) {
                    return self.builtin_call_tys(method, &sig, &arg_tys, *line);
                }
                if self.mode == Mode::Strict && !is_known_builtin(method) && self.lookup(method).is_none() {
                    self.diag("E0812", *line, format!("undefined variable '{}' (not declared)", method));
                }
                Type::Any
            }
            Expr::OptIndex { target, index, .. } => {
                let t = self.infer_expr(target);
                let _ = self.infer_expr(index);
                match t {
                    Type::Nil => Type::Nil,
                    _ => Type::Any,
                }
            }
            Expr::Index {
                target,
                index,
                line,
            } => {
                self.cur_line = *line;
                let tt = self.infer_expr(target);
                let it = self.infer_expr(index);
                self.index_ty(&tt, &it, index, *line)
            }
            Expr::Array(items) => {
                let mut ts = Vec::with_capacity(items.len());
                for it in items {
                    ts.push(self.infer_expr(it));
                }
                let elem = if ts.is_empty() {
                    Type::Any
                } else {
                    union_of(ts)
                };
                Type::Array(Box::new(elem))
            }
            Expr::MapLit(pairs, _) => {
                let mut ks = Vec::with_capacity(pairs.len());
                let mut vs = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    ks.push(self.infer_expr(k));
                    vs.push(self.infer_expr(v));
                }
                let kt = if ks.is_empty() { Type::Any } else { union_of(ks) };
                let vt = if vs.is_empty() { Type::Any } else { union_of(vs) };
                Type::Map(Box::new(kt), Box::new(vt))
            }
            Expr::Range(a, b) => {
                let _ = self.infer_expr(a);
                let _ = self.infer_expr(b);
                Type::Range
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                let _ = self.infer_expr(cond);
                let a = self.infer_expr(then_expr);
                let b = self.infer_expr(else_expr);
                join(&a, &b)
            }
            Expr::FnLit { params, body, .. } => self.lambda_ty(params, body),
            Expr::Match {
                scrutinee,
                arms,
                line,
            } => self.match_ty(scrutinee, arms, *line),
        }
    }

    fn lambda_ty(&mut self, params: &[String], body: &[Stmt]) -> Type {
        self.scopes.push(HashMap::new());
        if let Some(scope) = self.scopes.last_mut() {
            for p in params {
                scope.insert(p.clone(), Binding { ty: Type::Any, hard: false });
            }
        }
        self.rets.push(RetCtx {
            name: "<lambda>".to_string(),
            ret: Type::Any,
            hard: false,
        });
        self.ret_collect.push(Vec::new());
        let tail = self.check_stmts(body);
        let mut rets = self.ret_collect.pop().unwrap_or_default();
        if matches!(body.last(), Some(Stmt::ExprStmt { .. })) {
            rets.push(tail);
        } else if body_may_fall_through(body) {
            rets.push(Type::Nil);
        }
        self.rets.pop();
        self.scopes.pop();
        let ret = if rets.is_empty() {
            Type::Any
        } else {
            union_of(rets)
        };
        Type::Fn(FnSig {
            params: vec![Type::Any; params.len()],
            ret: Box::new(ret),
            variadic: false,
        })
    }

    fn match_ty(&mut self, scrutinee: &Expr, arms: &[MatchArm], _line: usize) -> Type {
        let st = self.infer_expr(scrutinee);
        let mut results: Vec<Type> = Vec::new();
        for arm in arms {
            self.scopes.push(HashMap::new());
            let names = arm.binding_names().unwrap_or_default();
            for n in names {
                self.define(&n, st.clone(), false);
            }
            if let Some(g) = &arm.guard {
                let _ = self.infer_expr(g);
            }
            if let Some(block) = &arm.block {
                let _ = self.check_block(block);
            }
            let bt = self.infer_expr(&arm.body);
            results.push(bt);
            self.scopes.pop();
        }
        if results.is_empty() {
            Type::Never
        } else {
            let mut acc = results[0].clone();
            for t in &results[1..] {
                acc = join(&acc, t);
            }
            acc
        }
    }

    fn call_expr(&mut self, callee: &Expr, args: &[Expr], line: usize) -> Type {
        self.cur_line = line;
        if let Expr::Var(name) = callee {
            let shadowed = self.lookup(name).is_some();
            if !shadowed && !self.fn_infos.contains_key(name.as_str()) {
                if let Some(t) = self.try_hof(name, args, line) {
                    return t;
                }
            }
            if let Some(info) = self.fn_infos.get(name.as_str()).cloned() {
                return self.call_user_fn(name, &info, args, line);
            }
            if let Some(b) = self.lookup(name) {
                let ty = b.ty;
                return self.call_value(&ty, name, args, line);
            }
            if let Some(sig) = builtin_types::signature(name) {
                return self.builtin_call(name, &sig, args, line);
            }
            // Unknown / permissive builtin: infer args, return any.
            for a in args {
                let _ = self.infer_expr(a);
            }
            if self.mode == Mode::Strict && !is_known_builtin(name) {
                self.diag("E0812", line, format!("undefined variable '{}' (not declared)", name));
            }
            return Type::Any;
        }
        let ct = self.infer_expr(callee);
        self.call_value(&ct, "<expr>", args, line)
    }

    fn call_user_fn(&mut self, name: &str, info: &FnInfo, args: &[Expr], line: usize) -> Type {
        let arg_tys: Vec<Type> = args.iter().map(|a| self.infer_expr(a)).collect();
        self.call_user_fn_tys(name, info, &arg_tys, line)
    }

    fn call_user_fn_tys(&mut self, name: &str, info: &FnInfo, arg_tys: &[Type], line: usize) -> Type {
        if arg_tys.len() != info.params.len() {
            self.soft_diag(
                "E0805",
                line,
                format!(
                    "'{}' expects {} argument(s) but got {}",
                    name,
                    info.params.len(),
                    arg_tys.len()
                ),
            );
        }
        let mut subst: HashMap<String, Type> = HashMap::new();
        for (i, at) in arg_tys.iter().enumerate() {
            if let Some(pt) = info.param_types.get(i) {
                if !info.type_params.is_empty() && contains_param(pt) {
                    if let Err(prev) = unify_param(pt, at, &mut subst) {
                        self.diag(
                            "E0801",
                            line,
                            format!(
                                "argument {} of '{}' expects {}, found {}",
                                i + 1,
                                name,
                                subst_type(pt, &subst).short(),
                                at.short()
                            ),
                        );
                        let _ = prev;
                    }
                    continue;
                }
                if info.param_hard.get(i).copied().unwrap_or(false) && !assignable(at, pt) {
                    self.diag(
                        "E0801",
                        line,
                        format!(
                            "argument {} of '{}' expects {}, found {}",
                            i + 1,
                            name,
                            pt.short(),
                            at.short()
                        ),
                    );
                }
            }
        }
        if info.type_params.is_empty() {
            info.ret.clone()
        } else {
            subst_type(&info.ret, &subst)
        }
    }

    fn call_value(&mut self, ty: &Type, label: &str, args: &[Expr], line: usize) -> Type {
        let arg_tys: Vec<Type> = args.iter().map(|a| self.infer_expr(a)).collect();
        match ty {
            Type::Any => Type::Any,
            Type::Fn(sig) => {
                if !sig.variadic && sig.params.len() != arg_tys.len() {
                    self.soft_diag(
                        "E0805",
                        line,
                        format!(
                            "'{}' expects {} argument(s) but got {}",
                            label,
                            sig.params.len(),
                            arg_tys.len()
                        ),
                    );
                }
                for (i, at) in arg_tys.iter().enumerate() {
                    if let Some(pt) = sig.params.get(i) {
                        if *pt != Type::Any && !assignable(at, pt) {
                            self.soft_diag(
                                "E0801",
                                line,
                                format!(
                                    "argument {} of '{}' expects {}, found {}",
                                    i + 1,
                                    label,
                                    pt.short(),
                                    at.short()
                                ),
                            );
                        }
                    }
                }
                (*sig.ret).clone()
            }
            Type::Union(ts) => {
                if ts.iter().any(|t| matches!(t, Type::Fn(_))) {
                    let mut out = Vec::new();
                    for t in ts {
                        if let Type::Fn(sig) = t {
                            out.push((*sig.ret).clone());
                        }
                    }
                    if out.is_empty() {
                        Type::Any
                    } else {
                        let mut acc = out.remove(0);
                        for x in out {
                            acc = join(&acc, &x);
                        }
                        acc
                    }
                } else {
                    self.diag(
                        "E0806",
                        line,
                        format!("value of type {} is not callable", ty.short()),
                    );
                    Type::Any
                }
            }
            _ => {
                self.diag(
                    "E0806",
                    line,
                    format!("value of type {} is not callable", ty.short()),
                );
                Type::Any
            }
        }
    }

    fn try_hof(&mut self, name: &str, args: &[Expr], line: usize) -> Option<Type> {
        let kind: u8 = match name {
            "map" if args.len() == 2 => 0,
            "filter" if args.len() == 2 => 1,
            "for_each" if args.len() == 2 => 2,
            "reduce" if args.len() == 2 || args.len() == 3 => 3,
            _ => return None,
        };
        let iter_ty = self.infer_expr(&args[0]);
        let elem = self.iter_elem(&iter_ty, line);
        // `reduce(iter, f)` and `reduce(iter, init, f)`.
        let (cb_idx, init_ty) = if kind == 3 && args.len() == 3 {
            (2usize, Some(self.infer_expr(&args[1])))
        } else {
            (1usize, None)
        };
        let cb_ty = self.infer_expr(&args[cb_idx]);
        if !cb_ty.is_callable() {
            self.diag(
                "E0806",
                line,
                format!("value of type {} is not callable", cb_ty.short()),
            );
        }
        let cb_ret = match &cb_ty {
            Type::Fn(sig) => Some((*sig.ret).clone()),
            Type::Union(ts) => ts.iter().find_map(|t| match t {
                Type::Fn(sig) => Some((*sig.ret).clone()),
                _ => None,
            }),
            _ => None,
        };
        Some(match kind {
            0 => Type::Array(Box::new(cb_ret.unwrap_or(Type::Any))),
            1 => Type::Array(Box::new(elem)),
            2 => Type::Nil,
            _ => cb_ret.or(init_ty).unwrap_or(Type::Any),
        })
    }

    fn builtin_call(
        &mut self,
        name: &str,
        sig: &BuiltinSig,
        args: &[Expr],
        line: usize,
    ) -> Type {
        let arg_tys: Vec<Type> = args.iter().map(|a| self.infer_expr(a)).collect();
        self.builtin_call_tys(name, sig, &arg_tys, line)
    }

    fn builtin_call_tys(
        &mut self,
        name: &str,
        sig: &BuiltinSig,
        arg_tys: &[Type],
        line: usize,
    ) -> Type {
        let n = arg_tys.len();
        let too_few = n < sig.min;
        let too_many = sig.max.map(|m| n > m).unwrap_or(false);
        if too_few || too_many {
            let expect = match sig.max {
                Some(m) if m == sig.min => format!("{}", sig.min),
                Some(m) => format!("{} to {}", sig.min, m),
                None => format!("at least {}", sig.min),
            };
            self.soft_diag(
                "E0805",
                line,
                format!("'{}' expects {} argument(s) but got {}", name, expect, n),
            );
        }
        for (i, at) in arg_tys.iter().enumerate() {
            let ps = match sig.params.get(i) {
                Some(p) => p,
                None => {
                    if sig.params.is_empty() {
                        &PS::Any
                    } else {
                        sig.params.last().unwrap()
                    }
                }
            };
            let expected: Option<String> = match ps {
                PS::Any => None,
                PS::Fixed(ft) => {
                    if !assignable(at, ft) {
                        Some(ft.short())
                    } else {
                        None
                    }
                }
                PS::Num => {
                    if *at != Type::Any && !at.is_numeric() {
                        Some("number".to_string())
                    } else {
                        None
                    }
                }
                PS::Arr => {
                    if !matches!(at, Type::Array(_) | Type::Any) {
                        Some("array".to_string())
                    } else {
                        None
                    }
                }
                PS::Map => {
                    if !matches!(at, Type::Map(_, _) | Type::Any) {
                        Some("map".to_string())
                    } else {
                        None
                    }
                }
                PS::Fn => {
                    if !at.is_callable() {
                        Some("function".to_string())
                    } else {
                        None
                    }
                }
                PS::ElemOf(idx) => {
                    if let Some(container) = arg_tys.get(*idx) {
                        if let Type::Array(e) = container {
                            if !assignable(at, e) {
                                Some(e.short())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                PS::SameAs(idx) => {
                    if let Some(other) = arg_tys.get(*idx) {
                        if *other != Type::Any && !assignable(at, other) {
                            Some(other.short())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            };
            if let Some(exp) = expected {
                self.soft_diag(
                    "E0801",
                    line,
                    format!(
                        "argument {} of '{}' expects {}, found {}",
                        i + 1,
                        name,
                        exp,
                        at.short()
                    ),
                );
            }
        }
        match &sig.ret {
            RS::Any => Type::Any,
            RS::Fixed(t) => t.clone(),
            RS::SameAs(i) => arg_tys.get(*i).cloned().unwrap_or(Type::Any),
            RS::ElemOf(i) => match arg_tys.get(*i) {
                Some(Type::Array(e)) => (**e).clone(),
                _ => Type::Any,
            },
            RS::ArrayOf(i) => Type::Array(Box::new(
                arg_tys.get(*i).cloned().unwrap_or(Type::Any),
            )),
            RS::ValueOf(i) => match arg_tys.get(*i) {
                Some(Type::Map(_, v)) => (**v).clone(),
                _ => Type::Any,
            },
            RS::NumSame(i) => match arg_tys.get(*i) {
                Some(t) if t.is_numeric() => t.clone(),
                _ => Type::Any,
            },
            RS::MapAny => Type::Map(Box::new(Type::Any), Box::new(Type::Any)),
        }
    }

    fn iter_elem(&mut self, t: &Type, line: usize) -> Type {
        match t {
            Type::Any => Type::Any,
            Type::Array(e) => (**e).clone(),
            Type::Str => Type::Str,
            Type::Range => Type::Int,
            Type::Map(k, _) => (**k).clone(),
            Type::Union(ts) => {
                let mut out = Vec::new();
                for x in ts {
                    out.push(self.iter_elem(x, line));
                }
                union_of(out)
            }
            other => {
                self.diag(
                    "E0807",
                    line,
                    format!("cannot iterate over value of type {}", other.short()),
                );
                Type::Any
            }
        }
    }

    fn index_ty(&mut self, t: &Type, i: &Type, index_expr: &Expr, line: usize) -> Type {
        match t {
            Type::Any => Type::Any,
            Type::Array(e) => {
                if *i != Type::Any && *i != Type::Int {
                    self.diag(
                        "E0803",
                        line,
                        format!("cannot index {} with {}", t.short(), i.short()),
                    );
                }
                (**e).clone()
            }
            Type::Str => {
                if *i != Type::Any && *i != Type::Int {
                    self.diag(
                        "E0803",
                        line,
                        format!("cannot index {} with {}", t.short(), i.short()),
                    );
                }
                Type::Str
            }
            Type::Range => {
                if *i != Type::Any && *i != Type::Int {
                    self.diag(
                        "E0803",
                        line,
                        format!("cannot index {} with {}", t.short(), i.short()),
                    );
                }
                Type::Int
            }
            Type::Map(k, v) => {
                if **k != Type::Any && !assignable(i, k) {
                    self.diag(
                        "E0809",
                        line,
                        format!(
                            "map key type mismatch: expected {}, found {}",
                            k.short(),
                            i.short()
                        ),
                    );
                }
                (**v).clone()
            }
            Type::Union(_) => Type::Any,
            other => {
                if let Expr::Str(f) = index_expr {
                    self.diag(
                        "E0808",
                        line,
                        format!(
                            "cannot access field '{}' on value of type {}",
                            f,
                            other.short()
                        ),
                    );
                } else {
                    self.diag(
                        "E0804",
                        line,
                        format!("cannot index value of type {}", other.short()),
                    );
                }
                Type::Any
            }
        }
    }

    fn unary_ty(&mut self, op: UnOp, t: &Type, line: usize) -> Type {
        match op {
            UnOp::Neg => match t {
                Type::Int => Type::Int,
                Type::Float => Type::Float,
                Type::Any => Type::Any,
                Type::Union(ts) if t.is_numeric() => union_of(ts.clone()),
                other => {
                    self.diag(
                        "E0803",
                        line,
                        format!("unary operator '-' cannot be applied to {}", other.short()),
                    );
                    Type::Any
                }
            },
            UnOp::Not => Type::Bool,
            UnOp::BitNot => match t {
                Type::Int => Type::Int,
                Type::Any => Type::Any,
                other => {
                    self.diag(
                        "E0803",
                        line,
                        format!("unary operator '~' cannot be applied to {}", other.short()),
                    );
                    Type::Any
                }
            },
        }
    }

    fn and_or_ty(&mut self, op: BinOp, left_lit: Option<bool>, r: &Type) -> Type {
        match (op, left_lit) {
            (BinOp::And, Some(true)) | (BinOp::Or, Some(false)) => r.clone(),
            (BinOp::And, Some(false)) | (BinOp::Or, Some(true)) => Type::Bool,
            _ => join(&Type::Bool, r),
        }
    }

    fn bin_ty(&mut self, op: BinOp, l: &Type, r: &Type, pow_nonneg: bool, line: usize) -> Type {
        let any_side = *l == Type::Any || *r == Type::Any;
        let bad = |this: &mut Checker| {
            this.diag(
                "E0803",
                line,
                format!(
                    "operator '{}' cannot be applied to {} and {}",
                    binop_symbol(op),
                    l.short(),
                    r.short()
                ),
            );
            Type::Any
        };
        match op {
            BinOp::Add => {
                if *l == Type::Str || *r == Type::Str {
                    Type::Str
                } else if any_side {
                    Type::Any
                } else if l.is_numeric() && r.is_numeric() {
                    numeric_result(l, r)
                } else {
                    bad(self)
                }
            }
            BinOp::Sub | BinOp::Mul | BinOp::Div => {
                if any_side {
                    Type::Any
                } else if l.is_numeric() && r.is_numeric() {
                    numeric_result(l, r)
                } else {
                    bad(self)
                }
            }
            BinOp::Mod => {
                if any_side {
                    Type::Any
                } else if *l == Type::Int && *r == Type::Int {
                    Type::Int
                } else if l.is_numeric() && r.is_numeric() {
                    Type::Float
                } else {
                    bad(self)
                }
            }
            BinOp::Coalesce => join(l, r),
            BinOp::Pow => {
                if any_side {
                    Type::Any
                } else if l.is_numeric() && r.is_numeric() {
                    if *l == Type::Float || *r == Type::Float {
                        Type::Float
                    } else if *l == Type::Int && *r == Type::Int {
                        if pow_nonneg {
                            Type::Int
                        } else {
                            union_of(vec![Type::Int, Type::Float])
                        }
                    } else {
                        union_of(vec![Type::Int, Type::Float])
                    }
                } else {
                    bad(self)
                }
            }
            BinOp::BitOr | BinOp::BitXor | BinOp::BitAnd | BinOp::Shl | BinOp::Shr => {
                if any_side {
                    Type::Any
                } else if *l == Type::Int && *r == Type::Int {
                    Type::Int
                } else {
                    bad(self)
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if any_side {
                    Type::Bool
                } else if (l.is_numeric() && r.is_numeric())
                    || (*l == Type::Str && *r == Type::Str)
                {
                    Type::Bool
                } else {
                    bad(self)
                }
            }
            BinOp::Eq | BinOp::Ne => Type::Bool,
            BinOp::And | BinOp::Or => join(&Type::Bool, r),
        }
    }
}

fn numeric_result(l: &Type, r: &Type) -> Type {
    if *l == Type::Float || *r == Type::Float {
        Type::Float
    } else if *l == Type::Int && *r == Type::Int {
        Type::Int
    } else {
        union_of(vec![Type::Int, Type::Float])
    }
}

fn is_nil_type(t: &Type) -> bool {
    *t == Type::Nil
}

fn assign_to_binop(op: AssignOp) -> BinOp {
    match op {
        AssignOp::Set => BinOp::Add, // unused for Set
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::Pow => BinOp::Pow,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
    }
}

/// Does control possibly reach the end of the block?
fn body_may_fall_through(body: &[Stmt]) -> bool {
    match body.last() {
        None => true,
        Some(s) => stmt_may_fall_through(s),
    }
}

fn stmt_may_fall_through(s: &Stmt) -> bool {
    match s {
        Stmt::Return { .. } | Stmt::Throw { .. } => false,
        Stmt::If { then, els, .. } => {
            let t = body_may_fall_through(then);
            match els {
                Some(e) => t || body_may_fall_through(e),
                None => true,
            }
        }
        Stmt::Block(b) => body_may_fall_through(b),
        Stmt::Try { body, catch_body, finally_body, .. } => {
            if let Some(f) = finally_body {
                if !body_may_fall_through(f) {
                    return false;
                }
            }
            body_may_fall_through(body) || body_may_fall_through(catch_body)
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Non-fatal warnings (W08xx)
// ---------------------------------------------------------------------------

struct WarnFrame {
    is_closure: bool,
    is_fn_decl: bool,
    in_fn: bool,
    scopes: Vec<std::collections::HashSet<String>>,
}

struct WarnWalker {
    file: Option<String>,
    frames: Vec<WarnFrame>,
    diags: Vec<Diagnostic>,
}

impl WarnWalker {
    fn new(file: Option<String>) -> Self {
        Self {
            file,
            frames: vec![WarnFrame {
                is_closure: false,
                is_fn_decl: false,
                in_fn: false,
                scopes: vec![std::collections::HashSet::new()],
            }],
            diags: Vec::new(),
        }
    }

    fn declare_local(&mut self, name: &str) {
        if let Some(frame) = self.frames.last_mut() {
            if let Some(scope) = frame.scopes.last_mut() {
                scope.insert(name.to_string());
            }
        }
    }

    fn push_block(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.scopes.push(std::collections::HashSet::new());
        }
    }

    fn pop_block(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.scopes.pop();
        }
    }

    fn is_local_in_current_frame(&self, name: &str) -> bool {
        self.frames
            .last()
            .map(|f| f.scopes.iter().any(|s| s.contains(name)))
            .unwrap_or(false)
    }

    fn is_captured_enclosing_local(&self, name: &str) -> bool {
        let n = self.frames.len();
        if n <= 1 || !self.frames[n - 1].is_closure {
            return false;
        }
        if self.is_local_in_current_frame(name) {
            return false;
        }
        for f in self.frames[..n - 1].iter().rev() {
            if f.scopes.iter().any(|s| s.contains(name)) {
                return true;
            }
            if f.is_fn_decl {
                break;
            }
        }
        false
    }

    fn warn_w0801(&mut self, line: usize, name: &str) {
        if self.diags.len() >= MAX_DIAGS {
            return;
        }
        let message = format!(
            "assignment to captured local '{}' mutates a by-value copy; wrap it in an array or map (e.g. let st = [0]) to share state",
            name
        );
        if self
            .diags
            .iter()
            .any(|d| d.code == "W0801" && d.line == line && d.message == message)
        {
            return;
        }
        self.diags.push(Diagnostic {
            code: "W0801",
            severity: Severity::Warning,
            line,
            col: 1,
            message,
            hint: code_hint("W0801"),
            file: self.file.clone(),
        });
    }

    fn walk_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.walk_stmt(s);
        }
    }

    fn walk_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let {
                name, init, kind, ..
            } => {
                self.walk_expr(init);
                let in_fn = self.frames.last().map(|f| f.in_fn).unwrap_or(false);
                if in_fn {
                    match kind {
                        LetKind::Plain | LetKind::Const => self.declare_local(name),
                        LetKind::Array(pat) | LetKind::Map(pat) => {
                            let names: Vec<String> = pat.iter().cloned().collect();
                            for n in names {
                                self.declare_local(&n);
                            }
                        }
                    }
                }
            }
            Stmt::Fn { params, body, .. } => {
                let mut scope = std::collections::HashSet::new();
                for p in params {
                    scope.insert(p.clone());
                }
                self.frames.push(WarnFrame {
                    is_closure: false,
                    is_fn_decl: true,
                    in_fn: true,
                    scopes: vec![scope],
                });
                self.walk_stmts(body);
                self.frames.pop();
            }
            Stmt::If {
                cond, then, els, ..
            } => {
                self.walk_expr(cond);
                self.push_block();
                self.walk_stmts(then);
                self.pop_block();
                if let Some(e) = els {
                    self.push_block();
                    self.walk_stmts(e);
                    self.pop_block();
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                self.walk_expr(cond);
                self.push_block();
                self.walk_stmts(body);
                self.pop_block();
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                ..
            } => {
                self.walk_expr(iter);
                self.push_block();
                if let Some(ix) = index {
                    self.declare_local(ix);
                }
                self.declare_local(var);
                self.walk_stmts(body);
                self.pop_block();
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.walk_expr(v);
                }
            }
            Stmt::Assign {
                target,
                value,
                line,
                ..
            } => {
                self.walk_expr(value);
                match target {
                    AssignTarget::Var(name) => {
                        if self.is_captured_enclosing_local(name) {
                            self.warn_w0801(*line, name);
                        }
                    }
                    AssignTarget::Index { target, index } => {
                        self.walk_expr(target);
                        self.walk_expr(index);
                    }
                }
            }
            Stmt::ExprStmt { expr, .. } => self.walk_expr(expr),
            Stmt::Throw { value, .. } => self.walk_expr(value),
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                ..
            } => {
                self.push_block();
                self.walk_stmts(body);
                self.pop_block();
                self.push_block();
                self.declare_local(catch_name);
                self.walk_stmts(catch_body);
                self.pop_block();
                if let Some(f) = finally_body {
                    self.push_block();
                    self.walk_stmts(f);
                    self.pop_block();
                }
            }
            Stmt::Block(b) => {
                self.push_block();
                self.walk_stmts(b);
                self.pop_block();
            }
            Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::Import { .. } => {}
        }
    }

    fn walk_expr(&mut self, e: &Expr) {
        match e {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::Var(_) => {}
            Expr::Unary { expr, .. } => self.walk_expr(expr),
            Expr::Binary { left, right, .. } => {
                self.walk_expr(left);
                self.walk_expr(right);
            }
            Expr::Call { callee, args, .. } => {
                self.walk_expr(callee);
                for a in args {
                    self.walk_expr(a);
                }
            }
            Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
                self.walk_expr(target);
                self.walk_expr(index);
            }
            Expr::MethodCall { target, args, .. } => {
                self.walk_expr(target);
                for a in args {
                    self.walk_expr(a);
                }
            }
            Expr::Array(items) => {
                for it in items {
                    self.walk_expr(it);
                }
            }
            Expr::MapLit(pairs, _) => {
                for (k, v) in pairs {
                    self.walk_expr(k);
                    self.walk_expr(v);
                }
            }
            Expr::Range(a, b) => {
                self.walk_expr(a);
                self.walk_expr(&b.expr);
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.walk_expr(cond);
                self.walk_expr(then_expr);
                self.walk_expr(else_expr);
            }
            Expr::FnLit { params, body, .. } => {
                let mut scope = std::collections::HashSet::new();
                for p in params {
                    scope.insert(p.clone());
                }
                self.frames.push(WarnFrame {
                    is_closure: true,
                    is_fn_decl: false,
                    in_fn: true,
                    scopes: vec![scope],
                });
                self.walk_stmts(body);
                self.frames.pop();
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.walk_expr(scrutinee);
                for arm in arms {
                    self.push_block();
                    if let Ok(names) = arm.binding_names() {
                        for n in names {
                            self.declare_local(&n);
                        }
                    }
                    if let Some(g) = &arm.guard {
                        self.walk_expr(g);
                    }
                    if let Some(blk) = &arm.block {
                        self.walk_stmts(blk);
                    }
                    self.walk_expr(&arm.body);
                    self.pop_block();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Type-check `stmts` in `mode`. Returns diagnostics (empty when clean).
/// In `Mode::Dynamic` no checking is performed.
pub fn check(stmts: &[Stmt], mode: Mode) -> Vec<Diagnostic> {
    check_with_file(stmts, mode, None)
}

/// Run the checker in the effective mode (`--typecheck` > `NOVA_TYPECHECK` >
/// `nova.toml` > dynamic) and return the first diagnostic as `line N: msg`.
pub fn check_or_error(stmts: &[Stmt]) -> Result<(), String> {
    let mode = effective_mode();
    if mode == Mode::Dynamic {
        return Ok(());
    }
    match check(stmts, mode).first() {
        Some(d) => Err(d.text()),
        None => Ok(()),
    }
}

/// Resolve 1-based column positions for diagnostics against `src` using the
/// lexer's token columns (falls back to 1 when no token matches).
pub fn resolve_columns(src: &str, diags: &mut [Diagnostic]) {
    if diags.is_empty() {
        return;
    }
    let tokens = crate::lexer::lex(src).ok();
    let lines: Vec<&str> = src.lines().collect();
    for d in diags.iter_mut() {
        // Extract first single-quoted identifier/token name from message (e.g. `'x'`).
        let target: Option<&str> = d.message.split('\'').nth(1).filter(|s| !s.is_empty());
        if let (Some(toks), Some(name)) = (&tokens, target) {
            if let Some(t) = toks.iter().find(|t| {
                t.line == d.line
                    && matches!(&t.kind, crate::lexer::Tok::Ident(id) if id == name)
            }) {
                d.col = t.col.max(1);
                continue;
            }
        }
        if let Some(line_txt) = d.line.checked_sub(1).and_then(|i| lines.get(i)) {
            if let Some(name) = target {
                if let Some(byte_idx) = line_txt.find(name) {
                    d.col = line_txt[..byte_idx].chars().count() + 1;
                    continue;
                }
            }
            let lead_ws = line_txt.chars().take_while(|c| c.is_whitespace()).count();
            d.col = lead_ws + 1;
        }
    }
}

/// Like [`check`] but tags every diagnostic with a file label.
pub fn check_with_file(stmts: &[Stmt], mode: Mode, file: Option<&str>) -> Vec<Diagnostic> {
    if mode == Mode::Dynamic {
        return Vec::new();
    }
    let mut c = Checker::new(mode, file.map(|s| s.to_string()));
    c.collect_top(stmts);
    c.infer_all_returns(stmts);
    c.check_toplevel(stmts);
    c.diags
}

/// Collect non-fatal warnings (such as `W0801` mutation of by-value captured locals).
pub fn warnings(stmts: &[Stmt]) -> Vec<Diagnostic> {
    warnings_with_file(stmts, None)
}

/// Like [`warnings`] but tags every warning with a file label.
pub fn warnings_with_file(stmts: &[Stmt], file: Option<&str>) -> Vec<Diagnostic> {
    let mut w = WarnWalker::new(file.map(|s| s.to_string()));
    w.walk_stmts(stmts);
    w.diags
}

/// Run both type checking and non-fatal warning analysis, returning `(errors, warnings)`.
#[allow(dead_code)]
pub fn check_with_warnings(
    stmts: &[Stmt],
    mode: Mode,
    file: Option<&str>,
) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    (check_with_file(stmts, mode, file), warnings_with_file(stmts, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(name: &str, dims: usize) -> TypeHint {
        TypeHint {
            name: name.to_string(),
            dims,
        }
    }

    #[test]
    fn hint_mapping_and_display() {
        assert_eq!(Type::from_hint(&hint("int", 0)), Type::Int);
        assert_eq!(
            Type::from_hint(&hint("int", 1)).display(),
            "int[]"
        );
        assert_eq!(Type::from_hint(&hint("any", 2)), Type::Any);
        assert_eq!(
            Type::from_hint(&hint("map", 0)).display(),
            "map"
        );
        let arr = Type::from_hint(&hint("string", 1));
        assert_eq!(arr, Type::Array(Box::new(Type::Str)));
    }

    #[test]
    fn assignability_rules() {
        assert!(assignable(&Type::Any, &Type::Int));
        assert!(assignable(&Type::Int, &Type::Any));
        assert!(assignable(&Type::Never, &Type::Int));
        assert!(assignable(&Type::Int, &Type::Int));
        assert!(!assignable(&Type::Int, &Type::Float));
        assert!(!assignable(&Type::Nil, &Type::Int));
        let int_arr = Type::Array(Box::new(Type::Int));
        let any_arr = Type::Array(Box::new(Type::Any));
        assert!(assignable(&int_arr, &any_arr));
        let u = union_of(vec![Type::Int, Type::Str]);
        assert!(assignable(&Type::Int, &u));
        assert!(!assignable(&u, &Type::Int));
        assert!(assignable(&u, &Type::Any));
    }

    #[test]
    fn union_normalization_and_cap() {
        assert_eq!(union_of(vec![Type::Int, Type::Int]), Type::Int);
        assert_eq!(union_of(vec![Type::Never, Type::Int]), Type::Int);
        assert_eq!(union_of(vec![Type::Int, Type::Any]), Type::Any);
        let mut many = Vec::new();
        for t in [
            Type::Nil,
            Type::Bool,
            Type::Int,
            Type::Float,
            Type::Str,
            Type::Range,
        ] {
            many.push(t);
        }
        assert_eq!(union_of(many), Type::Any);
        let u = union_of(vec![Type::Str, Type::Int]);
        assert_eq!(u.display(), "int | string");
    }

    #[test]
    fn join_rules() {
        assert_eq!(join(&Type::Int, &Type::Int), Type::Int);
        assert_eq!(
            join(&Type::Array(Box::new(Type::Int)), &Type::Array(Box::new(Type::Str))).display(),
            "(int | string)[]"
        );
        assert_eq!(join(&Type::Any, &Type::Int), Type::Any);
    }

    #[test]
    fn builtin_table_only_names_real_builtins() {
        for n in builtin_types::listed_names() {
            assert!(
                is_known_builtin(n),
                "builtin_types lists '{}' which is not a known builtin",
                n
            );
        }
    }

    #[test]
    fn mode_parsing() {
        assert_eq!(Mode::parse("dynamic"), Some(Mode::Dynamic));
        assert_eq!(Mode::parse(" GRADUAL "), Some(Mode::Gradual));
        assert_eq!(Mode::parse("strict"), Some(Mode::Strict));
        assert_eq!(Mode::parse("bogus"), None);
    }

    #[test]
    fn w0801_warns_only_on_captured_local_reassignment() {
        let parse = |src: &str| {
            let toks = crate::lexer::lex(src).unwrap();
            crate::parser::parse_program(toks).unwrap()
        };

        // Captured local mutated inside closure -> W0801.
        let s1 = parse("fn make() -> any {\n    let calls = 0;\n    return fn() { calls += 1; return calls; };\n}\n");
        let w1 = warnings(&s1);
        assert_eq!(w1.len(), 1, "{:?}", w1);
        assert_eq!(w1[0].code, "W0801");
        assert_eq!(w1[0].severity, Severity::Warning);
        assert_eq!(w1[0].line, 3);
        assert!(w1[0].message.contains("calls"), "{}", w1[0].message);
        // `check()` still returns errors only.
        assert!(check(&s1, Mode::Gradual).is_empty());
        assert!(check(&s1, Mode::Strict).is_empty());

        // Boxed array element mutation -> no warning (03_retry_circuit_breaker pattern).
        let s2 = parse("fn make_flaky() {\n    let st = [0];\n    return fn() { st[0] += 1; return st[0]; };\n}\n");
        assert!(warnings(&s2).is_empty());

        // Top-level global mutation -> no warning.
        let s3 = parse("let calls = 0;\nfn inc() { calls += 1; }\nlet f = fn() { calls += 1; };\n");
        assert!(warnings(&s3).is_empty());

        // Shadowed local inside closure -> no warning.
        let s4 = parse("fn make() {\n    let calls = 0;\n    return fn() { let calls = 5; calls += 1; return calls; };\n}\n");
        assert!(warnings(&s4).is_empty());

        // Nested closure mutating outer function's local -> W0801.
        let s5 = parse("fn outer() {\n    let n = 0;\n    return fn() { return fn() { n = n + 1; }; };\n}\n");
        let w5 = warnings(&s5);
        assert_eq!(w5.len(), 1, "{:?}", w5);
        assert_eq!(w5[0].code, "W0801");
        assert_eq!(w5[0].line, 3);
    }
}
