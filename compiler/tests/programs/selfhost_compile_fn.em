// selfhost_compile_fn.em — Phase 7 m7c.
//
// Extends m7b with fn definitions + calls. Program shape:
//
//     fn double(x) { x + x }
//     fn add(a, b) { a + b }
//     add(double(10), 5)                 // → 25
//
// The emitter walks each fn body into its own local-slot scope,
// records its entry pc, and patches CALL sites by name lookup.
// Forward references (calling a fn defined later in the file)
// use a backpatch list — same pattern m1/m7-original used for
// the single-fn case.
//
// What's still not in this milestone: strings, records, match,
// closures. Any of those would be a matching m7d/e/f.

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
               || c == "<" || c == ">" || c == "=" || c == "," {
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
    case ECall(String, EArgs)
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

fn parse_atom(tokens: TokenList) -> Parsed {
    match tokens {
        .TCons(t, rest) => match t {
            .TInt(n)       => Parsed::POk(EExpr::EInt(n), rest),
            .TIdent(name)  => match rest {
                // Ident followed by `(` is a Call.
                .TCons(tnext, rest2) => match tnext {
                    .TPunct("(") => parse_call_args(name, rest2),
                    _            => Parsed::POk(EExpr::EVar(name), rest),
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
             args: EArgs) {
    match args {
        .ANil => (),
        .ACons(a, rest) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, a)
            emit_args(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, rest)
        },
    }
}

fn emit_expr(code: inout Array, sym: inout Dict<String, Int>,
             next: inout Int,
             fn_pcs: inout Dict<String, Int>,
             patches_idx: inout Array, patches_name: inout Array,
             e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)
            array_push(&code, n)
        },
        .EVar(name) => {
            let slot: Int = dict_get(*sym, name)
            array_push(&code, 2)
            array_push(&code, slot)
        },
        .EBin(op, l, r) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, l)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, r)
            array_push(&code, op_for(op))
        },
        .EIf(c, t, el) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, c)
            array_push(&code, 18)
            let patch_else: Int = array_len(*code)
            array_push(&code, 0)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, t)
            array_push(&code, 17)
            let patch_end: Int = array_len(*code)
            array_push(&code, 0)
            let else_pc: Int = array_len(*code)
            array_set(&code, patch_else, else_pc)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, el)
            let end_pc: Int = array_len(*code)
            array_set(&code, patch_end, end_pc)
        },
        .ELet(name, v, body) => {
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, v)
            let slot: Int = *next
            next = *next + 1
            array_push(&code, 3)
            array_push(&code, slot)
            dict_insert(&sym, name, slot)
            emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, body)
        },
        .ECall(name, args) => {
            let n_args: Int = count_args(args)
            emit_args(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, args)
            array_push(&code, 19)                       // CALL
            let patch: Int = array_len(*code)
            array_push(&code, 0)                        // placeholder fn_pc
            array_push(&patches_idx, patch)
            array_push(&patches_name, name)
            array_push(&code, n_args)
            array_push(&code, n_args)                   // n_locals — param count
        },
    }
}

fn emit_fn(code: inout Array,
           fn_pcs: inout Dict<String, Int>,
           patches_idx: inout Array, patches_name: inout Array,
           def: FnDef) {
    let pc: Int = array_len(*code)
    dict_insert(&fn_pcs, def.name, pc)
    var sym: Dict<String, Int> = {}
    var next: Int = 0
    params_to_env(def.params, &sym, &next)
    emit_expr(&code, &sym, &next, &fn_pcs, &patches_idx, &patches_name, def.body)
    array_push(&code, 20)                               // RET
}

fn emit_fn_list(code: inout Array,
                fn_pcs: inout Dict<String, Int>,
                patches_idx: inout Array, patches_name: inout Array,
                fns: FnDefList) {
    match fns {
        .FNil => (),
        .FCons(f, rest) => {
            emit_fn(&code, &fn_pcs, &patches_idx, &patches_name, f)
            emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name, rest)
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

fn serialize(code: Array, entry_pc: Int, locals_hint: Int) -> String {
    var s: String = "0\n" + int_to_str(entry_pc) + "\n"
        + int_to_str(locals_hint) + "\n"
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
    let prog: Program = parse_program(tokens)
    var code: Array = array_new(0)
    var fn_pcs: Dict<String, Int> = {}
    var patches_idx: Array = array_new(0)
    var patches_name: Array = array_new(3)

    // Emit the entry block first (a synthetic wrapper that
    // evaluates `main` and HALTs). Then all user fns.
    var entry_sym: Dict<String, Int> = {}
    var entry_next: Int = 0
    emit_expr(&code, &entry_sym, &entry_next, &fn_pcs, &patches_idx, &patches_name, prog.main)
    array_push(&code, 0)                                // HALT

    emit_fn_list(&code, &fn_pcs, &patches_idx, &patches_name, prog.fns)

    let n: Int = array_len(patches_idx)
    if n > 0 {
        resolve_one(&code, fn_pcs, patches_idx, patches_name, 0, n)
    }
    serialize(code, 0, 8)
}

fn main() -> Int {
    let src: String =
        "fn double(x) { x + x } fn add(a, b) { a + b } add(double(10), 5)"
    let text: String = compile_source(src)
    write_file("/tmp/emit_fn.embc", text)
    0
}
