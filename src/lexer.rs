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
    Question,
    Colon,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub kind: Tok,
    pub line: usize,
}

pub fn lex(src: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut line = 1usize;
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

        // string literal; f"a {expr} b" is an interpolated (f-)string, plain
        // "..." strings keep braces literal. \{ \} escape literal braces.
        if c == '"' || (c == 'f' && i + 1 < n && chars[i + 1] == '"') {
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
                    let mut depth = 1usize;
                    let mut src = String::new();
                    let mut in_str = false;
                    while i < n && depth > 0 {
                        let cch = chars[i];
                        if cch == '\n' {
                            return Err(format!("line {}: unterminated string literal", start_line));
                        }
                        if in_str {
                            if cch == '\\' && i + 1 < n {
                                src.push(cch);
                                src.push(chars[i + 1]);
                                i += 2;
                                continue;
                            }
                            if cch == '"' {
                                in_str = false;
                            }
                            src.push(cch);
                            i += 1;
                            continue;
                        }
                        match cch {
                            '"' => {
                                in_str = true;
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
                });
            } else {
                out.push(Token {
                    kind: Tok::Str(cur),
                    line,
                });
            }
            continue;
        }

        // number literal
        if c.is_ascii_digit() {
            let start = i;
            while i < n && chars[i].is_ascii_digit() {
                i += 1;
            }
            let mut is_float = false;
            if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                is_float = true;
                i += 1;
                while i < n && chars[i].is_ascii_digit() {
                    i += 1;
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
                    while i < n && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let text: String = chars[start..i].iter().collect();
            if is_float {
                let f: f64 = text
                    .parse()
                    .map_err(|_| format!("line {}: invalid float '{}'", line, text))?;
                out.push(Token {
                    kind: Tok::Float(f),
                    line,
                });
            } else {
                let v: i64 = text
                    .parse()
                    .map_err(|_| format!("line {}: invalid integer '{}'", line, text))?;
                out.push(Token {
                    kind: Tok::Int(v),
                    line,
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
                "struct" => Tok::Struct,
                "and" => Tok::AndAnd,
                "or" => Tok::OrOr,
                "not" => Tok::Bang,
                _ => Tok::Ident(text),
            };
            out.push(Token { kind, line });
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
            '?' => (Tok::Question, 1),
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
                if two == Some('<') {
                    (Tok::Shl, 2)
                } else if two == Some('=') {
                    (Tok::Le, 2)
                } else {
                    (Tok::Lt, 1)
                }
            }
            '>' => {
                if two == Some('>') {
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
                } else {
                    (Tok::Amp, 1)
                }
            }
            '|' => {
                if two == Some('|') {
                    (Tok::OrOr, 2)
                } else {
                    (Tok::Pipe, 1)
                }
            }
            '^' => (Tok::Caret, 1),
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
        out.push(Token { kind, line });
        i += len;
    }

    out.push(Token {
        kind: Tok::Eof,
        line,
    });
    Ok(out)
}
