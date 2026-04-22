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
    case EBool(Bool)
    case EStr(String)
    case EUnit
    case EVar(String)
    case EBinOp(String, EExpr, EExpr)
    case ENot(EExpr)
    case EBorrow(String)
    case EIf(EExpr, EExpr, EExpr)
    case EField(EExpr, String)
    case ECall(String, EArgs)
    case EVariant(String, EArgs)        // shorthand `.Name(args)`
    case ERecordLit(String, EFields)
    case EMatch(EExpr, EArms)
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
}

type EPatList {
    case PLNil
    case PLCons(EPat, EPatList)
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
            .TPunct("(")        => parse_paren(rest),
            .TPunct("{")        => parse_block_body(rest),
            .TPunct(".")        => parse_shorthand_variant(rest),
            .TIdent(name)       => parse_ident_atom(name, rest),
            _                   => ParseExpr::PErr("unexpected token in atom"),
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

// `{ expr }` — Session 2 restricts to single-expression blocks.
// Session 3 will extend this to multi-stmt blocks with let/var.
fn parse_block_body(tokens: TokenList) -> ParseExpr {
    match parse_expr(tokens) {
        .PErr(m)    => ParseExpr::PErr(m),
        .POk(e, r)  => match consume_punct(r, "}") {
            .COk(after)  => ParseExpr::POk(e, after),
            .CErr(m)     => ParseExpr::PErr(m),
        },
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

// `name` | `name(args)` | `name(field: v, ...)`.
fn parse_ident_atom(name: String, tokens: TokenList) -> ParseExpr {
    match tokens {
        .TCons(t, rest) => match t {
            .TPunct("(") => parse_ident_paren(name, rest),
            _            => ParseExpr::POk(EExpr::EVar(name), tokens),
        },
        _ => ParseExpr::POk(EExpr::EVar(name), tokens),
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
                    ParsePat::PPOk(EPat::PBind(name), rest)
                }
            },
            _ => ParsePat::PPErr("expected pattern"),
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
        .EIf(c, t, el)    => "if " + show_expr(c) + " { " + show_expr(t)
                                   + " } else { " + show_expr(el) + " }",
        .EField(e, f)     => show_expr(e) + "." + f,
        .ECall(f, args)   => f + "(" + show_args(args) + ")",
        .EVariant(v, args) => "." + v + "(" + show_args(args) + ")",
        .ERecordLit(t, fs) => t + "(" + show_fields(fs) + ")",
        .EMatch(s, arms)  => "match " + show_expr(s) + " { " + show_arms(arms) + " }",
    }
}

fn show_pat(p: EPat) -> String {
    match p {
        .PWild            => "_",
        .PBind(name)      => name,
        .PIntLit(n)       => int_to_str(n),
        .PStrLit(s)       => "\"" + s + "\"",
        .PVariant(v, ps)  => "." + v + "(" + show_pat_list(ps) + ")",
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
}
