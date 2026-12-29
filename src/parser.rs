//! Nova recursive-descent parser.

use crate::ast::*;
use crate::lexer::{InterpSeg, Tok, Token};

/// Maximum recursion depth of the parser, counted one level per source-level
/// nesting step: each `parse_stmt` and `parse_expr` costs one level, and the
/// operator recursions in `parse_unary` / `parse_power` cost one per operator.
/// N nested parentheses, arrays, calls, try/catch blocks, if-blocks, ternaries
/// or f-string interpolations therefore consume N levels.
///
/// The value is bounded above by the 1 MiB main-thread stack on Windows:
/// deeply nested parentheses/arrays overflow at ~390 levels in a release
/// build, while the deepest valid program in the test corpus nests 300
/// levels (tests/fuzz_lang.rs). 320 clears the corpus and still stops well
/// before the measured overflow point.
const MAX_DEPTH: usize = 320;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// True while parsing a match-arm pattern: `|` separates patterns there
    /// and must not be consumed as the bitwise-or operator.
    no_pipe: bool,
    /// Current recursion depth, see [`MAX_DEPTH`].
    depth: usize,
    /// Annotation slots of the `let` / `const` / destructuring / `fn`
    /// statements met so far, keyed by `(source line, bound name)` in source
    /// order. Unannotated statements get an empty [`Annotation`] slot so the
    /// formatter can match hints to statements by position (see
    /// [`parse_program_with_annotation_slots`]).
    annotations: Vec<(usize, String, Annotation)>,
    /// Generic type parameter names currently in scope while parsing a `fn`.
    type_params: Vec<String>,
}

/// Type annotations parsed for one `let` / `const` / `fn` statement.
///
/// The `Stmt` variants keep their existing shape (other passes match them
/// exhaustively), so [`parse_program_with_hints`] returns these alongside the
/// statement list, keyed by the statement's source line and bound name. They
/// are purely static: the AST never carries them, so they cannot affect
/// runtime behaviour.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Annotation {
    /// Generic type parameters declared on a `fn` (`fn f<T, U>(...)`).
    pub type_params: Vec<String>,
    /// `let x: int`, `const c: string`, or a hint after a destructuring
    /// pattern (`let [a, b]: int[] = xs;`).
    pub hint: Option<TypeHint>,
    /// Per-parameter hints of a `fn`, parallel to its parameter list.
    pub param_hints: Vec<Option<TypeHint>>,
    /// `-> T` return hint of a `fn`.
    pub ret: Option<TypeHint>,
}

impl Annotation {
    /// True when the statement carried no hint at all (slot-only entry).
    pub(crate) fn is_empty(&self) -> bool {
        self.type_params.is_empty()
            && self.hint.is_none()
            && self.ret.is_none()
            && self.param_hints.iter().all(|h| h.is_none())
    }
}

/// Parse a full program (sequence of statements until EOF).
pub fn parse_program(tokens: Vec<Token>) -> Result<Vec<Stmt>, String> {
    parse_program_with_hints(tokens).map(|(stmts, _)| stmts)
}

/// Parse a full program and also return its type annotations (see
/// [`Annotation`]), keyed by `(source line, bound name)` in source order.
/// Only statements that actually wrote a hint appear in the returned list;
/// use [`parse_program_with_annotation_slots`] to get one slot per annotated
/// statement kind, including empty ones.
pub fn parse_program_with_hints(
    tokens: Vec<Token>,
) -> Result<(Vec<Stmt>, Vec<(usize, String, Annotation)>), String> {
    let (stmts, annotations) = parse_program_with_annotation_slots(tokens)?;
    Ok((
        stmts,
        annotations
            .into_iter()
            .filter(|(_, _, ann)| !ann.is_empty())
            .collect(),
    ))
}

/// Parse a full program and return one annotation slot per `let` / `const` /
/// destructuring / `fn` declaration, in source order (every `struct`
/// declaration too, since it desugars to a `Stmt::Fn`). Statements without
/// hints carry an empty [`Annotation`], so consumers can match slots to
/// statements by position: the formatter consumes them in source order and a
/// hint can never be attributed to a different same-line statement.
pub(crate) fn parse_program_with_annotation_slots(
    tokens: Vec<Token>,
) -> Result<(Vec<Stmt>, Vec<(usize, String, Annotation)>), String> {
    let mut p = Parser {
        tokens,
        pos: 0,
        no_pipe: false,
        depth: 0,
        annotations: Vec::new(),
        type_params: Vec::new(),
    };
    let mut stmts = Vec::new();
    while !p.at_eof() {
        stmts.push(p.parse_stmt()?);
    }
    Ok((stmts, p.annotations))
}

/// Parse a single expression with nothing after it (used by the REPL).
pub fn parse_expression(tokens: Vec<Token>) -> Result<Expr, String> {
    let mut p = Parser {
        tokens,
        pos: 0,
        no_pipe: false,
        depth: 0,
        annotations: Vec::new(),
        type_params: Vec::new(),
    };
    let e = p.parse_expr()?;
    if !p.at_eof() {
        return Err(format!(
            "line {}: unexpected token after expression",
            p.line()
        ));
    }
    Ok(e)
}

impl Parser {
    /// Enter one level of recursion, or fail cleanly once [`MAX_DEPTH`] is
    /// reached instead of letting the stack overflow.
    ///
    /// Callers must pair this with `self.depth -= 1` on every exit path; the
    /// recursive entry points below do it by storing the inner result first,
    /// so error returns unwind the counter as well.
    fn enter(&mut self) -> Result<(), String> {
        if self.depth >= MAX_DEPTH {
            return Err(format!(
                "line {}: nesting too deep (max {})",
                self.line(),
                MAX_DEPTH
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].kind
    }

    fn line(&self) -> usize {
        self.tokens[self.pos].line
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }

    fn advance(&mut self) -> Tok {
        let t = self.tokens[self.pos].kind.clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn check(&self, k: &Tok) -> bool {
        self.peek() == k
    }

    fn eat(&mut self, k: &Tok) -> bool {
        if self.check(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, k: &Tok, what: &str) -> Result<(), String> {
        if self.check(k) {
            self.advance();
            Ok(())
        } else {
            Err(self.err_expected(what))
        }
    }

    fn err_expected(&self, what: &str) -> String {
        if self.at_eof() {
            format!(
                "line {}: unexpected end of input, expected {}",
                self.line(),
                what
            )
        } else {
            format!(
                "line {}: expected {}, found {}",
                self.line(),
                what,
                self.describe()
            )
        }
    }

    fn describe(&self) -> String {
        match self.peek() {
            Tok::Ident(s) => format!("identifier '{}'", s),
            Tok::Int(i) => format!("{}", i),
            Tok::Float(f) => format!("{}", f),
            Tok::Str(s) => format!("\"{}\"", s),
            other => format!("{:?}", other),
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                self.advance();
                Ok(name)
            }
            _ => Err(self.err_expected("identifier")),
        }
    }

    /// Consume the contextual keyword `word` (an identifier like `as`/`from`)
    /// when it is the next token.
    fn eat_ident(&mut self, word: &str) -> bool {
        if matches!(self.peek(), Tok::Ident(s) if s == word) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(&Tok::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.check(&Tok::RBrace) {
            if self.at_eof() {
                return Err(format!(
                    "line {}: unexpected end of input, expected '}}'",
                    self.line()
                ));
            }
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&Tok::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        self.enter()?;
        let result = self.parse_stmt_inner();
        self.depth -= 1;
        result
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Import => {
                self.advance();
                // `import { a, b as c } from "file.nova";`
                if self.check(&Tok::LBrace) {
                    self.advance();
                    let mut names: Vec<(String, Option<String>)> = Vec::new();
                    if !self.check(&Tok::RBrace) {
                        loop {
                            let name = self.expect_ident()?;
                            let alias = if self.eat_ident("as") {
                                Some(self.expect_ident()?)
                            } else {
                                None
                            };
                            names.push((name, alias));
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                            if self.check(&Tok::RBrace) {
                                break; // trailing comma allowed
                            }
                        }
                    }
                    self.expect(&Tok::RBrace, "'}'")?;
                    if !self.eat_ident("from") {
                        return Err(self.err_expected("'from'"));
                    }
                    let path = match self.advance() {
                        Tok::Str(s) => s,
                        other => {
                            return Err(format!(
                                "line {}: expected a string path after 'from', found {:?}",
                                line, other
                            ))
                        }
                    };
                    self.expect_semi()?;
                    return Ok(Stmt::Import {
                        path,
                        line,
                        alias: None,
                        names: Some(names),
                    });
                }
                let path = match self.advance() {
                    Tok::Str(s) => s,
                    other => {
                        return Err(format!(
                            "line {}: expected a string path after 'import', found {:?}",
                            line, other
                        ))
                    }
                };
                // `import "file.nova" as ns;`
                let alias = if self.eat_ident("as") {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                self.expect_semi()?;
                Ok(Stmt::Import {
                    path,
                    line,
                    alias,
                    names: None,
                })
            }
            Tok::Let => {
                self.advance();
                self.parse_let(LetKind::Plain, line)
            }
            Tok::Const => {
                self.advance();
                self.parse_let(LetKind::Const, line)
            }
            Tok::Fn => {
                self.advance();
                if self.check(&Tok::LParen) {
                    // Lambda used as a statement: `fn(x) { ... };`
                    let e = self.parse_lambda(line)?;
                    self.expect_semi()?;
                    return Ok(Stmt::ExprStmt { expr: e, line });
                }
                let name = self.expect_ident()?;
                let mut fn_type_params: Vec<String> = Vec::new();
                if self.eat(&Tok::Lt) {
                    loop {
                        let tp = self.expect_ident()?;
                        if fn_type_params.contains(&tp) {
                            return Err(format!(
                                "line {}: duplicate type parameter '{}'",
                                line, tp
                            ));
                        }
                        fn_type_params.push(tp);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                        if self.check(&Tok::Gt) {
                            break;
                        }
                    }
                    self.expect(&Tok::Gt, "'>'")?;
                }
                let saved_tp_len = self.type_params.len();
                self.type_params.extend(fn_type_params.iter().cloned());
                self.expect(&Tok::LParen, "'('")?;
                let mut params = Vec::new();
                let mut param_hints: Vec<Option<TypeHint>> = Vec::new();
                if !self.check(&Tok::RParen) {
                    loop {
                        params.push(self.expect_ident()?);
                        param_hints.push(self.parse_opt_hint()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                        if self.check(&Tok::RParen) {
                            break; // trailing comma allowed
                        }
                    }
                }
                self.expect(&Tok::RParen, "')'")?;
                let ret = if self.eat(&Tok::Arrow) {
                    Some(self.parse_type_hint()?)
                } else {
                    None
                };
                // Recorded before the body parses (see `record_hint`); the
                // slot is kept even without hints so positions stay aligned.
                self.annotations.push((
                    line,
                    name.clone(),
                    Annotation {
                        type_params: fn_type_params.clone(),
                        hint: None,
                        param_hints: param_hints.clone(),
                        ret: ret.clone(),
                    },
                ));
                let body = self.parse_block();
                self.type_params.truncate(saved_tp_len);
                let body = body?;
                Ok(Stmt::Fn {
                    name,
                    params,
                    body,
                    line,
                    hints: FnHints {
                        type_params: fn_type_params,
                        params: param_hints,
                        ret,
                    },
                })
            }
            Tok::If => {
                self.advance();
                self.parse_if_tail(line)
            }
            Tok::Loop | Tok::While | Tok::Do | Tok::For => self.parse_loop_stmt(None, line),
            Tok::Label(name) => {
                self.advance();
                self.expect(&Tok::Colon, "':'")?;
                self.parse_loop_stmt(Some(name), line)
            }
            Tok::Return => {
                self.advance();
                if self.eat(&Tok::Semi) {
                    return Ok(Stmt::Return { value: None, line });
                }
                let value = self.parse_expr()?;
                self.expect_semi()?;
                Ok(Stmt::Return {
                    value: Some(value),
                    line,
                })
            }
            Tok::Break => {
                self.advance();
                let label = self.take_label();
                self.expect_semi()?;
                Ok(Stmt::Break { line, label })
            }
            Tok::Continue => {
                self.advance();
                let label = self.take_label();
                self.expect_semi()?;
                Ok(Stmt::Continue { line, label })
            }
            Tok::Throw => {
                self.advance();
                let value = self.parse_expr()?;
                self.expect_semi()?;
                Ok(Stmt::Throw { value, line })
            }
            Tok::Try => {
                self.advance();
                let body = self.parse_block()?;
                let (catch_name, catch_body, finally_body) = if self.eat(&Tok::Catch) {
                    let cname = self.expect_ident()?;
                    let cbody = self.parse_block()?;
                    let fbody = if self.eat(&Tok::Finally) {
                        Some(self.parse_block()?)
                    } else {
                        None
                    };
                    (cname, cbody, fbody)
                } else if self.eat(&Tok::Finally) {
                    let fbody = self.parse_block()?;
                    (
                        "__nova_exc".to_string(),
                        vec![Stmt::Throw {
                            value: Expr::Var("__nova_exc".to_string()),
                            line,
                        }],
                        Some(fbody),
                    )
                } else {
                    self.expect(&Tok::Catch, "'catch' or 'finally'")?;
                    unreachable!()
                };
                Ok(Stmt::Try {
                    body,
                    catch_name,
                    catch_body,
                    finally_body,
                    line,
                })
            }
            Tok::Struct => {
                self.advance();
                self.parse_struct_decl(line)
            }
            Tok::LBrace => {
                let stmts = self.parse_block()?;
                Ok(Stmt::Block(stmts))
            }
            _ => {
                let expr = self.parse_expr()?;
                let op = match self.peek() {
                    Tok::Eq => Some(AssignOp::Set),
                    Tok::PlusEq => Some(AssignOp::Add),
                    Tok::MinusEq => Some(AssignOp::Sub),
                    Tok::StarEq => Some(AssignOp::Mul),
                    Tok::SlashEq => Some(AssignOp::Div),
                    Tok::PercentEq => Some(AssignOp::Mod),
                    Tok::StarStarEq => Some(AssignOp::Pow),
                    Tok::AmpEq => Some(AssignOp::BitAnd),
                    Tok::PipeEq => Some(AssignOp::BitOr),
                    Tok::CaretEq => Some(AssignOp::BitXor),
                    Tok::ShlEq => Some(AssignOp::Shl),
                    Tok::ShrEq => Some(AssignOp::Shr),
                    _ => None,
                };
                if let Some(op) = op {
                    self.advance();
                    let value = self.parse_expr()?;
                    self.expect_semi()?;
                    let target = match expr {
                        Expr::Var(name) => AssignTarget::Var(name),
                        Expr::Index { target, index, .. } => AssignTarget::Index {
                            target: *target,
                            index: *index,
                        },
                        _ => {
                            return Err(format!("line {}: invalid assignment target", line));
                        }
                    };
                    Ok(Stmt::Assign {
                        target,
                        op,
                        value,
                        line,
                    })
                } else {
                    self.expect_semi()?;
                    Ok(Stmt::ExprStmt { expr, line })
                }
            }
        }
    }

    /// Consume an optional `'label` token (break/continue target).
    fn take_label(&mut self) -> Option<String> {
        if let Tok::Label(name) = self.peek().clone() {
            self.advance();
            Some(name)
        } else {
            None
        }
    }

    /// Parse `loop`, `while` or `for` (the keyword is the current token),
    /// attaching an optional `'label`.
    fn parse_loop_stmt(&mut self, label: Option<String>, line: usize) -> Result<Stmt, String> {
        match self.peek().clone() {
            Tok::Loop => {
                self.advance();
                let body = self.parse_block()?;
                Ok(Stmt::While {
                    cond: Expr::Bool(true),
                    body,
                    line,
                    label,
                })
            }
            Tok::While => {
                self.advance();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While {
                    cond,
                    body,
                    line,
                    label,
                })
            }
            Tok::Do => {
                self.advance();
                let body = self.parse_block()?;
                self.expect(&Tok::While, "'while'")?;
                let cond = self.parse_expr()?;
                self.expect_semi()?;
                Ok(Stmt::DoWhile {
                    body,
                    cond,
                    line,
                    label,
                })
            }
            Tok::For => {
                self.advance();
                let first = self.expect_ident()?;
                // `for i, x in iter` binds `i` to the 0-based index.
                let (index, var) = if self.eat(&Tok::Comma) {
                    let v = self.expect_ident()?;
                    (Some(first), v)
                } else {
                    (None, first)
                };
                self.expect(&Tok::In, "'in'")?;
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For {
                    index,
                    var,
                    iter,
                    body,
                    line,
                    label,
                })
            }
            _ => Err(format!(
                "line {}: a label must be followed by 'loop', 'while' or 'for'",
                line
            )),
        }
    }

    /// Parse `NAME = expr;` after `let` / `const`, or a destructuring pattern
    /// `[a, [b, c]] = expr;` / `{x, y: {z}} = expr;` after `let`.
    ///
    /// An optional `: TYPE` annotation may follow the name or pattern; it is
    /// checked against a literal initializer and recorded for the formatter,
    /// but never reaches the AST (so it cannot affect runtime behaviour).
    fn parse_let(&mut self, kind: LetKind, line: usize) -> Result<Stmt, String> {
        if matches!(kind, LetKind::Plain) && self.check(&Tok::LBracket) {
            self.advance();
            let parts = self.parse_pattern_seq(&Tok::RBracket)?;
            let hint = self.parse_opt_hint()?;
            let kind = LetKind::Array(PatternList::array(parts));
            let name = kind_name(&kind);
            // Recorded before the initializer parses so the entry order
            // (and thus the formatter's source-order consumption) is stable.
            self.record_hint(&name, line, &hint);
            self.expect(&Tok::Eq, "'='")?;
            let init = self.parse_expr()?;
            self.expect_semi()?;
            check_hint(line, &hint, &init)?;
            return Ok(Stmt::Let {
                name,
                init,
                line,
                kind,
                hint: hint.clone(),
            });
        }
        if matches!(kind, LetKind::Plain) && self.check(&Tok::LBrace) {
            self.advance();
            let entries = self.parse_map_pattern(&Tok::RBrace)?;
            let hint = self.parse_opt_hint()?;
            let kind = LetKind::Map(PatternList::map(entries));
            let name = kind_name(&kind);
            self.record_hint(&name, line, &hint);
            self.expect(&Tok::Eq, "'='")?;
            let init = self.parse_expr()?;
            self.expect_semi()?;
            check_hint(line, &hint, &init)?;
            return Ok(Stmt::Let {
                name,
                init,
                line,
                kind,
                hint: hint.clone(),
            });
        }
        let name = self.expect_ident()?;
        let hint = self.parse_opt_hint()?;
        self.record_hint(&name, line, &hint);
        self.expect(&Tok::Eq, "'='")?;
        let init = self.parse_expr()?;
        self.expect_semi()?;
        check_hint(line, &hint, &init)?;
        Ok(Stmt::Let {
            name,
            init,
            line,
            kind,
            hint,
        })
    }

    /// Parse an optional `: TYPE` annotation.
    fn parse_opt_hint(&mut self) -> Result<Option<TypeHint>, String> {
        if self.eat(&Tok::Colon) {
            Ok(Some(self.parse_type_hint()?))
        } else {
            Ok(None)
        }
    }

    /// Parse a type annotation: a known type name plus any number of `[]`
    /// suffixes (`int`, `string[]`, `int[][]`, ...). `nil` is a keyword token,
    /// so it is accepted explicitly.
    fn parse_type_hint(&mut self) -> Result<TypeHint, String> {
        let line = self.line();
        let name = match self.peek().clone() {
            Tok::Nil => {
                self.advance();
                "nil".to_string()
            }
            _ => self.expect_ident()?,
        };
        if !TypeHint::NAMES.contains(&name.as_str()) && !self.type_params.contains(&name) {
            return Err(format!(
                "line {}: unknown type '{}' (expected one of {})",
                line,
                name,
                TypeHint::NAMES.join(", ")
            ));
        }
        let mut dims = 0;
        while self.check(&Tok::LBracket) {
            self.advance();
            self.expect(&Tok::RBracket, "']'")?;
            dims += 1;
        }
        Ok(TypeHint::new(name, dims))
    }

    /// Record the annotation slot of the statement `(line, name)` so the
    /// formatter can print the hint back (empty `Annotation` when there is
    /// none). Called before the initializer/body parses so entry order matches
    /// the formatter's source-order consumption.
    fn record_hint(&mut self, name: &str, line: usize, hint: &Option<TypeHint>) {
        self.annotations.push((
            line,
            name.to_string(),
            Annotation {
                hint: hint.clone(),
                ..Default::default()
            },
        ));
    }

    /// Parse a comma-separated pattern list up to `close` (trailing comma
    /// allowed), consuming the closing token.
    fn parse_pattern_seq(&mut self, close: &Tok) -> Result<Vec<Pattern>, String> {
        let mut parts = Vec::new();
        if !self.check(close) {
            loop {
                parts.push(self.parse_pattern()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
                if self.check(close) {
                    break;
                }
            }
        }
        let what = match close {
            Tok::RBracket => "']'",
            _ => "'}'",
        };
        self.expect(close, what)?;
        Ok(parts)
    }

    /// Parse map-pattern entries `key`, `key: pattern` up to `close`,
    /// consuming the closing token.
    fn parse_map_pattern(&mut self, close: &Tok) -> Result<Vec<(String, Pattern)>, String> {
        let mut entries = Vec::new();
        if !self.check(close) {
            loop {
                let key = self.expect_ident()?;
                let pat = if self.eat(&Tok::Colon) {
                    self.parse_pattern()?
                } else {
                    Pattern::Name(key.clone())
                };
                entries.push((key, pat));
                if !self.eat(&Tok::Comma) {
                    break;
                }
                if self.check(close) {
                    break;
                }
            }
        }
        let what = match close {
            Tok::RBracket => "']'",
            _ => "'}'",
        };
        self.expect(close, what)?;
        Ok(entries)
    }

    /// Parse one binding pattern: a name, `[ ... ]` or `{ ... }`.
    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        self.enter()?;
        let result = self.parse_pattern_inner();
        self.depth -= 1;
        result
    }

    fn parse_pattern_inner(&mut self) -> Result<Pattern, String> {
        match self.peek().clone() {
            Tok::LBracket => {
                self.advance();
                Ok(Pattern::Array(self.parse_pattern_seq(&Tok::RBracket)?))
            }
            Tok::LBrace => {
                self.advance();
                Ok(Pattern::Map(self.parse_map_pattern(&Tok::RBrace)?))
            }
            _ => Ok(Pattern::Name(self.expect_ident()?)),
        }
    }

    fn parse_if_tail(&mut self, line: usize) -> Result<Stmt, String> {
        let cond = self.parse_expr()?;
        let then = self.parse_block()?;
        let mut els = None;
        if self.eat(&Tok::Else) {
            if self.check(&Tok::If) {
                let nested = self.parse_stmt()?;
                els = Some(vec![nested]);
            } else {
                els = Some(self.parse_block()?);
            }
        } else if self.check(&Tok::Elif) {
            self.advance();
            let nested = self.parse_if_tail(line)?;
            els = Some(vec![nested]);
        }
        Ok(Stmt::If {
            cond,
            then,
            els,
            line,
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let result = self.parse_expr_inner();
        self.depth -= 1;
        result
    }

    fn parse_expr_inner(&mut self) -> Result<Expr, String> {
        let cond = self.parse_pipe()?;
        if self.eat(&Tok::Question) {
            let line = self.line();
            let then_expr = self.parse_expr()?;
            self.expect(&Tok::Colon, "':'")?;
            let else_expr = self.parse_expr()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
                line,
            });
        }
        Ok(cond)
    }

    /// Pipe operator: `x |> f` -> `f(x)`, `x |> f(a, b)` -> `f(x, a, b)`.
    /// Pure AST desugaring — zero runtime/backend changes required.
    fn parse_pipe(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_range()?;
        while !self.no_pipe && self.check(&Tok::PipeArrow) {
            let line = self.line();
            self.advance();
            let rhs = self.parse_range()?;
            left = match rhs {
                Expr::Call {
                    callee,
                    mut args,
                    line: cl,
                } => {
                    args.insert(0, left);
                    Expr::Call {
                        callee,
                        args,
                        line: cl,
                    }
                }
                callee => Expr::Call {
                    callee: Box::new(callee),
                    args: vec![left],
                    line,
                },
            };
        }
        Ok(left)
    }

    fn parse_range(&mut self) -> Result<Expr, String> {
        let left = self.parse_coalesce()?;
        if self.check(&Tok::DotDot) || self.check(&Tok::DotDotEq) {
            let line = self.line();
            let inclusive = self.check(&Tok::DotDotEq);
            self.advance();
            let right = self.parse_coalesce()?;
            // The end bound keeps the `..=` flag: the compiler reproduces the
            // old `a..(b + 1)` bytecode and the formatter prints the original
            // operator instead of a rewritten `+ 1`.
            let end = if inclusive {
                RangeEnd::inclusive(right, line)
            } else {
                RangeEnd::exclusive(right, line)
            };
            Ok(Expr::Range(Box::new(left), end))
        } else {
            Ok(left)
        }
    }

    fn parse_coalesce(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_or()?;
        while self.check(&Tok::QuestionQuestion) {
            let line = self.line();
            self.advance();
            let right = self.parse_or()?;
            left = Expr::Binary {
                op: BinOp::Coalesce,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.check(&Tok::OrOr) {
            let line = self.line();
            self.advance();
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_bit_or()?;
        while self.check(&Tok::AndAnd) {
            let line = self.line();
            self.advance();
            let right = self.parse_bit_or()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    /// Bitwise or `a | b` (C precedence: below `^`, above `&&`). In a match
    /// pattern `|` is the pattern separator, so `no_pipe` disables it here.
    fn parse_bit_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_bit_xor()?;
        while !self.no_pipe && self.check(&Tok::Pipe) {
            let line = self.line();
            self.advance();
            let right = self.parse_bit_xor()?;
            left = Expr::Binary {
                op: BinOp::BitOr,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_bit_xor(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_bit_and()?;
        while self.check(&Tok::Caret) {
            let line = self.line();
            self.advance();
            let right = self.parse_bit_and()?;
            left = Expr::Binary {
                op: BinOp::BitXor,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_bit_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_equality()?;
        while self.check(&Tok::Amp) {
            let line = self.line();
            self.advance();
            let right = self.parse_equality()?;
            left = Expr::Binary {
                op: BinOp::BitAnd,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => BinOp::Eq,
                Tok::BangEq => BinOp::Ne,
                _ => break,
            };
            let line = self.line();
            self.advance();
            let right = self.parse_comparison()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_shift()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                _ => break,
            };
            let line = self.line();
            self.advance();
            let right = self.parse_shift()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    /// Shifts `a << b` / `a >> b` (C precedence: below comparisons, above `+`).
    fn parse_shift(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek() {
                Tok::Shl => BinOp::Shl,
                Tok::Shr => BinOp::Shr,
                _ => break,
            };
            let line = self.line();
            self.advance();
            let right = self.parse_term()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_factor()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            let line = self.line();
            self.advance();
            let right = self.parse_factor()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => break,
            };
            let line = self.line();
            self.advance();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        let line = self.line();
        let op = if self.eat(&Tok::Minus) {
            Some(UnOp::Neg)
        } else if self.eat(&Tok::Bang) {
            Some(UnOp::Not)
        } else if self.eat(&Tok::Tilde) {
            Some(UnOp::BitNot)
        } else {
            None
        };
        if let Some(op) = op {
            // Only an actual operator counts as nesting; the pass-through
            // call from parse_expr must not double every expression level.
            self.enter()?;
            let e = self.parse_unary();
            self.depth -= 1;
            return Ok(Expr::Unary {
                op,
                expr: Box::new(e?),
                line,
            });
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        let left = self.parse_postfix()?;
        if self.check(&Tok::StarStar) {
            let line = self.line();
            self.enter()?;
            self.advance();
            let right = self.parse_unary();
            self.depth -= 1;
            return Ok(Expr::Binary {
                op: BinOp::Pow,
                left: Box::new(left),
                right: Box::new(right?),
                line,
            });
        }
        Ok(left)
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        loop {
            let line = self.line();
            if self.eat(&Tok::LParen) {
                let mut args = Vec::new();
                if !self.check(&Tok::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                        if self.check(&Tok::RParen) {
                            break;
                        }
                    }
                }
                self.expect(&Tok::RParen, "')'")?;
                e = Expr::Call {
                    callee: Box::new(e),
                    args,
                    line,
                };
            } else if self.eat(&Tok::LBracket) {
                let index = self.parse_expr()?;
                self.expect(&Tok::RBracket, "']'")?;
                e = Expr::Index {
                    target: Box::new(e),
                    index: Box::new(index),
                    line,
                };
            } else if self.eat(&Tok::Dot) {
                let field = self.expect_ident()?;
                if self.eat(&Tok::LParen) {
                    let mut args = Vec::new();
                    if !self.check(&Tok::RParen) {
                        loop {
                            args.push(self.parse_expr()?);
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                            if self.check(&Tok::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(&Tok::RParen, "')'")?;
                    e = Expr::MethodCall {
                        target: Box::new(e),
                        method: field,
                        args,
                        line,
                    };
                } else {
                    // `expr.field` is sugar for `expr["field"]`; it works on any
                    // map and keeps the VM/value model untouched.
                    e = Expr::Index {
                        target: Box::new(e),
                        index: Box::new(Expr::Str(field)),
                        line,
                    };
                }
            } else if self.eat(&Tok::QuestionDot) {
                let index = if self.eat(&Tok::LBracket) {
                    let idx = self.parse_expr()?;
                    self.expect(&Tok::RBracket, "']'")?;
                    idx
                } else {
                    Expr::Str(self.expect_ident()?)
                };
                e = Expr::OptIndex {
                    target: Box::new(e),
                    index: Box::new(index),
                    line,
                };
            } else {
                break;
            }
        }
        Ok(e)
    }

    /// Accept `;`, or omit it when the statement is the last one in a block.
    fn expect_semi(&mut self) -> Result<(), String> {
        if self.check(&Tok::RBrace) {
            return Ok(());
        }
        self.expect(&Tok::Semi, "';'")
    }

    /// Parse a struct declaration after the `struct` keyword:
    /// `struct Point { x, y };` or `struct P { x = 0, y };`.
    ///
    /// Desugars entirely in the parser to a hoisted constructor function:
    /// `fn Point(x, y) { return {"x": x, "y": y}; }`. Fields with a default
    /// fall back to it when the argument is `nil` (Nova functions have a fixed
    /// arity, so defaults are nil-driven, e.g. `P(nil, 2)`).
    fn parse_struct_decl(&mut self, line: usize) -> Result<Stmt, String> {
        let name = self.expect_ident()?;
        // The desugared constructor is a `Stmt::Fn`: give it an annotation
        // slot before any field default parses, keeping slot order aligned.
        let slot = self.annotations.len();
        self.annotations
            .push((line, name.clone(), Annotation::default()));
        self.expect(&Tok::LBrace, "'{'")?;
        let mut fields: Vec<(String, Option<Expr>)> = Vec::new();
        if !self.check(&Tok::RBrace) {
            loop {
                let field = self.expect_ident()?;
                if fields.iter().any(|(f, _)| *f == field) {
                    return Err(format!(
                        "line {}: duplicate field '{}' in struct '{}'",
                        line, field, name
                    ));
                }
                let default = if self.eat(&Tok::Eq) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                fields.push((field, default));
                if !self.eat(&Tok::Comma) {
                    break;
                }
                if self.check(&Tok::RBrace) {
                    break; // trailing comma allowed
                }
            }
        }
        self.expect(&Tok::RBrace, "'}'")?;
        self.expect_semi()?;
        // One empty hint per field parameter, matching an ordinary `fn` slot.
        self.annotations[slot].2.param_hints = vec![None; fields.len()];

        // if x == nil { x = <default>; }  for every field that has a default
        let mut body: Vec<Stmt> = Vec::new();
        for (field, default) in &fields {
            if let Some(default) = default {
                body.push(Stmt::If {
                    cond: Expr::Binary {
                        op: BinOp::Eq,
                        left: Box::new(Expr::Var(field.clone())),
                        right: Box::new(Expr::Nil),
                        line,
                    },
                    then: vec![Stmt::Assign {
                        target: AssignTarget::Var(field.clone()),
                        op: AssignOp::Set,
                        value: default.clone(),
                        line,
                    }],
                    els: None,
                    line,
                });
            }
        }
        let pairs = fields
            .iter()
            .map(|(f, _)| (Expr::Str(f.clone()), Expr::Var(f.clone())))
            .collect();
        body.push(Stmt::Return {
            value: Some(Expr::MapLit(pairs, line)),
            line,
        });
        let param_names: Vec<String> = fields.iter().map(|(f, _)| f.clone()).collect();
        Ok(Stmt::Fn {
            name,
            params: param_names.clone(),
            body,
            line,
            hints: FnHints {
                type_params: Vec::new(),
                params: vec![None; param_names.len()],
                ret: None,
            },
        })
    }

    /// Parse a lambda `(a, b) { ... }`; the `fn` token is already consumed.
    fn parse_lambda(&mut self, line: usize) -> Result<Expr, String> {
        self.expect(&Tok::LParen, "'('")?;
        let mut params = Vec::new();
        if !self.check(&Tok::RParen) {
            loop {
                params.push(self.expect_ident()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
                if self.check(&Tok::RParen) {
                    break; // trailing comma allowed
                }
            }
        }
        self.expect(&Tok::RParen, "')'")?;
        let body = self.parse_block()?;
        Ok(Expr::FnLit { params, body, line })
    }

    /// Parse `match scrutinee { pat | pat if guard => expr, ... }` after the
    /// `match` keyword. `_` is the wildcard; a bare identifier pattern binds.
    /// An arm body is an expression or a block `{ stmt; ... expr }`.
    fn parse_match(&mut self, line: usize) -> Result<Expr, String> {
        let scrutinee = self.parse_expr()?;
        self.expect(&Tok::LBrace, "'{'")?;
        let mut arms: Vec<MatchArm> = Vec::new();
        while !self.check(&Tok::RBrace) {
            let mut patterns: Vec<Expr> = Vec::new();
            if self.check(&Tok::Ident("_".to_string())) {
                self.advance();
            } else {
                loop {
                    // Patterns parse below the bitwise-or level: `1 | 2` is
                    // two patterns, not one bitwise expression.
                    let saved = self.no_pipe;
                    self.no_pipe = true;
                    let pat = self.parse_range();
                    self.no_pipe = saved;
                    patterns.push(pat?);
                    if !self.eat(&Tok::Pipe) {
                        break;
                    }
                }
            }
            let guard = if self.eat(&Tok::If) {
                Some(Box::new(self.parse_expr()?))
            } else {
                None
            };
            self.expect(&Tok::FatArrow, "'=>'")?;
            let (body, block) = self.parse_match_arm_body()?;
            arms.push(MatchArm {
                patterns,
                guard,
                body: Box::new(body),
                block,
            });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RBrace, "'}'")?;
        Ok(Expr::Match {
            scrutinee: Box::new(scrutinee),
            arms,
            line,
        })
    }

    /// Body of a match arm: an expression, or a block `{ stmt; ... expr }`
    /// whose trailing expression is the arm value (`nil` when there is none).
    ///
    /// `{` is ambiguous with a map literal, so the map-literal reading (the
    /// pre-block-arm behavior) is tried first; the tokens are rewound to a
    /// block when that fails.
    fn parse_match_arm_body(&mut self) -> Result<(Expr, Option<Vec<Stmt>>), String> {
        if !self.check(&Tok::LBrace) {
            return Ok((self.parse_expr()?, None));
        }
        let save = self.pos;
        let ann_save = self.annotations.len();
        match self.parse_expr() {
            Ok(e) => Ok((e, None)),
            Err(_) => {
                self.pos = save;
                // The failed map-literal reading may have recorded annotations
                // from a lambda body it parsed before failing; rewind them too
                // so the block re-parse does not leave duplicate entries.
                self.annotations.truncate(ann_save);
                let (stmts, trailing) = self.parse_match_block()?;
                Ok((trailing, Some(stmts)))
            }
        }
    }

    /// Parse a match block arm after its `=>`: `{ stmt; ... expr }`. The last
    /// expression statement only counts as the arm value when it is not
    /// terminated by `;` (mirrors a lambda body's trailing expression).
    fn parse_match_block(&mut self) -> Result<(Vec<Stmt>, Expr), String> {
        self.expect(&Tok::LBrace, "'{'")?;
        let mut stmts: Vec<Stmt> = Vec::new();
        while !self.check(&Tok::RBrace) {
            if self.at_eof() {
                return Err(format!(
                    "line {}: unexpected end of input, expected '}}'",
                    self.line()
                ));
            }
            let before = self.pos;
            let stmt = self.parse_stmt()?;
            let ended_with_semi =
                self.pos > before && matches!(self.tokens[self.pos - 1].kind, Tok::Semi);
            if self.check(&Tok::RBrace) && !ended_with_semi {
                if let Stmt::ExprStmt { expr, .. } = stmt {
                    self.expect(&Tok::RBrace, "'}'")?;
                    return Ok((stmts, expr));
                }
            }
            stmts.push(stmt);
        }
        self.expect(&Tok::RBrace, "'}'")?;
        Ok((stmts, Expr::Nil))
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Int(i) => {
                self.advance();
                Ok(Expr::Int(i))
            }
            Tok::Float(f) => {
                self.advance();
                Ok(Expr::Float(f))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            Tok::True => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Tok::False => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Tok::Nil => {
                self.advance();
                Ok(Expr::Nil)
            }
            Tok::Ident(name) => {
                self.advance();
                Ok(Expr::Var(name))
            }
            Tok::Fn => {
                self.advance();
                self.parse_lambda(line)
            }
            Tok::Match => {
                self.advance();
                self.parse_match(line)
            }
            Tok::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen, "')'")?;
                Ok(e)
            }
            Tok::LBracket => {
                self.advance();
                let mut items = Vec::new();
                if !self.check(&Tok::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                        if self.check(&Tok::RBracket) {
                            break;
                        }
                    }
                }
                self.expect(&Tok::RBracket, "']'")?;
                Ok(Expr::Array(items))
            }
            Tok::LBrace => {
                // Map literal in expression position: `{ k: v, k2: v2 }`.
                // Empty `{}` and a trailing comma are allowed. (In statement
                // position `{` still opens a block.)
                self.advance();
                let mut pairs: Vec<(Expr, Expr)> = Vec::new();
                if !self.check(&Tok::RBrace) {
                    loop {
                        let key = self.parse_expr()?;
                        self.expect(&Tok::Colon, "':'")?;
                        let value = self.parse_expr()?;
                        pairs.push((key, value));
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                        if self.check(&Tok::RBrace) {
                            break; // trailing comma allowed
                        }
                    }
                }
                self.expect(&Tok::RBrace, "'}'")?;
                Ok(Expr::MapLit(pairs, line))
            }
            Tok::Interp(parts) => {
                self.advance();
                let mut acc = Expr::Str(String::new());
                for seg in parts {
                    let rhs = match seg {
                        InterpSeg::Lit(s) => Expr::Str(s),
                        InterpSeg::Expr(src) => self.parse_interp_expr(&src, line)?,
                    };
                    acc = Expr::Binary {
                        op: BinOp::Add,
                        left: Box::new(acc),
                        right: Box::new(rhs),
                        line,
                    };
                }
                Ok(acc)
            }
            Tok::Eof => Err(format!("line {}: unexpected end of input", line)),
            other => Err(format!("line {}: unexpected token {:?}", line, other)),
        }
    }

    fn parse_interp_expr(&mut self, src: &str, line: usize) -> Result<Expr, String> {
        let tokens = crate::lexer::lex(src)
            .map_err(|e| format!("line {}: in interpolation: {}", line, e))?;
        let mut p = Parser {
            tokens,
            pos: 0,
            no_pipe: false,
            // Continue the parent's depth: an interpolation is parsed by a
            // fresh Parser but runs on the same stack.
            depth: self.depth,
            // Only expressions live at interpolation top level, but a lambda
            // body inside one holds statements, so hints can be recorded here.
            annotations: Vec::new(),
            type_params: Vec::new(),
        };
        let e = p
            .parse_expr()
            .map_err(|e| format!("line {}: in interpolation: {}", line, e))?;
        if !p.at_eof() {
            return Err(format!(
                "line {}: in interpolation: unexpected trailing input",
                line
            ));
        }
        // Hand the sub-parser's annotations (line numbers relative to the
        // interpolation source, matching the nested statements' own lines) to
        // the enclosing parser so the formatter can re-emit those hints.
        self.annotations.append(&mut p.annotations);
        Ok(e)
    }
}

/// The `name` field of a desugared destructuring `Stmt::Let`: the first bound
/// name of the pattern (kept for consumers that only look at `name`).
fn kind_name(kind: &LetKind) -> String {
    match kind {
        LetKind::Array(p) | LetKind::Map(p) => p.first_name().unwrap_or_default(),
        LetKind::Plain | LetKind::Const => String::new(),
    }
}

/// Reject a hint that contradicts a literal initializer.
///
/// Only literals are checked - `int`, `float`, `string`, `bool`, `nil`,
/// `array` and `map` - there is no inference: any other initializer is
/// accepted unconditionally (see [`TypeHint::check`]).
fn check_hint(line: usize, hint: &Option<TypeHint>, init: &Expr) -> Result<(), String> {
    let Some(h) = hint else {
        return Ok(());
    };
    if let Err(found) = h.check(init) {
        return Err(format!(
            "line {}: type mismatch: expected {}, found {}",
            line,
            h.display(),
            found
        ));
    }
    Ok(())
}
