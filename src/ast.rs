//! Nova abstract syntax tree.

/// End bound of a range expression.
///
/// `Expr::Range` keeps its two-field tuple shape (every consumer matches it
/// that way), so the end bound is what carries the `..=` information:
///
/// * `inclusive == false` - source `a..b`.
/// * `inclusive == true`  - source `a..=b`. The compiler still builds the
///   range `a..(b + 1)` exactly as the old parser desugaring did, and the
///   formatter prints `a..=b` instead of `a..b + 1`.
///
/// `RangeEnd` derefs to the underlying expression, so code that treats it as
/// an ordinary `&Expr` (walks, validation, code generation) keeps working.
#[derive(Debug, Clone)]
pub struct RangeEnd {
    /// The end expression written by the user (`b` in `a..=b`).
    pub expr: Box<Expr>,
    /// True when the source used `..=`.
    pub inclusive: bool,
    /// Source line of the `..` / `..=` token. The compiler emits the
    /// synthetic `+ 1` of an inclusive range on this line, which keeps the
    /// bytecode identical to the old `a..(b + 1)` desugaring.
    pub line: usize,
}

impl RangeEnd {
    /// `a..b` end bound.
    pub fn exclusive(expr: Expr, line: usize) -> RangeEnd {
        RangeEnd {
            expr: Box::new(expr),
            inclusive: false,
            line,
        }
    }

    /// `a..=b` end bound.
    pub fn inclusive(expr: Expr, line: usize) -> RangeEnd {
        RangeEnd {
            expr: Box::new(expr),
            inclusive: true,
            line,
        }
    }
}

impl std::ops::Deref for RangeEnd {
    type Target = Expr;
    fn deref(&self) -> &Expr {
        &self.expr
    }
}

#[derive(Debug, Clone)]
pub enum Expr {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Nil,
    Var(String),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
        line: usize,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
        line: usize,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
        line: usize,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
        line: usize,
    },
    /// Optional chaining `target?.field` or `target?.[index]`: returns `nil`
    /// without evaluating `index` when `target` is `nil`.
    OptIndex {
        target: Box<Expr>,
        index: Box<Expr>,
        line: usize,
    },
    /// Method / UFCS call `target.method(args...)`.
    /// Dispatches to `target["method"](args...)` when `target` is a map
    /// containing key `"method"`, and otherwise to `method(target, args...)`.
    MethodCall {
        target: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        line: usize,
    },
    Array(Vec<Expr>),
    /// Map literal `{ k: v, ... }` (key/value pairs, source line).
    MapLit(Vec<(Expr, Expr)>, usize),
    /// Range `a..b` / `a..=b`; the end bound records which form was written.
    Range(Box<Expr>, RangeEnd),
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
        line: usize,
    },
    /// Lambda expression `fn(a, b) { ... }`; captures visible locals by value.
    FnLit {
        params: Vec<String>,
        body: Vec<Stmt>,
        line: usize,
    },
    /// Match expression: `match x { 1 | 2 => "a", n if n > 5 => "b", _ => "c" }`.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
        line: usize,
    },
}

/// One arm of a `match` expression.
#[derive(Debug, Clone)]
pub struct MatchArm {
    /// Patterns joined by `|`; empty means wildcard `_`. A bare identifier
    /// pattern other than `_` is a binding pattern: it matches every value and
    /// binds it (shadowing outer names) for the arm's guard and body.
    pub patterns: Vec<Expr>,
    /// Optional `if` guard, evaluated after a pattern matches.
    pub guard: Option<Box<Expr>>,
    /// Arm value: the body expression, or the trailing expression of a block
    /// arm (`Expr::Nil` when the block has no trailing expression).
    pub body: Box<Expr>,
    /// Statements of a block arm `pat => { stmt; ... expr }`, without the
    /// trailing expression (that stays in `body`). `None` for an expression
    /// arm. Consumers that predate block arms still see `body`.
    pub block: Option<Vec<Stmt>>,
}

/// Binding name of a match pattern, when the pattern binds the matched value.
///
/// Only a bare identifier pattern binds (`n`); `_` is the wildcard and every
/// other expression pattern is compared for equality.
pub fn pattern_binding(p: &Expr) -> Option<&str> {
    match p {
        Expr::Var(n) if n != "_" => Some(n.as_str()),
        _ => None,
    }
}

/// True when the pattern matches every value: the wildcard `_` or a binding.
pub fn pattern_is_catch_all(p: &Expr) -> bool {
    matches!(p, Expr::Var(_))
}

impl MatchArm {
    /// True when some alternative is a wildcard or binding pattern, i.e. the
    /// arm can match any value (guards aside).
    pub fn is_catch_all(&self) -> bool {
        self.patterns.is_empty() || self.patterns.iter().any(pattern_is_catch_all)
    }

    /// Names bound by this arm's patterns, in first-alternative order.
    ///
    /// Every or-pattern alternative must bind the same names; the `Err` case
    /// carries a message describing the mismatch (callers prefix the line).
    pub fn binding_names(&self) -> Result<Vec<String>, String> {
        let mut first: Option<Vec<String>> = None;
        for p in &self.patterns {
            let names: Vec<String> = pattern_binding(p)
                .map(|n| vec![n.to_string()])
                .unwrap_or_default();
            match &first {
                None => first = Some(names),
                Some(f) if *f != names => {
                    return Err(format!(
                        "or-pattern alternatives must bind the same names ({} vs {})",
                        names_list(f),
                        names_list(&names)
                    ));
                }
                _ => {}
            }
        }
        Ok(first.unwrap_or_default())
    }
}

/// `[a, b]` rendering of binding names for error messages (`[]` when none).
fn names_list(names: &[String]) -> String {
    format!("[{}]", names.join(", "))
}

/// Optional type annotation: a base type name with `[]` suffixes (`int`,
/// `string[]`, `int[][]`, ...).
///
/// Annotations are gradual: parsing accepts them and they are checked against
/// literal initializers, but they never affect runtime behaviour. The `Stmt`
/// variants deliberately keep their existing shape (other passes match them
/// exhaustively), so the parser hands these back alongside the statement list,
/// keyed by the annotated statement's source line and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeHint {
    /// Base type name, one of [`TypeHint::NAMES`].
    pub name: String,
    /// Number of trailing `[]` (`0` = plain type, `1` = `int[]`, ...).
    pub dims: usize,
}

impl TypeHint {
    /// Every base type name the annotation grammar accepts.
    pub const NAMES: [&'static str; 8] =
        ["int", "float", "string", "bool", "array", "map", "any", "nil"];

    pub fn new(name: impl Into<String>, dims: usize) -> TypeHint {
        TypeHint {
            name: name.into(),
            dims,
        }
    }

    /// Source form: `int`, `string[]`, ...
    pub fn display(&self) -> String {
        let mut s = self.name.clone();
        for _ in 0..self.dims {
            s.push_str("[]");
        }
        s
    }

    /// Runtime type name of a literal initializer (`None` for anything else):
    /// only literals are checked, there is no inference.
    pub fn literal_type(e: &Expr) -> Option<&'static str> {
        match e {
            Expr::Int(_) => Some("int"),
            Expr::Float(_) => Some("float"),
            Expr::Str(_) => Some("string"),
            Expr::Bool(_) => Some("bool"),
            Expr::Nil => Some("nil"),
            Expr::Array(_) => Some("array"),
            Expr::MapLit(..) => Some("map"),
            _ => None,
        }
    }

    /// Check the hint against a literal initializer.
    ///
    /// `Ok(())` when the initializer is not a literal or its type is accepted;
    /// `Err(found)` with the literal's type name when it contradicts the hint.
    /// `any` accepts everything, and an array literal is accepted by `array`
    /// as well as by any element type (`int[]`): element types are not
    /// inferred.
    pub fn check(&self, e: &Expr) -> Result<(), &'static str> {
        let Some(found) = Self::literal_type(e) else {
            return Ok(());
        };
        let ok = match found {
            "array" => self.name == "any" || self.name == "array" || self.dims > 0,
            _ => self.name == "any" || (self.name == found && self.dims == 0),
        };
        if ok {
            Ok(())
        } else {
            Err(found)
        }
    }
}

/// Type hints attached to a `fn` declaration: one optional hint per parameter
/// plus the optional return hint (`-> T`).
///
/// Hints are erased before bytecode generation; only the optional type
/// checker and the formatter read them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FnHints {
    /// Generic type parameter names declared on the function (`fn f<T, U>(...)`).
    /// Erased before code generation.
    pub type_params: Vec<String>,
    pub params: Vec<Option<TypeHint>>,
    pub ret: Option<TypeHint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    /// `~x` bitwise complement (ints only).
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    /// `a | b` bitwise or (ints only).
    BitOr,
    /// `a ^ b` bitwise xor (ints only).
    BitXor,
    /// `a & b` bitwise and (ints only).
    BitAnd,
    /// `a << b` shift left (ints only).
    Shl,
    /// `a >> b` arithmetic shift right (ints only).
    Shr,
    /// `a ?? b` null coalescing (short-circuits when `a` is not `nil`).
    Coalesce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone)]
pub enum AssignTarget {
    Var(String),
    Index { target: Expr, index: Expr },
}

/// How a `let`-style statement binds its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LetKind {
    /// `let name = expr;`
    Plain,
    /// `const name = expr;` - any later assignment to `name` is a compile error.
    Const,
    /// `let [a, [b, c]] = expr;` - array destructuring (runtime error when the
    /// value is not an array or has fewer elements than the pattern binds at
    /// that level). Patterns nest arbitrarily; the RHS is evaluated once.
    Array(PatternList),
    /// `let {x, y: {z}} = expr;` - map destructuring (runtime error on a
    /// missing key). `{k}` is shorthand for `{k: k}`; `{k: pat}` extracts
    /// `expr[k]` and binds it with `pat`.
    Map(PatternList),
}

/// One binding pattern inside a destructuring `let`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    /// A plain binding: `x`.
    Name(String),
    /// A nested array pattern: `[a, [b, c]]`.
    Array(Vec<Pattern>),
    /// A nested map pattern: `{key: pattern}`, `{shorthand}`.
    Map(Vec<(String, Pattern)>),
}

impl Pattern {
    /// First bound name in source order.
    fn first_name(&self) -> Option<String> {
        match self {
            Pattern::Name(n) => Some(n.clone()),
            Pattern::Array(ps) => ps.iter().find_map(|p| p.first_name()),
            Pattern::Map(es) => es.iter().find_map(|(_, p)| p.first_name()),
        }
    }

    fn leaves<'a>(&'a self, out: &mut Vec<&'a String>) {
        match self {
            Pattern::Name(n) => out.push(n),
            Pattern::Array(ps) => {
                for p in ps {
                    p.leaves(out);
                }
            }
            Pattern::Map(es) => {
                for (_, p) in es {
                    p.leaves(out);
                }
            }
        }
    }

    /// Map every bound name through `f` (map keys are left untouched).
    fn rename(&mut self, f: &mut impl FnMut(&str) -> String) {
        match self {
            Pattern::Name(n) => *n = f(n),
            Pattern::Array(ps) => {
                for p in ps {
                    p.rename(f);
                }
            }
            Pattern::Map(es) => {
                for (_, p) in es {
                    p.rename(f);
                }
            }
        }
    }
}

/// Top-level pattern list of a destructuring `let`.
///
/// For [`LetKind::Array`] the parts are the array elements in order; for
/// [`LetKind::Map`] `keys[i]` is the map key whose value `parts[i]` binds.
///
/// [`PatternList::iter`] yields every leaf binding name in source order, so
/// consumers that only need the bound names (e.g. the C backend's global
/// analysis) stay simple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternList {
    /// True for a map pattern (so an empty `{}` differs from an empty `[]`).
    is_map: bool,
    /// Map keys, parallel to `parts`; empty for array patterns.
    keys: Vec<String>,
    /// Element patterns (array) or per-key patterns (map).
    parts: Vec<Pattern>,
}

impl PatternList {
    /// `[p, ...]` array pattern list.
    pub fn array(parts: Vec<Pattern>) -> PatternList {
        PatternList {
            is_map: false,
            keys: Vec::new(),
            parts,
        }
    }

    /// `{k: p, ...}` map pattern list.
    pub fn map(entries: Vec<(String, Pattern)>) -> PatternList {
        let (keys, parts) = entries.into_iter().unzip();
        PatternList {
            is_map: true,
            keys,
            parts,
        }
    }

    /// True when this is the top level of a `{...}` map pattern.
    pub fn is_map(&self) -> bool {
        self.is_map
    }

    /// Number of bindings at this level.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    /// Per-key patterns of a map pattern (empty for an array pattern).
    pub fn parts(&self) -> &[Pattern] {
        &self.parts
    }

    /// Map keys, parallel to [`PatternList::parts`] (empty for an array).
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// First bound name in source order (the `name` field of the desugared
    /// `Stmt::Let`).
    pub fn first_name(&self) -> Option<String> {
        self.parts.iter().find_map(|p| p.first_name())
    }

    /// Every leaf binding name in source order.
    pub fn iter(&self) -> std::vec::IntoIter<&String> {
        let mut out: Vec<&String> = Vec::new();
        for p in &self.parts {
            p.leaves(&mut out);
        }
        out.into_iter()
    }

    /// Map every bound name through `f` (map keys are left untouched).
    pub fn rename(&mut self, f: &mut impl FnMut(&str) -> String) {
        for p in &mut self.parts {
            p.rename(f);
        }
    }
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let {
        name: String,
        init: Expr,
        line: usize,
        kind: LetKind,
        /// Optional `: TYPE` annotation written after the name/pattern
        /// (`None` when unannotated). Consumed by the type checker and the
        /// formatter only; ignored by code generation.
        hint: Option<TypeHint>,
    },
    Fn {
        name: String,
        params: Vec<String>,
        body: Vec<Stmt>,
        line: usize,
        /// Optional parameter and return hints (`fn f(a: int) -> int`).
        hints: FnHints,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        els: Option<Vec<Stmt>>,
        line: usize,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
        line: usize,
        /// Optional `'label:` prefix, targeted by `break 'label`/`continue 'label`.
        label: Option<String>,
    },
    /// `do { ... } while cond;` — runs `body` at least once; `continue` checks `cond`.
    DoWhile {
        body: Vec<Stmt>,
        cond: Expr,
        line: usize,
        label: Option<String>,
    },
    For {
        /// Optional 0-based index variable (`for i, x in iter`).
        index: Option<String>,
        var: String,
        iter: Expr,
        body: Vec<Stmt>,
        line: usize,
        /// Optional `'label:` prefix, targeted by `break 'label`/`continue 'label`.
        label: Option<String>,
    },
    Return {
        value: Option<Expr>,
        line: usize,
    },
    Break {
        line: usize,
        /// Optional target loop label (`break 'outer;`).
        label: Option<String>,
    },
    Continue {
        line: usize,
        /// Optional target loop label (`continue 'outer;`).
        label: Option<String>,
    },
    Assign {
        target: AssignTarget,
        op: AssignOp,
        value: Expr,
        line: usize,
    },
    ExprStmt {
        expr: Expr,
        line: usize,
    },
    /// `throw expr;` ??? raise a runtime error carrying the value's message.
    Throw {
        value: Expr,
        line: usize,
    },
    /// `try { ... } catch e { ... }` ??? run `body`; if it raises, bind the
    /// error message string to `catch_name` and run `catch_body`.
    Try {
        body: Vec<Stmt>,
        catch_name: String,
        catch_body: Vec<Stmt>,
        finally_body: Option<Vec<Stmt>>,
        line: usize,
    },
    Block(Vec<Stmt>),
    /// `import "file.nova";` - expanded before compilation.
    ///
    /// Two sugar forms are recorded here and expanded by `modules::expand`:
    /// `import "file.nova" as ns;` (`alias = Some(ns)`) and
    /// `import {a, b as c} from "file.nova";`
    /// (`names = Some([(a, None), (b, Some(c))])`).
    Import {
        path: String,
        line: usize,
        /// Namespace alias of `import "file" as ns;`.
        alias: Option<String>,
        /// Selected names of `import {a, b as c} from "file";`.
        names: Option<Vec<(String, Option<String>)>>,
    },
}
