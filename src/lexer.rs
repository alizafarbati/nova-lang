//! Nova lexer — converts source text into a token stream with line numbers.

/// One segment of an interpolated string literal.
#[derive(Debug, Clone, PartialEq)]
pub enum InterpSeg {
    Lit(String),
    Expr(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    /// Interpolated string: alternating literal text and expression source.
    Interp(Vec<InterpSeg>),
    Ident(String),
    /// `'name` - a loop label (Nova has no char literals).
    Label(String),
    // keywords
    Let,
    /// `const` - like `let`, but the name may never be reassigned.
    Const,
    Fn,
    If,
    Else,
    Elif,
    Loop,
    While,
    For,
    In,
    Return,
    Break,
    Continue,
    True,
    False,
    Nil,
    Match,
    Import,
    Throw,
    Try,
    Catch,
    Struct,
    // punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    /// Field access `expr.field` (desugared to an index by the parser).
    Dot,
    DotDot,
    /// Inclusive range `..=`
    DotDotEq,
    // operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    /// `=>` in match arms.
    FatArrow,
    /// `->` in a function return type annotation (`fn f() -> int`).
    Arrow,
    EqEq,
    Bang,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    /// Single `|`: bitwise or in expressions, pattern separator in matches.
    Pipe,
    /// `|>` pipe operator (`x |> f(a)` desugars to `f(x, a)`).
    PipeArrow,
    /// Single `&`: bitwise and.
    Amp,
    /// `^`: bitwise xor.
    Caret,
    /// `~`: bitwise not (unary).
    Tilde,
    /// `<<`: shift left.
    Shl,
    /// `>>`: shift right.
    Shr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    StarStar,
    /// Power-assign `**=`
    StarStarEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    Question,
    /// `??` null coalescing.
    QuestionQuestion,
    /// `?.` optional chaining.
    QuestionDot,
    Do,
    Finally,
    Colon,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub kind: Tok,
    pub line: usize,
    /// 1-based column (in Unicode scalar values) where this token starts.
    pub col: usize,
}

pub fn lex(src: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut line_start = 0usize;
    let mut out: Vec<Token> = Vec::new();
    // skip UTF-8 BOM if present (Windows editors / PowerShell often add one)
    if n > 0 && chars[0] == '\u{feff}' {
        i = 1;
    }

    while i < n {
        let c = chars[i];

        if c == '\n' {
            line += 1;
            i += 1;
            line_start = i;
            continue;
        }
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }

        // line comment
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            i += 2;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // block comment
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            let start_line = line;
            i += 2;
            let mut closed = false;
            while i < n {
                if chars[i] == '\n' {
                    line += 1;
                    line_start = i + 1;
                }
                if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(format!("line {}: unterminated block comment", start_line));
            }
            continue;
        }

        // raw string literal: r"..." keeps backslashes literal
        if c == 'r' && i + 1 < n && chars[i + 1] == '"' {
            let start_line = line;
            let start_col = i - line_start + 1;
            i += 2;
            let mut cur = String::new();
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    return Err(format!("line {}: unterminated raw string literal", start_line));
                }
                cur.push(ch);
                i += 1;
            }
            if !closed {
                return Err(format!("line {}: unterminated raw string literal", start_line));
            }
            out.push(Token {
                kind: Tok::Str(cur),
                line,
                col: start_col,
            });
            continue;
        }

        // string literal; f"a {expr} b" is an interpolated (f-)string, plain
        // "..." strings keep braces literal. \{ \} escape literal braces.
        if c == '"' || (c == 'f' && i + 1 < n && chars[i + 1] == '"') {
            let start_col = i - line_start + 1;
            let interp_enabled = c == 'f';
            if interp_enabled {
                i += 1; // skip the 'f' prefix; chars[i] is now '"'
            }
            let start_line = line;
            i += 1;
            let mut cur = String::new();
            let mut parts: Vec<InterpSeg> = Vec::new();
            let mut has_expr = false;
            let mut closed = false;
            while i < n {
                let ch = chars[i];
                if ch == '"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    return Err(format!("line {}: unterminated string literal", start_line));
                }
                if ch == '\\' {
                    i += 1;
                    if i >= n {
                        return Err(format!("line {}: unterminated string literal", start_line));
                    }
                    let e = chars[i];
                    cur.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        '\\' => '\\',
                        '"' => '"',
                        '0' => '\0',
                        '\'' => '\'',
                        '{' => '{',
                        '}' => '}',
                        'x' => {
                            if i + 2 >= n {
                                return Err(format!("line {}: incomplete '\\x' escape", line));
                            }
                            let h1 = chars[i + 1];
                            let h2 = chars[i + 2];
                            let mut hs = String::with_capacity(2);
                            hs.push(h1);
                            hs.push(h2);
                            let code = u32::from_str_radix(&hs, 16)
                                .map_err(|_| format!("line {}: invalid '\\x{}' escape", line, hs))?;
                            i += 2;
                            char::from_u32(code).ok_or_else(|| {
                                format!("line {}: invalid '\\x{}' escape", line, hs)
                            })?
                        }
                        'u' => {
                            if i + 1 >= n || chars[i + 1] != '{' {
                                return Err(format!("line {}: expected '{{' after '\\u'", line));
                            }
                            i += 2;
                            let mut hs = String::new();
                            while i < n && chars[i] != '}' {
                                hs.push(chars[i]);
                                i += 1;
                            }
                            if i >= n || chars[i] != '}' || hs.is_empty() || hs.len() > 6 {
                                return Err(format!("line {}: invalid '\\u{{{}}}' escape", line, hs));
                            }
                            let code = u32::from_str_radix(&hs, 16)
                                .map_err(|_| format!("line {}: invalid '\\u{{{}}}' escape", line, hs))?;
                            char::from_u32(code).ok_or_else(|| {
                                format!("line {}: invalid Unicode scalar '\\u{{{}}}'", line, hs)
                            })?
                        }
                        other => {
                            return Err(format!("line {}: unknown escape '\\{}'", line, other));
                        }
                    });
                    i += 1;
                    continue;
                }
                if ch == '{' && interp_enabled {
                    if !cur.is_empty() {
                        parts.push(InterpSeg::Lit(std::mem::take(&mut cur)));
                    }
                    i += 1;
                    #[derive(Clone, Copy, PartialEq, Eq)]
                    enum InterpStr {
                        None,
                        Plain,
                        Escaped,
                    }
                    let mut depth = 1usize;
                    let mut src = String::new();
                    let mut str_state = InterpStr::None;
                    while i < n && depth > 0 {
                        let cch = chars[i];
                        if cch == '\n' {
                            return Err(format!("line {}: unterminated string literal", start_line));
                        }
                        match str_state {
                            InterpStr::Plain => {
                                if cch == '\\' && i + 1 < n {
                                    src.push(cch);
                                    src.push(chars[i + 1]);
                                    i += 2;
                                    continue;
                                }
                                if cch == '"' {
                                    str_state = InterpStr::None;
                                }
                                src.push(cch);
                                i += 1;
                            }
                            InterpStr::Escaped => {
                                if cch == '\\'
                                    && i + 2 < n
                                    && chars[i + 1] == '\\'
                                    && chars[i + 2] == '"'
                                {
                                    src.push_str("\\\"");
                                    i += 3;
                                    continue;
                                }
                                if cch == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                    str_state = InterpStr::None;
                                    src.push('"');
                                    i += 2;
                                    continue;
                                }
                                if cch == '\\' && i + 1 < n {
                                    src.push(cch);
                                    src.push(chars[i + 1]);
                                    i += 2;
                                    continue;
                                }
                                if cch == '"' {
                                    return Err(format!(
                                        "line {}: unterminated interpolation",
                                        start_line
                                    ));
                                }
                                src.push(cch);
                                i += 1;
                            }
                            InterpStr::None => {
                                if cch == '\\' && i + 1 < n && chars[i + 1] == '"' {
                                    str_state = InterpStr::Escaped;
                                    src.push('"');
                                    i += 2;
                                    continue;
                                }
                                match cch {
                                    '"' => {
                                        str_state = InterpStr::Plain;
                                        src.push(cch);
                                        i += 1;
                                    }
                                    '{' => {
                                        depth += 1;
                                        src.push(cch);
                                        i += 1;
                                    }
                                    '}' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            i += 1;
                                            break;
                                        }
                                        src.push(cch);
                                        i += 1;
                                    }
                                    _ => {
                                        src.push(cch);
                                        i += 1;
                                    }
                                }
                            }
                        }
                    }
                    if depth != 0 {
                        return Err(format!("line {}: unterminated interpolation", start_line));
                    }
                    if src.trim().is_empty() {
                        return Err(format!("line {}: empty interpolation '{{}}'", start_line));
                    }
                    parts.push(InterpSeg::Expr(src));
                    has_expr = true;
                    continue;
                }
                cur.push(ch);
                i += 1;
            }
            if !closed {
                return Err(format!(
                    "line {}: unterminated string literal",
                    start_line
                ));
            }
            if has_expr {
                if !cur.is_empty() {
                    parts.push(InterpSeg::Lit(cur));
                }
                out.push(Token {
                    kind: Tok::Interp(parts),
                    line,
                    col: start_col,
                });
            } else {
                out.push(Token {
                    kind: Tok::Str(cur),
                    line,
                    col: start_col,
                });
            }
            continue;
        }

        // number literal (decimal, 0x hex, 0b binary, 0o octal, with `_` separators)
        if c.is_ascii_digit() {
            if c == '0' && i + 1 < n && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                let prefix = chars[i + 1];
                let (radix, label, valid): (u32, &str, fn(char) -> bool) = match prefix {
                    'x' | 'X' => (16, "hex", |ch: char| ch.is_ascii_hexdigit()),
                    'b' | 'B' => (2, "binary", |ch: char| ch == '0' || ch == '1'),
                    _ => (8, "octal", |ch: char| ('0'..='7').contains(&ch)),
                };
                let start = i;
                i += 2;
                let mut digits = String::new();
                while i < n && (valid(chars[i]) || chars[i] == '_') {
                    if chars[i] != '_' {
                        digits.push(chars[i]);
                    }
                    i += 1;
                }
                if i < n && chars[i].is_ascii_alphanumeric() {
                    let bad = chars[i];
                    return Err(format!(
                        "line {}: invalid digit '{}' in {} literal",
                        line, bad, label
                    ));
                }
                if digits.is_empty() || chars[i - 1] == '_' {
                    let raw: String = chars[start..i].iter().collect();
                    return Err(format!("line {}: invalid {} literal '{}'", line, label, raw));
                }
                let u = u64::from_str_radix(&digits, radix).map_err(|_| {
                    let raw: String = chars[start..i].iter().collect();
                    format!("line {}: invalid {} literal '{}'", line, label, raw)
                })?;
                out.push(Token {
                    kind: Tok::Int(u as i64),
                    line,
                    col: start - line_start + 1,
                });
                continue;
            }
            let start = i;
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                i += 1;
            }
            if chars[i - 1] == '_' {
                let raw: String = chars[start..i].iter().collect();
                return Err(format!("line {}: invalid integer '{}'", line, raw));
            }
            let mut is_float = false;
            if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                is_float = true;
                i += 1;
                while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    i += 1;
                }
                if chars[i - 1] == '_' {
                    let raw: String = chars[start..i].iter().collect();
                    return Err(format!("line {}: invalid float '{}'", line, raw));
                }
            }
            // Exponent part: `1e3`, `2.5E-2`, `1e+6`. Only consumed when `e`/`E`
            // is followed by an optional sign and at least one digit; otherwise
            // the `e` is left alone (so `1e` still lexes as `1` then `e`).
            if i < n && (chars[i] == 'e' || chars[i] == 'E') {
                let mut j = i + 1;
                if j < n && (chars[j] == '+' || chars[j] == '-') {
                    j += 1;
                }
                if j < n && chars[j].is_ascii_digit() {
                    is_float = true;
                    i = j;
                    while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        i += 1;
                    }
                    if chars[i - 1] == '_' {
                        let raw: String = chars[start..i].iter().collect();
                        return Err(format!("line {}: invalid float '{}'", line, raw));
                    }
                }
            }
            let text: String = chars[start..i].iter().filter(|&&ch| ch != '_').collect();
            if is_float {
                let f: f64 = text
                    .parse()
                    .map_err(|_| format!("line {}: invalid float '{}'", line, text))?;
                out.push(Token {
                    kind: Tok::Float(f),
                    line,
                    col: start - line_start + 1,
                });
            } else {
                let v: i64 = text
                    .parse()
                    .map_err(|_| format!("line {}: invalid integer '{}'", line, text))?;
                out.push(Token {
                    kind: Tok::Int(v),
                    line,
                    col: start - line_start + 1,
                });
            }
            continue;
        }

        // identifier / keyword
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            let kind = match text.as_str() {
                "let" => Tok::Let,
                "const" => Tok::Const,
                "fn" => Tok::Fn,
                "if" => Tok::If,
                "else" => Tok::Else,
                "elif" => Tok::Elif,
                "while" => Tok::While,
                "do" => Tok::Do,
                "loop" => Tok::Loop,
                "for" => Tok::For,
                "in" => Tok::In,
                "return" => Tok::Return,
                "break" => Tok::Break,
                "continue" => Tok::Continue,
                "true" => Tok::True,
                "false" => Tok::False,
                "nil" => Tok::Nil,
                "match" => Tok::Match,
                "import" => Tok::Import,
                "throw" => Tok::Throw,
                "try" => Tok::Try,
                "catch" => Tok::Catch,
                "finally" => Tok::Finally,
                "struct" => Tok::Struct,
                "and" => Tok::AndAnd,
                "or" => Tok::OrOr,
                "not" => Tok::Bang,
                _ => Tok::Ident(text),
            };
            out.push(Token {
                kind,
                line,
                col: start - line_start + 1,
            });
            continue;
        }

        // operators & punctuation
        let two = if i + 1 < n { Some(chars[i + 1]) } else { None };
        let three = if i + 2 < n { Some(chars[i + 2]) } else { None };
        let (kind, len) = match c {
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            '{' => (Tok::LBrace, 1),
            '}' => (Tok::RBrace, 1),
            '[' => (Tok::LBracket, 1),
            ']' => (Tok::RBracket, 1),
            ',' => (Tok::Comma, 1),
            ';' => (Tok::Semi, 1),
            '?' => {
                if two == Some('?') {
                    (Tok::QuestionQuestion, 2)
                } else if two == Some('.') {
                    (Tok::QuestionDot, 2)
                } else {
                    (Tok::Question, 1)
                }
            }
            ':' => (Tok::Colon, 1),
            '.' => {
                if two == Some('.') {
                    if three == Some('=') {
                        (Tok::DotDotEq, 3)
                    } else {
                        (Tok::DotDot, 2)
                    }
                } else {
                    (Tok::Dot, 1)
                }
            }
            '+' => {
                if two == Some('=') {
                    (Tok::PlusEq, 2)
                } else {
                    (Tok::Plus, 1)
                }
            }
            '-' => {
                if two == Some('>') {
                    (Tok::Arrow, 2)
                } else if two == Some('=') {
                    (Tok::MinusEq, 2)
                } else {
                    (Tok::Minus, 1)
                }
            }
            '*' => {
                if two == Some('*') && three == Some('=') {
                    (Tok::StarStarEq, 3)
                } else if two == Some('*') {
                    (Tok::StarStar, 2)
                } else if two == Some('=') {
                    (Tok::StarEq, 2)
                } else {
                    (Tok::Star, 1)
                }
            }
            '/' => {
                if two == Some('=') {
                    (Tok::SlashEq, 2)
                } else {
                    (Tok::Slash, 1)
                }
            }
            '%' => {
                if two == Some('=') {
                    (Tok::PercentEq, 2)
                } else {
                    (Tok::Percent, 1)
                }
            }
            '=' => {
                if two == Some('>') {
                    (Tok::FatArrow, 2)
                } else if two == Some('=') {
                    (Tok::EqEq, 2)
                } else {
                    (Tok::Eq, 1)
                }
            }
            '!' => {
                if two == Some('=') {
                    (Tok::BangEq, 2)
                } else {
                    (Tok::Bang, 1)
                }
            }
            '<' => {
                if two == Some('<') && three == Some('=') {
                    (Tok::ShlEq, 3)
                } else if two == Some('<') {
                    (Tok::Shl, 2)
                } else if two == Some('=') {
                    (Tok::Le, 2)
                } else {
                    (Tok::Lt, 1)
                }
            }
            '>' => {
                if two == Some('>') && three == Some('=') {
                    (Tok::ShrEq, 3)
                } else if two == Some('>') {
                    (Tok::Shr, 2)
                } else if two == Some('=') {
                    (Tok::Ge, 2)
                } else {
                    (Tok::Gt, 1)
                }
            }
            '&' => {
                if two == Some('&') {
                    (Tok::AndAnd, 2)
                } else if two == Some('=') {
                    (Tok::AmpEq, 2)
                } else {
                    (Tok::Amp, 1)
                }
            }
            '|' => {
                if two == Some('|') {
                    (Tok::OrOr, 2)
                } else if two == Some('=') {
                    (Tok::PipeEq, 2)
                } else if two == Some('>') {
                    (Tok::PipeArrow, 2)
                } else {
                    (Tok::Pipe, 1)
                }
            }
            '^' => {
                if two == Some('=') {
                    (Tok::CaretEq, 2)
                } else {
                    (Tok::Caret, 1)
                }
            }
            '~' => (Tok::Tilde, 1),
            '\'' => {
                // `'label` - Nova has no char literals, so `'` only starts a
                // loop label.
                if i + 1 < n && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_') {
                    let start = i + 1;
                    let mut j = start;
                    while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                        j += 1;
                    }
                    let name: String = chars[start..j].iter().collect();
                    (Tok::Label(name), j - i)
                } else {
                    return Err(format!("line {}: unexpected character '\\''", line));
                }
            }
            other => {
                return Err(format!("line {}: unexpected character '{}'", line, other));
            }
        };
        out.push(Token {
            kind,
            line,
            col: i - line_start + 1,
        });
        i += len;
    }

    out.push(Token {
        kind: Tok::Eof,
        line,
        col: i - line_start + 1,
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fstring_escaped_quotes_inside_interpolation() {
        let toks = lex(r#"let s = f"{x ?? \"no\"}";"#).unwrap();
        let interp = toks
            .iter()
            .find_map(|t| match &t.kind {
                Tok::Interp(segs) => Some(segs),
                _ => None,
            })
            .expect("interp token");
        assert_eq!(interp, &vec![InterpSeg::Expr("x ?? \"no\"".to_string())]);

        let toks2 = lex(r#"let s = f"{x ?? \"a}b\"}";"#).unwrap();
        let interp2 = toks2
            .iter()
            .find_map(|t| match &t.kind {
                Tok::Interp(segs) => Some(segs),
                _ => None,
            })
            .expect("interp token");
        assert_eq!(interp2, &vec![InterpSeg::Expr("x ?? \"a}b\"".to_string())]);

        let toks3 = lex(r#"let s = f"{x ?? \"a\\"b\"}";"#).unwrap();
        let interp3 = toks3
            .iter()
            .find_map(|t| match &t.kind {
                Tok::Interp(segs) => Some(segs),
                _ => None,
            })
            .expect("interp token");
        assert_eq!(interp3, &vec![InterpSeg::Expr("x ?? \"a\\\"b\"".to_string())]);

        let err = lex(r#"let s = f"{x ?? \"no"}";"#).unwrap_err();
        assert!(err.contains("unterminated interpolation"), "got: {}", err);
    }
}
