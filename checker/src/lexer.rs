//! Minimal lexer for the Ember surface syntax subset the parser accepts.
//! Whitespace and line comments (`// ...`) are skipped. No strings, no floats.

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    // Keywords (core)
    Let, Var, Fn, Match, Type, Case, Inout, True, False,
    If, Else, Impl, Spawn,

    // Parse-and-ignore keywords (syntactic sugar we accept but don't check yet)
    Pub, Async, Await, Try, Throw, Throws, Actor, Import, SelfKw, For, In,

    // Type keywords (treated as distinct tokens so parse_type can peek)
    IntT, BoolT, UnitT, DictT, StringT,

    // Punctuation / operators
    LParen, RParen,
    LBrace, RBrace,
    LBracket, RBracket,
    Comma, Colon, ColonColon, Semi,
    Eq, EqEq, BangEq, FatArrow, ThinArrow,
    Amp, AmpAmp, Pipe, PipePipe,
    Dot, Lt, Gt, Leq, Geq, Underscore, Bang,
    Plus, Minus, Star, Slash, Question, QuestionDot, QuestionQuestion,

    // Values
    Ident(String),
    IntLit(i64),
    StringLit(String),

    Eof,
}

/// Per-token source line map. Built alongside `Vec<Token>` so the
/// parser can report "line N: ..." in error messages without needing
/// explicit span info on every AST node.
pub type TokenLines = Vec<u32>;

pub fn tokenize(src: &str) -> Result<(Vec<Token>, TokenLines), String> {
    struct Acc {
        tokens: Vec<Token>,
        lines: Vec<u32>,
        line: u32,
    }
    impl Acc {
        fn push(&mut self, t: Token) {
            self.tokens.push(t);
            self.lines.push(self.line);
        }
    }
    let mut acc = Acc { tokens: Vec::new(), lines: Vec::new(), line: 1 };
    let out = &mut acc;
    let bytes = src.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let c = bytes[i] as char;
        match c {
            '\n' => { out.line += 1; i += 1; }
            ' ' | '\t' | '\r' => { i += 1; }
            '/' if i + 1 < bytes.len() && bytes[i + 1] as char == '/' => {
                while i < bytes.len() && bytes[i] as char != '\n' { i += 1; }
            }
            '(' => { out.push(Token::LParen); i += 1; }
            ')' => { out.push(Token::RParen); i += 1; }
            '{' => { out.push(Token::LBrace); i += 1; }
            '}' => { out.push(Token::RBrace); i += 1; }
            '[' => { out.push(Token::LBracket); i += 1; }
            ']' => { out.push(Token::RBracket); i += 1; }
            ',' => { out.push(Token::Comma); i += 1; }
            ';' => { out.push(Token::Semi); i += 1; }
            '&' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '&' {
                    out.push(Token::AmpAmp); i += 2;
                } else {
                    out.push(Token::Amp); i += 1;
                }
            }
            '|' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '|' {
                    out.push(Token::PipePipe); i += 2;
                } else {
                    out.push(Token::Pipe); i += 1;
                }
            }
            '.' => { out.push(Token::Dot); i += 1; }
            '<' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '=' {
                    out.push(Token::Leq); i += 2;
                } else {
                    out.push(Token::Lt); i += 1;
                }
            }
            '>' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '=' {
                    out.push(Token::Geq); i += 2;
                } else {
                    out.push(Token::Gt); i += 1;
                }
            }
            '+' => { out.push(Token::Plus); i += 1; }
            '*' => { out.push(Token::Star); i += 1; }
            '/' => { out.push(Token::Slash); i += 1; }
            '?' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '.' {
                    out.push(Token::QuestionDot); i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] as char == '?' {
                    out.push(Token::QuestionQuestion); i += 2;
                } else {
                    out.push(Token::Question); i += 1;
                }
            }
            '!' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '=' {
                    out.push(Token::BangEq); i += 2;
                } else {
                    out.push(Token::Bang); i += 1;
                }
            }
            '"' => {
                // String literal with basic escapes and a stubbed \(...)
                // interpolation form. Interpolated expressions are consumed
                // (balanced parens) and replaced with a `{}` placeholder —
                // preserves parseability without actually substituting.
                i += 1;
                let mut s = String::new();
                while i < bytes.len() && bytes[i] as char != '"' {
                    let c = bytes[i] as char;
                    if c == '\\' && i + 1 < bytes.len() {
                        i += 1;
                        let esc = bytes[i] as char;
                        if esc == '(' {
                            // skip balanced parens — interpolation stub
                            i += 1;
                            let mut depth = 1;
                            while i < bytes.len() && depth > 0 {
                                match bytes[i] as char {
                                    '(' => depth += 1,
                                    ')' => depth -= 1,
                                    _ => {}
                                }
                                i += 1;
                            }
                            s.push_str("{}");
                            continue;
                        }
                        let ch = match esc {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            '"' => '"',
                            '\\' => '\\',
                            '0' => '\0',
                            other => return Err(format!("line {}: bad escape \\{}", out.line, other)),
                        };
                        s.push(ch);
                        i += 1;
                    } else {
                        if c == '\n' { out.line += 1; }
                        s.push(c);
                        i += 1;
                    }
                }
                if i >= bytes.len() {
                    return Err(format!(
                        "line {}: unterminated string literal", out.line));
                }
                i += 1; // closing "
                out.push(Token::StringLit(s));
            }
            ':' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == ':' {
                    out.push(Token::ColonColon); i += 2;
                } else {
                    out.push(Token::Colon); i += 1;
                }
            }
            '=' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '>' {
                    out.push(Token::FatArrow); i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] as char == '=' {
                    out.push(Token::EqEq); i += 2;
                } else {
                    out.push(Token::Eq); i += 1;
                }
            }
            '-' => {
                if i + 1 < bytes.len() && bytes[i + 1] as char == '>' {
                    out.push(Token::ThinArrow); i += 2;
                } else {
                    out.push(Token::Minus); i += 1;
                }
            }
            '0'..='9' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() { i += 1; }
                let n: i64 = src[start..i].parse()
                    .map_err(|_| format!("bad int literal at byte {}", start))?;
                out.push(Token::IntLit(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                {
                    i += 1;
                }
                let word = &src[start..i];
                let tok = match word {
                    "_" => Token::Underscore,
                    "let" => Token::Let,
                    "var" => Token::Var,
                    "fn" => Token::Fn,
                    "match" => Token::Match,
                    "type" => Token::Type,
                    "case" => Token::Case,
                    "inout" => Token::Inout,
                    "true" => Token::True,
                    "false" => Token::False,
                    "if" => Token::If,
                    "else" => Token::Else,
                    "impl" => Token::Impl,
                    "spawn" => Token::Spawn,
                    "pub" => Token::Pub,
                    "async" => Token::Async,
                    "await" => Token::Await,
                    "try" => Token::Try,
                    "throw" => Token::Throw,
                    "throws" => Token::Throws,
                    "actor" => Token::Actor,
                    "import" => Token::Import,
                    "self" => Token::SelfKw,
                    "for" => Token::For,
                    "in" => Token::In,
                    "Int" => Token::IntT,
                    "Bool" => Token::BoolT,
                    "Unit" => Token::UnitT,
                    "Dict" => Token::DictT,
                    "String" => Token::StringT,
                    _ => Token::Ident(word.to_string()),
                };
                out.push(tok);
            }
            _ => return Err(format!("line {}: unexpected character '{}'", out.line, c)),
        }
    }

    out.push(Token::Eof);
    Ok((acc.tokens, acc.lines))
}
