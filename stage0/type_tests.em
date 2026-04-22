// type_tests.em
//
// Adversarial test suite for Ember's borrow checker and core type rules.
//
// Each test block has an EXPECT annotation:
//   // EXPECT: accept                     — compliant checker must accept
//   // EXPECT: reject — <rule violated>   — compliant checker must reject
//
// Tests are minimal. Each one isolates a single rule or rejection reason.
// A pair (A_n, R_n) bounds the same rule from both sides wherever
// useful.
//
// Runtime semantics don't matter here — we only measure the type checker.
// `...` stands in for irrelevant bodies.


// =============================================================
// ACCEPTS  (20 programs a compliant checker must type-check)
// =============================================================

// --- A1: basic inout mutation -----------------------------------
// EXPECT: accept
fn inc(x: inout Int) { x += 1 }

test "A1 inc via inout" {
    var n = 0
    inc(&n)
    assert n == 1
}


// --- A2: sequential borrows of the same var --------------------
// EXPECT: accept — borrows are non-overlapping
test "A2 sequential borrow" {
    var n = 0
    inc(&n)          // borrow opens & closes
    inc(&n)          // fresh borrow
    assert n == 2
}


// --- A3: swap via two disjoint inout params --------------------
// EXPECT: accept — two inouts to DIFFERENT locations
fn swap<T>(a: inout T, b: inout T) {
    let tmp = a
    a = b
    b = tmp
}

test "A3 swap" {
    var x = 1
    var y = 2
    swap(&x, &y)
    assert x == 2 && y == 1
}


// --- A4: match projects inout into sum variant payload ---------
// EXPECT: accept — Rule 1 (T-MatchInout)
type Box { case Full(Int) case Empty }

fn double_if_full(b: inout Box) {
    match b {
        .Full(x) => x *= 2          // x : inout Int, mutation flows back
        .Empty   => {}
    }
}

test "A4 match-inout projection" {
    var b = Box.Full(5)
    double_if_full(&b)
    match b { .Full(n) => assert n == 10; _ => assert false }
}


// --- A5: Dict.entry .Occupied arm ------------------------------
// EXPECT: accept — Rule 2 (T-Entry, T-MatchEntry)
fn inc_key(d: inout Dict<String, Int>, k: String) {
    match d.entry(k) {
        .Occupied(v)    => v += 1
        .Vacant(slot)   => { _ = slot.insert(1) }
    }
}


// --- A6: array index as inout ----------------------------------
// EXPECT: accept — T-ArrayIndexInout
fn inc_at(a: inout [Int], i: Int) {
    a[i] += 1
}


// --- A7: inout threads through recursion -----------------------
// EXPECT: accept — Rule 3 (T-CallInout) + Rule 1 + Rule 2
type Tree { case Leaf(Int) case Node(String, Dict<String, Tree>) }

fn inc_leaf(t: inout Tree, path: [String]) {
    if path.is_empty() {
        match t {
            .Leaf(n) => n += 1
            .Node(_, _) => {}
        }
        return
    }
    match t {
        .Node(_, children) => match children.entry(path[0]) {
            .Occupied(sub) => inc_leaf(&sub, path.slice(1..))
            .Vacant(_) => {}
        }
        .Leaf(_) => {}
    }
}


// --- A8: closure captures a local while f holds unrelated inout --
// EXPECT: accept — the closure's capture and the outer inout are
// independent locations; Σ holds two non-overlapping borrows.
fn count_nodes(root: inout Tree) -> Int {
    var count = 0
    walk(&root) { _ in count += 1 }
    count
}

fn walk(t: inout Tree, visit: fn(inout Tree) -> ()) {
    visit(&t)
    // ... recurse into children
}


// --- A9: reborrow when passing inout to another function --------
// EXPECT: accept — T-Reborrow (no new Σ entry)
fn outer(x: inout Int) { inner(&x) }
fn inner(x: inout Int) { x += 1 }


// --- A10: inout passed to closure parameter --------------------
// EXPECT: accept — closure's inout param is a fresh region at call site
fn apply(x: inout Int, f: fn(inout Int) -> ()) {
    f(&x)
}

test "A10 apply" {
    var n = 0
    apply(&n) { v => v += 1 }
    assert n == 1
}


// --- A11: value types copy; no aliasing concern ----------------
// EXPECT: accept — MVS: no references formed
type Point { x: Int, y: Int }

test "A11 value copies" {
    let p = Point(x: 1, y: 2)
    let q = p                  // copy
    let r = p                  // another copy; p still usable
    assert q.x == r.x
}


// --- A12: sequential pattern bindings, one scope ended --------
// EXPECT: accept — second bindings only live after the first ended
fn use_twice(b: inout Box) {
    match b {
        .Full(x) => x += 1
        _ => {}
    }
    match b {
        .Full(x) => x += 1       // fresh inout projection; first arm's x is gone
        _ => {}
    }
}


// --- A13: disjoint record fields via pattern -------------------
// EXPECT: accept — Σ tracks (location × region); disjoint locations OK
fn swap_fields(p: inout Point) {
    let tmp = p.x
    p.x = p.y
    p.y = tmp
}


// --- A14: try with From-coercion -------------------------------
// EXPECT: accept — typed throws + From narrows to ApiError
type IoError { case FileNotFound }
type ApiError { case NotFound case Internal }
impl From<IoError> for ApiError {
    fn from(e: IoError) -> ApiError { .NotFound }
}

fn load(path: String) throws ApiError {
    try read_file(path)        // throws IoError; auto-narrows via From
}

fn read_file(path: String) throws IoError { throw .FileNotFound }


// --- A15: actor self-call is a direct call, not queued ---------
// EXPECT: accept — self-calls bypass inbox (Swift rule)
actor Counter {
    var n: Int

    fn bump() { n += 1 }

    fn double_bump() {
        self.bump()            // direct, same turn
        self.bump()            // direct, same turn
    }
}


// --- A16: select per-arm exclusivity ---------------------------
// EXPECT: accept — only one arm fires per iteration
async fn tally(rx1: Receiver<Int>, rx2: Receiver<Int>) -> Int {
    var total = 0
    loop {
        select {
            x in rx1 => total += x     // exclusive per tick
            y in rx2 => total -= y
        }
    }
}


// --- A17: broadcast with multiple subscribers ------------------
// EXPECT: accept — broadcast is a stdlib primitive; subscribers
// get independent Receiver views.
async fn fanout() {
    let (tx, sub) = broadcast<Int>(capacity: 16)
    let rx1 = sub.subscribe()
    let rx2 = sub.subscribe()
    tx.send(42)
    assert await rx1.recv() == Some(42)
    assert await rx2.recv() == Some(42)
}


// --- A18: nested match with inout projection -------------------
// EXPECT: accept — projections compose
type Wrap { case Inner(Box) case None }

fn inc_nested(w: inout Wrap) {
    match w {
        .Inner(b) => match b {
            .Full(n) => n += 1
            .Empty   => {}
        }
        .None => {}
    }
}


// --- A19: inout param, sequential scoped borrows ---------------
// EXPECT: accept — {} blocks tighten borrow scopes
fn scoped(x: inout Int) {
    {
        let r = &x
        // r used here
    }
    {
        x += 1    // earlier borrow ended; fresh inout by sheer assignment
    }
}


// --- A20: merge-in-place recursion (doc_store.em pattern) ------
// EXPECT: accept — the big composition test; if this works, MVS works
fn merge(target: inout Value, patch: Value) {
    match (target, patch) {
        (.Table(t), .Table(p)) => {
            for (k, v) in p {
                match t.entry(k) {
                    .Occupied(slot) => merge(&slot, v)
                    .Vacant(slot)   => { _ = slot.insert(v) }
                }
            }
        }
        _ => target = patch
    }
}

type Value {
    case Null
    case Int(Int64)
    case Str(String)
    case Table(Dict<String, Value>)
}


// =============================================================
// REJECTS  (20 programs a compliant checker must reject)
// =============================================================

// --- R1: two simultaneous inout borrows of the same var --------
// EXPECT: reject — exclusivity violated (double inout)
fn bad_r1() {
    var n = 0
    let a = &n                 // inout opens
    let b = &n                 // <-- rejected: would alias a
    a += 1
    b += 1
}


// --- R2: inout + read of the same var concurrently -------------
// EXPECT: reject — exclusivity: read during active inout
fn bad_r2() {
    var n = 0
    let a = &n
    print(n)                   // <-- rejected: n borrowed by a
    a += 1
}


// --- R3: return inout to a local ------------------------------
// EXPECT: reject — escape: n doesn't outlive the call frame
fn bad_r3() -> inout Int {
    var n = 0
    &n                         // <-- rejected
}


// --- R4: Entry escapes its region ------------------------------
// EXPECT: reject — escape: Entry<V>[ρ] outlives ρ
fn bad_r4(d: inout Dict<String, Int>) -> Entry<Int> {
    d.entry("x")               // <-- rejected: Entry's ρ = this call's inout borrow
}


// --- R5: dict mutated while an entry is held ------------------
// EXPECT: reject — d borrowed via e; concurrent top-level mutation rejected
fn bad_r5() {
    var d: Dict<String, Int> = {}
    let e = d.entry("x")
    d["y"] = 5                 // <-- rejected: d borrowed by e
    match e {
        .Occupied(_) => {}
        .Vacant(_)   => {}
    }
}


// --- R6: match inout binding escapes ---------------------------
// EXPECT: reject — escape: x's region = b's scope; escaping to return
fn bad_r6(b: inout Box) -> inout Int {
    match b {
        .Full(x) => &x         // <-- rejected: x doesn't outlive arm body's callers
        .Empty   => panic("")
    }
}


// --- R7: closure capturing inout outlives its borrow -----------
// EXPECT: reject — escape: closure carries region ρ, leaks past ρ
fn bad_r7(x: inout Int) -> fn() -> Int {
    { || x + 1 }               // <-- rejected: closure holds inout_ρ across return
}


// --- R8: two mutable closures capturing same var ---------------
// EXPECT: reject — exclusivity: two inout captures of n
fn bad_r8() {
    var n = 0
    let f1 = { || n += 1 }     // inout capture opens
    let f2 = { || n += 2 }     // <-- rejected: second inout capture
    f1()
    f2()
}


// --- R9: double-insert on a Slot -------------------------------
// EXPECT: reject — Slot is linear; insert consumes it
fn bad_r9() {
    var d: Dict<String, Int> = {}
    match d.entry("x") {
        .Vacant(slot) => {
            _ = slot.insert(1)
            _ = slot.insert(2) // <-- rejected: slot already consumed
        }
        .Occupied(_) => {}
    }
}


// --- R10: inout-to-field while parent is inout-borrowed --------
// EXPECT: reject — overlapping borrows (whole vs part of same storage)
fn bad_r10() {
    var p = Point(x: 1, y: 2)
    let whole = &p
    let field = &p.x           // <-- rejected: whole already covers p.x
    _ = whole
    _ = field
}


// --- R11: assignment to a var while it's inout-borrowed --------
// EXPECT: reject — assignment requires exclusive access; inout holds it
fn bad_r11() {
    var n = 0
    let a = &n
    n = 5                      // <-- rejected: n borrowed
    a += 1
}


// --- R12: nursery children both mutate shared var --------------
// EXPECT: reject — two concurrent inout captures (non-exclusive)
async fn bad_r12() {
    var count = 0
    nursery { group in
        group.spawn { count += 1 }   // inout capture A
        group.spawn { count += 2 }   // <-- rejected: concurrent capture B
    }
}


// --- R13: dict mutated during iteration ------------------------
// EXPECT: reject — iterator holds a borrow; concurrent insert forbidden
fn bad_r13() {
    var d: Dict<String, Int> = { "a": 1 }
    for (k, v) in &d {         // iteration borrows d
        d["c"] = 3             // <-- rejected: d borrowed by iter
    }
}


// --- R14: array grows while an element is borrowed -------------
// EXPECT: reject — push may realloc; invalidates &a[0]
fn bad_r14() {
    var a = [1, 2, 3]
    let r = &a[0]
    a.push(4)                  // <-- rejected: a borrowed by r
    r += 1
}


// --- R15: inout from local-scrutinee match escapes -------------
// EXPECT: reject — x's region = v's scope; returning ends v's scope
fn bad_r15() -> inout Int {
    var v = Box.Full(5)
    match v {
        .Full(x) => &x         // <-- rejected
        .Empty   => panic("")
    }
}


// --- R16: shared ref + inout of same var -----------------------
// EXPECT: reject — exclusivity: can't hold shared & unique simultaneously
fn bad_r16() {
    var n = 0
    let r: ref Int = &n        // shared read-only
    let w: inout Int = &n      // <-- rejected: inout while ref live
    _ = r
    w += 1
}


// --- R17: unhandled throw --------------------------------------
// EXPECT: reject — function calls a throwing fn without `try`
fn may_fail() throws ApiError -> Int { throw .NotFound }

fn bad_r17() -> Int {
    may_fail()                 // <-- rejected: throw not handled nor propagated
}


// --- R18: throw of a type with no From impl --------------------
// EXPECT: reject — no From<BadError> for ApiError
type BadError { case X }

fn bad_r18() throws ApiError -> Int {
    throw BadError.X           // <-- rejected: no conversion to ApiError
}


// --- R19: pub fn throws without declaring the error type -------
// EXPECT: reject — pub signatures require explicit `throws E`
pub fn bad_r19() throws -> Int {   // <-- rejected at signature
    try may_fail()
}


// --- R20: region mismatch on function arg ----------------------
// EXPECT: reject — signature requires a single shared region across args
fn needs_same_region<ρ>(a: inout_ρ Int, b: inout_ρ Int) { a += b }

fn bad_r20() {
    var x = 1
    var y = 2
    // Hypothetical: if &x and &y were somehow assigned incompatible
    // regions by inference (e.g., across an async boundary splitting
    // their lifetimes), the unification fails. Real example below:
    nursery { group in
        group.spawn { needs_same_region(&x, &y) }    // <-- rejected:
        // x and y each captured under separate task regions that
        // don't satisfy the single-ρ constraint.
    }
}


// =============================================================
// Notes for the Stage-1 type checker
// =============================================================
//
// A compliant checker must produce:
//
//   - For every A_n:  exit 0, no diagnostics.
//   - For every R_n:  exit nonzero, a diagnostic that references the
//                     rule in the EXPECT comment (exact wording not
//                     required; category must match).
//
// Beyond pass/fail, diagnostics should be legible. We track two
// metrics in Stage 1:
//
//   1. RIGHTNESS — percentage of tests whose outcome matches EXPECT.
//      Target: 100% of A_n and R_n before moving on from Stage 2.
//
//   2. CLARITY  — percentage of R_n diagnostics that name the
//      violated rule ("exclusivity violation", "escape", "linear use",
//      "exhaustiveness", etc.) in plain English. Target: 100%.
//
// The 40 tests here are the floor, not the ceiling. As bugs surface
// in Stage 1+, every regression should gain a test. Expect this file
// to grow to 200+ tests by v1.
//
// Cases deliberately NOT covered (yet):
//
//   - Subtyping across protocols (adjacent to borrow checker; defer).
//   - Async cancellation propagation (a semantic check, not a type
//     check — separate test file once runtime exists).
//   - FFI boundary checks (deferred until stdlib FFI shape is final).
//   - Numeric overflow behavior (runtime semantics, not types).
