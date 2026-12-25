//! Nova regex-lite builtins (v0.4) — extension module.
//!
//! Follows the frozen stdlib-module contract: `names()` / `docs()` / `call(rel, args)`.
//!
//! A hand-rolled backtracking regex engine (no external crates):
//! literals, `.`, classes `[a-z0-9_]` / `[^...]`, escapes `\d \w \s \D \W \S`,
//! anchors `^ $`, groups `(...)` and `(?:...)`, alternation `|`, and the
//! quantifiers `* + ? {n} {n,} {n,m}` plus their lazy `?` variants.
//! A step limit keeps pathological patterns from hanging the VM.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "re_match",
    "re_find",
    "re_find_all",
    "re_replace",
    "re_split",
    "re_groups",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "re_match", signature: "re_match(pattern, text) -> bool", description: "True when pattern matches anywhere in text.", category: "regex" },
    BuiltinDoc { name: "re_find", signature: "re_find(pattern, text) -> string|nil", description: "First match of pattern in text, or nil when there is none.", category: "regex" },
    BuiltinDoc { name: "re_find_all", signature: "re_find_all(pattern, text) -> array", description: "All non-overlapping matches of pattern in text.", category: "regex" },
    BuiltinDoc { name: "re_replace", signature: "re_replace(pattern, text, replacement) -> string", description: "Replace every match; $0-$9 insert captured groups, $$ is a literal $.", category: "regex" },
    BuiltinDoc { name: "re_split", signature: "re_split(pattern, text) -> array", description: "Split text on every match of pattern.", category: "regex" },
    BuiltinDoc { name: "re_groups", signature: "re_groups(pattern, text) -> array|nil", description: "First match plus its capture groups (nil for unmatched groups); nil when nothing matches.", category: "regex" },
];

/// Regex builtin names in dispatch order (rel id = index).
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for regex builtins by 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    match rel {
        0 => b_re_match(&args),
        1 => b_re_find(&args),
        2 => b_re_find_all(&args),
        3 => b_re_replace(&args),
        4 => b_re_split(&args),
        5 => b_re_groups(&args),
        _ => Err(format!("unknown regex builtin {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// Pattern AST + compiler
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit,
    Word,
    Space,
    NotDigit,
    NotWord,
    NotSpace,
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Start,
    End,
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Group(Box<Node>, usize),
    NonCap(Box<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
}

#[derive(Clone, Debug)]
enum Inst {
    Char(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Start,
    End,
    Save(usize),
    Split(usize, usize),
    Jmp(usize),
    Match,
}

struct Prog {
    insts: Vec<Inst>,
    ngroups: usize,
}

const STEP_LIMIT: u64 = 1_000_000;
const MAX_REPEAT: u32 = 1000;

struct Parser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
}

impl Parser {
    fn new(pat: &str) -> Parser {
        Parser { chars: pat.chars().collect(), pos: 0, groups: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn err<T>(&self, msg: &str) -> Result<T, String> {
        Err(format!("re: {} at char {}", msg, self.pos))
    }

    fn parse(mut self) -> Result<(Node, usize), String> {
        let node = self.parse_alt()?;
        if self.pos < self.chars.len() {
            return self.err("unmatched ')'");
        }
        Ok((node, self.groups))
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.eat('|') {
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            items.push(self.parse_repeat()?);
        }
        Ok(Node::Concat(items))
    }

    fn parse_uint(&mut self) -> Option<u32> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<u32>().ok()
    }

    fn parse_repeat(&mut self) -> Result<Node, String> {
        let atom = self.parse_atom()?;
        let (min, max): (u32, Option<u32>) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                // `{` only starts a repetition when it parses as {n} / {n,} / {n,m};
                // otherwise it is a literal brace.
                let save = self.pos;
                self.pos += 1;
                match self.parse_uint() {
                    None => {
                        self.pos = save;
                        return Ok(atom);
                    }
                    Some(n) => {
                        let m: Option<Option<u32>> = if self.eat('}') {
                            Some(Some(n))
                        } else if self.eat(',') {
                            if self.eat('}') {
                                Some(None)
                            } else {
                                match self.parse_uint() {
                                    Some(k) if self.eat('}') => Some(Some(k)),
                                    _ => {
                                        self.pos = save;
                                        return Ok(atom);
                                    }
                                }
                            }
                        } else {
                            self.pos = save;
                            return Ok(atom);
                        };
                        match m {
                            Some(mm) => (n, mm),
                            None => unreachable!(),
                        }
                    }
                }
            }
            _ => return Ok(atom),
        };
        if min > MAX_REPEAT || max.map(|m| m > MAX_REPEAT).unwrap_or(false) {
            return self.err("repetition count too large");
        }
        if let Some(m) = max {
            if m < min {
                return self.err("repetition max is smaller than min");
            }
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        // '[' already consumed
        let neg = self.eat('^');
        let mut items: Vec<ClassItem> = Vec::new();
        let mut first = true;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.err("unterminated character class"),
            };
            if c == ']' && !first {
                self.pos += 1;
                break;
            }
            first = false;
            self.pos += 1;
            let item: ClassItem = if c == '\\' {
                let e = match self.peek() {
                    Some(e) => e,
                    None => return self.err("trailing backslash"),
                };
                self.pos += 1;
                match e {
                    'd' => ClassItem::Digit,
                    'w' => ClassItem::Word,
                    's' => ClassItem::Space,
                    'D' => ClassItem::NotDigit,
                    'W' => ClassItem::NotWord,
                    'S' => ClassItem::NotSpace,
                    'n' => ClassItem::Ch('\n'),
                    't' => ClassItem::Ch('\t'),
                    'r' => ClassItem::Ch('\r'),
                    other => ClassItem::Ch(other),
                }
            } else {
                ClassItem::Ch(c)
            };
            // range a-z (only for plain chars)
            if let ClassItem::Ch(lo) = item {
                if self.peek() == Some('-')
                    && self.chars.get(self.pos + 1).copied().map(|c| c != ']').unwrap_or(false)
                {
                    self.pos += 1; // '-'
                    let hi = self.chars[self.pos];
                    self.pos += 1;
                    if hi < lo {
                        return self.err("invalid character range");
                    }
                    items.push(ClassItem::Range(lo, hi));
                    continue;
                }
                items.push(ClassItem::Ch(lo));
            } else {
                items.push(item);
            }
        }
        Ok(Node::Class { neg, items })
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let c = match self.peek() {
            Some(c) => c,
            None => return Ok(Node::Concat(Vec::new())), // end of concat marker
        };
        self.pos += 1;
        match c {
            '(' => {
                let capturing = if self.peek() == Some('?') {
                    if self.chars.get(self.pos + 1) == Some(&':') {
                        self.pos += 2;
                        false
                    } else {
                        return self.err("unsupported group syntax (only (..) and (?:..))");
                    }
                } else {
                    true
                };
                let inner = self.parse_alt()?;
                if !self.eat(')') {
                    return self.err("missing ')'");
                }
                if capturing {
                    self.groups += 1;
                    Ok(Node::Group(Box::new(inner), self.groups))
                } else {
                    Ok(Node::NonCap(Box::new(inner)))
                }
            }
            '[' => self.parse_class(),
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '\\' => {
                let e = match self.peek() {
                    Some(e) => e,
                    None => return self.err("trailing backslash"),
                };
                self.pos += 1;
                Ok(match e {
                    'd' | 'w' | 's' | 'D' | 'W' | 'S' => {
                        let item = match e {
                            'd' => ClassItem::Digit,
                            'w' => ClassItem::Word,
                            's' => ClassItem::Space,
                            'D' => ClassItem::NotDigit,
                            'W' => ClassItem::NotWord,
                            _ => ClassItem::NotSpace,
                        };
                        Node::Class { neg: false, items: vec![item] }
                    }
                    'n' => Node::Char('\n'),
                    't' => Node::Char('\t'),
                    'r' => Node::Char('\r'),
                    other => Node::Char(other),
                })
            }
            '*' | '+' | '?' => self.err("nothing to repeat"),
            ')' => self.err("unmatched ')'"),
            c => Ok(Node::Char(c)),
        }
    }
}

struct Emitter {
    insts: Vec<Inst>,
}

impl Emitter {
    fn emit(&mut self, i: Inst) -> usize {
        let at = self.insts.len();
        self.insts.push(i);
        at
    }

    fn compile(&mut self, node: &Node) {
        match node {
            Node::Char(c) => {
                self.emit(Inst::Char(*c));
            }
            Node::Any => {
                self.emit(Inst::Any);
            }
            Node::Class { neg, items } => {
                self.emit(Inst::Class { neg: *neg, items: items.clone() });
            }
            Node::Start => {
                self.emit(Inst::Start);
            }
            Node::End => {
                self.emit(Inst::End);
            }
            Node::Concat(items) => {
                for it in items {
                    self.compile(it);
                }
            }
            Node::Alt(branches) => {
                // split … jmp end for each branch
                let mut jump_ends: Vec<usize> = Vec::new();
                for (i, br) in branches.iter().enumerate() {
                    if i + 1 < branches.len() {
                        let split = self.emit(Inst::Split(0, 0));
                        let body = self.insts.len();
                        self.compile(br);
                        let jmp = self.emit(Inst::Jmp(0));
                        jump_ends.push(jmp);
                        let next = self.insts.len();
                        self.insts[split] = Inst::Split(body, next);
                    } else {
                        self.compile(br);
                    }
                }
                let end = self.insts.len();
                for j in jump_ends {
                    self.insts[j] = Inst::Jmp(end);
                }
            }
            Node::Group(inner, idx) => {
                self.emit(Inst::Save(2 * idx));
                self.compile(inner);
                self.emit(Inst::Save(2 * idx + 1));
            }
            Node::NonCap(inner) => self.compile(inner),
            Node::Repeat { node, min, max, greedy } => self.compile_repeat(node, *min, *max, *greedy),
        }
    }

    fn compile_repeat(&mut self, node: &Node, min: u32, max: Option<u32>, greedy: bool) {
        for _ in 0..min {
            self.compile(node);
        }
        match max {
            None => {
                // L1: split(body, end) / body / jmp L1 / end:
                let l1 = self.emit(Inst::Split(0, 0));
                let body = self.insts.len();
                self.compile(node);
                self.emit(Inst::Jmp(l1));
                let end = self.insts.len();
                self.insts[l1] = if greedy {
                    Inst::Split(body, end)
                } else {
                    Inst::Split(end, body)
                };
            }
            Some(m) => {
                let extra = m - min;
                let mut splits: Vec<usize> = Vec::new();
                for _ in 0..extra {
                    splits.push(self.emit(Inst::Split(0, 0)));
                    self.compile(node);
                }
                let end = self.insts.len();
                for s in splits {
                    self.insts[s] = if greedy {
                        Inst::Split(s + 1, end)
                    } else {
                        Inst::Split(end, s + 1)
                    };
                }
            }
        }
    }
}

fn compile_pattern(pattern: &str) -> Result<Prog, String> {
    let p = Parser::new(pattern);
    let (node, ngroups) = p.parse()?;
    let mut em = Emitter { insts: Vec::new() };
    let start = em.emit(Inst::Save(0));
    em.compile(&node);
    em.emit(Inst::Save(1));
    em.emit(Inst::Match);
    let _ = start;
    Ok(Prog { insts: em.insts, ngroups })
}

struct ReScratch {
    slots: Vec<Option<usize>>,
    undo: Vec<(usize, Option<usize>)>,
    stack: Vec<(usize, usize, usize)>,
}

impl ReScratch {
    fn new() -> Self {
        Self {
            slots: Vec::with_capacity(20),
            undo: Vec::with_capacity(64),
            stack: Vec::with_capacity(64),
        }
    }
}

const MAX_RE_CACHE: usize = 64;

thread_local! {
    static RE_CACHE: RefCell<std::collections::HashMap<String, Rc<Prog>>> =
        RefCell::new(std::collections::HashMap::new());
    static RE_SCRATCH: RefCell<ReScratch> = RefCell::new(ReScratch::new());
}

fn compile_cached(pattern: &str) -> Result<Rc<Prog>, String> {
    if let Some(p) = RE_CACHE.with(|c| c.borrow().get(pattern).cloned()) {
        return Ok(p);
    }
    let compiled = Rc::new(compile_pattern(pattern)?);
    RE_CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if m.len() >= MAX_RE_CACHE {
            m.clear();
        }
        m.insert(pattern.to_string(), compiled.clone());
    });
    Ok(compiled)
}

// ---------------------------------------------------------------------------
// Backtracking matcher
// ---------------------------------------------------------------------------

fn class_matches(items: &[ClassItem], c: char) -> bool {
    items.iter().any(|it| match it {
        ClassItem::Ch(x) => *x == c,
        ClassItem::Range(lo, hi) => *lo <= c && c <= *hi,
        ClassItem::Digit => c.is_ascii_digit(),
        ClassItem::Word => c.is_ascii_alphanumeric() || c == '_',
        ClassItem::Space => c.is_whitespace(),
        ClassItem::NotDigit => !c.is_ascii_digit(),
        ClassItem::NotWord => !(c.is_ascii_alphanumeric() || c == '_'),
        ClassItem::NotSpace => !c.is_whitespace(),
    })
}

/// Execute the program anchored at `start`, reusing `sc` buffers (zero heap
/// allocations on repeated calls). On match returns `Ok(Some(end))` with
/// capture groups populated in `sc.slots`.
fn exec_into(prog: &Prog, text: &[char], start: usize, sc: &mut ReScratch) -> Result<Option<usize>, String> {
    let need = 2 * (prog.ngroups + 1);
    if sc.slots.len() < need {
        sc.slots.resize(need, None);
    } else {
        for s in &mut sc.slots[..need] {
            *s = None;
        }
    }
    sc.undo.clear();
    sc.stack.clear();
    let slots = &mut sc.slots;
    let undo = &mut sc.undo;
    let stack = &mut sc.stack;
    let insts = &prog.insts;
    let mut pc = 0usize;
    let mut pos = start;
    let mut steps: u64 = 0;
    loop {
        steps += 1;
        if steps > STEP_LIMIT {
            return Err("re: pattern step limit exceeded".to_string());
        }
        match &insts[pc] {
            Inst::Char(c) => {
                if pos < text.len() && text[pos] == *c {
                    pos += 1;
                    pc += 1;
                    continue;
                }
            }
            Inst::Any => {
                if pos < text.len() && text[pos] != '\n' {
                    pos += 1;
                    pc += 1;
                    continue;
                }
            }
            Inst::Class { neg, items } => {
                let ok = pos < text.len() && {
                    let m = class_matches(items, text[pos]);
                    if *neg { !m } else { m }
                };
                if ok {
                    pos += 1;
                    pc += 1;
                    continue;
                }
            }
            Inst::Start => {
                if pos == 0 {
                    pc += 1;
                    continue;
                }
            }
            Inst::End => {
                if pos == text.len() {
                    pc += 1;
                    continue;
                }
            }
            Inst::Save(i) => {
                undo.push((*i, slots[*i]));
                slots[*i] = Some(pos);
                pc += 1;
                continue;
            }
            Inst::Split(a, b) => {
                stack.push((*b, pos, undo.len()));
                pc = *a;
                continue;
            }
            Inst::Jmp(a) => {
                pc = *a;
                continue;
            }
            Inst::Match => return Ok(Some(pos)),
        }
        match stack.pop() {
            Some((p, q, u)) => {
                while undo.len() > u {
                    let (i, old) = undo.pop().unwrap();
                    slots[i] = old;
                }
                pc = p;
                pos = q;
            }
            None => return Ok(None),
        }
    }
}

/// Fast first-token prefilter for unanchored `search()`.
#[inline]
fn may_start_at(prog: &Prog, text: &[char], start: usize) -> bool {
    match prog.insts.get(1) {
        Some(Inst::Char(c)) => start < text.len() && text[start] == *c,
        Some(Inst::Class { neg, items }) => {
            if start >= text.len() {
                return false;
            }
            let m = class_matches(items, text[start]);
            if *neg { !m } else { m }
        }
        Some(Inst::Start) => start == 0,
        _ => true,
    }
}

/// Search for the first match at or after `from`, reusing `sc`.
fn search_into(prog: &Prog, text: &[char], from: usize, sc: &mut ReScratch) -> Result<Option<(usize, usize)>, String> {
    let mut start = from;
    while start <= text.len() {
        if may_start_at(prog, text, start) {
            if let Some(end) = exec_into(prog, text, start, sc)? {
                return Ok(Some((start, end)));
            }
        }
        start += 1;
    }
    Ok(None)
}

/// Search for the first match at or after `from` (returns owned slots for callers needing groups).
fn search(prog: &Prog, text: &[char], from: usize) -> Result<Option<(usize, usize, Vec<Option<usize>>)>, String> {
    RE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        match search_into(prog, text, from, &mut sc)? {
            Some((s, e)) => {
                let need = 2 * (prog.ngroups + 1);
                Ok(Some((s, e, sc.slots[..need].to_vec())))
            }
            None => Ok(None),
        }
    })
}

fn slice(text: &[char], a: usize, b: usize) -> String {
    text[a..b].iter().collect()
}

// ---------------------------------------------------------------------------
// Builtin wrappers
// ---------------------------------------------------------------------------

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn str_arg(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arr_val(items: Vec<Value>) -> Value {
    Value::Array(Rc::new(RefCell::new(items)))
}

fn pat_text(name: &str, args: &[Value]) -> Result<(Rc<Prog>, Vec<char>), String> {
    let pat = str_arg(name, &args[0])?;
    let text = str_arg(name, &args[1])?;
    let prog = compile_cached(&pat)?;
    Ok((prog, text.chars().collect()))
}

fn b_re_match(args: &[Value]) -> Result<Value, String> {
    arity("re_match", args, 2)?;
    let (prog, text) = pat_text("re_match", args)?;
    let matched = RE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        Ok::<bool, String>(search_into(&prog, &text, 0, &mut sc)?.is_some())
    })?;
    Ok(Value::Bool(matched))
}

fn b_re_find(args: &[Value]) -> Result<Value, String> {
    arity("re_find", args, 2)?;
    let (prog, text) = pat_text("re_find", args)?;
    RE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        match search_into(&prog, &text, 0, &mut sc)? {
            Some((s, e)) => Ok(str_val(slice(&text, s, e))),
            None => Ok(Value::Nil),
        }
    })
}

fn b_re_find_all(args: &[Value]) -> Result<Value, String> {
    arity("re_find_all", args, 2)?;
    let (prog, text) = pat_text("re_find_all", args)?;
    let mut out: Vec<Value> = Vec::new();
    let mut from = 0usize;
    RE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        while from <= text.len() {
            match search_into(&prog, &text, from, &mut sc)? {
                Some((s, e)) => {
                    out.push(str_val(slice(&text, s, e)));
                    from = if e > s { e } else { s + 1 };
                }
                None => break,
            }
        }
        Ok::<(), String>(())
    })?;
    Ok(arr_val(out))
}

fn expand_replacement(rep: &str, text: &[char], slots: &[Option<usize>]) -> String {
    let mut out = String::new();
    let mut it = rep.chars().peekable();
    while let Some(c) = it.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some('$') => {
                it.next();
                out.push('$');
            }
            Some(d) if d.is_ascii_digit() => {
                it.next();
                let g = d.to_digit(10).unwrap() as usize;
                if let (Some(a), Some(b)) = (
                    slots.get(2 * g).copied().flatten(),
                    slots.get(2 * g + 1).copied().flatten(),
                ) {
                    out.push_str(&slice(text, a, b));
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

fn b_re_replace(args: &[Value]) -> Result<Value, String> {
    arity("re_replace", args, 3)?;
    let (prog, text) = pat_text("re_replace", args)?;
    let rep = str_arg("re_replace", &args[2])?;
    let mut out = String::with_capacity(text.len());
    let mut from = 0usize;
    let has_dollar = rep.contains('$');
    RE_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        while from <= text.len() {
            match search_into(&prog, &text, from, &mut sc)? {
                Some((s, e)) => {
                    for &ch in &text[from..s] {
                        out.push(ch);
                    }
                    if has_dollar {
                        let need = 2 * (prog.ngroups + 1);
                        out.push_str(&expand_replacement(&rep, &text, &sc.slots[..need]));
                    } else {
                        out.push_str(&rep);
                    }
                    from = if e > s {
                        e
                    } else {
                        if s < text.len() {
                            out.push(text[s]);
                        }
                        s + 1
                    };
                }
                None => break,
            }
        }
        Ok::<(), String>(())
    })?;
    if from <= text.len() {
        for &ch in &text[from..] {
            out.push(ch);
        }
    }
    Ok(str_val(out))
}

fn b_re_split(args: &[Value]) -> Result<Value, String> {
    arity("re_split", args, 2)?;
    let (prog, text) = pat_text("re_split", args)?;
    let mut out: Vec<Value> = Vec::new();
    let mut from = 0usize;
    while from <= text.len() {
        match search(&prog, &text, from)? {
            Some((s, e, _)) => {
                out.push(str_val(slice(&text, from, s)));
                from = if e > s { e } else { s + 1 };
            }
            None => break,
        }
    }
    if from <= text.len() {
        out.push(str_val(slice(&text, from, text.len())));
    }
    Ok(arr_val(out))
}

fn b_re_groups(args: &[Value]) -> Result<Value, String> {
    arity("re_groups", args, 2)?;
    let (prog, text) = pat_text("re_groups", args)?;
    match search(&prog, &text, 0)? {
        Some((_, _, slots)) => {
            let mut out: Vec<Value> = Vec::new();
            let mut g = 0usize;
            while 2 * g + 1 < slots.len() {
                out.push(
                    match (slots[2 * g], slots[2 * g + 1]) {
                        (Some(a), Some(b)) => str_val(slice(&text, a, b)),
                        _ => Value::Nil,
                    },
                );
                g += 1;
            }
            Ok(arr_val(out))
        }
        None => Ok(Value::Nil),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    fn find(pat: &str, text: &str) -> Option<String> {
        let prog = compile_pattern(pat).unwrap();
        let t: Vec<char> = text.chars().collect();
        search(&prog, &t, 0).unwrap().map(|(a, b, _)| slice(&t, a, b))
    }

    #[test]
    fn names_and_docs_are_aligned() {
        assert_eq!(names().len(), docs().len());
        assert_eq!(names().len(), 6);
        for (i, n) in names().iter().enumerate() {
            assert_eq!(docs()[i].name, *n);
            assert_eq!(docs()[i].category, "regex");
        }
    }

    #[test]
    fn literals_dot_anchors() {
        assert_eq!(find("abc", "xxabcxx"), Some("abc".to_string()));
        assert_eq!(find("^abc", "xxabc"), None);
        assert_eq!(find("^abc", "abcxx"), Some("abc".to_string()));
        assert_eq!(find("abc$", "xxabc"), Some("abc".to_string()));
        assert_eq!(find("a.c", "zzabc"), Some("abc".to_string()));
        assert_eq!(find("a.c", "a\nc"), None);
        assert_eq!(find("a\\.c", "a.c"), Some("a.c".to_string()));
    }

    #[test]
    fn classes_and_escapes() {
        assert_eq!(find(r"\d+", "abc123def"), Some("123".to_string()));
        assert_eq!(find(r"\w+", " hello_1 "), Some("hello_1".to_string()));
        assert_eq!(find(r"[a-f]+", "zzcafe"), Some("cafe".to_string()));
        assert_eq!(find(r"[^0-9]+", "123abc456"), Some("abc".to_string()));
        assert_eq!(find(r"\s+", "a \t b"), Some(" \t ".to_string()));
        assert_eq!(find(r"[\d_-]+", "x1-2_3y"), Some("1-2_3".to_string()));
        // ']' as first class member is a literal
        assert_eq!(find(r"[]x]+", "a]x]b"), Some("]x]".to_string()));
    }

    #[test]
    fn quantifiers_greedy_and_lazy() {
        assert_eq!(find("a*", "aaab"), Some("aaa".to_string()));
        assert_eq!(find("<.+>", "<a><b>"), Some("<a><b>".to_string()));
        assert_eq!(find("<.+?>", "<a><b>"), Some("<a>".to_string()));
        assert_eq!(find("ab?c", "ac"), Some("ac".to_string()));
        assert_eq!(find("a{2,3}", "aaaa"), Some("aaa".to_string()));
        assert_eq!(find("a{2,3}?", "aaaa"), Some("aa".to_string()));
        assert_eq!(find("a{2}", "baab"), Some("aa".to_string()));
        assert_eq!(find("a{2,}", "baaab"), Some("aaa".to_string()));
        // '{' that is not a repetition is a literal
        assert_eq!(find("a{b", "xa{by"), Some("a{b".to_string()));
    }

    #[test]
    fn alternation_and_groups() {
        assert_eq!(find("cat|dog", "a dog here"), Some("dog".to_string()));
        assert_eq!(find("(ab)+", "xababy"), Some("abab".to_string()));
        assert_eq!(find("(?:ab)+", "xababy"), Some("abab".to_string()));
        assert_eq!(find("a(b|c)d", "zzacd"), Some("acd".to_string()));
        assert_eq!(find("a(b|c)d", "zzad"), None);
        assert_eq!(find("(a|b)*c", "abac"), Some("abac".to_string()));
    }

    #[test]
    fn groups_are_captured() {
        let m = call(5, vec![s(r"(\d+)-(\w+)"), s("id 42-abc ok")]).unwrap();
        let arr = m.as_array().unwrap();
        let items: Vec<String> = arr.borrow().iter().map(|v| v.display()).collect();
        assert_eq!(items, vec!["42-abc", "42", "abc"]);
        // unmatched group -> nil
        let m2 = call(5, vec![s("(a)(b)?"), s("a")]).unwrap();
        let arr2 = m2.as_array().unwrap();
        assert_eq!(arr2.borrow()[2].is_nil(), true);
        assert!(call(5, vec![s("zzz"), s("abc")]).unwrap().is_nil());
    }

    #[test]
    fn replace_with_group_refs() {
        assert_eq!(
            call(3, vec![s(r"(\w+)\s+(\w+)"), s("hello world"), s("$2 $1")])
                .unwrap()
                .display(),
            "world hello"
        );
        assert_eq!(
            call(3, vec![s(r"\d+"), s("a1b22c333d"), s("#")]).unwrap().display(),
            "a#b#c#d"
        );
        assert_eq!(
            call(3, vec![s("x"), s("x"), s("$$")]).unwrap().display(),
            "$"
        );
    }

    #[test]
    fn split_and_find_all() {
        let r = call(4, vec![s(r"[,;\s]+"), s("a, b;c  d")]).unwrap();
        assert_eq!(r.display(), "[a, b, c, d]");
        let r2 = call(2, vec![s(r"\d+"), s("a1b22c333")]).unwrap();
        assert_eq!(r2.display(), "[1, 22, 333]");
        // empty matches advance safely
        let r3 = call(2, vec![s("x*"), s("axb")]).unwrap();
        assert_eq!(r3.as_array().unwrap().borrow().len(), 4);
    }

    #[test]
    fn match_bool() {
        assert_eq!(call(0, vec![s(r"^\d{3}-\d{4}$"), s("555-1234")]).unwrap().as_bool(), Some(true));
        assert_eq!(call(0, vec![s(r"^\d{3}-\d{4}$"), s("55-1234")]).unwrap().as_bool(), Some(false));
    }

    #[test]
    fn errors() {
        assert!(call(0, vec![s("("), s("x")]).unwrap_err().contains("missing ')'"));
        assert!(call(0, vec![s("[a"), s("x")]).unwrap_err().contains("unterminated"));
        assert!(call(0, vec![s("*a"), s("x")]).unwrap_err().contains("nothing to repeat"));
        assert!(call(0, vec![s("a{2000}"), s("x")]).unwrap_err().contains("too large"));
        assert!(call(0, vec![s("a"), Value::Int(1)]).unwrap_err().contains("expects a string"));
        assert!(call(0, vec![s("a")]).unwrap_err().contains("expects 2 argument"));
        assert!(call(6, vec![]).is_err());
        assert!(call(255, vec![]).is_err());
    }

    #[test]
    fn step_limit_stops_catastrophic_backtracking() {
        // classic exponential backtracking shape on a long non-matching input
        let pat = compile_pattern("(a+)+$").unwrap();
        let text: Vec<char> = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab".chars().collect();
        let err = search(&pat, &text, 0).unwrap_err();
        assert!(err.contains("step limit"));
    }
}
