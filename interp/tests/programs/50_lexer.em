// 50_lexer.em — the self-hosting canary.
//
// A lexer for a subset of Ember, written in Ember.  If this runs,
// the interpreter is expressive enough to host a compiler written
// in the language (at least through the lexing stage).  The
// design doc's Week-5/6 exit criterion was exactly this test:
// "a ~200-line Ember program (a lexer-in-Ember) runs end-to-end."
//
// Supports:
//   - Identifiers (alphabetic first, alphanumeric body, '_' allowed)
//   - Integer literals (decimal only)
//   - String literals (no escape handling — plain chars until `"`)
//   - Keywords: fn let var if else match type case inout return true false
//   - 2-char punct:  ->  =>  ==  !=  &&  ||
//   - 1-char punct:  ( ) { } [ ] , ; : = . + - * / ! < > &
//   - Whitespace and `// ...` line comments are skipped.
//
// Caveats (language-level, not lexer-level):
//   - No `<`, `>`, `<=`, `>=` in source BinOp — we use int_leq /
//     int_geq builtins for cursor comparisons.
//   - `TokenList` is a recursive sum type (Cons/Nil) rather than
//     an array, because we don't have array_push.
//
// Expected output: one token per line, in order, terminated by EOF.

// ─── Token types ──────────────────────────────────────────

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


// ─── Predicates ───────────────────────────────────────────

fn is_keyword(s: String) -> Bool {
    s == "fn" || s == "let" || s == "var" || s == "if" || s == "else"
        || s == "match" || s == "type" || s == "case" || s == "inout"
        || s == "return" || s == "true" || s == "false"
}

fn is_two_char_punct(two: String) -> Bool {
    two == "->" || two == "=>" || two == "==" || two == "!="
        || two == "&&" || two == "||"
}


// ─── Whitespace and comments ──────────────────────────────

fn skip_line_comment(src: String, pos: Int) -> Int {
    if int_geq(pos, str_len(src)) {
        pos
    } else if str_at(src, pos) == "\n" {
        pos + 1
    } else {
        skip_line_comment(src, pos + 1)
    }
}

fn skip_ws(src: String, pos: Int) -> Int {
    if int_geq(pos, str_len(src)) {
        pos
    } else {
        let c = str_at(src, pos)
        if is_space(c) {
            skip_ws(src, pos + 1)
        } else if c == "/" && int_lt(pos + 1, str_len(src)) && str_at(src, pos + 1) == "/" {
            skip_ws(src, skip_line_comment(src, pos + 2))
        } else {
            pos
        }
    }
}


// ─── Token readers: find the END of a lexeme ─────────────

fn read_ident_end(src: String, pos: Int) -> Int {
    if int_geq(pos, str_len(src)) {
        pos
    } else if is_alnum(str_at(src, pos)) {
        read_ident_end(src, pos + 1)
    } else {
        pos
    }
}

fn read_digits_end(src: String, pos: Int) -> Int {
    if int_geq(pos, str_len(src)) {
        pos
    } else if is_digit(str_at(src, pos)) {
        read_digits_end(src, pos + 1)
    } else {
        pos
    }
}

fn read_str_end(src: String, pos: Int) -> Int {
    if int_geq(pos, str_len(src)) {
        pos
    } else if str_at(src, pos) == "\"" {
        pos
    } else {
        read_str_end(src, pos + 1)
    }
}


// ─── Lex one token starting at `pos` ────────────────────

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
    } else if int_lt(pos + 1, str_len(src)) && is_two_char_punct(str_sub(src, pos, pos + 2)) {
        LexOne(token: Token::TPunct(str_sub(src, pos, pos + 2)), next: pos + 2)
    } else {
        LexOne(token: Token::TPunct(c), next: pos + 1)
    }
}


// ─── Main lexer loop (tail-style recursion through TokenList) ──

fn lex(src: String, pos: Int) -> TokenList {
    let p = skip_ws(src, pos)
    if int_geq(p, str_len(src)) {
        TokenList::TCons(Token::TEof, TokenList::TNil)
    } else {
        let r = lex_one(src, p)
        TokenList::TCons(r.token, lex(src, r.next))
    }
}


// ─── Printer ──────────────────────────────────────────────

fn show_token(t: Token) -> String {
    match t {
        .TKeyword(s) => "KW(" + s + ")",
        .TIdent(s)   => "ID(" + s + ")",
        .TInt(n)     => "INT(" + int_to_str(n) + ")",
        .TStr(s)     => "STR(" + s + ")",
        .TPunct(s)   => "PUNCT(" + s + ")",
        .TEof        => "EOF",
    }
}

fn print_all(tl: TokenList) {
    match tl {
        .TNil => (),
        .TCons(t, rest) => {
            println(show_token(t))
            print_all(rest)
        },
    }
}


// ─── Entry ────────────────────────────────────────────────

fn main() {
    let src = "fn main() { let x = 42 // pick a nice number\n let y = \"hi\" x == y }"
    print_all(lex(src, 0))
}
