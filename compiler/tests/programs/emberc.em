// emberc.em — Phase 7 m7z: Ember source → bytecode, as a
// real CLI tool.
//
// Accumulates all of m7a-g into one driver. Reads a source file
// from argv[1], runs the lex → parse → emit pipeline, writes the
// resulting bytecode to argv[2]. ember-vm consumes that file.
//
// Usage:
//   emberc <input.em> <output.embc>
//   ember-vm <output.embc>
//
// Language subset handled (same as m7g):
//   - Int arithmetic + comparison + let + if + fn defs + calls.
//   - Strings with str_concat / str_eq / println builtins.
//   - Records: Name(x: v, y: v); field access p.x.
//   - Sums + match: Type::Variant(args); match e { .V(bind) => body, ... }.
//   - Closures: clos(param) body with auto-detected captures.
//
// What's still not in scope:
//   - `var` (only `let`).
//   - Type declarations (runtime doesn't need them given
//     global field/variant tables). Parser just bails on `type`.
//   - Array literals + for loops.
//   - Concurrency.
//   - Swapping in the full selfhost_parser.em (requires
//     module::Type::Variant triple-segment namespacing, deferred).

type Token {
    case TInt(Int)
    case TIdent(String)
    case TKw(String)
    case TPunct(String)
    case TStr(String)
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
    s == "let" || s == "if" || s == "else" || s == "fn"
        || s == "match" || s == "clos"
        || s == "true" || s == "false"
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

fn str_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if str_at(src, pos) == "\"" { pos }
    else { str_end(src, pos + 1) }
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
        } else if c == "\"" {
            // Read until the next `"`. No escape handling v1 —
            // the source strings in this milestone don't need
            // any.
            let e: Int = str_end(src, p + 1)
            let body: String = str_substr(src, p + 1, e - (p + 1))
            TokenList::TCons(Token::TStr(body), lex(src, e + 1))
        } else if c == "=" && p + 1 < str_len(src) && str_at(src, p + 1) == "=" {
            TokenList::TCons(Token::TPunct("=="), lex(src, p + 2))
        } else if c == "=" && p + 1 < str_len(src) && str_at(src, p + 1) == ">" {
            TokenList::TCons(Token::TPunct("=>"), lex(src, p + 2))
        } else if c == ":" && p + 1 < str_len(src) && str_at(src, p + 1) == ":" {
            TokenList::TCons(Token::TPunct("::"), lex(src, p + 2))
        } else if c == "+" || c == "-" || c == "*" || c == "/"
               || c == "(" || c == ")" || c == "{" || c == "}"
               || c == "<" || c == ">" || c == "=" || c == ","
               || c == ":" || c == "." {
            TokenList::TCons(Token::TPunct(c), lex(src, p + 1))
        } else {
            lex(src, p + 1)
        }
    }
}

// ─── AST ──────────────────────────────────────────────────

type EExpr {
    case EInt(Int)
    case EStr(String)
    case EVar(String)
    case EBin(String, EExpr, EExpr)
    case EIf(EExpr, EExpr, EExpr)
    case ELet(String, EExpr, EExpr)
    case ECall(String, EArgs)
    case ERecordLit(String, EFields)
    case EField(EExpr, String)
    case ESumCtor(String, String, EArgs)
    case EMatch(EExpr, EArms)
    case EClos(String, EExpr)                // param name, body
}

type EFields {
    case FldNil
    case FldCons(String, EExpr, EFields)
}

// Arm: variant name, optional single payload-binding name
// ("" means no binding / no payload), body expression.
type EArms {
    case AmNil
    case AmCons(String, String, EExpr, EArms)
}

type EArgs {
    case ANil
    case ACons(EExpr, EArgs)
}

// A whole program is a list of fn defs plus a final expression
// (the entry's value, pushed before HALT).
type FnDef = {
    name:   String,
    params: Params,
    body:   EExpr,
}

type Params {
    case PNil
    case PCons(String, Params)
}

type FnDefList {
    case FNil
    case FCons(FnDef, FnDefList)
}

type Program = {
    fns:  FnDefList,
    main: EExpr,
}

type Parsed {
    case POk(EExpr, TokenList)
    case PErr(String)
}

type ParsedArgs {
    case AOk(EArgs, TokenList)
    case AErr(String)
}

type ParsedFn {
    case FOk(FnDef, TokenList)
    case FErr(String)
}

// ─── Parser ──────────────────────────────────────────────
//
//   program := fn_def* main_expr
//   fn_def  := "fn" IDENT "(" params ")" "{" expr "}"
//   main_expr, expr := let_block | if | compare | add | call ...
//     (same precedence ladder as m7b)
//   call    := IDENT "(" args ")"
//   args    := expr ("," expr)*    (may be empty)

fn parse_program(tokens: TokenList) -> Program {
    let fns: FnDefList = parse_fn_defs(tokens)
    // Skip the consumed fn-def tokens by re-walking with parse_fn_defs_advance.
    let rest: TokenList = parse_fn_defs_advance(tokens)
    match parse_top(rest) {
        .POk(e, _) => Program(fns: fns, main: e),
        .PErr(m)   => {
            println_str("parse error: " + m)
            Program(
                fns: FnDefList::FNil,
                main: EExpr::EInt(0))
        },
    }
}

// Collect fn defs at the head of the stream. parse_fn_defs builds
// the list; parse_fn_defs_advance returns the trailing token list
// after them. Two passes instead of one so the Program return type
// doesn't need a tuple (which we don't have yet at this level).
fn parse_fn_defs(tokens: TokenList) -> FnDefList {
    match tokens {
        .TCons(t, _) => match t {
            .TKw("fn") => match parse_fn_def(tokens) {
                .FOk(def, rest) => FnDefList::FCons(def, parse_fn_defs(rest)),
                .FErr(_)        => FnDefList::FNil,
            },
            _ => FnDefList::FNil,
        },
        _ => FnDefList::FNil,
    }
}

fn parse_fn_defs_advance(tokens: TokenList) -> TokenList {
    match tokens {
        .TCons(t, _) => match t {
            .TKw("fn") => match parse_fn_def(tokens) {
                .FOk(_, rest) => parse_fn_defs_advance(rest),
                .FErr(_)      => tokens,
            },
            _ => tokens,
        },
        _ => tokens,
    }
}

fn parse_fn_def(tokens: TokenList) -> ParsedFn {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TKw("fn") => match rest1 {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(name) => match rest2 {
                        .TCons(t3, rest3) => match t3 {
                            .TPunct("(") => parse_params_then_body(name, rest3),
                            _ => ParsedFn::FErr("fn: expected '('"),
                        },
                        _ => ParsedFn::FErr("fn: EOF after name"),
                    },
                    _ => ParsedFn::FErr("fn: expected name"),
                },
                _ => ParsedFn::FErr("fn: EOF after kw"),
            },
            _ => ParsedFn::FErr("not a fn def"),
        },
        _ => ParsedFn::FErr("not a fn def"),
    }
}

fn parse_params_then_body(name: String, tokens: TokenList) -> ParsedFn {
    let params: Params = collect_params(tokens)
    let after_params: TokenList = advance_params(tokens)
    match after_params {
        .TCons(t, rest) => match t {
            .TPunct("{") => match parse_top(rest) {
                .POk(body, rest2) => match rest2 {
                    .TCons(trb, rest3) => match trb {
                        .TPunct("}") => ParsedFn::FOk(
                            FnDef(name: name, params: params, body: body),
                            rest3),
                        _ => ParsedFn::FErr("fn: expected '}' after body"),
                    },
                    _ => ParsedFn::FErr("fn: EOF after body"),
                },
                .PErr(m) => ParsedFn::FErr(m),
            },
            _ => ParsedFn::FErr("fn: expected '{'"),
        },
        _ => ParsedFn::FErr("fn: EOF after params"),
    }
}

fn collect_params(tokens: TokenList) -> Params {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => Params::PNil,
            .TIdent(n)   => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(",") => Params::PCons(n, collect_params(rest2)),
                    _            => Params::PCons(n, collect_params(rest)),
                },
                _ => Params::PCons(n, Params::PNil),
            },
            _ => Params::PNil,
        },
        _ => Params::PNil,
    }
}

fn advance_params(tokens: TokenList) -> TokenList {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => rest,
            _            => advance_params(rest),
        },
        _ => tokens,
    }
}

fn parse_top(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TKw("match") => parse_match(rest),
            .TKw("let") => match rest {
                .TCons(tn, rest2) => match tn {
                    .TIdent(name) => match rest2 {
                        .TCons(teq, rest3) => match teq {
                            .TPunct("=") => match parse_if(rest3) {
                                .PErr(m)        => Parsed::PErr(m),
                                .POk(v, rest4)  => match parse_top(rest4) {
                                    .PErr(m)         => Parsed::PErr(m),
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
                _ => Parsed::PErr("let: EOF after kw"),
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
                .POk(c, rest2) => parse_if_after_cond(c, rest2),
            },
            .TKw("match") => parse_match(rest),
            _ => parse_compare(tokens),
        },
        _ => parse_compare(tokens),
    }
}

// `match EXPR { ARM, ARM, ... }` where each ARM is
// `.Variant [ (bind) ] => expr`. The trailing `,` after the last
// arm is optional but accepted. Parser is linear over the arms
// until `}`.
fn parse_match(tokens: TokenList) -> Parsed {
    match parse_compare(tokens) {
        .PErr(m)       => Parsed::PErr(m),
        .POk(s, rest) => match rest {
            .TCons(t, rest2) => match t {
                .TPunct("{") => match parse_arms(rest2) {
                    .AmPOk(arms, rest3) => match rest3 {
                        .TCons(tend, rest4) => match tend {
                            .TPunct("}") => Parsed::POk(
                                EExpr::EMatch(s, arms), rest4),
                            _ => Parsed::PErr("match: expected '}'"),
                        },
                        _ => Parsed::PErr("match: EOF"),
                    },
                    .AmPErr(m) => Parsed::PErr(m),
                },
                _ => Parsed::PErr("match: expected '{'"),
            },
            _ => Parsed::PErr("match: EOF after scrutinee"),
        },
    }
}

type ParsedArms {
    case AmPOk(EArms, TokenList)
    case AmPErr(String)
}

fn parse_arms(tokens: TokenList) -> ParsedArms {
    match tokens {
        .TCons(t, _) => match t {
            .TPunct("}") => ParsedArms::AmPOk(EArms::AmNil, tokens),
            .TPunct(".") => parse_one_arm(tokens),
            _ => ParsedArms::AmPErr("match arm: expected '.Variant'"),
        },
        _ => ParsedArms::AmPErr("match arm: EOF"),
    }
}

fn parse_one_arm(tokens: TokenList) -> ParsedArms {
    // Consume `.Variant`; optional `(bind)`; `=>`; body; optional `,`;
    // then recurse.
    match tokens {
        .TCons(_dot, rest1) => match rest1 {
            .TCons(tv, rest2) => match tv {
                .TIdent(variant) => parse_arm_after_name(variant, rest2),
                _ => ParsedArms::AmPErr("match arm: expected variant name"),
            },
            _ => ParsedArms::AmPErr("match arm: EOF after '.'"),
        },
        _ => ParsedArms::AmPErr("match arm: EOF"),
    }
}

fn parse_arm_after_name(variant: String, tokens: TokenList) -> ParsedArms {
    // Optional `(bind)`.
    match tokens {
        .TCons(tp, rest1) => match tp {
            .TPunct("(") => match rest1 {
                .TCons(ti, rest2) => match ti {
                    .TIdent(bind) => match rest2 {
                        .TCons(tclose, rest3) => match tclose {
                            .TPunct(")") => parse_arm_after_pattern(
                                variant, bind, rest3),
                            _ => ParsedArms::AmPErr("arm: expected ')'"),
                        },
                        _ => ParsedArms::AmPErr("arm: EOF after bind"),
                    },
                    _ => ParsedArms::AmPErr("arm: expected bind name"),
                },
                _ => ParsedArms::AmPErr("arm: EOF"),
            },
            _ => parse_arm_after_pattern(variant, "", tokens),
        },
        _ => ParsedArms::AmPErr("arm: EOF"),
    }
}

fn parse_arm_after_pattern(variant: String, bind: String,
                           tokens: TokenList) -> ParsedArms {
    // `=>` then body, optional `,`, recurse.
    match tokens {
        .TCons(tfa, rest1) => match tfa {
            .TPunct("=>") => match parse_if(rest1) {
                .PErr(m) => ParsedArms::AmPErr(m),
                .POk(body, rest2) => match rest2 {
                    .TCons(tc, rest3) => match tc {
                        .TPunct(",") => match parse_arms(rest3) {
                            .AmPOk(tail, rest4) => ParsedArms::AmPOk(
                                EArms::AmCons(variant, bind, body, tail),
                                rest4),
                            .AmPErr(m) => ParsedArms::AmPErr(m),
                        },
                        _ => ParsedArms::AmPOk(
                            EArms::AmCons(variant, bind, body, EArms::AmNil),
                            rest2),
                    },
                    _ => ParsedArms::AmPOk(
                        EArms::AmCons(variant, bind, body, EArms::AmNil),
                        rest2),
                },
            },
            _ => ParsedArms::AmPErr("arm: expected '=>'"),
        },
        _ => ParsedArms::AmPErr("arm: EOF"),
    }
}

fn parse_if_after_cond(c: EExpr, tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(tlb, rest) => match tlb {
            .TPunct("{") => match parse_top(rest) {
                .POk(th, rest2) => match rest2 {
                    .TCons(trb, rest3) => match trb {
                        .TPunct("}") => parse_if_else(c, th, rest3),
                        _            => Parsed::PErr("if: expected '}' after then"),
                    },
                    _ => Parsed::PErr("if: EOF after then body"),
                },
                .PErr(m) => Parsed::PErr(m),
            },
            _ => Parsed::PErr("if: expected '{'"),
        },
        _ => Parsed::PErr("if: EOF after cond"),
    }
}

fn parse_if_else(c: EExpr, th: EExpr, tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(tel, rest) => match tel {
            .TKw("else") => match rest {
                .TCons(tlb, rest2) => match tlb {
                    .TPunct("{") => match parse_top(rest2) {
                        .POk(el, rest3) => match rest3 {
                            .TCons(trb, rest4) => match trb {
                                .TPunct("}") => Parsed::POk(
                                    EExpr::EIf(c, th, el), rest4),
                                _ => Parsed::PErr("if: expected '}' after else"),
                            },
                            _ => Parsed::PErr("if: EOF after else body"),
                        },
                        .PErr(m) => Parsed::PErr(m),
                    },
                    _ => Parsed::PErr("if: expected '{' after else"),
                },
                _ => Parsed::PErr("if: EOF after else"),
            },
            _ => Parsed::PErr("if: expected 'else'"),
        },
        _ => Parsed::PErr("if: EOF after then block"),
    }
}

fn parse_compare(tokens: TokenList) -> Parsed {
    match parse_add(tokens) {
        .PErr(m)        => Parsed::PErr(m),
        .POk(lhs, rest) => match rest {
            .TCons(t, rest2) => match t {
                .TPunct("<")  => match parse_add(rest2) {
                    .PErr(m)          => Parsed::PErr(m),
                    .POk(rhs, rest3)  => Parsed::POk(
                        EExpr::EBin("<", lhs, rhs), rest3),
                },
                .TPunct(">")  => match parse_add(rest2) {
                    .PErr(m)          => Parsed::PErr(m),
                    .POk(rhs, rest3)  => Parsed::POk(
                        EExpr::EBin(">", lhs, rhs), rest3),
                },
                .TPunct("==") => match parse_add(rest2) {
                    .PErr(m)          => Parsed::PErr(m),
                    .POk(rhs, rest3)  => Parsed::POk(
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

// `clos(param) body` — single-param lambda whose captures are
// auto-detected at emit time. `body` is an expression (no
// braces), same precedence level as any other `parse_if`
// result.
fn parse_clos(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(tlp, rest1) => match tlp {
            .TPunct("(") => match rest1 {
                .TCons(ti, rest2) => match ti {
                    .TIdent(param) => match rest2 {
                        .TCons(trp, rest3) => match trp {
                            .TPunct(")") => match parse_if(rest3) {
                                .PErr(m)        => Parsed::PErr(m),
                                .POk(body, rest4) => Parsed::POk(
                                    EExpr::EClos(param, body), rest4),
                            },
                            _ => Parsed::PErr("clos: expected ')'"),
                        },
                        _ => Parsed::PErr("clos: EOF after param"),
                    },
                    _ => Parsed::PErr("clos: expected param name"),
                },
                _ => Parsed::PErr("clos: EOF after '('"),
            },
            _ => Parsed::PErr("clos: expected '('"),
        },
        _ => Parsed::PErr("clos: EOF"),
    }
}

fn is_upper_first(s: String) -> Bool {
    if str_len(s) == 0 { false }
    else {
        let c: String = str_at(s, 0)
        c == "A" || c == "B" || c == "C" || c == "D" || c == "E"
            || c == "F" || c == "G" || c == "H" || c == "I" || c == "J"
            || c == "K" || c == "L" || c == "M" || c == "N" || c == "O"
            || c == "P" || c == "Q" || c == "R" || c == "S" || c == "T"
            || c == "U" || c == "V" || c == "W" || c == "X" || c == "Y"
            || c == "Z"
    }
}

fn parse_atom(tokens: TokenList) -> Parsed {
    match parse_atom_prefix(tokens) {
        .PErr(m)       => Parsed::PErr(m),
        .POk(a, rest)  => parse_field_chain(a, rest),
    }
}

// Handles postfix `.field` repeatedly so `p.inner.x` works.
fn parse_field_chain(recv: EExpr, tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(".") => match rest {
                .TCons(tn, rest2) => match tn {
                    .TIdent(name) => parse_field_chain(
                        EExpr::EField(recv, name), rest2),
                    _ => Parsed::PErr("expected field name after '.'"),
                },
                _ => Parsed::PErr("EOF after '.'"),
            },
            _ => Parsed::POk(recv, tokens),
        },
        _ => Parsed::POk(recv, tokens),
    }
}

fn parse_atom_prefix(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TInt(n)       => Parsed::POk(EExpr::EInt(n), rest),
            .TStr(s)       => Parsed::POk(EExpr::EStr(s), rest),
            .TKw("clos")   => parse_clos(rest),
            .TIdent(name)  => match rest {
                .TCons(tnext, rest2) => match tnext {
                    .TPunct("(") => {
                        if is_upper_first(name) {
                            parse_record_fields(name, rest2)
                        } else {
                            parse_call_args(name, rest2)
                        }
                    },
                    .TPunct("::") => match rest2 {
                        .TCons(tv, rest3) => match tv {
                            .TIdent(variant) => match rest3 {
                                .TCons(tlp, rest4) => match tlp {
                                    .TPunct("(") => match parse_args(rest4) {
                                        .AOk(args, rest5) => Parsed::POk(
                                            EExpr::ESumCtor(name, variant, args),
                                            rest5),
                                        .AErr(m) => Parsed::PErr(m),
                                    },
                                    _ => Parsed::POk(
                                        EExpr::ESumCtor(name, variant,
                                            EArgs::ANil), rest3),
                                },
                                _ => Parsed::POk(
                                    EExpr::ESumCtor(name, variant,
                                        EArgs::ANil), rest3),
                            },
                            _ => Parsed::PErr("sum: expected variant name"),
                        },
                        _ => Parsed::PErr("sum: EOF after '::'"),
                    },
                    _ => Parsed::POk(EExpr::EVar(name), rest),
                },
                _ => Parsed::POk(EExpr::EVar(name), rest),
            },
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
            _ => Parsed::PErr("expected atom"),
        },
        _ => Parsed::PErr("unexpected end"),
    }
}

// Parse `fname : expr , fname : expr , ... )` after a capital-
// first name + `(`.
type ParsedFields {
    case FldOk(EFields, TokenList)
    case FldErr(String)
}

fn parse_record_fields(ty_name: String, tokens: TokenList) -> Parsed {
    match parse_fields_inner(tokens) {
        .FldOk(flds, rest) => Parsed::POk(
            EExpr::ERecordLit(ty_name, flds), rest),
        .FldErr(m) => Parsed::PErr(m),
    }
}

fn parse_fields_inner(tokens: TokenList) -> ParsedFields {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParsedFields::FldOk(EFields::FldNil, rest),
            .TIdent(name) => match rest {
                .TCons(tc, rest2) => match tc {
                    .TPunct(":") => match parse_if(rest2) {
                        .PErr(m)         => ParsedFields::FldErr(m),
                        .POk(v, rest3)  => match rest3 {
                            .TCons(tn, rest4) => match tn {
                                .TPunct(",") => match parse_fields_inner(rest4) {
                                    .FldOk(tail, rest5) => ParsedFields::FldOk(
                                        EFields::FldCons(name, v, tail), rest5),
                                    .FldErr(m) => ParsedFields::FldErr(m),
                                },
                                .TPunct(")") => ParsedFields::FldOk(
                                    EFields::FldCons(name, v, EFields::FldNil),
                                    rest4),
                                _ => ParsedFields::FldErr("record: expected , or )"),
                            },
                            _ => ParsedFields::FldErr("record: EOF after value"),
                        },
                    },
                    _ => ParsedFields::FldErr("record: expected ':' after name"),
                },
                _ => ParsedFields::FldErr("record: EOF after name"),
            },
            _ => ParsedFields::FldErr("record: expected name or )"),
        },
        _ => ParsedFields::FldErr("record: EOF"),
    }
}

fn parse_call_args(name: String, tokens: TokenList) -> Parsed {
    match parse_args(tokens) {
        .AOk(args, rest) => Parsed::POk(EExpr::ECall(name, args), rest),
        .AErr(m)         => Parsed::PErr(m),
    }
}

fn parse_args(tokens: TokenList) -> ParsedArgs {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParsedArgs::AOk(EArgs::ANil, rest),
            _            => match parse_if(tokens) {
                .PErr(m)       => ParsedArgs::AErr(m),
                .POk(a, rest2) => parse_args_rest(a, rest2),
            },
        },
        _ => ParsedArgs::AErr("EOF inside args"),
    }
}

fn parse_args_rest(first: EExpr, tokens: TokenList) -> ParsedArgs {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(",") => match parse_args(rest) {
                .AOk(tail, rest2) => ParsedArgs::AOk(
                    EArgs::ACons(first, tail), rest2),
                .AErr(m)          => ParsedArgs::AErr(m),
            },
            .TPunct(")") => ParsedArgs::AOk(
                EArgs::ACons(first, EArgs::ANil), rest),
            _ => ParsedArgs::AErr("args: expected , or )"),
        },
        _ => ParsedArgs::AErr("args: EOF"),
    }
}

// ─── Emitter ─────────────────────────────────────────────
//
// Per-fn local scope. Call sites patch into fn_pcs after every
// fn body is emitted (two-pass not needed — we record pending
// patches and resolve at the end).

// String-ness check. True when `e` is a String-valued
// expression we can identify from shape or from the symbol
// table of known string-valued let-bindings (`sym_str`).
// Covers `"..."` literals, `str_concat(...)` calls, nested
// string `+`, If whose branches are strings, ELet whose body
// is a string, and EVar(n) when n is known-string in sym_str.
fn is_str_expr(e: EExpr, sym_str: Dict<String, Int>) -> Bool {
    match e {
        .EStr(_)              => true,
        .EVar(n)              => dict_has(sym_str, n),
        .ECall(n, _)          => n == "str_concat",
        .EBin(op, l, r)       => op == "+"
            && (is_str_expr(l, sym_str) || is_str_expr(r, sym_str)),
        .EIf(_, t, el)        => is_str_expr(t, sym_str) || is_str_expr(el, sym_str),
        .ELet(_, _, body)     => is_str_expr(body, sym_str),
        _                     => false,
    }
}

fn op_for(sym: String) -> Int {
    if sym == "+"  { 4 }
    else if sym == "-"  { 5 }
    else if sym == "*"  { 6 }
    else if sym == "/"  { 7 }
    else if sym == "<"  { 8 }
    else if sym == ">"  { 9 }
    else if sym == "=="  { 10 }
    else { 0 }
}

fn params_to_env(params: Params, sym: inout Dict<String, Int>,
                 next: inout Int) {
    match params {
        .PNil => (),
        .PCons(n, rest) => {
            dict_insert(&sym, n, *next)
            next = *next + 1
            params_to_env(rest, &sym, &next)
        },
    }
}

fn count_args(args: EArgs) -> Int {
    match args {
        .ANil             => 0,
        .ACons(_, rest)   => 1 + count_args(rest),
    }
}

fn emit_args(code: inout Array, sym: inout Dict<String, Int>,
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             args: EArgs) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, a)
            emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, rest)
        },
    }
}

fn intern(strings: inout Array, s: String) -> Int {
    let idx: Int = array_len(*strings)
    array_push(&strings, s)
    idx
}

// Global field-name → index. Shared across all record types so
// `p.x` looks up the same index regardless of whether p is a
// Point or a Vec3. First-use-first-assigned ordering.
fn field_index(tbl: inout Dict<String, Int>, next: inout Int,
               name: String) -> Int {
    if dict_has(*tbl, name) {
        dict_get(*tbl, name)
    } else {
        let idx: Int = *next
        dict_insert(&tbl, name, idx)
        next = *next + 1
        idx
    }
}

// Variant-name → tag. Same shape as the field-name table:
// first-use-first-assigned, shared across sum types. Construction
// and match patterns both read it, so as long as the source is
// self-consistent the tags align.
fn variant_tag(tbl: inout Dict<String, Int>, next: inout Int,
               name: String) -> Int {
    if dict_has(*tbl, name) {
        dict_get(*tbl, name)
    } else {
        let t: Int = *next
        dict_insert(&tbl, name, t)
        next = *next + 1
        t
    }
}

// Free-variable analysis for a lambda body. Walks `e` collecting
// Var names that (a) exist in the enclosing `outer_sym`, (b) are
// not the lambda's own param, and (c) aren't introduced by a
// Let inside the body. Produces an `Array<String>` of capture
// names, de-duplicated.
fn free_vars(e: EExpr, param: String,
             outer_sym: Dict<String, Int>,
             out: inout Array) {
    collect_free(e, param, outer_sym, &out)
}

fn collect_free(e: EExpr, param: String,
                outer_sym: Dict<String, Int>,
                out: inout Array) {
    match e {
        .EInt(_)  => (),
        .EStr(_)  => (),
        .EVar(n)  => {
            if n != param {
                if dict_has(outer_sym, n) {
                    if not_in_array(*out, n) {
                        array_push(&out, n)
                    }
                }
            }
        },
        .EBin(_, l, r) => {
            collect_free(l, param, outer_sym, &out)
            collect_free(r, param, outer_sym, &out)
        },
        .EIf(c, t, el) => {
            collect_free(c, param, outer_sym, &out)
            collect_free(t, param, outer_sym, &out)
            collect_free(el, param, outer_sym, &out)
        },
        .ELet(_, v, body) => {
            collect_free(v, param, outer_sym, &out)
            collect_free(body, param, outer_sym, &out)
        },
        .ECall(name, args) => {
            // Name itself may be a local — treat like EVar.
            if name != param {
                if dict_has(outer_sym, name) {
                    if not_in_array(*out, name) {
                        array_push(&out, name)
                    }
                }
            }
            collect_free_args(args, param, outer_sym, &out)
        },
        .ERecordLit(_, flds) => collect_free_fields(flds, param, outer_sym, &out),
        .EField(recv, _)     => collect_free(recv, param, outer_sym, &out),
        .ESumCtor(_, _, args) => collect_free_args(args, param, outer_sym, &out),
        .EMatch(scrut, arms) => {
            collect_free(scrut, param, outer_sym, &out)
            collect_free_arms(arms, param, outer_sym, &out)
        },
        .EClos(_, body) => collect_free(body, param, outer_sym, &out),
    }
}

fn collect_free_args(args: EArgs, param: String,
                     outer_sym: Dict<String, Int>,
                     out: inout Array) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            collect_free(a, param, outer_sym, &out)
            collect_free_args(rest, param, outer_sym, &out)
        },
    }
}

fn collect_free_fields(f: EFields, param: String,
                       outer_sym: Dict<String, Int>,
                       out: inout Array) {
    match f {
        .FldNil => (),
        .FldCons(_, v, rest) => {
            collect_free(v, param, outer_sym, &out)
            collect_free_fields(rest, param, outer_sym, &out)
        },
    }
}

fn collect_free_arms(a: EArms, param: String,
                     outer_sym: Dict<String, Int>,
                     out: inout Array) {
    match a {
        .AmNil => (),
        .AmCons(_, _, body, rest) => {
            collect_free(body, param, outer_sym, &out)
            collect_free_arms(rest, param, outer_sym, &out)
        },
    }
}

fn not_in_array(arr: Array, s: String) -> Bool {
    not_in_array_at(arr, s, 0)
}

fn not_in_array_at(arr: Array, s: String, i: Int) -> Bool {
    if i >= array_len(arr) { true }
    else if str_eq_helper(array_get_str(arr, i), s) { false }
    else { not_in_array_at(arr, s, i + 1) }
}

fn str_eq_helper(a: String, b: String) -> Bool { a == b }

// Populate `body_sym` with capture slots 0..n_caps-1 so lambda
// bodies can LOAD_LOCAL each captured value.
fn build_cap_sym(sym: inout Dict<String, Int>, next: inout Int,
                 caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        dict_insert(&sym, name, *next)
        next = *next + 1
        build_cap_sym(&sym, &next, caps, i + 1, n)
    }
}

// Walk `caps` and mirror any name that is string-valued in the
// outer scope's sym_str into the closure body's sym_str. Lets
// the body recognize EVar(n) as a string operand for `+` / `==`.
fn seed_body_sym_str(body_sym_str: inout Dict<String, Int>,
                     outer_sym_str: Dict<String, Int>,
                     caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        if dict_has(outer_sym_str, name) {
            dict_insert(&body_sym_str, name, 1)
        }
        seed_body_sym_str(&body_sym_str, outer_sym_str, caps, i + 1, n)
    }
}

// At the closure-creation site, load each capture's current
// value from the enclosing scope so CLOSURE_NEW can pack them
// into the env.
fn push_capture_loads(code: inout Array, outer_sym: Dict<String, Int>,
                      caps: Array, i: Int, n: Int) {
    if i < n {
        let name: String = array_get_str(caps, i)
        let slot: Int = dict_get(outer_sym, name)
        array_push(&code, 2)                            // LOAD_LOCAL
        array_push(&code, slot)
        push_capture_loads(&code, outer_sym, caps, i + 1, n)
    }
}

fn count_fields(f: EFields) -> Int {
    match f {
        .FldNil              => 0,
        .FldCons(_, _, rest) => 1 + count_fields(rest),
    }
}

// Push field values in *canonical* order: look up each field's
// global index, store into a sparse Array<Int> of size N, then
// walk that array pushing each value. Since we don't have a
// mutable-size sparse array per record type, we use the simpler
// invariant: the program declares record literals with fields
// in the same order every time. Then canonical order == source
// order. First literal seen defines the layout.
fn push_fields_in_order(code: inout Array, sym: inout Dict<String, Int>,
                        sym_str: inout Dict<String, Int>,
                        next: inout Int,
                        fn_pcs: inout Dict<String, Int>,
                        patches_idx: inout Array, patches_name: inout Array,
                        strings: inout Array,
                        field_tbl: inout Dict<String, Int>,
                        field_next: inout Int,
                        var_tbl: inout Dict<String, Int>,
                        var_next: inout Int,
                        f: EFields) {
    match f {
        .FldNil => (),
        .FldCons(name, v, rest) => {
            let idx: Int = field_index(&field_tbl, &field_next, name)
            let _discard: Int = idx
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, v)
            push_fields_in_order(&code, &sym, &sym_str, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, rest)
        },
    }
}

fn emit_expr(code: inout Array, sym: inout Dict<String, Int>,
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)
            array_push(&code, n)
        },
        .EStr(s) => {
            let idx: Int = intern(&strings, s)
            array_push(&code, 22)
            array_push(&code, idx)
        },
        .EVar(name) => {
            let slot: Int = dict_get(*sym, name)
            array_push(&code, 2)
            array_push(&code, slot)
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, l)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, r)
            // Type-aware binop: `+` on strings → STR_CONCAT, `==`
            // on strings → STR_EQ. Others stay integer. Detection
            // runs on shape (EStr/ECall("str_concat")/EBin/EIf/
            // ELet) plus sym_str lookup for EVar, which closes
            // `let s = "foo"; s + other` without forcing users to
            // reach for the explicit str_concat / str_eq builtins.
            if op == "+" && (is_str_expr(l, *sym_str) || is_str_expr(r, *sym_str)) {
                array_push(&code, 23)                   // STR_CONCAT
            } else if op == "==" && (is_str_expr(l, *sym_str) || is_str_expr(r, *sym_str)) {
                array_push(&code, 24)                   // STR_EQ
            } else {
                array_push(&code, op_for(op))
            }
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, c)
            array_push(&code, 18)
            let patch_else: Int = array_len(*code)
            array_push(&code, 0)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, t)
            array_push(&code, 17)
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(name, v, body) => {
            // Record whether the bound value is string-shaped
            // BEFORE emitting, so the body can recognize EVar(name)
            // as a string operand.
            let v_is_str: Bool = is_str_expr(v, *sym_str)
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, v)
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)
            array_push(&code, slot)
            dict_insert(&sym, name, slot)
            if v_is_str {
                dict_insert(&sym_str, name, 1)
            }
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, body)
        },
        .ECall(name, args) => {
            if name == "println" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 25)
                array_push(&code, 1)
                array_push(&code, 0)
            } else if name == "str_concat" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 23)
            } else if name == "str_eq" {
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 24)
            } else if dict_has(*sym, name) {
                // Locally-bound name → it's a closure handle.
                // Push args, load handle, CALL_CLOSURE.
                let n_args: Int = count_args(args)
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                let slot: Int = dict_get(*sym, name)
                array_push(&code, 2)                    // LOAD_LOCAL
                array_push(&code, slot)
                array_push(&code, 32)                   // CALL_CLOSURE
                array_push(&code, n_args)
                array_push(&code, 0)                    // n_locals hint
            } else {
                let n_args: Int = count_args(args)
                emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next,
                    &var_tbl, &var_next, args)
                array_push(&code, 19)
                let patch: Int = array_len(*code)
                array_push(&code, 0)
                array_push(&patches_idx, patch)
                array_push(&patches_name, name)
                array_push(&code, n_args)
                array_push(&code, n_args)
            }
        },
        .ERecordLit(_ty, flds) => {
            let n: Int = count_fields(flds)
            push_fields_in_order(&code, &sym, &sym_str, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, flds)
            array_push(&code, 26)
            array_push(&code, n)
        },
        .EField(recv, fname) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, recv)
            let idx: Int = field_index(&field_tbl, &field_next, fname)
            array_push(&code, 27)
            array_push(&code, idx)
        },
        .ESumCtor(_ty, variant, args) => {
            let tag: Int = variant_tag(&var_tbl, &var_next, variant)
            let n: Int = count_args(args)
            array_push(&code, 1)                        // PUSH_INT tag
            array_push(&code, tag)
            emit_args(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, args)
            array_push(&code, 28)                       // SUM_NEW
            array_push(&code, n)
        },
        .EClos(param, body) => {
            var caps: Array = array_new(3)
            collect_free(body, param, *sym, &caps)
            let n_caps: Int = array_len(caps)

            array_push(&code, 17)                       // JMP
            let patch_skip: Int = array_len(*code)
            array_push(&code, 0)

            let body_pc: Int = array_len(*code)
            var body_sym: Dict<String, Int> = {}
            var body_sym_str: Dict<String, Int> = {}
            var body_next: Int = 0
            build_cap_sym(&body_sym, &body_next, caps, 0, n_caps)
            // Carry string-ness of captured names into the body's
            // sym_str so `+` / `==` on captured Vars in the closure
            // body still dispatch to STR_CONCAT / STR_EQ.
            seed_body_sym_str(&body_sym_str, *sym_str, caps, 0, n_caps)
            dict_insert(&body_sym, param, body_next)
            body_next = body_next + 1
            emit_expr(&code, &body_sym, &body_sym_str, &body_next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, &var_tbl, &var_next, body)
            array_push(&code, 20)                       // RET

            let after_pc: Int = array_len(*code)
            array_set(&code, patch_skip, after_pc)

            array_push(&code, 1)                        // PUSH_INT fn_pc
            array_push(&code, body_pc)
            push_capture_loads(&code, *sym, caps, 0, n_caps)
            array_push(&code, 31)                       // CLOSURE_NEW
            array_push(&code, n_caps)
        },
        .EMatch(scrut, arms) => {
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, scrut)
            let scrut_slot: Int = *next
            next = *next + 1
            array_push(&code, 3)                        // STORE_LOCAL
            array_push(&code, scrut_slot)
            var bind_slot: Int = *next
            next = *next + 1
            // Collect JMP-to-end patch indices into an Array so we
            // can resolve them once all arms have emitted.
            var end_patches: Array = array_new(0)
            emit_arms(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, scrut_slot, bind_slot,
                &end_patches, arms)
            // Trap: if no arm matched, push -1 so the VM doesn't
            // read uninitialized stack state.
            array_push(&code, 1)
            array_push(&code, 0 - 1)
            let end_pc: Int = array_len(*code)
            patch_jumps(&code, end_patches, 0, array_len(end_patches), end_pc)
        },
    }
}

fn emit_arms(code: inout Array, sym: inout Dict<String, Int>,
             sym_str: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             var_tbl: inout Dict<String, Int>,
             var_next: inout Int,
             scrut_slot: Int, bind_slot: Int,
             end_patches: inout Array,
             arms: EArms) {
    match arms {
        .AmNil => (),
        .AmCons(variant, bind, body, rest) => {
            let tag: Int = variant_tag(&var_tbl, &var_next, variant)
            // Check tag.
            array_push(&code, 2)                        // LOAD_LOCAL scrut
            array_push(&code, scrut_slot)
            array_push(&code, 29)                       // SUM_TAG
            array_push(&code, 1)                        // PUSH_INT tag
            array_push(&code, tag)
            array_push(&code, 10)                       // EQ
            array_push(&code, 18)                       // JMP_IF_FALSE
            let patch_next: Int = array_len(*code)
            array_push(&code, 0)
            // Tag matched — bind payload (if any) and run body.
            if str_len(bind) > 0 {
                array_push(&code, 2)                    // LOAD_LOCAL scrut
                array_push(&code, scrut_slot)
                array_push(&code, 30)                   // SUM_FIELD 0
                array_push(&code, 0)
                array_push(&code, 3)                    // STORE_LOCAL bind
                array_push(&code, bind_slot)
                dict_insert(&sym, bind, bind_slot)
            }
            emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, body)
            // JMP end (recorded in end_patches for later resolution).
            array_push(&code, 17)                       // JMP
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            array_push(&end_patches, patch_end)
            // Next arm starts here.
            let next_pc: Int = array_len(*code)
            array_set(&code, patch_next, next_pc)
            emit_arms(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, scrut_slot, bind_slot,
                &end_patches, rest)
        },
    }
}

fn patch_jumps(code: inout Array, patches: Array,
               i: Int, n: Int, target: Int) {
    if i < n {
        let p: Int = array_get_int(patches, i)
        array_set(&code, p, target)
        patch_jumps(&code, patches, i + 1, n, target)
    }
}

fn emit_fn(code: inout Array,
           fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           strings: inout Array,
           field_tbl: inout Dict<String, Int>,
           field_next: inout Int,
           var_tbl: inout Dict<String, Int>,
           var_next: inout Int,
           def: FnDef) {
    let pc: Int = array_len(*code)
    dict_insert(&fn_pcs, def.name, pc)
    var sym: Dict<String, Int> = {}
    var sym_str: Dict<String, Int> = {}
    var next: Int = 0
    params_to_env(def.params, &sym, &next)
    emit_expr(&code, &sym, &sym_str, &next, &fn_pcs, &patches_idx,
        &patches_name, &strings, &field_tbl, &field_next,
        &var_tbl, &var_next, def.body)
    array_push(&code, 20)
}

fn emit_fn_list(code: inout Array,
                fn_pcs: inout Dict<String, Int>,
                patches_idx: inout Array, patches_name: inout Array,
                strings: inout Array,
                field_tbl: inout Dict<String, Int>,
                field_next: inout Int,
                var_tbl: inout Dict<String, Int>,
                var_next: inout Int,
                fns: FnDefList) {
    match fns {
        .FNil => (),
        .FCons(f, rest) => {
            emit_fn(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, f)
            emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next,
                &var_tbl, &var_next, rest)
        },
    }
}

fn resolve_one(code: inout Array, fn_pcs: Dict<String, Int>,
               patches_idx: Array, patches_name: Array,
               i: Int, n: Int) {
    if i < n {
        let idx: Int = array_get_int(patches_idx, i)
        let name: String = array_get_str(patches_name, i)
        let pc: Int = dict_get(fn_pcs, name)
        array_set(&code, idx, pc)
        resolve_one(&code, fn_pcs, patches_idx, patches_name, i + 1, n)
    }
}

fn serialize(strings: Array, code: Array,
             entry_pc: Int, locals_hint: Int) -> String {
    let n_strings: Int = array_len(strings)
    var s: String = int_to_str(n_strings) + "\n"
    emit_strings(&s, strings, 0, n_strings)
    s = s + int_to_str(entry_pc) + "\n"
        + int_to_str(locals_hint) + "\n"
    emit_lines(&s, code, 0, array_len(code))
    s
}

fn emit_strings(s: inout String, strings: Array, i: Int, n: Int) {
    if i < n {
        let lit: String = array_get_str(strings, i)
        s = *s + lit + "\n"
        emit_strings(&s, strings, i + 1, n)
    }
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
    let prog: Program = parse_program(tokens)
    var code: Array = array_new(0)
    var strings: Array = array_new(3)
    var fn_pcs: Dict<String, Int> = {}
    var patches_idx: Array = array_new(0)
    var patches_name: Array = array_new(3)
    var field_tbl: Dict<String, Int> = {}
    var field_next: Int = 0
    var var_tbl: Dict<String, Int> = {}
    var var_next: Int = 0

    var entry_sym: Dict<String, Int> = {}
    var entry_sym_str: Dict<String, Int> = {}
    var entry_next: Int = 0
    emit_expr(&code, &entry_sym, &entry_sym_str, &entry_next, &fn_pcs,
        &patches_idx, &patches_name, &strings,
        &field_tbl, &field_next, &var_tbl, &var_next, prog.main)
    array_push(&code, 0)                                // HALT

    emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
        &strings, &field_tbl, &field_next,
        &var_tbl, &var_next, prog.fns)

    let n: Int = array_len(patches_idx)
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, 0, n)
    }
    serialize(strings, code, 0, 16)
}

// `emberc <input.em> <output.embc>` — read source from argv[1],
// compile it through the m7a-g pipeline, and write the bytecode
// to argv[2]. `args_count` / `args_get` come from the runtime's
// CLI-arg stdlib. argv[0] is the program name.
fn main() -> Int {
    let n: Int = args_count()
    if n < 3 {
        println_str("usage: emberc <input.em> <output.embc>")
        2
    } else {
        let in_path: String = args_get(1)
        let out_path: String = args_get(2)
        let src: String = read_file(in_path)
        let text: String = compile_source(src)
        write_file(out_path, text)
        0
    }
}
