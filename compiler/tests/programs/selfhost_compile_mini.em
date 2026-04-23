// selfhost_compile_mini.em — Phase 7 m7.
//
// First concrete end-to-end integration: Ember source string →
// lex → parse → bytecode → file. No hand-built AST anywhere.
// Every prior m* emitter built its Expr tree in code; this one
// *parses* a source string and walks the resulting tree.
//
// Scope deliberately narrow:
//   - Integer arithmetic: `+ - * /`, standard precedence,
//     parenthesized sub-expressions.
//   - Single top-level expression. No fns, no let, no if yet —
//     those come in m7b/c once the arithmetic spine is proven.
//   - Compiles to a bytecode file whose HALT takes the top of
//     stack as the exit code.
//
// Example:
//     compile("3 + 4 * 2") → bytecode → ember-vm → exit 11
//
// That's the milestone: the compiler doesn't know the answer
// until the parser hands it an AST.

// ─── Mini Lexer ───────────────────────────────────────────
//
// Tokens are shaped as a singly-linked list (same encoding the
// full selfhost_parser uses). Kinds needed for arithmetic:
//
//   TInt(n)        integer literal
//   TPunct(s)      one of "+", "-", "*", "/", "(", ")"
//   TEof           end-of-input sentinel

type Token {
    case TInt(Int)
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

fn skip_ws(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if is_space_char(str_at(src, pos)) { skip_ws(src, pos + 1) }
    else { pos }
}

fn read_int(src: String, pos: Int, acc: Int) -> Int {
    if pos >= str_len(src) { acc }
    else if is_digit_char(str_at(src, pos)) {
        let d: Int = str_to_int(str_at(src, pos))
        read_int(src, pos + 1, acc * 10 + d)
    }
    else { acc }
}

fn int_end(src: String, pos: Int) -> Int {
    if pos >= str_len(src) { pos }
    else if is_digit_char(str_at(src, pos)) { int_end(src, pos + 1) }
    else { pos }
}

fn lex(src: String, pos: Int) -> TokenList {
    let p: Int = skip_ws(src, pos)
    if p >= str_len(src) {
        Token::TEof
        TokenList::TCons(Token::TEof, TokenList::TNil)
    } else {
        let c: String = str_at(src, p)
        if is_digit_char(c) {
            let n: Int = read_int(src, p, 0)
            TokenList::TCons(Token::TInt(n), lex(src, int_end(src, p)))
        } else if c == "+" || c == "-" || c == "*" || c == "/"
               || c == "(" || c == ")" {
            TokenList::TCons(Token::TPunct(c), lex(src, p + 1))
        } else {
            // Unknown char — drop it and keep going.
            lex(src, p + 1)
        }
    }
}

// ─── Mini AST ─────────────────────────────────────────────

type EExpr {
    case EInt(Int)
    case EBin(String, EExpr, EExpr)
}

// ─── Mini Parser ──────────────────────────────────────────
//
// Precedence:  ( + - )   <   ( * / )   <   atom / paren.

type Parsed {
    case POk(EExpr, TokenList)
    case PErr(String)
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
                .PErr(m)         => Parsed::PErr(m),
                .POk(rhs, rest2) => parse_add_rest(
                    EExpr::EBin("+", lhs, rhs), rest2),
            },
            .TPunct("-") => match parse_mul(rest) {
                .PErr(m)         => Parsed::PErr(m),
                .POk(rhs, rest2) => parse_add_rest(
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
                .PErr(m)         => Parsed::PErr(m),
                .POk(rhs, rest2) => parse_mul_rest(
                    EExpr::EBin("*", lhs, rhs), rest2),
            },
            .TPunct("/") => match parse_atom(rest) {
                .PErr(m)         => Parsed::PErr(m),
                .POk(rhs, rest2) => parse_mul_rest(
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
            .TInt(n)     => Parsed::POk(EExpr::EInt(n), rest),
            .TPunct("(") => match parse_add(rest) {
                .PErr(m)        => Parsed::PErr(m),
                .POk(e, rest2)  => match rest2 {
                    .TCons(t2, rest3) => match t2 {
                        .TPunct(")") => Parsed::POk(e, rest3),
                        _            => Parsed::PErr("expected ) after expr"),
                    },
                    _ => Parsed::PErr("expected ) at EOF"),
                },
            },
            _ => Parsed::PErr("expected int or ("),
        },
        _ => Parsed::PErr("unexpected end of input"),
    }
}

// ─── Emitter (EExpr → bytecode) ───────────────────────────
//
// PUSH_INT=1, ADD=4, SUB=5, MUL=6, DIV=7 per compiler/src/vm.rs.
// BinOp receives its op as a String; map to the right opcode.

fn op_for(sym: String) -> Int {
    if sym == "+" { 4 }
    else if sym == "-" { 5 }
    else if sym == "*" { 6 }
    else if sym == "/" { 7 }
    else { 0 }
}

fn emit_expr(code: inout Array, e: EExpr) {
    match e {
        .EInt(n) => {
            array_push(&code, 1)            // PUSH_INT
            array_push(&code, n)
        },
        .EBin(op, l, r) => {
            emit_expr(&code, l)
            emit_expr(&code, r)
            array_push(&code, op_for(op))
        },
    }
}

fn serialize(code: Array) -> String {
    var s: String = "0\n0\n0\n"              // no strings, entry=0, locals=0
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

// ─── Driver ──────────────────────────────────────────────
//
// Hard-coded source for this milestone. Future m7b parses the
// source from a file via read_file. The test exit code is the
// value of the expression so we can assert via shell `echo $?`.

fn compile_expr(source: String) -> Array {
    let tokens: TokenList = lex(source, 0)
    match parse_add(tokens) {
        .POk(e, _) => {
            var code: Array = array_new(0)
            emit_expr(&code, e)
            array_push(&code, 0)              // HALT
            code
        },
        .PErr(m) => {
            println_str("parse error: " + m)
            array_new(0)
        },
    }
}

fn main() -> Int {
    // Parses + compiles at runtime, writes bytecode to disk.
    let code: Array = compile_expr("3 + 4 * 2")   // should yield 11
    let text: String = serialize(code)
    write_file("/tmp/emit_mini.embc", text)
    0
}
