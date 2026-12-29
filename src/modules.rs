//! `import` expansion: runs before compilation.
//!
//! # Plain imports
//!
//! `import "file.nova";` inlines the imported module exactly as it always
//! did: paths resolve relative to the importing file's directory and each
//! file is inlined at most once per expansion (cycles are harmless because of
//! that dedupe).
//!
//! # Namespaced imports
//!
//! ```text
//! import "lib.nova" as ns;                    // namespace
//! import { greet, add as plus } from "lib.nova"; // selected names
//! ```
//!
//! Both forms are expanded as an AST rewrite of the imported module:
//!
//! 1. The module is parsed and its imports are expanded first (so nested
//!    namespaced imports are namespaced recursively).
//! 2. Every *top-level declaration* of the module (`fn`, `let`/`const`,
//!    destructured bindings, and the aliases selected by nested imports) is
//!    renamed to `__ns<N>_<name>` with a fresh private prefix.
//! 3. Every reference to those names inside the module is rewritten too,
//!    honoring local shadowing (parameters, loop variables, catch binders and
//!    `let`s declared inside function/lambda bodies).
//! 4. After the module body, `import "lib.nova" as ns;` appends
//!    `let ns = map(["greet", __ns0_greet, ...]);` and
//!    `import { greet, add as plus } from "lib.nova";` appends
//!    `let greet = __ns1_greet; let plus = __ns1_add;`.
//!
//! `ns.greet(1)` works because `expr.field` is parser sugar for
//! `expr["field"]` and the namespace is an ordinary map.
//!
//! # Semantics and limits
//!
//! - The namespace map / selected aliases are a **snapshot** taken when the
//!   import statement runs. Reassigning a module global later is not visible
//!   through the map, but functions reached through it still mutate the
//!   underlying module globals when called.
//! - Namespaced imports expand once **per import statement** and do not share
//!   the plain-import dedupe set. Importing the same file both plainly and as
//!   a namespace inlines it twice, so top-level side effects run twice.
//! - A plain import *inside* a namespaced module keeps its normal global
//!   (unprefixed) behavior; only nested namespaced imports are encapsulated.
//! - Only top-level declarations are renamed. Declarations inside top-level
//!   `if`/loop/try blocks and bare top-level assignments still write globals
//!   under their own names.
//! - Cycles: plain imports stay cycle-safe. A cycle made only of namespaced
//!   imports is an error (`cyclic namespaced import`) - each level would
//!   otherwise rewrite the previous one forever.
//! - Selecting a name the module does not declare at top level is an error.

use crate::ast::{
    AssignTarget, Expr, LetKind, MatchArm, Pattern, PatternList, RangeEnd, Stmt,
};
use crate::lexer::lex;
use crate::parser::parse_program;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Recursively expand `import` statements in `stmts`.
///
/// Paths are resolved relative to `base` (the importing file's directory).
/// Plain imports are inlined at most once per expansion; see the module docs
/// for the namespaced forms.
pub fn expand(stmts: Vec<Stmt>, base: &Path) -> Result<Vec<Stmt>, String> {
    let mut ctx = Ctx {
        visited: HashSet::new(),
        ns_stack: Vec::new(),
        next_ns: 0,
        used: collect_names(&stmts),
    };
    expand_inner(stmts, base, &mut ctx)
}

/// [`expand`] with an explicit capability context for `import` file-read checks.
pub fn expand_with_caps(
    stmts: Vec<Stmt>,
    base: &Path,
    cap_ctx: &std::sync::Arc<crate::capabilities::CapContext>,
) -> Result<Vec<Stmt>, String> {
    crate::capabilities::with_context(cap_ctx, || expand(stmts, base))
}

/// Expansion state shared by the whole program.
struct Ctx {
    /// Plain imports already inlined (unchanged legacy dedupe).
    visited: HashSet<PathBuf>,
    /// Namespaced imports currently being expanded, for cycle detection.
    ns_stack: Vec<PathBuf>,
    /// Counter feeding the private `__ns<N>_` prefixes.
    next_ns: usize,
    /// Every identifier seen so far, so a generated prefix never captures a
    /// user name that is already known.
    used: HashSet<String>,
}

fn expand_inner(stmts: Vec<Stmt>, base: &Path, ctx: &mut Ctx) -> Result<Vec<Stmt>, String> {
    let mut out: Vec<Stmt> = Vec::new();
    for stmt in stmts {
        match stmt {
            Stmt::Import {
                path,
                line,
                alias: None,
                names: None,
            } => {
                let p = resolve_import_path(base, &path);
                let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if !ctx.visited.insert(canon) {
                    continue; // already inlined
                }
                let src = read_import(&p, line, &path)?;
                let toks = lex(&src)
                    .map_err(|e| format!("line {}: in import '{}': {}", line, path, e))?;
                let parsed = parse_program(toks)
                    .map_err(|e| format!("line {}: in import '{}': {}", line, path, e))?;
                ctx.used.extend(collect_names(&parsed));
                let sub_base = p
                    .parent()
                    .map(|d| d.to_path_buf())
                    .unwrap_or_else(|| base.to_path_buf());
                out.extend(expand_inner(parsed, &sub_base, ctx)?);
            }
            Stmt::Import {
                path,
                line,
                alias,
                names,
            } => {
                let (own, renames, body) = expand_namespaced(&path, line, base, ctx)?;
                out.extend(body);
                match (alias, names) {
                    (Some(ns), _) => out.push(namespace_binding(&ns, &own, &renames, line)),
                    (None, Some(sel)) => {
                        for (orig, alias) in sel {
                            let target = renames.get(&orig).ok_or_else(|| {
                                format!(
                                    "line {}: '{}' has no top-level definition '{}'",
                                    line, path, orig
                                )
                            })?;
                            out.push(Stmt::Let {
                                name: alias.unwrap_or(orig),
                                init: Expr::Var(target.clone()),
                                line,
                                kind: LetKind::Plain,
                                hint: None,
                            });
                        }
                    }
                    // The parser only produces the two sugar forms with an
                    // alias or a selection.
                    (None, None) => {}
                }
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

/// Expand one namespaced import: returns the module's top-level names, the
/// name renames and the rewritten body (without the namespace binding).
fn expand_namespaced(
    path: &str,
    line: usize,
    base: &Path,
    ctx: &mut Ctx,
) -> Result<(Vec<String>, HashMap<String, String>, Vec<Stmt>), String> {
    let p = resolve_import_path(base, path);
    let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
    if ctx.ns_stack.iter().any(|c| *c == canon) {
        return Err(format!(
            "line {}: cyclic namespaced import '{}'",
            line, path
        ));
    }
    let src = read_import(&p, line, path)?;
    let toks = lex(&src).map_err(|e| format!("line {}: in import '{}': {}", line, path, e))?;
    let parsed = parse_program(toks)
        .map_err(|e| format!("line {}: in import '{}': {}", line, path, e))?;
    ctx.used.extend(collect_names(&parsed));
    let own = top_level_names(&parsed);

    let sub_base = p
        .parent()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| base.to_path_buf());
    ctx.ns_stack.push(canon);
    let expanded = expand_inner(parsed, &sub_base, ctx);
    ctx.ns_stack.pop();
    let expanded = expanded?;

    // Fresh prefix; bump past any identifier seen so far that would collide.
    let prefix = loop {
        let cand = format!("__ns{}_", ctx.next_ns);
        ctx.next_ns += 1;
        if !ctx.used.iter().any(|n| n.starts_with(&cand)) {
            break cand;
        }
    };
    let renames: HashMap<String, String> = own
        .iter()
        .map(|n| (n.clone(), format!("{}{}", prefix, n)))
        .collect();
    ctx.used.extend(renames.values().cloned());

    let body = rename_stmts(expanded, &renames);
    Ok((own, renames, body))
}

/// Read an imported file. Under the sandbox (`--sandbox` / `NOVA_SANDBOX=1`)
/// imports are compile-time file reads, so they are refused: otherwise a
/// sandboxed script could use `import` as a file-existence or content oracle.
fn read_import(p: &Path, line: usize, path: &str) -> Result<String, String> {
    let p_str = p.to_string_lossy();
    if let Err(err) =
        crate::capabilities::check_fs_path(crate::capabilities::Perm::FsRead, "import", &p_str)
    {
        return Err(format!(
            "line {}: cannot import '{}': {}",
            line,
            path,
            err.strip_prefix("import: ").unwrap_or(&err)
        ));
    }
    std::fs::read_to_string(p)
        .map_err(|e| format!("line {}: cannot import '{}': {}", line, path, e))
}

/// `let ns = map(["name", __ns0_name, ...]);` - the namespace map.
/// Resolve an import string to a file path.
///
/// A path that exists relative to the importing file always wins. Otherwise a
/// bare package name (`greet`, no separators or extension) is looked up in the
/// nearest `nova_modules/greet/` walking up from `base`, preferring
/// `src/greet.nova`, `src/lib.nova`, `src/main.nova`, then a single top-level
/// `*.nova` file.
fn resolve_import_path(base: &Path, path: &str) -> PathBuf {
    let direct = base.join(path);
    if direct.exists() {
        return direct;
    }
    let bare = !path.is_empty()
        && !path.contains('/')
        && !path.contains('\\')
        && !path.contains('.');
    if !bare {
        return direct;
    }
    let mut dir: Option<&Path> = Some(base);
    while let Some(d) = dir {
        let pkg = d.join("nova_modules").join(path);
        if pkg.is_dir() {
            for cand in [
                format!("src/{}.nova", path),
                "src/lib.nova".to_string(),
                "src/main.nova".to_string(),
            ] {
                let c = pkg.join(cand);
                if c.is_file() {
                    return c;
                }
            }
            let mut top: Vec<PathBuf> = std::fs::read_dir(&pkg)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.extension().map(|x| x == "nova").unwrap_or(false)
                        })
                        .collect()
                })
                .unwrap_or_default();
            top.sort();
            if top.len() == 1 {
                return top.remove(0);
            }
            return pkg;
        }
        dir = d.parent();
    }
    direct
}

fn namespace_binding(
    alias: &str,
    own: &[String],
    renames: &HashMap<String, String>,
    line: usize,
) -> Stmt {
    let mut items: Vec<Expr> = Vec::new();
    for n in own {
        if let Some(private) = renames.get(n) {
            items.push(Expr::Str(n.clone()));
            items.push(Expr::Var(private.clone()));
        }
    }
    let init = Expr::Call {
        callee: Box::new(Expr::Var("map".to_string())),
        args: vec![Expr::Array(items)],
        line,
    };
    Stmt::Let {
        name: alias.to_string(),
        init,
        line,
        kind: LetKind::Plain,
        hint: None,
    }
}

/// Names declared at the top level of a module, in source order (deduped):
/// `fn` names, `let`/`const`/destructured bindings and nested import aliases.
fn top_level_names(stmts: &[Stmt]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |n: &str, out: &mut Vec<String>| {
        if !out.iter().any(|x| x == n) {
            out.push(n.to_string());
        }
    };
    for s in stmts {
        match s {
            Stmt::Fn { name, .. } => push(name, &mut out),
            Stmt::Let { name, kind, .. } => match kind {
                LetKind::Plain | LetKind::Const => push(name, &mut out),
                LetKind::Array(p) | LetKind::Map(p) => {
                    for n in p.iter() {
                        push(n, &mut out);
                    }
                }
            },
            Stmt::Import { alias, names, .. } => {
                if let Some(a) = alias {
                    push(a, &mut out);
                }
                if let Some(sel) = names {
                    for (orig, al) in sel {
                        push(al.as_ref().unwrap_or(orig), &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// AST renaming
// ---------------------------------------------------------------------------

fn rename_stmts(mut stmts: Vec<Stmt>, renames: &HashMap<String, String>) -> Vec<Stmt> {
    let mut r = Renamer::new(renames);
    r.stmts(&mut stmts);
    stmts
}

/// Rewrites references to the renamed module-level names while keeping local
/// bindings intact.
struct Renamer<'a> {
    renames: &'a HashMap<String, String>,
    /// Local bindings that shadow module-level names, innermost last.
    shadows: Vec<HashSet<String>>,
    /// True inside a function/lambda body, where `let` binds a local.
    in_fn: bool,
}

impl<'a> Renamer<'a> {
    fn new(renames: &'a HashMap<String, String>) -> Renamer<'a> {
        Renamer {
            renames,
            shadows: vec![HashSet::new()],
            in_fn: false,
        }
    }

    /// Module name for a reference: unchanged when locally shadowed.
    fn map(&self, name: &str) -> String {
        if self.shadows.iter().any(|s| s.contains(name)) {
            name.to_string()
        } else {
            self.renames
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_string())
        }
    }

    fn push_scope(&mut self, names: impl IntoIterator<Item = String>) {
        self.shadows.push(names.into_iter().collect());
    }

    fn pop_scope(&mut self) {
        self.shadows.pop();
    }

    fn stmts(&mut self, stmts: &mut [Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let {
                name, init, kind, ..
            } => {
                self.expr(init);
                match kind {
                    LetKind::Plain | LetKind::Const => {
                        if self.in_fn {
                            self.shadows.last_mut().unwrap().insert(name.clone());
                        } else if let Some(p) = self.renames.get(name.as_str()) {
                            // Top-level lets always write globals, even in a block.
                            *name = p.clone();
                        }
                    }
                    LetKind::Array(p) | LetKind::Map(p) => self.pattern(p),
                }
            }
            Stmt::Fn {
                name, params, body, ..
            } => {
                // Named functions are program globals even when nested, so the
                // declaration is renamed regardless of shadowing.
                if let Some(p) = self.renames.get(name.as_str()) {
                    *name = p.clone();
                }
                self.push_scope(params.iter().cloned());
                let saved = self.in_fn;
                self.in_fn = true;
                self.stmts(body);
                self.in_fn = saved;
                self.pop_scope();
            }
            Stmt::If {
                cond, then, els, ..
            } => {
                self.expr(cond);
                self.block(then);
                if let Some(e) = els {
                    self.block(e);
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                ..
            } => {
                self.expr(iter);
                let mut names = Vec::new();
                if let Some(i) = index {
                    names.push(i.clone());
                }
                names.push(var.clone());
                self.push_scope(names);
                self.stmts(body);
                self.pop_scope();
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.expr(v);
                }
            }
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Assign { target, value, .. } => {
                self.target(target);
                self.expr(value);
            }
            Stmt::ExprStmt { expr, .. } => self.expr(expr),
            Stmt::Throw { value, .. } => self.expr(value),
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                ..
            } => {
                self.block(body);
                self.push_scope(std::iter::once(catch_name.clone()));
                self.stmts(catch_body);
                self.pop_scope();
                if let Some(f) = finally_body {
                    self.block(f);
                }
            }
            Stmt::Block(b) => self.block(b),
            // Nested imports are not expanded (same as before), and this pass
            // runs on already-expanded top-level statements only.
            Stmt::Import { .. } => {}
        }
    }

    fn block(&mut self, stmts: &mut [Stmt]) {
        self.shadows.push(HashSet::new());
        self.stmts(stmts);
        self.shadows.pop();
    }

    fn pattern(&mut self, p: &mut PatternList) {
        if self.in_fn {
            let mut locals: Vec<String> = Vec::new();
            p.rename(&mut |n| {
                locals.push(n.to_string());
                n.to_string()
            });
            self.shadows.last_mut().unwrap().extend(locals);
        } else {
            p.rename(&mut |n| self.map(n));
        }
    }

    fn target(&mut self, t: &mut AssignTarget) {
        match t {
            AssignTarget::Var(n) => *n = self.map(n),
            AssignTarget::Index { target, index } => {
                self.expr(target);
                self.expr(index);
            }
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
            Expr::Var(n) => *n = self.map(n),
            Expr::Unary { expr, .. } => self.expr(expr),
            Expr::Binary { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Call { callee, args, .. } => {
                self.expr(callee);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
                self.expr(target);
                self.expr(index);
            }
            Expr::MethodCall { target, args, .. } => {
                self.expr(target);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Array(items) => {
                for i in items {
                    self.expr(i);
                }
            }
            Expr::MapLit(pairs, _) => {
                for (k, v) in pairs {
                    self.expr(k);
                    self.expr(v);
                }
            }
            Expr::Range(l, r) => {
                self.expr(l);
                self.expr(&mut r.expr);
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.expr(cond);
                self.expr(then_expr);
                self.expr(else_expr);
            }
            Expr::FnLit { params, body, .. } => {
                self.push_scope(params.iter().cloned());
                let saved = self.in_fn;
                self.in_fn = true;
                self.stmts(body);
                self.in_fn = saved;
                self.pop_scope();
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.arm(arm);
                }
            }
        }
    }

    fn arm(&mut self, arm: &mut MatchArm) {
        for p in &mut arm.patterns {
            self.expr(p);
        }
        if let Some(g) = &mut arm.guard {
            self.expr(g);
        }
        self.expr(&mut arm.body);
        if let Some(b) = &mut arm.block {
            self.stmts(b);
        }
    }
}

// ---------------------------------------------------------------------------
// Identifier collection (prefix collision avoidance)
// ---------------------------------------------------------------------------

/// Every identifier mentioned by `stmts` (bindings and references).
fn collect_names(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in stmts {
        collect_stmt(s, &mut out);
    }
    out
}

fn collect_pattern(p: &Pattern, out: &mut HashSet<String>) {
    match p {
        Pattern::Name(n) => {
            out.insert(n.clone());
        }
        Pattern::Array(ps) => {
            for q in ps {
                collect_pattern(q, out);
            }
        }
        Pattern::Map(es) => {
            for (k, q) in es {
                out.insert(k.clone());
                collect_pattern(q, out);
            }
        }
    }
}

fn collect_stmt(s: &Stmt, out: &mut HashSet<String>) {
    match s {
        Stmt::Let {
            name, init, kind, ..
        } => {
            out.insert(name.clone());
            match kind {
                LetKind::Plain | LetKind::Const => {}
                LetKind::Array(p) | LetKind::Map(p) => {
                    for k in p.keys() {
                        out.insert(k.clone());
                    }
                    for n in p.iter() {
                        out.insert(n.clone());
                    }
                    for q in p.parts() {
                        collect_pattern(q, out);
                    }
                }
            }
            collect_expr(init, out);
        }
        Stmt::Fn {
            name, params, body, ..
        } => {
            out.insert(name.clone());
            for p in params {
                out.insert(p.clone());
            }
            for b in body {
                collect_stmt(b, out);
            }
        }
        Stmt::If {
            cond, then, els, ..
        } => {
            collect_expr(cond, out);
            for s in then {
                collect_stmt(s, out);
            }
            if let Some(e) = els {
                for s in e {
                    collect_stmt(s, out);
                }
            }
        }
        Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
            collect_expr(cond, out);
            for s in body {
                collect_stmt(s, out);
            }
        }
        Stmt::For {
            index,
            var,
            iter,
            body,
            ..
        } => {
            if let Some(i) = index {
                out.insert(i.clone());
            }
            out.insert(var.clone());
            collect_expr(iter, out);
            for s in body {
                collect_stmt(s, out);
            }
        }
        Stmt::Return { value, .. } => {
            if let Some(v) = value {
                collect_expr(v, out);
            }
        }
        Stmt::Break { .. } | Stmt::Continue { .. } => {}
        Stmt::Assign { target, value, .. } => {
            match target {
                AssignTarget::Var(n) => {
                    out.insert(n.clone());
                }
                AssignTarget::Index { target, index } => {
                    collect_expr(target, out);
                    collect_expr(index, out);
                }
            }
            collect_expr(value, out);
        }
        Stmt::ExprStmt { expr, .. } => collect_expr(expr, out),
        Stmt::Throw { value, .. } => collect_expr(value, out),
        Stmt::Try {
            body,
            catch_name,
            catch_body,
            finally_body,
            ..
        } => {
            out.insert(catch_name.clone());
            for s in body {
                collect_stmt(s, out);
            }
            for s in catch_body {
                collect_stmt(s, out);
            }
            if let Some(f) = finally_body {
                for s in f {
                    collect_stmt(s, out);
                }
            }
        }
        Stmt::Block(b) => {
            for s in b {
                collect_stmt(s, out);
            }
        }
        Stmt::Import {
            alias, names, ..
        } => {
            if let Some(a) = alias {
                out.insert(a.clone());
            }
            if let Some(sel) = names {
                for (orig, al) in sel {
                    out.insert(orig.clone());
                    if let Some(a) = al {
                        out.insert(a.clone());
                    }
                }
            }
        }
    }
}

fn collect_expr(e: &Expr, out: &mut HashSet<String>) {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil => {}
        Expr::Var(n) => {
            out.insert(n.clone());
        }
        Expr::Unary { expr, .. } => collect_expr(expr, out),
        Expr::Binary { left, right, .. } => {
            collect_expr(left, out);
            collect_expr(right, out);
        }
        Expr::Call { callee, args, .. } => {
            collect_expr(callee, out);
            for a in args {
                collect_expr(a, out);
            }
        }
        Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
            collect_expr(target, out);
            collect_expr(index, out);
        }
        Expr::MethodCall { target, args, .. } => {
            collect_expr(target, out);
            for a in args {
                collect_expr(a, out);
            }
        }
        Expr::Array(items) => {
            for i in items {
                collect_expr(i, out);
            }
        }
        Expr::MapLit(pairs, _) => {
            for (k, v) in pairs {
                collect_expr(k, out);
                collect_expr(v, out);
            }
        }
        Expr::Range(l, r) => {
            collect_expr(l, out);
            collect_expr(range_expr(r), out);
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            collect_expr(cond, out);
            collect_expr(then_expr, out);
            collect_expr(else_expr, out);
        }
        Expr::FnLit { params, body, .. } => {
            for p in params {
                out.insert(p.clone());
            }
            for s in body {
                collect_stmt(s, out);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_expr(scrutinee, out);
            for arm in arms {
                for p in &arm.patterns {
                    collect_expr(p, out);
                }
                if let Some(g) = &arm.guard {
                    collect_expr(g, out);
                }
                collect_expr(&arm.body, out);
            }
        }
    }
}

/// `RangeEnd` derefs to `Expr`; helper so call sites stay explicit.
fn range_expr(r: &RangeEnd) -> &Expr {
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler;
    use crate::vm::VM;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// Expand `main` plus `files` in a fresh temp dir, compile and run it.
    fn run_with_files(files: &[(&str, &str)], main: &str) -> Result<VM, String> {
        let dir = std::env::temp_dir().join(format!(
            "nova_modules_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create dir: {}", e))?;
        for (name, src) in files {
            let p = dir.join(name);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {}", e))?;
            }
            std::fs::write(&p, src).map_err(|e| format!("write {}: {}", name, e))?;
        }
        let result = (|| {
            let tokens = lex(main)?;
            let stmts = parse_program(tokens)?;
            let stmts = expand(stmts, &dir)?;
            let program = compiler::compile(&stmts)?;
            let mut vm = VM::new();
            vm.run_program(&program)?;
            Ok(vm)
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Display of a global after the run (`<missing name>` when absent).
    fn g(vm: &VM, name: &str) -> String {
        vm.globals()
            .get(name)
            .map(|v| v.display())
            .unwrap_or_else(|| format!("<missing {}>", name))
    }

    #[test]
    fn plain_import_still_inlines_once() {
        let vm = run_with_files(
            &[(
                "m.nova",
                "let count = 0;\nfn inc() { count += 1; return count; }\n",
            )],
            "import \"m.nova\";\nimport \"m.nova\";\nlet a = inc();\nlet b = inc();\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "a"), "1");
        assert_eq!(g(&vm, "b"), "2");
        assert_eq!(g(&vm, "count"), "2");
        // Plain imports keep their global names.
        assert!(vm.globals().contains_key("inc"));
    }

    #[test]
    fn namespace_import_hides_names_and_exposes_map() {
        let vm = run_with_files(
            &[(
                "lib.nova",
                "let base = 10;\nfn add_base(n) { return base + n; }\n",
            )],
            "import \"lib.nova\" as lib;\n\
             let r = lib.add_base(5);\n\
             let has_add = has(lib, \"add_base\");\n\
             let has_base = has(lib, \"base\");\n\
             let has_zzz = has(lib, \"zzz\");\n\
             let plain = [];\n\
             try { if add_base == add_base { push(plain, \"add_base\"); } } catch e { }\n\
             try { if base == base { push(plain, \"base\"); } } catch e { }\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "r"), "15");
        assert_eq!(g(&vm, "has_add"), "true");
        assert_eq!(g(&vm, "has_base"), "true");
        assert_eq!(g(&vm, "has_zzz"), "false");
        assert_eq!(g(&vm, "plain"), "[]", "unprefixed names leaked");
    }

    #[test]
    fn selected_import_binds_only_the_selection() {
        let vm = run_with_files(
            &[(
                "lib.nova",
                "fn greet(n) { return n; }\nfn extra() { return 1; }\nlet hidden = 5;\n",
            )],
            "import { greet, extra as plus } from \"lib.nova\";\n\
             let a = greet(3);\n\
             let b = plus();\n\
             let leaked = [];\n\
             try { if hidden == hidden { push(leaked, \"hidden\"); } } catch e { }\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "a"), "3");
        assert_eq!(g(&vm, "b"), "1");
        assert_eq!(g(&vm, "leaked"), "[]", "unselected name leaked");
    }

    #[test]
    fn nested_namespaced_imports_are_namespaced_recursively() {
        let vm = run_with_files(
            &[
                ("inner.nova", "fn two() { return 2; }\n"),
                (
                    "outer.nova",
                    "import \"inner.nova\" as inner;\nfn four() { return inner.two() * 2; }\n",
                ),
            ],
            "import \"outer.nova\" as o;\nlet a = o.four();\nlet b = o.inner.two();\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "a"), "4");
        assert_eq!(g(&vm, "b"), "2");
    }

    #[test]
    fn namespaced_import_cycle_is_an_error() {
        let err = run_with_files(
            &[
                ("a.nova", "import \"b.nova\" as b;\n"),
                ("b.nova", "import \"a.nova\" as a;\n"),
            ],
            "import \"a.nova\" as a;\n",
        )
        .err()
        .expect("cycle must fail");
        assert!(err.contains("cyclic namespaced import"), "err: {}", err);
    }

    #[test]
    fn namespace_renaming_respects_shadowing() {
        let vm = run_with_files(
            &[(
                "lib.nova",
                "let n = 5;\n\
                 fn f(n) { return n; }\n\
                 fn g() { let n = 9; return n; }\n\
                 fn h() { return n; }\n",
            )],
            "import \"lib.nova\" as lib;\nlet a = lib.f(1);\nlet b = lib.g();\nlet c = lib.h();\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "a"), "1", "parameter shadows the module name");
        assert_eq!(g(&vm, "b"), "9", "local let shadows the module name");
        assert_eq!(g(&vm, "c"), "5", "free reference still hits the module name");
    }

    #[test]
    fn namespace_map_is_a_snapshot() {
        let vm = run_with_files(
            &[(
                "lib.nova",
                "let counter = 0;\nfn bump() { counter += 1; return counter; }\n",
            )],
            "import \"lib.nova\" as lib;\n\
             let snap = lib.counter;\n\
             let first = lib.bump();\n\
             let after = lib.counter;\n\
             let next = lib.bump();\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "snap"), "0");
        assert_eq!(g(&vm, "first"), "1");
        assert_eq!(g(&vm, "after"), "0", "map keeps the import-time snapshot");
        assert_eq!(g(&vm, "next"), "2", "function still mutates the module global");
    }

    #[test]
    fn each_namespaced_import_is_an_independent_copy() {
        let vm = run_with_files(
            &[(
                "lib.nova",
                "let counter = 0;\nfn bump() { counter += 1; return counter; }\n",
            )],
            "import \"lib.nova\" as a;\nimport \"lib.nova\" as b;\nlet x = a.bump();\nlet y = b.bump();\n",
        )
        .expect("runs");
        assert_eq!(g(&vm, "x"), "1");
        assert_eq!(g(&vm, "y"), "1", "each namespace owns its module copy");
    }

    #[test]
    fn selecting_an_unknown_name_is_an_error() {
        let err = run_with_files(
            &[("lib.nova", "fn greet() { return 1; }\n")],
            "import { nope } from \"lib.nova\";\n",
        )
        .err()
        .expect("unknown selection must fail");
        assert!(err.contains("no top-level definition 'nope'"), "err: {}", err);
    }
}
