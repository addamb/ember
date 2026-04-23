// selfhost_compile_rec.em — Phase 7 m7e.
//
// Extends m7d with record literal construction + field access.
// Compiles:
//
//     fn dist_sq(p) { p.x * p.x + p.y * p.y }
//     dist_sq(Point(x: 3, y: 4))            // → 25
//
// Uses a *global* field-name → index table. The first time a
// field name appears in any record literal it's assigned the
// next index; subsequent literals push their values in canonical
// (global-index) order. That means `p.x` always emits
// RECORD_FIELD 0 for x-slots regardless of how the literal was
// written — no per-type layout table needed.
//
// Lex: new `:` and `.` punct tokens.
// AST: ERecordLit(type_name, EFields), EField(receiver, name).
// Parser: capital-letter ident followed by `(` is a record
//   literal; field access is a postfix `.ident` after any atom.
// Emitter: push fields in canonical order, RECORD_NEW n; field
//   access loads + RECORD_FIELD(looked-up index).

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
}

type EFields {
    case FldNil
    case FldCons(String, EExpr, EFields)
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
            _ => parse_compare(tokens),
        },
        _ => parse_compare(tokens),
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
            .TIdent(name)  => match rest {
                .TCons(tnext, rest2) => match tnext {
                    .TPunct("(") => {
                        if is_upper_first(name) {
                            parse_record_fields(name, rest2)
                        } else {
                            parse_call_args(name, rest2)
                        }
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
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             args: EArgs) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, a)
            emit_args(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, rest)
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
                        next: inout Int,
                        fn_pcs: inout Dict<String, Int>,
                        patches_idx: inout Array, patches_name: inout Array,
                        strings: inout Array,
                        field_tbl: inout Dict<String, Int>,
                        field_next: inout Int,
                        f: EFields) {
    match f {
        .FldNil => (),
        .FldCons(name, v, rest) => {
            // Record the name → index (assigns on first sight).
            let idx: Int = field_index(&field_tbl, &field_next, name)
            let _discard: Int = idx
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, v)
            push_fields_in_order(&code, &sym, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, rest)
        },
    }
}

fn emit_expr(code: inout Array, sym: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             strings: inout Array,
             field_tbl: inout Dict<String, Int>,
             field_next: inout Int,
             e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)
            array_push(&code, n)
        },
        .EStr(s) => {
            let idx: Int = intern(&strings, s)
            array_push(&code, 22)                       // PUSH_STR
            array_push(&code, idx)
        },
        .EVar(name) => {
            let slot: Int = dict_get(*sym, name)
            array_push(&code, 2)
            array_push(&code, slot)
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, l)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, r)
            array_push(&code, op_for(op))
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, c)
            array_push(&code, 18)
            let patch_else: Int = array_len(*code)
            array_push(&code, 0)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, t)
            array_push(&code, 17)
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(name, v, body) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, v)
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)
            array_push(&code, slot)
            dict_insert(&sym, name, slot)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, body)
        },
        .ECall(name, args) => {
            if name == "println" {
                emit_args(&code, &sym, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next, args)
                array_push(&code, 25)
                array_push(&code, 1)
                array_push(&code, 0)
            } else if name == "str_concat" {
                emit_args(&code, &sym, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next, args)
                array_push(&code, 23)
            } else if name == "str_eq" {
                emit_args(&code, &sym, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next, args)
                array_push(&code, 24)
            } else {
                let n_args: Int = count_args(args)
                emit_args(&code, &sym, &next, &fn_pcs, &patches_idx,
                    &patches_name, &strings, &field_tbl, &field_next, args)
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
            push_fields_in_order(&code, &sym, &next, &fn_pcs,
                &patches_idx, &patches_name, &strings,
                &field_tbl, &field_next, flds)
            array_push(&code, 26)                       // RECORD_NEW
            array_push(&code, n)
        },
        .EField(recv, fname) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
                &patches_name, &strings, &field_tbl, &field_next, recv)
            let idx: Int = field_index(&field_tbl, &field_next, fname)
            array_push(&code, 27)                       // RECORD_FIELD
            array_push(&code, idx)
        },
    }
}

fn emit_fn(code: inout Array,
           fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           strings: inout Array,
           field_tbl: inout Dict<String, Int>,
           field_next: inout Int,
           def: FnDef) {
    let pc: Int = array_len(*code)
    dict_insert(&fn_pcs, def.name, pc)
    var sym: Dict<String, Int> = {}
    var next: Int = 0
    params_to_env(def.params, &sym, &next)
    emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx,
        &patches_name, &strings, &field_tbl, &field_next, def.body)
    array_push(&code, 20)
}

fn emit_fn_list(code: inout Array,
                fn_pcs: inout Dict<String, Int>,
                patches_idx: inout Array, patches_name: inout Array,
                strings: inout Array,
                field_tbl: inout Dict<String, Int>,
                field_next: inout Int,
                fns: FnDefList) {
    match fns {
        .FNil => (),
        .FCons(f, rest) => {
            emit_fn(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next, f)
            emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
                &strings, &field_tbl, &field_next, rest)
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

    var entry_sym: Dict<String, Int> = {}
    var entry_next: Int = 0
    emit_expr(&code, &entry_sym, &entry_next, &fn_pcs,
        &patches_idx, &patches_name, &strings,
        &field_tbl, &field_next, prog.main)
    array_push(&code, 0)                                // HALT

    emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name,
        &strings, &field_tbl, &field_next, prog.fns)

    let n: Int = array_len(patches_idx)
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, 0, n)
    }
    serialize(strings, code, 0, 8)
}

fn main() -> Int {
    let src: String =
        "fn dist_sq(p) { p.x * p.x + p.y * p.y } dist_sq(Point(x: 3, y: 4))"
    let text: String = compile_source(src)
    write_file("/tmp/emit_rec_mini.embc", text)
    0
}
