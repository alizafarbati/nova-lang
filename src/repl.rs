//! Nova REPL — read-eval-print loop with meta commands and history.
//!
//! Behaviour matches the original in-main REPL:
//! 1. Try the buffer as a single expression. A bare `print(...)` call runs
//!    as-is; any other expression is wrapped in `print(...)` so its value echoes.
//! 2. Otherwise try the whole buffer as a program. If the error says the input
//!    is incomplete ("unexpected end of input"), keep buffering for the next
//!    line; any other error is printed and the buffer is cleared.
//!
//! The VM is persistent across inputs (globals and functions survive); errors
//! are printed to stderr and never end the session.
//!
//! On a TTY, lines are edited in place (Tab completion, history, cursor
//! movement) by the crate-free console editor below; piped input and consoles
//! that cannot enter raw mode are read as plain lines exactly as before.

use crate::ast;
use crate::builtins;
use crate::bytecode;
use crate::compiler;
use crate::lexer;
use crate::modules;
use crate::parser;
use crate::value::Value;
use crate::vm::VM;
use std::collections::BTreeMap;
use std::env;
use std::fs::OpenOptions;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const REPL_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROMPT: &str = "nova> ";
const CONT_PROMPT: &str = "  ...> ";

/// ANSI colors — used only in TTY mode.
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// Docs for VM-native builtins (ids 0..=9 live in vm.rs, not in builtins.rs).
const NATIVE_DOCS: &[(&str, &str, &str)] = &[
    ("print", "print(...values)", "Print values separated by spaces to stdout."),
    ("len", "len(x)", "Length of a string, array, or range."),
    ("push", "push(array, value)", "Append a value to an array and return the array."),
    ("pop", "pop(array)", "Remove and return the last element of an array."),
    ("str", "str(x)", "Convert a value to a string."),
    ("int", "int(x)", "Convert a value to an int."),
    ("float", "float(x)", "Convert a value to a float."),
    ("type", "type(x)", "Return the type name of a value."),
    ("assert", "assert(cond, msg?)", "Error if cond is falsy."),
    ("range", "range(a, b)", "Create an integer range a..b."),
];

/// Short docs for language keywords (used by `:doc <name>`).
const KEYWORDS: &[(&str, &str)] = &[
    ("let", "declare a variable: let name = expr;"),
    ("fn", "define a function: fn name(params) { ... }"),
    ("if", "conditional branch: if cond { ... } else { ... }"),
    ("else", "alternative branch for `if`."),
    ("elif", "else-if branch keyword."),
    ("while", "loop while a condition is truthy."),
    ("for", "iterate: for x in iterable { ... }"),
    ("in", "iteration clause of a `for` loop."),
    ("return", "return a value from a function."),
    ("break", "exit the innermost loop."),
    ("continue", "skip to the next loop iteration."),
    ("true", "boolean true literal."),
    ("false", "boolean false literal."),
    ("nil", "nil / null value literal."),
    ("and", "logical and operator (also `&&`)."),
    ("or", "logical or operator (also `||`)."),
    ("not", "logical not operator (also `!`)."),
    ("loop", "infinite loop: loop { ... } — exit with break."),
    ("**", "power operator (right-assoc): a ** b; also `x **= y`."),
    ("..", "exclusive range: a..b (b not included)."),
    ("..=", "inclusive range: a..=b (b included)."),
    ("?", "ternary conditional expression: cond ? a : b."),
    ("%=", "compound assignment: x %= y (remainder)."),
    ("map", "map literal: {\"k\": v, ...} — ordered string-keyed dictionary."),
];

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Run the REPL until EOF or `:quit`/`:exit`. Returns the process exit code (0).
pub fn run() -> i32 {
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();

    if tty {
        println!(
            "Nova {} REPL — type :help for commands, :quit to exit",
            REPL_VERSION
        );
    }

    let mut machine = VM::new();
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buffer = String::new();
    let mut session: Vec<String> = Vec::new();
    let mut history = if tty { History::load() } else { History::new() };

    loop {
        // Read one physical line: the interactive editor on a TTY, plain
        // stdin otherwise (or when the console editor is unavailable).
        let prompt = if buffer.is_empty() { PROMPT } else { CONT_PROMPT };
        let line = if tty {
            match read_line_tty(&machine, &mut history, prompt) {
                Some(ReadLine::Line(text)) => Some(format!("{}\n", text)),
                Some(ReadLine::Cancelled) => {
                    buffer.clear();
                    continue;
                }
                Some(ReadLine::Eof) => None,
                None => read_plain(&mut reader, tty, prompt),
            }
        } else {
            read_plain(&mut reader, false, "")
        };

        let line = match line {
            Some(line) => line,
            None => {
                // EOF: flush any still-buffered input so piped scripts ending
                // without a trailing newline are not silently dropped.
                if !buffer.trim().is_empty() {
                    let pending = std::mem::take(&mut buffer);
                    if let Err(e) = eval_line(&mut machine, &pending, Path::new(".")) {
                        print_error(&e, tty);
                    }
                }
                if tty {
                    println!();
                }
                return 0;
            }
        };

        let trimmed = line.trim();
        if tty && !trimmed.is_empty() {
            append_history(trimmed);
            history.push(trimmed);
        }

        if buffer.is_empty() {
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == ":quit" || trimmed == ":exit" {
                return 0;
            }
            if trimmed.starts_with(':') {
                handle_meta(&mut machine, trimmed, tty, &mut session);
                continue;
            }
        }

        buffer.push_str(&line);

        // Parse, expand imports, then run as an echoing expression or a program.
        match prepare(&buffer, Path::new(".")) {
            Ok(prepared) => {
                match run_prepared(&mut machine, prepared) {
                    Ok(()) => session.push(buffer.clone()),
                    Err(e) => print_error(&e, tty),
                }
                buffer.clear();
            }
            Err(e) => {
                if e.contains("unexpected end of input") {
                    // incomplete input -> keep buffering
                } else {
                    print_error(&e, tty);
                    buffer.clear();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Compilation / evaluation helpers
// ---------------------------------------------------------------------------

/// One complete REPL input, after import expansion, ready to run.
enum Prepared {
    /// A single expression: run it and echo its value.
    Echo(ast::Expr),
    /// A full program (statements, function defs, ...).
    Program(bytecode::Program),
}

/// Lex and parse `src` as a program. A REPL input may leave the final
/// statement's semicolon off (`import "m.nova"; f(1)`), so an "expected ';'"
/// at EOF is retried once with one appended. The retry only counts when the
/// result ends in a bare expression, so dangling `let`/assignment lines still
/// buffer as multi-line input.
fn parse_program_input(src: &str) -> Result<Vec<ast::Stmt>, String> {
    let tokens = lexer::lex(src)?;
    match parser::parse_program(tokens) {
        Ok(stmts) => Ok(stmts),
        Err(e) if e.contains("unexpected end of input") && e.contains("expected ';'") => {
            let retry = lexer::lex(&format!("{};", src)).and_then(parser::parse_program);
            match retry {
                Ok(stmts) if matches!(stmts.last(), Some(ast::Stmt::ExprStmt { .. })) => Ok(stmts),
                _ => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// Strict program compile used for files loaded from disk.
fn compile_program(src: &str, base: &Path) -> Result<bytecode::Program, String> {
    let stmts = parse_program_input(src)?;
    let stmts = modules::expand(stmts, base)?;
    crate::typecheck::check_or_error(&stmts)?;
    compiler::compile(&stmts)
}

/// Wrap `expr` in a `print(...)` call unless it already is one.
fn echo_stmt(expr: ast::Expr, line: usize) -> ast::Stmt {
    let is_print_call = matches!(&expr, ast::Expr::Call { callee, .. }
        if matches!(callee.as_ref(), ast::Expr::Var(n) if n == "print"));
    let expr = if is_print_call {
        expr
    } else {
        ast::Expr::Call {
            callee: Box::new(ast::Expr::Var("print".to_string())),
            args: vec![expr],
            line,
        }
    };
    ast::Stmt::ExprStmt { expr, line }
}

/// Decide how one complete REPL input should run.
///
/// Imports are expanded before the decision. The expression parser is tried
/// first because `{` starts a map literal there but a block in the statement
/// grammar. After expansion, `import "m.nova"; f(1)` still echoes `f(1)`, and
/// an input that collapses to a single expression echoes too.
fn prepare(src: &str, base: &Path) -> Result<Prepared, String> {
    let tokens = lexer::lex(src)?;
    if let Ok(expr) = parser::parse_expression(tokens) {
        return Ok(Prepared::Echo(expr));
    }
    let raw = parse_program_input(src)?;
    let had_import = raw
        .iter()
        .any(|s| matches!(s, ast::Stmt::Import { .. }));
    let mut stmts = modules::expand(raw, base)?;
    if had_import && matches!(stmts.last(), Some(ast::Stmt::ExprStmt { .. })) {
        if let Some(ast::Stmt::ExprStmt { expr, line }) = stmts.pop() {
            stmts.push(echo_stmt(expr, line));
        }
        return Ok(Prepared::Program({
            crate::typecheck::check_or_error(&stmts)?;
            compiler::compile(&stmts)?
        }));
    }
    if let [ast::Stmt::ExprStmt { expr, .. }] = stmts.as_slice() {
        return Ok(Prepared::Echo(expr.clone()));
    }
    Ok(Prepared::Program({
        crate::typecheck::check_or_error(&stmts)?;
        compiler::compile(&stmts)?
    }))
}

/// Run one prepared input on the session VM.
fn run_prepared(machine: &mut VM, prepared: Prepared) -> Result<(), String> {
    match prepared {
        Prepared::Echo(expr) => {
            let program = compile_expr_for_echo(expr)?;
            machine.run_program(&program)
        }
        Prepared::Program(program) => machine.run_program(&program),
    }
}

/// Compile an expression for REPL display: bare `print(...)` runs as-is,
/// everything else is wrapped in `print(<expr>)` so its value echoes.
fn compile_expr_for_echo(expr: ast::Expr) -> Result<bytecode::Program, String> {
    compiler::compile(&[echo_stmt(expr, 1)])
}

/// Evaluate `text` as an expression (echoing its value) or as a program,
/// expanding imports relative to `base`. Used by `:time` and EOF flush.
fn eval_line(machine: &mut VM, text: &str, base: &Path) -> Result<(), String> {
    let prepared = prepare(text, base)?;
    run_prepared(machine, prepared)
}

// ---------------------------------------------------------------------------
// Output helpers
// ---------------------------------------------------------------------------

fn print_error(msg: &str, tty: bool) {
    if tty {
        eprintln!("{}error: {}{}", RED, msg, RESET);
    } else {
        eprintln!("error: {}", msg);
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push_str("...");
        t
    }
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

fn history_path() -> PathBuf {
    match env::var("USERPROFILE") {
        Ok(home) if !home.is_empty() => PathBuf::from(home).join(".nova_history"),
        _ => PathBuf::from(".nova_history"),
    }
}

fn append_history(line: &str) {
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(history_path())
    {
        let _ = writeln!(f, "{}", line);
    }
}

// ---------------------------------------------------------------------------
// Interactive line editing (TTY only)
// ---------------------------------------------------------------------------

/// Plain line read used for piped input and as the TTY fallback when the
/// console editor is unavailable. Prints the prompt only on a TTY (exactly
/// like the original loop) and returns `None` on EOF or a read error.
fn read_plain(reader: &mut impl BufRead, tty: bool, prompt: &str) -> Option<String> {
    if tty {
        print!("{}{}{}", CYAN, prompt, RESET);
        let _ = io::stdout().flush();
    }
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

/// Outcome of reading one physical line with the console editor.
enum ReadLine {
    /// The submitted line, without the trailing newline.
    Line(String),
    /// Ctrl-C: the line was discarded.
    Cancelled,
    /// Ctrl-D on an empty line, or the console input went away.
    Eof,
}

/// In-memory history for Up/Down navigation: entries loaded from the history
/// file plus every line submitted this session. `index` walks the list and
/// `draft` holds the line being edited when navigation started.
#[derive(Debug, Default)]
struct History {
    entries: Vec<String>,
    index: Option<usize>,
    draft: String,
}

/// Upper bound on in-memory history entries (the file itself is unbounded).
const HISTORY_MAX: usize = 1000;

impl History {
    fn new() -> History {
        History::default()
    }

    /// Load the history file, keeping only the newest [`HISTORY_MAX`] entries.
    fn load() -> History {
        let mut history = History::new();
        if let Ok(text) = std::fs::read_to_string(history_path()) {
            for line in text.lines() {
                if !line.trim().is_empty() {
                    history.entries.push(line.to_string());
                }
            }
            history.trim();
        }
        history
    }

    /// Drop the oldest entries beyond [`HISTORY_MAX`].
    fn trim(&mut self) {
        let extra = self.entries.len().saturating_sub(HISTORY_MAX);
        self.entries.drain(..extra);
    }

    /// Record a submitted line; consecutive duplicates are skipped.
    fn push(&mut self, line: &str) {
        let line = line.trim_end();
        if !line.is_empty() && self.entries.last().map(String::as_str) != Some(line) {
            self.entries.push(line.to_string());
            self.trim();
        }
        self.index = None;
    }

    /// Older entry; `current` is the line being edited. Edits made to a
    /// recalled entry are kept when navigating away from it.
    fn up(&mut self, current: &str) -> Option<String> {
        match self.index {
            None => {
                let last = self.entries.len().checked_sub(1)?;
                self.draft = current.to_string();
                self.index = Some(last);
                Some(self.entries[last].clone())
            }
            Some(0) => None,
            Some(i) => {
                if !current.is_empty() {
                    self.entries[i] = current.to_string();
                }
                self.index = Some(i - 1);
                Some(self.entries[i - 1].clone())
            }
        }
    }

    /// Newer entry; past the newest one the draft is restored.
    fn down(&mut self, current: &str) -> Option<String> {
        match self.index {
            None => None,
            Some(i) if i + 1 < self.entries.len() => {
                if !current.is_empty() {
                    self.entries[i] = current.to_string();
                }
                self.index = Some(i + 1);
                Some(self.entries[i + 1].clone())
            }
            Some(i) => {
                if !current.is_empty() {
                    self.entries[i] = current.to_string();
                }
                self.index = None;
                Some(std::mem::take(&mut self.draft))
            }
        }
    }
}

/// The portable half of the interactive editor. Compiled on Windows (where
/// the console editor uses it) and in tests on every platform.
#[cfg(any(windows, test))]
mod editing {
    /// One editable input line: characters plus a cursor index (0..=len).
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct LineBuffer {
        chars: Vec<char>,
        cursor: usize,
    }

    impl LineBuffer {
        /// A buffer holding `text` with the cursor at its end.
        pub fn from_text(text: &str) -> LineBuffer {
            LineBuffer::default().insert_str(text)
        }

        pub fn text(&self) -> String {
            self.chars.iter().collect()
        }

        pub fn cursor(&self) -> usize {
            self.cursor
        }

        pub fn len(&self) -> usize {
            self.chars.len()
        }

        pub fn is_empty(&self) -> bool {
            self.chars.is_empty()
        }

        fn at(chars: Vec<char>, cursor: usize) -> LineBuffer {
            let cursor = cursor.min(chars.len());
            LineBuffer { chars, cursor }
        }

        /// Insert `c` at the cursor.
        pub fn insert(&self, c: char) -> LineBuffer {
            let mut chars = self.chars.clone();
            chars.insert(self.cursor, c);
            LineBuffer::at(chars, self.cursor + 1)
        }

        /// Insert every char of `s` at the cursor.
        pub fn insert_str(&self, s: &str) -> LineBuffer {
            let mut chars = self.chars.clone();
            for (i, c) in s.chars().enumerate() {
                chars.insert(self.cursor + i, c);
            }
            LineBuffer::at(chars, self.cursor + s.chars().count())
        }

        /// Delete the char before the cursor.
        pub fn backspace(&self) -> LineBuffer {
            let mut chars = self.chars.clone();
            if self.cursor > 0 {
                chars.remove(self.cursor - 1);
                return LineBuffer::at(chars, self.cursor - 1);
            }
            LineBuffer::at(chars, self.cursor)
        }

        /// Delete the char under the cursor.
        pub fn delete(&self) -> LineBuffer {
            let mut chars = self.chars.clone();
            if self.cursor < chars.len() {
                chars.remove(self.cursor);
            }
            LineBuffer::at(chars, self.cursor)
        }

        pub fn left(&self) -> LineBuffer {
            LineBuffer::at(self.chars.clone(), self.cursor.saturating_sub(1))
        }

        pub fn right(&self) -> LineBuffer {
            LineBuffer::at(self.chars.clone(), (self.cursor + 1).min(self.chars.len()))
        }

        pub fn home(&self) -> LineBuffer {
            LineBuffer::at(self.chars.clone(), 0)
        }

        pub fn end(&self) -> LineBuffer {
            LineBuffer::at(self.chars.clone(), self.chars.len())
        }

        /// Index where the word ending at the cursor starts. A word is a run
        /// of identifier characters (letters, digits, `_`) plus `:`, so meta
        /// commands like `:doc` complete as one word.
        pub fn word_start(&self) -> usize {
            let mut start = self.cursor;
            while start > 0 {
                let c = self.chars[start - 1];
                if c.is_alphanumeric() || c == '_' || c == ':' {
                    start -= 1;
                } else {
                    break;
                }
            }
            start
        }
    }

    /// What a Tab press did to the line.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TabResult {
        /// The line changed: the word was replaced by this buffer.
        Replaced(LineBuffer),
        /// Several candidates remain and no further common prefix exists.
        Ambiguous(Vec<String>),
        /// Nothing matches the word.
        Nothing,
    }

    /// Complete the word ending at the cursor against `candidates`
    /// (`(name, kind)` pairs, as returned by the REPL completion logic).
    ///
    /// A single match replaces the word; several matches extend it to their
    /// longest common prefix when that is longer than what was typed; any
    /// other case reports the candidates for display.
    pub fn complete(buf: &LineBuffer, candidates: &[(String, &'static str)]) -> TabResult {
        let start = buf.word_start();
        let prefix: String = buf.chars[start..buf.cursor].iter().collect();
        let hits: Vec<&String> = candidates
            .iter()
            .map(|(name, _)| name)
            .filter(|name| name.starts_with(&prefix))
            .collect();
        match hits.as_slice() {
            [] => TabResult::Nothing,
            [only] => TabResult::Replaced(replace_word(buf, start, only)),
            many => {
                let common = longest_common_prefix(many);
                if common.chars().count() > prefix.chars().count() {
                    TabResult::Replaced(replace_word(buf, start, &common))
                } else {
                    TabResult::Ambiguous(many.iter().map(|name| (*name).clone()).collect())
                }
            }
        }
    }

    /// Replace `chars[start..cursor]` with `word`, keeping the rest of the line.
    fn replace_word(buf: &LineBuffer, start: usize, word: &str) -> LineBuffer {
        let mut chars: Vec<char> = buf.chars[..start].to_vec();
        chars.extend(word.chars());
        chars.extend_from_slice(&buf.chars[buf.cursor..]);
        LineBuffer::at(chars, start + word.chars().count())
    }

    /// Longest common prefix (in chars) of `words`.
    fn longest_common_prefix(words: &[&String]) -> String {
        let first: Vec<char> = match words.first() {
            Some(word) => word.chars().collect(),
            None => return String::new(),
        };
        let mut len = first.len();
        for word in &words[1..] {
            let other: Vec<char> = word.chars().collect();
            len = len.min(other.len());
            let mut i = 0;
            while i < len && first[i] == other[i] {
                i += 1;
            }
            len = i;
        }
        first[..len].iter().collect()
    }

    /// Printed width of `s`, ignoring ANSI escape sequences.
    pub fn visible_width(s: &str) -> usize {
        let mut width = 0;
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                width += 1;
            }
        }
        width
    }

    /// Row and column of a cursor after `pos` columns on a terminal `width`
    /// wide. Terminals use deferred wrapping, so column `width` is the last
    /// column of the row, not the first cell of the next one.
    pub fn row_col(pos: usize, width: usize) -> (usize, usize) {
        let width = width.max(1);
        if pos > 0 && pos % width == 0 {
            (pos / width - 1, width - 1)
        } else {
            (pos / width, pos % width)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn names(list: &[&str]) -> Vec<(String, &'static str)> {
            list.iter().map(|n| ((*n).to_string(), "builtin")).collect()
        }

        #[test]
        fn insert_moves_cursor_and_keeps_surrounding_text() {
            let buf = LineBuffer::from_text("ac");
            let buf = buf.left().insert('b');
            assert_eq!(buf.text(), "abc");
            assert_eq!(buf.cursor(), 2);
            let buf = buf.home().insert('>');
            assert_eq!(buf.text(), ">abc");
            assert_eq!(buf.cursor(), 1);
        }

        #[test]
        fn backspace_and_delete_at_the_edges_are_noops() {
            let buf = LineBuffer::from_text("ab");
            assert_eq!(buf.home().backspace(), buf.home());
            assert_eq!(buf.end().delete(), buf.end());
            let mid = buf.left();
            assert_eq!(mid.backspace().text(), "b");
            assert_eq!(mid.delete().text(), "a");
        }

        #[test]
        fn movement_clamps_at_both_ends() {
            let buf = LineBuffer::from_text("hi");
            assert_eq!(buf.end().right(), buf.end());
            assert_eq!(buf.home().left(), buf.home());
            assert_eq!(buf.home().right().cursor(), 1);
            assert_eq!(buf.end().left().cursor(), 1);
        }

        #[test]
        fn word_start_spans_identifiers_and_colons() {
            assert_eq!(LineBuffer::from_text("let x = :doc").word_start(), 8);
            assert_eq!(LineBuffer::from_text("foo(ba").word_start(), 4);
            assert_eq!(LineBuffer::from_text("").word_start(), 0);
        }

        #[test]
        fn complete_unique_match_replaces_the_word() {
            let buf = LineBuffer::from_text("pri");
            match complete(&buf, &names(&["print", "pull"])) {
                TabResult::Replaced(next) => {
                    assert_eq!(next.text(), "print");
                    assert_eq!(next.cursor(), 5);
                }
                other => panic!("expected replacement, got {:?}", other),
            }
        }

        #[test]
        fn complete_extends_to_the_shared_prefix() {
            let buf = LineBuffer::from_text("pr");
            match complete(&buf, &names(&["print", "println", "push"])) {
                TabResult::Replaced(next) => {
                    assert_eq!(next.text(), "print");
                    assert_eq!(next.cursor(), 5);
                }
                other => panic!("expected shared-prefix extension, got {:?}", other),
            }
        }

        #[test]
        fn complete_lists_candidates_when_no_prefix_extends() {
            let buf = LineBuffer::from_text("print");
            match complete(&buf, &names(&["print", "println"])) {
                TabResult::Ambiguous(list) => {
                    assert_eq!(list, vec!["print".to_string(), "println".to_string()]);
                }
                other => panic!("expected ambiguity, got {:?}", other),
            }
        }

        #[test]
        fn complete_without_matches_reports_nothing() {
            let buf = LineBuffer::from_text("zzz");
            assert_eq!(complete(&buf, &names(&["print"])), TabResult::Nothing);
        }

        #[test]
        fn complete_keeps_text_after_the_cursor() {
            // Cursor between "pu" and " + 1".
            let buf = LineBuffer::from_text("pu + 1").home().right().right();
            match complete(&buf, &names(&["push"])) {
                TabResult::Replaced(next) => {
                    assert_eq!(next.text(), "push + 1");
                    assert_eq!(next.cursor(), 4);
                }
                other => panic!("expected replacement, got {:?}", other),
            }
        }

        #[test]
        fn complete_works_mid_word_on_meta_commands() {
            let buf = LineBuffer::from_text(":do");
            match complete(&buf, &names(&[":doc", ":help"])) {
                TabResult::Replaced(next) => assert_eq!(next.text(), ":doc"),
                other => panic!("expected replacement, got {:?}", other),
            }
        }

        #[test]
        fn visible_width_ignores_ansi_colors() {
            assert_eq!(visible_width("nova> "), 6);
            assert_eq!(visible_width("\x1b[36mnova> \x1b[0m"), 6);
            assert_eq!(visible_width(""), 0);
        }

        #[test]
        fn row_col_handles_the_wrap_boundary() {
            assert_eq!(row_col(0, 10), (0, 0));
            assert_eq!(row_col(9, 10), (0, 9));
            // Exactly at the edge the terminal is still on the last column
            // (deferred wrap).
            assert_eq!(row_col(10, 10), (0, 9));
            // One past the edge: the char wrapped to the next row and the
            // cursor follows it.
            assert_eq!(row_col(11, 10), (1, 1));
            assert_eq!(row_col(20, 10), (1, 9));
            assert_eq!(row_col(21, 10), (2, 1));
            // Degenerate widths behave like a one-column terminal.
            assert_eq!(row_col(5, 0), (4, 0));
        }
    }
}

/// Interactive line editor for the Windows console. It reads key events
/// directly (`ReadConsoleInputW`) while the console is in raw mode, renders
/// with ANSI escapes, and restores the console mode on every exit path.
#[cfg(windows)]
mod win_console {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::io::{self, Write};

    use super::editing::{complete, row_col, visible_width, LineBuffer, TabResult};
    use super::{completion_candidates, History, ReadLine};
    use crate::vm::VM;

    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;

    const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    const ENABLE_LINE_INPUT: u32 = 0x0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
    const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;

    const KEY_EVENT: u16 = 0x0001;

    const VK_BACK: u16 = 0x08;
    const VK_TAB: u16 = 0x09;
    const VK_RETURN: u16 = 0x0D;
    const VK_END: u16 = 0x23;
    const VK_HOME: u16 = 0x24;
    const VK_LEFT: u16 = 0x25;
    const VK_UP: u16 = 0x26;
    const VK_RIGHT: u16 = 0x27;
    const VK_DOWN: u16 = 0x28;
    const VK_DELETE: u16 = 0x2E;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct KeyEventRecord {
        key_down: i32,
        repeat_count: u16,
        virtual_key_code: u16,
        #[allow(dead_code)] // part of the FFI layout
        virtual_scan_code: u16,
        unicode_char: u16,
        #[allow(dead_code)] // part of the FFI layout
        control_key_state: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct InputRecord {
        event_type: u16,
        key_event: KeyEventRecord,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Coord {
        #[allow(dead_code)] // part of the FFI layout
        x: i16,
        #[allow(dead_code)] // part of the FFI layout
        y: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SmallRect {
        left: i16,
        #[allow(dead_code)] // part of the FFI layout
        top: i16,
        right: i16,
        #[allow(dead_code)] // part of the FFI layout
        bottom: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ConsoleScreenBufferInfo {
        #[allow(dead_code)] // part of the FFI layout
        size: Coord,
        #[allow(dead_code)] // part of the FFI layout
        cursor_position: Coord,
        #[allow(dead_code)] // part of the FFI layout
        attributes: u16,
        window: SmallRect,
        #[allow(dead_code)] // part of the FFI layout
        maximum_window_size: Coord,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(std_handle: u32) -> Handle;
        fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: Handle, mode: u32) -> i32;
        fn ReadConsoleInputW(
            console: Handle,
            buffer: *mut InputRecord,
            len: u32,
            read: *mut u32,
        ) -> i32;
        fn GetConsoleScreenBufferInfo(
            console: Handle,
            info: *mut ConsoleScreenBufferInfo,
        ) -> i32;
    }

    /// One interpreted key press.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Key {
        Char(char),
        Enter,
        Tab,
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        Home,
        End,
        CtrlC,
        CtrlD,
        /// Recognized but unused (Esc, PageUp, ...).
        Other,
    }

    /// Console handles plus the key queue (repeat events are expanded) and a
    /// pending UTF-16 high surrogate.
    pub(super) struct Console {
        stdin: Handle,
        stdout: Handle,
        queue: VecDeque<Key>,
        pending_high: Option<u16>,
    }

    impl Console {
        /// Open the console, or `None` when stdin/stdout are not real consoles
        /// (the caller then falls back to plain line reading).
        pub(super) fn open() -> Option<Console> {
            unsafe {
                let stdin = GetStdHandle(STD_INPUT_HANDLE);
                let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
                if stdin.is_null() || stdout.is_null() {
                    return None;
                }
                if stdin as isize == -1 || stdout as isize == -1 {
                    return None;
                }
                let mut mode = 0u32;
                if GetConsoleMode(stdin, &mut mode) == 0 {
                    return None;
                }
                if GetConsoleMode(stdout, &mut mode) == 0 {
                    return None;
                }
                Some(Console {
                    stdin,
                    stdout,
                    queue: VecDeque::new(),
                    pending_high: None,
                })
            }
        }

        /// Visible width of the console window in columns (80 when unknown).
        fn width(&self) -> usize {
            let mut info = ConsoleScreenBufferInfo::default();
            let ok = unsafe { GetConsoleScreenBufferInfo(self.stdout, &mut info) };
            if ok != 0 {
                let width = i32::from(info.window.right) - i32::from(info.window.left) + 1;
                if width > 0 {
                    return width as usize;
                }
            }
            80
        }

        fn write(&self, s: &str) {
            let mut out = io::stdout();
            let _ = out.write_all(s.as_bytes());
            let _ = out.flush();
        }

        /// Blocking key read; `None` when the console input disappeared.
        fn read_key(&mut self) -> Option<Key> {
            loop {
                if let Some(key) = self.queue.pop_front() {
                    return Some(key);
                }
                let mut record = InputRecord::default();
                let mut read = 0u32;
                let ok = unsafe { ReadConsoleInputW(self.stdin, &mut record, 1, &mut read) };
                if ok == 0 || read == 0 {
                    return None;
                }
                if record.event_type != KEY_EVENT || record.key_event.key_down == 0 {
                    continue;
                }
                if let Some(key) = self.translate(record.key_event) {
                    for _ in 1..record.key_event.repeat_count.max(1) {
                        self.queue.push_back(key);
                    }
                    return Some(key);
                }
            }
        }

        /// Map one KEY_EVENT record to a [`Key`]; `None` when more UTF-16
        /// units are needed (surrogate pair split across events).
        fn translate(&mut self, event: KeyEventRecord) -> Option<Key> {
            let ch = event.unicode_char;
            let key = match event.virtual_key_code {
                VK_RETURN => Key::Enter,
                VK_TAB => Key::Tab,
                VK_BACK => Key::Backspace,
                VK_DELETE => Key::Delete,
                VK_LEFT => Key::Left,
                VK_RIGHT => Key::Right,
                VK_UP => Key::Up,
                VK_DOWN => Key::Down,
                VK_HOME => Key::Home,
                VK_END => Key::End,
                _ => match ch {
                    0 => Key::Other,
                    3 => Key::CtrlC,
                    4 => Key::CtrlD,
                    c if c < 0x20 => Key::Other,
                    c => {
                        // Reassemble UTF-16 surrogate pairs into one char.
                        let code = if (0xD800..0xDC00).contains(&c) {
                            self.pending_high = Some(c);
                            return None;
                        } else if (0xDC00..0xE000).contains(&c) {
                            match self.pending_high.take() {
                                Some(high) => {
                                    0x10000
                                        + ((u32::from(high) - 0xD800) << 10)
                                        + (u32::from(c) - 0xDC00)
                                }
                                None => return None,
                            }
                        } else {
                            self.pending_high = None;
                            u32::from(c)
                        };
                        char::from_u32(code).map(Key::Char).unwrap_or(Key::Other)
                    }
                },
            };
            Some(key)
        }

        /// Edit one line interactively. Returns `None` when raw mode cannot be
        /// entered (the caller falls back to plain reading).
        pub(super) fn read_line(
            &mut self,
            machine: &VM,
            history: &mut History,
            prompt: &str,
        ) -> Option<ReadLine> {
            let _guard = RawGuard::enter(self)?;
            let prompt_width = visible_width(prompt);
            let mut prev_rows = 0usize;
            let mut buf = LineBuffer::default();
            let mut last_tab = false;

            loop {
                let width = self.width();
                self.render(prompt, prompt_width, &buf, width, &mut prev_rows);
                let key = match self.read_key() {
                    Some(key) => key,
                    None => {
                        self.write("\r\n");
                        return Some(ReadLine::Eof);
                    }
                };
                match apply_key(key, &mut buf, history, &mut last_tab, machine) {
                    Step::Continue => {}
                    Step::List(list) => {
                        let width = self.width();
                        self.clear_render(prev_rows);
                        prev_rows = 0;
                        self.write_candidates(&list, width);
                    }
                    Step::Submit(text) => {
                        self.end_line(prompt_width, &buf, width);
                        return Some(ReadLine::Line(text));
                    }
                    Step::Cancel => {
                        self.clear_render(prev_rows);
                        self.write("^C\r\n");
                        return Some(ReadLine::Cancelled);
                    }
                    Step::Eof => {
                        self.clear_render(prev_rows);
                        self.write("\r\n");
                        return Some(ReadLine::Eof);
                    }
                }
            }
        }

        /// Redraw prompt + line, keeping the terminal cursor on the edit
        /// position. `prev_rows` tracks how many rows the last render used so
        /// the next one can start from its first row.
        fn render(
            &self,
            prompt: &str,
            prompt_width: usize,
            buf: &LineBuffer,
            width: usize,
            prev_rows: &mut usize,
        ) {
            let total = prompt_width + buf.len();
            let (end_row, _) = row_col(total, width);
            let (cursor_row, cursor_col) = row_col(prompt_width + buf.cursor(), width);
            let mut out = String::new();
            if *prev_rows == 0 {
                // First render of this line: append at the cursor, like the
                // original prompt printing did.
                out.push_str(prompt);
                out.push_str(&buf.text());
            } else {
                out.push_str(&self.clear_sequence(*prev_rows));
                out.push_str(prompt);
                out.push_str(&buf.text());
            }
            if end_row > cursor_row {
                out.push_str(&format!("\x1b[{}A", end_row - cursor_row));
            }
            out.push('\r');
            if cursor_col > 0 {
                out.push_str(&format!("\x1b[{}C", cursor_col));
            }
            self.write(&out);
            *prev_rows = end_row + 1;
        }

        /// Escape sequence that returns to the first row of a render using
        /// `rows` rows and erases it.
        fn clear_sequence(&self, rows: usize) -> String {
            let mut out = String::new();
            if rows > 1 {
                out.push_str(&format!("\x1b[{}A", rows - 1));
            }
            out.push_str("\r\x1b[J");
            out
        }

        /// Erase the current render and park the cursor at its first row.
        fn clear_render(&self, rows: usize) {
            self.write(&self.clear_sequence(rows));
        }

        /// Move below the edited line and start a fresh line there.
        fn end_line(&self, prompt_width: usize, buf: &LineBuffer, width: usize) {
            let (end_row, _) = row_col(prompt_width + buf.len(), width);
            let (cursor_row, _) = row_col(prompt_width + buf.cursor(), width);
            let mut out = String::new();
            if end_row > cursor_row {
                out.push_str(&format!("\x1b[{}B", end_row - cursor_row));
            }
            out.push_str("\r\n");
            self.write(&out);
        }

        /// Print completion candidates below the line, wrapped to the width.
        fn write_candidates(&self, names: &[String], width: usize) {
            let width = width.max(1);
            let mut lines: Vec<String> = Vec::new();
            let mut line = String::new();
            let mut used = 0usize;
            for name in names {
                let item = format!("{}  ", name);
                let item_width = item.chars().count();
                if used > 0 && used + item_width > width {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push_str(&item);
                used += item_width;
            }
            if !line.is_empty() {
                lines.push(line);
            }
            for line in lines {
                self.write(line.trim_end());
                self.write("\r\n");
            }
        }
    }

    /// What one key press did, as decided by [`apply_key`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Step {
        /// Keep editing and redraw.
        Continue,
        /// Show these completion candidates below the line.
        List(Vec<String>),
        /// Enter: the line is submitted.
        Submit(String),
        /// Ctrl-C: the line is discarded.
        Cancel,
        /// Ctrl-D on an empty line.
        Eof,
    }

    /// Apply one key to the editing state. This is the testable core of the
    /// editor: no I/O, just buffer, history and the completion candidates.
    fn apply_key(
        key: Key,
        buf: &mut LineBuffer,
        history: &mut History,
        last_tab: &mut bool,
        machine: &VM,
    ) -> Step {
        let was_tab = *last_tab;
        *last_tab = matches!(key, Key::Tab);
        match key {
            Key::Char(c) => *buf = buf.insert(c),
            Key::Tab => match complete(buf, &completion_candidates(machine)) {
                TabResult::Replaced(next) => *buf = next,
                TabResult::Ambiguous(list) => {
                    // First Tab only extends the prefix (handled above);
                    // a second one lists the candidates.
                    if was_tab {
                        return Step::List(list);
                    }
                }
                TabResult::Nothing => {}
            },
            Key::Backspace => *buf = buf.backspace(),
            Key::Delete => *buf = buf.delete(),
            Key::Left => *buf = buf.left(),
            Key::Right => *buf = buf.right(),
            Key::Home => *buf = buf.home(),
            Key::End => *buf = buf.end(),
            Key::Up => {
                if let Some(line) = history.up(&buf.text()) {
                    *buf = LineBuffer::from_text(&line);
                }
            }
            Key::Down => {
                if let Some(line) = history.down(&buf.text()) {
                    *buf = LineBuffer::from_text(&line);
                }
            }
            Key::Enter => return Step::Submit(buf.text()),
            Key::CtrlC => return Step::Cancel,
            Key::CtrlD => {
                if buf.is_empty() {
                    return Step::Eof;
                }
                *buf = buf.delete();
            }
            Key::Other => {}
        }
        Step::Continue
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Editor core plus its state, for driving `apply_key` from tests.
        struct Harness {
            buf: LineBuffer,
            history: History,
            last_tab: bool,
            machine: VM,
        }

        impl Harness {
            fn new() -> Harness {
                Harness {
                    buf: LineBuffer::default(),
                    history: History::new(),
                    last_tab: false,
                    machine: VM::new(),
                }
            }

            /// Feed `keys` to the editor core and return the last step.
            fn feed(&mut self, keys: &[Key]) -> Step {
                let mut step = Step::Continue;
                for key in keys {
                    step = apply_key(
                        *key,
                        &mut self.buf,
                        &mut self.history,
                        &mut self.last_tab,
                        &self.machine,
                    );
                }
                step
            }

            fn feed_text(&mut self, text: &str) {
                for c in text.chars() {
                    self.feed(&[Key::Char(c)]);
                }
            }
        }

        #[test]
        fn typing_then_enter_submits_the_line() {
            let mut h = Harness::new();
            h.feed_text("ab");
            assert_eq!(h.feed(&[Key::Enter]), Step::Submit("ab".into()));
        }

        #[test]
        fn cursor_keys_edit_in_the_middle() {
            let mut h = Harness::new();
            h.feed_text("abc");
            // Two lefts put the cursor before 'b'; Delete removes it.
            h.feed(&[Key::Left, Key::Left, Key::Delete]);
            assert_eq!(h.buf.text(), "ac");
            assert_eq!(h.buf.cursor(), 1);
            // Home, right, Backspace removes 'a'.
            h.feed(&[Key::Home, Key::Right, Key::Backspace]);
            assert_eq!(h.buf.text(), "c");
            // End then Backspace removes 'c'.
            h.feed(&[Key::End, Key::Backspace]);
            assert_eq!(h.buf.text(), "");
        }

        #[test]
        fn ctrl_c_discards_and_ctrl_d_is_eof_only_when_empty() {
            let mut h = Harness::new();
            h.feed_text("xy");
            // Ctrl-D deletes the char under the cursor ('x' after Home).
            h.feed(&[Key::Home]);
            assert_eq!(h.feed(&[Key::CtrlD]), Step::Continue);
            assert_eq!(h.buf.text(), "y");
            assert_eq!(h.feed(&[Key::CtrlC]), Step::Cancel);
            let mut empty = Harness::new();
            assert_eq!(empty.feed(&[Key::CtrlD]), Step::Eof);
        }

        #[test]
        fn tab_completes_then_lists_on_the_second_press() {
            let mut h = Harness::new();
            h.feed_text("pr");
            // Unique match: "pr" becomes "print".
            assert_eq!(h.feed(&[Key::Tab]), Step::Continue);
            assert_eq!(h.buf.text(), "print");
            // ":c" is shared by :clear and :complete, so there is no prefix to
            // extend: the first Tab does nothing visible, the second lists.
            let mut h = Harness::new();
            h.feed_text(":c");
            assert_eq!(h.feed(&[Key::Tab]), Step::Continue);
            match h.feed(&[Key::Tab]) {
                Step::List(list) => {
                    assert!(list.contains(&":clear".to_string()), "{:?}", list);
                    assert!(list.contains(&":complete".to_string()), "{:?}", list);
                }
                other => panic!("expected a candidate list, got {:?}", other),
            }
        }

        #[test]
        fn up_and_down_walk_history_and_restore_the_draft() {
            let mut h = Harness::new();
            h.buf = LineBuffer::from_text("draft");
            h.history.push("first");
            h.history.push("second");
            h.feed(&[Key::Up]);
            assert_eq!(h.buf.text(), "second");
            h.feed(&[Key::Up]);
            assert_eq!(h.buf.text(), "first");
            // At the oldest entry Up is a no-op.
            h.feed(&[Key::Up]);
            assert_eq!(h.buf.text(), "first");
            h.feed(&[Key::Down]);
            assert_eq!(h.buf.text(), "second");
            h.feed(&[Key::Down]);
            assert_eq!(h.buf.text(), "draft");
        }
    }

    /// Raw console mode for the duration of one line edit. Drop restores the
    /// modes saved on entry (including on early returns).
    struct RawGuard {
        stdin: Handle,
        stdout: Handle,
        saved_in: u32,
        saved_out: u32,
    }

    impl RawGuard {
        fn enter(console: &Console) -> Option<RawGuard> {
            unsafe {
                let mut saved_in = 0u32;
                let mut saved_out = 0u32;
                if GetConsoleMode(console.stdin, &mut saved_in) == 0
                    || GetConsoleMode(console.stdout, &mut saved_out) == 0
                {
                    return None;
                }
                // No echo, no line buffering, and Ctrl-C reaches us as a key
                // instead of killing the process (only while editing). Quick
                // edit is off so a mouse selection cannot freeze input.
                let raw_in = (saved_in
                    & !(ENABLE_LINE_INPUT
                        | ENABLE_ECHO_INPUT
                        | ENABLE_PROCESSED_INPUT
                        | ENABLE_QUICK_EDIT_MODE))
                    | ENABLE_EXTENDED_FLAGS;
                if SetConsoleMode(console.stdin, raw_in) == 0 {
                    return None;
                }
                if SetConsoleMode(console.stdout, saved_out | ENABLE_VIRTUAL_TERMINAL_PROCESSING) == 0
                {
                    let _ = SetConsoleMode(console.stdin, saved_in);
                    return None;
                }
                Some(RawGuard {
                    stdin: console.stdin,
                    stdout: console.stdout,
                    saved_in,
                    saved_out,
                })
            }
        }
    }

    impl Drop for RawGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetConsoleMode(self.stdin, self.saved_in);
                let _ = SetConsoleMode(self.stdout, self.saved_out);
            }
        }
    }
}

/// Read one physical line with the interactive editor.
///
/// `None` means the console editor is unavailable (not a real console, or a
/// console-mode call failed): the caller falls back to plain line reading.
#[cfg(windows)]
fn read_line_tty(machine: &VM, history: &mut History, prompt: &str) -> Option<ReadLine> {
    win_console::Console::open()?.read_line(machine, history, prompt)
}

/// No interactive editor off Windows: always fall back to plain reading.
#[cfg(not(windows))]
fn read_line_tty(_machine: &VM, _history: &mut History, _prompt: &str) -> Option<ReadLine> {
    None
}


// ---------------------------------------------------------------------------
// Meta commands
// ---------------------------------------------------------------------------

fn split_command(line: &str) -> (&str, &str) {
    let line = line.trim();
    match line.find(char::is_whitespace) {
        Some(i) => (&line[..i], line[i..].trim()),
        None => (line, ""),
    }
}

fn handle_meta(machine: &mut VM, line: &str, tty: bool, session: &mut Vec<String>) {
    let (cmd, arg) = split_command(line);
    match cmd {
        ":help" => print_help(),
        ":vars" => cmd_vars(machine),
        ":funcs" => cmd_funcs(machine),
        ":version" => println!("nova {}", REPL_VERSION),
        ":builtins" => cmd_builtins(arg),
        ":history" => cmd_history(),
        ":clear" => cmd_clear(tty),
        ":bench" => {
            if arg.is_empty() {
                print_error("usage: :bench <expr>", tty);
            } else if let Err(e) = cmd_bench(machine, arg) {
                print_error(&e, tty);
            }
        }
        ":save" => {
            if arg.is_empty() {
                print_error("usage: :save <file>", tty);
            } else {
                cmd_save(arg, session, tty);
            }
        }
        ":type" => {
            if arg.is_empty() {
                print_error("usage: :type <expr>", tty);
            } else if let Err(e) = cmd_type(machine, arg) {
                print_error(&e, tty);
            }
        }
        ":doc" => {
            if arg.is_empty() {
                print_error("usage: :doc <name>", tty);
            } else {
                cmd_doc(machine, arg);
            }
        }
        ":complete" => cmd_complete(machine, arg),
        ":time" => {
            if arg.is_empty() {
                print_error("usage: :time <expr-or-stmt>", tty);
            } else {
                let start = Instant::now();
                let result = eval_line(machine, arg, Path::new("."));
                let elapsed = start.elapsed();
                if let Err(e) = result {
                    print_error(&e, tty);
                }
                println!("{:.3} ms", elapsed.as_secs_f64() * 1000.0);
            }
        }
        ":ast" => {
            if arg.is_empty() {
                print_error("usage: :ast <expr>", tty);
            } else {
                match lexer::lex(arg).and_then(parser::parse_expression) {
                    Ok(expr) => println!("{:#?}", expr),
                    Err(e) => print_error(&e, tty),
                }
            }
        }
        ":disasm" => cmd_disasm(machine),
        ":reset" => {
            *machine = VM::new();
            if tty {
                println!("reset");
            }
        }
        ":load" => {
            if arg.is_empty() {
                print_error("usage: :load <file>", tty);
            } else {
                cmd_load(machine, arg, tty);
            }
        }
        ":import" => {
            if arg.is_empty() {
                print_error("usage: :import <file>", tty);
            } else {
                let path = arg.trim().trim_matches('"');
                if let Err(e) = import_file(machine, path) {
                    print_error(&e, tty);
                }
            }
        }
        ":quit" | ":exit" => {}
        other => print_error(
            &format!("unknown command '{}' (type :help for commands)", other),
            tty,
        ),
    }
}

/// Every meta command handled by `handle_meta` (also checked against `:help`).
const META_COMMANDS: &[&str] = &[
    ":help", ":quit", ":exit", ":vars", ":funcs", ":version", ":builtins", ":history",
    ":clear", ":bench", ":save", ":type", ":doc", ":time", ":ast", ":disasm", ":reset",
    ":load", ":import", ":complete",
];

/// Lines printed by `:help`; every meta command in `handle_meta` must appear.
const HELP_LINES: &[&str] = &[
    "Commands:",
    "  :help            show this help",
    "  :quit, :exit     exit the REPL",
    "  :vars            list global variables and functions",
    "  :funcs           list loaded chunks (name, arity, instructions)",
    "  :type <expr>     evaluate an expression and print its type",
    "  :doc <name>      show docs for a builtin, keyword, function, or variable",
    "  :complete [pfx]  list sorted completion candidates for a prefix",
    "  :time <code>     evaluate an expression or statement and print elapsed ms",
    "  :ast <expr>      print the parsed AST of an expression",
    "  :disasm          disassemble all loaded chunks",
    "  :reset           start a fresh VM",
    "  :load <file>     load and run a .nova source file",
    "  :import <file>   import a module file into this session (definitions persist)",
    "  :save <file>     save this session's executed inputs (replayable with :load)",
    "  :bench <expr>    compile once, run expr 1000x, print min/avg ms",
    "  :builtins [pat]  list all builtins (optionally filtered by substring)",
    "  :history         show the last 50 history entries",
    "  :clear           clear the terminal (TTY only)",
    "  :version         print the nova version",
    "  (TTY only: Tab completes, Up/Down history, Left/Right/Home/End move, Ctrl-C cancels.)",
];

fn print_help() {
    for line in HELP_LINES {
        println!("{}", line);
    }
}

fn cmd_vars(machine: &VM) {
    let mut entries: Vec<(&String, &Value)> = machine
        .globals()
        .iter()
        .filter(|(_, v)| v.as_builtin().is_none())
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    if entries.is_empty() {
        println!("(no variables)");
        return;
    }
    for (name, v) in entries {
        let shown = if v.as_function().is_some() {
            "<function>".to_string()
        } else {
            truncate(&v.display(), 120)
        };
        println!("{} = {}", name, shown);
    }
}

fn cmd_funcs(machine: &VM) {
    let chunks = machine.chunks();
    if chunks.is_empty() {
        println!("(no functions loaded)");
        return;
    }
    for (i, ch) in chunks.iter().enumerate() {
        println!(
            "[{}] {} — arity {}, {} instructions",
            i,
            ch.name,
            ch.arity,
            ch.code.len()
        );
    }
}

fn cmd_type(machine: &mut VM, arg: &str) -> Result<(), String> {
    let tokens = lexer::lex(arg)?;
    let expr = parser::parse_expression(tokens)?;
    let type_call = ast::Expr::Call {
        callee: Box::new(ast::Expr::Var("type".to_string())),
        args: vec![expr],
        line: 1,
    };
    let print_call = ast::Expr::Call {
        callee: Box::new(ast::Expr::Var("print".to_string())),
        args: vec![type_call],
        line: 1,
    };
    let stmts = vec![ast::Stmt::ExprStmt {
        expr: print_call,
        line: 1,
    }];
    let program = compiler::compile(&stmts)?;
    machine.run_program(&program)
}

fn cmd_doc(machine: &VM, name: &str) {
    if let Some(d) = builtins::docs().iter().find(|d| d.name == name) {
        println!("{} — {} [{}]", d.signature, d.description, d.category);
        return;
    }
    if let Some((_, sig, desc)) = NATIVE_DOCS.iter().find(|(n, _, _)| *n == name) {
        println!("{} — {} [builtin]", sig, desc);
        return;
    }
    if let Some((_, desc)) = KEYWORDS.iter().find(|(n, _)| *n == name) {
        println!("keyword {} — {}", name, desc);
        return;
    }
    if let Some(info) = describe_symbol(machine, name) {
        println!("{}", info);
        return;
    }
    println!("no docs for '{}'", name);
}

/// Describe a session symbol: loaded functions report their chunk name,
/// arity and instruction count; other globals report their current value.
fn describe_symbol(machine: &VM, name: &str) -> Option<String> {
    if let Some(value) = machine.globals().get(name) {
        if value.as_builtin().is_some() {
            return None;
        }
        if let Some(idx) = value.as_function() {
            if let Some(ch) = machine.chunks().get(idx) {
                return Some(chunk_info(ch, idx));
            }
        }
        return Some(format!(
            "{} = {}  [variable]",
            name,
            truncate(&value.display(), 120)
        ));
    }
    let idx = machine.chunks().iter().position(|c| c.name == name)?;
    Some(chunk_info(&machine.chunks()[idx], idx))
}

/// One-line summary of a loaded chunk.
fn chunk_info(ch: &bytecode::Chunk, idx: usize) -> String {
    format!(
        "function {} [chunk {}] — arity {}, {} instructions",
        ch.name,
        idx,
        ch.arity,
        ch.code.len()
    )
}

/// Collect every completion candidate: meta commands, keywords, builtin
/// names, and session symbols (VM globals plus loaded chunk names). Names are
/// deduped (the most specific kind wins: symbol > command > builtin > keyword)
/// and the result is sorted by name.
fn completion_candidates(machine: &VM) -> Vec<(String, &'static str)> {
    let mut map: BTreeMap<String, &'static str> = BTreeMap::new();
    // Insert in ascending priority: a later insert overwrites the earlier kind.
    for (name, _) in KEYWORDS {
        map.insert((*name).to_string(), "keyword");
    }
    for name in NATIVE_DOCS
        .iter()
        .map(|(n, _, _)| *n)
        .chain(builtins::names().iter().copied())
    {
        map.insert(name.to_string(), "builtin");
    }
    for cmd in META_COMMANDS {
        map.insert((*cmd).to_string(), "command");
    }
    for ch in machine.chunks() {
        if is_symbol_name(&ch.name) {
            map.insert(ch.name.clone(), "function");
        }
    }
    for (name, value) in machine.globals() {
        // Builtins live in the globals table too; they are already listed.
        if value.as_builtin().is_some() {
            continue;
        }
        let kind = if value.as_function().is_some() {
            "function"
        } else {
            "variable"
        };
        map.insert(name.clone(), kind);
    }
    map.into_iter().collect()
}

/// Candidates whose name starts with `prefix`.
fn completions_for(machine: &VM, prefix: &str) -> Vec<(String, &'static str)> {
    completion_candidates(machine)
        .into_iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect()
}

/// True for plain identifier-shaped names (filters synthetic chunk names like
/// `<main>` or `<closure@12>` out of completions).
fn is_symbol_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `:complete <prefix>` — list every candidate matching `prefix`, one per
/// line as `name  kind`. An empty prefix lists everything with a count header.
fn cmd_complete(machine: &VM, prefix: &str) {
    let hits = completions_for(machine, prefix);
    if prefix.is_empty() {
        println!("{} completion candidates", hits.len());
    } else if hits.is_empty() {
        println!("(no completions for '{}')", prefix);
        return;
    }
    let width = hits
        .iter()
        .map(|(n, _)| n.chars().count())
        .max()
        .unwrap_or(0);
    for (name, kind) in hits {
        println!("{:width$}  {}", name, kind, width = width);
    }
}

fn cmd_disasm(machine: &VM) {
    let program = bytecode::Program {
        chunks: machine.chunks().to_vec(),
        functions: vec![],
    };
    let text = bytecode::disassemble(&program);
    if text.is_empty() {
        println!("(no chunks loaded)");
    } else {
        print!("{}", text);
        let _ = io::stdout().flush();
    }
}

fn cmd_load(machine: &mut VM, arg: &str, tty: bool) {
    let path = arg.trim().trim_matches('"');
    if let Err(e) = load_file(machine, path) {
        print_error(&e, tty);
    }
}

/// Directory that a file's own `import`s resolve against.
fn file_base(path: &str) -> &Path {
    match Path::new(path).parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Read `path`, expand its imports relative to the file, compile and run it
/// as a program in the session VM so its definitions persist.
fn eval_file(machine: &mut VM, path: &str) -> Result<(), String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read '{}': {}", path, e))?;
    let src = src.trim_start_matches('\u{feff}');
    let program = compile_program(src, file_base(path))?;
    machine.run_program(&program)
}

/// `:load <file>` — run a source file as a script.
fn load_file(machine: &mut VM, path: &str) -> Result<(), String> {
    eval_file(machine, path)
}

/// `:import <file>` — load a module file into the session; its `fn`/`let`
/// definitions stay available for later inputs.
fn import_file(machine: &mut VM, path: &str) -> Result<(), String> {
    eval_file(machine, path)
}

fn cmd_builtins(filter: &str) {
    let mut names: Vec<&str> = Vec::new();
    for (n, _, _) in NATIVE_DOCS {
        names.push(n);
    }
    for d in builtins::docs() {
        names.push(d.name);
    }
    let f = filter.trim().to_ascii_lowercase();
    let hits: Vec<&str> = names
        .into_iter()
        .filter(|n| f.is_empty() || n.to_ascii_lowercase().contains(&f))
        .collect();
    println!("{} builtin(s)", hits.len());
    if !hits.is_empty() {
        println!("{}", hits.join(" "));
    }
}

fn cmd_history() {
    match std::fs::read_to_string(history_path()) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(50);
            for l in &lines[start..] {
                println!("{}", l);
            }
        }
        Err(_) => println!("(no history)"),
    }
}

fn cmd_clear(tty: bool) {
    if tty {
        print!("\x1b[2J\x1b[H");
        let _ = io::stdout().flush();
    }
}

/// `:bench <expr>` — compile the input once (imports expanded), run it 1000
/// times against the live VM, and report the min / average wall-clock ms.
fn cmd_bench(machine: &mut VM, arg: &str) -> Result<(), String> {
    let program = match prepare(arg, Path::new("."))? {
        Prepared::Echo(expr) => {
            let stmts = vec![ast::Stmt::ExprStmt { expr, line: 1 }];
            compiler::compile(&stmts)?
        }
        Prepared::Program(program) => program,
    };
    const RUNS: usize = 1000;
    let base_chunks = machine.chunks().len();
    let mut min_ms = f64::MAX;
    let mut total_ms = 0.0f64;
    for _ in 0..RUNS {
        let start = Instant::now();
        let result = machine.run_program(&program);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        machine.truncate_chunks(base_chunks);
        result?;
        total_ms += ms;
        if ms < min_ms {
            min_ms = ms;
        }
    }
    println!(
        "bench: min {:.3} ms, avg {:.3} ms over {} runs",
        min_ms,
        total_ms / RUNS as f64,
        RUNS
    );
    Ok(())
}

fn cmd_save(arg: &str, session: &[String], tty: bool) {
    let path = arg.trim().trim_matches('"');
    let mut out = String::new();
    for entry in session {
        out.push_str(entry.trim_end());
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    match std::fs::write(path, out) {
        Ok(()) => println!("saved {} input(s) to {}", session.len(), path),
        Err(e) => print_error(&format!("cannot write '{}': {}", path, e), tty),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmpdir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("nova_repl_{}_{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn run_text(machine: &mut VM, src: &str, base: &Path) -> Result<(), String> {
        let prepared = prepare(src, base)?;
        run_prepared(machine, prepared)
    }

    fn int_global(machine: &VM, name: &str) -> i64 {
        machine
            .globals()
            .get(name)
            .unwrap_or_else(|| panic!("global {} missing", name))
            .as_int()
            .unwrap_or_else(|| panic!("global {} is not an int", name))
    }

    #[test]
    fn prepare_expands_imports_before_compiling() {
        let dir = tmpdir("expand");
        write(
            &dir,
            "helper.nova",
            "fn tri(x) { return x * 3; }\nlet K = 7;\n",
        );
        let mut machine = VM::new();
        run_text(&mut machine, "import \"helper.nova\"; let y = tri(K);", &dir).unwrap();
        assert_eq!(int_global(&machine, "y"), 21);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_then_trailing_expression_still_runs() {
        let dir = tmpdir("echo");
        write(&dir, "h.nova", "fn inc(x) { return x + 1; }\n");
        let mut machine = VM::new();
        // No trailing semicolon: the lenient parse accepts it, and because an
        // import is present the final expression is echoed (wrapped in print).
        run_text(&mut machine, "import \"h.nova\"; inc(1)", &dir).unwrap();
        assert!(machine.globals().get("inc").unwrap().as_function().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn echo_stmt_wraps_non_print_expressions_only() {
        match echo_stmt(ast::Expr::Int(1), 1) {
            ast::Stmt::ExprStmt {
                expr: ast::Expr::Call { callee, args, .. },
                ..
            } => {
                assert!(matches!(*callee, ast::Expr::Var(ref n) if n == "print"));
                assert!(matches!(args[0], ast::Expr::Int(1)));
            }
            other => panic!("expected a print call, got {:?}", other),
        }
        let print = ast::Expr::Call {
            callee: Box::new(ast::Expr::Var("print".to_string())),
            args: vec![ast::Expr::Int(1)],
            line: 1,
        };
        match echo_stmt(print, 1) {
            ast::Stmt::ExprStmt {
                expr: ast::Expr::Call { args, .. },
                ..
            } => assert!(
                matches!(args[0], ast::Expr::Int(1)),
                "a bare print call must not be wrapped again"
            ),
            other => panic!("expected the bare print call, got {:?}", other),
        }
    }

    #[test]
    fn nested_imports_resolve_relative_to_importing_file() {
        let dir = tmpdir("nested");
        write(
            &dir,
            "pkg/outer.nova",
            "import \"inner.nova\";\nfn outer(x) { return inner(x) + 1; }\n",
        );
        write(&dir, "pkg/inner.nova", "fn inner(x) { return x * 10; }\n");
        let mut machine = VM::new();
        run_text(
            &mut machine,
            "import \"pkg/outer.nova\"; let z = outer(2);",
            &dir,
        )
        .unwrap();
        assert_eq!(int_global(&machine, "z"), 21);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_import_file_is_harmless() {
        let dir = tmpdir("empty");
        write(&dir, "empty.nova", "\n");
        let mut machine = VM::new();
        run_text(&mut machine, "import \"empty.nova\"; let a = 1;", &dir).unwrap();
        assert_eq!(int_global(&machine, "a"), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_meta_command_keeps_definitions_in_session() {
        let dir = tmpdir("meta");
        let defs = write(
            &dir,
            "defs.nova",
            "fn sq(x) { return x * x; }\nlet base = 5;\n",
        );
        let mut machine = VM::new();
        import_file(&mut machine, defs.to_str().unwrap()).unwrap();
        assert_eq!(int_global(&machine, "base"), 5);
        assert!(machine.globals().get("sq").unwrap().as_function().is_some());
        run_text(&mut machine, "let got = sq(base);", &dir).unwrap();
        assert_eq!(int_global(&machine, "got"), 25);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_meta_command_expands_nested_imports() {
        let dir = tmpdir("meta_nested");
        write(&dir, "lib/base.nova", "let factor = 3;\n");
        let main = write(
            &dir,
            "lib/main.nova",
            "import \"base.nova\";\nfn scale(x) { return x * factor; }\n",
        );
        let mut machine = VM::new();
        import_file(&mut machine, main.to_str().unwrap()).unwrap();
        run_text(&mut machine, "let r = scale(4);", &dir).unwrap();
        assert_eq!(int_global(&machine, "r"), 12);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_meta_command_reports_missing_file() {
        let mut machine = VM::new();
        let err = import_file(&mut machine, "nova_missing_file_12345.nova").unwrap_err();
        assert!(err.contains("cannot read"), "{}", err);
    }

    #[test]
    fn load_expands_imports_relative_to_file() {
        let dir = tmpdir("load");
        write(&dir, "sub/util.nova", "fn dbl(x) { return x * 2; }\n");
        let prog = write(
            &dir,
            "sub/prog.nova",
            "import \"util.nova\";\nlet v = dbl(21);\n",
        );
        let mut machine = VM::new();
        load_file(&mut machine, prog.to_str().unwrap()).unwrap();
        assert_eq!(int_global(&machine, "v"), 42);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn help_lists_every_meta_command() {
        for cmd in META_COMMANDS {
            assert!(
                HELP_LINES.iter().any(|line| line.contains(cmd)),
                ":help does not mention {}",
                cmd
            );
        }
    }

    #[test]
    fn complete_lists_all_candidate_kinds_sorted() {
        let mut machine = VM::new();
        run_text(
            &mut machine,
            "let x = 5; fn fib(n) { return n; }",
            Path::new("."),
        )
        .unwrap();
        let all = completion_candidates(&machine);
        let kind = |name: &str| all.iter().find(|(n, _)| n == name).map(|(_, k)| *k);
        assert_eq!(kind(":help"), Some("command"));
        assert_eq!(kind(":complete"), Some("command"));
        assert_eq!(kind("while"), Some("keyword"));
        assert_eq!(kind("len"), Some("builtin"));
        assert_eq!(kind("sha256"), Some("builtin"));
        assert_eq!(kind("x"), Some("variable"));
        assert_eq!(kind("fib"), Some("function"));
        let mut names: Vec<&String> = all.iter().map(|(n, _)| n).collect();
        let mut expected = names.clone();
        expected.sort();
        expected.dedup();
        names.sort();
        assert_eq!(names, expected, "candidates must be deduped");
    }

    #[test]
    fn complete_prefix_filters_candidates() {
        let machine = VM::new();
        let hits = completions_for(&machine, "le");
        let names: Vec<&str> = hits.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"len"), "hits: {:?}", names);
        assert!(names.contains(&"let"), "hits: {:?}", names);
        assert!(!names.contains(&"while"), "hits: {:?}", names);
        assert!(completions_for(&machine, "zzz_no_such").is_empty());

        let command_hits = completions_for(&machine, ":");
        assert!(command_hits.iter().any(|(n, _)| n == ":doc"));
        assert!(command_hits.iter().all(|(n, _)| n.starts_with(':')));
    }

    #[test]
    fn doc_describes_loaded_functions_and_variables() {
        let mut machine = VM::new();
        run_text(
            &mut machine,
            "let x = 5; fn add2(a, b) { return a + b; }",
            Path::new("."),
        )
        .unwrap();
        let info = describe_symbol(&machine, "add2").expect("chunk info for add2");
        assert!(info.contains("arity 2"), "{}", info);
        assert!(info.contains("instructions"), "{}", info);
        let var = describe_symbol(&machine, "x").expect("variable info for x");
        assert!(var.contains("[variable]"), "{}", var);
        assert!(var.contains('5'), "{}", var);
        assert!(describe_symbol(&machine, "not_defined_anywhere").is_none());
    }

    #[test]
    fn history_navigates_entries_and_restores_the_draft() {
        let mut history = History::new();
        history.push("one");
        history.push("two");
        assert_eq!(history.up("draft"), Some("two".to_string()));
        assert_eq!(history.up("two"), Some("one".to_string()));
        assert_eq!(history.up("one"), None);
        assert_eq!(history.down("one"), Some("two".to_string()));
        assert_eq!(history.down("two"), Some("draft".to_string()));
        assert_eq!(history.down(""), None);
    }

    #[test]
    fn history_skips_consecutive_duplicates_and_empty_lines() {
        let mut history = History::new();
        history.push("x");
        history.push("x");
        history.push("");
        assert_eq!(history.entries, vec!["x".to_string()]);
    }

    #[test]
    fn history_keeps_edits_to_recalled_lines() {
        let mut history = History::new();
        history.push("a");
        history.push("b");
        assert_eq!(history.up(""), Some("b".to_string()));
        // Edit the recalled line, then go older: the edit is kept.
        assert_eq!(history.up("b2"), Some("a".to_string()));
        assert_eq!(history.down("a"), Some("b2".to_string()));
    }

    #[test]
    fn read_plain_returns_lines_then_none() {
        let mut input = std::io::Cursor::new(b"a\nb\n".to_vec());
        assert_eq!(read_plain(&mut input, false, ""), Some("a\n".to_string()));
        assert_eq!(read_plain(&mut input, false, ""), Some("b\n".to_string()));
        assert_eq!(read_plain(&mut input, false, ""), None);
    }
}
