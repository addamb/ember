// 60_parser_v1.em — Session 1 of parser-in-Ember.
//
// Goal for this session: parse arithmetic expressions into an
// EExpr tree, honoring precedence, and pretty-print the tree.
//
// Scope:
//   Lexer: copied from 50_lexer.em verbatim (no module system).
//   Parser: parse_atom + parse_mul + parse_add.
//   AST:    EInt(Int), EBinOp(String, EExpr, EExpr). More variants
//           arrive in Session 2.
//   Test:   "1 + 2 * 3" → (1 + (2 * 3))
//           "2 * 3 + 4" → ((2 * 3) + 4)
//
// Design doc: stage0/parser_in_ember_design.md.


// ═══ Lexer (from 50_lexer.em) ═════════════════════════════

type Token {
    case TKeyword(String)
    case TIdent(String)
    case TInt(Int)
    case TStr(String)
    case TPunct(String)
    case TEof
}

type TokenList {
    case TNil
    case TCons(Token, TokenList)
}

type LexOne = {
    token: Token,
    next:  Int,
}

fn is_keyword(s: String) -> Bool {
    s == "fn" || s == "let" || s == "var" || s == "if" || s == "else"
        || s == "match" || s == "type" || s == "case" || s == "inout"
        || s == "return" || s == "true" || s == "false"
}

fn is_two_char_punct(two: String) -> Bool {
    two == "->" || two == "=>" || two == "==" || two == "!="
        || two == "&&" || two == "||" || two == "<=" || two == ">="
}

fn skip_line_comment(src: String, pos: Int) -> Int {
    if pos >= str_len(src) {
        pos
    } else if str_at(src, pos) == "\n" {
        pos + 1
    } else {
        skip_line_comment(src, pos + 1)
    }
}

fn skip_ws(src: String, pos: Int) -> Int {
    if pos >= str_len(src) {
        pos
    } else {
        let c = str_at(src, pos)
        if is_space(c) {
            skip_ws(src, pos + 1)
        } else if c == "/" && pos + 1 < str_len(src) && str_at(src, pos + 1) == "/" {
            skip_ws(src, skip_line_comment(src, pos + 2))
        } else {
            pos
        }
    }
}

fn read_ident_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) {
        pos
    } else if is_alnum(str_at(src, pos)) {
        read_ident_end(src, pos + 1)
    } else {
        pos
    }
}

fn read_digits_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) {
        pos
    } else if is_digit(str_at(src, pos)) {
        read_digits_end(src, pos + 1)
    } else {
        pos
    }
}

fn read_str_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) {
        pos
    } else if str_at(src, pos) == "\"" {
        pos
    } else {
        read_str_end(src, pos + 1)
    }
}

fn lex_one(src: String, pos: Int) -> LexOne {
    let c = str_at(src, pos)
    if is_alpha(c) {
        let end = read_ident_end(src, pos + 1)
        let word = str_sub(src, pos, end)
        if is_keyword(word) {
            LexOne(token: Token::TKeyword(word), next: end)
        } else {
            LexOne(token: Token::TIdent(word), next: end)
        }
    } else if is_digit(c) {
        let end = read_digits_end(src, pos + 1)
        let num = str_sub(src, pos, end)
        LexOne(token: Token::TInt(str_to_int(num)), next: end)
    } else if c == "\"" {
        let end = read_str_end(src, pos + 1)
        let body = str_sub(src, pos + 1, end)
        LexOne(token: Token::TStr(body), next: end + 1)
    } else if pos + 1 < str_len(src) && is_two_char_punct(str_sub(src, pos, pos + 2)) {
        LexOne(token: Token::TPunct(str_sub(src, pos, pos + 2)), next: pos + 2)
    } else {
        LexOne(token: Token::TPunct(c), next: pos + 1)
    }
}

fn lex(src: String, pos: Int) -> TokenList {
    let p = skip_ws(src, pos)
    if p >= str_len(src) {
        TokenList::TCons(Token::TEof, TokenList::TNil)
    } else {
        let r = lex_one(src, p)
        TokenList::TCons(r.token, lex(src, r.next))
    }
}


// ═══ AST ══════════════════════════════════════════════════

type EExpr {
    case EInt(Int)
    case EBinOp(String, EExpr, EExpr)
}


// ═══ Parser ═══════════════════════════════════════════════

// A ParseExpr is either (value, remaining-tokens) or an error.
type ParseExpr {
    case POk(EExpr, TokenList)
    case PErr(String)
}

// parse_atom :: TokenList -> ParseExpr
// Atomic expressions. Session 1 scope: Int literals only.
fn parse_atom(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TNil => ParseExpr::PErr("unexpected end of input in atom"),
        .TCons(t, rest) => match t {
            .TInt(n) => ParseExpr::POk(EExpr::EInt(n), rest),
            _        => ParseExpr::PErr("expected integer literal"),
        },
    }
}

// parse_mul :: TokenList -> ParseExpr
// atom ( ( '*' | '/' ) atom )*     — left-associative.
fn parse_mul(tokens: TokenList) -> ParseExpr {
    match parse_atom(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_mul_rest(lhs, rest),
    }
}

fn parse_mul_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TNil => ParseExpr::POk(lhs, tokens),
        .TCons(t, rest) => match t {
            .TPunct("*") => match parse_atom(rest) {
                .PErr(m)       => ParseExpr::PErr(m),
                .POk(rhs, after) =>
                    parse_mul_rest(EExpr::EBinOp("*", lhs, rhs), after),
            },
            .TPunct("/") => match parse_atom(rest) {
                .PErr(m)       => ParseExpr::PErr(m),
                .POk(rhs, after) =>
                    parse_mul_rest(EExpr::EBinOp("/", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
    }
}

// parse_add :: TokenList -> ParseExpr
// mul ( ( '+' | '-' ) mul )*       — left-associative.
fn parse_add(tokens: TokenList) -> ParseExpr {
    match parse_mul(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_add_rest(lhs, rest),
    }
}

fn parse_add_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TNil => ParseExpr::POk(lhs, tokens),
        .TCons(t, rest) => match t {
            .TPunct("+") => match parse_mul(rest) {
                .PErr(m)       => ParseExpr::PErr(m),
                .POk(rhs, after) =>
                    parse_add_rest(EExpr::EBinOp("+", lhs, rhs), after),
            },
            .TPunct("-") => match parse_mul(rest) {
                .PErr(m)       => ParseExpr::PErr(m),
                .POk(rhs, after) =>
                    parse_add_rest(EExpr::EBinOp("-", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
    }
}

// parse_expr is just parse_add for Session 1; in Session 2 it
// grows to include comparisons, logical ops, etc.
fn parse_expr(tokens: TokenList) -> ParseExpr {
    parse_add(tokens)
}


// ═══ Pretty-printer ═══════════════════════════════════════

fn show_expr(e: EExpr) -> String {
    match e {
        .EInt(n) => int_to_str(n),
        .EBinOp(op, l, r) =>
            "(" + show_expr(l) + " " + op + " " + show_expr(r) + ")",
    }
}


// ═══ Driver ═══════════════════════════════════════════════

fn parse_and_show(src: String) -> String {
    let tokens = lex(src, 0)
    match parse_expr(tokens) {
        .POk(e, _)  => show_expr(e),
        .PErr(msg)  => "ERROR: " + msg,
    }
}

fn main() {
    println("input: 1 + 2 * 3")
    println("AST:   " + parse_and_show("1 + 2 * 3"))

    println("input: 2 * 3 + 4")
    println("AST:   " + parse_and_show("2 * 3 + 4"))

    println("input: 10 - 3 - 2")
    println("AST:   " + parse_and_show("10 - 3 - 2"))

    println("input: 2 + 3 * 4 + 5")
    println("AST:   " + parse_and_show("2 + 3 * 4 + 5"))

    println("input: 42")
    println("AST:   " + parse_and_show("42"))
}
