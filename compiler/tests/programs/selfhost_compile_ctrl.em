// selfhost_compile_ctrl.em — Phase 7 m7b.
//
// Extends m7's minimal parser→emitter integration with three
// building blocks that turn arithmetic into programs:
//
//   - `let NAME = EXPR` bindings (chained in sequence).
//   - `if COND { THEN } else { ELSE }` branching.
//   - Identifiers + comparison operators (`< > ==`).
//
// Example source compiled here:
//
//     let x = 3
//     let y = 4
//     if x < y { x + y } else { x - y }
//
// → 7.
//
// A Dict<String, Int> holds the symbol table (name → local slot).
// `let` allocates the next slot, emits STORE_LOCAL, then continues
// with the extended table. The emitter doesn't yet scope names
// back out on `let` exit — fine for this flat grammar.
//
// What's still not here: fn definitions, strings, records,
// match. m7c adds fn.

// ─── Tokens ───────────────────────────────────────────────

type Token {
    case TInt(Int)
    case TIdent(String)
    case TKw(String)
    case TPunct(String)
    case TEof
}

type TokenList {
    case TNil
    case TCons(Token, TokenList)
}

fn is_space_char(c: String) -> Bool {
    c == " " || c == "\t" || c == "\n" || c == "\r"
}

fn is_digit_char(c: String) -> Bool {
    c == "0" || c == "1" || c == "2" || c == "3" || c == "4"
        || c == "5" || c == "6" || c == "7" || c == "8" || c == "9"
}

fn is_alpha_char(c: String) -> Bool {
    is_alpha(c) || c == "_"
}

fn is_alnum_char(c: String) -> Bool {
    is_alnum(c) || c == "_"
}

fn is_kw(s: String) -> Bool {
    s == "let" || s == "if" || s == "else" || s == "true" || s == "false"
}

fn skip_ws(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if is_space_char(str_at(src, pos)) { skip_ws(src, pos + 1) }
    else { pos }
}

fn digits_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if is_digit_char(str_at(src, pos)) { digits_end(src, pos + 1) }
    else { pos }
}

fn ident_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if is_alnum_char(str_at(src, pos)) { ident_end(src, pos + 1) }
    else { pos }
}

fn parse_digits(src: String, start: Int, end: Int, acc: Int) -> Int {
    if start >= end { acc }
    else {
        let d: Int = str_to_int(str_at(src, start))
        parse_digits(src, start + 1, end, acc * 10 + d)
    }
}

fn lex(src: String, pos: Int) -> TokenList {
    let p: Int = skip_ws(src, pos)
    if p >= str_len(src) {
        TokenList::TCons(Token::TEof, TokenList::TNil)
    } else {
        let c: String = str_at(src, p)
        if is_digit_char(c) {
            let e: Int = digits_end(src, p)
            let n: Int = parse_digits(src, p, e, 0)
            TokenList::TCons(Token::TInt(n), lex(src, e))
        } else if is_alpha_char(c) {
            let e: Int = ident_end(src, p)
            let word: String = str_substr(src, p, e - p)
            if is_kw(word) {
                TokenList::TCons(Token::TKw(word), lex(src, e))
            } else {
                TokenList::TCons(Token::TIdent(word), lex(src, e))
            }
        } else if c == "=" && p + 1 < str_len(src) && str_at(src, p + 1) == "=" {
            TokenList::TCons(Token::TPunct("=="), lex(src, p + 2))
        } else if c == "+" || c == "-" || c == "*" || c == "/"
               || c == "(" || c == ")" || c == "{" || c == "}"
               || c == "<" || c == ">" || c == "=" {
            TokenList::TCons(Token::TPunct(c), lex(src, p + 1))
        } else {
            lex(src, p + 1)
        }
    }
}

// ─── AST ──────────────────────────────────────────────────

type EExpr {
    case EInt(Int)
    case EVar(String)
    case EBin(String, EExpr, EExpr)
    case EIf(EExpr, EExpr, EExpr)
    case ELet(String, EExpr, EExpr)
}

type Parsed {
    case POk(EExpr, TokenList)
    case PErr(String)
}

// ─── Parser ──────────────────────────────────────────────
//
// Top-level grammar for this milestone:
//
//   program     := let_block
//   let_block   := "let" IDENT "=" add_expr let_block
//                | if_expr
//   if_expr     := "if" compare "{" let_block "}" "else" "{" let_block "}"
//                | compare
//   compare     := add ("<" add | ">" add | "==" add)?
//   add         := mul (("+"|"-") mul)*
//   mul         := atom (("*"|"/") atom)*
//   atom        := INT | IDENT | "(" add ")"

fn parse_top(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TKw("let") => match rest {
                .TCons(tn, rest2) => match tn {
                    .TIdent(name) => match rest2 {
                        .TCons(teq, rest3) => match teq {
                            .TPunct("=") => match parse_if(rest3) {
                                .PErr(m)        => Parsed::PErr(m),
                                .POk(v, rest4)  => match parse_top(rest4) {
                                    .PErr(m)        => Parsed::PErr(m),
                                    .POk(body, rest5) => Parsed::POk(
                                        EExpr::ELet(name, v, body), rest5),
                                },
                            },
                            _ => Parsed::PErr("let: expected '='"),
                        },
                        _ => Parsed::PErr("let: EOF after name"),
                    },
                    _ => Parsed::PErr("let: expected ident"),
                },
                _ => Parsed::PErr("let: EOF after keyword"),
            },
            _ => parse_if(tokens),
        },
        _ => Parsed::PErr("empty input"),
    }
}

fn parse_if(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TKw("if") => match parse_compare(rest) {
                .PErr(m)       => Parsed::PErr(m),
                .POk(c, rest2) => match rest2 {
                    .TCons(tlb, rest3) => match tlb {
                        .TPunct("{") => match parse_top(rest3) {
                            .PErr(m)        => Parsed::PErr(m),
                            .POk(th, rest4) => match rest4 {
                                .TCons(trb, rest5) => match trb {
                                    .TPunct("}") => match rest5 {
                                        .TCons(tel, rest6) => match tel {
                                            .TKw("else") => match rest6 {
                                                .TCons(tlb2, rest7) => match tlb2 {
                                                    .TPunct("{") => match parse_top(rest7) {
                                                        .PErr(m)         => Parsed::PErr(m),
                                                        .POk(el, rest8)  => match rest8 {
                                                            .TCons(trb2, rest9) => match trb2 {
                                                                .TPunct("}") => Parsed::POk(
                                                                    EExpr::EIf(c, th, el), rest9),
                                                                _ => Parsed::PErr("if: expected '}' after else"),
                                                            },
                                                            _ => Parsed::PErr("if: EOF after else body"),
                                                        },
                                                    },
                                                    _ => Parsed::PErr("if: expected '{' after else"),
                                                },
                                                _ => Parsed::PErr("if: EOF after else"),
                                            },
                                            _ => Parsed::PErr("if: expected 'else'"),
                                        },
                                        _ => Parsed::PErr("if: EOF after then body"),
                                    },
                                    _ => Parsed::PErr("if: expected '}' after then"),
                                },
                                _ => Parsed::PErr("if: EOF inside then"),
                            },
                        },
                        _ => Parsed::PErr("if: expected '{'"),
                    },
                    _ => Parsed::PErr("if: EOF after cond"),
                },
            },
            _ => parse_compare(tokens),
        },
        _ => parse_compare(tokens),
    }
}

fn parse_compare(tokens: TokenList) -> Parsed {
    match parse_add(tokens) {
        .PErr(m)        => Parsed::PErr(m),
        .POk(lhs, rest) => match rest {
            .TCons(t, rest2) => match t {
                .TPunct("<") => match parse_add(rest2) {
                    .PErr(m)         => Parsed::PErr(m),
                    .POk(rhs, rest3) => Parsed::POk(
                        EExpr::EBin("<", lhs, rhs), rest3),
                },
                .TPunct(">") => match parse_add(rest2) {
                    .PErr(m)         => Parsed::PErr(m),
                    .POk(rhs, rest3) => Parsed::POk(
                        EExpr::EBin(">", lhs, rhs), rest3),
                },
                .TPunct("==") => match parse_add(rest2) {
                    .PErr(m)         => Parsed::PErr(m),
                    .POk(rhs, rest3) => Parsed::POk(
                        EExpr::EBin("==", lhs, rhs), rest3),
                },
                _ => Parsed::POk(lhs, rest),
            },
            _ => Parsed::POk(lhs, rest),
        },
    }
}

fn parse_add(tokens: TokenList) -> Parsed {
    match parse_mul(tokens) {
        .PErr(m)        => Parsed::PErr(m),
        .POk(lhs, rest) => parse_add_rest(lhs, rest),
    }
}

fn parse_add_rest(lhs: EExpr, tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("+") => match parse_mul(rest) {
                .PErr(m)          => Parsed::PErr(m),
                .POk(rhs, rest2)  => parse_add_rest(
                    EExpr::EBin("+", lhs, rhs), rest2),
            },
            .TPunct("-") => match parse_mul(rest) {
                .PErr(m)          => Parsed::PErr(m),
                .POk(rhs, rest2)  => parse_add_rest(
                    EExpr::EBin("-", lhs, rhs), rest2),
            },
            _ => Parsed::POk(lhs, tokens),
        },
        _ => Parsed::POk(lhs, tokens),
    }
}

fn parse_mul(tokens: TokenList) -> Parsed {
    match parse_atom(tokens) {
        .PErr(m)        => Parsed::PErr(m),
        .POk(lhs, rest) => parse_mul_rest(lhs, rest),
    }
}

fn parse_mul_rest(lhs: EExpr, tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("*") => match parse_atom(rest) {
                .PErr(m)          => Parsed::PErr(m),
                .POk(rhs, rest2)  => parse_mul_rest(
                    EExpr::EBin("*", lhs, rhs), rest2),
            },
            .TPunct("/") => match parse_atom(rest) {
                .PErr(m)          => Parsed::PErr(m),
                .POk(rhs, rest2)  => parse_mul_rest(
                    EExpr::EBin("/", lhs, rhs), rest2),
            },
            _ => Parsed::POk(lhs, tokens),
        },
        _ => Parsed::POk(lhs, tokens),
    }
}

fn parse_atom(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TInt(n)       => Parsed::POk(EExpr::EInt(n), rest),
            .TIdent(name)  => Parsed::POk(EExpr::EVar(name), rest),
            .TPunct("(")   => match parse_add(rest) {
                .PErr(m)       => Parsed::PErr(m),
                .POk(e, rest2) => match rest2 {
                    .TCons(trb, rest3) => match trb {
                        .TPunct(")") => Parsed::POk(e, rest3),
                        _            => Parsed::PErr("expected ')'"),
                    },
                    _ => Parsed::PErr("EOF inside parens"),
                },
            },
            _ => Parsed::PErr("expected int/ident/("),
        },
        _ => Parsed::PErr("unexpected end"),
    }
}

// ─── Emitter ─────────────────────────────────────────────
//
// Symbol table: Dict<String, Int> mapping name → local slot.
// `next_slot` via a separate Int threaded alongside. Using two
// vars instead of a tuple since we don't have tuples in the
// stdlib yet.

fn op_for(sym: String) -> Int {
    if sym == "+"  { 4 }
    else if sym == "-"  { 5 }
    else if sym == "*"  { 6 }
    else if sym == "/"  { 7 }
    else if sym == "<"  { 8 }
    else if sym == ">"  { 9 }
    else if sym == "==" { 10 }
    else { 0 }
}

fn emit_expr(code: inout Array, sym: inout Dict<String, Int>,
             next: inout Int, e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)                    // PUSH_INT
            array_push(&code, n)
        },
        .EVar(name) => {
            let slot: Int = dict_get(*sym, name)
            array_push(&code, 2)                    // LOAD_LOCAL
            array_push(&code, slot)
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &sym, &next, l)
            emit_expr(&code, &sym, &next, r)
            array_push(&code, op_for(op))
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &sym, &next, c)
            array_push(&code, 18)                   // JMP_IF_FALSE
            let patch_else: Int = array_len(*code)
            array_push(&code, 0)
            emit_expr(&code, &sym, &next, t)
            array_push(&code, 17)                   // JMP
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &sym, &next, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(name, v, body) => {
            emit_expr(&code, &sym, &next, v)
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)                    // STORE_LOCAL
            array_push(&code, slot)
            dict_insert(&sym, name, slot)
            emit_expr(&code, &sym, &next, body)
        },
    }
}

fn serialize(code: Array, n_locals: Int) -> String {
    var s: String = "0\n0\n" + int_to_str(n_locals) + "\n"
    emit_lines(&s, code, 0, array_len(code))
    s
}

fn emit_lines(s: inout String, code: Array, i: Int, n: Int) {
    if i < n {
        let x: Int = array_get_int(code, i)
        s = *s + int_to_str(x) + "\n"
        emit_lines(&s, code, i + 1, n)
    }
}

fn compile_source(source: String) -> String {
    let tokens: TokenList = lex(source, 0)
    match parse_top(tokens) {
        .POk(e, _) => {
            var code: Array = array_new(0)
            var sym: Dict<String, Int> = {}
            var next: Int = 0
            emit_expr(&code, &sym, &next, e)
            array_push(&code, 0)                    // HALT
            serialize(code, next)
        },
        .PErr(m) => {
            println_str("parse error: " + m)
            "0\n0\n0\n0\n"
        },
    }
}

fn main() -> Int {
    let src: String =
        "let x = 3 let y = 4 if x < y { x + y } else { x - y }"
    let text: String = compile_source(src)
    write_file("/tmp/emit_ctrl.embc", text)
    0
}
