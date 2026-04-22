# Parser-in-Ember: scope

Stage-0 design note. The self-hosting path's next step after
`50_lexer.em`: a parser written in Ember that turns the
`TokenList` the lexer produces into an AST. Follows the same
discipline the interp design doc used — scope ruthlessly before
writing ~500 lines of code you can't throw away.

## What it does

Takes a `TokenList` (from the Ember-written lexer) and returns
an Ember-side AST. The AST mirrors a subset of
`ember_checker::ast::Expr`, intentionally narrower than what the
Rust checker accepts — this is a *parser demo*, not a self-
hosted compiler front-end yet.

Language surface to support:

- `fn name(params) -> RetTy { body }` with a single-expression or
  Seq body.
- `type Name { case V1(T) case V2 case V3 }` for sum types only.
- `let x = e`, `var x = e`, `let x: T = e`, `var x: T = e`.
- `if e { ... } else { ... }` (no else-if chaining — that's
  parser sugar; the user nests if).
- `match scrutinee { pat => body }` with Wild and Variant
  patterns only. No tuple, list, or literal patterns.
- Binary ops: `+ - * / == != < <= > >= && ||`.
- Calls: `f(a, b)` and `recv.method(a, b)` desugared to
  `Call { f: method, args: [recv, a, b] }`.
- `&ident` borrow.
- Int, Bool, String, record literals (`Name(field: v, ...)`),
  variant constructors (`Ty::Name(args)` and shorthand
  `.Name(args)`).

Out of scope for v1 of the Ember-side parser:

- `impl` blocks, `actor`, `async`/`await`, trailing closures,
  import declarations. These all exist in the Rust parser because
  `url_shortener.em` uses them; we're not re-implementing that
  surface in Ember for the demo.
- `compensate`, `with_timeout`, `retry`, `nursery` sugar — future
  concurrency primitives, not in checker either.
- Error recovery. First error returns a `ParseErr`.

## AST representation

Mirror checker/src/ast.rs at the shape level, with all Ember-
side types sharing these names prefixed `E` to avoid collision
with keywords / built-ins:

```ember
type EExpr {
    case EInt(Int)
    case EBool(Bool)
    case EStr(String)
    case EUnit
    case EVar(String)
    case EBorrow(String)
    case EField(EExpr, String)
    case EIf(EExpr, EExpr, EExpr)
    case EBinOp(String, EExpr, EExpr)   // op as "+", "==", etc.
    case ELet(Bool, String, EExpr, EExpr)     // mutable, name, value, body
    case ERecordLit(String, EFields)           // ty name, field list
    case EVariant(String, String, EArgs)      // ty name, variant, args
    case ECall(String, EArgs)
    case EMatch(EExpr, EArms)
    case EAssign(String, EExpr)
    case ESeq(EExprList)
}

type EFields  { case FNil  case FCons(String, EExpr, EFields) }
type EArgs    { case ANil  case ACons(EExpr, EArgs) }
type EExprList { case XNil case XCons(EExpr, EExprList) }
type EArms    { case MNil  case MCons(EPat, EExpr, EArms) }

type EPat {
    case PWild
    case PBind(String)
    case PVariant(String, EPatList)
}
type EPatList { case PNil case PCons(EPat, EPatList) }
```

Recursive sums instead of arrays because the language has no
array-push. This is the same shape trick the lexer used for
`TokenList`.

## The parser's shape

Same recursive-descent shape as the Rust parser. Each function:

```ember
type ParseResult = {
    value: EExpr,
    rest:  TokenList,
}
```

A parse-error path uses a sum over success / error:

```ember
type ParseExpr {
    case POk(EExpr, TokenList)
    case PErr(String)
}
```

Callers `match` on the result. First error short-circuits the
rest of the parse.

Core function skeleton:

```ember
fn parse_program(tokens: TokenList) -> ParseProgram
fn parse_fn_def(tokens: TokenList) -> ParseFn
fn parse_type_def(tokens: TokenList) -> ParseType
fn parse_expr(tokens: TokenList) -> ParseExpr
fn parse_or(tokens: TokenList) -> ParseExpr
fn parse_and(tokens: TokenList) -> ParseExpr
fn parse_eq(tokens: TokenList) -> ParseExpr       // ==/!=/</>=/<=/>=
fn parse_add(tokens: TokenList) -> ParseExpr
fn parse_mul(tokens: TokenList) -> ParseExpr
fn parse_unary(tokens: TokenList) -> ParseExpr
fn parse_postfix(tokens: TokenList) -> ParseExpr  // .field, method calls
fn parse_atom(tokens: TokenList) -> ParseExpr
fn parse_match(tokens: TokenList) -> ParseExpr
fn parse_if(tokens: TokenList) -> ParseExpr
```

Pretty-print fn:

```ember
fn show_expr(e: EExpr) -> String
fn show_expr_indent(e: EExpr, depth: Int) -> String
```

## Why this is doable in ~500 lines of Ember

The Rust parser is ~1,140 lines. The Ember-side subset cuts:

- No impl / actor / async / async-sugar (~300 Rust lines removed).
- No error-recovery bookkeeping (~50 lines removed).
- No parse-and-ignore paths for currently-unused features (~150
  lines removed).
- Simpler type parser (only `Int`, `Bool`, `String`, `Unit`, named
  types, `inout T`; no `Dict<K,V>` generics) (~50 lines removed).

Leaves ~590 meaningful Rust lines to mirror; the Ember encoding
is typically a little more verbose for pattern-matched sums, a
little less verbose for the recursive descent structure. Budget:
500–700 lines Ember.

## Known language-surface frictions (and workarounds)

These will show up as the parser gets written. Noting them
up front so they don't surprise us:

- **No `String` concatenation of a char at a time to build token
  text.** We have `+` on `String`, and the lexer builds strings
  via `str_sub`. The parser rarely needs to construct novel
  strings — it copies from tokens.

- **No mutable state.** The Rust parser mutates `self.pos`. The
  Ember parser threads `TokenList` through every call. Verbose
  but mechanical.

- **No `for` loops, no imperative accumulation.** Lists (`EArgs`,
  `EFields`, etc.) are built recursively in the same direction
  the tokens come in (cons then later reverse if needed, OR
  build right-to-left via continuation-passing style). v1 will
  use straightforward "parse-then-cons-in-order" and accept that
  some arg lists come out reversed, reversing with a helper.

- **No generics.** Every `ParseResult<T>` becomes a concrete
  sum (`ParseExpr`, `ParseArgs`, etc.). Lots of near-duplicate
  types. Mechanical.

- **Error reporting.** `PErr(String)` is the only shape. No
  `file:line`. Fine for v1.

## Sequencing

Not a 6-week plan this time. ~1–2 weeks of focused work, broken
into three session-sized chunks:

**Session 1.** AST types, a `print_ast` fn, and `parse_atom` +
`parse_add` / `parse_mul`. Can parse `1 + 2 * 3` into an
EBinOp tree. A single test file proves arithmetic parses and
pretty-prints correctly.

**Session 2.** The rest of the expression parser (postfix for
field / method call, unary, eq, and, or, if, match, match arms,
variant literals, record literals, let/var, borrow, call,
assign). Parses the body of a function.

**Session 3.** `fn` definitions, `type` definitions, top-level
program parsing. A program like `50_lexer.em` parses
successfully. At that point the self-hosted lexer is also
self-parseable — a small but real milestone.

Exit criterion for the whole thing: the parser-in-Ember parses
`50_lexer.em` and pretty-prints an AST that a human can read
and confirm is correct. No type-checker-in-Ember yet — that's
the next stage.

## What this does NOT unlock

Same discipline as last time. The parser-in-Ember is a *
demonstration* of self-hosting expressivity. It doesn't produce
runnable code. The Rust checker + interpreter are still the
only actual toolchain. Until the Ember-written parts are
connected to an Ember-written type checker + Ember-written MIR
lowering + Ember-written codegen that drives cranelift, there's
no self-hosted pipeline, just self-hostable components.

That's fine. It's progress, and it surfaces language-surface
issues (like the annotation propagation fix from earlier today)
before we commit to the 5–9-month runtime-and-codegen work.
