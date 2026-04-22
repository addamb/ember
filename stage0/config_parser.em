// config_parser.em
//
// Stage-0 paper program: a TOML-subset parser.
//
// Grammar (simplified):
//   document  := (pair | table)*
//   table     := "[" ident ("." ident)* "]" NL pair*
//   pair      := ident "=" value NL
//   value     := string | int | float | bool | array | inline_table
//   array     := "[" (value ("," value)*)? "]"
//   inline    := "{" (pair ("," pair)*)? "}"
//
// Exercises: recursive sum types, generics, error recovery with
// position info, pretty-printing, round-trip testing.

import std.collections.{Dict}
import std.io.{Read, Write}
import std.fmt


// ─── Value (recursive sum type) ─────────────────────────────

type Value {
    case Str(String)
    case Int(Int64)
    case Float(Float64)
    case Bool(Bool)
    case Array([Value])
    case Table(Dict<String, Value>)
}
// ISSUE 1 (recursive sum types + boxing):
// Value.Array and Value.Table hold [Value] and Dict<String,Value> — these
// recursively contain Value. In Rust this requires Box<Value> inside enum
// variants or heap-backed collections. Our collection types are heap-backed
// by default (they're like Vec/HashMap), so [Value] is fine. But what if
// someone writes `case Node(left: Value, right: Value)` for a tree? That
// needs automatic boxing at the variant level, OR a visible `Box<Value>`.
// Proposal: compiler auto-boxes recursive variants when recursion is
// direct; user writes `Box<Value>` only to control layout explicitly.


// ─── Parse errors (with position) ───────────────────────────

type Pos {
    line: Int
    col:  Int
    byte: Int
}

impl fmt.Display for Pos {
    fn fmt(self) -> String { "\(self.line):\(self.col)" }
}

type ParseError {
    case Unexpected(found: String, expected: String, at: Pos)
    case UnterminatedString(at: Pos)
    case InvalidNumber(raw: String, at: Pos)
    case DuplicateKey(key: String, at: Pos)
    case InvalidEscape(ch: Char, at: Pos)
}

impl fmt.Display for ParseError {
    fn fmt(self) -> String {
        match self {
            Unexpected(f, e, p)     => "\(p): expected \(e), found '\(f)'"
            UnterminatedString(p)   => "\(p): unterminated string"
            InvalidNumber(r, p)     => "\(p): invalid number '\(r)'"
            DuplicateKey(k, p)      => "\(p): duplicate key '\(k)'"
            InvalidEscape(c, p)     => "\(p): invalid escape '\\\(c)'"
        }
    }
}


// ─── Parser state ───────────────────────────────────────────

type Parser {
    src:    String
    pos:    Pos
    // ISSUE 2 (Char vs String vs byte offsets):
    // I'm tracking `byte` offset in Pos but want to index by grapheme for
    // col. String here is UTF-8. If `src[i]` is byte-indexed, then "é" is
    // two bytes and one codepoint. stdlib must make the distinction ruthless:
    //   String.bytes      → [U8]
    //   String.chars      → [Char]   (codepoints)
    //   String.graphemes  → [String] (user-perceived)
    // Pick defaults and document. I'd make iteration default to Chars
    // (codepoints); indexing with [Int] is disallowed on String (compile
    // error — use .chars() or .bytes() explicitly). This kills a whole
    // class of bugs at a small ergonomic cost.
}

impl Parser {
    fn new(src: String) -> Parser {
        Parser(src: src, pos: Pos(line: 1, col: 1, byte: 0))
    }

    fn peek(self) -> Option<Char> {
        self.src.chars().nth(self.pos.char_offset_from(self.src))
        // NOTE: pseudocode. Real impl would track a char iterator or
        // operate over bytes with a utf-8 aware step. Placeholder.
    }

    fn advance(self: inout Parser) -> Option<Char> {
        let c = self.peek()?
        if c == '\n' {
            self.pos.line += 1
            self.pos.col = 1
        } else {
            self.pos.col += 1
        }
        self.pos.byte += c.utf8_len()
        Some(c)
    }

    fn eat(self: inout Parser, expected: Char) throws ParseError {
        match self.peek() {
            Some(c) if c == expected => { _ = self.advance() }
            Some(c) => throw .Unexpected(
                found: String.from_char(c),
                expected: String.from_char(expected),
                at: self.pos,
            )
            None => throw .Unexpected(
                found: "EOF",
                expected: String.from_char(expected),
                at: self.pos,
            )
        }
    }

    fn skip_ws_and_comments(self: inout Parser) {
        loop {
            match self.peek() {
                Some(' ') | Some('\t') | Some('\n') | Some('\r') => { _ = self.advance() }
                Some('#') => {
                    while let Some(c) = self.advance() {
                        if c == '\n' { break }
                    }
                }
                _ => return
            }
        }
    }
}

// ISSUE 3 (impl on self: inout):
// `fn advance(self: inout Parser) -> Option<Char>` — methods that mutate
// self. Rust: `&mut self`. Swift: `mutating func`. We've said "inout" at
// the call site; should the method definition mirror with `inout self`
// or with a keyword like `mut fn`? Either works. I've gone with `self:
// inout Parser`. A keyword-form (`mut fn advance(...)`) reads better.
// Pick one.


// ─── Parsing functions ──────────────────────────────────────

pub fn parse(src: String) throws ParseError -> Value {
    var p = Parser.new(src)
    let v = try parse_document(&p)
    p.skip_ws_and_comments()
    if let Some(c) = p.peek() {
        throw .Unexpected(found: String.from_char(c), expected: "EOF", at: p.pos)
    }
    v
}

fn parse_document(p: inout Parser) throws ParseError -> Value {
    var root: Dict<String, Value> = {}
    var current_table: [String] = []    // path into root

    loop {
        p.skip_ws_and_comments()
        match p.peek() {
            None => break
            Some('[') => {
                current_table = try parse_table_header(&p)
            }
            Some(_) => {
                let (key, val) = try parse_pair(&p)
                try insert_at(&root, current_table, key, val, p.pos)
            }
        }
    }
    .Table(root)
}

fn insert_at(
    root: inout Dict<String, Value>,
    path: [String],
    key: String,
    val: Value,
    pos: Pos,
) throws ParseError {
    // ISSUE 4 (deep mutation through nested values):
    // We want to descend `root[path[0]][path[1]]...` and insert at the leaf.
    // Each intermediate must be a .Table variant; auto-create missing ones.
    // In Rust, this is awful because you can't hold two &muts; you end up
    // with HashMap::entry chains. In Swift, MVS copy semantics + inout
    // parameters handle it cleanly: you pass `&root` down, recurse.
    //
    // With our mutable-value-semantics model, deep mutation via inout IS
    // our ergonomic win — this is the example Rust users would be happy
    // about. Making sure the region checker accepts this recursive inout
    // pattern is critical.
    if path.is_empty() {
        if root.contains_key(key) { throw .DuplicateKey(key: key, at: pos) }
        root[key] = val
        return
    }
    let head = path[0]
    let rest = path.slice(1..)
    let inner = match root.get(head) {
        Some(.Table(t)) => t
        Some(_) => throw .DuplicateKey(key: head, at: pos)
        None => {
            var t: Dict<String, Value> = {}
            try insert_at(&t, rest, key, val, pos)
            root[head] = .Table(t)
            return
        }
    }
    // ISSUE 5 (pattern-binding then re-mutating the source):
    // We bound `inner` from `root.get(head)`, but we want to mutate `inner`
    // in place and have `root` see the change. Because Dict.get returns
    // a copy (mutable value semantics), this doesn't work. We need an
    // equivalent of Swift's `modifying` subscript — a borrowed inout
    // reference into the dict slot.
    //
    // Proposal: `root.entry(head)` returns an `inout` borrow of the slot
    // (with a default-value policy for missing keys). Then recursion
    // becomes `try insert_at(&root.entry(head), rest, key, val, pos)`.
    // Without this, the fundamental "deep mutation" story breaks.
    //
    // This is the BIGGEST design decision this file surfaced. The whole
    // mutable-value-semantics pitch depends on having good in-place
    // modification of nested state. Subscripts/entries are that mechanism.
    var next: Dict<String, Value> = match inner {
        t => t
    }
    try insert_at(&next, rest, key, val, pos)
    root[head] = .Table(next)
}

fn parse_table_header(p: inout Parser) throws ParseError -> [String] {
    try p.eat('[')
    var parts: [String] = [try parse_ident(&p)]
    while p.peek() == Some('.') {
        _ = p.advance()
        parts.push(try parse_ident(&p))
    }
    try p.eat(']')
    parts
}

fn parse_pair(p: inout Parser) throws ParseError -> (String, Value) {
    let k = try parse_ident(&p)
    p.skip_ws_and_comments()
    try p.eat('=')
    p.skip_ws_and_comments()
    let v = try parse_value(&p)
    (k, v)
}

fn parse_ident(p: inout Parser) throws ParseError -> String {
    var out = ""
    loop {
        match p.peek() {
            Some(c) if c.is_alnum() || c == '_' || c == '-' => {
                out.push(c)
                _ = p.advance()
            }
            _ => break
        }
    }
    if out.is_empty() {
        throw .Unexpected(
            found: p.peek().map { String.from_char(it) } ?? "EOF",
            expected: "identifier",
            at: p.pos,
        )
    }
    out
}

fn parse_value(p: inout Parser) throws ParseError -> Value {
    p.skip_ws_and_comments()
    match p.peek() ?? throw .Unexpected(found: "EOF", expected: "value", at: p.pos) {
        '"'            => .Str(try parse_string(&p))
        '['            => .Array(try parse_array(&p))
        '{'            => .Table(try parse_inline(&p))
        't' | 'f'      => .Bool(try parse_bool(&p))
        c if c.is_digit() || c == '-' || c == '+' => try parse_number(&p)
        c              => throw .Unexpected(found: String.from_char(c), expected: "value", at: p.pos)
    }
}

fn parse_string(p: inout Parser) throws ParseError -> String {
    let start = p.pos
    try p.eat('"')
    var out = ""
    loop {
        match p.advance() {
            None => throw .UnterminatedString(at: start)
            Some('"') => return out
            Some('\\') => {
                let esc = p.advance() ?? throw .UnterminatedString(at: start)
                out.push(match esc {
                    'n'  => '\n'
                    't'  => '\t'
                    'r'  => '\r'
                    '\\' => '\\'
                    '"'  => '"'
                    c    => throw .InvalidEscape(ch: c, at: p.pos)
                })
            }
            Some(c) => out.push(c)
        }
    }
}

fn parse_number(p: inout Parser) throws ParseError -> Value {
    let start = p.pos
    var raw = ""
    while let Some(c) = p.peek() {
        if c.is_digit() || c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-' {
            raw.push(c); _ = p.advance()
        } else { break }
    }
    if raw.contains('.') || raw.contains('e') || raw.contains('E') {
        match Float64.parse(raw) {
            Ok(f)  => .Float(f)
            Err(_) => throw .InvalidNumber(raw: raw, at: start)
        }
    } else {
        match Int64.parse(raw) {
            Ok(i)  => .Int(i)
            Err(_) => throw .InvalidNumber(raw: raw, at: start)
        }
    }
}

fn parse_bool(p: inout Parser) throws ParseError -> Bool {
    let start = p.pos
    if p.consume_literal("true")  { return true }
    if p.consume_literal("false") { return false }
    throw .Unexpected(found: "", expected: "true|false", at: start)
}

fn parse_array(p: inout Parser) throws ParseError -> [Value] {
    try p.eat('[')
    var out: [Value] = []
    p.skip_ws_and_comments()
    if p.peek() == Some(']') {
        _ = p.advance()
        return out
    }
    loop {
        out.push(try parse_value(&p))
        p.skip_ws_and_comments()
        match p.peek() {
            Some(',') => { _ = p.advance(); p.skip_ws_and_comments() }
            Some(']') => { _ = p.advance(); return out }
            _ => throw .Unexpected(
                found: p.peek().map { String.from_char(it) } ?? "EOF",
                expected: ", or ]",
                at: p.pos,
            )
        }
    }
}

fn parse_inline(p: inout Parser) throws ParseError -> Dict<String, Value> {
    try p.eat('{')
    var out: Dict<String, Value> = {}
    p.skip_ws_and_comments()
    if p.peek() == Some('}') {
        _ = p.advance()
        return out
    }
    loop {
        let (k, v) = try parse_pair(&p)
        if out.contains_key(k) { throw .DuplicateKey(key: k, at: p.pos) }
        out[k] = v
        p.skip_ws_and_comments()
        match p.peek() {
            Some(',') => { _ = p.advance(); p.skip_ws_and_comments() }
            Some('}') => { _ = p.advance(); return out }
            _ => throw .Unexpected(
                found: p.peek().map { String.from_char(it) } ?? "EOF",
                expected: ", or }",
                at: p.pos,
            )
        }
    }
}


// ─── Pretty-printing (for round-trip tests) ─────────────────

pub fn encode(v: Value) -> String {
    var out = ""
    encode_into(v, &out, indent: 0)
    out
}

fn encode_into(v: Value, out: inout String, indent: Int) {
    match v {
        .Str(s)   => { out.push('"'); out.push_str(escape(s)); out.push('"') }
        .Int(i)   => out.push_str(i.to_string())
        .Float(f) => out.push_str(f.to_string())
        .Bool(b)  => out.push_str(if b { "true" } else { "false" })
        .Array(a) => {
            out.push('[')
            for (i, elem) in a.enumerate() {
                if i > 0 { out.push_str(", ") }
                encode_into(elem, &out, indent)
            }
            out.push(']')
        }
        .Table(t) => {
            out.push('{')
            var first = true
            for (k, val) in t {
                if !first { out.push_str(", ") }
                first = false
                out.push_str(k); out.push_str(" = ")
                encode_into(val, &out, indent)
            }
            out.push('}')
        }
    }
}

fn escape(s: String) -> String {
    // pseudocode — escape " and \
    s.replace("\\", "\\\\").replace("\"", "\\\"")
}


// ─── Generic helpers to query parsed trees ──────────────────

// ISSUE 6 (downcasting from sum types via generics):
// Users want `cfg.get_string("db.url")` not pattern matching.
// A `TryFrom<Value> for String` pattern would let us write:
//     pub fn get<T: TryFrom<Value>>(v: Value, path: String) throws -> T
// Need to confirm: can we do trait-based `TryFrom` with a panic-safe
// Err path? And can `impl TryFrom<Value> for T` be provided for primitives
// in stdlib? This is a real generics stress test — inference on generic
// return type from call site.

pub fn get<T: TryFrom<Value>>(root: Value, path: String) throws ParseError -> T {
    let parts = path.split(".")
    var cur = root
    for p in parts {
        cur = match cur {
            .Table(t) => t.get(p) ?? throw .Unexpected(found: "missing", expected: p, at: Pos(line: 0, col: 0, byte: 0))
            _         => throw .Unexpected(found: "non-table", expected: p, at: Pos(line: 0, col: 0, byte: 0))
        }
    }
    try T.try_from(cur) or throw .Unexpected(found: "wrong type", expected: "convertible", at: Pos(line: 0, col: 0, byte: 0))
}

impl TryFrom<Value> for String {
    fn try_from(v: Value) -> Result<String, String> {
        match v {
            .Str(s) => Ok(s)
            _       => Err("expected string")
        }
    }
}

impl TryFrom<Value> for Int64 {
    fn try_from(v: Value) -> Result<Int64, String> {
        match v {
            .Int(i) => Ok(i)
            _       => Err("expected int")
        }
    }
}


// ─── Tests ──────────────────────────────────────────────────

test "parse simple document" {
    let src = """
        name = "ember"
        version = 1

        [db]
        host = "localhost"
        port = 5432
    """
    let v = try parse(src)
    let name: String = try get(v, "name")
    let port: Int64  = try get(v, "db.port")
    assert name == "ember"
    assert port == 5432
}

test "parse reports position on error" {
    let src = "x = \"unterminated"
    match try? parse(src) {
        Err(.UnterminatedString(at)) => {
            assert at.line == 1
            assert at.col >= 5
        }
        _ => assert false
    }
}

test "round-trip inline table" {
    let src = "x = { a = 1, b = \"two\" }"
    let v = try parse(src)
    let encoded = encode(v)
    let v2 = try parse(encoded)
    assert v == v2
    // ISSUE 7 (structural equality on sum types):
    // `v == v2` assumes Value is auto-Eq. For sum types with primitive
    // payloads, derive is easy. Recursive sums need structural equality
    // that recurses. Do we auto-derive Eq on all types by default, or
    // require `impl Eq` explicitly? Proposal: auto-derive Eq, Hash, Show
    // for pure-data types (no function fields, no actor-owned state);
    // require explicit derives for types with effects.
}
