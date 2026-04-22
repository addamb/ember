# Ember Type System: inout + MVS Core Rules

Stage-0 research notes. Purpose: prove on paper that the three load-bearing
typing rules for mutable value semantics with `inout` can be stated precisely
and compose without contradiction, before writing a compiler.

If these rules don't compose cleanly, MVS is the wrong foundation and we
redesign. If they do, Stage 1 implements them.

---

## 1. Notation and grammar

### 1.1 Types

```
τ, σ ::= Int | String | Bool | Float | Char | Never         (primitives)
       | [τ]                                                 (array)
       | Dict<τ, σ>                                          (dictionary)
       | { ℓ: τ, ... }                                       (record)
       | (τ₁, ..., τₙ)                                       (tuple)
       | C₁(τ₁) | ... | Cₙ(τₙ)                               (sum / enum)
       | α                                                   (type variable)
       | ∀α. τ                                               (type abstraction)
       | fn(τ₁, ..., τₙ) -> σ                                (function)
       | inout_ρ τ                                           (inout reference)
       | Entry<τ>[ρ]                                         (dict entry — built-in)
       | Slot<τ>[ρ]                                          (vacant entry slot)
```

Regions are annotated on inout types. Entry/Slot types are region-parameterized
built-ins (not user-definable — see §3.2 on why).

### 1.2 Regions

Regions name lexical or call-chain scopes during which a unique borrow is live.

```
ρ, π ::= 'r | ρ₁ ⊑ ρ₂                (region variable, region outlives)
```

Regions form a partial order under `⊑` ("outlives"). A region is *active* in a
context if its scope is currently open. Inactive regions cannot be used to
form inout references.

### 1.3 Contexts

Three contexts are threaded through typing:

```
Γ ::= ∅ | Γ, x : τ                    (term environment)
Δ ::= ∅ | Δ, ρ                        (active regions)
Σ ::= ∅ | Σ, borrow(x, ρ)             (outstanding borrows)
```

`Σ` is the piece that does the heavy lifting. It records that some storage
location `x` is currently borrowed within region `ρ`; the checker rejects any
access to `x` that isn't via that borrow while ρ is active.

### 1.4 Judgments

```
Γ; Δ; Σ ⊢ e : τ ⊣ Σ'                  (expression typing with borrow effects)
Γ ⊢ p : τ ⇒ Γ'                        (pattern matching extends env)
```

Σ' is Σ after e runs: new borrows may open, closed borrows may be removed.

---

## 2. Rule 1: Match projection on inout

**Informal**: matching on a scrutinee of type `inout_ρ T` where T is a sum
type binds payload values with `inout_ρ` inherited. The region is the same.

### 2.1 Formal rule

```
Γ; Δ; Σ ⊢ e : inout_ρ (C₁(τ₁) | ... | Cₙ(τₙ)) ⊣ Σ₁
∀i ∈ 1..n:
    Γ, xᵢ : inout_ρ τᵢ; Δ; Σ₁ ⊢ eᵢ : U ⊣ Σᵢ'
    Σᵢ' ⊇ Σ₁                       (no borrows leak outside the arm)
─────────────────────────────────────────────────────────────── (T-MatchInout)
Γ; Δ; Σ ⊢ match e { C₁(x₁) => e₁ | ... | Cₙ(xₙ) => eₙ } : U ⊣ Σ₁
```

Key consequences:

1. All arms share region ρ with the scrutinee. Different arms never project
   into different regions.
2. Only one arm fires at runtime, so exclusivity is preserved trivially.
   The type checker doesn't need branch-joining logic — Σ₁ is the common exit.
3. Nested patterns nest the projection: `.Pair(.Cons(x, xs), y)` on
   `inout_ρ Pair` binds `x : inout_ρ Int`, `xs : inout_ρ List`, `y : inout_ρ T`.

### 2.2 Why this is safe

The invariant that makes this sound is MVS: a sum-type value is never aliased.
Projecting into a variant gives unique access to that variant's fields, because
no other path reaches them.

This differs from Rust's approach (where `&mut E` projects to `&mut` payloads)
only in that Ember has no separate notion of "the enum reference is shared
while the payload reference is unique" — everything is unique under MVS.

### 2.3 Variants with no payload

For nullary variants like `case Null`, the arm has no binding:

```
Γ; Δ; Σ ⊢ e : inout_ρ (... | Null | ...) ⊣ Σ₁
Γ; Δ; Σ₁ ⊢ eᵢ : U ⊣ Σᵢ'
─────────────────────────────────────────────
Γ; Δ; Σ ⊢ match e { ... | Null => eᵢ | ... }
```

No region mention because there's no payload to project into. The scrutinee's
region is still reserved during the arm (can't access the enum itself).

### 2.4 Multi-field variants

`case Pair(τ₁, τ₂)` on `inout_ρ T` binds both fields as `inout_ρ` independently:

```
Γ, x : inout_ρ τ₁, y : inout_ρ τ₂; Δ; Σ₁ ⊢ eᵢ : U
```

Both bindings share the same region. They borrow disjoint parts of the
variant so exclusivity per-field is fine.

---

## 3. Rule 2: Entry API with embedded inout references

**Informal**: `d.entry(k)` on `inout_ρ Dict<K, V>` returns an enum whose
`.Occupied` variant carries an `inout_ρ V` pointing directly into the dict
slot. The `.Vacant` variant carries a slot object that, when `insert`ed into,
produces the same inout reference.

This is the gnarliest of the three rules because it embeds a borrow inside
a user-visible enum value.

### 3.1 The Entry type (built-in, not user-definable)

```
type Entry<T>[ρ] {
    case Occupied(inout_ρ T)
    case Vacant(Slot<T>[ρ])
}

type Slot<T>[ρ] {
    // Opaque; the only operation is insert, defined below.
}
```

**Why built-in, not user-definable**: a user-written enum cannot carry a
region parameter that names the scope of its variants' contents. That
requires syntactic region-polymorphism over type definitions, which would
be a major language extension. Instead, Entry and Slot are known to the
compiler and get the special rules below. Users can *match* on Entry but
cannot declare Entry-like types themselves (for now).

### 3.2 Entry construction

```
Γ; Δ; Σ ⊢ d : inout_ρ Dict<K, V> ⊣ Σ₁    ρ ∈ Δ
Γ; Δ; Σ₁ ⊢ k : K ⊣ Σ₁
─────────────────────────────────────────────────── (T-Entry)
Γ; Δ; Σ₁ ⊢ d.entry(k) : Entry<V>[ρ] ⊣ Σ₁
```

The Entry value carries ρ as a type-level region; it cannot outlive ρ.

### 3.3 Matching an Entry

This is where Rule 1 combines with Entry's semantics:

```
Γ; Δ; Σ ⊢ e : Entry<V>[ρ] ⊣ Σ₁    ρ ∈ Δ
Γ, s : inout_ρ V; Δ; Σ₁ ⊢ e₁ : U ⊣ Σ₁
Γ, v : Slot<V>[ρ]; Δ; Σ₁ ⊢ e₂ : U ⊣ Σ₁
────────────────────────────────────────────────────────────── (T-MatchEntry)
Γ; Δ; Σ ⊢ match e { .Occupied(s) => e₁ | .Vacant(v) => e₂ } : U ⊣ Σ₁
```

Rule 1 is a special case of this — both rules project inout bindings out of
a scrutinee whose type records a region.

### 3.4 Slot.insert

```
Γ; Δ; Σ ⊢ s : Slot<V>[ρ] ⊣ Σ₁    ρ ∈ Δ
Γ; Δ; Σ₁ ⊢ v : V ⊣ Σ₁
────────────────────────────────────────────── (T-Insert)
Γ; Δ; Σ₁ ⊢ s.insert(v) : inout_ρ V ⊣ Σ₁
```

`insert` consumes the Slot (linear use — can't insert twice) and produces
an inout reference to the newly-placed value, sharing the slot's region.

### 3.5 Entry escape check

`Entry<V>[ρ]` cannot escape the scope of ρ. Formally:

```
Γ ⊢ e : Entry<V>[ρ]    ρ not active at return site
──────────────────────────────────────────────────── (T-EntryEscape: reject)
error: entry escapes its region
```

This is a standard region-escape check and applies uniformly to any type
parameterized by a region (including `inout_ρ T` itself).

---

## 4. Rule 3: inout threading through recursion

**Informal**: when a function with parameter `v: inout T` calls itself with
some projection of `v`, the region flows through the recursive call naturally.
No fresh region needed; no exclusivity re-check needed.

### 4.1 Function type with region polymorphism

Function signatures abstract over regions:

```
fn modify_at<ρ>(v: inout_ρ Value, parts: [PathPart], f: ...) throws PathError
```

Written in surface syntax with ρ elided:

```ember
fn modify_at(v: inout Value, parts: [PathPart], f: ...) throws PathError
```

The surface syntax elides both region parameters and their propagation into
`inout`. The elaborator adds them.

### 4.2 Call rule

```
Γ ⊢ f : ∀ρ. (inout_ρ T, U₁, ..., Uₙ) -> V
Γ; Δ; Σ ⊢ e₀ : inout_ρ₀ T ⊣ Σ₁    ρ₀ ∈ Δ
Γ; Δ; Σ₁ ⊢ eᵢ : Uᵢ ⊣ Σᵢ                  (for i = 1..n, threading Σ)
──────────────────────────────────────────────────── (T-CallInout)
Γ; Δ; Σ ⊢ f(e₀, e₁, ..., eₙ) : V ⊣ Σₙ   [ρ ↦ ρ₀]
```

Region variable ρ is instantiated with the caller's concrete region ρ₀. The
borrow Σ₁ established by evaluating e₀ remains active through the call —
the callee operates within the same region.

### 4.3 Reborrows within projection

When the body does `modify_at(&slot, rest, f)` where `slot` was pattern-bound
from an inout scrutinee, `&slot` does not form a new borrow — it re-transmits
the existing one:

```
Γ; Δ; Σ ⊢ x : inout_ρ T ⊣ Σ
─────────────────────────────── (T-Reborrow)
Γ; Δ; Σ ⊢ &x : inout_ρ T ⊣ Σ
```

The `&` at the call site is a syntactic marker meaning "pass as inout" —
it doesn't open a new borrow. This is analogous to Rust's automatic
reborrow when passing `&mut` references to functions.

Safety: Σ already contains `borrow(src, ρ)` from the original inout
parameter; the reborrow continues using it.

### 4.4 Exclusivity through recursion

One concern: if `f(&v)` is called with `v: inout_ρ T` and inside `f` the
body does `f(&v.sub, ...)`, are two borrows active at once?

No. The outer call ended the enclosing scope's write access to `v` (Σ
records `borrow(v_loc, ρ)`), and the inner call reuses the same region.
Standard stack-based scoping: the outer call's Σ persists, the inner call
extends it, the inner call's return pops its additions. No parallel borrows.

The only way to violate exclusivity is to escape a borrow (covered by
Rule 2's escape check) or to explicitly form two borrows to the same
storage (rejected by the standard exclusivity rule on entry to a scope).

---

## 5. Composition check: type-checking `modify_at` by hand

Source (from doc_store.em, simplified):

```ember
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
            .Index(_) => throw .TypeMismatch(...)
        }
        .Array(a) => match head {
            .Index(i) => try modify_at(&a[i], rest, f)
            .Key(_)   => throw .TypeMismatch(...)
        }
        _ => throw .TypeMismatch(...)
    }
}
```

Elaborated signature:

```
modify_at : ∀ρ. (inout_ρ Value, [PathPart], fn(inout_ρ Value) -> ()) throws PathError -> ()
```

The closure parameter `f` is also region-parameterized over ρ — critical:
the closure must accept inout bindings from the same region as `v`.

Walk-through:

- **Entry**: Γ = { v : inout_ρ Value, parts : [PathPart], f : fn(inout_ρ Value) -> () },
  Δ = { ρ }, Σ = { borrow(v_loc, ρ) }.

- **`parts.is_empty()` branch**: `f(&v)` — Reborrow rule gives `&v : inout_ρ Value`.
  Function call: `f` has type `fn(inout_ρ Value) -> ()`, argument matches. OK.

- **match v**: v : inout_ρ Value, variants Table/Array/others.
  By Rule 1 (T-MatchInout):
  - `.Table(t)` arm: t : inout_ρ Dict<String, Value>.
  - `.Array(a)` arm: a : inout_ρ [Value].

- **Inside `.Table(t)` → `.Key(k)` → `match t.entry(k)`**:
  - `t : inout_ρ Dict<String, Value>`, `k : String`.
  - By Rule 2 (T-Entry): `t.entry(k) : Entry<Value>[ρ]`.
  - By Rule 2 (T-MatchEntry):
    - `.Occupied(slot)` arm binds `slot : inout_ρ Value`.
    - `.Vacant(_)` arm needs no binding.

- **`modify_at(&slot, rest, f)`**:
  - `&slot` by Reborrow rule: `inout_ρ Value`.
  - modify_at's region param instantiates to ρ (T-CallInout).
  - `f`'s expected type at this call is `fn(inout_ρ Value) -> ()` — matches
    the caller's f exactly. Good: Rule 3 preserves ρ through recursion.
  - Return type is `()`, throws `PathError` — propagates via `try`.

- **Inside `.Array(a)` → `.Index(i)` → `modify_at(&a[i], rest, f)`**:
  - `a : inout_ρ [Value]`, `i : Int`.
  - `a[i]` on an inout array: by analogy with Dict entry, we need an
    array index rule that projects `inout_ρ [Value]` + `Int` to `inout_ρ Value`
    (with a runtime bounds check, or a panic if out of bounds).

    **⚠ GAP 1**: we haven't formalized array index as an inout-projecting
    primitive. It's analogous to Dict.entry, but Arrays don't need "maybe-present"
    semantics — bounds are checked at runtime. Proposal:

    ```
    Γ; Δ; Σ ⊢ a : inout_ρ [τ]    Γ; Δ; Σ ⊢ i : Int    ρ ∈ Δ
    ─────────────────────────────────────────────────────── (T-ArrayIndexInout)
    Γ; Δ; Σ ⊢ a[i] : inout_ρ τ ⊣ Σ   (may panic at runtime)
    ```

    Add this. No composition issue, just missing.

- **Verdict**: the function type-checks under rules 1, 2, 3 + gap 1. No
  contradictions surfaced.

---

## 6. Gaps and open questions

### 6.1 Array index as inout (resolved above)

Adding T-ArrayIndexInout closes GAP 1. Straightforward extension.

### 6.2 Two inout references into the same structure in the same arm

What if a user writes:

```ember
match v {
    .Pair(a, b) => {
        swap(&a, &b)    // both inout_ρ T — sibling fields
    }
}
```

This is a Rust-style "disjoint borrows of struct fields" pattern. Our rule
says `a : inout_ρ τ₁`, `b : inout_ρ τ₂`. Both carry ρ. Can we pass both
simultaneously?

**Answer**: yes, because the fields are disjoint *storage*, even if they
share a region. Σ would contain `borrow(a_loc, ρ)` and `borrow(b_loc, ρ)`
without conflict.

**Implication for Σ**: borrow identities are by *location*, not by region
alone. Two locations can share a region. This is already assumed in the
notation but worth stating: **Σ tracks (location × region) pairs, and
distinct locations are always disjoint borrows.**

Requires stable notion of "storage location" — either a compile-time path
(`v.0`, `v.1`) or a unique id assigned during elaboration. Not a blocker,
but a real implementation detail.

### 6.3 Closures capturing inout

Our closure type in modify_at's signature is `fn(inout_ρ Value) -> ()`. But
what about closures that *capture* inout — like this `transform`:

```ember
try s.transform("counter") { v in
    match v {
        .Int(n) => .Int(n + 1)
        _       => .Int(0)
    }
}
```

Here the closure receives `v` as inout, which is captured by the closure's
parameter, not from the enclosing scope. Fine.

The harder case: a closure that reads a `var` from the enclosing scope
while the enclosing function also holds an inout borrow. Example:

```ember
fn f(root: inout Value) {
    var count = 0
    modify_at(&root, parts) { v in
        count += 1   // closes over `count`, not `root`
        ...
    }
}
```

`count` is not borrowed by modify_at; the closure mutates it. Legal, and
common in real code (see `cli_tool.em` ISSUE 10). Region checker must
distinguish "variables captured by the closure" from "inout params to
the closure."

**Formal addition needed**: closure types carry a capture set, and the
exclusivity rule checks that captures don't alias the closure's inout
parameters (or the caller's active borrows). Probably straightforward but
not fully worked out here.

**⚠ GAP 2**: formalize closure capture set + exclusivity rule. Worked
example exists in Hylo's paper; borrow wholesale.

### 6.4 `select` per-arm exclusivity

From chat_server.em ISSUE 4: `select { ... }` with arms that capture
overlapping mutable state must grant per-arm exclusivity (only one arm
runs). This is a variant of T-MatchInout: select arms are like match arms
for concurrency.

**Formal addition needed**: a `select` typing rule that, like match, joins
Σ across branches because only one fires.

Semantically identical to T-MatchInout modulo the scrutinee being a
collection of async events rather than a sum-type value. Not a new
research problem, just a new rule to write. Write it before compiler work.

**⚠ GAP 3**: formalize T-Select. Mechanical once T-MatchInout is in place.

### 6.5 Throws leaving state partially modified

If `modify_at` throws halfway through recursion, the inout parameter may
be partially mutated. What's the contract?

**Decision**: throws are non-unwinding. Partial mutations persist. Callers
who want atomicity must use explicit snapshot/restore patterns (e.g.,
`doc.transaction { ... }` as a stdlib helper).

Not a type-system rule — a semantic decision — but record it here so
documentation is consistent.

### 6.6 Region inference inside function bodies

Nothing in these rules forces users to *write* regions. The surface syntax
is region-free. Inference must:

1. Assign a fresh region variable to each inout parameter in a function signature.
2. Propagate regions through expressions using the rules above.
3. Solve constraints (ρ₁ = ρ₂, ρ₁ ⊑ ρ₂) to close the function.
4. Produce a typed IR with explicit regions for the borrow checker.

This is standard region inference (Tofte-Talpin style), tractable for the
subset of the language without user-declared regions. A compiler-research
item but not a design blocker — the algorithms are known.

---

## 7. Assessment

**Verdict**: the three rules compose without contradiction on the target
example. Adding the two straightforward extensions (array index, select)
and the closure capture formalism (GAPs 1–3) closes the observed gaps.

**Research risk**: low to medium. Every rule has academic precedent:

- T-MatchInout  : Hylo / Val paper §4 ("mutable value semantics"), Swift's
                  inout-binding match compiled since Swift 5.7.
- T-Entry       : Rust's Entry API + a region-lifted variant (novel-ish but
                  simple once Rule 1 exists).
- T-CallInout   : standard region polymorphism (Tofte-Talpin, Cyclone).

**What could still go wrong in Stage 1**: the *implementation* of Σ, not
the specification. Tracking (location × region) pairs efficiently during
type-checking is where real compilers burn time. The Rust compiler's
borrow-checker rewrite (NLL → MIR-based → Polonius) is 5+ years of ongoing
work. For Ember v1, we don't need Polonius — we need a straightforward
lexical-region checker that rejects conservatively and errors clearly.

**Recommendation**: proceed to Stage 1 (tree-walking interpreter) with this
spec. The borrow checker can be added in a second pass after basic
type-checking works. Reject conservatively: if unclear, reject with a hint
(not accept unsoundly).

---

## 8. What I'd want to verify in Stage 1 before committing

1. **Entry/Slot mechanic in a real implementation**. Write Dict.entry in
   the interpreter; type-check the `insert_at`-style recursion from
   `config_parser.em`. See if error messages are comprehensible when rules
   are violated.

2. **Closure capture exclusivity on the `cli_tool.em` pattern** — a closure
   that mutates a local while the enclosing function holds an inout borrow
   of something else. Known-legal pattern; ensure the checker says yes.

3. **Select per-arm exclusivity on `chat_server.em`'s session mutation**.
   The design depends on this being accepted. If it's rejected, we need
   a syntax workaround (e.g., explicit `sync { ... }` blocks).

4. **An adversarial test suite**: write 20 programs that SHOULD be rejected
   (aliasing, escape, double-borrow) and 20 that SHOULD be accepted
   (disjoint fields, sequential borrow, inout through recursion). Run them
   all early.

If any of these fails to behave as the paper rules predict, come back to
this document and fix the rule *before* patching the compiler.
