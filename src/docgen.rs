//! Zero-dependency documentation generator for Nova.
//!
//! Three public entry points:
//!
//! - [`json_escape`]: escape a string for use inside a JSON string literal
//!   (returned without the surrounding quotes).
//! - [`builtins_json`]: pretty-printed JSON array describing every builtin in
//!   [`crate::builtins::docs()`]:
//!   `[{"name":..,"signature":..,"description":..,"category":..}, ...]`.
//! - [`guide_markdown`]: the auto-generated `docs/GUIDE_AUTO.md` body — title and
//!   version, CLI usage (current + planned commands), language syntax summary,
//!   formatter style, operator precedence table, and builtin tables grouped by
//!   category from [`crate::builtins::docs()`].
//!
//! Output is deterministic: the same catalog always produces byte-identical
//! text. Empty catalogs produce `[]` for JSON and an explicit "no builtins"
//! note in the guide.

use crate::builtins::{self, BuiltinDoc};

/// Version reported in the generated guide (tracks `Cargo.toml`).
pub const GUIDE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Escape `s` for embedding inside a JSON string literal (no surrounding quotes).
///
/// Escapes `"`, `\`, newline, carriage return, tab, backspace and form feed with
/// their short escapes; every other control character below U+0020 becomes
/// `\u00xx`. All other characters (including non-ASCII UTF-8) are kept literal.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Pretty JSON array of every builtin documented by [`crate::builtins::docs()`].
///
/// Returns `"[]"` when the catalog is empty; otherwise a two-space-indented
/// array of objects with keys `name`, `signature`, `description`, `category`
/// in that order, with no trailing newline.
pub fn builtins_json() -> String {
    builtins_json_from(builtins::docs())
}

/// [`builtins_json`] against an explicit doc slice (used by tests and embedders).
pub fn builtins_json_from(docs: &[BuiltinDoc]) -> String {
    if docs.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::from("[\n");
    for (i, d) in docs.iter().enumerate() {
        out.push_str("  {\n");
        out.push_str(&format!("    \"name\": \"{}\",\n", json_escape(d.name)));
        out.push_str(&format!(
            "    \"signature\": \"{}\",\n",
            json_escape(d.signature)
        ));
        out.push_str(&format!(
            "    \"description\": \"{}\",\n",
            json_escape(d.description)
        ));
        out.push_str(&format!(
            "    \"category\": \"{}\"\n",
            json_escape(d.category)
        ));
        out.push_str("  }");
        if i + 1 < docs.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push(']');
    out
}

/// Escape a value for a Markdown table cell: `|` becomes `\|`, newlines become
/// spaces, carriage returns are dropped.
fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\r', "").replace('\n', " ")
}

/// Auto-generated `docs/GUIDE_AUTO.md` content for the current builtin catalog.
pub fn guide_markdown() -> String {
    guide_markdown_from(builtins::docs())
}

/// [`guide_markdown`] against an explicit doc slice (used by tests and embedders).
///
/// Builtin tables are grouped by `category` (categories sorted alphabetically;
/// entries keep their catalog order inside a category).
pub fn guide_markdown_from(docs: &[BuiltinDoc]) -> String {
    let mut out = String::new();
    out.push_str(
        &GUIDE_HEADER
            .replacen("**Version:** @@VERSION@@", &format!("**Version:** {}", GUIDE_VERSION), 1),
    );
    out.push_str("\n## Builtins\n\n");
    if docs.is_empty() {
        out.push_str("_No builtins registered._\n");
        return out;
    }
    out.push_str(
        "Builtins grouped by category (categories sorted alphabetically, entries in dispatch order).\n",
    );

    let mut groups: std::collections::BTreeMap<&'static str, Vec<&BuiltinDoc>> =
        std::collections::BTreeMap::new();
    for d in docs {
        groups.entry(d.category).or_default().push(d);
    }

    for (category, entries) in &groups {
        out.push_str("\n### ");
        out.push_str(&md_cell(category));
        out.push_str("\n\n");
        out.push_str("| Builtin | Signature | Description |\n");
        out.push_str("|---|---|---|\n");
        for d in entries {
            out.push_str(&format!(
                "| `{}` | `{}` | {} |\n",
                md_cell(d.name).replace('`', "'"),
                md_cell(d.signature).replace('`', "'"),
                md_cell(d.description)
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HTML output
// ---------------------------------------------------------------------------

/// Escape `s` for embedding in HTML text or a double-quoted attribute value.
///
/// Escapes `&`, `<`, `>`, `"` and `'`; `&` is handled in the same pass so
/// escapes are never double-encoded. All other characters (including
/// non-ASCII UTF-8) are kept literal.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Anchor-safe slug for a category name: ASCII alphanumerics lowercased, every
/// other run collapsed to a single `-`; never empty (`section` fallback).
fn html_slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("section");
    }
    out
}

/// Wrap `body` in a complete HTML5 document with `title` and inline `style`.
fn html_page(title: &str, style: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>\n{style}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        title = html_escape(title),
        style = style,
        body = body
    )
}

/// Complete standalone HTML5 page documenting every builtin in
/// [`crate::builtins::docs()`].
///
/// Entries are grouped by category (categories sorted alphabetically, catalog
/// order inside a category), each with its name, signature and description.
/// The page carries the crate version, per-category counts, a table of
/// contents, and a tiny inline search filter. Everything is HTML-escaped and
/// there are no external assets.
#[allow(dead_code)] // reachable from the library and tests; CLI wiring lands separately
pub fn builtins_html() -> String {
    builtins_html_from(builtins::docs())
}

/// [`builtins_html`] against an explicit doc slice (used by tests and embedders).
pub fn builtins_html_from(docs: &[BuiltinDoc]) -> String {
    let mut groups: std::collections::BTreeMap<&'static str, Vec<&BuiltinDoc>> =
        std::collections::BTreeMap::new();
    for d in docs {
        groups.entry(d.category).or_default().push(d);
    }

    // Unique, stable anchors: the slug of the category name, deduplicated.
    let mut anchors: Vec<(&'static str, String, usize)> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (cat, entries) in &groups {
        let base = html_slug(cat);
        let mut id = base.clone();
        let mut n = 2;
        while !seen.insert(id.clone()) {
            id = format!("{}-{}", base, n);
            n += 1;
        }
        anchors.push((*cat, id, entries.len()));
    }

    let version = env!("CARGO_PKG_VERSION");
    let mut body = String::new();
    body.push_str("<header>\n<h1>Nova Builtins</h1>\n");
    body.push_str(&format!(
        "<p class=\"meta\">Version {version} · {total} builtins · {cats} categories</p>\n",
        version = html_escape(version),
        total = docs.len(),
        cats = groups.len()
    ));
    body.push_str("<input id=\"search\" type=\"search\" placeholder=\"Filter by name, signature or description\" aria-label=\"Filter builtins\">\n</header>\n");

    body.push_str("<div class=\"layout\">\n<nav class=\"toc\" aria-label=\"Table of contents\">\n<h2>Contents</h2>\n<ul>\n");
    for (cat, id, count) in &anchors {
        body.push_str(&format!(
            "<li><a href=\"#cat-{id}\">{name}</a> <span class=\"count\">{count}</span></li>\n",
            id = html_escape(id),
            name = html_escape(*cat),
            count = *count
        ));
    }
    body.push_str("</ul>\n</nav>\n<main>\n");

    if docs.is_empty() {
        body.push_str("<p class=\"empty\">No builtins registered.</p>\n");
    }
    for (cat, id, count) in &anchors {
        body.push_str(&format!(
            "<section id=\"cat-{id}\" class=\"cat\">\n<h2>{name} <span class=\"count\">{count}</span></h2>\n<dl>\n",
            id = html_escape(id),
            name = html_escape(*cat),
            count = *count
        ));
        if let Some(entries) = groups.get(*cat) {
            for d in entries {
                body.push_str(&format!(
                    "<div class=\"entry\" data-name=\"{attr}\">\n<dt><code class=\"name\">{name}</code> <code class=\"sig\">{sig}</code></dt>\n<dd>{desc}</dd>\n</div>\n",
                    attr = html_escape(d.name),
                    name = html_escape(d.name),
                    sig = html_escape(d.signature),
                    desc = html_escape(d.description)
                ));
            }
        }
        body.push_str("</dl>\n</section>\n");
    }
    body.push_str(&format!(
        "</main>\n</div>\n<footer>Generated from <code>crate::builtins::docs()</code> · Nova {version}</footer>\n",
        version = html_escape(version)
    ));
    body.push_str(SEARCH_SCRIPT);

    html_page(
        "Nova Builtins",
        &format!("{}\n{}", BASE_CSS, BUILTINS_CSS),
        &body,
    )
}

/// Standalone HTML rendering of [`guide_markdown`].
///
/// Blocks: ATX headings, paragraphs, unordered lists, fenced code blocks,
/// pipe tables and blockquotes. Inline: `` `code` `` spans and `**bold**`.
/// All text is escaped; no raw HTML from the Markdown passes through.
#[allow(dead_code)] // reachable from the library and tests; CLI wiring lands separately
pub fn guide_html() -> String {
    guide_html_from(&guide_markdown())
}

/// [`guide_html`] against explicit Markdown source (used by tests and embedders).
pub fn guide_html_from(md: &str) -> String {
    let body = format!(
        "<main class=\"guide\">\n{}</main>\n",
        markdown_to_html(md)
    );
    html_page(
        "Nova Language Guide",
        &format!("{}\n{}", BASE_CSS, GUIDE_CSS),
        &body,
    )
}

/// Convert the small Markdown subset emitted by [`guide_markdown`] to HTML.
fn markdown_to_html(md: &str) -> String {
    let lines: Vec<&str> = md.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() {
            i += 1;
        } else if let Some(lang) = trimmed.strip_prefix("```") {
            i += 1;
            let mut code = String::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code.push_str(lines[i]);
                code.push('\n');
                i += 1;
            }
            i += 1; // closing fence; tolerates end of input
            out.push_str("<pre><code");
            if !lang.trim().is_empty() {
                out.push_str(&format!(
                    " class=\"language-{}\"",
                    html_escape(lang.trim())
                ));
            }
            out.push('>');
            out.push_str(&html_escape(&code));
            out.push_str("</code></pre>\n");
        } else if let Some((level, text)) = md_heading(trimmed) {
            out.push_str(&format!(
                "<h{level}>{body}</h{level}>\n",
                level = level,
                body = inline_html(text)
            ));
            i += 1;
        } else if trimmed.starts_with('|') {
            let start = i;
            while i < lines.len() && lines[i].trim().starts_with('|') {
                i += 1;
            }
            md_table(&mut out, &lines[start..i]);
        } else if trimmed.starts_with("- ") {
            out.push_str("<ul>\n");
            while i < lines.len() {
                if let Some(item) = lines[i].trim().strip_prefix("- ") {
                    out.push_str("<li>");
                    out.push_str(&inline_html(item));
                    out.push_str("</li>\n");
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ul>\n");
        } else if trimmed.starts_with('>') {
            out.push_str("<blockquote>\n");
            while i < lines.len() && lines[i].trim().starts_with('>') {
                let text = lines[i].trim().trim_start_matches('>').trim_start();
                out.push_str("<p>");
                out.push_str(&inline_html(text));
                out.push_str("</p>\n");
                i += 1;
            }
            out.push_str("</blockquote>\n");
        } else {
            let mut para = String::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if t.is_empty()
                    || t.starts_with("```")
                    || t.starts_with('|')
                    || t.starts_with('>')
                    || t.starts_with("- ")
                    || md_heading(t).is_some()
                {
                    break;
                }
                if !para.is_empty() {
                    para.push(' ');
                }
                para.push_str(t);
                i += 1;
            }
            out.push_str("<p>");
            out.push_str(&inline_html(&para));
            out.push_str("</p>\n");
        }
    }
    out
}

/// Parse an ATX heading line (`# Title`): returns level (1..=6) and text.
fn md_heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &line[level..];
    if !rest.starts_with(' ') {
        return None;
    }
    Some((level, rest.trim_start()))
}

/// Render consecutive pipe-table lines as `<table>`: `rows[0]` is the header
/// and a `|---|` separator row (when present) is dropped.
fn md_table(out: &mut String, rows: &[&str]) {
    if rows.is_empty() {
        return;
    }
    out.push_str("<table>\n<thead>\n<tr>");
    for cell in md_cells(rows[0]) {
        out.push_str("<th>");
        out.push_str(&inline_html(&cell));
        out.push_str("</th>");
    }
    out.push_str("</tr>\n</thead>\n");
    let mut rest = &rows[1..];
    if rest.first().map_or(false, |r| md_is_separator(r)) {
        rest = &rest[1..];
    }
    if !rest.is_empty() {
        out.push_str("<tbody>\n");
        for row in rest {
            out.push_str("<tr>");
            for cell in md_cells(row) {
                out.push_str("<td>");
                out.push_str(&inline_html(&cell));
                out.push_str("</td>");
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</tbody>\n");
    }
    out.push_str("</table>\n");
}

/// Split a pipe-table row into trimmed cells; `\|` is a literal pipe.
fn md_cells(row: &str) -> Vec<String> {
    let line = row.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '|' => {
                cells.push(cur.trim().to_string());
                cur.clear();
            }
            c => cur.push(c),
        }
    }
    cells.push(cur.trim().to_string());
    if cells.last().map_or(false, |c| c.is_empty()) {
        cells.pop();
    }
    cells
}

/// True for a Markdown table separator row such as `|---|:--:|`.
fn md_is_separator(row: &str) -> bool {
    let cells = md_cells(row);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let core = c.trim_matches(':');
            !core.is_empty() && core.chars().all(|ch| ch == '-')
        })
}

/// Render inline Markdown (code spans, bold) with HTML escaping.
fn inline_html(s: &str) -> String {
    let mut out = String::new();
    for (i, part) in s.split('`').enumerate() {
        if i % 2 == 1 {
            out.push_str("<code>");
            out.push_str(&html_escape(part));
            out.push_str("</code>");
        } else {
            out.push_str(&md_bold(part));
        }
    }
    out
}

/// Render `**bold**` segments of a code-span-free piece, escaping the rest.
fn md_bold(s: &str) -> String {
    let mut out = String::new();
    for (i, part) in s.split("**").enumerate() {
        if part.is_empty() {
            continue;
        }
        if i % 2 == 1 {
            out.push_str("<strong>");
            out.push_str(&html_escape(part));
            out.push_str("</strong>");
        } else {
            out.push_str(&html_escape(part));
        }
    }
    out
}

/// Shared page styling for both generated HTML documents.
const BASE_CSS: &str = r#":root{--bg:#ffffff;--fg:#1b1f24;--muted:#57606a;--accent:#0b5cad;--border:#d0d7de;--code:#f2f4f7;--card:#f8fafc}
@media (prefers-color-scheme: dark){:root{--bg:#0d1117;--fg:#e6edf3;--muted:#8d96a0;--accent:#58a6ff;--border:#30363d;--code:#161b22;--card:#111820}}
*{box-sizing:border-box}
html{scroll-behavior:smooth}
body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.55 -apple-system,"Segoe UI",Roboto,Helvetica,Arial,sans-serif}
a{color:var(--accent);text-decoration:none}
a:hover{text-decoration:underline}
code{font:0.9em/1.4 ui-monospace,SFMono-Regular,Consolas,"Liberation Mono",monospace;background:var(--code);border-radius:4px;padding:0.1em 0.35em}
h1,h2,h3{line-height:1.25}
[hidden]{display:none !important}
"#;

/// Page-specific styling for [`builtins_html`].
const BUILTINS_CSS: &str = r#"header{padding:2rem 1.5rem 1rem;border-bottom:1px solid var(--border)}
h1{margin:0 0 .25rem;font-size:1.9rem}
.meta{margin:0 0 1rem;color:var(--muted)}
#search{width:100%;max-width:32rem;padding:.55rem .75rem;font:inherit;color:inherit;background:var(--bg);border:1px solid var(--border);border-radius:6px}
.layout{display:flex;gap:2rem;max-width:72rem;margin:0 auto;padding:1.5rem}
nav.toc{flex:0 0 13rem;align-self:flex-start;position:sticky;top:1rem;max-height:calc(100vh - 2rem);overflow:auto}
nav.toc h2{font-size:.85rem;letter-spacing:.08em;text-transform:uppercase;color:var(--muted)}
nav.toc ul{list-style:none;margin:0;padding:0}
nav.toc li{margin:.2rem 0}
nav.toc .count{color:var(--muted);font-size:.85em}
main{flex:1;min-width:0}
section.cat{margin:0 0 2rem}
section.cat h2{font-size:1.35rem;border-bottom:1px solid var(--border);padding-bottom:.3rem}
section.cat h2 .count{color:var(--muted);font-size:.8em;font-weight:normal}
dl{margin:0}
.entry{padding:.6rem 0;border-bottom:1px solid var(--border)}
.entry:last-child{border-bottom:none}
dt{margin:0}
dt .name{font-weight:600}
dt .sig{color:var(--muted);background:none;padding-left:.4rem}
dd{margin:.25rem 0 0}
.empty{color:var(--muted)}
footer{padding:1rem 1.5rem 2rem;color:var(--muted);font-size:.85em;text-align:center}
@media (max-width:52rem){.layout{display:block}nav.toc{position:static;max-height:none;margin-bottom:1.5rem}}
"#;

/// Page-specific styling for [`guide_html`].
const GUIDE_CSS: &str = r#"main.guide{max-width:56rem;margin:0 auto;padding:2rem 1.5rem 3rem}
h1{font-size:2rem;border-bottom:1px solid var(--border);padding-bottom:.4rem}
h2{font-size:1.4rem;margin-top:2rem;border-bottom:1px solid var(--border);padding-bottom:.25rem}
h3{font-size:1.1rem;margin-top:1.5rem}
pre{background:var(--code);border:1px solid var(--border);border-radius:6px;padding:.8rem 1rem;overflow:auto}
pre code{background:none;padding:0}
table{border-collapse:collapse;width:100%;margin:1rem 0;font-size:.92em;display:block;overflow:auto}
th,td{border:1px solid var(--border);padding:.35rem .6rem;text-align:left;vertical-align:top}
th{background:var(--card)}
blockquote{margin:1rem 0;padding:.1rem 1rem;border-left:3px solid var(--accent);color:var(--muted)}
ul{padding-left:1.4rem}
li{margin:.2rem 0}
"#;

/// Tiny dependency-free search filter for the builtins page.
const SEARCH_SCRIPT: &str = r#"<script>
(function () {
  var q = document.getElementById("search");
  if (!q) { return; }
  q.addEventListener("input", function () {
    var v = q.value.toLowerCase();
    var entries = document.querySelectorAll(".entry");
    for (var i = 0; i < entries.length; i++) {
      var el = entries[i];
      el.hidden = v !== "" && el.textContent.toLowerCase().indexOf(v) === -1;
    }
    var sections = document.querySelectorAll("section.cat");
    for (var j = 0; j < sections.length; j++) {
      var sec = sections[j];
      var any = false;
      var kids = sec.querySelectorAll(".entry");
      for (var k = 0; k < kids.length; k++) {
        if (!kids[k].hidden) { any = true; break; }
      }
      sec.hidden = !any;
    }
  });
})();
</script>
"#;

/// Static portion of the guide (everything before the builtin tables).
const GUIDE_HEADER: &str = r##"# Nova Language Guide

> Auto-generated by `nova doc guide`. Do not edit by hand — regenerate instead.

**Version:** @@VERSION@@

## CLI

| Command | Description |
|---|---|
| `nova run <file.nova>` | Compile and execute a program (also `.novac`; flags `--json --coverage --limit-ops N --timeout MS --sandbox --allow-fs --allow-net`) |
| `nova profile <file.nova>` | Run once and print the hottest source lines + total ops |
| `nova check <file.nova>` | Parse + compile only; report chunk, function and instruction counts |
| `nova ast <file.nova>` | Print the parsed AST |
| `nova disasm <file.nova>` | Dump the compiled bytecode (`--json` for JSON) |
| `nova explain <CODE>` | Describe a diagnostic error code (E0001-E0700) |
| `nova build <file.nova> -o <out>` | Compile a program to a standalone `.novac` bytecode artifact |
| `nova fmt <file.nova>` | Print the canonically formatted source to stdout |
| `nova fmt --check <file.nova>` | Print nothing; exit 1 when the file is not already formatted, 0 otherwise |
| `nova test [dir]` | Discover and run `*_test.nova` files (`--json --coverage --filter S --list --fail-fast`) |
| `nova bench [pattern]` | Time `bench/**/*.nova` (`--runs N --json`) |
| `nova cc <file.nova> -o <out.exe>` | Compile to C99 and build a native executable with gcc (`--emit-c`) |
| `nova wasm <file.nova> -o <out.wasm>` | Compile a subset to a WASI WebAssembly module |
| `nova doc json` | Print the builtin catalog as JSON |
| `nova doc guide` | Print this guide (`--html` for HTML, `-o file`) |
| `nova gen-guide [--html]` | Same as `nova doc guide` |
| `nova pkg <init|add|remove|list|install|publish|search>` | Local package manager |
| `nova lsp` / `nova dap` / `nova mcp` | Language server, debug adapter, MCP server (all over stdio) |
| `nova repl` | Interactive session with persistent globals (`:help` for meta-commands) |
| `nova version` | Print the version |
| `nova help` | Print usage |
| `nova <file.nova>` | Shorthand for `nova run <file.nova>` |

## Language Syntax

- **Comments:** `// line comment` and `/* block comment */` (preserved by `nova fmt`).
- **Literals:** integers `42`; floats `3.14` or `1e3`; strings `"..."` with escapes `\\`, `\"`, `\n`, `\t`, `\r`, `\0`, `\'`; f-strings `f"x = {x}"`; booleans `true` / `false`; `nil`; arrays `[1, 2, 3]` (mutable, reference semantics); maps `{"k": v}`; ranges `a..b` (end-exclusive) and `a..=b` (inclusive).
- **Bindings:** `let name = expr;`, `const name = expr;`, destructuring `let [a, b] = ...;` / `let {k} = ...;`; optional type hints such as `let x: int = 1;` / `fn f(a: int) -> bool`.
- **Assignment:** `x = e;`, `x += e;`, `x -= e;`, `x *= e;`, `x /= e;`, `x %= e;`, `x **= e;` on variables and index targets such as `a[0][1] += 2;`.
- **Functions:** `fn name(a, b) { ... }` — hoisted; lambdas `fn(x) { ... }` are first-class values and capture locals by value; `return;` or `return expr;`.
- **Conditionals:** `if cond { ... } else if cond { ... } else { ... }`; ternary `cond ? a : b`; `match` with literal, range and binding patterns, `_`, guards and block arms.
- **Loops:** `while cond { ... }`, `loop { ... }`, `for v in iter { ... }` (also `for i, v in iter`) over ranges, arrays, strings and map keys; `break;`, `continue;`, labeled `break 'lbl;` / `continue 'lbl;`.
- **Statements:** `struct Name { a, b = default };`, `import "file.nova";` (plus `as ns` / `{ a, b }` forms), `try { ... } catch e { ... }`, `throw expr;`.
- **Operators:** arithmetic, comparisons, `&&` / `||` / `!` (or `and` / `or` / `not`), bitwise `& | ^ << >> ~`, `**` (right-associative), indexing with negative indexes.
- **Blocks:** a bare `{ ... }` statement opens a scope. Every statement ends with `;` except block statements (`fn`, `if`, `while`, `for`, bare blocks).
- **Calls and indexing:** `f(a, b)` (a trailing comma is accepted in source and dropped by the formatter), `t[i]`; negative indexes count from the end.

## Formatter Style (`nova fmt`)

- 4-space indentation; one space around binary operators; `, ` between list items; no space inside `()` or `[]`.
- `fn name(a, b) {`, `if cond {`, `} else if cond {`, `} else {`, `while cond {`, `for v in iter {`.
- Empty blocks are multi-line: `{`, newline, `}`.
- One blank line between a top-level function definition and its top-level neighbours.
- Ranges `a..b` without inner spaces; unary `-x` / `!x`; floats always carry a decimal point (`1.0`).
- Minimal parentheses that preserve the AST under the precedence table below.

## Operators and Precedence

Highest precedence first. All binary operators are left-associative; `..` cannot be chained without parentheses.

| Rank | Operators | Associativity | Notes |
|---|---|---|---|
| 1 (highest) | literals, identifiers, `(expr)`, `[a, b]` | — | primaries |
| 2 | `f(...)`, `t[i]` | left (postfix) | call, index |
| 3 | `-x`, `!x` | right (prefix) | numeric negation, logical NOT |
| 4 | `*`, `/`, `%` | left | multiplicative |
| 5 | `+`, `-` | left | additive; `+` concatenates strings |
| 6 | `<`, `<=`, `>`, `>=` | left | comparison |
| 7 | `==`, `!=` | left | equality (deep for arrays, cross-type numeric) |
| 8 | `&&` | left | logical AND (short-circuit) |
| 9 | `\|\|` | left | logical OR (short-circuit) |
| 10 (lowest) | `..` | none | range; operands parse at the `\|\|` level |
"##;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const PUSH: BuiltinDoc = BuiltinDoc {
        name: "push",
        signature: "push(arr, value)",
        description: "Appends a value to an array and returns the array.",
        category: "array",
    };
    const SURVEY: BuiltinDoc = BuiltinDoc {
        name: "survey",
        signature: "survey(x)",
        description: "A \"quoted\" | piped\nmulti-line description with \\ and \t.",
        category: "math",
    };
    const LEN2: BuiltinDoc = BuiltinDoc {
        name: "count",
        signature: "count(arr)",
        description: "Returns the number of elements.",
        category: "array",
    };

    #[test]
    fn json_escape_quotes_backslashes_and_whitespace() {
        assert_eq!(json_escape(""), "");
        assert_eq!(json_escape("plain"), "plain");
        assert_eq!(json_escape("a\"b"), "a\\\"b");
        assert_eq!(json_escape("a\\b"), "a\\\\b");
        assert_eq!(json_escape("a\nb"), "a\\nb");
        assert_eq!(json_escape("a\tb"), "a\\tb");
        assert_eq!(json_escape("a\rb"), "a\\rb");
        assert_eq!(json_escape("\u{08}"), "\\b");
        assert_eq!(json_escape("\u{0C}"), "\\f");
        assert_eq!(json_escape("nul\0end"), "nul\\u0000end");
        assert_eq!(json_escape("\u{01}\u{1f}"), "\\u0001\\u001f");
        // Non-ASCII text is valid UTF-8 inside JSON strings and stays literal.
        assert_eq!(json_escape("héllo ☃ —"), "héllo ☃ —");
        // Combined: quotes, backslash, newline, tab.
        assert_eq!(
            json_escape("\"\\\n\t"),
            "\\\"\\\\\\n\\t"
        );
    }

    #[test]
    fn json_escape_covers_every_control_char() {
        for cp in 0u32..0x20 {
            let c = char::from_u32(cp).unwrap();
            let escaped = json_escape(&format!("x{}y", c));
            assert!(escaped.starts_with('x') && escaped.ends_with('y'));
            assert!(
                !escaped.chars().any(|ch| (ch as u32) < 0x20),
                "raw control char U+{:04X} survived",
                cp
            );
            let body = &escaped[1..escaped.len() - 1];
            let expected = match cp {
                0x08 => "\\b".to_string(),
                0x09 => "\\t".to_string(),
                0x0A => "\\n".to_string(),
                0x0C => "\\f".to_string(),
                0x0D => "\\r".to_string(),
                _ => format!("\\u{:04x}", cp),
            };
            assert_eq!(body, expected, "wrong escape for U+{:04X}", cp);
        }
    }

    #[test]
    fn builtins_json_empty_catalog() {
        assert_eq!(builtins_json_from(&[]), "[]");
        // The sandbox stub `builtins::docs()` returns an empty slice.
        let json = builtins_json();
        assert_eq!(json, builtins_json_from(builtins::docs()));
        assert!(json.starts_with('['));
        assert!(json.ends_with(']'));
        if builtins::docs().is_empty() {
            assert_eq!(json, "[]");
        }
    }

    #[test]
    fn builtins_json_fake_catalog_exact_shape() {
        let json = builtins_json_from(&[PUSH, LEN2]);
        let expected = "[\n  {\n    \"name\": \"push\",\n    \"signature\": \"push(arr, value)\",\n    \"description\": \"Appends a value to an array and returns the array.\",\n    \"category\": \"array\"\n  },\n  {\n    \"name\": \"count\",\n    \"signature\": \"count(arr)\",\n    \"description\": \"Returns the number of elements.\",\n    \"category\": \"array\"\n  }\n]";
        assert_eq!(json, expected);
        assert!(json.starts_with('['));
        assert!(json.ends_with(']'));
        assert!(!json.ends_with('\n'));
        // Deterministic.
        assert_eq!(json, builtins_json_from(&[PUSH, LEN2]));
    }

    #[test]
    fn builtins_json_escapes_field_values() {
        let json = builtins_json_from(&[SURVEY]);
        assert!(json.starts_with("[\n  {\n"));
        assert!(json.contains("\"name\": \"survey\""));
        assert!(json.contains("\"category\": \"math\""));
        // Quote, backslash, newline and tab inside the description are escaped.
        assert!(json.contains("\"description\": \"A \\\"quoted\\\" | piped\\nmulti-line description with \\\\ and \\t.\""));
        // No raw newline inside the description string: every line inside the
        // object is a separate escaped JSON line.
        let desc_line = json
            .lines()
            .find(|l| l.trim_start().starts_with("\"description\""))
            .unwrap();
        assert!(desc_line.trim_end().ends_with("\",") || desc_line.trim_end().ends_with('"'));
    }

    #[test]
    fn builtins_json_real_catalog_has_valid_envelope() {
        let json = builtins_json();
        assert!(json.starts_with('['));
        assert!(json.ends_with(']'));
        assert!(!json.ends_with('\n'));
        if !builtins::docs().is_empty() {
            assert!(json.contains("\"name\":"));
            assert!(json.contains("\"signature\":"));
            assert!(json.contains("\"description\":"));
            assert!(json.contains("\"category\":"));
        }
    }

    #[test]
    fn guide_markdown_contains_static_sections() {
        let guide = guide_markdown();
        assert!(guide.starts_with("# Nova Language Guide\n"));
        assert!(guide.contains(&format!("**Version:** {}", GUIDE_VERSION)));
        assert!(guide.contains("Auto-generated by `nova doc guide`"));
        // CLI section.
        assert!(guide.contains("## CLI\n"));
        assert!(guide.contains("`nova run <file.nova>`"));
        assert!(guide.contains("`nova check <file.nova>`"));
        assert!(guide.contains("`nova disasm <file.nova>`"));
        assert!(guide.contains("`nova repl`"));
        assert!(guide.contains("`nova fmt <file.nova>`"));
        assert!(guide.contains("`nova fmt --check <file.nova>`"));
        assert!(guide.contains("`nova test [dir]`"));
        assert!(guide.contains("`nova build <file.nova> -o <out>`"));
        assert!(guide.contains("`nova doc json`"));
        assert!(guide.contains("`nova doc guide`"));
        assert!(guide.contains("`nova pkg <init|add|remove|list|install|publish|search>`"));
        // Language + formatter sections.
        assert!(guide.contains("## Language Syntax\n"));
        assert!(guide.contains("## Formatter Style (`nova fmt`)\n"));
        assert!(guide.contains("`let name = expr;`"));
        assert!(guide.contains("`while cond { ... }`"));
        assert!(guide.contains("`for v in iter { ... }`"));
        assert!(guide.contains("Empty blocks are multi-line"));
        // Precedence table, highest first, with escaped pipes.
        assert!(guide.contains("## Operators and Precedence\n"));
        assert!(guide.contains("| Rank | Operators | Associativity | Notes |"));
        assert!(guide.contains("| 1 (highest) |"));
        assert!(guide.contains("| 3 | `-x`, `!x` | right (prefix) |"));
        assert!(guide.contains("| 4 | `*`, `/`, `%` | left |"));
        assert!(guide.contains("| 5 | `+`, `-` | left |"));
        assert!(guide.contains("| 6 | `<`, `<=`, `>`, `>=` | left |"));
        assert!(guide.contains("| 7 | `==`, `!=` | left |"));
        assert!(guide.contains("| 8 | `&&` | left |"));
        assert!(guide.contains("| 9 | `\\|\\|` | left |"));
        assert!(guide.contains("| 10 (lowest) | `..` | none |"));
        // Builtins section is always present.
        assert!(guide.contains("## Builtins\n"));
        assert!(guide.ends_with('\n'));
    }

    #[test]
    fn guide_markdown_is_deterministic_and_matches_helper() {
        assert_eq!(guide_markdown(), guide_markdown());
        assert_eq!(guide_markdown(), guide_markdown_from(builtins::docs()));
        let g = guide_markdown();
        assert_eq!(g.as_bytes(), guide_markdown().as_bytes());
    }

    #[test]
    fn guide_markdown_empty_catalog_notes_absence() {
        let guide = guide_markdown_from(&[]);
        assert!(guide.contains("## Builtins\n"));
        assert!(guide.contains("_No builtins registered._"));
        assert!(guide.ends_with("_No builtins registered._\n"));
        if builtins::docs().is_empty() {
            assert_eq!(guide, guide_markdown());
        }
    }

    #[test]
    fn guide_markdown_groups_and_sorts_categories() {
        // Input deliberately out of category order; within-category order kept.
        let guide = guide_markdown_from(&[SURVEY, PUSH, LEN2]);
        let array_pos = guide.find("\n### array\n").expect("missing array section");
        let math_pos = guide.find("\n### math\n").expect("missing math section");
        assert!(array_pos < math_pos, "categories must be sorted alphabetically");
        // Within `array`, catalog order: push before count.
        let push_pos = guide.find("| `push` | `push(arr, value)` |").unwrap();
        let count_pos = guide.find("| `count` | `count(arr)` |").unwrap();
        assert!(push_pos < count_pos);
        assert!(push_pos > array_pos && count_pos < math_pos);
        // Table header present in every category section.
        assert_eq!(guide.matches("| Builtin | Signature | Description |").count(), 2);
        // Markdown cell escaping: pipe escaped and newline flattened.
        assert!(guide.contains("A \"quoted\" \\| piped multi-line description with \\ and \t."));
        assert_eq!(guide, guide_markdown_from(&[SURVEY, PUSH, LEN2]));
    }

    #[test]
    fn json_escape_of_builtin_fields_produces_valid_object_lines() {
        let json = builtins_json_from(&[SURVEY, PUSH]);
        // Every object opens/closes on its own two-space-indented lines.
        assert_eq!(json.matches("  {\n").count(), 2);
        assert_eq!(json.matches("  }").count(), 2);
        // Comma after the first object only.
        let lines: Vec<&str> = json.lines().collect();
        assert_eq!(lines[0], "[");
        assert_eq!(lines[lines.len() - 1], "]");
        let closes: Vec<&str> = lines
            .iter()
            .filter(|l| l.starts_with("  }"))
            .copied()
            .collect();
        assert_eq!(closes, vec!["  },", "  }"]);
    }

    // -----------------------------------------------------------------------
    // HTML output
    // -----------------------------------------------------------------------

    const HOSTILE: BuiltinDoc = BuiltinDoc {
        name: "evil<x>",
        signature: "evil(a, b) -> &str",
        description: "<script>alert('xss')</script> & \"quoted\"",
        category: "a&b",
    };
    const DUP_A: BuiltinDoc = BuiltinDoc {
        name: "dup_a",
        signature: "dup_a()",
        description: "First.",
        category: "a b",
    };
    const DUP_B: BuiltinDoc = BuiltinDoc {
        name: "dup_b",
        signature: "dup_b()",
        description: "Second.",
        category: "a-b",
    };

    /// Count opening tags `<tag`, `<tag ...` (ignores prefixes like `<thead` for `th`).
    fn count_open(html: &str, tag: &str) -> usize {
        let needle = format!("<{}", tag);
        let mut n = 0;
        let mut rest = html;
        while let Some(pos) = rest.find(&needle) {
            let after = &rest[pos + needle.len()..];
            if after.starts_with('>')
                || after.starts_with(' ')
                || after.starts_with('\n')
                || after.starts_with('\t')
            {
                n += 1;
            }
            rest = after;
        }
        n
    }

    fn assert_balanced(html: &str, tag: &str) {
        let open = count_open(html, tag);
        let close = html.matches(&format!("</{}>", tag)).count();
        assert_eq!(
            open, close,
            "unbalanced <{}>: {} open, {} close",
            tag, open, close
        );
    }

    fn assert_all_balanced(html: &str, tags: &[&str]) {
        for tag in tags {
            assert_balanced(html, tag);
        }
    }

    #[test]
    fn html_escape_covers_special_chars() {
        assert_eq!(html_escape(""), "");
        assert_eq!(html_escape("plain text"), "plain text");
        assert_eq!(html_escape("<b>"), "&lt;b&gt;");
        assert_eq!(html_escape("a & b"), "a &amp; b");
        assert_eq!(html_escape("\"'"), "&quot;&#39;");
        // Single pass: existing entities are not double-decoded, only re-escaped.
        assert_eq!(html_escape("&lt;"), "&amp;lt;");
        assert_eq!(html_escape("héllo ☃"), "héllo ☃");
    }

    #[test]
    fn html_slug_is_stable_and_safe() {
        assert_eq!(html_slug("string"), "string");
        assert_eq!(html_slug("Math"), "math");
        assert_eq!(html_slug("a&b"), "a-b");
        assert_eq!(html_slug("--x--"), "x");
        assert_eq!(html_slug(""), "section");
        assert_eq!(html_slug("!!!"), "section");
    }

    #[test]
    fn builtins_html_escapes_everything() {
        let html = builtins_html_from(&[HOSTILE]);
        // No raw markup from user data (our own script is the only <script>).
        assert!(!html.contains("<script>alert"));
        assert!(!html.contains("<x>"));
        assert!(html.contains("evil&lt;x&gt;"));
        assert!(html.contains("&amp;str"));
        assert!(html.contains(
            "&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt; &amp; &quot;quoted&quot;"
        ));
        assert!(html.contains("data-name=\"evil&lt;x&gt;\""));
        // Category name is escaped for display and slugged for the anchor.
        assert!(html.contains("id=\"cat-a-b\""));
        assert!(html.contains(">a&amp;b</a>"));
        assert_all_balanced(&html, &["html", "div", "dt", "dd", "code", "script"]);
    }

    #[test]
    fn builtins_html_groups_categories_sorted_with_counts() {
        let html = builtins_html_from(&[SURVEY, PUSH, LEN2]);
        let array_pos = html.find("id=\"cat-array\"").expect("array section");
        let math_pos = html.find("id=\"cat-math\"").expect("math section");
        assert!(array_pos < math_pos, "categories must be sorted");
        // Within `array`, catalog order is kept: push then count.
        let push_pos = html.find("data-name=\"push\"").unwrap();
        let count_pos = html.find("data-name=\"count\"").unwrap();
        assert!(push_pos > array_pos && push_pos < count_pos && count_pos < math_pos);
        // Counts in the TOC and header.
        assert!(html.contains(">array</a> <span class=\"count\">2</span>"));
        assert!(html.contains(">math</a> <span class=\"count\">1</span>"));
        assert!(html.contains("3 builtins"));
        assert!(html.contains("2 categories"));
        // Entry carries name, signature and description.
        assert!(html.contains("<code class=\"name\">push</code>"));
        assert!(html.contains("<code class=\"sig\">push(arr, value)</code>"));
        assert!(html.contains("Appends a value to an array and returns the array."));
    }

    #[test]
    fn builtins_html_renders_each_doc_exactly_once() {
        let docs = [PUSH, LEN2, SURVEY];
        let html = builtins_html_from(&docs);
        assert_eq!(html.matches("class=\"entry\"").count(), docs.len());
        for d in docs {
            let marker = format!("data-name=\"{}\"", html_escape(d.name));
            assert_eq!(html.matches(&marker).count(), 1, "{} not exactly once", d.name);
        }
    }

    #[test]
    fn builtins_html_category_anchors_are_unique() {
        let html = builtins_html_from(&[DUP_A, DUP_B]);
        assert_eq!(html.matches("id=\"cat-a-b\"").count(), 1);
        assert_eq!(html.matches("id=\"cat-a-b-2\"").count(), 1);
        assert!(html.contains("href=\"#cat-a-b\""));
        assert!(html.contains("href=\"#cat-a-b-2\""));
    }

    #[test]
    fn builtins_html_real_catalog_covers_every_builtin() {
        let docs = builtins::docs();
        let html = builtins_html();
        assert_eq!(html.matches("class=\"entry\"").count(), docs.len());
        let cats: std::collections::BTreeSet<&str> = docs.iter().map(|d| d.category).collect();
        assert_eq!(html.matches("<section").count(), cats.len());
        for d in docs {
            let marker = format!("data-name=\"{}\"", html_escape(d.name));
            assert!(html.contains(&marker), "missing {}", d.name);
        }
        assert!(html.contains(&format!("{} builtins", docs.len())));
        assert!(html.contains(env!("CARGO_PKG_VERSION")));
        if docs.is_empty() {
            assert!(html.contains("No builtins registered."));
        } else {
            assert!(!html.contains("No builtins registered."));
        }
    }

    #[test]
    fn builtins_html_empty_catalog_notes_absence() {
        let html = builtins_html_from(&[]);
        assert!(html.contains("No builtins registered."));
        assert!(html.contains("0 builtins"));
        assert!(html.contains("0 categories"));
        assert!(!html.contains("<section"));
        assert_all_balanced(&html, &["html", "head", "body", "main", "nav", "ul", "script"]);
    }

    #[test]
    fn builtins_html_is_deterministic_self_contained_page() {
        let html = builtins_html();
        assert_eq!(html, builtins_html());
        assert!(html.starts_with("<!DOCTYPE html>\n<html lang=\"en\">\n"));
        assert!(html.ends_with("</html>\n"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<style>"));
        assert!(html.contains("<script>"));
        assert!(html.contains("getElementById(\"search\")"));
        // No external assets.
        assert!(!html.contains("<link"));
        assert!(!html.contains("src=\"http"));
        assert!(!html.contains("href=\"http"));
        assert_all_balanced(
            &html,
            &[
                "html", "head", "body", "title", "style", "header", "nav", "main", "section",
                "ul", "li", "a", "span", "dl", "div", "dt", "dd", "code", "p", "script",
                "footer", "h1", "h2",
            ],
        );
    }

    #[test]
    fn markdown_to_html_headings_paragraphs_lists_fences() {
        let md = "# Title\n\nLine one\nline two.\n\n- first\n- second with `code`\n\n```rust\nlet x = 1 < 2;\n```\n";
        let html = markdown_to_html(md);
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<p>Line one line two.</p>"));
        assert!(html.contains("<ul>\n<li>first</li>\n<li>second with <code>code</code></li>\n</ul>"));
        assert!(html.contains("<pre><code class=\"language-rust\">let x = 1 &lt; 2;\n</code></pre>"));
        assert_all_balanced(&html, &["h1", "p", "ul", "li", "pre", "code"]);
    }

    #[test]
    fn markdown_to_html_heading_levels_and_plain_hash() {
        let html = markdown_to_html("## Two\n### Three\n#### Four\n\n#no-space\n");
        assert!(html.contains("<h2>Two</h2>"));
        assert!(html.contains("<h3>Three</h3>"));
        assert!(html.contains("<h4>Four</h4>"));
        assert!(html.contains("<p>#no-space</p>"));
        assert!(!html.contains("<h1>"));
    }

    #[test]
    fn markdown_to_html_escapes_raw_html_and_quotes() {
        let html = markdown_to_html("Use <b>bold</b> & \"quotes\" & 'single'.\n");
        assert!(!html.contains("<b>"));
        assert!(html
            .contains("&lt;b&gt;bold&lt;/b&gt; &amp; &quot;quotes&quot; &amp; &#39;single&#39;."));
        // Code spans escape their content too.
        let html = markdown_to_html("`<img src=x>`\n");
        assert!(html.contains("<code>&lt;img src=x&gt;</code>"));
    }

    #[test]
    fn markdown_to_html_tables_with_header_and_skipped_separator() {
        let md = "| A | B |\n|---|---|\n| 1 | two |\n| `x` | a \\| b |\n";
        let html = markdown_to_html(md);
        assert!(html.contains("<thead>\n<tr><th>A</th><th>B</th></tr>\n</thead>"));
        assert!(html.contains("<tbody>\n<tr><td>1</td><td>two</td></tr>"));
        assert!(html.contains("<tr><td><code>x</code></td><td>a | b</td></tr>"));
        assert!(!html.contains("---"));
        assert_all_balanced(&html, &["table", "thead", "tbody", "tr", "th", "td"]);
    }

    #[test]
    fn markdown_to_html_blockquote() {
        let html = markdown_to_html("> quoted **bold**\n> second\n");
        assert!(html.contains(
            "<blockquote>\n<p>quoted <strong>bold</strong></p>\n<p>second</p>\n</blockquote>"
        ));
        assert_all_balanced(&html, &["blockquote", "p", "strong"]);
    }

    #[test]
    fn markdown_to_html_unclosed_fence_runs_to_end() {
        assert_eq!(
            markdown_to_html("```\nabc\n"),
            "<pre><code>abc\n</code></pre>\n"
        );
    }

    #[test]
    fn markdown_to_html_empty_input() {
        assert_eq!(markdown_to_html(""), "");
        assert_eq!(markdown_to_html("\n\n  \n"), "");
    }

    #[test]
    fn inline_html_tolerates_unbalanced_markers() {
        let html = inline_html("a `b and **c");
        assert_all_balanced(&html, &["code", "strong"]);
    }

    #[test]
    fn guide_html_renders_full_page() {
        let html = guide_html();
        assert_eq!(html, guide_html());
        assert!(html.starts_with("<!DOCTYPE html>\n"));
        assert!(html.ends_with("</html>\n"));
        assert!(html.contains("<title>Nova Language Guide</title>"));
        assert!(html.contains("<main class=\"guide\">"));
        assert!(html.contains("<h1>Nova Language Guide</h1>"));
        assert!(html.contains("<h2>Language Syntax</h2>"));
        assert!(html.contains("<table>"));
        assert!(html.contains("<ul>"));
        // Self-contained.
        assert!(!html.contains("<link"));
        assert!(!html.contains("href=\"http"));
        assert_all_balanced(
            &html,
            &[
                "html", "head", "body", "title", "style", "main", "h1", "h2", "h3", "p", "ul",
                "li", "pre", "code", "table", "thead", "tbody", "tr", "th", "td", "strong",
                "blockquote",
            ],
        );
    }

    #[test]
    fn guide_html_empty_markdown_still_a_page() {
        let html = guide_html_from("");
        assert!(html.contains("<main class=\"guide\">\n</main>"));
        assert_all_balanced(&html, &["html", "body", "main"]);
    }

    #[test]
    fn guide_html_escapes_markdown_content() {
        let html = guide_html_from("Script <script>alert(1)</script> here.\n");
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }
}
