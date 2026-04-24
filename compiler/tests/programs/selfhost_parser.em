// 60_parser_v1.em — Sessions 1+2 of parser-in-Ember.
//
// Session 1 (arithmetic): parse_atom / parse_mul / parse_add.
// Session 2 (full expr parser): parse_or → parse_and → parse_eq →
//   parse_add → parse_mul → parse_unary → parse_postfix →
//   parse_atom, plus if-else, shorthand variants, record literals,
//   direct calls, method calls (postfix-desugared), field access,
//   unary ! and &, parenthesized expressions, and Bool/Str/Var
//   atoms on top of the existing Int.
//
// Out of scope (Session 3): let/var, match, assign, multi-stmt
// blocks, fn defs, type defs, program top-level parsing.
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
        || s == "clos" || s == "for" || s == "in" || s == "spawn"
}

fn is_two_char_punct(two: String) -> Bool {
    two == "->" || two == "=>" || two == "==" || two == "!="
        || two == "&&" || two == "||" || two == "<=" || two == ">="
        || two == "::"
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
    } else if str_at(src, pos) == "\\" && pos + 1 < str_len(src) {
        // Escape sequence — skip the backslash and the next char
        // unconditionally. The bytes inside `body` get translated
        // by `unescape_str` after extraction.
        read_str_end(src, pos + 2)
    } else {
        read_str_end(src, pos + 1)
    }
}

// Translate a raw string body (the bytes between the opening and
// closing `"`) into the actual character sequence. Handles the
// escapes the language spec promises: `\n`, `\t`, `\r`, `\"`,
// `\\`. Anything else after `\` is kept as the literal char.
//
// This was missing for a long time. selfhost_parser used to keep
// raw escapes in the TStr body, which was fine for native runs
// (the native ember_checker parser unescapes its own source-level
// string literals) but broke the bootstrap path: when emberc
// compiles selfhost_parser through this lexer, every `"\n"` in
// the source ended up as the 2-char string `\n` in the bytecode
// pool, so `str_at(src, p) == "\n"` never matched and
// `skip_line_comment` consumed entire files.
fn unescape_str(s: String, i: Int, acc: String) -> String {
    if i >= str_len(s) {
        acc
    } else {
        let c = str_at(s, i)
        if c == "\\" && i + 1 < str_len(s) {
            let n = str_at(s, i + 1)
            let real: String =
                if n == "n" { "\n" }
                else if n == "t" { "\t" }
                else if n == "r" { "\r" }
                else if n == "\"" { "\"" }
                else if n == "\\" { "\\" }
                else { n }
            unescape_str(s, i + 2, acc + real)
        } else {
            unescape_str(s, i + 1, acc + c)
        }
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
        let raw = str_sub(src, pos + 1, end)
        let body: String = unescape_str(raw, 0, "")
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
    case EBool(Bool)
    case EStr(String)
    case EUnit
    case EVar(String)
    case EBinOp(String, EExpr, EExpr)
    case ENot(EExpr)
    case EBorrow(String)
    case EDeref(EExpr)                  // `*e` — read-through an inout
    case EIf(EExpr, EExpr, EExpr)
    case EField(EExpr, String)
    case ECall(String, EArgs)
    case EVariant(String, EArgs)        // shorthand `.Name(args)`
    case ERecordLit(String, EFields)
    case EMatch(EExpr, EArms)
    case EBlock(EStmtList)              // multi-stmt block (Session 3b)
    case EClos(String, EExpr)           // `clos(param) body`
    case EArray(EArgs)                  // `[a, b, c]` array literal
    case EFor(String, EExpr, EExpr)     // `for var in iter { body }`
    case ELambda(String, EExpr)         // `{ param in body }` — first param only
    case ESpawn(EExpr)                  // `spawn callee`
}

type EArgs {
    case ANil
    case ACons(EExpr, EArgs)
}

type EFields {
    case FNil
    case FCons(String, EExpr, EFields)
}

type EArms {
    case MNil
    case MCons(EPat, EExpr, EArms)
}

type EPat {
    case PWild
    case PBind(String)
    case PIntLit(Int)
    case PStrLit(String)
    case PVariant(String, EPatList)     // `.Name(sub_patterns)`
    case PRecord(String, EPatList)      // `Type { field, field, ... }`
                                        // — sub_patterns is a list of
                                        // PBind(field_name) nodes.
                                        // Drop forms (`field: pat`)
                                        // aren't preserved — only
                                        // bare `field` shorthand.
}

type EPatList {
    case PLNil
    case PLCons(EPat, EPatList)
}

// ─── Session 3b: statements, types, fn/type defs, program ────

type EStmt {
    case SLet(Bool, String, EExpr)
    case SLetAnn(Bool, String, ETy, EExpr)
    case SAssign(String, EExpr)
    case SExpr(EExpr)
}

type EStmtList {
    case SLNil
    case SLCons(EStmt, EStmtList)
}

// Types — kept minimal. Int/Bool/String/Unit collapse to
// TyNamed; inout is explicit. No generics in the AST (nested
// `<...>` is consumed opaquely and the outer name survives).
type ETy {
    case TyNamed(String)
    case TyUnit
    case TyInout(ETy)
}

type ETyList {
    case TyNil
    case TyCons(ETy, ETyList)
}

type ETyField = {
    name: String,
    ty:   ETy,
}

type ETyFieldList {
    case TfNil
    case TfCons(ETyField, ETyFieldList)
}

type EParam = {
    name: String,
    ty:   ETy,
}

type EParamList {
    case PmNil
    case PmCons(EParam, EParamList)
}

type EFnDef = {
    name:   String,
    params: EParamList,
    ret_ty: ETy,
    body:   EExpr,
}

type EVariant = {
    name:    String,
    payload: ETyList,
}

type EVariantList {
    case VNil
    case VCons(EVariant, EVariantList)
}

type ETypeDef {
    case TDefSum(String, EVariantList)
    case TDefRecord(String, ETyFieldList)
}

type EDecl {
    case DFn(EFnDef)
    case DType(ETypeDef)
}

type EDeclList {
    case DNil
    case DCons(EDecl, EDeclList)
}



// ═══ Parser result sums ═══════════════════════════════════

type ParseExpr {
    case POk(EExpr, TokenList)
    case PErr(String)
}

type ParseArgs {
    case AOk(EArgs, TokenList)
    case AErr(String)
}

type ParseFields {
    case FOk(EFields, TokenList)
    case FErr(String)
}

type ConsumeResult {
    case COk(TokenList)
    case CErr(String)
}

type ParsePat {
    case PPOk(EPat, TokenList)
    case PPErr(String)
}

type ParsePatList {
    case PLOk(EPatList, TokenList)
    case PLErr(String)
}

type ParseArms {
    case MsOk(EArms, TokenList)
    case MsErr(String)
}

type ParseTy {
    case TyOk(ETy, TokenList)
    case TyErr(String)
}

type ParseStmt {
    case StOk(EStmt, TokenList)
    case StErr(String)
}

type ParseStmts {
    case SsOk(EStmtList, TokenList)
    case SsErr(String)
}

type ParseParams {
    case PmOk(EParamList, TokenList)
    case PmErr(String)
}

type ParseFn {
    case FnOk(EFnDef, TokenList)
    case FnErr(String)
}

type ParseTypeDef {
    case TdOk(ETypeDef, TokenList)
    case TdErr(String)
}

type ParseVariants {
    case VsOk(EVariantList, TokenList)
    case VsErr(String)
}

type ParseTyList {
    case TlOk(ETyList, TokenList)
    case TlErr(String)
}

type ParseTyFields {
    case TfOk(ETyFieldList, TokenList)
    case TfErr(String)
}

type ParseProgram {
    case ProgOk(EDeclList, TokenList)
    case ProgErr(String)
}


// ═══ Small helpers ════════════════════════════════════════

fn consume_punct(tokens: TokenList, punct: String) -> ConsumeResult {
    match tokens {
        .TNil => ConsumeResult::CErr("expected '" + punct + "' at end"),
        .TCons(t, rest) => match t {
            .TPunct(s) => {
                if s == punct {
                    ConsumeResult::COk(rest)
                } else {
                    ConsumeResult::CErr("expected '" + punct + "', got '" + s + "'")
                }
            },
            _ => ConsumeResult::CErr("expected punctuation '" + punct + "'"),
        },
    }
}

// Lookahead predicate: are we looking at `<ident> :` (start of
// a record-lit field)?
fn is_field_start(tokens: TokenList) -> Bool {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(_) => match rest1 {
                .TCons(t2, _) => match t2 {
                    .TPunct(":") => true,
                    _            => false,
                },
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}


// ═══ Expression parser (precedence ladder) ════════════════

// parse_expr is the entry. Precedence (lowest → highest):
//   ||  <  &&  <  == != < <= > >=  <  + -  <  * /  <  unary  <  postfix

fn parse_expr(tokens: TokenList) -> ParseExpr { parse_or(tokens) }

fn parse_or(tokens: TokenList) -> ParseExpr {
    match parse_and(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_or_rest(lhs, rest),
    }
}
fn parse_or_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("||") => match parse_and(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_or_rest(EExpr::EBinOp("||", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
        _ => ParseExpr::POk(lhs, tokens),
    }
}

fn parse_and(tokens: TokenList) -> ParseExpr {
    match parse_eq(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_and_rest(lhs, rest),
    }
}
fn parse_and_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("&&") => match parse_eq(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_and_rest(EExpr::EBinOp("&&", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
        _ => ParseExpr::POk(lhs, tokens),
    }
}

fn parse_eq(tokens: TokenList) -> ParseExpr {
    match parse_add(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_eq_rest(lhs, rest),
    }
}
fn parse_eq_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("==") => parse_eq_step("==", lhs, rest),
            .TPunct("!=") => parse_eq_step("!=", lhs, rest),
            .TPunct("<")  => parse_eq_step("<",  lhs, rest),
            .TPunct("<=") => parse_eq_step("<=", lhs, rest),
            .TPunct(">")  => parse_eq_step(">",  lhs, rest),
            .TPunct(">=") => parse_eq_step(">=", lhs, rest),
            _ => ParseExpr::POk(lhs, tokens),
        },
        _ => ParseExpr::POk(lhs, tokens),
    }
}
fn parse_eq_step(op: String, lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match parse_add(tokens) {
        .PErr(m)        => ParseExpr::PErr(m),
        .POk(rhs, after) => parse_eq_rest(EExpr::EBinOp(op, lhs, rhs), after),
    }
}

fn parse_add(tokens: TokenList) -> ParseExpr {
    match parse_mul(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_add_rest(lhs, rest),
    }
}
fn parse_add_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("+") => match parse_mul(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_add_rest(EExpr::EBinOp("+", lhs, rhs), after),
            },
            .TPunct("-") => match parse_mul(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_add_rest(EExpr::EBinOp("-", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
        _ => ParseExpr::POk(lhs, tokens),
    }
}

fn parse_mul(tokens: TokenList) -> ParseExpr {
    match parse_unary(tokens) {
        .PErr(m)       => ParseExpr::PErr(m),
        .POk(lhs, rest) => parse_mul_rest(lhs, rest),
    }
}
fn parse_mul_rest(lhs: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("*") => match parse_unary(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_mul_rest(EExpr::EBinOp("*", lhs, rhs), after),
            },
            .TPunct("/") => match parse_unary(rest) {
                .PErr(m)         => ParseExpr::PErr(m),
                .POk(rhs, after)  => parse_mul_rest(EExpr::EBinOp("/", lhs, rhs), after),
            },
            _ => ParseExpr::POk(lhs, tokens),
        },
        _ => ParseExpr::POk(lhs, tokens),
    }
}

fn parse_unary(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("!") => match parse_unary(rest) {
                .PErr(m)    => ParseExpr::PErr(m),
                .POk(e, r)  => ParseExpr::POk(EExpr::ENot(e), r),
            },
            .TPunct("&") => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(name) => ParseExpr::POk(EExpr::EBorrow(name), rest2),
                    _ => ParseExpr::PErr("expected identifier after '&'"),
                },
                _ => ParseExpr::PErr("unexpected end after '&'"),
            },
            .TPunct("*") => match parse_unary(rest) {
                .PErr(m)    => ParseExpr::PErr(m),
                .POk(e, r)  => ParseExpr::POk(EExpr::EDeref(e), r),
            },
            .TPunct("-") => match parse_unary(rest) {
                .PErr(m)    => ParseExpr::PErr(m),
                .POk(e, r)  => ParseExpr::POk(
                    EExpr::EBinOp("-", EExpr::EInt(0), e), r),
            },
            _ => parse_postfix(tokens),
        },
        _ => parse_postfix(tokens),
    }
}


// ═══ Postfix (field access, method calls on any atom) ════

fn parse_postfix(tokens: TokenList) -> ParseExpr {
    match parse_atom(tokens) {
        .PErr(m)    => ParseExpr::PErr(m),
        .POk(e, r)  => parse_postfix_chain(e, r),
    }
}

fn parse_postfix_chain(e: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(".") => parse_postfix_dot(e, rest),
            _ => ParseExpr::POk(e, tokens),
        },
        _ => ParseExpr::POk(e, tokens),
    }
}

fn parse_postfix_dot(e: EExpr, tokens: TokenList) -> ParseExpr {
    // tokens is after the `.`. Expect an identifier, then either
    // `(args)` (method call) or nothing (field access).
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct("(") => parse_method_call(e, name, rest2),
                    _ => parse_postfix_chain(EExpr::EField(e, name), rest),
                },
                _ => parse_postfix_chain(EExpr::EField(e, name), rest),
            },
            _ => ParseExpr::PErr("expected identifier after '.'"),
        },
        _ => ParseExpr::PErr("unexpected end after '.'"),
    }
}

fn parse_method_call(recv: EExpr, method: String, tokens: TokenList) -> ParseExpr {
    // After the `(`. Desugar to ECall(method, recv :: args).
    match parse_args(tokens) {
        .AErr(m) => ParseExpr::PErr(m),
        .AOk(args, after) =>
            parse_postfix_chain(EExpr::ECall(method, EArgs::ACons(recv, args)), after),
    }
}


// ═══ Atom ═════════════════════════════════════════════════

fn parse_atom(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TNil => ParseExpr::PErr("unexpected end of input in atom"),
        .TCons(t, rest) => match t {
            .TInt(n)            => ParseExpr::POk(EExpr::EInt(n), rest),
            .TStr(s)            => ParseExpr::POk(EExpr::EStr(s), rest),
            .TKeyword("true")   => ParseExpr::POk(EExpr::EBool(true), rest),
            .TKeyword("false")  => ParseExpr::POk(EExpr::EBool(false), rest),
            .TKeyword("if")     => parse_if_expr(rest),
            .TKeyword("match")  => parse_match_expr(rest),
            .TKeyword("clos")   => parse_clos_expr(rest),
            .TKeyword("for")    => parse_for_expr(rest),
            .TKeyword("spawn")  => parse_spawn_expr(rest),
            .TPunct("(")        => parse_paren(rest),
            .TPunct("{")        => parse_block_body(rest),
            .TPunct("[")        => parse_array_lit(rest),
            .TPunct(".")        => parse_shorthand_variant(rest),
            .TIdent(name)       => parse_ident_atom(name, rest),
            _                   => ParseExpr::PErr("unexpected token in atom: " + show_token(t)),
        },
    }
}

fn show_token(t: Token) -> String {
    match t {
        .TKeyword(s) => "kw(" + s + ")",
        .TIdent(s)   => "id(" + s + ")",
        .TInt(n)     => "int(" + int_to_str(n) + ")",
        .TStr(s)     => "str(" + s + ")",
        .TPunct(s)   => "punct(" + s + ")",
        .TEof        => "eof",
    }
}

// `[ expr, expr, ... ]` — array literal. Reuses `parse_args`
// since its shape is the same comma-separated list, but the
// terminator is `]` instead of `)`.
fn parse_array_lit(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("]") => ParseExpr::POk(EExpr::EArray(EArgs::ANil), rest),
            _            => parse_array_elems(tokens),
        },
        _ => ParseExpr::PErr("unexpected end after '['"),
    }
}

fn parse_array_elems(tokens: TokenList) -> ParseExpr {
    match parse_expr(tokens) {
        .PErr(m)     => ParseExpr::PErr(m),
        .POk(e, r)   => match r {
            .TCons(t, rest) => match t {
                .TPunct(",") => match parse_array_elems(rest) {
                    .PErr(m)       => ParseExpr::PErr(m),
                    .POk(tail, r2) => match tail {
                        .EArray(tl) => ParseExpr::POk(
                            EExpr::EArray(EArgs::ACons(e, tl)), r2),
                        _ => ParseExpr::PErr("array: internal — expected EArray"),
                    },
                },
                .TPunct("]") => ParseExpr::POk(
                    EExpr::EArray(EArgs::ACons(e, EArgs::ANil)), rest),
                _ => ParseExpr::PErr("array: expected ',' or ']'"),
            },
            _ => ParseExpr::PErr("array: unexpected end"),
        },
    }
}

// `( expr )` or `( )` for Unit.
fn parse_paren(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParseExpr::POk(EExpr::EUnit, rest),
            _ => match parse_expr(tokens) {
                .PErr(m)     => ParseExpr::PErr(m),
                .POk(e, r)   => match consume_punct(r, ")") {
                    .COk(after)  => ParseExpr::POk(e, after),
                    .CErr(m)     => ParseExpr::PErr(m),
                },
            },
        },
        _ => ParseExpr::PErr("unexpected end after '('"),
    }
}

// `{ stmt* }` — multi-stmt block. Stmts are let/var, assign, or
// bare expression. The block's value is the last SExpr; if the
// last stmt is a binding or assign, the block's value is Unit.
// (We represent this uniformly as `EBlock(stmts)` and defer
// value-of-block determination to the pretty-printer / later
// consumers — the Rust checker/evaluator would fold to Seq/Let.)
fn parse_block_body(tokens: TokenList) -> ParseExpr {
    // `{ <params>? in <body> }` — lambda literal, distinguished
    // from a block by the presence of a `TKeyword("in")` in the
    // paramlist position. Accept shapes:
    //   { () in body }
    //   { name in body }
    //   { name: Ty in body }
    //   { name, name, ... in body }     (we only bind the first)
    //   { name: T1, name: T2 in body }  (ditto)
    if looks_like_lambda(tokens) {
        parse_lambda_literal(tokens)
    } else {
        match parse_stmts(tokens) {
            .SsErr(m)         => ParseExpr::PErr(m),
            .SsOk(stmts, r)   => match consume_punct(r, "}") {
                .COk(after)  => ParseExpr::POk(EExpr::EBlock(stmts), after),
                .CErr(m)     => ParseExpr::PErr(m),
            },
        }
    }
}

// Cheap lookahead: is there a `TKeyword("in")` before the matching
// `}` AND before any `;`, `{`, or other statement-separator? We
// also stop at any *other* TKeyword first — block-introducer
// keywords like `let`, `var`, `if`, `match`, `for`, `return`
// indicate statement-mode, and `for x in xs` would otherwise
// fool us into seeing the for's `in` as a lambda's `in`.
fn looks_like_lambda(tokens: TokenList) -> Bool {
    match tokens {
        .TCons(t, rest) => match t {
            .TKeyword("in")  => true,
            .TKeyword(_)     => false,
            .TPunct("}")     => false,
            .TPunct("{")     => false,
            .TPunct(";")     => false,
            _                => looks_like_lambda(rest),
        },
        _ => false,
    }
}

// Parse `<params>? in <body> }`. Returns an ELambda wrapping the
// first param (or "" if `()`). Body is a multi-stmt block: the
// native checker folds a single-expression body identically.
fn parse_lambda_literal(tokens: TokenList) -> ParseExpr {
    match parse_lambda_params(tokens) {
        .CErr(m)        => ParseExpr::PErr(m),
        .COk(after_in)  => match parse_stmts(after_in) {
            .SsErr(m)        => ParseExpr::PErr(m),
            .SsOk(stmts, rr) => match consume_punct(rr, "}") {
                .CErr(m)  => ParseExpr::PErr(m),
                .COk(aft) => ParseExpr::POk(
                    EExpr::ELambda(
                        lambda_first_name(tokens),
                        EExpr::EBlock(stmts)),
                    aft),
            },
        },
    }
}

// Pull the first param's name (or "" for `()`) without mutating
// state. Re-walks the tokens — cheap because paramlists are short.
fn lambda_first_name(tokens: TokenList) -> String {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("(") => "",
            .TIdent(n)   => n,
            .TKeyword("in") => "",
            _            => lambda_first_name(rest),
        },
        _ => "",
    }
}

fn parse_lambda_first_param(tokens: TokenList) -> ConsumeResult {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("(") => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(")") => ConsumeResult::COk(rest2),
                    _            => ConsumeResult::CErr("paren lambda param"),
                },
                _ => ConsumeResult::CErr("lambda: bad paren param"),
            },
            .TIdent(_) => ConsumeResult::COk(rest),
            _          => ConsumeResult::CErr("lambda: no params"),
        },
        _ => ConsumeResult::CErr("lambda: empty"),
    }
}

fn parse_lambda_first_param_name(tokens: TokenList) -> ConsumeResult {
    match tokens {
        .TCons(t, _) => match t {
            .TIdent(_)   => ConsumeResult::COk(tokens),
            .TPunct("(") => ConsumeResult::COk(tokens),
            _            => ConsumeResult::CErr("no name"),
        },
        _ => ConsumeResult::CErr("empty"),
    }
}

// Consume the paramlist up to and including `TKeyword("in")`.
// We don't care about the shape beyond that — the body follows.
fn parse_lambda_params(tokens: TokenList) -> ConsumeResult {
    match tokens {
        .TNil => ConsumeResult::CErr("lambda: unterminated params"),
        .TCons(t, rest) => match t {
            .TKeyword("in") => ConsumeResult::COk(rest),
            _               => parse_lambda_params(rest),
        },
    }
}

// `for <var>(: T)? in <iter> { <body> }`. Accepts a bare ident or
// `ident : type`; the type annotation is parsed and discarded.
fn parse_for_expr(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(vname) => {
                let after_ann: TokenList = skip_for_type_ann(rest1)
                match consume_kw(after_ann, "in") {
                    .CErr(m)    => ParseExpr::PErr(m),
                    .COk(after) => match parse_expr(after) {
                        .PErr(m)      => ParseExpr::PErr(m),
                        .POk(iter, r) => match consume_punct(r, "{") {
                            .CErr(m)     => ParseExpr::PErr(m),
                            .COk(body_r) => match parse_stmts(body_r) {
                                .SsErr(m)       => ParseExpr::PErr(m),
                                .SsOk(stmts, rr) => match consume_punct(rr, "}") {
                                    .CErr(m)  => ParseExpr::PErr(m),
                                    .COk(aft) => ParseExpr::POk(
                                        EExpr::EFor(vname, iter,
                                            EExpr::EBlock(stmts)), aft),
                                },
                            },
                        },
                    },
                }
            },
            _ => ParseExpr::PErr("for: expected loop variable name"),
        },
        _ => ParseExpr::PErr("for: unexpected end"),
    }
}

fn skip_for_type_ann(tokens: TokenList) -> TokenList {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(":") => match parse_type(rest) {
                .TyErr(_)   => rest,
                .TyOk(_, r) => r,
            },
            _ => tokens,
        },
        _ => tokens,
    }
}

fn consume_kw(tokens: TokenList, kw: String) -> ConsumeResult {
    match tokens {
        .TCons(t, rest) => match t {
            .TKeyword(s) => {
                if s == kw {
                    ConsumeResult::COk(rest)
                } else {
                    ConsumeResult::CErr("expected keyword '" + kw + "', got '" + s + "'")
                }
            },
            _ => ConsumeResult::CErr("expected keyword '" + kw + "'"),
        },
        _ => ConsumeResult::CErr("unexpected end; expected keyword '" + kw + "'"),
    }
}

// `spawn <atom>` — spawns a fn-valued expression on its own
// thread. The callee is an atom (a bare ident or parenthesized
// expression), not a full chained expression, which matches the
// native parser's handling.
fn parse_spawn_expr(tokens: TokenList) -> ParseExpr {
    match parse_atom(tokens) {
        .PErr(m)    => ParseExpr::PErr(m),
        .POk(e, r)  => ParseExpr::POk(EExpr::ESpawn(e), r),
    }
}

// `.Name` or `.Name(args)`.
fn parse_shorthand_variant(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct("(") => match parse_args(rest2) {
                        .AErr(m)           => ParseExpr::PErr(m),
                        .AOk(args, after)  => ParseExpr::POk(EExpr::EVariant(name, args), after),
                    },
                    _ => ParseExpr::POk(EExpr::EVariant(name, EArgs::ANil), rest),
                },
                _ => ParseExpr::POk(EExpr::EVariant(name, EArgs::ANil), rest),
            },
            _ => ParseExpr::PErr("expected variant name after '.'"),
        },
        _ => ParseExpr::PErr("unexpected end after '.'"),
    }
}

// `name` | `name(args)` | `name(field: v, ...)` | `name::Variant(args)`.
fn parse_ident_atom(name: String, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("(")  => parse_ident_paren(name, rest),
            .TPunct("::") => parse_qualified_variant(rest),
            _             => ParseExpr::POk(EExpr::EVar(name), tokens),
        },
        _ => ParseExpr::POk(EExpr::EVar(name), tokens),
    }
}

// `<ty>::<variant>` or `<ty>::<variant>(args)`, and the 3-segment
// `<mod>::<ty>::<variant>(args)` form introduced by Phase 11
// module namespacing. The head ident is already consumed; here we
// read the second segment and, if followed by another `::`, treat
// the first two as `mod::Ty` and pull the real variant name from
// the third. Our AST collapses all of these to the shorthand
// EVariant form used by `.Variant(args)` since the type prefix
// isn't carried in this tree.
fn parse_qualified_variant(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(second) => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct("::") => parse_qualified_variant(rest2),
                    .TPunct("(")  => match parse_args(rest2) {
                        .AErr(m)           => ParseExpr::PErr(m),
                        .AOk(args, after)  => ParseExpr::POk(EExpr::EVariant(second, args), after),
                    },
                    _ => ParseExpr::POk(EExpr::EVariant(second, EArgs::ANil), rest),
                },
                _ => ParseExpr::POk(EExpr::EVariant(second, EArgs::ANil), rest),
            },
            _ => ParseExpr::PErr("expected variant name after '::'"),
        },
        _ => ParseExpr::PErr("unexpected end after '::'"),
    }
}

fn parse_ident_paren(name: String, tokens: TokenList) -> ParseExpr {
    // `name(...)` — is_field_start peek distinguishes record lit
    // (first token is `<ident> :`) from direct call.
    if is_field_start(tokens) {
        match parse_fields(tokens) {
            .FErr(m)           => ParseExpr::PErr(m),
            .FOk(fields, after) => ParseExpr::POk(EExpr::ERecordLit(name, fields), after),
        }
    } else {
        match parse_args(tokens) {
            .AErr(m)         => ParseExpr::PErr(m),
            .AOk(args, after) => ParseExpr::POk(EExpr::ECall(name, args), after),
        }
    }
}


// ═══ clos(param) body ═════════════════════════════════════

fn parse_clos_expr(tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TPunct("(") => match rest1 {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(param) => match rest2 {
                        .TCons(t3, rest3) => match t3 {
                            .TPunct(")") => match parse_expr(rest3) {
                                .PErr(m)         => ParseExpr::PErr(m),
                                .POk(body, aft)  => ParseExpr::POk(
                                    EExpr::EClos(param, body), aft),
                            },
                            _ => ParseExpr::PErr("clos: expected ')' after param"),
                        },
                        _ => ParseExpr::PErr("clos: unexpected end after param"),
                    },
                    _ => ParseExpr::PErr("clos: expected param name"),
                },
                _ => ParseExpr::PErr("clos: unexpected end after '('"),
            },
            _ => ParseExpr::PErr("clos: expected '('"),
        },
        _ => ParseExpr::PErr("clos: unexpected end"),
    }
}


// ═══ if expression ════════════════════════════════════════

fn parse_if_expr(tokens: TokenList) -> ParseExpr {
    match parse_expr(tokens) {
        .PErr(m)            => ParseExpr::PErr(m),
        .POk(cond, after_c)  => match parse_atom(after_c) {
            // parse_atom handles `{ ... }` as a block.
            .PErr(m)             => ParseExpr::PErr(m),
            .POk(then_e, after_t) => parse_if_else(cond, then_e, after_t),
        },
    }
}

fn parse_if_else(cond: EExpr, then_e: EExpr, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TKeyword("else") => match parse_atom(rest) {
                // The else branch is `{ ... }` or another `if`; parse_atom handles both.
                .PErr(m)             => ParseExpr::PErr(m),
                .POk(else_e, after)   => ParseExpr::POk(EExpr::EIf(cond, then_e, else_e), after),
            },
            _ => ParseExpr::POk(EExpr::EIf(cond, then_e, EExpr::EUnit), tokens),
        },
        _ => ParseExpr::POk(EExpr::EIf(cond, then_e, EExpr::EUnit), tokens),
    }
}


// ═══ match expression ═════════════════════════════════════
//
// Grammar: `match <expr> { <pat> => <expr> (,|;)? ... }`.
// An arm body is a single expression (which may itself be a block
// via the `{ ... }` atom handler). Separators between arms are
// optional comma or semicolon, matching the Rust parser's style.

fn parse_match_expr(tokens: TokenList) -> ParseExpr {
    match parse_expr(tokens) {
        .PErr(m)           => ParseExpr::PErr(m),
        .POk(scrut, after)  => match consume_punct(after, "{") {
            .CErr(m)          => ParseExpr::PErr(m),
            .COk(after_open)  => match parse_arms(after_open) {
                .MsErr(m)            => ParseExpr::PErr(m),
                .MsOk(arms, after_a) => match consume_punct(after_a, "}") {
                    .CErr(m)     => ParseExpr::PErr(m),
                    .COk(after)  => ParseExpr::POk(EExpr::EMatch(scrut, arms), after),
                },
            },
        },
    }
}

fn parse_arms(tokens: TokenList) -> ParseArms {
    // Zero or more arms; stops at `}`.
    match tokens {
        .TCons(t, _) => match t {
            .TPunct("}") => ParseArms::MsOk(EArms::MNil, tokens),
            _            => parse_arms_one(tokens),
        },
        _ => ParseArms::MsErr("unexpected end in match arms"),
    }
}

fn parse_arms_one(tokens: TokenList) -> ParseArms {
    match parse_pattern(tokens) {
        .PPErr(m)       => ParseArms::MsErr(m),
        .PPOk(pat, aft) => match consume_punct(aft, "=>") {
            .CErr(m)     => ParseArms::MsErr(m),
            .COk(after)  => match parse_expr(after) {
                .PErr(m)      => ParseArms::MsErr(m),
                .POk(body, r) => parse_arms_sep(pat, body, r),
            },
        },
    }
}

fn parse_arms_sep(pat: EPat, body: EExpr, tokens: TokenList) -> ParseArms {
    // Optional `,` or `;` between arms. Either way, continue with
    // parse_arms which stops at `}`.
    let continue_with = match tokens {
        .TCons(t, rest) => match t {
            .TPunct(",") => rest,
            .TPunct(";") => rest,
            _            => tokens,
        },
        _ => tokens,
    }
    match parse_arms(continue_with) {
        .MsErr(m)          => ParseArms::MsErr(m),
        .MsOk(more, after) => ParseArms::MsOk(EArms::MCons(pat, body, more), after),
    }
}


// ═══ Pattern parser ═══════════════════════════════════════
//
// Supports: `_`, identifiers (Bind), integer and string literals,
// and shorthand variant patterns `.Name` / `.Name(sub_patterns)`.
// Multi-case arms (`1 | 2 | 3 =>`) are NOT supported; each arm
// takes exactly one pattern.

fn parse_pattern(tokens: TokenList) -> ParsePat {
    match tokens {
        .TNil => ParsePat::PPErr("unexpected end in pattern"),
        .TCons(t, rest) => match t {
            .TInt(n)    => ParsePat::PPOk(EPat::PIntLit(n), rest),
            .TStr(s)    => ParsePat::PPOk(EPat::PStrLit(s), rest),
            .TPunct(".") => parse_variant_pattern(rest),
            .TIdent(name) => {
                if name == "_" {
                    // Underscore arrives as a raw ident in our lexer
                    // because _ is alnum per is_alnum_.
                    ParsePat::PPOk(EPat::PWild, rest)
                } else {
                    // `Name(...)` → variant pattern without the
                    // leading dot (used by sum-type arms like
                    // `Occupied(v) =>`). `Name { ... }` → record
                    // destructure, which we swallow as PVariant
                    // with no sub-binds since this AST doesn't
                    // carry a separate record-pattern node and
                    // emberc-v2 drops this form at the bridge.
                    match rest {
                        .TCons(t2, rest2) => match t2 {
                            .TPunct("(") => match parse_pat_list(rest2) {
                                .PLErr(m)          => ParsePat::PPErr(m),
                                .PLOk(subs, after) => ParsePat::PPOk(
                                    EPat::PVariant(name, subs), after),
                            },
                            .TPunct("{") => match parse_record_pat_fields(rest2) {
                                .PLErr(m)          => ParsePat::PPErr(m),
                                .PLOk(subs, after) => ParsePat::PPOk(
                                    EPat::PRecord(name, subs), after),
                            },
                            _ => ParsePat::PPOk(EPat::PBind(name), rest),
                        },
                        _ => ParsePat::PPOk(EPat::PBind(name), rest),
                    }
                }
            },
            _ => ParsePat::PPErr("expected pattern"),
        },
    }
}

// Parse the `{ field, field, ... }` body of a record-destructure
// pattern. Each `field` becomes a `PBind(field_name)` so the
// emerc bridge can desugar `Type { x, y }` into a chain of
// EField projections. The drop form (`field: pat`) isn't
// preserved here yet — only bare `field` shorthand is consumed.
// Trailing comma is allowed.
fn parse_record_pat_fields(tokens: TokenList) -> ParsePatList {
    match tokens {
        .TNil => ParsePatList::PLErr("unexpected end in record pattern"),
        .TCons(t, rest) => match t {
            .TPunct("}") => ParsePatList::PLOk(EPatList::PLNil, rest),
            .TIdent(name) => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(",") => match parse_record_pat_fields(rest2) {
                        .PLErr(m)          => ParsePatList::PLErr(m),
                        .PLOk(more, after) => ParsePatList::PLOk(
                            EPatList::PLCons(EPat::PBind(name), more), after),
                    },
                    .TPunct("}") => ParsePatList::PLOk(
                        EPatList::PLCons(EPat::PBind(name), EPatList::PLNil), rest2),
                    _ => ParsePatList::PLErr("expected ',' or '}' in record pattern"),
                },
                _ => ParsePatList::PLErr("unexpected end in record pattern"),
            },
            _ => ParsePatList::PLErr("expected field name or '}' in record pattern"),
        },
    }
}

fn parse_variant_pattern(tokens: TokenList) -> ParsePat {
    // tokens is after the leading `.`. Expect an ident, optionally
    // followed by `(<sub-patterns>)`.
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct("(") => match parse_pat_list(rest2) {
                        .PLErr(m)           => ParsePat::PPErr(m),
                        .PLOk(subs, after)  => ParsePat::PPOk(EPat::PVariant(name, subs), after),
                    },
                    _ => ParsePat::PPOk(EPat::PVariant(name, EPatList::PLNil), rest),
                },
                _ => ParsePat::PPOk(EPat::PVariant(name, EPatList::PLNil), rest),
            },
            _ => ParsePat::PPErr("expected variant name after '.'"),
        },
        _ => ParsePat::PPErr("unexpected end after '.'"),
    }
}

fn parse_pat_list(tokens: TokenList) -> ParsePatList {
    // After `(`. Parse comma-separated patterns until `)`, which
    // we consume.
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParsePatList::PLOk(EPatList::PLNil, rest),
            _            => parse_pat_list_one(tokens),
        },
        _ => ParsePatList::PLErr("unexpected end in pattern list"),
    }
}

fn parse_pat_list_one(tokens: TokenList) -> ParsePatList {
    match parse_pattern(tokens) {
        .PPErr(m)      => ParsePatList::PLErr(m),
        .PPOk(p, r)    => match r {
            .TCons(t, rest) => match t {
                .TPunct(",") => match parse_pat_list(rest) {
                    .PLErr(m)            => ParsePatList::PLErr(m),
                    .PLOk(more, after)   => ParsePatList::PLOk(EPatList::PLCons(p, more), after),
                },
                .TPunct(")") => ParsePatList::PLOk(EPatList::PLCons(p, EPatList::PLNil), rest),
                _            => ParsePatList::PLErr("expected ',' or ')' in pattern list"),
            },
            _ => ParsePatList::PLErr("unexpected end after pattern"),
        },
    }
}


// ═══ Args / Fields ═══════════════════════════════════════

// parse_args assumes we're AFTER the `(`; it consumes the closing
// `)` before returning. Accepts an empty list.
fn parse_args(tokens: TokenList) -> ParseArgs {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParseArgs::AOk(EArgs::ANil, rest),
            _            => parse_args_one(tokens),
        },
        _ => ParseArgs::AErr("unexpected end in args"),
    }
}

fn parse_args_one(tokens: TokenList) -> ParseArgs {
    match parse_expr(tokens) {
        .PErr(m)      => ParseArgs::AErr(m),
        .POk(arg, r)  => match r {
            .TCons(t, rest) => match t {
                .TPunct(",") => match parse_args(rest) {
                    .AErr(m)          => ParseArgs::AErr(m),
                    .AOk(more, after)  => ParseArgs::AOk(EArgs::ACons(arg, more), after),
                },
                .TPunct(")") => ParseArgs::AOk(EArgs::ACons(arg, EArgs::ANil), rest),
                _            => ParseArgs::AErr("expected ',' or ')' in args"),
            },
            _ => ParseArgs::AErr("unexpected end after arg"),
        },
    }
}

fn parse_fields(tokens: TokenList) -> ParseFields {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParseFields::FOk(EFields::FNil, rest),
            _            => parse_fields_one(tokens),
        },
        _ => ParseFields::FErr("unexpected end in fields"),
    }
}

fn parse_fields_one(tokens: TokenList) -> ParseFields {
    // Expect: ident : expr [ , | ) ]
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(fname) => match rest1 {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(":") => match parse_expr(rest2) {
                        .PErr(m)         => ParseFields::FErr(m),
                        .POk(fexpr, r)   => match r {
                            .TCons(t3, rest3) => match t3 {
                                .TPunct(",") => match parse_fields(rest3) {
                                    .FErr(m)           => ParseFields::FErr(m),
                                    .FOk(more, after)  =>
                                        ParseFields::FOk(EFields::FCons(fname, fexpr, more), after),
                                },
                                .TPunct(")") =>
                                    ParseFields::FOk(EFields::FCons(fname, fexpr, EFields::FNil), rest3),
                                _ => ParseFields::FErr("expected ',' or ')' in fields"),
                            },
                            _ => ParseFields::FErr("unexpected end in fields"),
                        },
                    },
                    _ => ParseFields::FErr("expected ':' after field name"),
                },
                _ => ParseFields::FErr("unexpected end after field name"),
            },
            _ => ParseFields::FErr("expected field name"),
        },
        _ => ParseFields::FErr("unexpected end in fields"),
    }
}


// ═══ Type parser ══════════════════════════════════════════

fn parse_type(tokens: TokenList) -> ParseTy {
    match tokens {
        .TNil => ParseTy::TyErr("unexpected end in type"),
        .TCons(t, rest) => match t {
            .TKeyword("inout") => match parse_type(rest) {
                .TyErr(m)         => ParseTy::TyErr(m),
                .TyOk(inner, aft) => ParseTy::TyOk(ETy::TyInout(inner), aft),
            },
            .TPunct("(") => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(")") => ParseTy::TyOk(ETy::TyUnit, rest2),
                    _            => ParseTy::TyErr("expected ')' in unit type"),
                },
                _ => ParseTy::TyErr("unexpected end after '('"),
            },
            .TIdent(name) => parse_named_type(name, rest),
            _ => ParseTy::TyErr("expected type"),
        },
    }
}

fn parse_named_type(name: String, tokens: TokenList) -> ParseTy {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(".") => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(sub) => parse_named_type(name + "." + sub, rest2),
                    _            => ParseTy::TyErr("expected name after '.'"),
                },
                _ => ParseTy::TyErr("unexpected end after '.'"),
            },
            .TPunct("<") => skip_generic_args(rest, 1, name),
            // `Fn(T1, T2, ...) -> R` — closure/function type. We
            // don't model Fn structurally in this AST, so consume
            // the arg-list and `-> R` tail and flatten to
            // TyNamed("Fn"). That loses arity/signature detail but
            // is enough for the bridge, which drops all param
            // types anyway.
            .TPunct("(") => {
                if name == "Fn" {
                    match skip_fn_ty_sig(rest) {
                        .CErr(m)    => ParseTy::TyErr(m),
                        .COk(after) => ParseTy::TyOk(ETy::TyNamed("Fn"), after),
                    }
                } else {
                    ParseTy::TyOk(ETy::TyNamed(name), tokens)
                }
            },
            _            => ParseTy::TyOk(ETy::TyNamed(name), tokens),
        },
        _ => ParseTy::TyOk(ETy::TyNamed(name), tokens),
    }
}

// Consume `T1, T2, ...) -> R` (we're already past the opening
// `(`). Discards everything — the caller has already committed
// to emitting TyNamed("Fn").
fn skip_fn_ty_sig(tokens: TokenList) -> ConsumeResult {
    match skip_to_close_paren(tokens, 1) {
        .CErr(m)    => ConsumeResult::CErr(m),
        .COk(after) => match after {
            .TCons(t, rest) => match t {
                .TPunct("->") => match parse_type(rest) {
                    .TyErr(m)   => ConsumeResult::CErr(m),
                    .TyOk(_, r) => ConsumeResult::COk(r),
                },
                // No `-> R` — treat as Fn returning Unit.
                _ => ConsumeResult::COk(after),
            },
            _ => ConsumeResult::COk(after),
        },
    }
}

fn skip_to_close_paren(tokens: TokenList, depth: Int) -> ConsumeResult {
    if depth == 0 {
        ConsumeResult::COk(tokens)
    } else {
        match tokens {
            .TNil => ConsumeResult::CErr("unterminated '(' in Fn type"),
            .TCons(t, rest) => match t {
                .TPunct("(") => skip_to_close_paren(rest, depth + 1),
                .TPunct(")") => skip_to_close_paren(rest, depth - 1),
                _            => skip_to_close_paren(rest, depth),
            },
        }
    }
}

// Consume balanced `<...>` generic args and produce TyNamed(name).
// We don't model generic instantiation; the outer name is what
// matters for the checker-in-Ember's purposes (if it's ever built).
fn skip_generic_args(tokens: TokenList, depth: Int, name: String) -> ParseTy {
    if depth == 0 {
        ParseTy::TyOk(ETy::TyNamed(name), tokens)
    } else {
        match tokens {
            .TNil => ParseTy::TyErr("unterminated generic args"),
            .TCons(t, rest) => match t {
                .TPunct("<") => skip_generic_args(rest, depth + 1, name),
                .TPunct(">") => skip_generic_args(rest, depth - 1, name),
                _            => skip_generic_args(rest, depth, name),
            },
        }
    }
}


// ═══ Statement parser ═════════════════════════════════════

fn looks_like_assign(tokens: TokenList) -> Bool {
    match tokens {
        .TCons(t1, rest) => match t1 {
            .TIdent(_) => match rest {
                .TCons(t2, _) => match t2 {
                    .TPunct("=") => true,
                    _            => false,
                },
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

fn parse_stmts(tokens: TokenList) -> ParseStmts {
    match tokens {
        .TCons(t, _) => match t {
            .TPunct("}") => ParseStmts::SsOk(EStmtList::SLNil, tokens),
            _            => parse_stmts_one(tokens),
        },
        _ => ParseStmts::SsErr("unexpected end in block"),
    }
}

fn parse_stmts_one(tokens: TokenList) -> ParseStmts {
    match parse_stmt(tokens) {
        .StErr(m)        => ParseStmts::SsErr(m),
        .StOk(s, after)  => match parse_stmts(maybe_skip_semi(after)) {
            .SsErr(m)         => ParseStmts::SsErr(m),
            .SsOk(more, aft)  => ParseStmts::SsOk(EStmtList::SLCons(s, more), aft),
        },
    }
}

fn maybe_skip_semi(tokens: TokenList) -> TokenList {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(";") => rest,
            _            => tokens,
        },
        _ => tokens,
    }
}

fn parse_stmt(tokens: TokenList) -> ParseStmt {
    match tokens {
        .TNil => ParseStmt::StErr("unexpected end in stmt"),
        .TCons(t, rest) => match t {
            .TKeyword("let") => parse_let_stmt(false, rest),
            .TKeyword("var") => parse_let_stmt(true,  rest),
            _ => {
                if looks_like_assign(tokens) {
                    parse_assign_stmt(tokens)
                } else {
                    parse_expr_stmt(tokens)
                }
            },
        },
    }
}

fn parse_let_stmt(mutable: Bool, tokens: TokenList) -> ParseStmt {
    // Expect: <ident> (: <type>)? = <expr>
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => parse_let_rest(mutable, name, rest),
            _ => ParseStmt::StErr("expected name after let/var"),
        },
        _ => ParseStmt::StErr("unexpected end after let/var"),
    }
}

fn parse_let_rest(mutable: Bool, name: String, tokens: TokenList) -> ParseStmt {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(":") => match parse_type(rest) {
                .TyErr(m)     => ParseStmt::StErr(m),
                .TyOk(ty, r)  => match consume_punct(r, "=") {
                    .CErr(m)     => ParseStmt::StErr(m),
                    .COk(after)  => match parse_expr(after) {
                        .PErr(m)     => ParseStmt::StErr(m),
                        .POk(e, aft) => ParseStmt::StOk(
                            EStmt::SLetAnn(mutable, name, ty, e), aft),
                    },
                },
            },
            .TPunct("=") => match parse_expr(rest) {
                .PErr(m)     => ParseStmt::StErr(m),
                .POk(e, aft) => ParseStmt::StOk(
                    EStmt::SLet(mutable, name, e), aft),
            },
            _ => ParseStmt::StErr("expected ':' or '=' after let name"),
        },
        _ => ParseStmt::StErr("unexpected end after let name"),
    }
}

fn parse_assign_stmt(tokens: TokenList) -> ParseStmt {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(name) => match consume_punct(rest1, "=") {
                .CErr(m)     => ParseStmt::StErr(m),
                .COk(after)  => match parse_expr(after) {
                    .PErr(m)     => ParseStmt::StErr(m),
                    .POk(e, aft) => ParseStmt::StOk(EStmt::SAssign(name, e), aft),
                },
            },
            _ => ParseStmt::StErr("expected ident in assign"),
        },
        _ => ParseStmt::StErr("unexpected end"),
    }
}

fn parse_expr_stmt(tokens: TokenList) -> ParseStmt {
    match parse_expr(tokens) {
        .PErr(m)     => ParseStmt::StErr(m),
        .POk(e, aft) => ParseStmt::StOk(EStmt::SExpr(e), aft),
    }
}


// ═══ Fn def ═══════════════════════════════════════════════

fn parse_fn_def(tokens: TokenList) -> ParseFn {
    // Preconditions: caller has already consumed `fn`.
    // Expect: <ident> ( <params> ) (-> <type>)? { <body> }
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => parse_fn_tail(name, rest),
            _ => ParseFn::FnErr("expected fn name"),
        },
        _ => ParseFn::FnErr("unexpected end after 'fn'"),
    }
}

fn parse_fn_tail(name: String, tokens: TokenList) -> ParseFn {
    match consume_punct(tokens, "(") {
        .CErr(m)     => ParseFn::FnErr(m),
        .COk(after)  => match parse_params(after) {
            .PmErr(m)         => ParseFn::FnErr(m),
            .PmOk(params, r)  => parse_fn_ret(name, params, r),
        },
    }
}

fn parse_fn_ret(name: String, params: EParamList, tokens: TokenList) -> ParseFn {
    // Optional `-> <type>`; default is Unit.
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("->") => match parse_type(rest) {
                .TyErr(m)     => ParseFn::FnErr(m),
                .TyOk(ty, r)  => parse_fn_body(name, params, ty, r),
            },
            _ => parse_fn_body(name, params, ETy::TyUnit, tokens),
        },
        _ => ParseFn::FnErr("unexpected end in fn signature"),
    }
}

fn parse_fn_body(name: String, params: EParamList, ret_ty: ETy, tokens: TokenList) -> ParseFn {
    // Body is a block.
    match consume_punct(tokens, "{") {
        .CErr(m)    => ParseFn::FnErr(m),
        .COk(after) => match parse_block_body(after) {
            .PErr(m)       => ParseFn::FnErr(m),
            .POk(body, r)  => ParseFn::FnOk(
                EFnDef(name: name, params: params, ret_ty: ret_ty, body: body),
                r
            ),
        },
    }
}

fn parse_params(tokens: TokenList) -> ParseParams {
    // After `(`. Zero or more `name: type` separated by `,`.
    // Consumes the closing `)`.
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParseParams::PmOk(EParamList::PmNil, rest),
            _            => parse_params_one(tokens),
        },
        _ => ParseParams::PmErr("unexpected end in params"),
    }
}

fn parse_params_one(tokens: TokenList) -> ParseParams {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(pname) => match consume_punct(rest1, ":") {
                .CErr(m)     => ParseParams::PmErr(m),
                .COk(after)  => match parse_type(after) {
                    .TyErr(m)     => ParseParams::PmErr(m),
                    .TyOk(pty, r) => match r {
                        .TCons(t2, rest2) => match t2 {
                            .TPunct(",") => match parse_params(rest2) {
                                .PmErr(m)         => ParseParams::PmErr(m),
                                .PmOk(more, aft)  => ParseParams::PmOk(
                                    EParamList::PmCons(
                                        EParam(name: pname, ty: pty), more),
                                    aft),
                            },
                            .TPunct(")") => ParseParams::PmOk(
                                EParamList::PmCons(
                                    EParam(name: pname, ty: pty),
                                    EParamList::PmNil),
                                rest2),
                            _ => ParseParams::PmErr("expected ',' or ')' in params"),
                        },
                        _ => ParseParams::PmErr("unexpected end after param"),
                    },
                },
            },
            _ => ParseParams::PmErr("expected param name"),
        },
        _ => ParseParams::PmErr("unexpected end in params"),
    }
}


// ═══ Type def ═════════════════════════════════════════════

fn parse_type_def(tokens: TokenList) -> ParseTypeDef {
    // Preconditions: caller has already consumed `type`.
    // Two forms:
    //   `type Name { case V(Ty)... }`        → sum
    //   `type Name = { field: Ty, ... }`     → record
    match tokens {
        .TCons(t, rest) => match t {
            .TIdent(name) => parse_type_def_tail(name, rest),
            _ => ParseTypeDef::TdErr("expected type name"),
        },
        _ => ParseTypeDef::TdErr("unexpected end after 'type'"),
    }
}

fn parse_type_def_tail(name: String, tokens: TokenList) -> ParseTypeDef {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("=") => match consume_punct(rest, "{") {
                .CErr(m)     => ParseTypeDef::TdErr(m),
                .COk(after)  => parse_record_def(name, after),
            },
            .TPunct("{") => parse_sum_def(name, rest),
            _ => ParseTypeDef::TdErr("expected '=' or '{' in type def"),
        },
        _ => ParseTypeDef::TdErr("unexpected end in type def"),
    }
}

fn parse_record_def(name: String, tokens: TokenList) -> ParseTypeDef {
    match parse_ty_fields(tokens) {
        .TfErr(m)        => ParseTypeDef::TdErr(m),
        .TfOk(fields, r) => match consume_punct(r, "}") {
            .CErr(m)    => ParseTypeDef::TdErr(m),
            .COk(after) => ParseTypeDef::TdOk(
                ETypeDef::TDefRecord(name, fields), after),
        },
    }
}

fn parse_ty_fields(tokens: TokenList) -> ParseTyFields {
    match tokens {
        .TCons(t, _) => match t {
            .TPunct("}") => ParseTyFields::TfOk(ETyFieldList::TfNil, tokens),
            _            => parse_ty_fields_one(tokens),
        },
        _ => ParseTyFields::TfErr("unexpected end in ty fields"),
    }
}

fn parse_ty_fields_one(tokens: TokenList) -> ParseTyFields {
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(fname) => match consume_punct(rest1, ":") {
                .CErr(m)     => ParseTyFields::TfErr(m),
                .COk(after)  => match parse_type(after) {
                    .TyErr(m)     => ParseTyFields::TfErr(m),
                    .TyOk(fty, r) => {
                        let r2 = maybe_skip_comma(r)
                        match parse_ty_fields(r2) {
                            .TfErr(m)         => ParseTyFields::TfErr(m),
                            .TfOk(more, aft)  => ParseTyFields::TfOk(
                                ETyFieldList::TfCons(
                                    ETyField(name: fname, ty: fty), more),
                                aft),
                        }
                    },
                },
            },
            _ => ParseTyFields::TfErr("expected field name"),
        },
        _ => ParseTyFields::TfErr("unexpected end in ty fields"),
    }
}

fn maybe_skip_comma(tokens: TokenList) -> TokenList {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(",") => rest,
            _            => tokens,
        },
        _ => tokens,
    }
}

fn parse_sum_def(name: String, tokens: TokenList) -> ParseTypeDef {
    match parse_variants(tokens) {
        .VsErr(m)     => ParseTypeDef::TdErr(m),
        .VsOk(vs, r)  => match consume_punct(r, "}") {
            .CErr(m)    => ParseTypeDef::TdErr(m),
            .COk(after) => ParseTypeDef::TdOk(
                ETypeDef::TDefSum(name, vs), after),
        },
    }
}

fn parse_variants(tokens: TokenList) -> ParseVariants {
    match tokens {
        .TCons(t, _) => match t {
            .TPunct("}")       => ParseVariants::VsOk(EVariantList::VNil, tokens),
            .TKeyword("case")  => parse_variants_one(tokens),
            _ => ParseVariants::VsErr("expected 'case' or '}' in sum type"),
        },
        _ => ParseVariants::VsErr("unexpected end in variants"),
    }
}

fn parse_variants_one(tokens: TokenList) -> ParseVariants {
    // `case <name>` optionally followed by `(<type>,...)`.
    match tokens {
        .TCons(t1, rest1) => match t1 {
            .TKeyword("case") => match rest1 {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(vname) => parse_variant_payload(vname, rest2),
                    _ => ParseVariants::VsErr("expected variant name after 'case'"),
                },
                _ => ParseVariants::VsErr("unexpected end after 'case'"),
            },
            _ => ParseVariants::VsErr("expected 'case'"),
        },
        _ => ParseVariants::VsErr("unexpected end"),
    }
}

fn parse_variant_payload(vname: String, tokens: TokenList) -> ParseVariants {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("(") => match parse_ty_list(rest) {
                .TlErr(m)        => ParseVariants::VsErr(m),
                .TlOk(tys, aft)  => {
                    let aft2 = maybe_skip_comma(aft)
                    match parse_variants(aft2) {
                        .VsErr(m)         => ParseVariants::VsErr(m),
                        .VsOk(more, r)    => ParseVariants::VsOk(
                            EVariantList::VCons(
                                EVariant(name: vname, payload: tys), more), r),
                    }
                },
            },
            _ => {
                // No payload — this variant has no args.
                let tokens2 = maybe_skip_comma(tokens)
                match parse_variants(tokens2) {
                    .VsErr(m)      => ParseVariants::VsErr(m),
                    .VsOk(more, r) => ParseVariants::VsOk(
                        EVariantList::VCons(
                            EVariant(name: vname, payload: ETyList::TyNil), more), r),
                }
            },
        },
        _ => ParseVariants::VsErr("unexpected end in variant"),
    }
}

fn parse_ty_list(tokens: TokenList) -> ParseTyList {
    // After `(`. Comma-separated types until `)`.
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct(")") => ParseTyList::TlOk(ETyList::TyNil, rest),
            _            => parse_ty_list_one(tokens),
        },
        _ => ParseTyList::TlErr("unexpected end in ty list"),
    }
}

fn parse_ty_list_one(tokens: TokenList) -> ParseTyList {
    // Skip optional `label:` prefix (sum-variant payload labels are
    // parse-and-ignore in the Rust parser).
    let tokens_skipped = match tokens {
        .TCons(t1, rest1) => match t1 {
            .TIdent(_) => match rest1 {
                .TCons(t2, rest2) => match t2 {
                    .TPunct(":") => rest2,
                    _ => tokens,
                },
                _ => tokens,
            },
            _ => tokens,
        },
        _ => tokens,
    }
    match parse_type(tokens_skipped) {
        .TyErr(m)    => ParseTyList::TlErr(m),
        .TyOk(ty, r) => match r {
            .TCons(t, rest) => match t {
                .TPunct(",") => match parse_ty_list(rest) {
                    .TlErr(m)         => ParseTyList::TlErr(m),
                    .TlOk(more, aft)  => ParseTyList::TlOk(ETyList::TyCons(ty, more), aft),
                },
                .TPunct(")") => ParseTyList::TlOk(ETyList::TyCons(ty, ETyList::TyNil), rest),
                _            => ParseTyList::TlErr("expected ',' or ')' in ty list"),
            },
            _ => ParseTyList::TlErr("unexpected end after type"),
        },
    }
}


// ═══ Top-level program parser ═════════════════════════════

fn parse_program(tokens: TokenList) -> ParseProgram {
    parse_decls(tokens)
}

fn parse_decls(tokens: TokenList) -> ParseProgram {
    match tokens {
        .TNil => ParseProgram::ProgOk(EDeclList::DNil, tokens),
        .TCons(t, rest) => match t {
            .TEof               => ParseProgram::ProgOk(EDeclList::DNil, rest),
            .TKeyword("fn")     => match parse_fn_def(rest) {
                .FnErr(m)       => ParseProgram::ProgErr(m),
                .FnOk(f, after) => match parse_decls(after) {
                    .ProgErr(m)          => ParseProgram::ProgErr(m),
                    .ProgOk(more, aft)   => ParseProgram::ProgOk(
                        EDeclList::DCons(EDecl::DFn(f), more), aft),
                },
            },
            .TKeyword("type")   => match parse_type_def(rest) {
                .TdErr(m)        => ParseProgram::ProgErr(m),
                .TdOk(td, after) => match parse_decls(after) {
                    .ProgErr(m)        => ParseProgram::ProgErr(m),
                    .ProgOk(more, aft) => ParseProgram::ProgOk(
                        EDeclList::DCons(EDecl::DType(td), more), aft),
                },
            },
            // `import <name>` — bare ident keyword (not in
            // is_keyword so it arrives as TIdent). Consume the
            // name and continue; imports don't produce a decl
            // node in this AST yet.
            .TIdent("import")   => match rest {
                .TCons(t2, rest2) => match t2 {
                    .TIdent(_) => parse_decls(rest2),
                    _ => ParseProgram::ProgErr("expected module name after 'import'"),
                },
                _ => ParseProgram::ProgErr("unexpected end after 'import'"),
            },
            _ => ParseProgram::ProgErr("expected 'fn' or 'type' at top level"),
        },
    }
}


// ═══ Pretty-printer ═══════════════════════════════════════

fn show_expr(e: EExpr) -> String {
    match e {
        .EInt(n)          => int_to_str(n),
        .EBool(b)         => if b { "true" } else { "false" },
        .EStr(s)          => "\"" + s + "\"",
        .EUnit            => "()",
        .EVar(name)       => name,
        .EBinOp(op, l, r) => "(" + show_expr(l) + " " + op + " " + show_expr(r) + ")",
        .ENot(e)          => "!" + show_expr(e),
        .EBorrow(name)    => "&" + name,
        .EDeref(e)        => "*" + show_expr(e),
        .EIf(c, t, el)    => "if " + show_expr(c) + " { " + show_expr(t)
                                   + " } else { " + show_expr(el) + " }",
        .EField(e, f)     => show_expr(e) + "." + f,
        .ECall(f, args)   => f + "(" + show_args(args) + ")",
        .EVariant(v, args) => match args {
            .ANil => "." + v,
            _     => "." + v + "(" + show_args(args) + ")",
        },
        .ERecordLit(t, fs) => t + "(" + show_fields(fs) + ")",
        .EMatch(s, arms)  => "match " + show_expr(s) + " { " + show_arms(arms) + " }",
        .EBlock(stmts)    => "{ " + show_stmts(stmts) + " }",
        .EClos(p, body)   => "clos(" + p + ") " + show_expr(body),
        .EArray(args)     => "[" + show_args(args) + "]",
        .EFor(v, it, b)   => "for " + v + " in " + show_expr(it) + " " + show_expr(b),
        .ELambda(p, body) => "{ " + p + " in " + show_expr(body) + " }",
        .ESpawn(e)        => "spawn " + show_expr(e),
    }
}

fn show_stmts(stmts: EStmtList) -> String {
    match stmts {
        .SLNil                  => "",
        .SLCons(s, .SLNil)      => show_stmt(s),
        .SLCons(s, rest)        => show_stmt(s) + "; " + show_stmts(rest),
    }
}

fn show_stmt(s: EStmt) -> String {
    match s {
        .SLet(mut, name, v) =>
            (if mut { "var " } else { "let " }) + name + " = " + show_expr(v),
        .SLetAnn(mut, name, ty, v) =>
            (if mut { "var " } else { "let " }) + name + ": " + show_ty(ty)
                + " = " + show_expr(v),
        .SAssign(name, v) => name + " = " + show_expr(v),
        .SExpr(e)         => show_expr(e),
    }
}

fn show_ty(t: ETy) -> String {
    match t {
        .TyNamed(n)   => n,
        .TyUnit       => "()",
        .TyInout(inner) => "inout " + show_ty(inner),
    }
}

fn show_ty_list(tl: ETyList) -> String {
    match tl {
        .TyNil                  => "",
        .TyCons(t, .TyNil)      => show_ty(t),
        .TyCons(t, rest)        => show_ty(t) + ", " + show_ty_list(rest),
    }
}

fn show_ty_fields(tf: ETyFieldList) -> String {
    match tf {
        .TfNil                      => "",
        .TfCons(f, .TfNil)          => f.name + ": " + show_ty(f.ty),
        .TfCons(f, rest)            => f.name + ": " + show_ty(f.ty) + ", " + show_ty_fields(rest),
    }
}

fn show_params(pl: EParamList) -> String {
    match pl {
        .PmNil                  => "",
        .PmCons(p, .PmNil)      => p.name + ": " + show_ty(p.ty),
        .PmCons(p, rest)        => p.name + ": " + show_ty(p.ty) + ", " + show_params(rest),
    }
}

fn show_variants(vl: EVariantList) -> String {
    match vl {
        .VNil                   => "",
        .VCons(v, .VNil)        => show_variant(v),
        .VCons(v, rest)         => show_variant(v) + " " + show_variants(rest),
    }
}

fn show_variant(v: EVariant) -> String {
    match v.payload {
        .TyNil => "case " + v.name,
        _      => "case " + v.name + "(" + show_ty_list(v.payload) + ")",
    }
}

fn show_type_def(td: ETypeDef) -> String {
    match td {
        .TDefSum(n, vs)    => "type " + n + " { " + show_variants(vs) + " }",
        .TDefRecord(n, fs) => "type " + n + " = { " + show_ty_fields(fs) + " }",
    }
}

fn show_fn_def(f: EFnDef) -> String {
    "fn " + f.name + "(" + show_params(f.params) + ") -> "
        + show_ty(f.ret_ty) + " " + show_expr(f.body)
}

fn show_decl(d: EDecl) -> String {
    match d {
        .DFn(f)   => show_fn_def(f),
        .DType(t) => show_type_def(t),
    }
}

fn show_program(prog: EDeclList) -> String {
    match prog {
        .DNil           => "",
        .DCons(d, .DNil) => show_decl(d),
        .DCons(d, rest) => show_decl(d) + "\n" + show_program(rest),
    }
}

fn count_decls(prog: EDeclList) -> Int {
    match prog {
        .DNil           => 0,
        .DCons(_, rest) => 1 + count_decls(rest),
    }
}

fn show_pat(p: EPat) -> String {
    match p {
        .PWild            => "_",
        .PBind(name)      => name,
        .PIntLit(n)       => int_to_str(n),
        .PStrLit(s)       => "\"" + s + "\"",
        .PVariant(v, ps)  => match ps {
            .PLNil => "." + v,
            _      => "." + v + "(" + show_pat_list(ps) + ")",
        },
        .PRecord(t, ps)   => t + " { " + show_pat_list(ps) + " }",
    }
}

fn show_pat_list(pl: EPatList) -> String {
    match pl {
        .PLNil              => "",
        .PLCons(p, .PLNil)  => show_pat(p),
        .PLCons(p, rest)    => show_pat(p) + ", " + show_pat_list(rest),
    }
}

fn show_arms(arms: EArms) -> String {
    match arms {
        .MNil                     => "",
        .MCons(p, e, .MNil)       => show_pat(p) + " => " + show_expr(e),
        .MCons(p, e, rest)        => show_pat(p) + " => " + show_expr(e)
                                        + ", " + show_arms(rest),
    }
}

fn show_args(a: EArgs) -> String {
    match a {
        .ANil              => "",
        .ACons(e, .ANil)   => show_expr(e),
        .ACons(e, rest)    => show_expr(e) + ", " + show_args(rest),
    }
}

fn show_fields(fs: EFields) -> String {
    match fs {
        .FNil                   => "",
        .FCons(n, e, .FNil)     => n + ": " + show_expr(e),
        .FCons(n, e, rest)      => n + ": " + show_expr(e) + ", " + show_fields(rest),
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

fn run_case(src: String) {
    println("in:  " + src)
    println("out: " + parse_and_show(src))
}

fn main() {
    // Arithmetic (Session 1 regression)
    run_case("1 + 2 * 3")
    run_case("2 * 3 + 4")

    // Comparisons and logical
    run_case("x < 5")
    run_case("x == 7 && y >= 10")
    run_case("!done || retries == 0")

    // Booleans and strings
    run_case("true && false")
    run_case("\"hi\"")

    // Borrows and identifiers
    run_case("&counter")
    run_case("total")

    // Parens
    run_case("(1 + 2) * 3")
    run_case("()")

    // If-else (inline)
    run_case("if x == 0 { 1 } else { 2 }")

    // Field access and method chain
    run_case("req.body")
    run_case("user.name.length")
    run_case("s.starts_with(\"http\")")
    run_case("a.b.c(1, 2)")

    // Direct call
    run_case("f(1, 2, 3)")
    run_case("noargs()")

    // Record literal
    run_case("Point(x: 1, y: 2)")

    // Variant (shorthand)
    run_case(".Some(42)")
    run_case(".None")

    // Nested and realistic
    run_case("if is_http_url(url) { .Ok(url) } else { .Err(\"bad\") }")

    // ── Session 3a: match + patterns ──
    run_case("match x { .Some(n) => n, .None => 0 }")
    run_case("match n { 1 => \"one\", 2 => \"two\", _ => \"other\" }")
    run_case("match t { .TKeyword(s) => s, .TIdent(s) => s, .TEof => \"eof\" }")
    run_case("match p { .Pair(a, b) => a + b }")
    run_case("match m { .Just(x) => x + 1, .Nothing => 0 }")

    // ── Session 3b: programs ──
    //
    // The exit criterion from stage0/parser_in_ember_design.md:
    // parse 50_lexer.em (193 lines of real Ember) and report
    // how many top-level decls we got. If this succeeds, the
    // self-hosting stack is: lexer-in-Ember runnable, parser-
    // in-Ember runnable on a real source file.

    println("")
    println("--- parse 50_lexer.em ---")
    //
    // Exit criterion from stage0/parser_in_ember_design.md: parse
    // 50_lexer.em (193 lines of real Ember) end-to-end via the
    // Ember-written parser and report the correct structure.
    // 15 decls expected (3 type defs + 12 fn defs).
    //
    // Tried the ouroboros test — running this file through itself —
    // but parser-in-Ember at ~1,700 lines is deep enough to blow
    // past even 256 MB of tree-walker stack. That's a limit of the
    // interpreter, not the parser. `stacker`-style dynamic growth
    // or the future cranelift-compiled version would handle it.
    //
    let src = read_file("interp/tests/programs/50_lexer.em")
    match parse_program(lex(src, 0)) {
        .ProgOk(prog, _) => {
            println("parse OK")
            println("decls: " + int_to_str(count_decls(prog)))
        },
        .ProgErr(msg) => println("PARSE ERROR: " + msg),
    }
}
