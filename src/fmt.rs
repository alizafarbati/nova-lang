//! Nova canonical source formatter.
//!
//! `format_source` runs the frozen pipeline (`lexer::lex` -> `parser::parse_program`)
//! and pretty-prints the resulting AST. Lex and parse errors propagate unchanged.
//!
//! # Comment preservation (best effort)
//!
//! Comments are not represented in the AST, so the formatter rescans the
//! source for `//` line comments and `/* ... */` block comments outside
//! strings (plain `"..."`, f-strings, escapes and f-string interpolations are
//! skipped exactly like the lexer skips them). Each comment is attached to
//! the formatted output by source line:
//!
//! - **Standalone** comments (first non-whitespace on their line) are emitted
//!   on their own line, indented to the current block depth, before the next
//!   statement / closing brace whose source line is at or after the comment.
//! - **Trailing** comments (code precedes them on the same line) are appended
//!   to the formatted output line carrying the same source line (a statement's
//!   first line, or a block's closing brace line).
//! - A comment that cannot be matched to any emitted line is still emitted on
//!   its own line before the next output line / at end of file â€” never
//!   dropped. Comment preservation is idempotent.
//!
//! # f-string re-sugar
//!
//! The parser expands `f"lit {expr} ..."` into a left-associative `+` chain
//! starting with the empty string: `"" + "lit" + expr + ...`. When formatting
//! an `Add` chain whose leftmost operand is `""` (and which has at least one
//! more operand), the formatter tries to render it back as `f"..."`: literal
//! string segments are escaped (`{` -> `\{`, `}` -> `\}`), every other
//! operand is wrapped in `{...}`. This is accepted **only** when re-parsing +
//! re-formatting the candidate output yields the same AST and byte-identical
//! text; otherwise the plain `+` chain is emitted. (So `"" + "a" + "b"`, which
//! would collapse to a plain string literal and change the AST, stays a `+`
//! chain.)
//!
//! # Fixed style
//!
//! - 4 spaces per indentation level, never tabs.
//! - One space around binary operators: `a + b`, `x == 1`, `a && b`.
//! - No space inside parentheses or brackets: `f(a, b)`, `t[i]`, `[1, 2, 3]`.
//! - `, ` between list items (arguments, array elements, parameters).
//! - `fn name(a, b) {`, `if cond {`, `} else if cond {`, `} else {`,
//!   `while cond {`, `for v in iter {`.
//! - Block statements (`fn`, `if`, `while`, `for`, bare `{ ... }`) do not take a
//!   trailing `;`; every other statement ends with `;`.
//! - An empty block is always multi-line: `{\n}` (opening brace, newline, closing brace).
//! - At top level, a blank line separates a function definition from a neighbouring
//!   top-level statement (so consecutive `fn` definitions are separated by a blank line).
//! - Assignments: `x = e;`, `x += e;`, `x -= e;`, `x *= e;`, `x /= e;`, `a[i] = e;`.
//! - Ranges `a..b` / `a..=b` (no spaces around `..`/`..=`; the operator written
//!   in the source is preserved), unary `-x` / `!x` (a single space is
//!   inserted when the operand is itself unary, e.g. `- -x`, so `--`-looking output
//!   never occurs), calls `f(a, b)`, index `t[i]`, `return;` / `return e;`.
//! - String literals are re-escaped onto one line: `\\`, `\"`, `\n`, `\t`, `\r`, `\0`;
//!   `{` and `}` are escaped as `\{` / `\}`; every other character (including `'`)
//!   is kept literal.
//! - Integers print as-is. Floats always print with a `.` (e.g. `1.0`, `0.5`,
//!   `10000000000.0`) so the output re-lexes as a `Float` token. Negative zero prints
//!   as `-0.0`. Non-finite values cannot be written as Nova literals and never come
//!   out of the lexer; the formatter guards them by emitting `0.0`.
//! - Parentheses are emitted only where they are required to preserve the AST under
//!   the parser's precedence table (lowest to highest):
//!
//!   ```text
//!   ..  <  ||  <  &&  <  |  <  ^  <  &  <  == !=  <  < <= > >=  <  << >>  <  + -  <  * / %  <  unary - ! ~  <  postfix () []  <  primary
//!   ```
//!
//!   All binary operators are left-associative, so an equal-precedence child on the
//!   right gets parentheses (`a - (b - c)`), while the same child on the left does
//!   not (`(a - b) - c` prints `a - b - c`). `..` is non-associative-ish: its operands
//!   parse at the `||` level, so a nested range on either side is parenthesized
//!   (`(a..b)..c`) while `||`/`&&`/... operands need no parentheses (`a || b..c`).
//!
//! Formatting is idempotent (`format(format(x)) == format(x)`), reparseable, and
//! AST-preserving: re-parsing the formatted output yields the same AST (ignoring
//! source line numbers).
//!
//! # Integrator note (v0.3 AST additions)
//!
//! When new `Expr` / `Stmt` / `AssignOp` variants are added to `ast.rs`, add arms in:
//! `expr_prec`, `fmt_expr_bare`, `same_expr` (all in this file), the `Stmt::For`
//! arm of `Fmt::stmt` (for a new `index` field), the `AssignOp` match in
//! `Fmt::stmt`, `stmt_start_line`, and `same_stmt`.

use crate::ast::{AssignOp, AssignTarget, BinOp, Expr, LetKind, MatchArm, Pattern, PatternList, Stmt, TypeHint, UnOp};
use crate::parser::Annotation;
use std::collections::{HashMap, VecDeque};

/// Format Nova source text. Lex and parse errors propagate as `Err`.
///
/// A non-empty (or comment-bearing) program ends with a single `\n`; a
/// whitespace-only program formats to the empty string. Comments are preserved
/// best-effort (see module docs).
pub fn format_source(src: &str) -> Result<String, String> {
    // Iterate to a fixpoint: the f-string re-sugar gate depends on comments and
    // braces recovered from the text, so a single pass may not be stable.
    let mut cur = src.to_string();
    for _ in 0..8 {
        let next = format_once(&cur)?;
        if next == cur {
            return Ok(next);
        }
        cur = next;
    }
    Ok(cur)
}

fn format_once(src: &str) -> Result<String, String> {
    let tokens = crate::lexer::lex(src)?;
    let (stmts, annotations) = crate::parser::parse_program_with_annotation_slots(tokens)?;
    let (comments, braces) = scan_source(src);
    let raw_lits = scan_special_literals(src);
    Ok(render_checked(&stmts, &annotations, &comments, &braces, &raw_lits))
}

/// Format a slice of top-level statements at indent 0.
///
/// Each statement is terminated by `\n`; a blank line is inserted between a
/// top-level `fn` definition and its neighbouring top-level statements.
/// Comments cannot be recovered from an AST-only input; use `format_source` to
/// preserve them.
#[allow(dead_code)]
pub fn format_stmts(stmts: &[Stmt]) -> String {
    render_checked(stmts, &[], &[], &[], &RawLits::default())
}

// ---------------------------------------------------------------------------
// Source scanner: comments (outside strings) + structural brace line pairs
// ---------------------------------------------------------------------------

/// One comment found in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Comment {
    /// 1-based line on which the comment starts.
    line: usize,
    /// True when only whitespace precedes the comment on its line.
    standalone: bool,
    /// Raw comment text (`//...` or `/*...*/`), trailing whitespace trimmed.
    raw: String,
}

/// Scan `src` (already validated by the lexer) for comments and block braces.
///
/// Returns `(comments in source order, (open_line, close_line) brace pairs in
/// open order)`. Strings â€” plain and f-strings, including escapes and nested
/// interpolations â€” are skipped so `//`, `/*` and braces inside them are
/// ignored. Never panics.
fn scan_source(src: &str) -> (Vec<Comment>, Vec<(usize, usize)>) {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut line_has_code = false;
    let mut comments: Vec<Comment> = Vec::new();
    let mut brace_stack: Vec<(usize, usize)> = Vec::new(); // (open order, open line)
    let mut open_order = 0usize;
    let mut brace_closes: Vec<(usize, usize, usize)> = Vec::new(); // (order, open line, close line)

    while i < n {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            line_has_code = false;
            i += 1;
            continue;
        }
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }
        // Line comment.
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            let start_line = line;
            let standalone = !line_has_code;
            let mut raw = String::from("//");
            i += 2;
            while i < n && chars[i] != '\n' && chars[i] != '\r' {
                raw.push(chars[i]);
                i += 1;
            }
            // Consume a trailing CR of CRLF (not part of the comment text).
            comments.push(Comment {
                line: start_line,
                standalone,
                raw: raw.trim_end().to_string(),
            });
            continue;
        }
        // Block comment.
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            let start_line = line;
            let standalone = !line_has_code;
            let mut raw = String::from("/*");
            i += 2;
            while i < n {
                if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                    raw.push_str("*/");
                    i += 2;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                    line_has_code = false;
                }
                raw.push(chars[i]);
                i += 1;
            }
            comments.push(Comment {
                line: start_line,
                standalone,
                raw: raw.trim_end().to_string(),
            });
            continue;
        }
        // Raw string literal: r"..." keeps backslashes literal.
        if c == 'r' && i + 1 < n && chars[i + 1] == '"' {
            line_has_code = true;
            i += 2;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    break;
                }
                if ch == '\n' {
                    line += 1;
                    line_has_code = false;
                }
                i += 1;
            }
            continue;
        }
        // Plain string literal.
        if c == '"' {
            line_has_code = true;
            i += 1;
            while i < n {
                let ch = chars[i];
                if ch == '\\' {
                    i = (i + 2).min(n);
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                if ch == '\n' {
                    line += 1;
                    line_has_code = false;
                }
                i += 1;
            }
            continue;
        }
        // f-string literal (mirrors the lexer's string / interpolation scanning).
        if c == 'f' && i + 1 < n && chars[i + 1] == '"' {
            line_has_code = true;
            i += 2;
            while i < n {
                let ch = chars[i];
                if ch == '\\' {
                    i = (i + 2).min(n);
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                if ch == '{' {
                    i += 1;
                    #[derive(Clone, Copy, PartialEq, Eq)]
                    enum InterpStr {
                        None,
                        Plain,
                        Escaped,
                    }
                    let mut depth = 1usize;
                    let mut str_state = InterpStr::None;
                    while i < n && depth > 0 {
                        let cch = chars[i];
                        if cch == '\n' {
                            line += 1;
                            line_has_code = false;
                        }
                        match str_state {
                            InterpStr::Plain => {
                                if cch == '\\' && i + 1 < n {
                                    i += 2;
                                    continue;
                                }
                                if cch == '"' {
                                    str_state = InterpStr::None;
                                }
                                i += 1;
                            }
                            InterpStr::Escaped => {
                                if cch == '\\'
                                    && i + 2 < n
                                    && chars[i + 1] == '\\'
                                    && chars[i + 2] == '"'
                                {
                                    i += 3;
                                    continue;
                                }
                                if cch == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                    str_state = InterpStr::None;
                                    i += 2;
                                    continue;
                                }
                                if cch == '\\' && i + 1 < n {
                                    i += 2;
                                    continue;
                                }
                                if cch == '"' {
                                    i += 1;
                                    break;
                                }
                                i += 1;
                            }
                            InterpStr::None => {
                                if cch == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                    str_state = InterpStr::Escaped;
                                    i += 2;
                                    continue;
                                }
                                match cch {
                                    '"' => {
                                        str_state = InterpStr::Plain;
                                        i += 1;
                                    }
                                    '{' => {
                                        depth += 1;
                                        i += 1;
                                    }
                                    '}' => {
                                        depth -= 1;
                                        i += 1;
                                    }
                                    _ => {
                                        i += 1;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                if ch == '\n' {
                    line += 1;
                    line_has_code = false;
                }
                i += 1;
            }
            continue;
        }
        // Ordinary code character.
        line_has_code = true;
        if c == '{' {
            brace_stack.push((open_order, line));
            open_order += 1;
        } else if c == '}' {
            if let Some((ord, open_line)) = brace_stack.pop() {
                brace_closes.push((ord, open_line, line));
            }
        }
        i += 1;
    }

    brace_closes.sort_by_key(|&(ord, _, _)| ord);
    let braces: Vec<(usize, usize)> = brace_closes
        .into_iter()
        .map(|(_, open_line, close_line)| (open_line, close_line))
        .collect();
    (comments, braces)
}

// ---------------------------------------------------------------------------
// Rendering pipeline with the f-string roundtrip gate
// ---------------------------------------------------------------------------

fn annotations_to_entries(annotations: &[(usize, String, Annotation)]) -> Vec<AnnEntry> {
    annotations
        .iter()
        .map(|(line, key, ann)| AnnEntry {
            line: *line,
            key: key.clone(),
            ann: ann.clone(),
            used: false,
        })
        .collect()
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum LitKey {
    Int(i64),
    Float(u64),
    Str(String),
}

type RawLits = HashMap<LitKey, VecDeque<Option<String>>>;

/// Rescan `src` for literal spellings that `ast::Expr` erases: hex/bin/oct
/// ints, `_`-separated ints/floats, raw strings `r"..."`, and strings with
/// `\xHH` or `\u{...}` escapes. Plain canonical literals enqueue `None` so a
/// plain literal earlier in the file never steals a later special spelling
/// with the same decoded value.
fn scan_special_literals(src: &str) -> RawLits {
    let mut out: RawLits = HashMap::new();
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    if n > 0 && chars[0] == '\u{feff}' {
        i = 1;
    }
    let push_lit = |map: &mut RawLits, key: LitKey, raw: Option<String>| {
        map.entry(key).or_default().push_back(raw);
    };
    let scan_esc = |chars: &[char], idx: &mut usize| -> Option<(char, bool)> {
        let n = chars.len();
        if *idx >= n {
            return None;
        }
        let e = chars[*idx];
        *idx += 1;
        match e {
            'n' => Some(('\n', false)),
            't' => Some(('\t', false)),
            'r' => Some(('\r', false)),
            '\\' => Some(('\\', false)),
            '"' => Some(('"', false)),
            '0' => Some(('\0', false)),
            '\'' => Some(('\'', false)),
            '{' => Some(('{', false)),
            '}' => Some(('}', false)),
            'x' if *idx + 1 < n => {
                let hs: String = chars[*idx..*idx + 2].iter().collect();
                *idx += 2;
                let code = u32::from_str_radix(&hs, 16).ok()?;
                Some((char::from_u32(code)?, true))
            }
            'u' if *idx < n && chars[*idx] == '{' => {
                *idx += 1;
                let mut hs = String::new();
                while *idx < n && chars[*idx] != '}' {
                    hs.push(chars[*idx]);
                    *idx += 1;
                }
                if *idx >= n || chars[*idx] != '}' {
                    return None;
                }
                *idx += 1;
                let code = u32::from_str_radix(&hs, 16).ok()?;
                Some((char::from_u32(code)?, true))
            }
            _ => None,
        }
    };
    fn scan_slice(
        chars: &[char],
        out: &mut RawLits,
        push_lit: &impl Fn(&mut RawLits, LitKey, Option<String>),
        scan_esc: &impl Fn(&[char], &mut usize) -> Option<(char, bool)>,
    ) {
        let n = chars.len();
        let mut i = 0usize;
        while i < n {
            let c = chars[i];
            if c == '/' && i + 1 < n && chars[i + 1] == '/' {
                i += 2;
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if c == '/' && i + 1 < n && chars[i + 1] == '*' {
                i += 2;
                while i < n {
                    if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            if c == 'r' && i + 1 < n && chars[i + 1] == '"' {
                let start = i;
                i += 2;
                let mut val = String::new();
                while i < n && chars[i] != '"' {
                    val.push(chars[i]);
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
                let raw: String = chars[start..i].iter().collect();
                push_lit(out, LitKey::Str(val), Some(raw));
                continue;
            }
            if c == 'f' && i + 1 < n && chars[i + 1] == '"' {
                let start = i + 1;
                i += 2;
                let mut val = String::new();
                let mut has_special = false;
                let mut has_expr = false;
                while i < n {
                    let ch = chars[i];
                    if ch == '"' {
                        i += 1;
                        break;
                    }
                    if ch == '\\' {
                        i += 1;
                        if let Some((dc, sp)) = scan_esc(chars, &mut i) {
                            val.push(dc);
                            has_special |= sp;
                        }
                        continue;
                    }
                    if ch == '{' {
                        has_expr = true;
                        i += 1;
                        let expr_start = i;
                        let mut depth = 1usize;
                        let mut in_plain = false;
                        let mut in_esc = false;
                        while i < n && depth > 0 {
                            let cc = chars[i];
                            if in_plain {
                                if cc == '\\' && i + 1 < n {
                                    i += 2;
                                    continue;
                                }
                                if cc == '"' {
                                    in_plain = false;
                                }
                                i += 1;
                            } else if in_esc {
                                if cc == '\\' && i + 2 < n && chars[i + 1] == '\\' && chars[i + 2] == '"' {
                                    i += 3;
                                    continue;
                                }
                                if cc == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                    in_esc = false;
                                    i += 2;
                                    continue;
                                }
                                i += 1;
                            } else if cc == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                in_esc = true;
                                i += 2;
                            } else if cc == '"' {
                                in_plain = true;
                                i += 1;
                            } else if cc == '{' {
                                depth += 1;
                                i += 1;
                            } else if cc == '}' {
                                depth -= 1;
                                if depth == 0 {
                                    // Unescape `\"` inside interpolation expressions before recursing.
                                    let inner: String = chars[expr_start..i].iter().collect();
                                    let unesc = inner.replace("\\\"", "\"").replace("\\\\", "\\");
                                    let ic: Vec<char> = unesc.chars().collect();
                                    scan_slice(&ic, out, push_lit, scan_esc);
                                    i += 1;
                                    break;
                                }
                                i += 1;
                            } else {
                                i += 1;
                            }
                        }
                        continue;
                    }
                    val.push(ch);
                    i += 1;
                }
                if !has_expr {
                    let raw: String = chars[start..i].iter().collect();
                    push_lit(out, LitKey::Str(val), if has_special { Some(raw) } else { None });
                }
                continue;
            }
            if c == '"' {
                let start = i;
                i += 1;
                let mut val = String::new();
                let mut has_special = false;
                while i < n {
                    let ch = chars[i];
                    if ch == '"' {
                        i += 1;
                        break;
                    }
                    if ch == '\\' {
                        i += 1;
                        if let Some((dc, sp)) = scan_esc(chars, &mut i) {
                            val.push(dc);
                            has_special |= sp;
                        }
                        continue;
                    }
                    val.push(ch);
                    i += 1;
                }
                let raw: String = chars[start..i].iter().collect();
                push_lit(out, LitKey::Str(val), if has_special { Some(raw) } else { None });
                continue;
            }
            if c.is_ascii_digit() {
                let start = i;
                if c == '0' && i + 1 < n && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                    let radix = match chars[i + 1] {
                        'x' | 'X' => 16,
                        'b' | 'B' => 2,
                        _ => 8,
                    };
                    i += 2;
                    let mut digits = String::new();
                    while i < n && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
                        if chars[i] != '_' {
                            digits.push(chars[i]);
                        }
                        i += 1;
                    }
                    if let Ok(u) = u64::from_str_radix(&digits, radix) {
                        let raw: String = chars[start..i].iter().collect();
                        push_lit(out, LitKey::Int(u as i64), Some(raw));
                    }
                    continue;
                }
                let mut has_sep = false;
                while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    has_sep |= chars[i] == '_';
                    i += 1;
                }
                let mut is_float = false;
                if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    is_float = true;
                    i += 1;
                    while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        has_sep |= chars[i] == '_';
                        i += 1;
                    }
                }
                if i < n && (chars[i] == 'e' || chars[i] == 'E') {
                    let mut j = i + 1;
                    if j < n && (chars[j] == '+' || chars[j] == '-') {
                        j += 1;
                    }
                    if j < n && chars[j].is_ascii_digit() {
                        is_float = true;
                        i = j;
                        while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                            has_sep |= chars[i] == '_';
                            i += 1;
                        }
                    }
                }
                let raw: String = chars[start..i].iter().collect();
                let clean: String = raw.chars().filter(|&ch| ch != '_').collect();
                if is_float {
                    if let Ok(f) = clean.parse::<f64>() {
                        push_lit(out, LitKey::Float(f.to_bits()), if has_sep { Some(raw) } else { None });
                    }
                } else if let Ok(v) = clean.parse::<i64>() {
                    push_lit(out, LitKey::Int(v), if has_sep { Some(raw) } else { None });
                }
                continue;
            }
            if c.is_ascii_alphabetic() || c == '_' {
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                continue;
            }
            i += 1;
        }
    }
    let _ = i;
    scan_slice(&chars, &mut out, &push_lit, &scan_esc);
    out
}

fn render_checked(
    stmts: &[Stmt],
    annotations: &[(usize, String, Annotation)],
    comments: &[Comment],
    braces: &[(usize, usize)],
    raw_lits: &RawLits,
) -> String {
    let mut rl = raw_lits.clone();
    render_checked_entries(stmts, annotations_to_entries(annotations), comments, braces, &mut rl).0
}

/// Render `stmts` with the f-string re-sugar gate and return the chosen text
/// together with the annotation entries of the pass that produced it. The
/// `used` flags tell the caller which hints were emitted, so a nested body
/// can propagate consumption back to the enclosing formatter.
fn render_checked_entries(
    stmts: &[Stmt],
    entries: Vec<AnnEntry>,
    comments: &[Comment],
    braces: &[(usize, usize)],
    raw_lits: &mut RawLits,
) -> (String, Vec<AnnEntry>) {
    let mut plain_lits = raw_lits.clone();
    let (plain, plain_entries) =
        render_entries(stmts, entries.clone(), comments, braces, false, &mut plain_lits);
    let mut sugar_lits = raw_lits.clone();
    let (sugar, sugar_entries) =
        render_entries(stmts, entries, comments, braces, true, &mut sugar_lits);
    if sugar != plain {
        // Accept the re-sugared form only when it re-parses to the identical
        // AST and re-formats byte-identically.
        if let Ok(tokens) = crate::lexer::lex(&sugar) {
            if let Ok((stmts2, ann2)) = crate::parser::parse_program_with_annotation_slots(tokens) {
                if same_stmts(stmts, &stmts2) {
                    let (c2, b2) = scan_source(&sugar);
                    let mut rl2 = scan_special_literals(&sugar);
                    let (again, _) = render_entries(
                        &stmts2,
                        annotations_to_entries(&ann2),
                        &c2,
                        &b2,
                        true,
                        &mut rl2,
                    );
                    if again == sugar {
                        *raw_lits = sugar_lits;
                        return (sugar, sugar_entries);
                    }
                }
            }
        }
    }
    *raw_lits = plain_lits;
    (plain, plain_entries)
}

fn render_entries(
    stmts: &[Stmt],
    entries: Vec<AnnEntry>,
    comments: &[Comment],
    braces: &[(usize, usize)],
    sugar: bool,
    raw_lits: &mut RawLits,
) -> (String, Vec<AnnEntry>) {
    let mut f = Fmt {
        out: String::new(),
        depth: 0,
        comments: comments.iter().cloned().collect(),
        braces: braces.to_vec(),
        brace_idx: 0,
        sugar,
        annotations: entries,
        raw_lits: std::mem::take(raw_lits),
    };
    for (i, stmt) in stmts.iter().enumerate() {
        if i > 0
            && (matches!(stmt, Stmt::Fn { .. }) || matches!(stmts[i - 1], Stmt::Fn { .. }))
        {
            f.out.push('\n');
        }
        f.stmt(stmt);
    }
    // Any comments left over (trailing file comments, or comments that could
    // not be attached anywhere) are emitted at top level â€” never dropped.
    while let Some(c) = f.comments.pop_front() {
        f.emit_comment_raw(&c);
    }
    *raw_lits = f.raw_lits;
    (f.out, f.annotations)
}

// ---------------------------------------------------------------------------
// Structural AST equality (ignores source line numbers) â€” used to gate the
// f-string re-sugar rewrite.
// ---------------------------------------------------------------------------

fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Int(x), Expr::Int(y)) => x == y,
        (Expr::Float(x), Expr::Float(y)) => x.to_bits() == y.to_bits(),
        (Expr::Str(x), Expr::Str(y)) => x == y,
        (Expr::Bool(x), Expr::Bool(y)) => x == y,
        (Expr::Nil, Expr::Nil) => true,
        (Expr::Var(x), Expr::Var(y)) => x == y,
        (
            Expr::Unary {
                op: o1, expr: e1, ..
            },
            Expr::Unary {
                op: o2, expr: e2, ..
            },
        ) => o1 == o2 && same_expr(e1, e2),
        (
            Expr::Binary {
                op: o1,
                left: l1,
                right: r1,
                ..
            },
            Expr::Binary {
                op: o2,
                left: l2,
                right: r2,
                ..
            },
        ) => o1 == o2 && same_expr(l1, l2) && same_expr(r1, r2),
        (
            Expr::Call {
                callee: c1, args: a1, ..
            },
            Expr::Call {
                callee: c2, args: a2, ..
            },
        ) => {
            same_expr(c1, c2)
                && a1.len() == a2.len()
                && a1.iter().zip(a2.iter()).all(|(x, y)| same_expr(x, y))
        }
        (
            Expr::Index {
                target: t1, index: i1, ..
            },
            Expr::Index {
                target: t2, index: i2, ..
            },
        ) => same_expr(t1, t2) && same_expr(i1, i2),
        (
            Expr::MethodCall {
                target: t1,
                method: m1,
                args: a1,
                ..
            },
            Expr::MethodCall {
                target: t2,
                method: m2,
                args: a2,
                ..
            },
        ) => {
            m1 == m2
                && same_expr(t1, t2)
                && a1.len() == a2.len()
                && a1.iter().zip(a2.iter()).all(|(x, y)| same_expr(x, y))
        }
        (Expr::Array(x), Expr::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| same_expr(p, q))
        }
        (Expr::Range(l1, r1), Expr::Range(l2, r2)) => {
            same_expr(l1, l2) && r1.inclusive == r2.inclusive && same_expr(r1, r2)
        }
        (Expr::MapLit(x, _), Expr::MapLit(y, _)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((k1, v1), (k2, v2))| same_expr(k1, k2) && same_expr(v1, v2))
        }
        (
            Expr::Ternary {
                cond: c1,
                then_expr: t1,
                else_expr: e1,
                ..
            },
            Expr::Ternary {
                cond: c2,
                then_expr: t2,
                else_expr: e2,
                ..
            },
        ) => same_expr(c1, c2) && same_expr(t1, t2) && same_expr(e1, e2),
        (
            Expr::FnLit {
                params: p1,
                body: b1,
                ..
            },
            Expr::FnLit {
                params: p2,
                body: b2,
                ..
            },
        ) => p1 == p2 && format!("{:?}", b1) == format!("{:?}", b2),
        (
            Expr::Match {
                scrutinee: s1,
                arms: a1,
                ..
            },
            Expr::Match {
                scrutinee: s2,
                arms: a2,
                ..
            },
        ) => same_expr(s1, s2) && format!("{:?}", a1) == format!("{:?}", a2),
        _ => false,
    }
}

fn same_target(a: &AssignTarget, b: &AssignTarget) -> bool {
    match (a, b) {
        (AssignTarget::Var(x), AssignTarget::Var(y)) => x == y,
        (
            AssignTarget::Index {
                target: t1,
                index: i1,
            },
            AssignTarget::Index {
                target: t2,
                index: i2,
            },
        ) => same_expr(t1, t2) && same_expr(i1, i2),
        _ => false,
    }
}

fn same_stmt(a: &Stmt, b: &Stmt) -> bool {
    match (a, b) {
        (
            Stmt::Let {
                name: n1,
                init: i1,
                kind: k1,
                ..
            },
            Stmt::Let {
                name: n2,
                init: i2,
                kind: k2,
                ..
            },
        ) => n1 == n2 && k1 == k2 && same_expr(i1, i2),
        (
            Stmt::Fn {
                name: n1,
                params: p1,
                body: b1,
                ..
            },
            Stmt::Fn {
                name: n2,
                params: p2,
                body: b2,
                ..
            },
        ) => n1 == n2 && p1 == p2 && same_stmts(b1, b2),
        (
            Stmt::If {
                cond: c1,
                then: t1,
                els: e1,
                ..
            },
            Stmt::If {
                cond: c2,
                then: t2,
                els: e2,
                ..
            },
        ) => {
            same_expr(c1, c2)
                && same_stmts(t1, t2)
                && match (e1, e2) {
                    (None, None) => true,
                    (Some(x), Some(y)) => same_stmts(x, y),
                    _ => false,
                }
        }
        (
            Stmt::While {
                cond: c1,
                body: b1,
                label: l1,
                ..
            },
            Stmt::While {
                cond: c2,
                body: b2,
                label: l2,
                ..
            },
        ) => l1 == l2 && same_expr(c1, c2) && same_stmts(b1, b2),
        (
            Stmt::For {
                index: x1,
                var: v1,
                iter: i1,
                body: b1,
                label: l1,
                ..
            },
            Stmt::For {
                index: x2,
                var: v2,
                iter: i2,
                body: b2,
                label: l2,
                ..
            },
        ) => x1 == x2 && v1 == v2 && l1 == l2 && same_expr(i1, i2) && same_stmts(b1, b2),
        (Stmt::Return { value: v1, .. }, Stmt::Return { value: v2, .. }) => match (v1, v2) {
            (None, None) => true,
            (Some(x), Some(y)) => same_expr(x, y),
            _ => false,
        },
        (Stmt::Break { label: a, .. }, Stmt::Break { label: b, .. }) => a == b,
        (Stmt::Continue { label: a, .. }, Stmt::Continue { label: b, .. }) => a == b,
        (
            Stmt::Assign {
                target: t1,
                op: o1,
                value: v1,
                ..
            },
            Stmt::Assign {
                target: t2,
                op: o2,
                value: v2,
                ..
            },
        ) => o1 == o2 && same_target(t1, t2) && same_expr(v1, v2),
        (Stmt::ExprStmt { expr: e1, .. }, Stmt::ExprStmt { expr: e2, .. }) => {
            same_expr(e1, e2)
        }
        (Stmt::Throw { value: v1, .. }, Stmt::Throw { value: v2, .. }) => same_expr(v1, v2),
        (
            Stmt::Try {
                body: b1,
                catch_name: n1,
                catch_body: c1,
                ..
            },
            Stmt::Try {
                body: b2,
                catch_name: n2,
                catch_body: c2,
                ..
            },
        ) => n1 == n2 && same_stmts(b1, b2) && same_stmts(c1, c2),
        (Stmt::Block(x), Stmt::Block(y)) => same_stmts(x, y),
        (
            Stmt::Import {
                path: p1,
                alias: a1,
                names: n1,
                ..
            },
            Stmt::Import {
                path: p2,
                alias: a2,
                names: n2,
                ..
            },
        ) => p1 == p2 && a1 == a2 && n1 == n2,
        _ => false,
    }
}

fn same_stmts(a: &[Stmt], b: &[Stmt]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| same_stmt(x, y))
}

// ---------------------------------------------------------------------------
// Precedence levels (higher binds tighter) â€” mirrors parser.rs exactly.
// ---------------------------------------------------------------------------

const PREC_TERNARY: u8 = 0;
const PREC_RANGE: u8 = 1;
const PREC_OR: u8 = 2;
const PREC_AND: u8 = 3;
const PREC_BIT_OR: u8 = 4;
const PREC_BIT_XOR: u8 = 5;
const PREC_BIT_AND: u8 = 6;
const PREC_EQ: u8 = 7;
const PREC_CMP: u8 = 8;
const PREC_SHIFT: u8 = 9;
const PREC_TERM: u8 = 10;
const PREC_FACTOR: u8 = 11;
const PREC_UNARY: u8 = 12;
const PREC_POW: u8 = 13;
const PREC_POSTFIX: u8 = 14;
const PREC_PRIMARY: u8 = 15;

fn binop_prec(op: BinOp) -> u8 {
    match op {
        BinOp::Coalesce => PREC_OR - 1,
        BinOp::Or => PREC_OR,
        BinOp::And => PREC_AND,
        BinOp::BitOr => PREC_BIT_OR,
        BinOp::BitXor => PREC_BIT_XOR,
        BinOp::BitAnd => PREC_BIT_AND,
        BinOp::Eq | BinOp::Ne => PREC_EQ,
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => PREC_CMP,
        BinOp::Shl | BinOp::Shr => PREC_SHIFT,
        BinOp::Add | BinOp::Sub => PREC_TERM,
        BinOp::Mul | BinOp::Div | BinOp::Mod => PREC_FACTOR,
        BinOp::Pow => PREC_POW,
    }
}

fn binop_str(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::Coalesce => "??",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::BitAnd => "&",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::Pow => "**",
    }
}

fn expr_prec(e: &Expr) -> u8 {
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Bool(_)
        | Expr::Nil
        | Expr::Var(_)
        | Expr::Array(_)
        | Expr::FnLit { .. }
        | Expr::Match { .. }
        | Expr::MapLit(..) => PREC_PRIMARY,
        Expr::Unary { .. } => PREC_UNARY,
        Expr::Binary { op, .. } => binop_prec(*op),
        Expr::Call { .. }
        | Expr::Index { .. }
        | Expr::OptIndex { .. }
        | Expr::MethodCall { .. } => PREC_POSTFIX,
        Expr::Range(_, _) => PREC_RANGE,
        Expr::Ternary { .. } => PREC_TERNARY,
    }
}

// ---------------------------------------------------------------------------
// Expression formatting
// ---------------------------------------------------------------------------

/// State threaded through expression formatting: `sugar` selects the
/// f-string re-sugar pass, and `annotations` is the parser's annotation table,
/// shared with the enclosing `Fmt` so statements nested in expression bodies
/// (lambda bodies, match block arms) consume the hints recorded for them in
/// source order.
struct ExprCtx<'a> {
    sugar: bool,
    annotations: &'a mut Vec<AnnEntry>,
    raw_lits: &'a mut RawLits,
}

/// Render the statements of an expression-nested block (lambda body or match
/// block arm) through the same pipeline as top-level statements, sharing the
/// annotation table so type hints inside the body are re-emitted. The updated
/// entries (with the `used` flags of the chosen pass) are written back to `cx`.
fn render_stmt_body(stmts: &[Stmt], cx: &mut ExprCtx) -> String {
    let entries = std::mem::take(cx.annotations);
    let (out, entries) = render_checked_entries(stmts, entries, &[], &[], cx.raw_lits);
    *cx.annotations = entries;
    out
}

fn fmt_expr(e: &Expr, cx: &mut ExprCtx) -> String {
    fmt_expr_prec(e, 0, cx)
}

/// Format `e`, wrapping it in parentheses when its precedence is below `min`.
fn fmt_expr_prec(e: &Expr, min: u8, cx: &mut ExprCtx) -> String {
    let bare = fmt_expr_bare(e, cx);
    if expr_prec(e) < min {
        format!("({})", bare)
    } else {
        bare
    }
}

/// Format a match-arm pattern. Patterns parse below the bitwise-or level, so a
/// top-level `|` expression (only reachable through parentheses in source)
/// must keep its parentheses or it would reparse as two patterns.
fn fmt_pattern(p: &Expr, cx: &mut ExprCtx) -> String {
    let min = if matches!(
        p,
        Expr::Binary {
            op: BinOp::BitOr,
            ..
        }
    ) {
        PREC_BIT_OR + 1
    } else {
        PREC_RANGE
    };
    fmt_expr_prec(p, min, cx)
}

/// Format a match arm's value: the plain body expression, or a block arm
/// rendered on one line as `{ stmt; ... trailing }`.
///
/// Statements are rendered by the statement formatter and their lines
/// collapsed onto one line. Expression statements keep their `;`, so the
/// result cannot be mistaken for a map literal (the parser tries that reading
/// first) except for the exact `{ x }` single-expression form, which reparses
/// as the same block.
fn fmt_arm_body(arm: &MatchArm, cx: &mut ExprCtx) -> String {
    let Some(stmts) = &arm.block else {
        return fmt_expr(&arm.body, cx);
    };
    let mut parts: Vec<String> = render_stmt_body(stmts, cx)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    parts.push(fmt_expr(&arm.body, cx));
    format!("{{ {} }}", parts.join(" "))
}

fn take_raw_lit(map: &mut RawLits, key: LitKey) -> Option<String> {
    map.get_mut(&key)?.pop_front().flatten()
}

fn fmt_expr_bare(e: &Expr, cx: &mut ExprCtx) -> String {
    match e {
        Expr::Int(i) => take_raw_lit(cx.raw_lits, LitKey::Int(*i)).unwrap_or_else(|| i.to_string()),
        Expr::Float(f) => take_raw_lit(cx.raw_lits, LitKey::Float(f.to_bits()))
            .unwrap_or_else(|| float_literal(*f)),
        Expr::Str(s) => take_raw_lit(cx.raw_lits, LitKey::Str(s.clone()))
            .unwrap_or_else(|| quote_string(s)),
        Expr::Bool(b) => b.to_string(),
        Expr::Nil => "nil".to_string(),
        Expr::Var(name) => name.clone(),
        Expr::Unary { op, expr, .. } => {
            let op_str = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
                UnOp::BitNot => "~",
            };
            let operand = fmt_expr_prec(expr, PREC_UNARY, cx);
            if matches!(expr.as_ref(), Expr::Unary { .. }) {
                // Keep `- -x` / `! !x` readable; `--x` lexes the same but looks wrong.
                format!("{} {}", op_str, operand)
            } else {
                format!("{}{}", op_str, operand)
            }
        }
        Expr::Binary {
            op, left, right, ..
        } => {
            if *op == BinOp::Add && cx.sugar {
                if let Some(fs) = try_format_fstring(e, cx) {
                    return fs;
                }
            }
            if matches!(op, BinOp::Pow) {
                // Right-associative: equal precedence is fine on the right;
                // the left operand is parsed at postfix level.
                let l = fmt_expr_prec(left, PREC_POSTFIX, cx);
                let r = fmt_expr_prec(right, PREC_POW, cx);
                format!("{} ** {}", l, r)
            } else {
                let p = binop_prec(*op);
                // Left-associative: equal precedence is fine on the left, must be
                // parenthesized on the right to preserve the tree shape.
                let l = fmt_expr_prec(left, p, cx);
                let r = fmt_expr_prec(right, p + 1, cx);
                format!("{} {} {}", l, binop_str(*op), r)
            }
        }
        Expr::Call { callee, args, .. } => {
            let c = fmt_expr_prec(callee, PREC_POSTFIX, cx);
            let mut rendered: Vec<String> = Vec::with_capacity(args.len());
            for a in args {
                rendered.push(fmt_expr(a, cx));
            }
            format!("{}({})", c, rendered.join(", "))
        }
        Expr::MethodCall {
            target,
            method,
            args,
            ..
        } => {
            let t = fmt_expr_prec(target, PREC_POSTFIX, cx);
            let mut rendered: Vec<String> = Vec::with_capacity(args.len());
            for a in args {
                rendered.push(fmt_expr(a, cx));
            }
            format!("{}.{}({})", t, method, rendered.join(", "))
        }
        Expr::OptIndex { target, index, .. } => {
            let t = fmt_expr_prec(target, PREC_POSTFIX, cx);
            if let Expr::Str(field) = index.as_ref() {
                let mut cs = field.chars();
                let ok_ident = matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
                    && cs.all(|c| c.is_ascii_alphanumeric() || c == '_');
                if ok_ident {
                    return format!("{}?.{}", t, field);
                }
            }
            let i = fmt_expr(index, cx);
            format!("{}?.[{}]", t, i)
        }
        Expr::Index { target, index, .. } => {
            let t = fmt_expr_prec(target, PREC_POSTFIX, cx);
            let i = fmt_expr(index, cx);
            format!("{}[{}]", t, i)
        }
        Expr::Array(items) => {
            let mut rendered: Vec<String> = Vec::with_capacity(items.len());
            for i in items {
                rendered.push(fmt_expr(i, cx));
            }
            format!("[{}]", rendered.join(", "))
        }
        Expr::MapLit(pairs, _) => {
            let mut rendered: Vec<String> = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let ks = fmt_expr(k, cx);
                let vs = fmt_expr(v, cx);
                rendered.push(format!("{}: {}", ks, vs));
            }
            format!("{{{}}}", rendered.join(", "))
        }
        Expr::Range(l, r) => {
            // Range operands are parsed at the `||` level: a nested range needs
            // parentheses on either side, an `||`-level operand does not.
            let ls = fmt_expr_prec(l, PREC_OR, cx);
            let rs = fmt_expr_prec(r, PREC_OR, cx);
            // `..=` is kept verbatim: the end bound records which operator was
            // written, so an inclusive range never comes out as `a..b + 1`.
            let op = if r.inclusive { "..=" } else { ".." };
            format!("{}{}{}", ls, op, rs)
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            // `cond` is parsed at range level; both branches are full exprs.
            let c = fmt_expr_prec(cond, PREC_RANGE, cx);
            let t = fmt_expr_prec(then_expr, PREC_TERNARY, cx);
            let e = fmt_expr_prec(else_expr, PREC_TERNARY, cx);
            format!("{} ? {} : {}", c, t, e)
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            let sc = fmt_expr(scrutinee, cx);
            if arms.is_empty() {
                format!("match {} {{}}", sc)
            } else {
                let mut rendered: Vec<String> = Vec::with_capacity(arms.len());
                for arm in arms {
                    let pats = if arm.patterns.is_empty() {
                        "_".to_string()
                    } else {
                        let mut ps: Vec<String> = Vec::with_capacity(arm.patterns.len());
                        for p in &arm.patterns {
                            ps.push(fmt_pattern(p, cx));
                        }
                        ps.join(" | ")
                    };
                    let guard = match &arm.guard {
                        Some(g) => {
                            let gs = fmt_expr(g, cx);
                            format!(" if {}", gs)
                        }
                        None => String::new(),
                    };
                    let body = fmt_arm_body(arm, cx);
                    rendered.push(format!("{}{} => {}", pats, guard, body));
                }
                format!("match {} {{ {} }}", sc, rendered.join(", "))
            }
        }
        Expr::FnLit { params, body, .. } => {
            let inner = render_stmt_body(body, cx);
            let trimmed = inner.trim_end();
            let mut s = format!("fn({}) {{", params.join(", "));
            if !trimmed.is_empty() {
                s.push('\n');
                for l in trimmed.lines() {
                    if l.is_empty() {
                        s.push('\n');
                    } else {
                        s.push_str("    ");
                        s.push_str(l);
                        s.push('\n');
                    }
                }
            }
            s.push('}');
            s
        }
    }
}

/// Try to render an `Add` chain rooted at `e` as an `f"..."` literal.
///
/// Matches left-associative chains `((("" + x) + y) + z)` whose leftmost
/// operand is the empty string literal and which have at least one further
/// operand. Returns `None` for any other expression.
fn try_format_fstring(e: &Expr, cx: &mut ExprCtx) -> Option<String> {
    let mut rev_operands: Vec<&Expr> = Vec::new();
    let mut cur = e;
    loop {
        match cur {
            Expr::Binary {
                op: BinOp::Add,
                left,
                right,
                ..
            } => {
                rev_operands.push(right.as_ref());
                cur = left.as_ref();
            }
            _ => break,
        }
    }
    let Expr::Str(first) = cur else {
        return None;
    };
    if !first.is_empty() || rev_operands.is_empty() {
        return None;
    }
    rev_operands.reverse();
    let mut out = String::from("f\"");
    for operand in rev_operands {
        match operand {
            Expr::Str(s) => {
                for ch in s.chars() {
                    match ch {
                        '\\' => out.push_str("\\\\"),
                        '"' => out.push_str("\\\""),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        '\0' => out.push_str("\\0"),
                        '{' => out.push_str("\\{"),
                        '}' => out.push_str("\\}"),
                        other => out.push(other),
                    }
                }
            }
            other => {
                let inner = fmt_expr(other, cx);
                out.push('{');
                out.push_str(&inner);
                out.push('}');
            }
        }
    }
    out.push('"');
    Some(out)
}

/// Render an `f64` as a Nova float literal.
///
/// Rust's `Display` for `f64` never uses exponent notation and prints the
/// shortest decimal string that round-trips, so appending `.0` when no `.` is
/// present yields a literal the Nova lexer accepts and parses back to the
/// identical bit pattern. (Nova's lexer has no exponent syntax; if a formatted
/// value ever contained `e`/`E` it is left untouched because `Display` cannot
/// produce one.)
fn float_literal(f: f64) -> String {
    if !f.is_finite() {
        // `inf`/`NaN` have no Nova literal syntax and cannot be produced by the
        // lexer. Emit a lexable placeholder instead of an invalid token.
        return "0.0".to_string();
    }
    let mut s = format!("{}", f);
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        s.push_str(".0");
    }
    s
}

/// Quote a string value as a single-line Nova string literal.
fn quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            // Braces are escaped so a literal never reparses as interpolation.
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn fmt_assign_target(t: &AssignTarget, cx: &mut ExprCtx) -> String {
    match t {
        AssignTarget::Var(name) => name.clone(),
        AssignTarget::Index { target, index } => {
            let t = fmt_expr_prec(target, PREC_POSTFIX, cx);
            let i = fmt_expr(index, cx);
            format!("{}[{}]", t, i)
        }
    }
}

/// `'label: ` prefix for a labeled loop (empty when unlabeled).
fn label_prefix(label: &Option<String>) -> String {
    match label {
        Some(l) => format!("'{}: ", l),
        None => String::new(),
    }
}

/// Render one nested binding pattern (`x`, `[a, [b]]`, `{k: {z}}`).
fn fmt_bind_pattern(p: &Pattern) -> String {
    match p {
        Pattern::Name(n) => n.clone(),
        Pattern::Array(ps) => format!(
            "[{}]",
            ps.iter().map(fmt_bind_pattern).collect::<Vec<String>>().join(", ")
        ),
        Pattern::Map(es) => fmt_map_pattern(es),
    }
}

/// Render map-pattern entries; `{k: k}` collapses back to the `{k}` shorthand.
fn fmt_map_pattern(entries: &[(String, Pattern)]) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|(k, p)| match p {
            Pattern::Name(n) if n == k => k.clone(),
            _ => format!("{}: {}", k, fmt_bind_pattern(p)),
        })
        .collect();
    format!("{{{}}}", items.join(", "))
}

/// Render the top-level pattern list of a destructuring `let`.
fn fmt_pattern_list(p: &PatternList) -> String {
    if p.is_map() {
        let entries: Vec<(String, Pattern)> = p
            .keys()
            .iter()
            .cloned()
            .zip(p.parts().iter().cloned())
            .collect();
        fmt_map_pattern(&entries)
    } else {
        format!(
            "[{}]",
            p.parts()
                .iter()
                .map(fmt_bind_pattern)
                .collect::<Vec<String>>()
                .join(", ")
        )
    }
}

// ---------------------------------------------------------------------------
// Statement formatting
// ---------------------------------------------------------------------------

struct Fmt {
    out: String,
    depth: usize,
    /// Remaining comments in source order.
    comments: VecDeque<Comment>,
    /// Structural brace (open_line, close_line) pairs in open order.
    braces: Vec<(usize, usize)>,
    /// Cursor into `braces` (blocks are opened in source order).
    brace_idx: usize,
    /// Whether f-string re-sugar is enabled for this render.
    sugar: bool,
    /// Type annotations recovered by the parser, consumed as statements print.
    annotations: Vec<AnnEntry>,
    /// Preserved raw spellings for special numeric/string literals.
    raw_lits: RawLits,
}

/// One pending annotation, keyed by the annotated statement's source line and
/// bound name and consumed in source order.
#[derive(Clone)]
struct AnnEntry {
    line: usize,
    key: String,
    ann: Annotation,
    used: bool,
}

fn stmt_start_line(s: &Stmt) -> usize {
    match s {
        Stmt::Let { line, .. }
        | Stmt::Fn { line, .. }
        | Stmt::If { line, .. }
        | Stmt::While { line, .. }
        | Stmt::DoWhile { line, .. }
        | Stmt::For { line, .. }
        | Stmt::Return { line, .. }
        | Stmt::Break { line, .. }
        | Stmt::Continue { line, .. }
        | Stmt::Assign { line, .. }
        | Stmt::ExprStmt { line, .. }
        | Stmt::Throw { line, .. }
        | Stmt::Try { line, .. }
        | Stmt::Import { line, .. } => *line,
        Stmt::Block(_) => 0,
    }
}

/// `(a: int, b)` parameter list; `hints` is parallel to `params`.
fn fmt_param_list(params: &[String], hints: &[Option<TypeHint>]) -> String {
    params
        .iter()
        .enumerate()
        .map(|(i, p)| match hints.get(i).and_then(|h| h.as_ref()) {
            Some(h) => format!("{}: {}", p, h.display()),
            None => p.clone(),
        })
        .collect::<Vec<String>>()
        .join(", ")
}

impl Fmt {
    fn pad(&self) -> String {
        "    ".repeat(self.depth)
    }

    /// Take the annotation slot for the statement at `line` binding `key`.
    ///
    /// Slots arrive in source order (one per `let` / `const` / `fn`
    /// declaration, empty when unhinted) and statements are formatted in
    /// source order, so the next unused slot is consumed only when it matches
    /// this statement. That also covers same-line shadowing and keeps a hint
    /// inside a nested lambda body or match block arm from being attributed
    /// to an enclosing same-line statement that merely shares the name.
    fn take_annotation(&mut self, line: usize, key: &str) -> Option<Annotation> {
        let e = self.annotations.iter_mut().find(|e| !e.used)?;
        if e.line != line || e.key != key {
            return None;
        }
        e.used = true;
        Some(e.ann.clone())
    }

    /// Expression-formatting context over this formatter's sugar mode and
    /// annotation table.
    fn expr_cx(&mut self) -> ExprCtx<'_> {
        ExprCtx {
            sugar: self.sugar,
            annotations: &mut self.annotations,
            raw_lits: &mut self.raw_lits,
        }
    }

    /// Format expression `e`. Statements nested in the expression (lambda
    /// bodies, match block arms) consume their annotations from this
    /// formatter's table, in source order.
    fn expr(&mut self, e: &Expr) -> String {
        let mut cx = self.expr_cx();
        fmt_expr(e, &mut cx)
    }

    /// Consume the next structural brace pair, if any.
    fn open_block(&mut self) -> (usize, usize) {
        if let Some(&(open, close)) = self.braces.get(self.brace_idx) {
            self.brace_idx += 1;
            (open, close)
        } else {
            (0, 0)
        }
    }

    /// Emit a comment on its own line(s) at the current indentation. The first
    /// line gets the indent; continuation lines of a multi-line block comment
    /// are emitted verbatim (trailing whitespace trimmed) so the raw comment
    /// text round-trips unchanged.
    fn emit_comment_raw(&mut self, c: &Comment) {
        let raw = c.raw.trim_end();
        let mut first = true;
        for part in raw.split('\n') {
            let part = part.trim_end_matches('\r').trim_end();
            if first {
                self.out.push_str(&self.pad());
                self.out.push_str(part);
                first = false;
            } else {
                self.out.push_str(part);
            }
            self.out.push('\n');
        }
    }

    /// Flush comments that must appear before an output line whose source line
    /// is `src_line`: standalone comments at or before it, and stale trailing
    /// comments from earlier lines (demoted to standalone so they never block).
    fn flush_before(&mut self, src_line: usize) {
        if src_line == 0 {
            return;
        }
        while let Some(c) = self.comments.front() {
            let eligible = if c.standalone {
                c.line <= src_line
            } else {
                c.line < src_line
            };
            if eligible {
                let c = self.comments.pop_front().unwrap();
                self.emit_comment_raw(&c);
            } else {
                break;
            }
        }
    }

    /// Emit one indented line terminated by `\n`, attaching comments by source
    /// line: standalone comments before it, trailing comments on the same
    /// source line appended after the text.
    fn emit_line(&mut self, src_line: usize, text: &str) {
        self.flush_before(src_line);
        self.out.push_str(&self.pad());
        self.out.push_str(text);
        if src_line > 0 {
            while let Some(c) = self.comments.front() {
                if !c.standalone && c.line == src_line {
                    let c = self.comments.pop_front().unwrap();
                    self.out.push(' ');
                    self.out.push_str(c.raw.trim_end());
                } else {
                    break;
                }
            }
        }
        self.out.push('\n');
    }

    /// Write every statement in a block at one deeper indent level, flushing
    /// comments that sit between the last statement and the closing brace
    /// (source lines up to `close_line`) at the inner depth.
    fn block_body(&mut self, stmts: &[Stmt], close_line: usize) {
        self.depth += 1;
        for s in stmts {
            self.stmt(s);
        }
        if close_line > 0 {
            while let Some(c) = self.comments.front() {
                let eligible = if c.standalone {
                    c.line <= close_line
                } else {
                    c.line < close_line
                };
                if eligible {
                    let c = self.comments.pop_front().unwrap();
                    self.emit_comment_raw(&c);
                } else {
                    break;
                }
            }
        }
        self.depth -= 1;
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let {
                name,
                init,
                line,
                kind,
                ..
            } => {
                let ann = self.take_annotation(*line, name);
                let hint = match ann.as_ref().and_then(|a| a.hint.as_ref()) {
                    Some(h) => format!(": {}", h.display()),
                    None => String::new(),
                };
                let lhs = match kind {
                    LetKind::Plain => format!("let {}{}", name, hint),
                    LetKind::Const => format!("const {}{}", name, hint),
                    LetKind::Array(p) | LetKind::Map(p) => {
                        format!("let {}{}", fmt_pattern_list(p), hint)
                    }
                };
                let init_s = self.expr(init);
                let text = format!("{} = {};", lhs, init_s);
                self.emit_line(*line, &text);
            }
            Stmt::Fn {
                name, params, body, line, hints, ..
            } => {
                let ann = self.take_annotation(*line, name);
                let param_hints = ann
                    .as_ref()
                    .map(|a| a.param_hints.as_slice())
                    .unwrap_or(&[]);
                let ret = match ann.as_ref().and_then(|a| a.ret.as_ref()) {
                    Some(h) => format!(" -> {}", h.display()),
                    None => String::new(),
                };
                let tps = if !hints.type_params.is_empty() {
                    format!("<{}>", hints.type_params.join(", "))
                } else {
                    match ann.as_ref() {
                        Some(a) if !a.type_params.is_empty() => {
                            format!("<{}>", a.type_params.join(", "))
                        }
                        _ => String::new(),
                    }
                };
                let (_open, close) = self.open_block();
                let text = format!(
                    "fn {}{}({}){} {{",
                    name,
                    tps,
                    fmt_param_list(params, param_hints),
                    ret
                );
                self.emit_line(*line, &text);
                self.block_body(body, close);
                self.emit_line(close, "}");
            }
            Stmt::If {
                cond, then, els, line,
            } => {
                self.if_stmt("if", cond, then, els, *line);
            }
            Stmt::While {
                cond,
                body,
                line,
                label,
            } => {
                let (_open, close) = self.open_block();
                let cond_s = self.expr(cond);
                let text = format!("{}while {} {{", label_prefix(label), cond_s);
                self.emit_line(*line, &text);
                self.block_body(body, close);
                self.emit_line(close, "}");
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                line,
                label,
            } => {
                let (_open, close) = self.open_block();
                let head = match index {
                    Some(i) => format!("{}, {}", i, var),
                    None => var.clone(),
                };
                let iter_s = self.expr(iter);
                let text = format!("{}for {} in {} {{", label_prefix(label), head, iter_s);
                self.emit_line(*line, &text);
                self.block_body(body, close);
                self.emit_line(close, "}");
            }
            Stmt::Return { value, line } => match value {
                Some(e) => {
                    let e_s = self.expr(e);
                    let text = format!("return {};", e_s);
                    self.emit_line(*line, &text);
                }
                None => self.emit_line(*line, "return;"),
            },
            Stmt::Break { line, label } => {
                let text = match label {
                    Some(l) => format!("break '{};", l),
                    None => "break;".to_string(),
                };
                self.emit_line(*line, &text);
            }
            Stmt::Continue { line, label } => {
                let text = match label {
                    Some(l) => format!("continue '{};", l),
                    None => "continue;".to_string(),
                };
                self.emit_line(*line, &text);
            }
            Stmt::Assign {
                target, op, value, line,
            } => {
                let op_str = match op {
                    AssignOp::Set => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                    AssignOp::Mod => "%=",
                    AssignOp::Pow => "**=",
                    AssignOp::BitAnd => "&=",
                    AssignOp::BitOr => "|=",
                    AssignOp::BitXor => "^=",
                    AssignOp::Shl => "<<=",
                    AssignOp::Shr => ">>=",
                };
                let target_s = fmt_assign_target(target, &mut self.expr_cx());
                let value_s = self.expr(value);
                let text = format!("{} {} {};", target_s, op_str, value_s);
                self.emit_line(*line, &text);
            }
            Stmt::ExprStmt { expr, line } => {
                let e_s = self.expr(expr);
                let text = format!("{};", e_s);
                self.emit_line(*line, &text);
            }
            Stmt::Import {
                path,
                line,
                alias,
                names,
            } => {
                let text = match (alias, names) {
                    (Some(ns), _) => format!("import {} as {};", quote_string(path), ns),
                    (None, Some(sel)) => {
                        let items: Vec<String> = sel
                            .iter()
                            .map(|(n, a)| match a {
                                Some(al) => format!("{} as {}", n, al),
                                None => n.clone(),
                            })
                            .collect();
                        if items.is_empty() {
                            format!("import {{}} from {};", quote_string(path))
                        } else {
                            format!(
                                "import {{ {} }} from {};",
                                items.join(", "),
                                quote_string(path)
                            )
                        }
                    }
                    _ => format!("import {};", quote_string(path)),
                };
                self.emit_line(*line, &text);
            }
            Stmt::Throw { value, line } => {
                let value_s = self.expr(value);
                let text = format!("throw {};", value_s);
                self.emit_line(*line, &text);
            }
            Stmt::DoWhile {
                body,
                cond,
                line,
                label,
            } => {
                let (_open, close) = self.open_block();
                let hdr = match label {
                    Some(l) => format!("'{}: do {{", l),
                    None => "do {".to_string(),
                };
                self.emit_line(*line, &hdr);
                self.block_body(body, close);
                let cond_s = self.expr(cond);
                self.emit_line(close, &format!("}} while {};", cond_s));
            }
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                line,
            } => {
                let (_open, close) = self.open_block();
                self.emit_line(*line, "try {");
                self.block_body(body, close);
                let (_copen, cclose) = self.open_block();
                let hdr = if close > 0 { close } else { *line };
                self.emit_line(hdr, &format!("}} catch {} {{", catch_name));
                self.block_body(catch_body, cclose);
                if let Some(fin) = finally_body {
                    let (_fopen, fclose) = self.open_block();
                    self.emit_line(cclose, "} finally {");
                    self.block_body(fin, fclose);
                    self.emit_line(fclose, "}");
                } else {
                    self.emit_line(cclose, "}");
                }
            }
            Stmt::Block(body) => {
                let (open, close) = self.open_block();
                self.emit_line(open, "{");
                self.block_body(body, close);
                self.emit_line(close, "}");
            }
        }
    }

    /// Emit an `if` statement / `else if` continuation. `keyword` is `"if"`
    /// for the head of an if-statement and `"} else if"` for chained
    /// else-if branches (the preceding block's close line is the header line).
    /// `line` is the source line to use for comment attachment.
    fn if_stmt(
        &mut self,
        keyword: &str,
        cond: &Expr,
        then: &[Stmt],
        els: &Option<Vec<Stmt>>,
        line: usize,
    ) {
        let (_open, close) = self.open_block();
        let cond_s = self.expr(cond);
        let text = format!("{} {} {{", keyword, cond_s);
        self.emit_line(line, &text);
        self.block_body(then, close);
        match els {
            None => {
                self.emit_line(close, "}");
            }
            Some(e) => {
                if e.len() == 1 {
                    if let Stmt::If {
                        cond: c2,
                        then: t2,
                        els: e2,
                        line: l2,
                    } = &e[0]
                    {
                        let hdr = if close > 0 { close } else { *l2 };
                        self.if_stmt("} else if", c2, t2, e2, hdr);
                        return;
                    }
                }
                let (_eo, eclose) = self.open_block();
                let hdr = if close > 0 {
                    close
                } else {
                    e.first().map(stmt_start_line).unwrap_or(0)
                };
                self.emit_line(hdr, "} else {");
                self.block_body(e, eclose);
                self.emit_line(eclose, "}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Vec<Stmt> {
        match crate::lexer::lex(src).and_then(crate::parser::parse_program) {
            Ok(s) => s,
            Err(e) => panic!("parse failed for {:?}: {}", src, e),
        }
    }

    /// Replace every `line: <digits>` field in derived `Debug` output with
    /// `line: #`, leaving the contents of string literals untouched.
    fn normalize_lines(debug: &str) -> String {
        let mut out = String::with_capacity(debug.len());
        let mut rest = debug;
        let mut in_str = false;
        while let Some(c) = rest.chars().next() {
            if in_str {
                out.push(c);
                rest = &rest[c.len_utf8()..];
                if c == '\\' {
                    if let Some(n) = rest.chars().next() {
                        out.push(n);
                        rest = &rest[n.len_utf8()..];
                    }
                } else if c == '"' {
                    in_str = false;
                }
                continue;
            }
            if c == '"' {
                in_str = true;
                out.push(c);
                rest = &rest[c.len_utf8()..];
                continue;
            }
            if rest.starts_with("line: ") {
                out.push_str("line: #");
                rest = &rest["line: ".len()..];
                while let Some(d) = rest.chars().next() {
                    if d.is_ascii_digit() {
                        rest = &rest[1..];
                    } else {
                        break;
                    }
                }
                continue;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }

    /// `Expr::MapLit(pairs, line)` carries a bare numeric line as its second
    /// Debug field (no `line: ` label), so `normalize_lines` cannot mask it.
    /// Replace the trailing `, N)` of every `MapLit(..., N)` with `, #)`.
    fn normalize_maplit(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(pos) = rest.find("MapLit(") {
            out.push_str(&rest[..pos + "MapLit(".len()]);
            rest = &rest[pos + "MapLit(".len()..];
            let bytes = rest.as_bytes();
            let mut depth = 1usize;
            let mut i = 0usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            if depth != 0 {
                // Unbalanced (should not happen for valid Debug output).
                out.push_str(rest);
                return out;
            }
            let inner = &rest[..i - 1];
            if let Some(comma) = inner.rfind(", ") {
                let tail = &inner[comma + 2..];
                if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
                    out.push_str(&normalize_maplit(&inner[..comma]));
                    out.push_str(", #)");
                    rest = &rest[i..];
                    continue;
                }
            }
            out.push_str(&normalize_maplit(inner));
            out.push(')');
            rest = &rest[i..];
        }
        out.push_str(rest);
        out
    }

    fn debug_normalized(stmts: &[Stmt]) -> String {
        normalize_maplit(&normalize_lines(&format!("{:?}", stmts)))
    }

    /// Format `src`, assert it reparses to the same AST and that formatting is
    /// idempotent; returns the formatted text.
    fn roundtrip(src: &str) -> String {
        let ast1 = parse(src);
        let formatted = match format_source(src) {
            Ok(f) => f,
            Err(e) => panic!("format failed for {:?}: {}", src, e),
        };
        let ast2 = parse(&formatted);
        assert_eq!(
            debug_normalized(&ast1),
            debug_normalized(&ast2),
            "AST changed\nsource:    {:?}\nformatted: {:?}",
            src,
            formatted
        );
        let again = match format_source(&formatted) {
            Ok(f) => f,
            Err(e) => panic!("reformat failed for {:?}: {}", formatted, e),
        };
        assert_eq!(
            formatted, again,
            "formatter is not idempotent for {:?}",
            src
        );
        formatted
    }

    fn assert_fmt(src: &str, expected: &str) {
        let got = roundtrip(src);
        assert_eq!(got, expected, "unexpected formatting for {:?}", src);
    }

    /// Assert formatted output equals `expected` WITHOUT requiring AST
    /// preservation via Debug (used where the point is exact text, e.g.
    /// f-string sugar), but still check idempotence.
    fn assert_idempotent(src: &str) {
        let f1 = format_source(src).unwrap_or_else(|e| panic!("format {:?}: {}", src, e));
        let f2 = format_source(&f1).unwrap_or_else(|e| panic!("reformat {:?}: {}", f1, e));
        assert_eq!(f1, f2, "not idempotent for {:?}", src);
    }

    #[test]
    fn examples_format_idempotent_and_preserve_ast() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot read {:?}: {}", dir, e))
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("nova"))
            .collect();
        files.sort();
        assert!(files.len() >= 7, "expected >= 7 example files, found {}", files.len());
        for path in &files {
            let src = std::fs::read_to_string(path).unwrap();
            let formatted = roundtrip(&src);
            assert!(
                formatted.ends_with('\n'),
                "formatted {:?} must end with newline",
                path
            );
            assert!(!formatted.contains("\t"), "tabs leaked into {:?}", path);
        }
    }

    #[test]
    fn empty_program_and_comments_only() {
        assert_eq!(format_source("").unwrap(), "");
        assert_eq!(format_source("   \n\t\n").unwrap(), "");
        // Comment-only programs keep their comments (never dropped silently).
        assert_eq!(format_source("// just a comment\n").unwrap(), "// just a comment\n");
        assert_eq!(
            format_source("/* block\ncomment */").unwrap(),
            "/* block\ncomment */\n"
        );
        assert_eq!(format_source("// a\n// b\n").unwrap(), "// a\n// b\n");
        assert_eq!(format_stmts(&[]), "");
    }

    #[test]
    fn try_catch_and_throw() {
        assert_fmt(
            "try{throw \"x\";}catch e{print(e);}",
            "try {\n    throw \"x\";\n} catch e {\n    print(e);\n}\n",
        );
        assert_fmt(
            "try {\n  let x = 1;\n} catch err {\n  throw err;\n}",
            "try {\n    let x = 1;\n} catch err {\n    throw err;\n}\n",
        );
        assert_idempotent("try {\n} catch e {\n}\n");
        assert_idempotent("throw \"a\";\ntry {\n    throw \"b\";\n} catch e {\n    throw e;\n}\n");
    }

    #[test]
    fn precedence_torture_roundtrips() {
        let cases = [
            "1 + 2 * 3;",
            "(1 + 2) * 3;",
            "a - (b - c);",
            "a - b - c;",
            "!(a && b) || c;",
            "-2 * 3;",
            "1..2 + 3;",
            "a || b..c;",
            "1..2 || x;",
            "(a || b)..c;",
            "(a..b)..c;",
            "a == b < c;",
            "a < (b < c);",
            "(a == b) < c;",
            "(a + b) + c;",
            "a + (b + c);",
            "a * (b / c);",
            "a / b * c;",
            "a && b || c;",
            "(a || b) && c;",
            "a && (b || c);",
            "!a[0];",
            "(-f)(2);",
            "a * -b;",
            "-(a * b);",
            "a - -b;",
            "- -x;",
            "--x;",
            "! !flag;",
            "-(a + b) * c;",
            "-a * b;",
            "f(g(x), h[0])[1](2);",
            "[1, [2, [3]]];",
        ];
        for src in cases {
            roundtrip(src);
        }
    }

    #[test]
    fn precedence_exact_outputs() {
        assert_fmt("1 + 2 * 3;", "1 + 2 * 3;\n");
        assert_fmt("(1+2)*3;", "(1 + 2) * 3;\n");
        assert_fmt("a-(b-c);", "a - (b - c);\n");
        assert_fmt("(a-b)-c;", "a - b - c;\n");
        assert_fmt("!(a&&b)||c;", "!(a && b) || c;\n");
        assert_fmt("-2*3;", "-2 * 3;\n");
        assert_fmt("1..2+3;", "1..2 + 3;\n");
        assert_fmt("a + (b + c);", "a + (b + c);\n");
        assert_fmt("(a + b) + c;", "a + b + c;\n");
        assert_fmt("(a..b)..c;", "(a..b)..c;\n");
        assert_fmt("(a || b)..c;", "a || b..c;\n");
        assert_fmt("a || b..c;", "a || b..c;\n");
        assert_fmt("(a == b) < c;", "(a == b) < c;\n");
        assert_fmt("a < (b < c);", "a < (b < c);\n");
        assert_fmt("(--x);", "- -x;\n");
        assert_fmt("- -x;", "- -x;\n");
        assert_fmt("a - -b;", "a - -b;\n");
        assert_fmt("(-f)(2);", "(-f)(2);\n");
        assert_fmt("!a[0];", "!a[0];\n");
    }

    #[test]
    fn if_else_chains() {
        assert_fmt(
            "if a { x(); } else if b { y(); } else if c { z(); } else { w(); }",
            "if a {\n    x();\n} else if b {\n    y();\n} else if c {\n    z();\n} else {\n    w();\n}\n",
        );
        assert_fmt(
            "if a { x(); } else { y(); }",
            "if a {\n    x();\n} else {\n    y();\n}\n",
        );
        assert_fmt("if a { }", "if a {\n}\n");
        // Nested `else { if ... }` parses identically to `else if`, so it is
        // canonicalised to `else if`.
        assert_fmt(
            "if a { x(); } else { if b { y(); } }",
            "if a {\n    x();\n} else if b {\n    y();\n}\n",
        );
    }

    #[test]
    fn empty_blocks_are_multiline() {
        assert_fmt("fn f() {}", "fn f() {\n}\n");
        assert_fmt("while x {}", "while x {\n}\n");
        assert_fmt("for i in 0..3 {}", "for i in 0..3 {\n}\n");
        assert_fmt("{}", "{\n}\n");
        assert_fmt(
            "fn f() { if x {} }",
            "fn f() {\n    if x {\n    }\n}\n",
        );
    }

    #[test]
    fn blocks_loops_functions_and_spacing() {
        assert_fmt(
            "fn noargs(){return;}",
            "fn noargs() {\n    return;\n}\n",
        );
        assert_fmt(
            "fn add(a,b){return a+b;}",
            "fn add(a, b) {\n    return a + b;\n}\n",
        );
        assert_fmt(
            "while i<10{i+=1;break;continue;}",
            "while i < 10 {\n    i += 1;\n    break;\n    continue;\n}\n",
        );
        assert_fmt(
            "for v in arr { print(v); }",
            "for v in arr {\n    print(v);\n}\n",
        );
        assert_fmt(
            "{ let x = 1; }",
            "{\n    let x = 1;\n}\n",
        );
        // Trailing commas in calls / arrays / params are dropped.
        assert_fmt("f(a, b, c,);", "f(a, b, c);\n");
        assert_fmt("let a = [1, 2, 3,];", "let a = [1, 2, 3];\n");
        assert_fmt("fn f(a, b,) { return; }", "fn f(a, b) {\n    return;\n}\n");
    }

    #[test]
    fn top_level_function_blank_lines() {
        assert_fmt(
            "let x = 1;\nfn a() {}\nfn b() {}\nlet y = 2;",
            "let x = 1;\n\nfn a() {\n}\n\nfn b() {\n}\n\nlet y = 2;\n",
        );
        // No blank line before the first statement even if it is a function.
        assert_fmt("fn only() {}", "fn only() {\n}\n");
    }

    #[test]
    fn assignments_and_targets() {
        assert_fmt(
            "x=1;x+=2;x-=3;x*=4;x/=5;a[i]=6;a[0][1]+=2;",
            "x = 1;\nx += 2;\nx -= 3;\nx *= 4;\nx /= 5;\na[i] = 6;\na[0][1] += 2;\n",
        );
        assert_fmt("a[-1] = b[0] + 1;", "a[-1] = b[0] + 1;\n");
        assert_fmt(
            "a[f(1) + 2] = 3;",
            "a[f(1) + 2] = 3;\n",
        );
        assert_fmt("a[b[0]][c[1]] -= 2;", "a[b[0]][c[1]] -= 2;\n");
    }

    #[test]
    fn comments_preserved_same_line_and_standalone() {
        // Leading standalone, trailing same-line, and trailing block comment.
        assert_fmt(
            "// lead\nlet x = 1; // trail\n/* block */\n",
            "// lead\nlet x = 1; // trail\n/* block */\n",
        );
        // A comment in the middle of a statement line becomes a trailing comment.
        assert_fmt("let /* mid */ x = 1;", "let x = 1; /* mid */\n");
        // Standalone comments between statements keep their position/indent.
        assert_fmt(
            "let a = 1;\n// middle\nlet b = 2; // b\n",
            "let a = 1;\n// middle\nlet b = 2; // b\n",
        );
        // Consecutive comments.
        assert_fmt("// one\n// two\nlet x = 1;\n", "// one\n// two\nlet x = 1;\n");
    }

    #[test]
    fn comments_preserved_inside_blocks() {
        assert_fmt(
            "fn f() {\n    // start\n    let a = 1; // one\n    // end\n}\n",
            "fn f() {\n    // start\n    let a = 1; // one\n    // end\n}\n",
        );
        // Comment inside an empty block.
        assert_fmt(
            "fn f() {\n    // nothing\n}\n",
            "fn f() {\n    // nothing\n}\n",
        );
        // Comments in if/else branches and trailing on a closing brace. The
        // trailing comment on the source `else {` line is demoted to a
        // standalone comment inside the else body (the formatted `} else {`
        // line carries the then-block's close-line comment instead).
        assert_fmt(
            "if a { // head\n    // then\n    x();\n} // end then\nelse { // else\n    // body\n    y();\n}\n",
            "if a { // head\n    // then\n    x();\n} else { // end then\n    // else\n    // body\n    y();\n}\n",
        );
        // Comment between a loop body's last statement and its closing brace.
        assert_fmt(
            "while x {\n    i += 1;\n    // stop here\n}\n",
            "while x {\n    i += 1;\n    // stop here\n}\n",
        );
        // Comment trailing the closing brace of a function.
        assert_fmt(
            "fn f() {\n    return 1;\n} // done\nlet x = 2;\n",
            "fn f() {\n    return 1;\n} // done\n\nlet x = 2;\n",
        );
    }

    #[test]
    fn comments_preserved_block_and_multiline() {
        // Multi-line block comment keeps its text and stays idempotent.
        let src = "/* line one\n   line two */\nlet x = 1;\n";
        let out = format_source(src).unwrap();
        assert_eq!(out, "/* line one\n   line two */\nlet x = 1;\n");
        assert_idempotent(src);
        // Inline block comment after a statement stays trailing.
        assert_fmt("let x = 1; /* tail */\n", "let x = 1; /* tail */\n");
        // Block comment before code on the same line becomes standalone.
        assert_fmt("/* pre */ let x = 1;\n", "/* pre */\nlet x = 1;\n");
        // Comment after the last statement of the file.
        assert_fmt("let x = 1;\n// eof\n", "let x = 1;\n// eof\n");
        // Comment inside an else-if chain.
        assert_fmt(
            "if a {\n    x();\n} else if b { // second\n    y();\n}\n",
            "if a {\n    x();\n} else if b { // second\n    y();\n}\n",
        );
    }

    #[test]
    fn comments_not_confused_with_strings_or_fstrings() {
        // `//` and `/*` inside strings are not comments and must not be extracted.
        assert_fmt(
            "let s = \"http://example.com /* not a comment */\";\n",
            "let s = \"http://example.com /* not a comment */\";\n",
        );
        let out = roundtrip("let s = \"a // b\"; // real\n");
        assert_eq!(out, "let s = \"a // b\"; // real\n");
        let out2 = roundtrip("let s = f\"{x} // in interp\"; // real2\n");
        assert!(out2.contains("// in interp"), "interp text preserved: {:?}", out2);
        assert!(out2.trim_end().ends_with("// real2"), "real comment preserved: {:?}", out2);
        // Escaped quote before // keeps the scanner in-string.
        let out3 = roundtrip("let s = \"q\\\"// still string\"; // trailing\n");
        assert!(out3.contains("\"q\\\"// still string\""), "string: {:?}", out3);
        assert!(out3.contains("// trailing"), "comment: {:?}", out3);
    }

    #[test]
    fn fstring_resugar_basic() {
        assert_fmt(
            "let s = \"\" + \"hello \" + name;",
            "let s = f\"hello {name}\";\n",
        );
        assert_fmt(
            "print(\"\" + \"a=\" + x + \", b=\" + y);",
            "print(f\"a={x}, b={y}\");\n",
        );
        // Simple leading expression (no literal segment before it).
        assert_fmt("let s = \"\" + x;", "let s = f\"{x}\";\n");
        assert_fmt("let s = \"\" + x + \"!\";", "let s = f\"{x}!\";\n");
        // Expression precedence / call args inside braces.
        assert_fmt(
            "let s = \"\" + \"sum=\" + (a + b) + \" n=\" + pair[0] + \" f=\" + f(x, 1);",
            "let s = f\"sum={a + b} n={pair[0]} f={f(x, 1)}\";\n",
        );
        // Source that was already an f-string formats back to the same f-string.
        assert_fmt("print(f\"hi {name}\");", "print(f\"hi {name}\");\n");
        assert_fmt("print(f\"{a}{b}\");", "print(f\"{a}{b}\");\n");
    }

    #[test]
    fn fstring_resugar_escapes_braces_and_escapes() {
        // Literal braces in segments are escaped inside the f-string.
        assert_fmt(
            "let s = \"\" + \"{\" + x + \"}\";",
            "let s = f\"\\{{x}\\}\";\n",
        );
        assert_fmt(
            "let s = \"\" + \"a\\nb\\t\" + x;",
            "let s = f\"a\\nb\\t{x}\";\n",
        );
        // Quotes in literal segments are re-escaped.
        assert_fmt(
            "let s = \"\" + \"say \\\"hi\\\" \" + name;",
            "let s = f\"say \\\"hi\\\" {name}\";\n",
        );
        // Brace + backslash literal (`\\{` in Nova = backslash then brace).
        assert_fmt(
            "let s = \"\" + \"\\\\{\" + x;",
            "let s = f\"\\\\\\{{x}\";\n",
        );
        // Expression containing its own string literal (with braces inside it;
        // string literals always escape braces, so `"}"` stays `"\}"`).
        assert_fmt(
            "let s = \"\" + \"v=\" + (x == \"}\");",
            "let s = f\"v={x == \"\\}\"}\";\n",
        );
    }

    #[test]
    fn fstring_resugar_nested() {
        // Nested f-string as an expression operand.
        assert_fmt(
            "let s = \"\" + \"x\" + (\"\" + \"y\" + z);",
            "let s = f\"x{f\"y{z}\"}\";\n",
        );
        // Source-level nested f-string round-trips.
        assert_fmt(
            "print(f\"outer {f\"inner {x}\"} end\");",
            "print(f\"outer {f\"inner {x}\"} end\");\n",
        );
        // Deeply nested (3 levels).
        assert_fmt(
            "let s = \"\" + \"a\" + (\"\" + \"b\" + (\"\" + \"c\" + d));",
            "let s = f\"a{f\"b{f\"c{d}\"}\"}\";\n",
        );
    }

    #[test]
    fn fstring_resugar_rejected_when_ast_would_change() {
        // All-literal chain would collapse to a plain string -> stays a + chain.
        assert_fmt("let s = \"\" + \"a\" + \"b\";", "let s = \"\" + \"a\" + \"b\";\n");
        assert_fmt("let s = \"\" + \"abc\";", "let s = \"\" + \"abc\";\n");
        assert_fmt("let s = \"\" + \"\";", "let s = \"\" + \"\";\n");
        // First string not empty -> untouched.
        assert_fmt("let s = \"a\" + b;", "let s = \"a\" + b;\n");
        // Non-Add binary chain untouched.
        assert_fmt("let s = \"\" - \"a\";", "let s = \"\" - \"a\";\n");
        // Add-chain that is an operand of another operator needs parentheses.
        assert_fmt(
            "let s = x + (\"\" + \"y\" + z);",
            "let s = x + (f\"y{z}\");\n",
        );
    }

    #[test]
    fn strings_and_escapes() {
        assert_fmt(
            r##"let s = "a\nb\tc\\d\"e\0f\rg'h";"##,
            "let s = \"a\\nb\\tc\\\\d\\\"e\\0f\\rg'h\";\n",
        );
        // Literal `'` stays literal; escaped `\'` canonicalises to `'`.
        assert_fmt(r#"let s = "it\'s";"#, "let s = \"it's\";\n");
        // Unicode is kept verbatim.
        assert_fmt(r#"let s = "hÃ©llo â˜ƒ â€”";"#, "let s = \"hÃ©llo â˜ƒ â€”\";\n");
        assert_fmt(r#"let s = "";"#, "let s = \"\";\n");
        // All escapes in one literal reparse to the same String value.
        let src = r#"let s = "\n\t\r\0\\\"\'";"#;
        let formatted = roundtrip(src);
        let ast = parse(&formatted);
        match &ast[0] {
            Stmt::Let {
                init: Expr::Str(v), ..
            } => {
                assert_eq!(v, "\n\t\r\0\\\"'");
            }
            other => panic!("unexpected AST: {:?}", other),
        }
    }

    #[test]
    fn float_literals() {
        assert_eq!(float_literal(1.0), "1.0");
        assert_eq!(float_literal(0.0), "0.0");
        assert_eq!(float_literal(0.5), "0.5");
        assert_eq!(float_literal(-0.0), "-0.0");
        assert_eq!(float_literal(-1.5), "-1.5");
        assert_eq!(float_literal(1e10), "10000000000.0");
        assert_eq!(float_literal(2.5), "2.5");
        // Never contains exponent notation (which the Nova lexer cannot read).
        for f in [1e100f64, 1e-7, 1e16, 1e300, 5e-324, 123456789.123456789] {
            let s = float_literal(f);
            assert!(s.contains('.'), "float literal {:?} lacks '.'", s);
            assert!(!s.contains('e') && !s.contains('E'), "exponent in {:?}", s);
            assert!(s.parse::<f64>().unwrap() == f, "not round-tripping: {:?}", s);
        }
        // Non-finite values are guarded (never lexable as literals).
        assert_eq!(float_literal(f64::NAN), "0.0");
        assert_eq!(float_literal(f64::INFINITY), "0.0");
        assert_eq!(float_literal(f64::NEG_INFINITY), "0.0");

        assert_fmt(
            "let a = 1.0; let b = 0.5; let c = 10000000000.0;",
            "let a = 1.0;\nlet b = 0.5;\nlet c = 10000000000.0;\n",
        );
        assert_fmt("let n = -2.5;", "let n = -2.5;\n");
        assert_fmt("let z = -0.0;", "let z = -0.0;\n");
    }

    #[test]
    fn float_ast_nodes_roundtrip() {
        // Hand-built ASTs whose floats come straight from `Expr::Float`.
        for f in [1.0f64, 0.5, 1e10, 2.5, 1e100, 1e-7, 0.0, -0.0] {
            let stmts = vec![Stmt::ExprStmt {
                expr: Expr::Float(f),
                line: 1,
            }];
            let out = format_stmts(&stmts);
            assert!(out.ends_with(";\n"));
            let reparsed = parse(&out);
            match &reparsed[0] {
                Stmt::ExprStmt { expr, .. } => match expr {
                    Expr::Float(v) => {
                        assert_eq!(v.to_bits(), f.to_bits(), "float bits changed for {}", out);
                    }
                    Expr::Unary {
                        op: UnOp::Neg,
                        expr,
                        ..
                    } => {
                        // `-0.0` reparses as unary negation of `0.0`; same value.
                        match expr.as_ref() {
                            Expr::Float(v) => assert_eq!(*v, 0.0),
                            other => panic!("unexpected inner expr: {:?}", other),
                        }
                        assert!(out.starts_with("-0.0;"));
                    }
                    other => panic!("unexpected expr {:?} for {}", other, out),
                },
                other => panic!("unexpected stmt {:?}", other),
            }
            assert_eq!(out, format_stmts(&reparsed), "not idempotent: {:?}", out);
        }
    }

    #[test]
    fn negative_numbers_vs_unary() {
        assert_fmt("let x = -5;", "let x = -5;\n");
        assert_fmt("let y = -x + 1;", "let y = -x + 1;\n");
        assert_fmt("let y = -(x + 1);", "let y = -(x + 1);\n");
        assert_fmt("assert(!(1 == 2), \"not\");", "assert(!(1 == 2), \"not\");\n");
        assert_fmt("let z = !(a == b);", "let z = !(a == b);\n");
    }

    #[test]
    fn return_forms() {
        assert_fmt(
            "fn f() { return; }\nfn g() { return 1 + 2; }",
            "fn f() {\n    return;\n}\n\nfn g() {\n    return 1 + 2;\n}\n",
        );
        assert_fmt(
            "fn f() { if x { return true; } return false; }",
            "fn f() {\n    if x {\n        return true;\n    }\n    return false;\n}\n",
        );
    }

    #[test]
    fn parse_and_lex_errors_propagate() {
        assert!(format_source("let = 1;").is_err());
        assert!(format_source("let x = 1").is_err());
        assert!(format_source("let x = ;").is_err());
        assert!(format_source("fn f( { }").is_err());
        assert!(format_source("let x = 1 @ 2;").is_err());
        assert!(format_source("\"unterminated").is_err());
        let err = format_source("let x = 1").unwrap_err();
        assert!(err.contains("line"), "error lacks line info: {}", err);
    }

    #[test]
    fn normalize_lines_is_quote_aware() {
        let d = r#"Let { name: "x", init: Str("line: 12"), line: 3 }"#;
        assert_eq!(
            normalize_lines(d),
            r#"Let { name: "x", init: Str("line: 12"), line: # }"#
        );
        // A string containing `line: 12` survives AST comparison unchanged.
        let a = parse("let s = \"line: 12\";");
        let b = parse(&format_source("let s = \"line: 12\";").unwrap());
        assert_eq!(debug_normalized(&a), debug_normalized(&b));
    }

    #[test]
    fn deep_nesting_and_mixed_program() {
        let src = r#"
// helpers
fn gcd(a, b) {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    return a;
}

fn make(n) {
    let out = [];
    for i in 0..n {
        if i % 2 == 0 {
            push(out, [i, i * i]);
        } else if i % 3 == 0 {
            push(out, [i, -i]);
        } else {
            push(out, []);
        }
    }
    return out;
}

let rows = make(12);
let total = 0;
for row in rows {
    if len(row) == 2 {
        total += row[0] + row[1];
    }
}
assert(gcd(total, 14) >= 1, "gcd");
print("done", total);
"#;
        let formatted = roundtrip(src);
        assert!(formatted.starts_with("// helpers\nfn gcd(a, b) {\n"));
        assert!(formatted.contains("\n\nfn make(n) {\n"));
        assert!(formatted.contains("} else if i % 3 == 0 {\n"));
        assert!(formatted.contains("        push(out, [i, -i]);\n"));
        // The comments inside the source survive too.
        let src2 = "// helpers\nfn gcd(a, b) {\n    // loop\n    while b != 0 {\n        let t = b;\n        b = a % b;\n        a = t;\n    }\n    return a;\n}\n";
        let out2 = roundtrip(src2);
        assert!(out2.contains("// helpers\nfn gcd(a, b) {\n    // loop\n    while b != 0 {\n"), "out2: {:?}", out2);
    }

    #[test]
    fn format_stmts_matches_format_source() {
        let src = "let x = 1 + 2;\nfn f(a) { return a; }\n";
        let stmts = parse(src);
        assert_eq!(format_stmts(&stmts), format_source(src).unwrap());
    }

    #[test]
    fn format_stmts_still_sugars_fstrings() {
        // AST-only formatting has no roundtrip gate source, but still gates on
        // re-parse + re-render with the identical AST.
        let stmts = parse("let s = \"\" + \"v=\" + x;");
        let out = format_stmts(&stmts);
        assert_eq!(out, "let s = f\"v={x}\";\n");
        // All-literal chain stays plain (AST would change).
        let stmts2 = parse("let s = \"\" + \"a\" + \"b\";");
        assert_eq!(format_stmts(&stmts2), "let s = \"\" + \"a\" + \"b\";\n");
    }

    #[test]
    fn bitwise_and_shift_formatting() {
        assert_fmt("a|b^c&d;", "a | b ^ c & d;\n");
        assert_fmt("a|b|c;", "a | b | c;\n");
        assert_fmt("1<<2+3;", "1 << 2 + 3;\n");
        assert_fmt("(1<<2)+3;", "(1 << 2) + 3;\n");
        assert_fmt("a>>b>>c;", "a >> b >> c;\n");
        assert_fmt("a>>(b>>c);", "a >> (b >> c);\n");
        assert_fmt("~(a+b);", "~(a + b);\n");
        assert_fmt("~ -1;", "~ -1;\n");
        assert_fmt("a & (b | c);", "a & (b | c);\n");
        assert_fmt("a && b | c;", "a && b | c;\n");
        // Match patterns still split on `|`.
        assert_fmt("match x { 1 | 2 => a, _ => b };", "match x { 1 | 2 => a, _ => b };\n");
    }

    #[test]
    fn const_labels_and_destructuring_formatting() {
        assert_fmt("const X=1;", "const X = 1;\n");
        assert_fmt("let [a,b]=xs;", "let [a, b] = xs;\n");
        assert_fmt("let {x,y}=m;", "let {x, y} = m;\n");
        assert_fmt("let []=xs;", "let [] = xs;\n");
        assert_fmt("let {}=m;", "let {} = m;\n");
        // Nested patterns keep their shape, recursively.
        assert_fmt("let [a,[b,c]]=xs;", "let [a, [b, c]] = xs;\n");
        assert_fmt("let {x,y:{z}}=m;", "let {x, y: {z}} = m;\n");
        assert_fmt(
            "let [{p},[q,{r}]]=xs;",
            "let [{p}, [q, {r}]] = xs;\n",
        );
        // `{k: k}` canonicalises to the `{k}` shorthand (same AST).
        assert_fmt("let {x:x}=m;", "let {x} = m;\n");
        assert_fmt(
            "'outer: while x { break 'outer; continue 'outer; }",
            "'outer: while x {\n    break 'outer;\n    continue 'outer;\n}\n",
        );
        assert_fmt(
            "'l: for i in 0..3 { continue 'l; }",
            "'l: for i in 0..3 {\n    continue 'l;\n}\n",
        );
        // `loop` desugars to `while true` in the parser, so that is what prints.
        assert_fmt(
            "'l: loop { break 'l; }",
            "'l: while true {\n    break 'l;\n}\n",
        );
        assert_fmt("let s = 1e3;", "let s = 1000.0;\n");
    }

    #[test]
    fn inclusive_ranges_keep_their_operator() {
        assert_fmt("1..=3;", "1..=3;\n");
        assert_fmt("for i in 0..=n { f(i); }", "for i in 0..=n {\n    f(i);\n}\n");
        // `..` with a `+ 1` operand is NOT an inclusive range: the operator is
        // recorded in the AST, never inferred from the operand shape.
        assert_fmt("1..2+1;", "1..2 + 1;\n");
        assert_fmt("1..=2 || x;", "1..=2 || x;\n");
        roundtrip("(a..=b)..=c;");
        roundtrip("match n { 1..=3 => a, 5..9 => b, _ => c };");
    }

    #[test]
    fn import_forms_format() {
        assert_fmt("import\"a.nova\";", "import \"a.nova\";\n");
        assert_fmt("import\"a.nova\"as ns;", "import \"a.nova\" as ns;\n");
        assert_fmt(
            "import{a,b as c}from\"a.nova\";",
            "import { a, b as c } from \"a.nova\";\n",
        );
        assert_fmt("import{}from\"a.nova\";", "import {} from \"a.nova\";\n");
        roundtrip("import { a as b, } from \"a.nova\";");
    }

    #[test]
    fn match_bindings_and_block_arms_roundtrip() {
        // A binding pattern is a plain identifier; a block arm formats on one
        // line with its statements `;`-terminated and its trailing expression
        // last, so it reparses as a block (not a map literal).
        assert_fmt(
            "match x { n if n > 0 => { let y = n * 2; y + 1 }, s => { s }, _ => 0 };",
            "match x { n if n > 0 => { let y = n * 2; y + 1 }, s => { s }, _ => 0 };\n",
        );
        // A map-literal arm body keeps the map reading.
        assert_fmt(
            "match x { _ => { \"a\": 1 } };",
            "match x { _ => {\"a\": 1} };\n",
        );
        // Block arms nested in expressions and in other block arms.
        roundtrip("let v = 1 + match x { n => { let m = n; m } };");
        roundtrip("match x { n => { match n { 1 => { n + 1 }, _ => { 0 } } } };");
        // Or-patterns with a binding and a wildcard alternative.
        roundtrip("match x { n | n => n };\n");
        roundtrip("match x { 1 | _ => 2 };\n");
    }

    #[test]
    fn type_annotations_format_idempotently() {
        assert_fmt("let x:int=5;", "let x: int = 5;\n");
        assert_fmt("const c:string=\"s\";", "const c: string = \"s\";\n");
        assert_fmt("let n: nil = nil;", "let n: nil = nil;\n");
        assert_fmt("let a: int[] = [1, 2];", "let a: int[] = [1, 2];\n");
        assert_fmt(
            "let aa: string[][] = [[\"a\"]];",
            "let aa: string[][] = [[\"a\"]];\n",
        );
        assert_fmt(
            "fn f(a: int, b, c: float[]) -> bool { return true; }",
            "fn f(a: int, b, c: float[]) -> bool {\n    return true;\n}\n",
        );
        // Annotations inside nested blocks survive.
        assert_fmt(
            "fn outer(x: int) { let y: int = x; if y > 0 { let z: string = \"in\"; } }",
            "fn outer(x: int) {\n    let y: int = x;\n    if y > 0 {\n        let z: string = \"in\";\n    }\n}\n",
        );
        // Destructuring annotations survive too.
        assert_fmt("let [a, b]: int[] = xs;", "let [a, b]: int[] = xs;\n");
        assert_fmt("let {k}: map = m;", "let {k}: map = m;\n");
        // Same-line shadowing bindings keep their own annotation, in order.
        assert_fmt(
            "let x: int = 1; let x: string = \"s\";",
            "let x: int = 1;\nlet x: string = \"s\";\n",
        );
    }

    #[test]
    fn type_annotations_are_gradual() {
        // Only literal initializers are checked at parse time: anything else is
        // accepted. Hints stay on the AST for the optional static type checker,
        // but are runtime-inert (the compiler never emits them).
        assert_fmt("let x: int = f();", "let x: int = f();\n");
        roundtrip("let x: int = a + b;");
        roundtrip("let m: map = make();");
        roundtrip("let x: any = 5;");
        roundtrip("let x: any = \"s\";");
        let a = parse("let x: int = 5;");
        let b = parse("let x = 5;");
        assert_ne!(debug_normalized(&a), debug_normalized(&b));
        assert!(
            debug_normalized(&a).contains("Some(TypeHint"),
            "type hint should be kept on the AST: {}",
            debug_normalized(&a)
        );
    }

    #[test]
    fn type_annotation_mismatches_error() {
        let err = |src: &str| format_source(src).unwrap_err();
        assert_eq!(
            err("let x: int = \"s\";"),
            "line 1: type mismatch: expected int, found string"
        );
        assert_eq!(
            err("const c: string = 5;"),
            "line 1: type mismatch: expected string, found int"
        );
        assert_eq!(
            err("let b: bool = nil;"),
            "line 1: type mismatch: expected bool, found nil"
        );
        assert_eq!(
            err("let a: int = [1];"),
            "line 1: type mismatch: expected int, found array"
        );
        assert_eq!(
            err("let a: array = 5;"),
            "line 1: type mismatch: expected array, found int"
        );
        assert_eq!(
            err("let a: int[] = 5;"),
            "line 1: type mismatch: expected int[], found int"
        );
        assert_eq!(
            err("let m: map = 5;"),
            "line 1: type mismatch: expected map, found int"
        );
        // Unknown type names are rejected.
        assert_eq!(
            err("let x: foo = 5;"),
            "line 1: unknown type 'foo' (expected one of int, float, string, bool, array, map, any, nil)"
        );
    }

    #[test]
    fn annotation_table_orders_nested_initializers() {
        // Annotations are recorded before the initializer parses, so the outer
        // binding of a same-line nesting comes first (source order).
        let tokens = crate::lexer::lex(
            "let x: int = fn() { let x: string = \"s\"; return x; }();",
        )
        .unwrap();
        let (_, anns) = crate::parser::parse_program_with_hints(tokens).unwrap();
        assert_eq!(anns.len(), 2);
        assert_eq!(anns[0].1, "x");
        assert_eq!(anns[0].2.hint.as_ref().unwrap().display(), "int");
        assert_eq!(anns[1].1, "x");
        assert_eq!(anns[1].2.hint.as_ref().unwrap().display(), "string");
    }

    /// Annotation slots of `src` in source order, without line numbers (which
    /// shift when formatting re-wraps lines).
    fn hint_slots(src: &str) -> Vec<(String, crate::parser::Annotation)> {
        let tokens = crate::lexer::lex(src).unwrap();
        let (_, anns) = crate::parser::parse_program_with_annotation_slots(tokens).unwrap();
        anns.into_iter().map(|(_, key, ann)| (key, ann)).collect()
    }

    #[test]
    fn annotation_slots_cover_unannotated_statements() {
        let tokens = crate::lexer::lex("let x = 1; let y: int = 2; fn f(a) {}").unwrap();
        let (_, slots) =
            crate::parser::parse_program_with_annotation_slots(tokens.clone()).unwrap();
        assert_eq!(slots.len(), 3);
        assert!(slots[0].2.is_empty());
        assert_eq!(slots[1].2.hint.as_ref().unwrap().display(), "int");
        assert!(slots[2].2.is_empty());
        // The public helper still lists only statements that wrote a hint.
        let (_, hinted) = crate::parser::parse_program_with_hints(tokens).unwrap();
        assert_eq!(hinted.len(), 1);
        assert_eq!(hinted[0].1, "y");
    }

    #[test]
    fn type_annotations_in_nested_expression_bodies_roundtrip() {
        // Lambda body statements.
        assert_fmt(
            "let f = fn() { let x: int = 1; return x; };",
            "let f = fn() {\n    let x: int = 1;\n    return x;\n};\n",
        );
        // Match block arm statements.
        assert_fmt(
            "let g = match 1 { 1 => { let y: string = \"s\"; const C: int = 2; let [a, b]: int[] = [1]; y }, _ => 0 };",
            "let g = match 1 { 1 => { let y: string = \"s\"; const C: int = 2; let [a, b]: int[] = [1]; y }, _ => 0 };\n",
        );
        // Nested `fn` declarations keep their parameter and return hints.
        assert_fmt(
            "fn outer() { fn inner(a: int) -> string { return \"i\"; } return inner(1); }",
            "fn outer() {\n    fn inner(a: int) -> string {\n        return \"i\";\n    }\n    return inner(1);\n}\n",
        );

        // Every hint position in one program: fn params/return, let/const,
        // destructuring, nested blocks, nested fns, lambda bodies, match
        // block arms, guards, struct defaults and f-string interpolations.
        const FIXTURE: &str = r#"fn outer(a: int, b, c: float[]) -> bool {
    let x: int = 1;
    const K: string = "k";
    let [p, q]: int[] = [1, 2];
    let {k}: map = {"k": 3};
    fn inner(z: string) -> string {
        return z;
    }
    if x > 0 {
        let in_if: bool = true;
        const IN_C: float = 2.5;
    } else {
        let in_else: nil = nil;
    }
    while x < 3 {
        let [wa, wb]: int[] = [1, 2];
        break;
    }
    for i, v in [1, 2] {
        let in_for: int = v;
    }
    try {
        let in_try: string = "t";
    } catch e {
        let in_catch: string = e;
    }
    {
        let in_block: int = 4;
        const BLOCK_C: bool = false;
    }
    let f = fn(u) {
        let lx: float = 1.5;
        const LC: bool = true;
        let [la, lb]: int[] = [3, 4];
        let nested = fn() {
            let deep: int = 7;
            return deep;
        };
        return lx;
    };
    let g = match x {
        1 => { let my: string = "a"; const MC: int = 2; let [ma, mb]: int[] = [5, 6]; my },
        n if n > 10 => { let big: bool = true; "big" },
        _ => { let arms = fn() { let arm_fn: int = 3; return arm_fn; }; arms },
    };
    let guarded = match x {
        _ if fn() { let gx: int = 1; return gx; }() > 0 => { let gt: bool = true; gt },
        _ => false,
    };
    let s = f"v={fn() { let inx: int = 1; return inx; }()}";
    let m = f"{match x { 1 => { let iy: int = 2; iy }, _ => 0 }}";
    let h = fn() { let hx: int = 1; return fn() { let hy: string = "y"; return hy; }; };
    return true;
}
let top: int = 5;
const TC: string = "tc";
let [ta, tb]: int[] = [1, 2];
let {tk}: map = {"tk": 1};
let lx = fn() { let lx: int = 1; return lx; };
let selfshadow = fn() { let selfshadow: string = "s"; return selfshadow; };
fn selfname() { let selfname: string = "s"; return selfname; }
struct P { a = fn() { let q: int = 2; return q; }, b = 1 };
let z = 2;
"#;
        let before = hint_slots(FIXTURE);
        let hinted_before = before.iter().filter(|(_, a)| !a.is_empty()).count();
        assert!(hinted_before >= 30, "fixture too small: {}", hinted_before);
        // roundtrip checks AST preservation plus format(format(x)) == format(x).
        let formatted = roundtrip(FIXTURE);
        let after = hint_slots(&formatted);
        assert_eq!(
            before, after,
            "hint slots changed across formatting:\n{}",
            formatted
        );
        // Spot-check that the hints really reached the formatted text.
        for needle in [
            "fn outer(a: int, b, c: float[]) -> bool {",
            "fn inner(z: string) -> string {",
            "let in_if: bool = true;",
            "const IN_C: float = 2.5;",
            "let in_else: nil = nil;",
            "let [wa, wb]: int[] = [1, 2];",
            "let in_for: int = v;",
            "let in_try: string = \"t\";",
            "let in_catch: string = e;",
            "let in_block: int = 4;",
            "const BLOCK_C: bool = false;",
            "let lx: float = 1.5;",
            "const LC: bool = true;",
            "let [la, lb]: int[] = [3, 4];",
            "let deep: int = 7;",
            "let my: string = \"a\";",
            "const MC: int = 2;",
            "let [ma, mb]: int[] = [5, 6];",
            "let big: bool = true;",
            "let arm_fn: int = 3;",
            "let gx: int = 1;",
            "let gt: bool = true;",
            "let inx: int = 1;",
            "let iy: int = 2;",
            "let hx: int = 1;",
            "let hy: string = \"y\";",
            "let top: int = 5;",
            "const TC: string = \"tc\";",
            "let [ta, tb]: int[] = [1, 2];",
            "let {tk}: map = {\"tk\": 1};",
            "let selfshadow: string = \"s\";",
            "let selfname: string = \"s\";",
            "let q: int = 2;",
        ] {
            assert!(
                formatted.contains(needle),
                "formatted output lost {:?}:\n{}",
                needle,
                formatted
            );
        }
        // Unhinted statements stay unhinted even when a nested binding on the
        // same line shares their name.
        assert!(formatted.contains("\nlet z = 2;\n"), "{}", formatted);
        assert!(formatted.contains("let lx = fn("), "{}", formatted);
        assert!(!formatted.contains("let lx: int = fn"), "{}", formatted);
        assert!(!formatted.contains("let z:"), "{}", formatted);
        assert!(!formatted.contains("fn selfname() ->"), "{}", formatted);
    }

    #[test]
    fn type_annotation_mismatches_in_nested_bodies_error() {
        let err = |src: &str| format_source(src).unwrap_err();
        // Lambda body statements.
        assert_eq!(
            err(r#"let f = fn() { let x: int = "s"; return x; };"#),
            "line 1: type mismatch: expected int, found string"
        );
        assert_eq!(
            err("let f = fn() {\n    const C: bool = 1;\n    return C;\n};"),
            "line 2: type mismatch: expected bool, found int"
        );
        assert_eq!(
            err("let f = fn() { let [a]: int = [1]; return a; };"),
            "line 1: type mismatch: expected int, found array"
        );
        // Match block arm statements.
        assert_eq!(
            err("let g = match 1 {\n    1 => { let y: string = 5; y },\n    _ => \"n\"\n};"),
            "line 2: type mismatch: expected string, found int"
        );
        assert_eq!(
            err("let g = match 1 { 1 => { const c: map = [1]; c }, _ => 0 };"),
            "line 1: type mismatch: expected map, found array"
        );
        assert_eq!(
            err("let g = match 1 { 1 => { let [a]: float[] = 5; a }, _ => 0 };"),
            "line 1: type mismatch: expected float[], found int"
        );
        // Nested `fn` declarations inside blocks.
        assert_eq!(
            err("fn outer() {\n    fn inner(a: int) -> int {\n        let bad: float = \"s\";\n        return a;\n    }\n    return inner(1);\n}"),
            "line 3: type mismatch: expected float, found string"
        );
        // Lambda in lambda and match block arm in lambda.
        assert_eq!(
            err("let f = fn() { return fn() { let deep: int = nil; return deep; }; };"),
            "line 1: type mismatch: expected int, found nil"
        );
        assert_eq!(
            err("let f = fn() { let v = match 1 { 1 => { let inner: string = 5; inner }, _ => \"\" }; return v; };"),
            "line 1: type mismatch: expected string, found int"
        );
        // Lambda inside an f-string interpolation (the sub-parser wraps the
        // hint error like every other interpolation error).
        assert_eq!(
            err(r#"let s = f"v={fn() { let x: int = "s"; return x; }()}";"#),
            "line 1: in interpolation: line 1: type mismatch: expected int, found string"
        );
        // The parser path (`nova check` / `nova run` / compile) rejects the
        // same programs, not only the formatter.
        let perr =
            |src: &str| crate::lexer::lex(src).and_then(crate::parser::parse_program).unwrap_err();
        assert_eq!(
            perr(r#"let f = fn() { let x: int = "s"; return x; };"#),
            "line 1: type mismatch: expected int, found string"
        );
        assert_eq!(
            perr(r#"let g = match 1 { 1 => { let y: string = 5; y }, _ => "n" };"#),
            "line 1: type mismatch: expected string, found int"
        );
        assert_eq!(
            perr("fn outer() {\n    {\n        const c: int = true;\n    }\n}"),
            "line 3: type mismatch: expected int, found bool"
        );
    }

    #[test]
    fn nested_hints_are_not_attributed_to_enclosing_statements() {
        // An unhinted outer statement sharing the name with a hinted binding
        // in its initializer must not steal the hint.
        assert_fmt(
            "let x = fn() { let x: int = 1; return x; };",
            "let x = fn() {\n    let x: int = 1;\n    return x;\n};\n",
        );
        assert_fmt(
            "fn f() { let f: string = \"inner\"; return f; }",
            "fn f() {\n    let f: string = \"inner\";\n    return f;\n}\n",
        );
        // A later same-line statement must not pick up the nested hint.
        assert_fmt(
            "let f = fn() { let x: int = 1; return x; }; let x = \"s\";",
            "let f = fn() {\n    let x: int = 1;\n    return x;\n};\nlet x = \"s\";\n",
        );
        // A block arm whose map-literal reading fails is re-parsed as a block;
        // the hint inside the lambda is recorded exactly once and the later
        // same-line `let x` stays unhinted.
        let src = "let g = match 1 { 1 => { fn() { let x: int = 1; return x; } }, _ => \"n\" }; let x = \"keep\";";
        let tokens = crate::lexer::lex(src).unwrap();
        let (_, anns) = crate::parser::parse_program_with_hints(tokens).unwrap();
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].1, "x");
        assert_eq!(anns[0].2.hint.as_ref().unwrap().display(), "int");
        assert_fmt(
            src,
            "let g = match 1 { 1 => { fn() {\n    let x: int = 1;\n    return x;\n} }, _ => \"n\" };\nlet x = \"keep\";\n",
        );
        // Interpolation hints: line numbers are relative to the interpolation
        // source, but slots stay aligned and the hint survives formatting.
        assert_fmt(
            "let s = f\"v={fn() { let x: int = 1; return x; }()}\";",
            "let s = \"\" + \"v=\" + fn() {\n    let x: int = 1;\n    return x;\n}();\n",
        );
        assert_fmt(
            "let m = f\"{match 1 { 1 => { let y: int = 2; y }, _ => 0 }}\";",
            "let m = f\"{match 1 { 1 => { let y: int = 2; y }, _ => 0 }}\";\n",
        );
    }

    #[test]
    fn fstring_escaped_quotes_preserve_comments_and_roundtrip() {
        assert_fmt(
            "let s = f\"{x ?? \\\"no\\\"}\"; // trailing\nlet y = 1;\n",
            "let s = f\"{x ?? \"no\"}\"; // trailing\nlet y = 1;\n",
        );
        assert_fmt(
            "let s = f\"{x ?? \\\"a}b\\\"}\";\n",
            "let s = f\"{x ?? \"a\\}b\"}\";\n",
        );
    }

    #[test]
    fn lossless_special_literals_roundtrip_and_disambiguate() {
        let src = concat!(
            "let p = 255;\n",
            "let h = 0xFF;\n",
            "let h2 = 0xDE_AD_BE_EF;\n",
            "let b = 0b1010_0101;\n",
            "let o = 0o755;\n",
            "let n = 1_000_000;\n",
            "let f = 3.14_15;\n",
            "let plain = \"A\";\n",
            "let hex_s = \"\\x41\";\n",
            "let uni_s = \"\\u{1F600}\";\n",
            "let raw = r\"a\\nb\";\n",
            "let raw_end = r\"C:\\\"; // trailing ok\n",
            "let neg = -0x10;\n",
            "let interp = f\"v={0xFF}\";\n",
        );
        assert_fmt(src, src);
    }
}
