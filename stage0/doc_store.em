// doc_store.em
//
// Stage-0 stress test for the single biggest design bet in Ember:
// mutable value semantics + inout subscripts must make deep nested
// mutation more ergonomic than Rust's &mut. If this file reads cleanly,
// the language holds. If it doesn't, we redesign before writing a compiler.
//
// The test target: a JSON-like document store supporting dotted paths
// (`users.alice.settings.theme`, `users[0].roles[1]`) with set/get/push/
// delete/transform/merge operations. All mutations must (a) be ergonomic
// to write and (b) avoid cloning intermediate levels.
//
// Reuses the Value type from config_parser.em. In a real project this
// would be imported; here it's redefined so the file stands alone.

import std.collections.{Dict}
import std.fmt


// ─── Value (recursive, from config_parser) ──────────────────

type Value {
    case Null
    case Str(String)
    case Int(Int64)
    case Float(Float64)
    case Bool(Bool)
    case Array([Value])
    case Table(Dict<String, Value>)
}


// ─── Paths ──────────────────────────────────────────────────

type PathPart {
    case Key(String)    // .ident
    case Index(Int)     // [42]
}

type PathError {
    case ParseError(raw: String, at: Int)
    case NotFound(segment: String)
    case TypeMismatch(at: String, expected: String, actual: String)
    case IndexOutOfBounds(idx: Int, len: Int)
}

fn parse_path(s: String) throws PathError -> [PathPart] {
    var parts: [PathPart] = []
    var buf = ""
    var i = 0
    let chars = s.chars()

    fn flush_key(buf: inout String, parts: inout [PathPart]) {
        if !buf.is_empty() {
            parts.push(.Key(buf))
            buf = ""
        }
    }

    while i < chars.length {
        let c = chars[i]
        match c {
            '.' => { flush_key(&buf, &parts); i += 1 }
            '[' => {
                flush_key(&buf, &parts)
                i += 1
                var num = ""
                while i < chars.length && chars[i] != ']' {
                    num.push(chars[i]); i += 1
                }
                if i >= chars.length {
                    throw .ParseError(raw: s, at: i)
                }
                match Int.parse(num) {
                    Ok(n) => parts.push(.Index(n))
                    Err(_) => throw .ParseError(raw: s, at: i)
                }
                i += 1  // skip ']'
            }
            _ => { buf.push(c); i += 1 }
        }
    }
    flush_key(&buf, &parts)
    parts
}
// ISSUE 1 (nested function definitions):
// `flush_key` defined inside `parse_path` captures nothing but is a
// pure helper. Do we support nested fn? Rust yes, Go no, Swift yes.
// If yes, can nested fn close over inout parameters of the outer?
// (Here it takes inout explicitly — but closing over them is different.)
// Decide: nested fns OK for pure helpers; closures for capture.


// ─── DocStore ───────────────────────────────────────────────

type DocStore {
    root: Value
}

impl DocStore {
    pub fn new() -> DocStore {
        DocStore(root: .Table({}))
    }

    pub fn from_value(v: Value) -> DocStore {
        DocStore(root: v)
    }

    // ─── Read operations (no mutation) ───

    pub fn get(self, path: String) throws PathError -> Option<Value> {
        let parts = try parse_path(path)
        read_at(self.root, parts)
    }

    pub fn get_as<T: TryFrom<Value>>(self, path: String)
        throws PathError -> Option<T>
    {
        match try self.get(path) {
            None    => None
            Some(v) => match T.try_from(v) {
                Ok(t)  => Some(t)
                Err(_) => None
            }
        }
    }

    pub fn exists(self, path: String) throws PathError -> Bool {
        (try self.get(path)).is_some()
    }

    // ─── Mutating operations (THE STRESS TEST) ───

    pub fn set(self: inout DocStore, path: String, value: Value) throws PathError {
        let parts = try parse_path(path)
        try write_at(&self.root, parts, value, create: true)
    }

    pub fn delete(self: inout DocStore, path: String) throws PathError -> Bool {
        let parts = try parse_path(path)
        if parts.is_empty() { return false }
        let (prefix, last) = (parts.slice(..parts.length - 1), parts[parts.length - 1])
        try remove_at(&self.root, prefix, last)
    }

    pub fn push(self: inout DocStore, path: String, value: Value) throws PathError {
        let parts = try parse_path(path)
        try with_array_at(&self.root, parts, create: true) { arr in
            arr.push(value)
        }
    }

    pub fn transform(self: inout DocStore, path: String, f: fn(Value) -> Value)
        throws PathError
    {
        let parts = try parse_path(path)
        try modify_at(&self.root, parts) { v in
            v = f(v)
        }
    }

    pub fn merge(self: inout DocStore, path: String, patch: Value) throws PathError {
        let parts = try parse_path(path)
        try modify_at(&self.root, parts) { target in
            merge_in_place(&target, patch)
        }
    }
}


// ─── The critical primitives (deep mutation) ────────────────
//
// These are the functions whose ergonomics decide the language.
// Every one of them has to thread inout through recursion.

fn read_at(v: Value, parts: [PathPart]) -> Option<Value> {
    if parts.is_empty() { return Some(v) }
    let head = parts[0]
    let rest = parts.slice(1..)
    match (v, head) {
        (.Table(t), .Key(k))   => match t.get(k) {
            Some(inner) => read_at(inner, rest)
            None        => None
        }
        (.Array(a), .Index(i)) if i < a.length => read_at(a[i], rest)
        _ => None
    }
}

// modify_at: navigate to a leaf and hand an inout reference to `f`.
//
// THIS is the function that must be ergonomic. In Rust this pattern
// is notoriously painful because you can't hold &mut through a
// nested match without tricks (Option::take, Entry API, etc.).
// In Ember with MVS + inout subscripts, it should look like this:

fn modify_at(v: inout Value, parts: [PathPart], f: fn(inout Value) -> ())
    throws PathError
{
    if parts.is_empty() {
        f(&v)
        return
    }
    let head = parts[0]
    let rest = parts.slice(1..)

    match v {
        .Table(t) => match head {
            .Key(k) => match t.entry(k) {
                .Occupied(slot) => try modify_at(&slot, rest, f)
                .Vacant(_)      => throw .NotFound(segment: k)
            }
            .Index(i) => throw .TypeMismatch(at: k_of(head), expected: "table", actual: "index")
        }
        .Array(a) => match head {
            .Index(i) => {
                if i >= a.length {
                    throw .IndexOutOfBounds(idx: i, len: a.length)
                }
                try modify_at(&a[i], rest, f)
            }
            .Key(_) => throw .TypeMismatch(at: k_of(head), expected: "array", actual: "key")
        }
        _ => throw .TypeMismatch(at: k_of(head), expected: "table or array", actual: "leaf")
    }
}
// ISSUE 2 (THE CORE BET — match-bindings on inout):
// `match v { .Table(t) => ... }` where `v` is `inout Value`. Does `t`
// become `inout Dict<String, Value>`?
//
// This is THE question. If yes, the code reads as written. If no, every
// recursive mutation function explodes with `var copy = t; ...; v = .Table(copy)`
// ceremony at every level, and we're worse than Rust.
//
// Proposed rule: when matching on an `inout` binding, pattern-bindings
// inherit inout-ness automatically. Destructuring a sum type variant
// projects inout access into the variant's payload.
//
// This is safe because sum types in Ember aren't aliased (MVS), so
// projecting into a variant gives unique access to that payload field.
// No borrow-checking drama, just a straightforward projection rule.
//
// IF we can't make this rule work, we need to re-evaluate MVS as the
// foundation. This is that important.

// ISSUE 3 (Entry API for inout dict slots):
// `t.entry(k)` returns `.Occupied(inout Value) | .Vacant(VacantSlot)`.
// `.Vacant(v)` lets you insert without a second lookup: `v.insert(x)`.
// `.Occupied` gives inout access to the existing value.
//
// This is the cleanest way to express "maybe-present, mutate or insert"
// without two hash lookups. Needs first-class stdlib support AND a
// type system that tracks inout references into collection slots
// across the lifetime of the enum value.
//
// If we can't express "`slot` is an inout reference valid for the
// lifetime of the match arm," the Entry API doesn't work and we're
// stuck with Option<inout Value> (which is ALSO a sophisticated type
// rule — can you even have an Optional inout?).

// write_at: set a value, creating intermediate tables as needed.

fn write_at(v: inout Value, parts: [PathPart], value: Value, create: Bool)
    throws PathError
{
    if parts.is_empty() {
        v = value
        return
    }
    let head = parts[0]
    let rest = parts.slice(1..)

    match v {
        .Table(t) => match head {
            .Key(k) => {
                let slot = if create {
                    &t.entry(k).or_insert_with { if rest.is_empty() { .Null } else { .Table({}) } }
                } else {
                    match t.entry(k) {
                        .Occupied(s) => &s
                        .Vacant(_)   => throw .NotFound(segment: k)
                    }
                }
                try write_at(&slot, rest, value, create)
            }
            _ => throw .TypeMismatch(at: k_of(head), expected: "table", actual: "index")
        }
        .Array(a) => match head {
            .Index(i) => {
                if i >= a.length { throw .IndexOutOfBounds(idx: i, len: a.length) }
                try write_at(&a[i], rest, value, create)
            }
            _ => throw .TypeMismatch(at: k_of(head), expected: "array", actual: "key")
        }
        _ if create => {
            // Promote a leaf into the right container, then recurse.
            v = match head {
                .Key(_)   => .Table({})
                .Index(_) => .Array([])
            }
            try write_at(&v, parts, value, create)
        }
        _ => throw .TypeMismatch(at: k_of(head), expected: "container", actual: "leaf")
    }
}
// ISSUE 4 (auto-promotion + reborrow after re-assign):
// When a leaf is replaced with an empty container and we recurse on &v,
// the borrow model has to handle this correctly. The assignment `v = ...`
// ends any outstanding borrow INTO v (there aren't any since we're in
// the leaf arm), and the subsequent `&v` opens a fresh one. As long as
// these are sequential, it's fine. Worth verifying the region checker
// understands "assign-then-borrow-fresh" doesn't trip an alias error.


fn with_array_at(
    v: inout Value, parts: [PathPart], create: Bool,
    f: fn(inout [Value]) -> (),
) throws PathError {
    try modify_at(&v, parts) { target in
        match target {
            .Array(a) => f(&a)
            .Null if create => {
                target = .Array([])
                match target {
                    .Array(a) => f(&a)
                    _         => unreachable
                }
            }
            _ => throw .TypeMismatch(at: "", expected: "array", actual: type_of(target))
        }
    }
}
// ISSUE 5 (throwing from a closure passed to inout-taking higher-order fn):
// `with_array_at` takes a closure `f` that might throw (via the enclosing
// `modify_at`'s closure, which also might throw). Stacked throw inference
// across closure boundaries — does the outer `modify_at { target in throw ... }`
// propagate the throw type correctly? This is a real test of our anonymous
// error union inference through higher-order functions.
//
// Also: `unreachable` as an expression. Same story as `Never` from cli_tool ISSUE 6.


fn remove_at(v: inout Value, prefix: [PathPart], last: PathPart)
    throws PathError -> Bool
{
    var removed = false
    try modify_at(&v, prefix) { container in
        match (container, last) {
            (.Table(t), .Key(k))   => { removed = t.remove(k).is_some() }
            (.Array(a), .Index(i)) if i < a.length => {
                a.remove_at(i); removed = true
            }
            _ => {}
        }
    }
    removed
}


fn merge_in_place(target: inout Value, patch: Value) {
    match (target, patch) {
        (.Table(t), .Table(p)) => {
            for (k, v) in p {
                match t.entry(k) {
                    .Occupied(slot) => merge_in_place(&slot, v)
                    .Vacant(slot)   => slot.insert(v)
                }
            }
        }
        _ => target = patch   // non-table or type mismatch: replace
    }
}
// ISSUE 6 (ergonomic check):
// Reading this function, I think: "yes, this is what mutable value
// semantics is supposed to feel like." No clones, no Arc<RwLock>, no
// `entry().or_insert().and_modify()` chains. The recursion reads like
// the spec. The `.Occupied(slot)` / `.Vacant(slot)` split is clean.
//
// IF the type system delivers the inout semantics described in ISSUES
// 2 and 3, this is a genuine ergonomic win over Rust. Big if.


// ─── Path-part string helpers (minor) ───────────────────────

fn k_of(p: PathPart) -> String {
    match p {
        .Key(k)   => k
        .Index(i) => "[\(i)]"
    }
}

fn type_of(v: Value) -> String {
    match v {
        .Null     => "null"
        .Str(_)   => "string"
        .Int(_)   => "int"
        .Float(_) => "float"
        .Bool(_)  => "bool"
        .Array(_) => "array"
        .Table(_) => "table"
    }
}


// ─── Tests: the actual ergonomic evidence ───────────────────

test "set creates intermediate tables" {
    var s = DocStore.new()
    try s.set("users.alice.name", .Str("Alice"))
    try s.set("users.alice.settings.theme", .Str("dark"))

    assert try s.get_as("users.alice.name") == Some("Alice")
    assert try s.get_as("users.alice.settings.theme") == Some("dark")
}

test "push extends arrays, creating as needed" {
    var s = DocStore.new()
    try s.push("users.alice.roles", .Str("admin"))
    try s.push("users.alice.roles", .Str("billing"))

    let roles: Option<[Value]> = try s.get_as("users.alice.roles")
    assert roles.map { it.length }.unwrap_or(0) == 2
}

test "transform applies in place" {
    var s = DocStore.new()
    try s.set("counter", .Int(0))
    for _ in 0..5 {
        try s.transform("counter") { v in
            match v {
                .Int(n) => .Int(n + 1)
                _       => .Int(0)
            }
        }
    }
    assert try s.get_as("counter") == Some(5)
}

test "merge preserves siblings" {
    var s = DocStore.new()
    try s.set("user.name", .Str("Alice"))
    try s.set("user.age", .Int(30))

    try s.merge("user", .Table({
        "email": .Str("a@b.com"),
        "age":   .Int(31),
    }))

    assert try s.get_as("user.name")  == Some("Alice")      // preserved
    assert try s.get_as("user.age")   == Some(Int64(31))    // updated
    assert try s.get_as("user.email") == Some("a@b.com")    // added
}

test "array indexing in paths" {
    var s = DocStore.new()
    try s.push("items", .Table({ "sku": .Str("A") }))
    try s.push("items", .Table({ "sku": .Str("B") }))
    try s.set("items[1].qty", .Int(3))

    assert try s.get_as("items[0].sku") == Some("A")
    assert try s.get_as("items[1].sku") == Some("B")
    assert try s.get_as("items[1].qty") == Some(Int64(3))
}

test "delete removes leaf, leaves siblings" {
    var s = DocStore.new()
    try s.set("a.x", .Int(1))
    try s.set("a.y", .Int(2))
    let removed = try s.delete("a.x")
    assert removed
    assert try s.exists("a.x") == false
    assert try s.exists("a.y") == true
}

test "type mismatch is a structured error, not a panic" {
    var s = DocStore.new()
    try s.set("a", .Int(1))
    match try? s.set("a.b", .Str("x")) {
        Err(.TypeMismatch(_, _, _)) => assert true
        _                           => assert false
    }
}


// ─── Verdict ────────────────────────────────────────────────
//
// Reading this file back, the critical finding is:
//
// IF pattern-bindings on `match` inherit the inout-ness of the scrutinee,
// AND entry-API returns inout references into dict/array slots,
// AND the region checker accepts recursive inout threading through
//     modify_at/write_at,
//
// THEN Ember delivers the MVS ergonomic win for deep nested mutation.
// The user-facing API (set/get/push/transform/merge) is trivial to call,
// and the implementation reads like a spec rather than a fight with the
// borrow checker.
//
// IF any of those three preconditions fails in the type system, the
// file devolves into either (a) clone-every-level ceremony (slow AND ugly)
// or (b) explicit Arc<RwLock<Value>> (fast but indistinguishable from Rust).
// At that point, we reconsider whether MVS is the right foundation or
// whether we need a different memory model entirely.
//
// Concretely, the type-system research to finish before Stage 1:
//
//   1. Formal rule: "match on inout projects inout into variant payloads."
//   2. Formal rule: "Entry<.Occupied(inout T) | .Vacant(VacantSlot<T>)>
//       enums carry inout references whose lifetime = the enum's lifetime."
//   3. Formal rule: "inout parameters to recursive functions thread a
//       region through recursion without re-checking exclusivity at each
//       call site — exclusivity is established once at the original borrow."
//
// These are research-tier rules. All three have academic precedent (Hylo,
// Swift's modify accessors, Oxide). Implementing all three in a simple
// HM-style checker is the real Stage 1 compiler research.
